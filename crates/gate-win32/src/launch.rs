//! Commands created suspended, with an explicit environment and exactly three inherited handles (stdin from `NUL`,
//! stdout to the log and stderr to the log's `.err` file; or stdin and stdout each a pipe this process holds the other
//! end of, and stderr this process's own), and a fourth that holds the desktop for a command on a hidden one, then put
//! in a job and resumed, so what they start runs in the job, except a packaged desktop app a non-packaged descendant
//! starts, which Windows puts in a job of its own.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::RawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;

use proc_table::win32::OwnedHandle;
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Globalization::{CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_CREATION_DISPOSITION,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, FILE_TYPE_UNKNOWN, GetFileInformationByHandle,
    GetFileType, OPEN_EXISTING,
};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows_sys::Win32::System::StationsAndDesktops::DESKTOP_READOBJECTS;
use windows_sys::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, GetCurrentProcess, GetExitCodeProcess, HIGH_PRIORITY_CLASS, OpenProcess, PROCESS_CREATION_FLAGS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION,
    THREAD_SUSPEND_RESUME, WaitForSingleObject,
};
use windows_sys::Win32::System::WindowsProgramming::PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_DISABLE_PROCESS_TREE;

use crate::console::console_processes;
use crate::create::{Creation, DesktopPolicy, Inherited, check_launch, create_inheriting_on};
use crate::interrupt::{Woken, wait_with};
use crate::piped::{pipe_from_child, pipe_from_child_sized, pipe_to_child};
use crate::{HiddenDesktop, Interrupt, Job, own_handle, wait_millis, win32_message};

/// A Unicode environment block, its entries sorted by name as `CreateProcessW` wants them.
#[derive(Clone)]
pub struct EnvironmentBlock(pub(crate) Vec<u16>);

impl std::fmt::Debug for EnvironmentBlock {
    /// The count of entries alone: an entry's value may be a secret.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let entries = self.0.split(|&unit| unit == 0).filter(|entry| !entry.is_empty()).count();
        formatter
            .debug_struct("EnvironmentBlock")
            .field("entries", &entries)
            .finish_non_exhaustive()
    }
}

impl EnvironmentBlock {
    /// The block of `vars`, `(name, value)` pairs. Names are compared as Windows compares them, ordinally and without
    /// regard to case over all of Unicode, and a later pair replaces an earlier one of the same name, so the gate's own
    /// environment followed by the overrides gives the overridden environment. The entries are sorted in that order.
    ///
    /// # Errors
    ///
    /// An error of kind [`io::ErrorKind::InvalidInput`] for an empty name, a name holding `=` past its first
    /// character, a name or value holding a NUL, or a name too long to compare, none of which a block can carry.
    pub fn new(vars: impl IntoIterator<Item = (OsString, OsString)>) -> io::Result<EnvironmentBlock> {
        let mut entries = Vec::new();
        for (name, value) in vars {
            let name: Vec<u16> = name.encode_wide().collect();
            let value: Vec<u16> = value.encode_wide().collect();
            check_entry(&name, &value)?;
            entries.push((name, value));
        }
        // A stable sort keeps the pairs of one name in the order given, so the last of them is the one kept.
        entries.sort_by(|left, right| compare_names(&left.0, &right.0));
        let mut kept: Vec<(Vec<u16>, Vec<u16>)> = Vec::with_capacity(entries.len());
        for entry in entries {
            match kept.last_mut() {
                Some(last) if compare_names(&last.0, &entry.0) == Ordering::Equal => *last = entry,
                _ => kept.push(entry),
            }
        }
        let mut block = Vec::new();
        for (name, value) in kept {
            block.extend(name);
            block.push(u16::from(b'='));
            block.extend(value);
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        Ok(EnvironmentBlock(block))
    }

    /// The block `block` holds as it is, entries and order untouched, once it is checked to be one `CreateProcessW`
    /// reads whole, in the order [`EnvironmentBlock::new`] writes: it ends in two NULs, every entry before them holds a
    /// `=` after its first character, so no entry is empty and none ends the block early, and each entry's name (the
    /// part before that `=`) sorts strictly after the one before it, as Windows orders names, ordinally without regard
    /// to case, so no name is there twice in any letter case. An entry that starts with `=`, as `=C:=C:\` does, is
    /// kept. The block of no entries, two NULs alone, is the one [`EnvironmentBlock::new`] makes for an empty list, so
    /// every block `new` makes passes. This is the only way to build a block from bytes another process sent.
    ///
    /// # Errors
    ///
    /// An error of kind [`io::ErrorKind::InvalidInput`] naming why, by entry position alone, for a block that holds no
    /// units, does not end in two NULs, holds an empty entry or an entry with no `=` after its first character before
    /// its end, or holds a name again or out of order.
    pub fn from_wide(block: Vec<u16>) -> io::Result<EnvironmentBlock> {
        match block_problem(&block) {
            Some(problem) => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("the environment block {problem}"))),
            None => Ok(EnvironmentBlock(block)),
        }
    }

    /// The block as UTF-16 units, its two closing NULs included: what [`EnvironmentBlock::from_wide`] reads back.
    #[must_use]
    pub fn as_wide(&self) -> &[u16] {
        &self.0
    }
}

/// What makes `block` a block `CreateProcessW` would not read whole, or `None` when nothing does. An entry is named by
/// its position alone, since its text may be a secret.
fn block_problem(block: &[u16]) -> Option<String> {
    if block.is_empty() {
        return Some("is empty: it holds no units".to_owned());
    }
    // The block of no entries, as `new` writes it for an empty list.
    if block == [0, 0] {
        return None;
    }
    let Some(entries) = block.strip_suffix(&[0, 0]) else {
        return Some("does not end in two NULs".to_owned());
    };
    let mut previous: Option<&[u16]> = None;
    for (index, entry) in entries.split(|&unit| unit == 0).enumerate() {
        let name = match name_of_entry(entry, index) {
            Ok(name) => name,
            Err(problem) => return Some(problem),
        };
        if let Some(problem) = previous.and_then(|before| order_problem(before, name, index)) {
            return Some(problem);
        }
        previous = Some(name);
    }
    None
}

/// The name of the block entry `entry`, at position `index`: the part before its first `=` after its first character;
/// or what makes it no entry.
fn name_of_entry(entry: &[u16], index: usize) -> Result<&[u16], String> {
    let equals = u16::from(b'=');
    let Some((_, rest)) = entry.split_first() else {
        return Err(format!("holds an empty entry at position {index}, before its end"));
    };
    match rest.iter().position(|&unit| unit == equals) {
        Some(at) => Ok(&entry[..=at]),
        None => Err(format!("holds an entry at position {index} with no `=` after its first character")),
    }
}

