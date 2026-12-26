//! Admission before the log: the nesting and orphan refusals, the program found, the command line and `Plan` made, and
//! the log's mutex and path rules.

use std::borrow::Cow;
use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use std::{fs, io};

use gate_wire::CEILING_FILE_VARIABLE;

use gate_args::{ProgramSearch, RunRequest, Slot, Spelling, batch_command_line, batch_refusal, command_line, is_batch_target, resolve_program};
use gate_router::PinRefusal;
use gate_state::{KernelObject, StateRoot, log_hash};
use gate_win32::{AcquireError, Launch, LaunchOutput, NamedMutex, OwnedMutexGuard, PriorityClass};

use crate::answer::USAGE_STATUS;
use crate::commit;
use crate::console::Console;
use crate::environment::{
    self, BOX_JOB_VARIABLE, COMMIT_SLOT_VARIABLE, LOCAL_PARENT_VARIABLE, SLOT_HELD_VARIABLE, STAGE_HEAD_VARIABLE, STAGE_TREE_VARIABLE, Variables,
};
use crate::journal::RunJournal;
use crate::nesting::Nesting;
use crate::orphan::{self, Orphan};
use crate::remote::{self, RemoteClient};
use crate::resolve::{Environment, ResolvedRoot};
use crate::route;
use crate::slots::ThisGate;
use crate::watch;

use super::{ERROR_FILE_NOT_FOUND, GATE_FAILED, NO_REASON_GIVEN, takes_own_slot};

/// Whether a run of `request` readies its log before it is routed: not one given `--builder` or `--os`, which readies it
/// once routing accepted it ([`ended_at_route`](super::ended_at_route)), nor an `--alone` run, which readies it once its `--no-build` is
/// known to stand ([`Run::take_local`](super::Run::take_local)), so a refused run leaves an earlier log alone.
pub(super) fn readies_log_first(request: &RunRequest) -> bool {
    !request.names_builders() && !request.alone
}

/// The nesting `request` runs under, or the status of a run refused before anything is taken or written, its lines
/// said: a log inside the state root, or a gate its nesting refuses ([`refusal`]), which leaves an earlier log in
/// place. Any other nesting's lines are said once the run knows the slot it asks for
/// ([`say_nesting`]); a commit run asked for on no slot says [`commit::NO_SLOT_LINE`] now when it takes its light slot
/// itself. With the nesting, `request` as the gate runs it: a commit run on no slot runs on a light one
/// ([`commit::as_run`]), and a critical gate inside a box run runs as heavy ([`Nesting::requested`]).
pub(super) fn admitted<'r>(
    request: &'r RunRequest,
    log: &Path,
    root: &ResolvedRoot,
    environment: &Environment,
    console: &mut Console,
) -> Result<(Nesting, Cow<'r, RunRequest>), u32> {
    if log_in_state_root(log, &root.path) {
        console.err(&format!(
            "gate: the log {} is inside the gate's state folder {}",
            log.display(),
            root.path.display()
        ));
        return Err(u32::from(USAGE_STATUS));
    }
    let (request, no_slot_commit) = commit::as_run(request);
    let nesting = Nesting::read(environment, request.slot, root, request.test_seams.parent_job_trusted, console);
    if let Some(status) = refusal(&nesting, &request, root, console) {
        return Err(status);
    }
    if no_slot_commit && takes_own_slot(&nesting, false) {
        console.err(commit::NO_SLOT_LINE);
    }
    let slot = nesting.requested(request.slot);
    let request = if slot == request.slot {
        request
    } else {
        Cow::Owned(RunRequest {
            slot,
            ..request.into_owned()
        })
    };
    Ok((nesting, request))
}

