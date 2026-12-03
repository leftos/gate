//! The live machine behind the state's seams: the slot mutexes by the names `gate.ps1` gives them and a
//! process's working directory from its PEB; the process table comes from the caller.

use std::io;
use std::path::PathBuf;

use jiff::Timestamp;
use proc_table::ProcessInfo;
use proc_table::win32::{OwnedHandle, open_process, read_parameters_string};
use windows_sys::Win32::System::Threading::{IsWow64Process, OpenMutexW, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ, SYNCHRONIZATION_SYNCHRONIZE};

use crate::claims::claim_started_by;
use crate::journal::{History, HistoryRun, JournalCache, ReadWindow};
use crate::model::{CwdReader, Generation, MutexProbe, StateInputs};

/// The offset of the `CurrentDirectory` path's `UNICODE_STRING` in 64-bit `RTL_USER_PROCESS_PARAMETERS`.
const PARAMS_CURRENT_DIRECTORY: usize = 0x38;

/// The slot mutexes in the session's `Local\` namespace, opened only to see that they exist.
#[derive(Clone, Copy, Debug)]
pub struct Win32MutexProbe;

/// A process's working directory, read from its PEB: 64-bit processes this user can open only.
#[derive(Clone, Copy, Debug)]
pub struct Win32CwdReader;