/// What is wrong with the name at position `index` following the name `before` at the position before it: the same
/// name again, or one that sorts before it. `None` when it sorts after.
fn order_problem(before: &[u16], name: &[u16], index: usize) -> Option<String> {
    let previous = index - 1;
    match compare_names(before, name) {
        Ordering::Less => None,
        Ordering::Equal => Some(format!("holds the name of position {previous} again at position {index}")),
        Ordering::Greater => Some(format!(
            "holds the name at position {index} out of order, before the one at position {previous}"
        )),
    }
}

/// Refuses a `(name, value)` pair a block cannot carry.
fn check_entry(name: &[u16], value: &[u16]) -> io::Result<()> {
    let equals = u16::from(b'=');
    let problem = if name.is_empty() {
        Some("an empty name")
    } else if name[1..].contains(&equals) {
        Some("a name holding `=`")
    } else if name.contains(&0) || value.contains(&0) {
        Some("a NUL")
    } else if i32::try_from(name.len()).is_err() {
        Some("a name this long")
    } else {
        None
    };
    match problem {
        Some(problem) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("an environment block cannot carry {problem}: {}", String::from_utf16_lossy(name)),
        )),
        None => Ok(()),
    }
}

/// Whether two environment variable names are one name to Windows, as [`EnvironmentBlock`] matches them: equal
/// ordinally without regard to case over all of Unicode.
#[must_use]
pub fn same_variable_name(left: &OsStr, right: &OsStr) -> bool {
    let left: Vec<u16> = left.encode_wide().collect();
    let right: Vec<u16> = right.encode_wide().collect();
    ordinal_equal_ignore_case(&left, &right)
}

/// Whether two texts are one to Windows when it compares names or paths: equal ordinally without regard to case over
/// all of Unicode (`CompareStringOrdinal`).
pub(crate) fn ordinal_equal_ignore_case(left: &[u16], right: &[u16]) -> bool {
    compare_names(left, right) == Ordering::Equal
}

/// The order of two names as Windows orders environment names: ordinal, without regard to case.
fn compare_names(left: &[u16], right: &[u16]) -> Ordering {
    // `check_entry` refused every name whose length does not fit an `i32`; a longer name is compared by its first
    // `i32::MAX` units, which stay within it.
    let left_len = i32::try_from(left.len()).unwrap_or(i32::MAX);
    let right_len = i32::try_from(right.len()).unwrap_or(i32::MAX);
    // SAFETY: each pointer is to as many readable units as its length says, both outliving the call.
    let result = unsafe { CompareStringOrdinal(left.as_ptr(), left_len, right.as_ptr(), right_len, 1) };
    match result {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_EQUAL => Ordering::Equal,
        CSTR_GREATER_THAN => Ordering::Greater,
        // The call fails only on invalid arguments, which the lengths checked above rule out; the units' own order
        // still gives a total order.
        _ => left.cmp(right),
    }
}

/// How to start a command: the caller decides every part of it.
pub struct Launch {
    /// The program file, as an absolute path: `CreateProcessW` runs it as named and searches no folder for it. A
    /// `.cmd` or `.bat` file is refused; the caller runs one through cmd.exe itself.
    pub application: PathBuf,
    /// The command line, as the program reads it, without a terminating NUL.
    pub command_line: Vec<u16>,
    /// The working folder.
    pub directory: PathBuf,
    /// The command's whole environment.
    pub environment: EnvironmentBlock,
    /// Where the command's stdin comes from and its stdout and stderr go.
    pub output: LaunchOutput,
    /// The priority class to create the command in; with `None` it gets `NORMAL`, or this process's class when that is
    /// below normal or idle, as `CreateProcessW` gives a command no class is asked for.
    pub priority: Option<PriorityClass>,
}

/// Where a command's stdin comes from and its stdout and stderr go.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchOutput {
    /// stdin and stdout each a new pipe whose other end this process keeps ([`Suspended::take_pipes`]), and stderr
    /// this process's own stderr as it stands when the command is created, or `NUL` when this process has none: the
    /// command's stderr lines reach whatever this process's own lines reach.
    Piped,
    /// stdin from `NUL`, and stdout and stderr each a new pipe of a 1 MiB buffer
    /// whose read end this process keeps ([`Suspended::take_output`]): a reader that falls behind does not block the
    /// command at once on a full pipe.
    Pipes,
}

/// The buffer asked for each pipe of a [`LaunchOutput::Pipes`] launch: 1 MiB.
const OUTPUT_PIPE_BUFFER: u32 = 1 << 20;

/// This process's ends of a command's pipes, as its launch made them.
#[derive(Debug)]
pub(crate) enum ChildEnds {
    /// A [`LaunchOutput::Piped`] launch's stdin and stdout.
    Piped(StdioPipes),
    /// A [`LaunchOutput::Pipes`] launch's stdout and stderr read ends, in that order.
    Output(File, File),
}

/// This process's ends of the pipes of a command launched with [`LaunchOutput::Piped`]; neither is inheritable.
#[derive(Debug)]
pub struct StdioPipes {
    /// The write end of the command's stdin: the command reads to its end once this is dropped.
    pub stdin: File,
    /// The read end of the command's stdout, which reaches its end once every process holding the write end has closed
    /// it or exited.
    pub stdout: File,
}

/// A priority class a command can be created in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PriorityClass {
    /// `BELOW_NORMAL_PRIORITY_CLASS`.
    BelowNormal,
    /// `HIGH_PRIORITY_CLASS`.
    High,
}

impl PriorityClass {
    /// The creation flag that asks for the class.
    fn flag(self) -> PROCESS_CREATION_FLAGS {
        match self {
            PriorityClass::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS,
            PriorityClass::High => HIGH_PRIORITY_CLASS,
        }
    }
}

/// Why a command was not started, or not put in its job and resumed.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// `CreateProcessW`, or `CreateProcessAsUserW` for a command given a [`crate::RestrictedToken`], refused the
    /// command: the program is missing or cannot run, or the token is refused. Its text is the system's message
    /// alone, as the gate's `could not start` line prints it.
    #[error("{message}")]
    CreateProcess {
        /// The Win32 error code.
        code: u32,
        /// The system's message for `code`, as [`crate::win32_message`] gives it.
        message: String,
    },
    /// Any other step failed: checking the launch, opening a handle for the command, building its attributes,
    /// putting it in the job or resuming it.
    #[error("{operation}: {}", os_message(.error))]
    Setup {
        /// What was being done, such as `open X:\out.log`.
        operation: String,
        /// The system's error, or of kind [`io::ErrorKind::InvalidInput`] for a launch refused before any call.
        error: io::Error,
    },
}

/// The system's message for `error`, without the `(os error N)` suffix its own text carries.
fn os_message(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => win32_message(code.cast_unsigned()),
        None => error.to_string(),
    }
}

/// A [`LaunchError::Setup`] of `operation` with `error`.
pub(crate) fn setup(error: io::Error, operation: &str) -> LaunchError {
    LaunchError::Setup {
        operation: operation.to_owned(),
        error,
    }
}