/// The status of a gate of `request` the `nesting` it runs under refuses, its lines said: a critical or `--alone` gate
/// inside a commit run's hooks; an `--alone` gate under a parent whose slot covers it or refuses it or inside a box run;
/// a critical gate under a heavy or light parent's slot; and a gate given `--builder` or `--os` that a parent's slot
/// covers or that runs inside a box run, which can never route, journaled under `root` unless it runs in a box run
/// ([`journal_covered`]). `None` for a gate it lets run.
fn refusal(nesting: &Nesting, request: &RunRequest, root: &ResolvedRoot, console: &mut Console) -> Option<u32> {
    if (request.slot == Slot::Critical || request.alone) && nesting.in_commit() {
        console.err(commit::IN_COMMIT_LINE);
        return Some(u32::from(USAGE_STATUS));
    }
    if request.alone && matches!(nesting, Nesting::Covered(_) | Nesting::Refused(_) | Nesting::InBox) {
        let flag = match request.spelling {
            Spelling::Cli => "--alone",
            Spelling::Compat => "-Alone",
        };
        console.err(&format!("gate: {flag} cannot hold the machine alone from inside a gate's command"));
        return Some(u32::from(USAGE_STATUS));
    }
    if matches!(nesting, Nesting::Refused(_)) {
        say_nesting(nesting, request, console);
        return Some(u32::from(USAGE_STATUS));
    }
    if nesting.routes_as_covered()
        && let Some(refusal) = covered_refusal(request)
    {
        console.err(&refusal.line());
        journal_covered(nesting, request, &refusal, root, console);
        return Some(u32::from(USAGE_STATUS));
    }
    None
}

/// Journals the `refusal` of a gate of `request` a parent's slot covers, which ends before its run opens a journal; a gate
/// inside a box run, or one whose own start cannot be read, journals nothing.
fn journal_covered(nesting: &Nesting, request: &RunRequest, refusal: &PinRefusal, root: &ResolvedRoot, console: &mut Console) {
    if matches!(nesting, Nesting::InBox) {
        return;
    }
    let Ok(gate) = ThisGate::read(request) else {
        return;
    };
    RunJournal::open(root, &gate).write(&route::refused_event(request, refusal, None), None, console);
}

/// The refusal of a run of `request` given `--builder` or `--os` that a parent's slot covers; `None` for any other run.
fn covered_refusal(request: &RunRequest) -> Option<PinRefusal> {
    let pinned = request.builder.as_deref().map(PinRefusal::covered);
    pinned.or_else(|| route::builder_os(request).map(PinRefusal::os_covered))
}

/// The orphaned script a gate under `nesting` refuses to start under ([`orphan::orphaned_caller`]), looked for only when
/// no live parent gate holds this one: a gate a parent covers, lends to or stands beside, or one inside a box run, is
/// started by that gate's command, and a refused one has already ended.
pub(super) fn orphan_refusal(nesting: &Nesting) -> Option<Orphan> {
    match nesting {
        Nesting::Own | Nesting::Malformed(_) | Nesting::Ended { .. } | Nesting::Unbound { .. } => orphan::orphaned_caller(),
        Nesting::Covered(_) | Nesting::Refused(_) | Nesting::Under(_) | Nesting::Beside(_) | Nesting::InBox => None,
    }
}

/// Says the orphan refusal: its own line, then the line naming the walk's chain, both on stderr.
pub(super) fn say_orphan(orphan: &Orphan, console: &mut Console) {
    console.err(&orphan.line());
    console.err(&orphan.chain_line());
}

/// Says the lines of the `nesting` a gate of `request` runs under, once it is final: the line of a marker whose binding
/// could not be judged first, then the line of an ignored marker, a covering parent or a refusing one. An uncovered
/// gate says so only as it goes on to take a local slot.
pub(super) fn say_nesting(nesting: &Nesting, request: &RunRequest, console: &mut Console) {
    if let Some(line) = nesting.unjudged_line() {
        console.err(&line);
    }
    let said = match nesting {
        Nesting::Own | Nesting::Under(_) | Nesting::Beside(_) => None,
        Nesting::Malformed(_) | Nesting::Ended { .. } | Nesting::Unbound { .. } | Nesting::Covered(_) | Nesting::Refused(_) | Nesting::InBox => {
            nesting.line(request.slot, request.spelling)
        }
    };
    if let Some(line) = said {
        console.err(&line);
    }
}

/// The run's plan and its remote client, or the failure that stops it before its log is taken: the command as given,
/// and the client a routed run calls.
pub(super) fn ready(request: &RunRequest, at: &Where<'_>, console: &mut Console) -> Result<(Plan, Box<dyn RemoteClient>), NotRun> {
    let plan = Plan::prepare(request, &request.command, at, console)?;
    let client = remote::chosen(&request.test_seams).map_err(NotRun::failed)?;
    Ok((plan, client))
}