/// Why the live inputs could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LiveInputsError {
    /// An environment variable the state needs is unset or empty.
    #[error("the environment variable {0} is not set; Windows sets it at logon, so run from a signed-in user session")]
    MissingVariable(&'static str),
    /// The processor count the pools' default counts follow could not be read.
    #[error("could not read the processor count: {0}")]
    Processors(#[source] std::io::Error),
    /// Whether the cutover flag exists, which decides whose files are read, could not be told.
    #[error("could not tell whether the cutover flag {} exists: {source}", .path.display())]
    CutoverFlag {
        /// The cutover flag's path.
        path: PathBuf,
        /// What looking for it met.
        #[source]
        source: std::io::Error,
    },
}

/// Why the gate journal's history could not be read.
#[derive(Debug, thiserror::Error)]
pub enum LiveHistoryError {
    /// The inputs naming the journal's folder and prefix could not be read.
    #[error(transparent)]
    Inputs(#[from] LiveInputsError),
    /// A journal file exists but could not be read.
    #[error("could not read the gate journal in {dir}: {source}")]
    Journal {
        /// The folder holding the journal.
        dir: PathBuf,
        /// What the read met.
        #[source]
        source: std::io::Error,
    },
}

/// The inputs of the state of this machine now, read from its environment and its processor count.
///
/// The machine's name comes from `COMPUTERNAME`, the processor count from the processors this process may run on (as
/// .NET's `Environment.ProcessorCount` counts them), the gate's folder from `LOCALAPPDATA`, and the generation whose
/// files are read from whether `%LOCALAPPDATA%\gate\cutover.flag` exists ([`Generation::detect`]), looked for on every
/// call. The test-only `GATE_TEST_SLOT_COUNTS` and `GATE_TEST_SLOT_PREFIX` are honoured when set and not empty, in
/// either generation.
///
/// # Errors
///
/// [`LiveInputsError::MissingVariable`] when `COMPUTERNAME` or `LOCALAPPDATA` is unset or empty,
/// [`LiveInputsError::Processors`] when the processor count cannot be read, and [`LiveInputsError::CutoverFlag`] when
/// whether the flag exists cannot be told.
pub fn live_inputs() -> Result<StateInputs, LiveInputsError> {
    let machine = required_variable("COMPUTERNAME")?.to_string_lossy().into_owned();
    let local_app_data = PathBuf::from(required_variable("LOCALAPPDATA")?);
    let processors = std::thread::available_parallelism().map_err(LiveInputsError::Processors)?.get();
    let generation = Generation::detect(&local_app_data).map_err(|source| LiveInputsError::CutoverFlag {
        path: Generation::cutover_flag(&local_app_data),
        source,
    })?;
    Ok(StateInputs {
        now: Timestamp::now(),
        machine,
        processors,
        local_app_data,
        slot_counts_override: optional_variable("GATE_TEST_SLOT_COUNTS").map(PathBuf::from),
        slot_prefix: optional_variable("GATE_TEST_SLOT_PREFIX").map_or_else(String::new, |prefix| prefix.to_string_lossy().into_owned()),
        generation,
    })
}

/// The gate journal's history on this machine now, read through `cache` from the state folder of the generation
/// [`live_inputs`] gives (`%LOCALAPPDATA%\gate`, or `%LOCALAPPDATA%\gate\v1` once the cutover flag exists), with the
/// `GATE_TEST_SLOT_PREFIX` it reads. An open run's gate is live when its pid is in `processes`, the
/// caller's process snapshot, and started within 2 s of the `processStart` the journal records; a run's repository is
/// `repo_of` its folder, the caller's rule. It blocks on the file reads, so an async caller runs it on a blocking thread.
///
/// # Errors
///
/// The [`LiveInputsError`] of [`live_inputs`], or [`LiveHistoryError::Journal`] when a journal file exists but cannot
/// be read.
pub fn live_history(
    cache: &mut JournalCache,
    processes: &[ProcessInfo],
    repo_of: impl Fn(&str) -> Option<String>,
) -> Result<History, LiveHistoryError> {
    let (inputs, dir) = journal_place()?;
    cache
        .read(&dir, &inputs.slot_prefix, inputs.now, gate_is_live(processes), repo_of)
        .map_err(|source| LiveHistoryError::Journal { dir, source })
}

/// The gate journal's runs in a cutoff read's window on this machine now, read through `cache` from the state folder of
/// the generation [`live_inputs`] gives, with the `GATE_TEST_SLOT_PREFIX` it reads: every run started or ended at or
/// after `cutoff`, clamped to 7 days before the read's moment, and every run with no end whose gate is live, newest
/// first and uncapped. Covered runs are included without the history's caps. Rows are built as [`live_history`] builds
/// them, and a run's gate is live by the same rule. The read runs over the cache's 7 days: a run that took its slot more
/// than 7 days before the read is pruned and not read, even when it ended at or after the clamped cutoff. It blocks on
/// the file reads, so an async caller runs it on a blocking thread.
///
/// # Errors
///
/// The [`LiveInputsError`] of [`live_inputs`], or [`LiveHistoryError::Journal`] when a journal file exists but cannot
/// be read.
pub fn live_history_since(
    cache: &mut JournalCache,
    processes: &[ProcessInfo],
    cutoff: Timestamp,
    repo_of: impl Fn(&str) -> Option<String>,
) -> Result<Vec<HistoryRun>, LiveHistoryError> {
    let (inputs, dir) = journal_place()?;
    let window = ReadWindow { now: inputs.now, cutoff };
    cache
        .read_since(&dir, &inputs.slot_prefix, window, gate_is_live(processes), repo_of)
        .map_err(|source| LiveHistoryError::Journal { dir, source })
}

/// The live inputs, and the folder of the gate journal their generation names.
fn journal_place() -> Result<(StateInputs, PathBuf), LiveHistoryError> {
    let inputs = live_inputs()?;
    let dir = inputs.generation.state_dir(&inputs.local_app_data);
    Ok((inputs, dir))
}

/// Whether a gate the journal records is live: its pid is in `processes`, the caller's snapshot, and it started within
/// 2 s of the `processStart` the journal records.
fn gate_is_live(processes: &[ProcessInfo]) -> impl Fn(u32, &str) -> bool + '_ {
    |pid: u32, process_start: &str| {
        let Ok(recorded) = process_start.parse::<Timestamp>() else {
            return false;
        };
        processes
            .iter()
            .rfind(|process| process.pid == pid)
            .and_then(|process| process.created)
            .is_some_and(|created| claim_started_by(recorded, created))
    }
}

fn required_variable(name: &'static str) -> Result<std::ffi::OsString, LiveInputsError> {
    optional_variable(name).ok_or(LiveInputsError::MissingVariable(name))
}

/// The variable's value, or `None` when it is unset or empty, as PowerShell's `if ($env:NAME)` reads it.
fn optional_variable(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

impl CwdReader for Win32CwdReader {
    fn current_dir(&self, pid: u32) -> Option<String> {
        let process = open_process(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
        if is_wow64(&process) {
            return None;
        }
        let directory = read_parameters_string(&process, PARAMS_CURRENT_DIRECTORY)?;
        Some(trim_directory(directory))
    }
}

/// The directory without its trailing backslashes, unless it is three characters or fewer, such as `C:\`.
fn trim_directory(directory: String) -> String {
    if directory.encode_utf16().count() > 3 {
        directory.trim_end_matches('\\').to_owned()
    } else {
        directory
    }
}

impl MutexProbe for Win32MutexProbe {
    /// True unless no process holds the mutex: a name this process may not open, an elevated gate's mutex made with a
    /// DACL it cannot pass, counts as open, and so does any other failure to ask, as `gate.exe` counts them.
    fn is_open(&self, name: &str) -> bool {
        let wide: Vec<u16> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call. Only SYNCHRONIZE is asked for and the
        // handle is never waited on, so the mutex is not taken. The handle is fresh and nothing else owns it, so the guard
        // alone closes it, at once.
        let opened = unsafe { OwnedHandle::new(OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide.as_ptr())) };
        // `OpenMutexW` reports a name no process holds as `ERROR_FILE_NOT_FOUND`; the guard's check calls nothing that
        // sets the thread's last error.
        opened.is_some() || io::Error::last_os_error().kind() != io::ErrorKind::NotFound
    }
}

fn is_wow64(process: &OwnedHandle) -> bool {
    let mut wow64 = 0;
    // SAFETY: the process handle is open and `wow64` is a writable BOOL that outlives the call.
    let asked = unsafe { IsWow64Process(process.raw(), &raw mut wow64) };
    asked != 0 && wow64 != 0
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot read this process must fail loudly")]
mod tests {
    use jiff::Timestamp;
    use proc_table::win32::OwnedHandle;
    use windows_sys::Win32::Security::{
        ACL, ACL_REVISION, InitializeAcl, InitializeSecurityDescriptor, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
    };
    use windows_sys::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};

    use super::{Win32CwdReader, Win32MutexProbe, trim_directory};
    use crate::model::{CwdReader, MutexProbe};

    #[test]
    fn cwd_reader_reads_this_process_dir() {
        let expected = std::env::current_dir().expect("this process has a working directory");
        let expected = trim_directory(expected.to_string_lossy().into_owned());
        assert_eq!(Win32CwdReader.current_dir(std::process::id()), Some(expected));
    }

    #[test]
    fn cwd_reader_unknown_pid_is_none() {
        assert_eq!(Win32CwdReader.current_dir(u32::MAX), None);
    }

    #[test]
    fn mutex_probe_sees_a_held_mutex() {
        let name = format!("ops-tower-test-{}-{}", std::process::id(), Timestamp::now().as_nanosecond());
        let wide: Vec<u16> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call; null attributes are allowed. The handle
        // is fresh and nothing else owns it, so the guard alone closes it.
        let held = unsafe { OwnedHandle::new(CreateMutexW(std::ptr::null(), 0, wide.as_ptr())) }.expect("the test mutex can be created");
        assert!(Win32MutexProbe.is_open(&name));
        drop(held);
        assert!(!Win32MutexProbe.is_open(&name));
    }

    #[test]
    fn mutex_probe_counts_a_refused_mutex_as_open() {
        // An empty DACL grants no one SYNCHRONIZE, so this process's own open is refused, as an elevated gate's is.
        const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
        let name = format!("ops-tower-test-refused-{}-{}", std::process::id(), Timestamp::now().as_nanosecond());
        let wide: Vec<u16> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
        // SAFETY: the descriptor and the ACL are zeroed plain structs this test owns, initialised before use, and outlive
        // the mutex's creation, which copies them into the object; `wide` is NUL-terminated and outlives the call. The
        // handle is fresh and nothing else owns it, so the guard alone closes it.
        let held = unsafe {
            let mut acl: ACL = std::mem::zeroed();
            let mut descriptor: SECURITY_DESCRIPTOR = std::mem::zeroed();
            let descriptor_ptr = (&raw mut descriptor).cast();
            let acl_size = u32::try_from(size_of::<ACL>()).expect("an ACL header's size fits a u32");
            assert_ne!(InitializeAcl(&raw mut acl, acl_size, ACL_REVISION), 0, "the empty ACL can be made");
            assert_ne!(InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION), 0);
            assert_ne!(
                SetSecurityDescriptorDacl(descriptor_ptr, 1, &raw const acl, 0),
                0,
                "the empty DACL can be set"
            );
            let attributes = SECURITY_ATTRIBUTES {
                nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).expect("the attributes' size fits a u32"),
                lpSecurityDescriptor: descriptor_ptr,
                bInheritHandle: 0,
            };
            OwnedHandle::new(CreateMutexW(&raw const attributes, 0, wide.as_ptr()))
        }
        .expect("the refusing mutex can be created");
        // SAFETY: as in the probe; a refused open returns no handle, and a granted one is closed by the guard at once.
        let opened = unsafe { OwnedHandle::new(OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide.as_ptr())) };
        let refusal = std::io::Error::last_os_error();
        assert!(opened.is_none(), "the empty DACL refuses this process's own open");
        assert_eq!(refusal.kind(), std::io::ErrorKind::PermissionDenied, "{refusal}");

        assert!(Win32MutexProbe.is_open(&name), "a mutex this process may not open is held by someone");
        drop(held);
        assert!(!Win32MutexProbe.is_open(&name));
    }
}