/// A launch refused before any call, for `problem`.
pub(crate) fn refused(problem: String) -> LaunchError {
    setup(io::Error::new(io::ErrorKind::InvalidInput, problem), "check the launch")
}

impl Launch {
    /// Creates the command suspended, in its working folder with its environment and priority class, sharing this
    /// process's console and process group, so a console Ctrl+C reaches it as it reaches this process. With
    /// [`LaunchOutput::Piped`] its stdin and stdout are the command's ends of two new pipes, whose other ends the
    /// returned [`Suspended`] holds until [`Suspended::take_pipes`] takes them, and its stderr a copy of this process's
    /// own. With [`LaunchOutput::Pipes`] its stdin is `NUL` and its stdout and stderr the command's ends of two new
    /// pipes of a 1 MiB buffer each, whose read ends the returned [`Suspended`] holds until [`Suspended::take_output`]
    /// takes them. Whichever the output, it inherits its three stdio handles and no other.
    /// This process's own handles to them are never inheritable: the command inherits copies
    /// open only while the spawn lock is held, so no process started meanwhile through [`crate::spawn`] or another
    /// launch inherits them. It is created with the desktop-app policy
    /// `PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_DISABLE_PROCESS_TREE`, as the PowerShell gate creates it: Microsoft's
    /// documentation says only that it matters to a Win32 app packaged through the Desktop Bridge, whose child
    /// processes it keeps inside the desktop app runtime environment, a policy its descendants inherit.
    ///
    /// # Errors
    ///
    /// [`LaunchError::CreateProcess`] when `CreateProcessW` fails; [`LaunchError::Setup`] when the launch is refused
    /// (an application that is relative or a batch file, or a NUL in the application, command line or working folder)
    /// or a handle or the attribute list cannot be made.
    pub fn start_suspended(&self) -> Result<Suspended, LaunchError> {
        self.create(None)
    }

    /// Creates the command suspended as [`Launch::start_suspended`] does, but on `desktop` (`lpDesktop` its
    /// [`HiddenDesktop::full_name`]), so a window it opens is not seen, nor one of a process it starts that names no
    /// desktop: such a process inherits this one's. It inherits its three stdio handles, a handle to the desktop with
    /// `DESKTOP_READOBJECTS` access alone, and no other: it holds the desktop open from its creation on, so this
    /// process may drop `desktop` as soon as this returns, through a handle that holds no right to switch to it.
    ///
    /// It shares this process's console when there is one, so a console Ctrl+C still reaches it. When this process has
    /// none, it gets a windowless console of its own (`CREATE_NO_WINDOW`): Windows would else make it one whose window
    /// can open on the visible desktop, whatever desktop the command is on. For the same reason a descendant that asks
    /// for a console of its own (`CREATE_NEW_CONSOLE`) is not kept off the visible desktop by this launch.
    ///
    /// # Errors
    ///
    /// As [`Launch::start_suspended`].
    pub fn start_suspended_on(&self, desktop: &HiddenDesktop) -> Result<Suspended, LaunchError> {
        self.create(Some(desktop))
    }

    /// Creates the command suspended, on `desktop` or, for `None`, on this process's own.
    fn create(&self, desktop: Option<&HiddenDesktop>) -> Result<Suspended, LaunchError> {
        check_launch(&self.command_line, &self.application, &[("working folder", self.directory.as_path())])?;
        let (pipes, (input, output, errors)) = match &self.output {
            LaunchOutput::Piped => {
                let (input, stdin) = pipe_to_child("stdin")?;
                let (stdout, output) = pipe_from_child("stdout")?;
                (ChildEnds::Piped(StdioPipes { stdin, stdout }), (input, output, own_stderr()?))
            }
            LaunchOutput::Pipes => {
                let input = nul(GENERIC_READ)?;
                let (stdout, output) = pipe_from_child_sized("stdout", OUTPUT_PIPE_BUFFER)?;
                let (stderr, errors) = pipe_from_child_sized("stderr", OUTPUT_PIPE_BUFFER)?;
                (ChildEnds::Output(stdout, stderr), (input, output, errors))
            }
        };
        let creation = Creation {
            application: &self.application,
            command_line: &self.command_line,
            directory: &self.directory,
            environment: &self.environment,
            token: None,
        };
        let others: Vec<(&OwnedHandle, Option<u32>)> = desktop.iter().map(|desktop| (desktop.owned(), Some(DESKTOP_READOBJECTS))).collect();
        let inherited = Inherited {
            stdio: [&input, &output, &errors],
            others: &others,
        };
        let policy = PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_DISABLE_PROCESS_TREE;
        let console = desktop.map_or(0, |_| hidden_console_flag(&console_processes()));
        let mut suspended = create_inheriting_on(
            &creation,
            self.priority.map_or(0, PriorityClass::flag) | console,
            &inherited,
            DesktopPolicy::Required(policy),
            desktop.map(HiddenDesktop::full_name),
        )?;
        // The command holds its own copies of its ends now; with these closed, each pipe ends when the command's does.
        drop((input, output, errors));
        suspended.pipes = Some(pipes);
        Ok(suspended)
    }
}

/// The creation flag that keeps the console of a command on a hidden desktop out of sight, given the processes on this
/// process's console: `CREATE_NO_WINDOW` when there are none, so no console for the command to share, else none, as the
/// flag would take the command off the shared console.
fn hidden_console_flag(on_console: &[u32]) -> PROCESS_CREATION_FLAGS {
    if on_console.is_empty() { CREATE_NO_WINDOW } else { 0 }
}

/// A copy of this process's stderr handle, never inheritable, or a handle to `NUL` when this process has no stderr.
fn own_stderr() -> Result<OwnedHandle, LaunchError> {
    let operation = "copy this process's stderr for the command";
    // SAFETY: `GetStdHandle` takes no pointers.
    let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if stderr.is_null() || stderr == INVALID_HANDLE_VALUE {
        return nul(GENERIC_WRITE);
    }
    let mut copy: HANDLE = std::ptr::null_mut();
    // SAFETY: both process handles are this process's pseudo-handle, which is always open; the std handle stays open
    // for the whole call, as nothing in this crate closes it, and `copy` is writable. The copy is not inheritable.
    let copied = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            stderr,
            GetCurrentProcess(),
            &raw mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if copied == 0 {
        return Err(setup(io::Error::last_os_error(), operation));
    }
    // SAFETY: a success is a fresh handle nothing else owns.
    unsafe { own_handle(copy) }.map_err(|error| setup(error, operation))
}

/// Whether `CreateProcessW` would run `path` through cmd.exe: its name, less the trailing dots and spaces Windows
/// drops, ends in `.cmd` or `.bat`, in any case.
pub(crate) fn is_batch(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = name.to_string_lossy();
    Path::new(name.trim_end_matches(['.', ' ']))
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat"))
}