/// Takes the mutex of the log at `path` under `root` without waiting, so no two gates write one log at once; a mutex a
/// killed gate left held is taken too. Else the line saying why the run cannot go on.
pub(super) fn take_log(root: &StateRoot, path: &Path) -> Result<OwnedMutexGuard, String> {
    let name = root.object_name(KernelObject::Log {
        hash: log_hash(&path.to_string_lossy()),
    });
    let cannot = |error: io::Error| format!("gate: cannot take the mutex {name} of the log {}: {error}", path.display());
    match NamedMutex::open(&name).map_err(cannot)?.acquire_owned(Duration::ZERO) {
        Ok(guard) => Ok(guard),
        Err(AcquireError::Timeout) => Err(format!("gate: the log {} is in use by another gate", path.display())),
        Err(AcquireError::Failed(error)) => Err(cannot(error)),
    }
}

/// Whether the log at `log` (absolute and normalised) would be written inside the state root `root`: each path read
/// through the links and junctions of the folders that exist so far ([`resolved`]), the log's own name as given.
pub(super) fn log_in_state_root(log: &Path, root: &Path) -> bool {
    let log = match (log.parent(), log.file_name()) {
        (Some(folder), Some(name)) => resolved(folder).join(name),
        _ => resolved(log),
    };
    is_within(&log, &resolved(root))
}

/// `path` with the nearest of itself and its folders that can be made canonical made so, following links and
/// junctions, and the rest joined on as written; `path` as written when no part of it can be made canonical.
pub(crate) fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path;
    loop {
        // A part that cannot be made canonical, missing or not, is joined on as written, as the parts after it are.
        if let Ok(canonical) = fs::canonicalize(existing) {
            return rest.iter().rev().fold(canonical, |joined, part| joined.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// Whether `path` is `folder` or lies inside it, both absolute and normalised: `folder`'s components are the first of
/// `path`'s, each compared whole and without regard to case, as Windows compares file names.
pub(crate) fn is_within(path: &Path, folder: &Path) -> bool {
    let mut own = path.components();
    folder.components().all(|part| own.next().is_some_and(|mine| same_name(mine, part)))
}

/// Whether two path components name the same thing to Windows, which ignores case.
fn same_name(left: Component<'_>, right: Component<'_>) -> bool {
    left.as_os_str().to_string_lossy().to_lowercase() == right.as_os_str().to_string_lossy().to_lowercase()
}

/// The gate's exit status for `status`, which holds a 32-bit exit code as the signed number it is shown as.
pub(super) fn exit_status(status: i64) -> u32 {
    // Every status is an `i32` exit code or one of the gate's own small ones; the fallback still fails.
    i32::try_from(status).map_or(u32::MAX, i32::cast_unsigned)
}

/// A run that ends before it queues: its status and its line.
pub(super) struct NotRun {
    pub(super) status: u32,
    pub(super) line: String,
}

impl NotRun {
    fn failed(line: String) -> NotRun {
        NotRun {
            status: exit_status(GATE_FAILED),
            line,
        }
    }
}

/// Under which state root a planned command runs, which gate runs it, under which parent's slot, and the run's absolute
/// log path, beside which its ceiling reading is written ([`watch::ceiling_reading_path`]).
pub(super) struct Where<'a> {
    pub(super) root: &'a ResolvedRoot,
    pub(super) gate: &'a ThisGate,
    pub(super) nesting: &'a Nesting,
    pub(super) log: &'a Path,
}

/// The command as it will be started, or the start failure found before any call.
pub(super) struct Plan {
    /// The command's first word, as given.
    pub(super) word: String,
    /// The file the first word was found as, as a full path.
    pub(super) resolved: Option<String>,
    pub(super) launch: Result<Launch, String>,
    /// The words the plan was made of, which a plan made again for the same command is made of too.
    pub(super) words: Vec<OsString>,
}

/// How a found program is started.
pub(crate) enum Written {
    /// The application and its command line.
    Line(PathBuf, Vec<u16>),
    /// A batch word cmd.exe would split or expand: the refusal's line.
    Refused(String),
    /// A batch target with no cmd.exe to run it: why.
    NoShell(String),
}

impl Plan {
    /// Finds the program of `words`, writes the command line and builds the environment, in the caller's working
    /// folder.
    ///
    /// # Errors
    ///
    /// A refused batch word (status 2), or a working folder or environment the gate cannot read or pass on (status 1).
    fn prepare(request: &RunRequest, words: &[OsString], at: &Where<'_>, console: &mut Console) -> Result<Plan, NotRun> {
        Plan::prepare_without(request, words, at, Adjusted::NONE, console)
    }

    /// [`Plan::prepare`], with the command's environment `adjusted`.
    ///
    /// # Errors
    ///
    /// As [`Plan::prepare`].
    pub(super) fn prepare_without(
        request: &RunRequest,
        words: &[OsString],
        at: &Where<'_>,
        adjusted: Adjusted<'_>,
        console: &mut Console,
    ) -> Result<Plan, NotRun> {
        let Where { root, gate, nesting, log } = *at;
        let folder = std::env::current_dir().map_err(|error| NotRun::failed(format!("gate: cannot read the working directory: {error}")))?;
        // A covered gate hands on the marker of the parent whose slot its command runs under. Any other hands on its own,
        // a gate its light parent lends its slot included: that gate's marker names it as a heavy holder, so every gate
        // nested in its command runs covered by the lend.
        let marker = match nesting.covering() {
            Some(parent) => parent.marker.clone(),
            None => environment::slot_marker(request.slot.as_str(), gate, &root.root),
        };
        let variables = Variables::for_command(root, gate, &marker, &request.env);
        // A gate inside a box run hands on no marker, so a gate nested in its command is judged by the box job alone;
        // any other hands on no box job, which it ignored or was not given, so no gate nested in its command says so again.
        let variables = match nesting {
            Nesting::InBox => variables.without(SLOT_HELD_VARIABLE),
            _ => variables.without(BOX_JOB_VARIABLE),
        };
        // A commit run that hands on its own marker names it as a commit run's, so a gate in its hooks its slot covers
        // still routes ([`Nesting::under_commit`]); a gate that commit covers hands that name on with its marker. Any
        // other hands on no commit's name, so it never reaches a gate the named commit does not cover.
        let hands_on_own = nesting.covering().is_none() && !matches!(nesting, Nesting::InBox);
        let variables = if hands_on_own && gate.commit() {
            variables.with(COMMIT_SLOT_VARIABLE, &marker)
        } else if nesting.under_commit().is_some() {
            variables
        } else {
            variables.without(COMMIT_SLOT_VARIABLE)
        };
        // A `--local` gate names its own reason, so every gate nested in its command stays here saying it; any other hands
        // on the reason it inherited only under a bound parent gate, so a value left in a shell reaches no gate nested in
        // its command.
        let variables = if request.local {
            variables.with(LOCAL_PARENT_VARIABLE, request.reason.as_deref().unwrap_or(NO_REASON_GIVEN))
        } else if nesting.has_bound_parent() {
            variables
        } else {
            variables.without(LOCAL_PARENT_VARIABLE)
        };
        // Every gate names its own reading, so a command never reads the file of a gate around this one.
        let variables = variables.with(CEILING_FILE_VARIABLE, &watch::ceiling_reading_path(log).to_string_lossy());
        let variables = adjusted.applied(variables);
        let environment = variables
            .block()
            .map_err(|error| NotRun::failed(format!("gate: cannot build the command's environment: {error}")))?;
        let Some((first, rest)) = words.split_first() else {
            return Err(NotRun::failed("gate: the run has no command".to_owned()));
        };
        let word = first.to_string_lossy().into_owned();
        let program = match find_program(&word, &variables, &folder) {
            Ok(program) => program,
            Err(message) => {
                let launch = Err(message);
                return Ok(Plan {
                    word,
                    resolved: None,
                    launch,
                    words: words.to_vec(),
                });
            }
        };
        let launch = match written(&program, rest, &variables) {
            Written::Refused(line) => {
                let status = u32::from(USAGE_STATUS);
                return Err(NotRun { status, line });
            }
            Written::NoShell(message) => Err(message),
            Written::Line(application, command_line) => Ok(Launch {
                application,
                command_line,
                directory: folder,
                environment,
                output: LaunchOutput::Pipes,
                priority: priority(nesting.runs_as(request.slot), adjusted.quiet, console),
            }),
        };
        Ok(Plan {
            word,
            resolved: Some(program.to_string_lossy().into_owned()),
            launch,
            words: words.to_vec(),
        })
    }
}

/// What a plan changes past what every plan gets: the variables it leaves out of its command's environment, then the
/// ones it sets, and whether it is a plan made again that says nothing its first plan said already.
#[derive(Clone, Copy)]
pub(super) struct Adjusted<'e> {
    pub(super) withheld: &'e [&'e str],
    pub(super) set: &'e [(&'e str, &'e str)],
    pub(super) quiet: bool,
}