/// The size of `T`, as a Win32 struct's size field holds it.
#[expect(clippy::cast_possible_truncation, reason = "a Win32 struct is far smaller than 4 GiB")]
pub(crate) fn struct_size<T>() -> u32 {
    size_of::<T>() as u32
}

/// The string as a NUL-terminated UTF-16 buffer.
pub(crate) fn wide_os(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

/// A handle to `path`, never inheritable, open to every process for reading, writing and deleting.
pub(crate) fn open_shared(
    path: &Path,
    access: u32,
    disposition: FILE_CREATION_DISPOSITION,
    flags: FILE_FLAGS_AND_ATTRIBUTES,
) -> Result<OwnedHandle, LaunchError> {
    let name = wide_os(path.as_os_str());
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    // SAFETY: `name` is NUL-terminated and outlives the call; no security attributes are passed, so the handle is not
    // inheritable, and no template file is passed.
    let handle = unsafe { CreateFileW(name.as_ptr(), access, share, std::ptr::null(), disposition, flags, std::ptr::null_mut()) };
    if handle == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        return Err(setup(error, &format!("open {}", path.display())));
    }
    // SAFETY: a success is a fresh handle nothing else owns.
    unsafe { own_handle(handle) }.map_err(|error| setup(error, &format!("open {}", path.display())))
}

/// A handle to `NUL` with `access`, never inheritable, open to every process for reading, writing and deleting.
pub(crate) fn nul(access: u32) -> Result<OwnedHandle, LaunchError> {
    open_shared(Path::new("NUL"), access, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL)
}

/// Refuses a handle that is not to a disk file, is to a reparse point, or is to a file with more than one name, with an
/// error that carries no system error code; a handle whose file cannot be inspected is the system's error, its code
/// kept. The caller keeps `handle` open for the whole call.
pub(crate) fn check_plain_file(handle: HANDLE) -> io::Result<()> {
    // SAFETY: the call reads no memory through the handle; one that is not open makes it fail.
    let kind = unsafe { GetFileType(handle) };
    if kind == FILE_TYPE_UNKNOWN {
        // A type the system does not know and a call that failed both read as unknown; only the failure leaves an
        // error other than NO_ERROR behind.
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(0) {
            return Err(error);
        }
    }
    if kind != FILE_TYPE_DISK {
        return Err(io::Error::other(format!("not a disk file (file type {kind})")));
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for the whole call and `info` is a writable `BY_HANDLE_FILE_INFORMATION`.
    if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("a reparse point, not a plain file"));
    }
    if info.nNumberOfLinks != 1 {
        return Err(io::Error::other(format!("a file with {} names, not one", info.nNumberOfLinks)));
    }
    Ok(())
}

/// A command created suspended: it has not run a single instruction until [`Suspended::assign_and_resume`]. Dropped
/// without that, it is terminated with exit code 1, so a gate that fails before the resume leaves no suspended process.
/// A caller that can say a failure to end it calls [`Suspended::end`] instead; a drop that cannot end it reports that
/// only through the [`EndReport`] an adopted command was given.
pub struct Suspended {
    /// The process, until [`Suspended::assign_and_resume`] takes it.
    pub(crate) process: Option<OwnedHandle>,
    pub(crate) thread: OwnedHandle,
    pub(crate) pid: u32,
    /// This process's ends of the command's pipes, for a [`LaunchOutput::Piped`] or [`LaunchOutput::Pipes`] launch,
    /// until taken.
    pub(crate) pipes: Option<ChildEnds>,
    /// What the launch could not give the command, for the caller to log: set when a desktop-app policy it only
    /// wanted could not be set, and the command was created without it.
    pub(crate) note: Option<String>,
    /// Where a drop that could not end the command says so: the report [`Suspended::adopt`] was given; `None` for a
    /// command this crate created.
    pub(crate) end_report: Option<EndReport>,
}

/// Where a dropped [`Suspended::adopt`]ed command that could not be ended reports it, with its pid and the system's
/// error: the caller's own console, such as the box's line writer, since a drop has no caller to return it to.
pub type EndReport = Box<dyn FnOnce(u32, io::Error) + Send>;

/// How long ending a never-run command waits to see it ended when the terminate is refused, before it says the
/// command could not be ended.
pub(crate) const UNSTARTED_END_WAIT: Duration = Duration::from_secs(1);

impl Suspended {
    /// Takes a suspended process another process created, from its process handle and the handle of its first thread,
    /// as [`crate::RemoteProcess::pull`] copies them out, once both are checked to carry the access it needs and to
    /// stand for the process `pid`: the process's id (`GetProcessId`) and its thread's (`GetProcessIdOfThread`) must
    /// both be `pid`. From here it is as a command this crate created: dropped before [`Suspended::assign_and_resume`],
    /// it is terminated with exit code 1, and a terminate that fails is given to `end_report`.
    ///
    /// Adopting arms that terminate, so it is called only once every check of who the process is has passed: its
    /// parent, its creation time, its session, its image, a first thread suspended exactly once, and its being in no
    /// job. A process that fails any of those is never adopted, so it is never ended through these handles. The
    /// process handle needs
    /// `PROCESS_TERMINATE`, `PROCESS_SET_QUOTA`, `PROCESS_QUERY_LIMITED_INFORMATION` and `SYNCHRONIZE`, and the thread
    /// handle `THREAD_SUSPEND_RESUME` and `THREAD_QUERY_LIMITED_INFORMATION`, as the handles `CreateProcessW` returns
    /// have; the access each was granted is read with `NtQueryObject`.
    ///
    /// # Errors
    ///
    /// An [`AdoptError`] holding both handles, unchanged, when either lacks an access it needs, when either id or
    /// either handle's access cannot be read, or when an id is not `pid`: nothing is ended, and the caller decides what
    /// becomes of the process. A missing access or a wrong id is of kind [`io::ErrorKind::InvalidInput`].
    pub fn adopt(
        process: std::os::windows::io::OwnedHandle,
        thread: std::os::windows::io::OwnedHandle,
        pid: u32,
        end_report: EndReport,
    ) -> Result<Suspended, AdoptError> {
        use std::os::windows::io::{AsHandle, FromRawHandle, IntoRawHandle};

        if let Err(why) = check_adopted(process.as_handle(), thread.as_handle(), pid) {
            return Err(AdoptError { process, thread, why });
        }
        let (process, thread) = (process.into_raw_handle(), thread.into_raw_handle());
        // SAFETY: `into_raw_handle` gave up the std guards' ownership, so each new guard alone owns its open handle; a
        // guard refused gives its handle back to a std guard below, unclosed.
        let owned = unsafe { (own_handle(process), own_handle(thread)) };
        match owned {
            (Ok(process), Ok(thread)) => Ok(Suspended {
                process: Some(process),
                thread,
                pid,
                pipes: None,
                note: None,
                end_report: Some(end_report),
            }),
            (process_guard, thread_guard) => {
                // A guard that was made is never dropped, so both handles go back to the caller unclosed.
                let _unclosed = std::mem::ManuallyDrop::new((process_guard, thread_guard));
                let why = io::Error::other("a handle that passed the checks was refused as a guard's");
                // SAFETY: both handles are as the caller gave them, and no guard owns them any more.
                let (process, thread) = unsafe {
                    (
                        std::os::windows::io::OwnedHandle::from_raw_handle(process),
                        std::os::windows::io::OwnedHandle::from_raw_handle(thread),
                    )
                };
                Err(AdoptError { process, thread, why })
            }
        }
    }

    /// Whether the command is in `job`, or in a job nested inside it (`IsProcessInJob` on that job alone, not any job).
    ///
    /// # Errors
    ///
    /// The system's error when that cannot be read, or an error when the process was already taken.
    pub fn in_job(&self, job: &Job) -> io::Result<bool> {
        let Some(process) = &self.process else {
            return Err(io::Error::other("the process was already taken"));
        };
        job.holds(process)
    }

    /// The command's process id.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// What the launch could not give the command, for the caller to log: `Some` when a [`crate::PipedLaunch`] could
    /// not set the desktop-app policy, which needs Windows 10 1703 or later, and created the command without it.
    #[must_use]
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// This process's ends of the command's stdin and stdout: `Some` once for a [`LaunchOutput::Piped`] launch, else
    /// `None`. Ends not taken close when the command is resumed or dropped.
    pub fn take_pipes(&mut self) -> Option<StdioPipes> {
        match self.pipes.take() {
            Some(ChildEnds::Piped(pipes)) => Some(pipes),
            other => {
                self.pipes = other;
                None
            }
        }
    }

    /// This process's read ends of the command's stdout and stderr, in that order: `Some` once for a
    /// [`LaunchOutput::Pipes`] launch, else `None`. Ends not taken close when the command is resumed or dropped.
    pub fn take_output(&mut self) -> Option<(File, File)> {
        match self.pipes.take() {
            Some(ChildEnds::Output(stdout, stderr)) => Some((stdout, stderr)),
            other => {
                self.pipes = other;
                None
            }
        }
    }

    /// Puts the command in `job`, then lets it run, so what it starts runs in the job (but see the module doc for a
    /// packaged desktop app).
    ///
    /// # Errors
    ///
    /// [`LaunchError::Setup`] when the command cannot be put in the job or resumed; it is terminated with exit code 1
    /// first.
    pub fn assign_and_resume(self, job: &Job) -> Result<Running, LaunchError> {
        self.assign(job)?;
        self.resume()
    }

    /// Puts the command in `job`, still suspended; [`Suspended::resume`] lets it run.
    ///
    /// # Errors
    ///
    /// [`LaunchError::Setup`] when the command cannot be put in the job; it is terminated with exit code 1 once dropped.
    pub fn assign(&self, job: &Job) -> Result<(), LaunchError> {
        let Some(process) = &self.process else {
            return Err(setup(io::Error::other("the process was already taken"), "put the command in its job"));
        };
        let named = match job.name() {
            "" => "the job".to_owned(),
            name => format!("the job {name}"),
        };
        job.assign(process, self.pid)
            .map_err(|error| setup(error, &format!("put the command in {named}")))
    }

    /// Lets the command run, once [`Suspended::assign`] has put it in its job.
    ///
    /// # Errors
    ///
    /// [`LaunchError::Setup`] when the command cannot be resumed, or when its thread was not suspended exactly once,
    /// so the resume did not let it run (or it ran already); it is terminated with exit code 1 first.
    pub fn resume(mut self) -> Result<Running, LaunchError> {
        let Some(process) = self.process.take() else {
            return Err(setup(io::Error::other("the process was already taken"), "resume the command"));
        };
        // SAFETY: the thread handle is open for the whole call, with the `THREAD_SUSPEND_RESUME` access a created
        // thread's handle has.
        let error = match unsafe { ResumeThread(self.thread.raw()) } {
            1 => return Ok(Running { process, pid: self.pid }),
            u32::MAX => io::Error::last_os_error(),
            count => io::Error::other(format!("the command's thread had a suspend count of {count}, not 1")),
        };
        let ended = end_unstarted(&process, UNSTARTED_END_WAIT);
        Err(setup(with_end(error, ended), "resume the command"))
    }

    /// Ends the command, which never ran, with exit code 1, and says whether it ended: what a drop does, for a caller
    /// that reports the failure itself. A terminate that is refused waits up to `bound` to see the command ended; one
    /// found ending already counts as ended at once.
    ///
    /// # Errors
    ///
    /// An error when the process was already taken; the system's error, its code kept, when the terminate is refused
    /// and the command has not ended within `bound`: it stays suspended, never having run.
    pub fn end(mut self, bound: Duration) -> io::Result<()> {
        let Some(process) = self.process.take() else {
            return Err(io::Error::other("the process was already taken"));
        };
        end_unstarted(&process, bound)
    }

    /// Gives up the command without ending it or closing its process and thread handles, and returns its pid and the
    /// raw values of those two handles, for a process that hands them to another: the desktop helper, whose copies the
    /// box takes with `DUPLICATE_CLOSE_SOURCE`. It also returns a copy of the process handle, with the same access and
    /// never inheritable, which this process keeps: the other process's take does not close it, so it still names the
    /// command when this process must end it. The command stays suspended. This process's ends of its pipes, when not
    /// taken, are closed, as a resume closes them.
    ///
    /// The caller owns both raw handles from here. Once it has handed them on, it must never use the values again, not
    /// even to close them: after the other process closes them, they may name other objects of this process.
    ///
    /// # Errors
    ///
    /// An error when the process was already taken, which ends nothing; or the system's error when the process handle
    /// cannot be copied, the command then ended with exit code 1, as a drop ends it. Nothing is given up either way.
    pub fn release(mut self) -> io::Result<Released> {
        let Some(process) = self.process.take() else {
            return Err(io::Error::other("the process was already taken"));
        };
        // SAFETY: the guard keeps the handle open for as long as the borrow lives, which ends in this statement.
        let kept_process = match unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(process.raw()) }.try_clone_to_owned() {
            Ok(kept_process) => kept_process,
            Err(error) => {
                // Held again, so the drop of `self` ends the command.
                self.process = Some(process);
                return Err(error);
            }
        };
        let process = std::mem::ManuallyDrop::new(process).raw();
        let mut released = std::mem::ManuallyDrop::new(self);
        released.pipes = None;
        released.note = None;
        released.end_report = None;
        Ok(Released {
            pid: released.pid,
            process,
            thread: released.thread.raw(),
            kept_process,
        })
    }
}

/// A command [`Suspended::release`] gave up, suspended and unended: what the process that hands it on needs.
#[derive(Debug)]
#[must_use = "dropping it leaks the command's handles and leaves the command suspended for good"]
pub struct Released {
    /// The command's process id.
    pub pid: u32,
    /// The raw value of the command's process handle, which the caller owns and hands on.
    pub process: RawHandle,
    /// The raw value of the handle of the command's first thread, which the caller owns and hands on.
    pub thread: RawHandle,
    /// A copy of the command's process handle, with the same access, that this process keeps whatever becomes of
    /// `process`: the handle to end the command through when the process it was handed to never takes it.
    pub kept_process: std::os::windows::io::OwnedHandle,
}