impl Adjusted<'_> {
    /// No change.
    pub(super) const NONE: Adjusted<'static> = Adjusted {
        withheld: &[],
        set: &[],
        quiet: false,
    };

    /// `variables` with an inherited checked `HEAD` and tree unset, so they reach only a commit's child that is given
    /// them, then the variables `withheld` unset and the variables `set` set.
    pub(super) fn applied(self, variables: Variables) -> Variables {
        let variables = variables.without(STAGE_HEAD_VARIABLE).without(STAGE_TREE_VARIABLE);
        let variables = self.withheld.iter().fold(variables, |variables, name| variables.without(name));
        self.set.iter().fold(variables, |variables, (name, value)| variables.with(name, value))
    }
}

/// The file `word` names, looked for along the command's `PATH` and `PATHEXT`, read against `folder` and made a full
/// path as Windows reads it, `.` and `..` folded; else the start failure's message.
pub(crate) fn find_program(word: &str, variables: &Variables, folder: &Path) -> Result<PathBuf, String> {
    // An unset PATH or PATHEXT has no folder or extension to try.
    let path = variables
        .get("PATH")
        .map_or_else(String::new, |value| value.to_string_lossy().into_owned());
    let pathext = variables
        .get("PATHEXT")
        .map_or_else(String::new, |value| value.to_string_lossy().into_owned());
    let folder = folder.to_string_lossy();
    let search = ProgramSearch {
        path: &path,
        pathext: &pathext,
        folder: &folder,
    };
    let found =
        resolve_program(word, &search, |candidate| Path::new(candidate).is_file()).ok_or_else(|| gate_win32::win32_message(ERROR_FILE_NOT_FOUND))?;
    std::path::absolute(&found).map_err(|error| format!("cannot make {found} a full path: {error}"))
}

/// The application and command line of `program` with the words `rest`: a batch target runs through the system
/// folder's cmd.exe, its words checked against what cmd.exe would split or expand.
pub(crate) fn written(program: &Path, rest: &[OsString], variables: &Variables) -> Written {
    let mut words: Vec<Vec<u16>> = vec![program.as_os_str().encode_wide().collect()];
    words.extend(rest.iter().map(|word| word.encode_wide().collect()));
    if !is_batch_target(&program.to_string_lossy()) {
        return Written::Line(program.to_owned(), command_line(&words));
    }
    if let Some(refusal) = batch_refusal(&words, |name| variables.is_set(name)) {
        return Written::Refused(refusal.to_string());
    }
    match gate_win32::system_directory() {
        Ok(system) => {
            let shell = system.join("cmd.exe");
            let line = batch_command_line(&shell.as_os_str().encode_wide().collect::<Vec<u16>>(), &words);
            Written::Line(shell, line)
        }
        Err(error) => Written::NoShell(format!("cannot read the system folder, which holds cmd.exe: {error}")),
    }
}

/// The priority class of a command run as `slot`: high for a critical gate and a gate under a critical parent's slot;
/// otherwise below normal, unless the gate's own class is already below normal or idle, which the command then inherits.
/// A class that cannot be read is said unless the plan is `quiet`.
fn priority(slot: Slot, quiet: bool, console: &mut Console) -> Option<PriorityClass> {
    if slot == Slot::Critical {
        return Some(PriorityClass::High);
    }
    match gate_win32::runs_below_normal() {
        Ok(true) => None,
        Ok(false) => Some(PriorityClass::BelowNormal),
        Err(error) => {
            if !quiet {
                console.err(&format!(
                    "gate: cannot read this gate's priority class, so the command runs below normal: {error}"
                ));
            }
            Some(PriorityClass::BelowNormal)
        }
    }
}