/// A refused [`Suspended::adopt`]: the two handles it was given, open and unchanged, and why they were refused.
/// Nothing was ended.
#[derive(Debug)]
pub struct AdoptError {
    /// The process handle, as it was given.
    pub process: std::os::windows::io::OwnedHandle,
    /// The thread handle, as it was given.
    pub thread: std::os::windows::io::OwnedHandle,
    /// Why the handles were refused.
    pub why: io::Error,
}

impl std::fmt::Display for AdoptError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the suspended process was not adopted: {}", self.why)
    }
}

impl std::error::Error for AdoptError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.why)
    }
}

/// Refuses a process handle and a thread handle that do not both stand for the process `pid`: the process's id
/// (`GetProcessId`) and the id of the thread's process (`GetProcessIdOfThread`) must both be `pid`.
fn check_adopted(process: std::os::windows::io::BorrowedHandle<'_>, thread: std::os::windows::io::BorrowedHandle<'_>, pid: u32) -> io::Result<()> {
    check_access(process, ADOPTED_PROCESS_ACCESS, "process")?;
    check_access(thread, ADOPTED_THREAD_ACCESS, "thread")?;
    let of_process = crate::pid_of_process(process)?;
    let of_thread = crate::pid_of_thread(thread)?;
    if of_process != pid || of_thread != pid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("the process handle is of pid {of_process} and the thread handle of a thread of pid {of_thread}, not both of pid {pid}"),
        ));
    }
    Ok(())
}

/// The access an adopted process handle needs: to end the process, put it in a job, query it and wait for it.
const ADOPTED_PROCESS_ACCESS: u32 = PROCESS_TERMINATE | PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;

/// The access an adopted thread handle needs: to resume the thread and read its process's id.
const ADOPTED_THREAD_ACCESS: u32 = THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION;

/// Refuses the `what` handle `handle` unless it was granted every right of `needed`, as `NtQueryObject` reads them.
fn check_access(handle: std::os::windows::io::BorrowedHandle<'_>, needed: u32, what: &str) -> io::Result<()> {
    let missing = needed & !crate::adopt::granted_access(handle)?;
    if missing != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("the {what} handle lacks the access 0x{missing:x} of the 0x{needed:x} an adopted command needs"),
        ));
    }
    Ok(())
}

impl Drop for Suspended {
    fn drop(&mut self) {
        if let Some(process) = &self.process
            && let Err(error) = end_unstarted(process, UNSTARTED_END_WAIT)
            && let Some(report) = self.end_report.take()
        {
            report(self.pid, error);
        }
    }
}

/// Ends a command that never ran with exit code 1. A command that has ended already, or is ending already, is no
/// failure at once; one whose terminate is refused waits up to `bound` to see it ended, as one being ended by another
/// does.
///
/// # Errors
///
/// The system's error, its code kept, when the terminate is refused and the command has not ended within `bound`: it
/// stays suspended, never having run. When the wait to see it ended fails too, an error of the refusal's kind that
/// holds both errors' texts.
pub(crate) fn end_unstarted(process: &OwnedHandle, bound: Duration) -> io::Result<()> {
    // A process found ending already counts as ended at once.
    let Err(refused) = crate::tree::terminate_process(process.raw(), 1) else {
        return Ok(());
    };
    match crate::event::signalled_within(process, bound) {
        Ok(true) => Ok(()),
        Ok(false) => Err(refused),
        Err(waited) => Err(io::Error::new(
            refused.kind(),
            format!("{refused}, and the wait to see it ended failed: {waited}"),
        )),
    }
}

/// Ends the never-run command `pid` when the handle `CreateProcessW` returned for it could not be owned. The caller
/// keeps the command's thread handle open meanwhile, so the pid cannot name another process.
///
/// # Errors
///
/// The system's error when the command cannot be opened to end it, or as [`end_unstarted`] fails.
pub(crate) fn end_unstarted_by_id(pid: u32) -> io::Result<()> {
    // SAFETY: `OpenProcess` takes no pointers. A success is a fresh handle nothing else owns.
    let process = unsafe { own_handle(OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid)) }?;
    end_unstarted(&process, UNSTARTED_END_WAIT)
}

/// `error`, with the failure to end the never-run command, `ended`, added to its text when there was one; its kind is
/// kept.
pub(crate) fn with_end(error: io::Error, ended: io::Result<()>) -> io::Error {
    match ended {
        Ok(()) => error,
        Err(end) => io::Error::new(
            error.kind(),
            format!("{error}; and the command, created suspended, could not be ended: {end}"),
        ),
    }
}

/// A command resumed in its job.
pub struct Running {
    pub(crate) process: OwnedHandle,
    pub(crate) pid: u32,
}

impl Running {
    /// The command's process id.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Waits at most `timeout` for the command to exit; its exit code once it has, `None` while it still runs.
    ///
    /// # Errors
    ///
    /// The system's error when the wait fails or the exit code cannot be read.
    pub fn wait(&self, timeout: Duration) -> io::Result<Option<u32>> {
        let process: HANDLE = self.process.raw();
        // SAFETY: the handle is open for the whole call, with the `SYNCHRONIZE` access a created process's handle has.
        match unsafe { WaitForSingleObject(process, wait_millis(timeout)) } {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => return Ok(None),
            _ => return Err(io::Error::last_os_error()),
        }
        self.exit_code().map(Some)
    }

    /// Waits at most `timeout` for the command to exit or `interrupt` to be raised; a command that has exited is
    /// [`Waited::Exited`] even when the interrupt was raised too.
    ///
    /// # Errors
    ///
    /// The system's error when the wait fails or the exit code cannot be read.
    pub fn wait_or_interrupt(&self, timeout: Duration, interrupt: Interrupt) -> io::Result<Waited> {
        // SAFETY: the handle is open for as long as `self` lives, with the `SYNCHRONIZE` access a created process's
        // handle has.
        match unsafe { wait_with(interrupt, self.process.raw(), timeout) }? {
            Woken::Signaled => self.exit_code().map(Waited::Exited),
            Woken::Interrupted => Ok(Waited::Interrupted),
            Woken::TimedOut => Ok(Waited::Running),
        }
    }

    /// The exit code of the command, which has exited.
    fn exit_code(&self) -> io::Result<u32> {
        let process: HANDLE = self.process.raw();
        let mut code = 0;
        // SAFETY: the handle is open for the whole call, with query access, and `code` is writable.
        if unsafe { GetExitCodeProcess(process, &raw mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(code)
    }
}

/// How a wait for a command that an interrupt may end ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Waited {
    /// The command exited, with this code.
    Exited(u32),
    /// The interrupt was raised while the command still ran.
    Interrupted,
    /// The command still runs.
    Running,
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose block or command cannot be made must fail loudly")]
mod tests {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::PoisonError;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, TerminateProcess, WaitForSingleObject,
    };

    use super::{CREATE_NO_WINDOW, EnvironmentBlock, Launch, LaunchOutput, hidden_console_flag, same_variable_name};
    use crate::{StoppableProcess, creation_time_of, pid_of_process, pid_of_thread, system_directory};

    /// The longest a test waits for a process to end: it never runs out unless the code is broken.
    const HANG_GUARD: Duration = Duration::from_secs(600);

    /// `text` as UTF-16 units, its NULs kept and none added.
    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn a_hidden_command_gets_a_windowless_console_when_this_process_has_none() {
        assert_eq!(hidden_console_flag(&[]), CREATE_NO_WINDOW);
    }

    #[test]
    fn a_hidden_command_shares_this_process_s_console_when_it_has_one() {
        assert_eq!(hidden_console_flag(&[4242]), 0, "this process alone on its console");
        assert_eq!(hidden_console_flag(&[4242, 77]), 0, "other processes beside it");
    }

    /// Asserts that `from_wide` refuses `block` for a reason that says `why`.
    fn assert_refused(block: &str, why: &str) {
        let refused = EnvironmentBlock::from_wide(units(block)).expect_err("the block is refused");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{block:?}: {refused}");
        assert!(refused.to_string().contains(why), "{block:?} is refused for {why:?}: {refused}");
    }

    #[test]
    fn an_environment_block_from_wide_refuses_a_block_without_a_double_nul() {
        for block in ["A=1", "A=1\0", "A=1\0B=2\0", "\0"] {
            assert_refused(block, "two NULs");
        }
    }

    #[test]
    fn an_environment_block_from_wide_refuses_a_block_with_no_units() {
        assert_refused("", "empty");
    }

    #[test]
    fn an_environment_block_from_wide_accepts_the_empty_block_new_makes() {
        let empty = EnvironmentBlock::from_wide(units("\0\0")).expect("the block of no entries is valid");

        assert_eq!(empty.as_wide(), [0, 0], "the block is kept as it is");
    }

    #[test]
    fn every_block_new_makes_reads_back_through_from_wide() {
        let lists: [&[(&str, &str)]; 6] = [
            &[],
            &[("A", "1")],
            &[("=C:", "C:\\")],
            &[("b", "2"), ("A", "1"), ("a", "3")],
            &[("Path", "C:\\x;C:\\y"), ("EMPTY", ""), ("é", "ü"), ("Z", "=")],
            &[("A", "1"), ("A", "2"), ("a", "3")],
        ];
        for list in lists {
            let vars = list.iter().map(|&(name, value)| (name.into(), value.into()));
            let made = EnvironmentBlock::new(vars).expect("the block is built");

            let read = EnvironmentBlock::from_wide(made.as_wide().to_vec());

            assert!(
                read.as_ref().is_ok_and(|read| read.as_wide() == made.as_wide()),
                "the block of {list:?} reads back as it is: {read:?}"
            );
        }
    }

    #[test]
    fn an_environment_block_from_wide_refuses_an_empty_entry() {
        assert_refused("A=1\0\0B=2\0\0", "empty entry at position 1");
        assert_refused("\0A=1\0\0", "empty entry at position 0");
    }

    #[test]
    fn an_environment_block_from_wide_refuses_an_entry_without_an_equals_sign() {
        assert_refused("A=1\0SECRET\0\0", "position 1 with no `=`");
        assert_refused("=\0\0", "position 0 with no `=`");
        let refused = EnvironmentBlock::from_wide(units("SECRET\0\0")).expect_err("the block is refused");
        assert!(!refused.to_string().contains("SECRET"), "an entry's text is not repeated: {refused}");
    }

    #[test]
    fn an_environment_block_from_wide_accepts_a_drive_entry() {
        let block = units("=C:=C:\\\0A=1\0\0");

        let accepted = EnvironmentBlock::from_wide(block.clone()).expect("a drive entry is valid");

        assert_eq!(accepted.0, block, "the block is kept as it is");
    }

    #[test]
    fn an_environment_block_from_wide_refuses_a_duplicate_name() {
        assert_refused("A=1\0a=2\0\0", "name of position 0 again at position 1");
        let refused = EnvironmentBlock::from_wide(units("SECRET=1\0secret=2\0\0")).expect_err("the block is refused");
        assert!(
            !refused.to_string().to_lowercase().contains("secret"),
            "a name is not repeated: {refused}"
        );
    }

    #[test]
    fn an_environment_block_from_wide_refuses_names_out_of_order() {
        assert_refused("B=1\0A=2\0\0", "position 1 out of order");
        assert_refused("A=1\0C=2\0b=3\0\0", "position 2 out of order");
        assert_refused("A=1\0=C:=C:\\\0\0", "position 1 out of order");
    }

    #[test]
    fn an_environment_block_from_wide_reads_back_a_block_new_made() {
        let vars = [("Path", "C:\\x"), ("=C:", "C:\\"), ("b", "2"), ("A", "1"), ("a", "3"), ("AB", "4")];
        let made = EnvironmentBlock::new(vars.map(|(name, value)| (name.into(), value.into()))).expect("the block is built");

        let read = EnvironmentBlock::from_wide(made.0.clone()).expect("a block new made is in order");

        assert_eq!(read.0, made.0, "the block is kept as it is");
    }

    /// A process handle that ends its process with exit code 1 when dropped, so a test that fails before ending the
    /// child it released leaves no suspended process behind.
    struct EndOnDrop(OwnedHandle);

    impl Drop for EndOnDrop {
        fn drop(&mut self) {
            // SAFETY: the handle is open, with the `PROCESS_TERMINATE` access a created process's handle has. A process
            // that has ended already only makes the call fail, which changes nothing.
            unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
        }
    }

    #[test]
    fn an_unstarted_process_already_ending_counts_as_ended() {
        let _alone = crate::create::tests::ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let (running, pipes) = running_waiting_cmd();
        let held = crate::test_support::ExitHeld::end_and_hold(running.pid(), 7);

        let ended = super::end_unstarted(&running.process, Duration::ZERO);

        assert!(ended.is_ok(), "a process already ending is no failure to end it: {ended:?}");
        drop(held);
        assert_eq!(
            running.wait(HANG_GUARD).expect("the wait succeeds"),
            Some(7),
            "the process ended by its held end"
        );
        drop(pipes);
    }

    #[test]
    fn end_unstarted_reports_a_refused_terminate_of_a_live_process_and_takes_an_ended_one() {
        let _alone = crate::create::tests::ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let child = suspended_cmd();
        // SAFETY: `OpenProcess` takes no pointers. A success is a fresh handle nothing else owns.
        let wait_only = unsafe { crate::own_handle(OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, child.pid())) }
            .expect("the child opens");

        let refused = super::end_unstarted(&wait_only, Duration::from_millis(10)).expect_err("a handle without PROCESS_TERMINATE cannot end it");

        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied, "{refused}");
        drop(child);
        // SAFETY: the handle is open, with `SYNCHRONIZE`; the wait is bounded.
        let waited = unsafe { WaitForSingleObject(wait_only.raw(), crate::wait_millis(HANG_GUARD)) };
        assert_eq!(waited, WAIT_OBJECT_0, "the dropped child ended");
        super::end_unstarted(&wait_only, Duration::ZERO).expect("a process that has ended already is no failure to end it");
    }

    /// cmd, created suspended to run `exit 0`, its stdin and stdout pipes held by the [`super::Suspended`].
    fn suspended_cmd() -> super::Suspended {
        let system = system_directory().expect("the system folder is read");
        Launch {
            application: system.join("cmd.exe"),
            command_line: units("cmd /d /c exit 0"),
            directory: system,
            environment: EnvironmentBlock::new(std::env::vars_os()).expect("the block is built"),
            output: LaunchOutput::Piped,
            priority: None,
        }
        .start_suspended()
        .expect("the command is created")
    }

    /// cmd waiting on stdin, running, with its pipes held open so it runs until it is ended.
    fn running_waiting_cmd() -> (super::Running, super::StdioPipes) {
        let system = system_directory().expect("the system folder is read");
        let mut child = Launch {
            application: system.join("cmd.exe"),
            command_line: units("cmd /d /c set /p line="),
            directory: system,
            environment: EnvironmentBlock::new(std::env::vars_os()).expect("the block is built"),
            output: LaunchOutput::Piped,
            priority: None,
        }
        .start_suspended()
        .expect("the command is created");
        let pipes = child.take_pipes().expect("a piped launch has pipes");
        let running = child.resume().expect("the command runs");
        (running, pipes)
    }

    #[test]
    fn end_unstarted_waits_its_bound_for_a_process_another_ends() {
        let _alone = crate::create::tests::ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let child = suspended_cmd();
        // SAFETY: `OpenProcess` takes no pointers. A success is a fresh handle nothing else owns.
        let wait_only = unsafe { crate::own_handle(OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, child.pid())) }
            .expect("the child opens");
        let process = child.process.as_ref().expect("the process is held");
        // SAFETY: `child` holds the process handle open past this statement, and the borrow ends in it.
        let terminate = EndOnDrop(
            unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(process.raw()) }
                .try_clone_to_owned()
                .expect("copied"),
        );
        let ender = std::thread::spawn(move || {
            // An end that comes once the wait below has begun is what a wait of 0 ms misses; under load the end may come
            // first, which the bounded wait takes all the same.
            std::thread::sleep(Duration::from_millis(200));
            drop(terminate);
        });

        let ended = super::end_unstarted(&wait_only, HANG_GUARD);

        ender.join().expect("the thread that ends the child does not panic");
        ended.expect("a process another ends within the bound is no failure to end it");
        drop(child);
    }

    #[test]
    fn end_ends_an_adopted_child() {
        let _alone = crate::create::tests::ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let released = suspended_cmd().release().expect("the child is released");
        let kept = EndOnDrop(released.kept_process);
        // SAFETY: `release` gave up both handles, open, and nothing else owns them now.
        let (process, thread) = unsafe {
            (
                OwnedHandle::from_raw_handle(released.process),
                OwnedHandle::from_raw_handle(released.thread),
            )
        };
        let adopted = super::Suspended::adopt(process, thread, released.pid, crate::adopt::tests::unended()).expect("the child is adopted");

        adopted.end(HANG_GUARD).expect("the adopted child is ended");

        // SAFETY: the kept handle is open, with the `SYNCHRONIZE` access a created process's handle has; the wait is
        // bounded.
        let waited = unsafe { WaitForSingleObject(kept.0.as_raw_handle(), crate::wait_millis(HANG_GUARD)) };
        assert_eq!(waited, WAIT_OBJECT_0, "the ended child is signalled");
    }

    #[test]
    fn release_gives_up_the_child_without_ending_it() {
        let _alone = crate::create::tests::ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let child = suspended_cmd();
        let watch = StoppableProcess::open(child.pid()).expect("the child opens").expect("the child exists");
        let expected_pid = child.pid();

        let released = child.release().expect("the child is released");

        // SAFETY: `release` gave up both handles, open, and nothing else owns them now.
        let (process, thread) = unsafe {
            (
                EndOnDrop(OwnedHandle::from_raw_handle(released.process)),
                OwnedHandle::from_raw_handle(released.thread),
            )
        };
        assert_eq!(released.pid, expected_pid);
        assert_eq!(pid_of_process(process.0.as_handle()).expect("the released process is read"), released.pid);
        assert_eq!(
            pid_of_thread(thread.as_handle()).expect("the released thread is read"),
            released.pid,
            "the thread handle is still open, on the child's thread"
        );
        assert_eq!(
            pid_of_process(released.kept_process.as_handle()).expect("the kept process handle is read"),
            released.pid,
            "the kept handle is the child's"
        );
        assert_eq!(
            creation_time_of(process.0.as_handle()).expect("the start is read"),
            creation_time_of(released.kept_process.as_handle()).expect("the kept start is read"),
            "the kept handle is the child's own, not another process of its pid"
        );
        assert!(
            !watch.wait(Duration::ZERO).expect("the wait succeeds"),
            "the released child was not ended"
        );
        // SAFETY: the process handle is open, with the `PROCESS_TERMINATE` access a created process's handle has.
        assert_ne!(unsafe { TerminateProcess(process.0.as_raw_handle(), 7) }, 0, "the test ends the child");
        assert!(watch.wait(HANG_GUARD).expect("the wait succeeds"), "the child ended");
        assert_eq!(
            watch.exit_code().expect("the exit code is read"),
            7,
            "ended by the test, not by the release"
        );
    }

    /// The ASCII letters a one-character environment name can be, in both cases.
    const LETTERS: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

    /// A name of one ASCII letter is the same variable name as another only when the two are the same letter in another
    /// case, whatever the character outside ASCII the other name holds: so the ASCII-only comparison the gate makes
    /// before it asks Windows refuses every name Windows would read as one of its own, and no other.
    #[test]
    fn no_character_outside_ascii_is_the_same_variable_name_as_an_ascii_letter() {
        for unit in 0x80..=0xFFFF_u32 {
            // A surrogate is not a character, so no name holds one.
            let Some(character) = char::from_u32(unit) else {
                continue;
            };
            let name = character.to_string();
            for letter in LETTERS.chars() {
                let other = letter.to_string();
                assert!(
                    !same_variable_name(OsStr::new(&name), OsStr::new(&other)),
                    "U+{unit:04X} is not the ASCII letter {letter}"
                );
            }
        }
    }
}
