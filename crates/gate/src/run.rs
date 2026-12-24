//! `gate run`: a log inside the state root refused, the parent gate's slot marker read and a critical gate under a heavy
//! or light one refused, a gate under an orphaned script refused, the program found and the words written into its
//! command line, a batch word refused, the log's mutex taken so no other gate writes the same log, the log readied, a
//! slot queued for and taken unless a parent's slot covers the gate, the command started in its job with its environment
//! and priority and waited for, the log completed, the failure markers scanned, the tail and the verdict line said, and
//! the slot released.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};
use std::{fs, io};

use gate_wire::stamp::{self, Tag};
use gate_wire::{CEILING_FILE_VARIABLE, build_version};

use gate_args::{
    Ceiling, ProgramSearch, RunRequest, Slot, Spelling, TestSeams, batch_command_line, batch_refusal, command_line, is_batch_target, resolve_program,
};
use gate_inputs::glob::names_tmp;
use gate_router::warm::{RecordRead, RecordState};
use gate_router::{
    BuildSettings, BuildTarget, CARRIED_INPUT, DEFAULT_OUTPUTS, LaterCandidate, MOST_LANES, Nested, PinRefusal, Place, RemoteRun, Route,
    build_settings, builds_in_place, dotnet_builds, dotnet_target, lane_key, named_tree_paths, sdk_build_target, without_no_build, work_folder_key,
};
use gate_state::{
    Estimate, FallbackReason, JournalEvent, KernelObject, RebuildOwner, RemoteTag, RoutingFacts, RunFacts, RunTrace, StageFacts, StageOutcome,
    StateRoot, Verdict, key_hash, log_hash, v1,
};
use gate_watchdog::{Cores, Hint, SlotKind, hint};
use gate_win32::{
    AcquireError, HiddenDesktop, Interrupt, Job, JobEvent, Launch, LaunchError, LaunchOutput, NamedMutex, OpenedJob, OwnedMutexGuard, PriorityClass,
    Running, StoppableProcess, Suspended,
};
use jiff::{SignedDuration, Timestamp};
use proc_table::{ProcessTree, Win32ProcessTable};
use serde_json::{Map, Value};

use crate::acquire;
use crate::answer::{self, Invoked, USAGE_STATUS};
use crate::boxside::forward::{DRAIN, Forwarders, OutputBytes, Sink, Stamping};
use crate::commit;
use crate::commit::forward::Checked;
use crate::console::Console;
use crate::covered::Covered;
use crate::durations::{
    Resolved, RunDurations, RunIdentity, Usual, ceiling_hint, expected_field, expected_line, raised_ceiling_line, resolve_ceiling, span_text,
};
use crate::environment::{
    self, BOX_JOB_VARIABLE, COMMIT_SLOT_VARIABLE, LOCAL_PARENT_VARIABLE, SLOT_HELD_VARIABLE, STAGE_HEAD_VARIABLE, STAGE_TREE_VARIABLE, Variables,
};
use crate::escaped::{self, Found, Reach, Reached, Recorded};
use crate::installed;
use crate::journal::{self, RunJournal};
use crate::late::{Late, LateOf, LateSlot};
use crate::load::{self, Measuring, When};
use crate::log::Log;
use crate::log_writer::LogWriter;
use crate::machine::{self, Machine, MachineWait, MachineWaited};
use crate::nesting::{Nesting, Parent, covers, enclosing_of};
use crate::no_build::{self, NothingBack, Unfound, Worktree};
use crate::orphan::{self, Orphan};
use crate::outputs::glob::Globs;
use crate::outputs::{stale, walk::walk_outputs};
use crate::remote::drain::{self, Drain, utc_clock};
use crate::remote::syncback::Staged;
use crate::remote::{self, KEY_WAIT_SLICE, KeyHold, KeyWait, LaneCall, RemoteCall, RemoteClient, RemoteOutcome, Split, git, hold_records};
use crate::resolve::{Environment, HANDED_OVER_VARIABLE, ResolvedRoot};
use crate::restore::{self, NotRestoring, RestorePlan};
use crate::route::{self, Placed};
use crate::slots::{self, BuilderPool, ClaimOf, LendMarker, Pool, Survey, Taken, Takes, ThisGate, epoch_ms};
use crate::stall_capture;
use crate::stopping::failure;
use crate::tailscale;
use crate::wait::{self, Arrival, Host, PoolNow, UnderParent, Wait, Waited};
use crate::warm;
use crate::watch::{self, CeilingReading, Start, Watched, Watcher, Watching};
use crate::worktree_record;

/// The status of a run the gate itself failed.
const GATE_FAILED: i64 = 1;
/// The reason a `--local` gate with no `--reason` hands its command in `GATE_LOCAL_PARENT`.
const NO_REASON_GIVEN: &str = "no --reason given";
/// The status of a command that exited 0 with a failure marker in its log.
const LOG_FAILURE: i64 = 1;
/// The status of a commit run whose child exited 0 but whose commit is not the one its stage's hooks checked, or could
/// not be checked against it ([`Run::check_commit`]).
const COMMIT_UNCHECKED: i64 = 1;
/// The status of a command that could not be started.
const NOT_STARTED: i64 = 127;
/// The exit code the job's processes are ended with when the gate stops the command.
const STOPPED: u32 = 124;
/// `STATUS_CONTROL_C_EXIT`: the status of a process Ctrl+C ended, which the gate exits with when interrupted.
pub(crate) const CONTROL_C_EXIT: u32 = 0xC000_013A;
/// The Win32 error of a file not found, which a program found nowhere is reported as.
pub(crate) const ERROR_FILE_NOT_FOUND: u32 = 2;
/// How long the gate waits for the command to end once it has terminated its job, or once a Ctrl+C came.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// The image of a console host, which the run's end never ends.
const CONSOLE_HOST_IMAGE: &str = "conhost.exe";
/// How many passes over its job the run's end makes to end what the command left there, each ending what the last
/// one's processes started meanwhile.
const END_PASSES: usize = 5;
/// The wall time under which a passed run is too short to judge its slot by, so it gets no cores line.
const HINT_MIN_WALL: Duration = Duration::from_secs(10);
/// How long a routed run waits for its worktree's work folder while another of its runs holds it, before it falls back
/// here as `busy` ([`Run::take_key`]), but a run that waits its ceiling ([`waits_its_ceiling`], [`key_limit`]); also the
/// bound of a finished local build's one waiting take of the key, which no drain marker holds off
/// ([`KeyTake::Bounded`]).
const KEY_WAIT: Duration = Duration::from_secs(90);
/// How long past its usual run time a work folder's holder may still be waited for at the key-wait bound ([`holder_ends_soon`]).
const HOLDER_GRACE: Duration = Duration::from_secs(30);
/// How long a passing build here retries the work folder's key to write its built-here record, as another write here
/// holds it for milliseconds ([`Run::try_folder_key`]).
const BRIEF_KEY_WAIT: Duration = Duration::from_secs(2);

/// How long [`Run::try_folder_key`] waits for the work folder's key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyTake {
    /// [`BRIEF_KEY_WAIT`], for a built-here write.
    Brief,
    /// [`KEY_WAIT`], bounded hard: a live drain marker does not hold it off.
    Bounded,
    /// [`KEY_WAIT`], which a live drain marker of any builder holds off.
    HeldOff,
}

/// Why [`Run::try_folder_key`] did not take the work folder's key.
enum Untaken {
    /// Another holder kept it for the whole bound, this long.
    Held(Duration),
    /// A Ctrl+C ended the take.
    Interrupted,
    /// The lock could not be opened or taken, or the drain markers probed: the line's text.
    Failed(String),
}

impl Untaken {
    /// Why, as a log line's end says it: `held for {ms} ms`, `interrupted`, or the failure's text.
    fn why(self) -> String {
        match self {
            Untaken::Held(bound) => format!("held for {} ms", bound.as_millis()),
            Untaken::Interrupted => "interrupted".to_owned(),
            Untaken::Failed(why) => why,
        }
    }
}

/// Runs `request`'s command, logging to `log` (absolute) under `root`, routing a heavy one by `environment`'s routing
/// file and git hook, saying each line as it goes; returns the gate's exit status.
///
/// The status is the command's own whole 32-bit code, 1 for a failure marker in its log or a failure of the gate after
/// it started, 124 for a command killed as stalled, timed out or past the backstop, 127 when it could not be started,
/// 0xC000013A for a Ctrl+C in the queue, before the command started, or with the command still running 5 s after it,
/// or 2 for a log inside the state root, a critical gate under a heavy or light parent's slot, a critical or `--alone`
/// gate inside a commit run's hooks, a gate started under a script whose caller is gone ([`orphan_refusal`]), a batch
/// word refused before anything was queued, a `--builder` pin or an `--os` run refused before anything was queued or
/// an `--alone` gate whose `--no-build` would be dropped ([`alone_refused`]). A run pinned with `--builder` that its
/// builder did not run, or given `--os` that no builder of that OS ran, ends with 1.
pub(crate) fn run(request: &RunRequest, log: &Path, root: &ResolvedRoot, started: &answer::Started<'_>, console: &mut Console) -> u32 {
    let answer::Started { environment, invoked } = *started;
    let (nesting, asked) = match admitted(request, log, root, environment, console) {
        Ok(admitted) => admitted,
        Err(status) => return status,
    };
    if let Some(old) = &environment.handed_over {
        console.note(&format!("gate: run handed over by gate {}", old.to_string_lossy()));
    }
    if let Some(orphan) = orphan_refusal(&nesting) {
        say_orphan(&orphan, console);
        return u32::from(USAGE_STATUS);
    }
    let request = &*asked;
    let gate = match ThisGate::read(request) {
        Ok(gate) => gate,
        Err(line) => {
            console.err(&line);
            return exit_status(GATE_FAILED);
        }
    };
    let at = Where {
        root,
        gate: &gate,
        nesting: &nesting,
        log,
    };
    let log = Log::new(log);
    let (plan, client) = match ready(request, &at, console) {
        Ok(ready) => ready,
        Err(NotRun { status, line }) => {
            console.err(&line);
            return status;
        }
    };
    // Held until the run has released its slot, so no other gate readies or writes this log meanwhile.
    let log_guard = match take_log(&root.root, log.path()) {
        Ok(guard) => guard,
        Err(line) => {
            console.err(&line);
            return exit_status(GATE_FAILED);
        }
    };
    if readies_log_first(request)
        && let Err(status) = prepare_log(&log, console)
    {
        return status;
    }
    // The request and nesting of a run here that dropped its `--no-build`, and the nesting a gate a commit run's slot
    // covers routes under, beside that run.
    let (mut heavy, mut beside) = (None, None);
    let mut run = Run {
        request,
        root,
        nesting: &nesting,
        survey: Survey::new(&gate),
        journal: RunJournal::open(root, &gate),
        gate,
        log,
        host: host(console),
        client,
        tag: None,
        routing: RoutingFacts::default(),
        sent: None,
        warm_hash: None,
        spare_folders: Vec::new(),
        cold: false,
        tailscale_read: None,
        would: None,
        staging: None,
        forwarded: None,
        arrived: epoch_ms(Timestamp::now()),
        queued_at: None,
        lent: false,
        lend: None,
        covered: None,
        late: None,
        durations: None,
        load_blocks: Vec::new(),
        here_nesting: None,
        heavy_store: Some(&mut heavy),
        trace: RunTrace::default(),
        writer: None,
        streams: None,
        rerouted_for: None,
        lane: None,
        may_reroute: false,
        restore_after: None,
        hint_after: None,
        closing: Vec::new(),
        builder_call: BuilderCall::NotEnded,
        environment,
        invoked,
        handed_over: None,
    };
    let (route, local) = match run.settle_route(environment, &mut beside, console) {
        Ok(settled) => settled,
        Err(status) => return status,
    };
    say_nesting(run.nesting, run.request, console);
    run.queue(&route, console);
    let mut hold = Hold::nothing();
    let through = panic::catch_unwind(AssertUnwindSafe(|| run.through(&route, plan, local, &mut hold, console)));
    run.after_through(through, hold, log_guard, console)
}

impl Run<'_> {
    /// Ends the run as it went `through` ([`Run::through`]), holding `hold` and the log's mutex `log_guard` until then:
    /// an ended run's end ([`Run::ended_through`]), a handed-over run's installed gate's ([`Run::hand_over`]), or a
    /// Ctrl+C's; a panic is passed on once the run's slot is released. The gate's exit status.
    fn after_through(
        mut self,
        through: thread::Result<Option<(Ended, Option<HereWords>)>>,
        hold: Hold,
        log_guard: OwnedMutexGuard,
        console: &mut Console,
    ) -> u32 {
        let status = match through {
            Ok(Some((ended, here))) => self.ended_through(hold, &ended, here, console),
            // The installed gate's run is the whole run from here: its log, its verdict and its status.
            Ok(None) => match self.handed_over.take() {
                Some(handover) => return self.hand_over(hold, log_guard, handover, console),
                None => CONTROL_C_EXIT,
            },
            Err(payload) => {
                self.after_panic(hold, console);
                panic::resume_unwind(payload);
            }
        };
        self.finish_log(console);
        self.sweep_after();
        // Held until the run has released its slot and finished its log, so no other gate readies or writes it meanwhile.
        drop(log_guard);
        status
    }
}

/// Whether a routed run's builder call ended, passing or failing its command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BuilderCall {
    /// The run made no builder call, or one that was refused or interrupted before it started.
    NotEnded,
    /// The builder ran the command to its end.
    Ended,
}

impl Run<'_> {
    /// Starts the background prune sweep ([`start_prune_sweep`]) after a run whose builder call ended, unless a Ctrl+C
    /// came or the gate runs inside a box run.
    fn sweep_after(&self) {
        let interrupted = self.host.interrupt.is_some_and(Interrupt::is_raised);
        if self.builder_call == BuilderCall::Ended && !interrupted && !matches!(self.nesting, Nesting::InBox) {
            start_prune_sweep(self.request, &self.root.path);
        }
    }

    /// The installed gate this run hands its request to after its own preflight refused the builder `outcome` names
    /// ([`RemoteOutcome::other_build`]): only when the run is no commit stage and no rerouted held-back run, no gate
    /// handed it over, no Ctrl+C came, and the installed gate's `--version` is that builder's build, which this gate's
    /// own is not. `None` in every other case, an installed gate that is missing or whose version cannot be read
    /// included; the version is read only once every other check passed.
    fn hands_over(&self, outcome: &RemoteOutcome) -> Option<HandOver> {
        if self.staging.is_some()
            || self.rerouted_for.is_some()
            || self.environment.handed_over.is_some()
            || self.host.interrupt.is_some_and(Interrupt::is_raised)
        {
            return None;
        }
        let theirs = outcome.other_build.as_deref()?;
        // A start folder that could not be read leaves nothing to start the installed gate in.
        if theirs == build_version() || self.invoked.folder.as_os_str().is_empty() {
            return None;
        }
        let installed = installed::installed_gate(self.environment)?;
        let variables: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let version = installed::local_version(&installed, &variables).ok()?;
        (version == theirs).then_some(HandOver { installed, version })
    }

    /// Hands the run to the installed gate `handover` names: journals the release of what the run still holds, then,
    /// unless a Ctrl+C came, lets the log go, drops this gate's notes and starts that gate with the words and in the
    /// folder the gate was invoked with ([`Run::invoked`]), marked with this gate's build, on this console, and waits for
    /// it. Its whole exit code; a Ctrl+C before the start ends the run as interrupted, saying so and writing the log
    /// with the notes held, and a gate that cannot be started or waited for fails it, saying so.
    fn hand_over(mut self, hold: Hold, log_guard: OwnedMutexGuard, handover: HandOver, console: &mut Console) -> u32 {
        let HandOver { installed, .. } = handover;
        self.release(hold, None, console);
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            console.err("gate: interrupted before handing the run to the installed gate");
            // Written while the log's mutex is still held, as any run's log is.
            self.finish_log(console);
            drop(log_guard);
            return CONTROL_C_EXIT;
        }
        drop(log_guard);
        // The log is the installed gate's: this gate's notes are not written.
        drop(console.take_held());
        let mut command = Command::new(&installed);
        command
            .args(&self.invoked.args)
            .current_dir(&self.invoked.folder)
            .env(HANDED_OVER_VARIABLE, build_version())
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        // The child shares this console and its group, so a Ctrl+C reaches it; this gate's handler only raises its
        // flag, so the wait goes on to the child's own end.
        match gate_win32::spawn(&mut command).and_then(|mut child| child.wait()) {
            Ok(status) => status.code().map_or(exit_status(GATE_FAILED), i32::cast_unsigned),
            Err(error) => {
                console.err(&format!("gate: cannot start the installed gate {}: {error}", installed.display()));
                exit_status(GATE_FAILED)
            }
        }
    }
}

/// How long a background prune sweep's stamp stands before a routed run starts the next sweep.
const PRUNE_SWEEP_EVERY: SignedDuration = SignedDuration::from_hours(6);
/// How far in the future a sweep stamp may be, for a clock set back a little, before it counts as stale.
const PRUNE_SWEEP_SKEW: SignedDuration = SignedDuration::from_mins(5);
/// The variable that names the state root, which the background sweep is given the run's in.
const STATE_DIR_VARIABLE: &str = "GATE_STATE_DIR";
/// The most bytes a sweep stamp is read to.
const PRUNE_SWEEP_STAMP_CAP: usize = 4096;

/// Starts the background prune sweep, `gate prune --builders --quiet` detached from this run, when its stamp under the
/// state root `state` is missing, unreadable, six hours old or more, or more than five minutes in the future, and this
/// process's job lets it break away: the stamp is written first, and removed again when the sweep cannot be started.
/// Whatever fails is dropped unsaid: the sweep never changes the run's status or output.
fn start_prune_sweep(request: &RunRequest, state: &Path) {
    if !prune_sweep_on(request) || !gate_win32::breakaway_refused().is_ok_and(|refused| !refused) {
        return;
    }
    let stamp = v1::prune_sweep_stamp_path(state);
    let now = Timestamp::now();
    if !prune_sweep_due(&stamp, now) || v1::write_prune_sweep_stamp(&stamp, &v1::PruneSweepStamp { at: now }).is_err() {
        return;
    }
    if prune_sweep_started(request, state).is_err() {
        // A stamp left would hold the next sweep back six hours for one that never ran; one that cannot be removed
        // leaves nothing more to do.
        let _ = fs::remove_file(&stamp);
    }
}

/// Whether the background sweep is due at `now` by the stamp at `path`: when it cannot be read as a stamp, or its `at`
/// is [`PRUNE_SWEEP_EVERY`] or more before `now` or more than [`PRUNE_SWEEP_SKEW`] after it.
fn prune_sweep_due(path: &Path, now: Timestamp) -> bool {
    let read = worktree_record::read_regular_within(path, PRUNE_SWEEP_STAMP_CAP)
        .ok()
        .and_then(|bytes| v1::prune_sweep_stamp(&bytes).ok());
    let Some(stamp) = read else {
        return true;
    };
    let age = now.duration_since(stamp.at);
    age >= PRUNE_SWEEP_EVERY || age < -PRUNE_SWEEP_SKEW
}

/// Starts this gate's own exe as `prune --builders --quiet` detached ([`gate_win32::start_detached`]), with this
/// process's environment and `GATE_STATE_DIR` set to `state`, in `state`, its output replacing the sweep log there;
/// its pid, or why it was not started.
fn prune_sweep_started(request: &RunRequest, state: &Path) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let output = fs::File::create(v1::prune_sweep_log_path(state)).map_err(|error| error.to_string())?;
    let mut args: Vec<OsString> = ["prune", "--builders", "--quiet"].map(OsString::from).to_vec();
    args.extend(prune_sweep_seams(request));
    let variables = std::env::vars_os()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(STATE_DIR_VARIABLE))
        .chain([(OsString::from(STATE_DIR_VARIABLE), state.as_os_str().to_owned())]);
    let block = gate_win32::EnvironmentBlock::new(variables).map_err(|error| error.to_string())?;
    gate_win32::start_detached(&exe, &args, &block, state, &output).map_err(|error| error.to_string())
}

/// Whether a routed run whose builder call ended starts the background sweep: in a gate built with the `test-seams`
/// feature, only when the run carries `--test-prune-sweep`.
#[cfg(feature = "test-seams")]
fn prune_sweep_on(request: &RunRequest) -> bool {
    request.test_seams.prune_sweep
}

/// Whether a routed run whose builder call ended starts the background sweep: always.
#[cfg(not(feature = "test-seams"))]
fn prune_sweep_on(_request: &RunRequest) -> bool {
    true
}

/// The run's remote transport seams, `--test-remote-transport` and `--test-remote-ssh`, as the sweep's own words.
#[cfg(feature = "test-seams")]
fn prune_sweep_seams(request: &RunRequest) -> Vec<OsString> {
    let mut words = Vec::new();
    if let Some(transport) = &request.test_seams.remote_transport {
        words.extend([OsString::from("--test-remote-transport"), OsString::from(transport)]);
    }
    if let Some(ssh) = &request.test_seams.remote_ssh {
        words.extend([OsString::from("--test-remote-ssh"), ssh.as_os_str().to_owned()]);
    }
    words
}

/// No seams: a gate built without the `test-seams` feature has none.
#[cfg(not(feature = "test-seams"))]
fn prune_sweep_seams(_request: &RunRequest) -> Vec<OsString> {
    Vec::new()
}

/// The machine the run waits and runs on: its processors, and the Ctrl+C handler, installed now; one that cannot be
/// installed is said, and Ctrl+C then ends the gate at once.
fn host(console: &mut Console) -> Host {
    let interrupt = Interrupt::install()
        .inspect_err(|error| {
            console.err(&format!(
                "gate: cannot install the Ctrl+C handler, so Ctrl+C ends the gate at once: {error}"
            ));
        })
        .ok();
    Host {
        processors: wait::processors(console),
        interrupt,
    }
}

/// Has `run` run the words `local` left when it dropped its `--no-build` ([`Run::local_words`]), and says the line saying
/// so: a critical run on its own critical slot ([`Run::run_as_critical`]), any other as a run here that asks for a heavy
/// slot ([`Run::run_as_heavy`]).
fn take_dropped(run: &mut Run<'_>, local: Option<&HereWords>, console: &mut Console) {
    let Some(HereWords {
        words,
        dropped: Some(reason),
        ..
    }) = local
    else {
        return;
    };
    if run.request.slot == Slot::Critical {
        run.run_as_critical(words);
    } else {
        run.run_as_heavy(words, console);
    }
    console.err(&run.dropped_line(reason));
}

/// Whether an `--alone` run whose `local` words dropped their `--no-build` ([`Run::local_words`]) is refused: it measures
/// the command as given, so it is refused before it takes a slot or readies its log, its line said.
fn alone_refused(local: Option<&HereWords>, console: &mut Console) -> bool {
    let Some(reason) = local.and_then(|here| here.dropped.as_deref()) else {
        return false;
    };
    console.err(&format!(
        "gate: refused: --no-build cannot stand: {reason}; an --alone run measures the command as given, so build first \
         (a passing local build of the project clears the record) and run it again"
    ));
    true
}

/// Whether a run of `request` readies its log before it is routed: not one given `--builder` or `--os`, which readies it
/// once routing accepted it ([`ended_at_route`]), nor an `--alone` run, which readies it once its `--no-build` is
/// known to stand ([`Run::take_local`]), so a refused run leaves an earlier log alone.
fn readies_log_first(request: &RunRequest) -> bool {
    !request.names_builders() && !request.alone
}

/// The nesting `request` runs under, or the status of a run refused before anything is taken or written, its lines
/// said: a log inside the state root, or a gate its nesting refuses ([`refusal`]), which leaves an earlier log in
/// place. Any other nesting's lines are said once the run knows the slot it asks for
/// ([`say_nesting`]); a commit run asked for on no slot says [`commit::NO_SLOT_LINE`] now when it takes its light slot
/// itself. With the nesting, `request` as the gate runs it: a commit run on no slot runs on a light one
/// ([`commit::as_run`]), and a critical gate inside a box run runs as heavy ([`Nesting::requested`]).
fn admitted<'r>(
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
    if let Some(status) = refusal(&nesting, &request, console) {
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
/// covers or that runs inside a box run, which can never route. `None` for a gate it lets run.
fn refusal(nesting: &Nesting, request: &RunRequest, console: &mut Console) -> Option<u32> {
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
        return Some(u32::from(USAGE_STATUS));
    }
    None
}

/// The refusal of a run of `request` given `--builder` or `--os` that a parent's slot covers; `None` for any other run.
fn covered_refusal(request: &RunRequest) -> Option<PinRefusal> {
    let pinned = request.builder.as_deref().map(PinRefusal::covered);
    pinned.or_else(|| route::builder_os(request).map(PinRefusal::os_covered))
}

/// The orphaned script a gate under `nesting` refuses to start under ([`orphan::orphaned_caller`]), looked for only when
/// no live parent gate holds this one: a gate a parent covers, lends to or stands beside, or one inside a box run, is
/// started by that gate's command, and a refused one has already ended.
fn orphan_refusal(nesting: &Nesting) -> Option<Orphan> {
    match nesting {
        Nesting::Own | Nesting::Malformed(_) | Nesting::Ended { .. } | Nesting::Unbound { .. } => orphan::orphaned_caller(),
        Nesting::Covered(_) | Nesting::Refused(_) | Nesting::Under(_) | Nesting::Beside(_) | Nesting::InBox => None,
    }
}

/// Says the orphan refusal: its own line, then the line naming the walk's chain, both on stderr.
fn say_orphan(orphan: &Orphan, console: &mut Console) {
    console.err(&orphan.line());
    console.err(&orphan.chain_line());
}

/// Says the lines of the `nesting` a gate of `request` runs under, once it is final: the line of a marker whose binding
/// could not be judged first, then the line of an ignored marker, a covering parent or a refusing one. An uncovered
/// gate says so only as it goes on to take a local slot.
fn say_nesting(nesting: &Nesting, request: &RunRequest, console: &mut Console) {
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
fn ready(request: &RunRequest, at: &Where<'_>, console: &mut Console) -> Result<(Plan, Box<dyn RemoteClient>), NotRun> {
    let plan = Plan::prepare(request, &request.command, at, console)?;
    let client = remote::chosen(&request.test_seams).map_err(NotRun::failed)?;
    Ok((plan, client))
}

/// Takes the mutex of the log at `path` under `root` without waiting, so no two gates write one log at once; a mutex a
/// killed gate left held is taken too. Else the line saying why the run cannot go on.
fn take_log(root: &StateRoot, path: &Path) -> Result<OwnedMutexGuard, String> {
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
fn log_in_state_root(log: &Path, root: &Path) -> bool {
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
fn exit_status(status: i64) -> u32 {
    // Every status is an `i32` exit code or one of the gate's own small ones; the fallback still fails.
    i32::try_from(status).map_or(u32::MAX, i32::cast_unsigned)
}

/// A run that ends before it queues: its status and its line.
struct NotRun {
    status: u32,
    line: String,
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
struct Where<'a> {
    root: &'a ResolvedRoot,
    gate: &'a ThisGate,
    nesting: &'a Nesting,
    log: &'a Path,
}

/// The command as it will be started, or the start failure found before any call.
struct Plan {
    /// The command's first word, as given.
    word: String,
    /// The file the first word was found as, as a full path.
    resolved: Option<String>,
    launch: Result<Launch, String>,
    /// The words the plan was made of, which a plan made again for the same command is made of too.
    words: Vec<OsString>,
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
    fn prepare_without(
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
struct Adjusted<'e> {
    withheld: &'e [&'e str],
    set: &'e [(&'e str, &'e str)],
    quiet: bool,
}

impl Adjusted<'_> {
    /// No change.
    const NONE: Adjusted<'static> = Adjusted {
        withheld: &[],
        set: &[],
        quiet: false,
    };

    /// `variables` with an inherited checked `HEAD` and tree unset, so they reach only a commit's child that is given
    /// them, then the variables `withheld` unset and the variables `set` set.
    fn applied(self, variables: Variables) -> Variables {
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

/// One run under way: what it was asked, where it journals and logs, and what it reads of the other gates.
struct Run<'a> {
    request: &'a RunRequest,
    root: &'a ResolvedRoot,
    /// The parent gate's slot the run is under, read once before it started.
    nesting: &'a Nesting,
    /// The nesting read for a gate a commit run's slot covers while it routes beside that run, which it runs under
    /// again once it falls back here ([`Run::route_beside_commit`]); `None` for every other run.
    here_nesting: Option<&'a Nesting>,
    /// Where the request and nesting of the run go once it drops its `--no-build` ([`Run::run_as_heavy`],
    /// [`Run::run_as_critical`]), which a run does at most once; `None` once it has.
    heavy_store: Option<&'a mut Option<(RunRequest, Nesting)>>,
    gate: ThisGate,
    log: Log,
    journal: RunJournal,
    survey: Survey,
    /// The machine's processors and the console interrupt, read once for the run.
    host: Host,
    /// The remote client a routed run calls.
    client: Box<dyn RemoteClient>,
    /// The remote tag of a routed run, which its journal lines and remote claim carry until its fallback.
    tag: Option<RemoteTag>,
    /// The routing facts the run's `queue`, `fallback` and `take` lines say, which its `release` line copies so the
    /// archive keeps them ([`Run::queue`], [`Run::give_up`]).
    routing: RoutingFacts,
    /// What the routing decision's patterns were asked about, set by [`Run::route`] and taken by [`Run::queue`], which
    /// writes it into [`Run::routing`].
    sent: Option<route::Sent>,
    /// The hash of the warm-up file a routed run's work folder must be warm with, which its call asks the builder for;
    /// `None` when the route asks no warmth. Set once, by [`Run::route`].
    warm_hash: Option<String>,
    /// The folders the box's clear after an interrupted command spares in the routed run's work folder, as its repo's
    /// `.gate/spare.toml` names them; none for every other run. Set once, by [`Run::route`].
    spare_folders: Vec<String>,
    /// Whether the routed run's call ran in a work tree the builder found new, its ceiling raised, which its `release`
    /// line says; false for every other run, one that fell back among them.
    cold: bool,
    /// The read of Tailscale's path to the builder a routed run's call went to, started once the call returned, which
    /// its `release` line takes if it has finished ([`Run::tailscale_path`]); `None` for a run that made no builder
    /// call.
    tailscale_read: Option<tailscale::PendingPath>,
    /// What the routing decision saw of the run, kept for a light run a critical request holds back, which asks the
    /// decision again as a heavy gate would ([`route::route_as_heavy`]). `None` for a run whose light parent lent it its
    /// slot, which never asked.
    would: Option<route::Decision>,
    /// The commit's own figures while its pre-commit stage runs on a builder ([`Run::stage`]), which the stage's call
    /// runs under in place of its remote take's; `None` at any other time.
    staging: Option<Figures>,
    /// A commit run's forwarder hooks folder and what its stage checked, from the folder's write before the child
    /// starts until the child's commit is checked ([`Run::check_commit`]); `None` for every other run.
    forwarded: Option<Forwarded>,
    /// The run's first arrival in Unix epoch milliseconds, which every ticket it writes keeps.
    arrived: u64,
    /// The moment of the run's `queue` line: the moment the local `take` of a run the full remote pool sent back counts
    /// its wait from, while every other wait counts from its own take. A light run the critical barrier held back keeps
    /// the instant of its first queue too, for its later waits here and its remote take. `None` for a run that is not
    /// routed and was not held back, and for one sent back for any other reason.
    queued_at: Option<Instant>,
    /// Whether the run's light parent lent it its slot while a critical request drained, before it queued or once it
    /// journalled `parent` as it waited, so it takes, journals and releases no slot.
    lent: bool,
    /// The lend marker of a run its light parent lent its slot, from the lend to its release, which a critical gate's
    /// drain waits for ([`LendMarker`]).
    lend: Option<LendMarker>,
    /// The covered marker of a run a parent's slot covers, from its `covered` line to its release.
    covered: Option<Covered>,
    /// The slot a run a parent's slot covers took when that parent ended as its command ran ([`Late`]), until its
    /// release.
    late: Option<LateSlot>,
    /// The durations of a run that takes a slot of its own ([`Run::open_durations`]).
    durations: Option<RunDurations>,
    /// Each block of load lines a run holding the machine alone wrote to its log ([`Run::log_load`]), which the log's
    /// tail leaves out, so they reach the log only.
    load_blocks: Vec<Vec<String>>,
    /// Where the run's time went, which its `release` line says: what the watch of a command run here found
    /// ([`Watcher::trace`]), or the parts of a routed run the client timed; empty for a run that reached neither.
    trace: RunTrace,
    /// The log's writer from the run here's start ([`Run::here`]) until the run closes it ([`Run::close_log`]).
    writer: Option<Arc<LogWriter>>,
    /// The readers of the started command's output and the consumer of its job's process events, until the run's end
    /// ends them ([`Run::end_streams`]).
    streams: Option<Streams>,
    /// The critical request whose barrier sent this light run to a builder, from its route on; `None` for every other
    /// run.
    rerouted_for: Option<u32>,
    /// The work folder of its worktree a routed run that may use the later ones took ([`Run::take_key`]), until its next
    /// take; `None` for a run that keeps to the worktree's own work folder ([`Run::keeps_one_folder`]) and every other run.
    lane: Option<Lane>,
    /// Whether a critical request holding the light run back may still send it to a builder: set by the start decision
    /// ([`Run::route`]) when it kept the run here, never when it routed it, as a run that routed and fell back here
    /// already had its turn on a builder; cleared once the run has asked, so it asks at most once.
    may_reroute: bool,
    /// The routed dotnet build that passed and brought everything back, whose target a restore here may need once the
    /// run has let its remote hold go ([`Run::restore_and_close`]); `None` for every other run.
    restore_after: Option<RoutedBuild>,
    /// What the hint of a routed run whose command failed on the builder checks once the run has let its remote hold go
    /// ([`Run::restore_and_close`]); `None` for every other run.
    hint_after: Option<HintCheck>,
    /// The verdict's closing lines, held while a restore here or a hint's check is still to run so they stay the run's
    /// last lines.
    closing: Vec<Said>,
    /// Whether the routed run's builder call ended, passing or failing its command, rather than being refused or
    /// interrupted before it started: such a run may start the background prune sweep ([`start_prune_sweep`]).
    builder_call: BuilderCall,
    /// The variables the gate read, its `LOCALAPPDATA` and handover marker among them.
    environment: &'a Environment,
    /// How the gate was started, which a handover starts the installed gate with.
    invoked: &'a Invoked,
    /// The installed gate a stale routed run hands its request to, set as its attempts end ([`Run::through`]); `None`
    /// for every other run.
    handed_over: Option<HandOver>,
}

/// A routed dotnet build that passed and brought everything back: its words, its worktree's root, the routed command's
/// ceiling and when the routed call started, from which that ceiling counts for a restore here.
struct RoutedBuild {
    words: Vec<String>,
    root: PathBuf,
    ceiling: Duration,
    started: Instant,
}

/// A line the verdict says: on stderr, or as a note on stdout ([`Console::note_out`]).
enum Said {
    Err(String),
    NoteOut(String),
}

/// Says `lines` on `console`, each as it was meant.
fn say(lines: Vec<Said>, console: &mut Console) {
    for line in lines {
        match line {
            Said::Err(line) => console.err(&line),
            Said::NoteOut(line) => console.note_out(&line),
        }
    }
}

/// What writes a started command's lines to its log: the readers of its two pipes, once started, and the thread that
/// turns its job's events into process lines.
struct Streams {
    forwarders: Option<Forwarders>,
    consumer: JoinHandle<()>,
}

/// How long the run's end waits for the members of the command's job still running to end, so each gets its exit
/// line: the rest get a `left` line, but for those a kill took off the job, which are waited for until they end (the
/// job's hang guard bounds it).
const EVENTS_WAIT: Duration = Duration::from_secs(2);

/// Starts the thread that writes each of `events` to `writer` as a process line, until the job drops its sender.
fn spawn_consumer(writer: Arc<LogWriter>, events: Receiver<JobEvent>) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name("job-events".to_owned()).spawn(move || {
        for event in events {
            let mut line = event_line(event);
            line.push('\n');
            writer.command(line.as_bytes());
        }
    })
}

/// `event` as the log's process line: a spawn stamped at the process's kernel create time, an exit at its kernel exit
/// time when known, every other line now.
fn event_line(event: JobEvent) -> String {
    let (at, text) = match event {
        JobEvent::Spawned { pid, ppid, image, at } => (stamp::local(at), stamp::spawn_text(pid, ppid, image.as_deref())),
        JobEvent::Exited { pid, code, at, ran } => {
            let ended = code.map_or(stamp::Ended::Unknown, |code| stamp::Ended::Code(i64::from(code)));
            (at.map_or_else(stamp::now, stamp::local), stamp::exit_text(pid, ended, ran))
        }
        JobEvent::Missed { pid, why } => (stamp::now(), stamp::missed_text(pid, &why)),
        JobEvent::Left { pid } => (stamp::now(), stamp::left_text(pid)),
        JobEvent::Stopped { why } => (stamp::now(), stamp::stopped_text(&why)),
    };
    stamp::stamped(&at, Tag::Gat, &text)
}

/// The pid of the process that started this gate, as the system's process table names it.
fn gate_parent_pid() -> Option<u32> {
    let me = std::process::id();
    Win32ProcessTable
        .snapshot_without_command_lines()
        .into_iter()
        .find(|process| process.pid == me)
        .map(|process| process.parent_pid)
}

/// What a take of a pool's slot is journalled and claimed with: the run's state root, gate, request, ceiling and log,
/// its remote tag while it has one, its journal, the parent gate its `take` names, and what the durations store expects
/// of the run, which its claim carries.
pub(crate) struct Taker<'t> {
    pub root: &'t ResolvedRoot,
    pub gate: &'t ThisGate,
    pub request: &'t RunRequest,
    pub ceiling: u64,
    pub log: &'t Log,
    pub tag: Option<&'t RemoteTag>,
    pub journal: &'t mut RunJournal,
    pub parent_pid: Option<u32>,
    pub expected: Option<&'t Map<String, Value>>,
    /// Whether the take is journalled: not for the remote slot of a commit's pre-commit stage, whose commit journals
    /// only its own.
    pub journals: bool,
}

impl Taker<'_> {
    /// Writes the claim of `taken`, a slot of `pool` the run waited `waited` seconds for, then journals its take, so a
    /// reader that sees the take finds its claim, unless the claim could not be written. It says and names the slot when
    /// a killed gate had left it held, lets go of the beside mutex a light gate behind a critical request took the slot
    /// under, and wakes the waiters. The gate's ticket is already deleted.
    pub(crate) fn took(&mut self, taken: &mut Taken, pool: Pool, waited: f64, survey: &mut Survey, console: &mut Console) {
        let name = taken.held.name().to_owned();
        let mut abandoned = Vec::new();
        if taken.abandoned {
            acquire::say_taken_abandoned(console, &name);
            abandoned.push(name.clone());
        }
        let of = ClaimOf {
            gate: self.gate,
            ceiling: self.ceiling,
            log: self.log.path(),
            remote: self.tag,
            reason: self.request.reason.as_deref(),
            expected: self.expected,
        };
        if taken.beside.is_some()
            && let Some(go) = &self.request.test_seams.beside_claim_wait
        {
            // The arrival file says the gate reached the seam, so a case can check what is not written yet.
            let mut reached = go.as_os_str().to_owned();
            reached.push(".reached");
            let reached = PathBuf::from(reached);
            if let Err(error) = fs::write(&reached, "") {
                console.err(&format!("gate: cannot write the seam's arrival {}: {error}", reached.display()));
            }
            while !go.exists() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        slots::write_claim(&taken.held, pool.claim_kind(), &of, console);
        if self.journals {
            self.journal
                .write(&take_event(vec![name], waited, abandoned, self.parent_pid), self.tag, console);
        }
        taken.beside = None;
        slots::wake_waiters(self.root, survey, console);
    }
}

/// Says the lines of the slot just taken, for its `estimate`: the expected-time line, then the raised-ceiling line when
/// history raised the run's auto ceiling above its floor to `resolved`, then the ceiling hint when `resolved` is below
/// the load-adjusted p90; nothing for a key without history.
fn say_expected(estimate: Option<&Estimate>, resolved: Resolved, console: &mut Console) {
    let Some(estimate) = estimate else {
        return;
    };
    console.err(&expected_line(estimate));
    say_ceiling(estimate, resolved, console);
}

/// Says the ceiling lines of a take for its `estimate`: the raised-ceiling line when history raised the run's auto
/// ceiling above its floor to `resolved`, then the ceiling hint when `resolved` is below the load-adjusted p90.
fn say_ceiling(estimate: &Estimate, resolved: Resolved, console: &mut Console) {
    if let Some((p99, floor)) = resolved.raised {
        console.err(&raised_ceiling_line(resolved.seconds, p99, floor, estimate.family));
    }
    if let Some(hint) = ceiling_hint(resolved.seconds, estimate) {
        console.err(&hint);
    }
}

/// The figures a run runs under, which its claims, its watch, its remote call and its passed line read: its ceiling in
/// whole seconds, and the usual p90 of the slot it took, which the hang hint reads, the local watch's or the remote
/// client's; `None` without one.
#[derive(Clone, Copy)]
struct Figures {
    ceiling: u64,
    usual: Option<Usual>,
}

impl Figures {
    /// The figures of a run that takes no slot of its own: its `ceiling`'s floor, and no p90.
    fn floor(ceiling: Ceiling) -> Figures {
        Figures {
            ceiling: ceiling.floor(),
            usual: None,
        }
    }

    /// The figures a take resolves for `ceiling` from the `estimate` of the slot it takes, with how it resolved the
    /// ceiling.
    fn resolved(ceiling: Ceiling, estimate: Option<&Estimate>) -> (Figures, Resolved) {
        let resolved = resolve_ceiling(ceiling, estimate);
        let figures = Figures {
            ceiling: resolved.seconds,
            usual: estimate.and_then(Usual::of),
        };
        (figures, resolved)
    }
}

/// The parts of a run its client's call is made of, borrowed apart from the run's client.
#[derive(Clone, Copy)]
struct CallParts<'r> {
    request: &'r RunRequest,
    /// The figures of the run's take.
    figures: Figures,
    log: &'r Log,
    host: &'r Host,
    root: &'r ResolvedRoot,
    /// What the call knows of the work folder's warm-up, or asks of it.
    warmth: remote::Warmth<'r>,
    /// The folders the box's clear after an interrupted command spares ([`Run::route`]).
    spare_folders: &'r [String],
    /// The variables the call sends the builder ([`routed_env`]).
    env: &'r [(String, String)],
    /// The run's drain session, made once before its first attempt.
    session: &'r str,
    /// Whether the call is a commit's pre-commit stage ([`RemoteCall::commit_stage`]).
    commit_stage: bool,
    /// What a run that may use its worktree's later work folders carries beside its key, whichever folder it took
    /// ([`RemoteCall::lane`]).
    lane: Option<LaneCall<'r>>,
}

/// The work folder of its worktree a routed run that may use the later ones took ([`Run::take_key`]).
struct Lane {
    /// Its number, 1 for the worktree's own ([`lane_key`]).
    number: u32,
    /// The worktree's own work-folder key, which names its records.
    base: String,
    /// The run's key-wait bound, which its waits for a worktree lock take too ([`LaneCall::worktree_wait`]).
    worktree_wait: Duration,
}

impl Lane {
    /// What the run's client calls carry of it.
    fn call(&self) -> LaneCall<'_> {
        LaneCall {
            base: &self.base,
            worktree_wait: self.worktree_wait,
        }
    }
}

/// The work folder's key a routed run took ([`Run::take_key`]).
struct KeyTaken {
    /// The key's lock; `None` for a client that takes none.
    held: Option<OwnedMutexGuard>,
    /// How long the run waited for it.
    waited: Duration,
}

/// How a take of a routed run's work folder ended, before the run acts on it ([`Run::take_key`]).
enum KeyEnd {
    /// The lock of work folder `lane` is held ([`lane_key`]).
    Held { held: Option<OwnedMutexGuard>, lane: u32 },
    /// Every work folder the run may take stayed held, or a warm-up holds the worktree's own.
    Busy,
    /// A lock could not be opened or taken: the line saying why, said before the run falls back busy.
    Said(String),
    /// A Ctrl+C ended the take.
    Interrupted,
}

/// What a routed run's take of its work folder goes by ([`Run::take_key`]).
struct KeyPlan<'l> {
    /// The keys of the later work folders the run may take, lane 2 first; none for a run that keeps the worktree's own.
    lanes: &'l [String],
    /// Whether the run waits its ceiling out for a holder ([`waits_its_ceiling`]).
    patient: bool,
    /// Whether a warm-up lock that cannot be probed was said ([`warm_up_holds`]).
    probe_said: bool,
}

/// The outcome a routed run of `request` goes on with once `first`, the outcome of its `call`, ended: `first` itself,
/// unless the builder's drain refused it. Then the run waits behind the drain, its key and remote slot kept: it says
/// the waiting line and the still-waiting line every heartbeat, and polls the builder ([`RemoteClient::poll_drain`])
/// every drain poll, each poll's barrier the last one seen. An unreachable poll is still waiting, said in the log only,
/// until that barrier lapses, and is the outcome after. Any other poll the drain does not refuse starts a fresh attempt,
/// whose outcome it is, unless the drain refused that attempt too, which says the waiting line again and waits again
/// from the poll; a poll whose preflight passed is the builder's admission, and says the run's admitted line first.
/// While it waits it holds its drain marker ([`drain::Marker`]), let go once the wait ends. `run_called` is set once
/// `first` or any attempt of the wait began its run call, a wait a Ctrl+C ends included. `None` for a Ctrl+C during
/// the wait.
fn behind_drain(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    first: RemoteOutcome,
    (request, run_called): (&RunRequest, &mut bool),
    console: &mut Console,
) -> Option<Behind> {
    *run_called |= first.run_called;
    let Some(mut drain) = first.draining else {
        return Some(Behind {
            outcome: first,
            admitted: None,
        });
    };
    let poll = request.test_seams.drain_poll_ms.map_or(wait::DRAIN_POLL, Duration::from_millis);
    let mut beat = Beat::new(request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
    loop {
        console.err(&drain_waiting_line(drain));
        let marker = held_marker(call, console);
        let waited = waited_out(client, call, drain, (poll, &mut beat), console);
        end_marker(marker, console);
        let passed = match waited? {
            WaitEnd::Polled { last, passed } => {
                drain = last;
                passed
            }
            WaitEnd::Ended(outcome) => {
                return Some(Behind {
                    outcome: *outcome,
                    admitted: None,
                });
            }
        };
        if call.interrupt.is_some_and(Interrupt::is_raised) {
            return None;
        }
        if passed {
            console.err(&drain_admitted_line(drain, Timestamp::now().as_second()));
        }
        let admitted = Instant::now();
        let ran = client.run(call);
        *run_called |= ran.run_called;
        match ran.draining {
            Some(again) => drain = again,
            None => {
                return Some(Behind {
                    outcome: ran,
                    admitted: Some(admitted),
                });
            }
        }
    }
}

/// What a routed run's waits after its call may use: the run's request, whose seams set each wait's poll
/// (`--test-drain-poll-ms`) and heartbeat (`--test-heartbeat-ms`), what is left of the run's remote budget for its waits
/// for a builder slot, the time the run's slot waits have taken, which those waits add to (a wait for a push adds
/// nothing), and the push-pending marker a version refusal waits on.
struct SlotWait<'w> {
    request: &'w RunRequest,
    left: Duration,
    waited: &'w mut Duration,
    /// Set once any call of the attempt began its run call, however the waits end, a Ctrl+C included.
    run_called: &'w mut bool,
    /// The push-pending marker ([`installed::push_pending_path`]) a run that the builder refused `version` waits on
    /// ([`behind_push`]); `None` for a run that never waits for a push: a commit's stage and a rerouted held-back run.
    pending: Option<PathBuf>,
}

/// Whether a routed run may wait for a pending gate push after its builder refused it `version`: never a commit's
/// stage (`commit_stage`), which holds the commit's slot, nor a rerouted held-back run (`rerouted`), which goes back to
/// its local wait.
fn may_wait_for_push(commit_stage: bool, rerouted: bool) -> bool {
    !commit_stage && !rerouted
}

/// How the push-pending marker of a routed run's wait for a gate push judged, read once.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    /// A fresh marker naming this gate's own build, before its deadline: the run waits.
    Mine,
    /// Any other marker, or none: the run does not wait, for this reason.
    NotMine(NotMine),
}

/// Why the push-pending marker is not a routed run's to wait on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NotMine {
    /// No marker: the push ended.
    Absent,
    /// A marker naming another build, a later install's.
    Other(String),
    /// A marker past its life or its deadline, or dated ahead past the skew.
    Stale,
    /// A marker that cannot be read, or is malformed.
    Unreadable,
}

impl NotMine {
    /// Why a run stops waiting for the push, as its stopped line says it.
    fn why(&self) -> String {
        match self {
            NotMine::Absent => "the push is no longer pending".to_owned(),
            NotMine::Other(version) => format!("a later install is pending, gate {}", gate_router::escaped(version)),
            NotMine::Stale => "the pending push is over 10 minutes old".to_owned(),
            NotMine::Unreadable => "the push-pending marker cannot be read".to_owned(),
        }
    }
}

/// How long a pass of the wait for a push sleeps at `now`: the drain `poll`, cut short at the marker's `deadline`, and
/// nothing once that deadline passed.
fn nap(poll: Duration, deadline: Option<Instant>, now: Instant) -> Duration {
    deadline.map_or(poll, |deadline| poll.min(deadline.saturating_duration_since(now)))
}

/// What a routed run's waits for a gate push watch across its attempts: the push-pending marker's path; the identity
/// last seen (the marker's version and last write) with its deadline, the time that identity was first seen plus what
/// was left then of its life; and whether the run's log was told the marker cannot be read.
struct PushWatch {
    path: PathBuf,
    seen: Option<(installed::PushPending, Instant)>,
    said_unreadable: bool,
}

impl PushWatch {
    fn new(path: PathBuf) -> PushWatch {
        PushWatch {
            path,
            seen: None,
            said_unreadable: false,
        }
    }

    /// Whether the run waits for the push after `outcome`: the builder refused it `version`, with a build or none (a
    /// Windows builder's gate.exe is missing for a moment while it is pushed), no Ctrl+C was raised, and the marker is
    /// the run's ([`PushWatch::judged`]).
    fn waits_on(&mut self, outcome: &RemoteOutcome, call: &RemoteCall<'_>, console: &mut Console) -> bool {
        outcome.fallback() == Some(FallbackReason::Version)
            && !call.interrupt.is_some_and(Interrupt::is_raised)
            && self.judged(console) == Pending::Mine
    }

    /// The marker read once and judged now ([`PushWatch::judge`]).
    fn judged(&mut self, console: &mut Console) -> Pending {
        let read = installed::read_push_pending(&self.path);
        self.judge(read, (SystemTime::now(), Instant::now()), console)
    }

    /// How the marker `read` judges at the wall time and the monotonic time of `now`: mine only when it names this
    /// gate's own build ([`build_version`]), is fresh ([`installed::fresh`]) and its identity's deadline is ahead. A
    /// marker of a new identity is given its deadline here. A marker that cannot be read is said to the run's log, once
    /// for the watch.
    fn judge(&mut self, read: Result<Option<installed::PushPending>, String>, (wall, now): (SystemTime, Instant), console: &mut Console) -> Pending {
        let marker = match read {
            Ok(Some(marker)) => marker,
            Ok(None) => return Pending::NotMine(NotMine::Absent),
            Err(line) => return self.unreadable(&line, console),
        };
        if marker.version != build_version() {
            return Pending::NotMine(NotMine::Other(marker.version));
        }
        if !installed::fresh(&marker, wall) {
            return Pending::NotMine(NotMine::Stale);
        }
        if now < self.deadline_of(marker, wall, now) {
            Pending::Mine
        } else {
            Pending::NotMine(NotMine::Stale)
        }
    }

    /// A marker that cannot be read, `line` saying why, said to the run's log the first time for the watch.
    fn unreadable(&mut self, line: &str, console: &mut Console) -> Pending {
        if !std::mem::replace(&mut self.said_unreadable, true) {
            console.note(&format!("gate: {line}"));
        }
        Pending::NotMine(NotMine::Unreadable)
    }

    /// The deadline of `marker`'s identity: the one it was given when first seen, else, for a new identity, `now` plus
    /// what is left of its life at `wall`, kept.
    fn deadline_of(&mut self, marker: installed::PushPending, wall: SystemTime, now: Instant) -> Instant {
        if let Some((seen, deadline)) = &self.seen
            && *seen == marker
        {
            return *deadline;
        }
        let age = wall.duration_since(marker.written).unwrap_or(Duration::ZERO);
        let deadline = now + installed::PUSH_PENDING_LIFE.saturating_sub(age);
        self.seen = Some((marker, deadline));
        deadline
    }

    /// The deadline of the identity last seen; `None` before any.
    fn deadline(&self) -> Option<Instant> {
        self.seen.as_ref().map(|(_, deadline)| *deadline)
    }
}

/// Waits for the pending gate push to bring the builder of `call`, which refused the run `version`, to this gate's own
/// build, its key and remote slot kept and its drain marker ([`drain::Marker`]) held throughout, so runs queued behind
/// it hold their bounds off; the poll and heartbeat read from the seams of `request` as [`SlotWait`] says. It says the
/// waiting line, and each pass sleeps a drain poll, never past the marker's deadline, says the still-waiting line when
/// a heartbeat is due, judges the marker of `watch` and, while it is still this build's and fresh, polls the builder's
/// preflight alone ([`RemoteClient::poll_drain`]). A poll refused `version` keeps waiting; a poll the drain refused is
/// [`PushEnd::Drained`]; any other poll, or a marker no longer this build's and fresh, said, is [`PushEnd::Recall`],
/// and the run calls the builder again. Its time counts into no remote budget. `None` for a Ctrl+C during the wait.
fn behind_push(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    (request, watch): (&RunRequest, &mut PushWatch),
    console: &mut Console,
) -> Option<PushEnd> {
    let alias = &call.builder.alias;
    let own = build_version();
    console.err(&format!(
        "gate: waiting for the pending gate push to bring the builder {alias} to gate {own}"
    ));
    let marker = held_marker(call, console);
    let ended = pushed_out(client, call, (request, watch), console);
    end_marker(marker, console);
    ended
}

/// The passes of [`behind_push`]'s wait, as it says.
fn pushed_out(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    (request, watch): (&RunRequest, &mut PushWatch),
    console: &mut Console,
) -> Option<PushEnd> {
    let alias = &call.builder.alias;
    let own = build_version();
    let poll = request.test_seams.drain_poll_ms.map_or(wait::DRAIN_POLL, Duration::from_millis);
    let mut beat = Beat::new(request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
    loop {
        if !slept(nap(poll, watch.deadline(), Instant::now()), call.interrupt) {
            return None;
        }
        if let Some(waited) = beat.due() {
            console.err(&format!(
                "gate: still waiting for the pending gate push to bring the builder {alias} to gate {own} ({} s)",
                waited.as_secs()
            ));
        }
        if let Pending::NotMine(why) = watch.judged(console) {
            console.err(&format!("gate: stopped waiting for the builder {alias}: {}", why.why()));
            return Some(PushEnd::Recall);
        }
        let polled = client.poll_drain(call);
        if call.interrupt.is_some_and(Interrupt::is_raised) {
            return None;
        }
        if polled.draining.is_some() {
            return Some(PushEnd::Drained(Box::new(polled)));
        }
        if polled.fallback() != Some(FallbackReason::Version) {
            return Some(PushEnd::Recall);
        }
    }
}

/// How a routed run's wait for a pending gate push ([`behind_push`]) ended, when no Ctrl+C ended it.
enum PushEnd {
    /// A poll that was no `version` refusal, or a marker no longer the run's: the run calls the builder again.
    Recall,
    /// A poll the builder's drain refused, this one: the run waits behind the drain.
    Drained(Box<RemoteOutcome>),
}

/// Waits for the pending gate push as [`behind_push`] does, then gives the outcome the run goes on with: the call made
/// after the wait, admitted just before it, `run_called` set once that call began its run call; or the poll the drain
/// refused, with no admission. `None` for a Ctrl+C during the wait.
fn after_push(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    (request, watch, run_called): (&RunRequest, &mut PushWatch, &mut bool),
    console: &mut Console,
) -> Option<(RemoteOutcome, Option<Instant>)> {
    match behind_push(client, call, (request, watch), console)? {
        PushEnd::Drained(polled) => Some((*polled, None)),
        PushEnd::Recall => {
            let admitted = Instant::now();
            let outcome = client.run(call);
            *run_called |= outcome.run_called;
            Some((outcome, Some(admitted)))
        }
    }
}

/// The outcome a routed run of `call` goes on with once `first`, the outcome of its call, ended. Each call of the
/// attempt is judged in turn: one the builder's drain refused waits behind the drain ([`behind_drain`]), unbounded by
/// the remote budget; one the builder refused `full` while some of the budget is `left` waits for a slot there
/// ([`behind_full`]), whose own time alone counts into the `waited` of `wait`; one the builder refused `version` while
/// the push-pending marker of `wait` is fresh and names this gate's build waits for the push ([`behind_push`]), its time
/// counted into no budget; any other is the outcome. A slot or push wait a poll ends, or a push wait whose marker stops
/// being this build's, calls the builder once more, and the builder admitted the run just before the last such call, or
/// the drain wait's admitted one. `None` for a Ctrl+C during any wait.
fn after_waits(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    first: RemoteOutcome,
    wait: SlotWait<'_>,
    console: &mut Console,
) -> Option<Behind> {
    let SlotWait {
        request,
        left,
        waited,
        run_called,
        pending,
    } = wait;
    let mut watch = pending.map(PushWatch::new);
    let (mut outcome, mut admitted, mut spent) = (first, None, Duration::ZERO);
    loop {
        let behind = behind_drain(client, call, outcome, (request, &mut *run_called), console)?;
        admitted = behind.admitted.or(admitted);
        outcome = behind.outcome;
        if let Some(watch) = watch.as_mut()
            && watch.waits_on(&outcome, call, console)
        {
            let (next, at) = after_push(client, call, (request, watch, &mut *run_called), console)?;
            outcome = next;
            admitted = at.or(admitted);
            continue;
        }
        let rest = left.saturating_sub(spent);
        if !waits_for_slot(&outcome, rest, call) {
            return Some(Behind { outcome, admitted });
        }
        let begun = Instant::now();
        let ended = behind_full(client, call, outcome, (request, rest), console);
        let took = begun.elapsed();
        spent += took;
        *waited += took;
        match ended? {
            // A run that falls back from its wait was never admitted, whatever call an earlier poll admitted.
            SlotEnd::Spent(refused) => {
                return Some(Behind {
                    outcome: refused,
                    admitted: None,
                });
            }
            SlotEnd::Drained(polled) => outcome = polled,
            SlotEnd::Polled => {
                admitted = Some(Instant::now());
                outcome = client.run(call);
                *run_called |= outcome.run_called;
            }
        }
    }
}

/// Whether the run of `call` waits for a slot on its builder after `outcome`: the builder refused it `full`, some of the
/// run's remote budget is `left`, and no Ctrl+C was raised during the call, which then ends the run as it would end it.
fn waits_for_slot(outcome: &RemoteOutcome, left: Duration, call: &RemoteCall<'_>) -> bool {
    builder_full(outcome) && !left.is_zero() && !call.interrupt.is_some_and(Interrupt::is_raised)
}

/// How a routed run's wait for a slot on its builder ([`behind_full`]) ended, when no Ctrl+C ended it.
enum SlotEnd {
    /// A poll neither the builder's pool nor its drain refused: the run calls the builder again.
    Polled,
    /// A poll the builder's drain refused, this one: the run waits behind the drain.
    Drained(RemoteOutcome),
    /// The budget was spent: the run is refused `full`, with the outcome of the call that started the wait.
    Spent(RemoteOutcome),
}

/// Waits for a slot on the builder of `call`, which refused the run `full` in `first`, its own slots all held, for what
/// is `left` of the run's remote budget, its remote slot here kept, the poll and the heartbeat read from the seams of
/// `request` as [`SlotWait`] says. It says the waiting line, polls the builder's preflight alone
/// ([`RemoteClient::poll_drain`]) every drain poll, and says the still-waiting line every heartbeat. A poll refused
/// `full` keeps waiting; any other ends the wait as [`SlotEnd`] says. `None` for a Ctrl+C during the wait.
fn behind_full(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    first: RemoteOutcome,
    (request, left): (&RunRequest, Duration),
    console: &mut Console,
) -> Option<SlotEnd> {
    let alias = &call.builder.alias;
    console.err(&format!("gate: waiting for a slot on the builder {alias} (its slots are all held)"));
    let poll = request.test_seams.drain_poll_ms.map_or(wait::DRAIN_POLL, Duration::from_millis);
    let mut beat = Beat::new(request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
    let begun = Instant::now();
    loop {
        let rest = left.saturating_sub(begun.elapsed());
        if rest.is_zero() {
            return Some(SlotEnd::Spent(first));
        }
        if !slept(poll.min(rest), call.interrupt) {
            return None;
        }
        if let Some(waited) = beat.due() {
            console.err(&format!("gate: still waiting for a slot on the builder {alias} ({} s)", waited.as_secs()));
        }
        let polled = client.poll_drain(call);
        if call.interrupt.is_some_and(Interrupt::is_raised) {
            return None;
        }
        if polled.draining.is_some() {
            return Some(SlotEnd::Drained(polled));
        }
        if !builder_full(&polled) {
            return Some(SlotEnd::Polled);
        }
    }
}

/// Whether `outcome` is the builder's own `full` refusal: its slots were all held.
fn builder_full(outcome: &RemoteOutcome) -> bool {
    outcome.fallback() == Some(FallbackReason::Full)
}

/// How a routed run goes on after its call: the outcome of its last attempt, and when the builder admitted that
/// attempt after a wait for a slot there or behind its drain, `None` for a run that never waited and for one that fell
/// back from its wait.
struct Behind {
    outcome: RemoteOutcome,
    admitted: Option<Instant>,
}

/// How one stretch of a wait behind the builder drain ended, when no Ctrl+C ended it.
enum WaitEnd {
    /// A poll the drain did not refuse ended the wait, the last drain seen being `last`: the builder admitted the run
    /// when the poll's preflight `passed`, and the run's attempt meets whatever else ended the poll on its own.
    Polled { last: Drain, passed: bool },
    /// The builder could not be reached, or was wedged, after the last barrier lapsed: the run falls back with this outcome.
    Ended(Box<RemoteOutcome>),
}

/// Waits behind the builder drain from `drain`, the last one seen, until a poll admits the run of `call` or ends its
/// wait: polls the builder every `poll` and says the still-waiting line whenever `beat` says it is due; `None` once a
/// Ctrl+C ends the wait.
fn waited_out(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    mut drain: Drain,
    (poll, beat): (Duration, &mut Beat),
    console: &mut Console,
) -> Option<WaitEnd> {
    loop {
        if !slept(poll, call.interrupt) {
            return None;
        }
        if let Some(waited) = beat.due() {
            console.err(&drain_still_waiting_line(waited, drain.place));
        }
        match poll_answer(client.poll_drain(call), drain, console) {
            Answer::Waiting(standing) => drain = standing,
            Answer::Ended(outcome) => return Some(WaitEnd::Ended(outcome)),
            Answer::Polled { passed } => return Some(WaitEnd::Polled { last: drain, passed }),
        }
    }
}

/// The drain marker of the wait of `call` behind its builder's drain, held; `None`, said, when it cannot be, and the
/// run waits without one.
fn held_marker(call: &RemoteCall<'_>, console: &mut Console) -> Option<drain::Marker> {
    match drain::Marker::hold(call.state_dir, call.builder.id.as_deref(), call.session) {
        Ok(marker) => Some(marker),
        Err(error) => {
            let folder = v1::drain_marker_dir(call.state_dir, call.builder.id.as_deref());
            console.err(&format!(
                "gate: cannot hold a drain marker in {}: {}; the run waits without one",
                gate_router::escaped(&folder.to_string_lossy()),
                gate_router::escaped(&error.to_string())
            ));
            None
        }
    }
}

/// Lets the drain marker `marker` go, saying why its file could not be removed.
fn end_marker(marker: Option<drain::Marker>, console: &mut Console) {
    let Some(marker) = marker else {
        return;
    };
    let path = marker.path().to_owned();
    if let Err(error) = marker.end() {
        console.err(&format!(
            "gate: cannot remove the drain marker {}: {}",
            gate_router::escaped(&path.to_string_lossy()),
            gate_router::escaped(&error.to_string())
        ));
    }
}

/// What one drain poll answered a run waiting behind the drain that last said `drain`.
enum Answer {
    /// The drain still holds the run back, as this says.
    Waiting(Drain),
    /// The builder could not be reached, or was wedged, after the last barrier lapsed: the run falls back with this outcome.
    Ended(Box<RemoteOutcome>),
    /// The drain no longer refused the poll, whose preflight `passed` when the builder admitted the run.
    Polled { passed: bool },
}

/// What the poll that ended `polled` answered a run whose last drain seen is `drain`: an unreachable or wedged
/// builder, or a poll the client killed, is still waiting while that drain's barrier stands, noted in the log alone.
fn poll_answer(polled: RemoteOutcome, drain: Drain, console: &mut Console) -> Answer {
    if let Some(standing) = polled.draining {
        return Answer::Waiting(standing);
    }
    let fallback = polled.fallback();
    let why = match fallback {
        Some(FallbackReason::Unreachable) => "unreachable",
        Some(FallbackReason::Wedged) => "wedged",
        _ => {
            return Answer::Polled {
                passed: polled.status == 0 && fallback.is_none(),
            };
        }
    };
    if Timestamp::now().as_second() < drain.lapses {
        console.note(&format!(
            "gate: the builder is {why} while its drain stands (it lapses at {} UTC); still waiting",
            utc_clock(drain.lapses)
        ));
        return Answer::Waiting(drain);
    }
    Answer::Ended(Box::new(polled))
}

/// When a wait's still-waiting lines are due: every period from the wait's start.
struct Beat {
    begun: Instant,
    period: Duration,
    next: Duration,
}

impl Beat {
    fn new(period: Duration) -> Beat {
        Beat {
            begun: Instant::now(),
            period,
            next: period,
        }
    }

    /// The time waited so far when a still-waiting line is due now, which moves the next one to the first period
    /// after it, skipping any missed; else `None`.
    fn due(&mut self) -> Option<Duration> {
        let waited = self.begun.elapsed();
        if waited < self.next {
            return None;
        }
        while self.next <= waited {
            self.next += self.period;
        }
        Some(waited)
    }

    /// The time waited so far.
    fn waited(&self) -> Duration {
        self.begun.elapsed()
    }
}

/// What a routed run's wait for its work folder reads of the key's holder once the wait is past its bound
/// ([`Run::waited_key`]): it waits on while the holder ends soon by its usual run time ([`holder_ends_soon`]), up to the
/// bound and the run's own ceiling, and falls back busy as before for a holder with no claim or no usual.
struct PastBound<'p> {
    /// The work folder's key, whose holder's live claim the wait reads.
    key: &'p str,
    /// The builder's alias, which the past-bound line names.
    host: &'p str,
    /// Whether the wait may go past its bound at all: not for a run that never runs here (a desktop, --lock, --godot,
    /// --os or pinned run, [`Run::not_here`]), which ends rather than run here.
    allowed: bool,
    /// The run's own ceiling.
    ceiling: Duration,
    /// How long the whole wait may last: its bound and the run's ceiling.
    cap: Duration,
    /// What the holder had left of its usual run time when last read; `None` for no claim or no usual.
    left: Option<f64>,
    /// Whether `left` stands for this pass: it is read again at the first pass past the bound and each heartbeat after.
    read: bool,
    /// Whether the past-bound line was said.
    said: bool,
    /// The reader of the live claims, each problem in reading them said once a wait.
    survey: Survey,
}

impl PastBound<'_> {
    /// Whether a wait of `waited`, past its bound, waits on for the key's holder under `state`, read when no read of it
    /// stands; the first time it does, the wait says so.
    fn waits_on(&mut self, waited: Duration, state: &Path, console: &mut Console) -> bool {
        if !self.allowed || waited >= self.cap {
            return false;
        }
        if !self.read {
            self.left = holder_usual_left(&mut self.survey, state, self.key, console);
            self.read = true;
        }
        let left = self.left;
        if !holder_ends_soon(left, self.ceiling) {
            return false;
        }
        say_once(console, &mut self.said, &past_bound_line(self.host, left));
        true
    }

    /// Has the next pass past the bound read the holder again, as each heartbeat does.
    fn read_again(&mut self) {
        self.read = false;
    }
}

/// The line a wait for the work folder on the builder `host` says once it goes past its bound for a holder with `left`
/// of its usual run time: what is left, by the gate's figure rule ([`span_text`]), while some is.
fn past_bound_line(host: &str, left: Option<f64>) -> String {
    let head = format!("gate: waiting past the work folder wait on {host}");
    match left.filter(|left| *left > 0.0) {
        Some(left) => format!("{head}: the run holding it usually ends in about {}", span_text(left)),
        None => format!("{head}: the run holding it is past its usual time"),
    }
}

/// The bound of a routed run's wait for its work folder's key or for this PC's desktop queue, which a live drain marker
/// of any builder holds off ([`Run::take_key`], [`Run::wait_in_desktop_queue`]).
struct Bound {
    /// How long the wait may last while no marker stands.
    limit: Duration,
    /// What the marker probe said of a marker it could not read, said once.
    marker_said: drain::ProbeSaid,
    /// What the wait says once a marker holds its bound off: [`KEY_HELD_OFF_LINE`] or [`QUEUE_HELD_OFF_LINE`].
    held_off: &'static str,
    /// Whether the wait said `held_off`.
    held_off_said: bool,
}

impl Bound {
    fn new(limit: Duration, held_off: &'static str) -> Bound {
        Bound {
            limit,
            marker_said: drain::ProbeSaid::default(),
            held_off,
            held_off_said: false,
        }
    }

    /// Whether a wait of `waited` is past the bound with no live drain marker under `state` holding it off: a run
    /// waiting behind a builder's drain may hold what this one waits for. A marker that holds the bound off is said
    /// once, in the bound's own held-off line.
    fn spent(&mut self, waited: Duration, state: &Path, console: &mut Console) -> bool {
        if waited < self.limit {
            return false;
        }
        if !drain::any_marker_stood(state, console, &mut self.marker_said) {
            return true;
        }
        say_once(console, &mut self.held_off_said, self.held_off);
        false
    }
}

/// What a locked desktop run says as it starts to wait in this PC's desktop queue ([`Run::take_desktop_queue`]).
const DESKTOP_QUEUE_WAITING_LINE: &str = "gate: waiting in this PC's desktop queue behind another locked desktop run";

/// What a wait in this PC's desktop queue says once its bound passed and a live drain marker holds that bound off.
const QUEUE_HELD_OFF_LINE: &str = "gate: still waiting in this PC's desktop queue past its bound: a builder's drain marker holds the bound off";

/// The locks a routed run holds for its whole remote attempt ([`Run::take_locks`]). Fields drop in declaration order:
/// the work folder's key is let go first, then this PC's desktop queue, the reverse of their take.
struct Locks {
    /// The work folder's key lock; `None` for a client that takes none.
    _key: Option<OwnedMutexGuard>,
    /// This PC's desktop queue; `None` for any run but a locked desktop run.
    _queue: Option<OwnedMutexGuard>,
}

/// Sleeps `period` in slices of [`KEY_WAIT_SLICE`], the console `interrupt` looked at before each; whether it slept
/// the whole period, `false` once the interrupt is raised.
fn slept(period: Duration, interrupt: Option<Interrupt>) -> bool {
    let begun = Instant::now();
    loop {
        if interrupt.is_some_and(Interrupt::is_raised) {
            return false;
        }
        let left = period.saturating_sub(begun.elapsed());
        if left.is_zero() {
            return true;
        }
        thread::sleep(left.min(KEY_WAIT_SLICE));
    }
}

/// What a wait for the worktree's key says once its bound passed and a live drain marker holds that bound off.
const KEY_HELD_OFF_LINE: &str =
    "gate: still waiting for the worktree's key past its bound: a routed run waits on a builder (its drain or a pending gate push)";

/// Says `line` unless `said` says it was, and marks it said.
fn say_once(console: &mut Console, said: &mut bool, line: &str) {
    if !std::mem::replace(said, true) {
        console.err(line);
    }
}

/// The line a routed run says once as it starts to wait behind the builder's `drain`, the barrier's times left out when
/// the box said none stands, and its place when the box gave it none.
fn drain_waiting_line(drain: Drain) -> String {
    let head = match drain.times() {
        Some(times) => format!("gate: waiting behind the builder drain ({times})"),
        None => "gate: waiting behind the builder drain".to_owned(),
    };
    match drain.place {
        Some(place) => format!("{head}; place {place} in line"),
        None => head,
    }
}

/// The line a routed run says every heartbeat of its wait behind the builder drain, `waited` into it, at `place`.
fn drain_still_waiting_line(waited: Duration, place: Option<u32>) -> String {
    let seconds = waited.as_secs();
    match place {
        Some(place) => format!("gate: still waiting behind the builder drain ({seconds} s; place {place})"),
        None => format!("gate: still waiting behind the builder drain ({seconds} s)"),
    }
}

/// The line a routed run says as the builder admits it at the Unix second `now`, the last drain seen being `drain`:
/// the lapse line once that drain's barrier had lapsed by then, else the lift line.
fn drain_admitted_line(drain: Drain, now: i64) -> String {
    if drain.lapses > 0 && now >= drain.lapses {
        return format!(
            "gate: the builder drain lapsed at {} UTC without a lift; starting the routed run",
            utc_clock(drain.lapses)
        );
    }
    "gate: the builder drain lifted; starting the routed run".to_owned()
}

/// The variables a routed run sends the builder: the caller's pairs, then `SourceRevisionId` set to the worktree's
/// `HEAD` sha, so any build the command runs there is pinned to it, unless a caller's pair names it, the letter case
/// ignored, the route read no sha, or the pair would put the variables over the box's cap ([`gate_args::over_cap`]):
/// such a run goes unpinned, saying nothing.
fn routed_env(pairs: &[(String, String)], source_revision: Option<&str>) -> Vec<(String, String)> {
    let mut env = pairs.to_vec();
    let named = pairs.iter().any(|(name, _)| name.eq_ignore_ascii_case(SOURCE_REVISION_VARIABLE));
    let bytes: usize = pairs.iter().map(|(name, value)| name.len() + value.len()).sum();
    let fits = |sha: &str| !gate_args::over_cap(pairs.len() + 1, bytes + SOURCE_REVISION_VARIABLE.len() + sha.len());
    if let Some(sha) = source_revision.filter(|sha| !named && fits(sha)) {
        env.push((SOURCE_REVISION_VARIABLE.to_owned(), sha.to_owned()));
    }
    env
}

/// The variable [`routed_env`] pins a routed run's builds with.
const SOURCE_REVISION_VARIABLE: &str = "SourceRevisionId";

/// Whether the warm-up record at `path` is current for the run: `warm` on `host`, the builder the run went to, for the
/// warm-up file of `hash`. A record of another builder, hash or state, or one that cannot be read, is not, and is left
/// alone.
fn record_is_current(path: &Path, host: &str, hash: &str) -> bool {
    matches!(
        warm::read_warm_record(path),
        RecordRead::Parsed(record) if record.state == RecordState::Warm && record.host == host && record.hash == hash
    )
}

/// What a routed run's call knows of the work folder's warm-up: that the repo's warm-up is set up with the warm-up file
/// of `warm_hash` when the route found one, else nothing.
fn warmth_of(warm_hash: Option<&str>) -> remote::Warmth<'_> {
    warm_hash.map_or(remote::Warmth::Unasked, remote::Warmth::Consented)
}

/// The client's call for `remote`, with the run's log, limits and interrupt, made of the run's `parts` so the run's
/// client can be borrowed apart from them.
///
/// # Errors
///
/// Why a sibling the route carries fails its check again ([`remote::carried`]); no call is made then.
fn call_of<'r>(parts: CallParts<'r>, remote: &'r RemoteRun) -> Result<RemoteCall<'r>, String> {
    let siblings = remote::carried(&remote.root, &remote.siblings)?;
    let CallParts {
        request,
        figures: Figures { ceiling, usual },
        log,
        host,
        root,
        warmth,
        spare_folders,
        env,
        session,
        commit_stage,
        lane,
    } = parts;
    Ok(RemoteCall {
        commit_stage,
        builder: &remote.builder,
        key: &remote.key,
        lane,
        session,
        root: &remote.root,
        root_id: remote.root_id,
        leaf: &remote.leaf,
        siblings,
        repo: &remote.repo,
        subfolder: &remote.subfolder,
        words: &remote.words,
        outputs: &remote.outputs,
        outputs_withheld: remote.outputs_withheld,
        bins_withheld: remote.bins_withheld,
        failure_outputs: &remote.failure_outputs,
        dropped_no_build: remote.dropped_no_build,
        send: remote.send.as_ref(),
        cross_build: remote.cross_build.as_ref(),
        pre_restore: remote.pre_restore.as_deref(),
        inputs: &remote.inputs,
        user_tools: &remote.user_tools,
        desktop: remote.desktop,
        log: log.path(),
        timeout: ceiling,
        usual,
        stall: request.stall,
        tail: request.tail,
        no_markers: request.no_markers,
        bring_tracked: &request.bring_tracked,
        lock: request.lock.as_deref(),
        godot: request.godot.as_deref(),
        env,
        interrupt: host.interrupt,
        state: &root.root,
        state_dir: &root.path,
        spare_folders,
        warmth,
    })
}

/// The slot a run holds, or the machine a critical run holds, once it has taken it, and when it took it.
struct Hold {
    taken: Option<Taken>,
    machine: Option<Machine>,
    /// When the run took what it holds; `None` once a builder's refusal let the remote slot go, until the run takes
    /// another, so a release journalled then counts no time held.
    took: Option<Instant>,
}

impl Hold {
    /// A hold of nothing yet, its take counted from now until a slot or the machine is taken.
    fn nothing() -> Hold {
        Hold {
            taken: None,
            machine: None,
            took: Some(Instant::now()),
        }
    }

    /// How long the run has held what it holds, in seconds: none once a refusal let the remote slot go
    /// ([`Hold::took`]).
    fn held_seconds(&self) -> f64 {
        self.took.map_or(0.0, |took| took.elapsed().as_secs_f64())
    }
}

/// How a wait for a slot ended.
enum Taking {
    /// The slot was taken at this moment, and the run runs under these figures.
    Took(Instant, Figures),
    /// The run's light parent lent it its slot while a critical request drains; the run left the queue, and runs
    /// under these figures.
    Lent(Figures),
    /// A Ctrl+C ended the wait.
    Interrupted,
    /// The remote pool stayed full past the wait's limit.
    Full,
    /// A critical request, its gate `by`, holds this light run back with no place beside it; the run left the queue it
    /// joined at `queued`.
    HeldBack { by: u32, queued: Instant },
}

/// How one builder's attempt of a routed run ended ([`Run::attempt`]).
enum Attempt {
    /// The run ends as this says.
    Done(Remotely),
    /// The builder sent the run back.
    Refused(Refusal),
}

impl Attempt {
    /// The attempt the builder refused for `reason`, with the client's `outcome` and the remote slot `held`.
    fn refused(reason: FallbackReason, outcome: RemoteOutcome, held: Option<Taken>) -> Attempt {
        Attempt::Refused(Refusal {
            reason,
            outcome: Box::new(outcome),
            held,
        })
    }

    /// How a commit stage's call with the client's `outcome` ended: handed back to the commit once the box said it
    /// started the command ([`RemoteOutcome::command_started`]); else a refusal for the client, whatever kept it from
    /// starting, with the stage's remote slot from `hold`.
    fn staged(outcome: RemoteOutcome, hold: &mut Hold) -> Attempt {
        if outcome.command_started {
            return Attempt::Done(Remotely::Staged(Box::new(outcome)));
        }
        let reason = outcome.fallback().unwrap_or(FallbackReason::Client);
        Attempt::refused(reason, outcome, hold.taken.take())
    }
}

/// A builder's refusal of a routed run's attempt: the reason, the client's outcome and the remote slot still held.
struct Refusal {
    reason: FallbackReason,
    outcome: Box<RemoteOutcome>,
    held: Option<Taken>,
}

/// A routed run's walk over its builders ([`Run::try_builders`]).
struct Walk {
    /// The time the run's remote waits took so far, which its remote budget is spent by.
    waited: Duration,
    /// The drain session of every attempt and poll of the run.
    session: String,
    /// The aliases of the builders the run has tried, each at most once: one whose slot it took, one whose pool stayed
    /// full, one skipped as it was built, and every builder a several-pool wait that ran out listed.
    tried: HashSet<String>,
    /// The runs of builders built for a several-pool wait or passed over for a free slot and not tried yet.
    built: Vec<RemoteRun>,
    /// The run of the builder the walk is on; `None` for the routed run's first builder.
    current: Option<Box<RemoteRun>>,
    /// The aliases of the builders a `replaced` refusal had the run try once more, each at most once.
    replaced: HashSet<String>,
    /// The figures of the remote slot the latest attempt took, which a `replaced` refusal's retry calls the builder
    /// under again, its slot kept; `None` before any attempt took one.
    figures: Option<Figures>,
}

/// The walk of a routed run of `request`, a `desktop` run or not, once it waited `queued` in this PC's desktop queue and
/// `key_waited` for its work folder's key ([`Walk::after_key`]), judged by whether it never runs here
/// ([`wait::never_runs_here`]).
fn key_walk(request: &RunRequest, desktop: bool, queued: Duration, key_waited: Duration) -> Walk {
    Walk::after_key(queued, key_waited, wait::never_runs_here(request, desktop))
}

impl Walk {
    /// The walk of a run that waited `queued` in this PC's desktop queue and `key_waited` for its work folder's key: the
    /// queue and key waits of a run that `never_here` runs here ([`wait::never_runs_here`]) count as remote waits, so
    /// they and the remote slot waits share its one budget, its ceiling; any other run has its remote budget start
    /// whole. A new drain session, nothing tried yet.
    fn after_key(queued: Duration, key_waited: Duration, never_here: bool) -> Walk {
        Walk {
            waited: if never_here { queued + key_waited } else { Duration::ZERO },
            session: remote::payload::run_nonce(),
            tried: HashSet::new(),
            built: Vec::new(),
            current: None,
            replaced: HashSet::new(),
            figures: None,
        }
    }

    /// The figures a `refusal` of the builder `current` has the run call that builder once more under, its remote slot
    /// kept: a `replaced` refusal before the command started that kept the slot it took, from a builder no `replaced`
    /// refusal had the run try again yet, which this counts; `None` for any other refusal.
    fn tries_again(&mut self, current: &RemoteRun, refusal: &Refusal) -> Option<Figures> {
        let again = refusal.reason == FallbackReason::Replaced && !refusal.outcome.lost_mid_run && refusal.held.is_some();
        let figures = self.figures.filter(|_| again)?;
        self.replaced.insert(current.builder.alias.clone()).then_some(figures)
    }
}

/// Where a routed run goes after a builder's attempt fell back ([`Run::next_candidate`]).
enum Next {
    /// To this later builder.
    Builder(Box<RemoteRun>),
    /// Here.
    Here,
    /// Nowhere: a Ctrl+C ended the walk over the later builders.
    Interrupted,
}

/// How a routed run's remote attempt ended.
enum Remotely {
    /// The client ran the command to its end.
    Ended(Ended),
    /// A Ctrl+C ended the wait for the remote client to start or for a remote slot.
    Interrupted,
    /// The run falls back here.
    Here,
    /// A commit's pre-commit stage ran its command on the builder, and ended as the client's outcome says
    /// ([`Run::stage`]).
    Staged(Box<RemoteOutcome>),
    /// This gate is stale: its own preflight refused a builder that runs the installed gate's build, so the run, its
    /// attempt given up, goes to that installed gate ([`Run::hands_over`], [`Run::hand_over`]).
    HandOver(HandOver),
}

/// The installed gate a stale run hands its request to, and the build its `--version` said, the refused builder's.
struct HandOver {
    installed: PathBuf,
    version: String,
}

/// A commit run's forwarder hooks folder, what its stage checked, and the worktree its child commits in.
struct Forwarded {
    forwarders: commit::forward::Forwarders,
    checked: Checked,
    root: PathBuf,
}

/// How a commit goes on after its pre-commit stage on a builder ([`Run::stage`]).
enum Staging {
    /// It starts, under these figures; once hooks that passed there, with what they checked or why that could not be
    /// read.
    Commit(Figures, Option<Result<Checked, String>>),
    /// It ended without starting, as this says.
    Ended(Ended),
}

/// prek's status as the release's `stage` journals it, and how the stage ended, from the client's `outcome` of a stage
/// whose command started: no status when its result never came back, which refuses the commit.
fn stage_outcome(outcome: &RemoteOutcome) -> (Option<i64>, StageOutcome) {
    match outcome.staged {
        Some(Staged::Applied(_)) => (Some(0), StageOutcome::Applied),
        Some(Staged::Clean) => (Some(0), StageOutcome::Clean),
        Some(Staged::Refused) => (Some(0), StageOutcome::Refused),
        Some(Staged::ApplyFailed { status }) => (Some(status), StageOutcome::Refused),
        Some(Staged::HooksFailed { status, .. }) => (Some(status), StageOutcome::HooksFailed),
        None => (None, StageOutcome::Refused),
    }
}

/// The status of a commit that does not start after its stage ended `staged`: the hooks' own when they failed, a failed
/// write's included, else a failed gate's.
fn unstarted_status(staged: Staged) -> i64 {
    match staged {
        Staged::HooksFailed { status, .. } | Staged::ApplyFailed { status } if status != 0 => status,
        _ => GATE_FAILED,
    }
}

/// `figures` with `spent` taken off the ceiling, whole seconds, at least one left: a commit's stage and the commit
/// share the commit's one ceiling.
fn left_after(figures: Figures, spent: Duration) -> Figures {
    Figures {
        ceiling: figures.ceiling.saturating_sub(spent.as_secs()).max(1),
        ..figures
    }
}

/// What a passed line says of how long the command ran: here, by the wall clock and load-adjusted, or on a builder,
/// by the wall clock, the whole routed run's and its parts', and load-adjusted as the builder counted it, `None` when
/// it said no figure.
#[derive(Clone, Copy)]
enum Pass<'h> {
    Here(Timing),
    On(&'h str, Duration, Split, Option<f64>),
}

/// A run whose verdict may pass: how long it ran, as its passed line says, the ceiling it ran under in whole seconds,
/// and the lines a passing routed build says of the folders it left stale ([`stale_lines`]).
#[derive(Clone, Copy)]
struct Passing<'h> {
    pass: Pass<'h>,
    ceiling: u64,
    stale: &'h [String],
}

/// How long a command ran: by the wall clock, in load-adjusted seconds, `None` once the sampler failed and they are
/// unknown, and the part of its wall time paused while a gate under it waited behind a critical request; and the cores
/// it kept busy and found free, `None` when no unpaused sample measured them, the sampler failed, its CPU could not be
/// read at its end, or a gate under it took a slot of its own, which `nested_took_slot` says.
#[derive(Clone, Copy)]
struct Timing {
    wall: Duration,
    adjusted: Option<f64>,
    paused: Duration,
    cores: Option<Cores>,
    nested_took_slot: bool,
}

/// How a watched command ended, as its verdict reads it: its status, how long it ran, and the line of a kill.
struct Outcome<'k> {
    exited: i64,
    timing: Timing,
    kill: Option<&'k str>,
}

/// How the run ended: the gate's status, and the facts its release line carries when its verdict was reached.
struct Ended {
    status: i64,
    facts: Option<RunFacts>,
}

impl<'a> Run<'a> {
    /// The route the run goes by, decided by `environment` ([`Run::route`]), and the words it runs here
    /// ([`Run::take_local`]). A light run here that would drop its `--no-build` drops it first and is decided as a heavy
    /// run of the words it left ([`Run::drop_before_route`]), its repo's `.gate/local.toml` matched against the words as
    /// given too. A routed gate a commit run's slot covers then routes beside
    /// that run, its nesting kept in `beside` ([`Run::route_beside_commit`]), and the run reads its durations
    /// ([`Run::open_durations`]).
    ///
    /// # Errors
    ///
    /// The status a refused route ends the run with ([`ended_at_route`]), or the one [`Run::take_local`] ends it with.
    fn settle_route(
        &mut self,
        environment: &Environment,
        beside: &'a mut Option<Nesting>,
        console: &mut Console,
    ) -> Result<(Route, Option<HereWords>), u32> {
        let given = unicode_words(&self.request.command);
        let dropped = self.drop_before_route(console);
        let given = given.filter(|_| dropped.is_some());
        let (route, placed) = self.route(environment, given.as_deref(), console);
        if let Some(status) = ended_at_route(&route, self.request, &self.log, console) {
            return Err(status);
        }
        let local = self.take_local(&route, &placed, dropped, console)?;
        self.route_beside_commit(&route, beside);
        self.durations = self.open_durations(&placed);
        Ok((route, local))
    }

    /// Has a routed gate a commit run's slot covers route beside that run, its nesting kept in `beside`: it queues,
    /// takes and releases a remote slot of its own as a gate under no covering parent does, its lines naming the commit
    /// run as its parent. Once it falls back here it runs under the commit run's slot again
    /// ([`Run::back_under_commit`]). Any other run is left as it is.
    fn route_beside_commit(&mut self, route: &Route, beside: &'a mut Option<Nesting>) {
        if !matches!(route, Route::Routed(_)) {
            return;
        }
        let Some(parent) = self.nesting.under_commit() else {
            return;
        };
        self.here_nesting = Some(self.nesting);
        self.nesting = beside.insert(Nesting::Beside(parent.clone()));
    }

    /// Has the run take the request and nesting of a run here that runs `words` and asks for a heavy slot
    /// ([`Run::as_heavy`]), kept in [`Run::heavy_store`]. Its journal lines, ticket and claim then name the heavy kind and
    /// the command it runs. A light parent whose slot no longer covers it is asked again whether it lends that slot
    /// before the run takes one ([`Run::lend_again`]).
    ///
    /// # Panics
    ///
    /// When the run already ran as heavy: a run drops its `--no-build` once, here from the start or after a fallback.
    fn run_as_heavy(&mut self, words: &[String], console: &mut Console) {
        let heavy = self.as_heavy(words, console);
        self.run_as(heavy);
        self.lend_again(console);
    }

    /// Has a critical run that dropped its `--no-build` run `words` on the critical slot it asked for, its request and
    /// nesting as they were but for the command, kept in [`Run::heavy_store`]. Its journal lines, ticket and claim then
    /// name the command it runs.
    ///
    /// # Panics
    ///
    /// As [`Run::run_as_heavy`] does.
    fn run_as_critical(&mut self, words: &[String]) {
        let request = RunRequest {
            command: words.iter().map(OsString::from).collect(),
            ..self.request.clone()
        };
        let nesting = self.nesting.clone();
        self.run_as((request, nesting));
    }

    /// Has the run take `dropped`, the request and nesting of a run here that dropped its `--no-build`, kept in
    /// [`Run::heavy_store`], and open its journal for the gate running that request.
    ///
    /// # Panics
    ///
    /// When the run already took one: a run drops its `--no-build` once, here from the start or after a fallback.
    fn run_as(&mut self, dropped: (RunRequest, Nesting)) {
        #[expect(clippy::expect_used, reason = "a run drops its --no-build once, here from the start or after a fallback")]
        let store = self.heavy_store.take().expect("a run drops its --no-build at most once");
        let (request, nesting) = store.insert(dropped);
        self.request = request;
        self.nesting = nesting;
        self.gate = self.gate.running(request);
        self.journal = RunJournal::open(self.root, &self.gate);
    }

    /// Puts a gate that routed beside a commit run ([`Run::route_beside_commit`]) back under that run's slot as it falls
    /// back here, with no durations, which it opened for its run on the builder. One that drops its `--no-build`
    /// (`dropped` holds the words it runs) where the commit's slot does not cover a heavy gate runs as heavy
    /// ([`Run::run_as_heavy`]), as such a run here from the start does. One the commit's slot then covers says and
    /// journals its cover now, before its plan, so its journal ends whatever comes next. Any other run is left as it is.
    fn back_under_commit(&mut self, dropped: Option<&[String]>, console: &mut Console) {
        let Some(nesting) = self.here_nesting.take() else {
            return;
        };
        self.nesting = nesting;
        self.durations = None;
        let uncovered_heavy = nesting.covering().is_some_and(|parent| !covers(parent.held, Slot::Heavy));
        if let Some(words) = dropped
            && uncovered_heavy
        {
            self.run_as_heavy(words, console);
        }
        if let Some(parent) = self.nesting.covering() {
            if let Some(line) = self.nesting.line(self.request.slot, self.request.spelling) {
                console.err(&line);
            }
            self.cover(parent.pid, None, console);
        }
    }
}

/// The status a run of `request` ends with as soon as it is routed by `route`: a refusal's usage status, its lines said
/// by the decision, written to the log a run readies before routing so that an earlier file there is replaced by them
/// ([`readies_log_first`]), while a run given `--builder` or `--os`, whose log is readied only once routing accepted it,
/// leaves an earlier file as it was; or, for such a run, the failed status of a log that cannot be readied.
/// `None` for a run that goes on.
fn ended_at_route(route: &Route, request: &RunRequest, log: &Log, console: &mut Console) -> Option<u32> {
    if matches!(route, Route::Refused(_)) {
        if readies_log_first(request) {
            finish_log(log, console);
        }
        return Some(u32::from(USAGE_STATUS));
    }
    if request.names_builders() {
        return prepare_log(log, console).err();
    }
    None
}

/// Appends the notes `console` holds to `log` ([`Log::finish`]); else says why.
fn finish_log(log: &Log, console: &mut Console) {
    if let Err(error) = log.finish(console) {
        console.err(&format!("gate: cannot write to {}: {error}", log.path().display()));
    }
}

/// Readies `log` for the run ([`Log::prepare`]); else says why, and the gate's failed status.
fn prepare_log(log: &Log, console: &mut Console) -> Result<(), u32> {
    log.prepare().map_err(|problem| {
        console.err(&format!("gate: {problem}"));
        exit_status(GATE_FAILED)
    })
}

impl<'r> Run<'r> {
    /// Decides where the command runs, and sets the remote tag of a routed run. A gate a parent's slot covers runs
    /// here, as does one whose light parent lends it its slot before it queues, while a critical request drains, which
    /// is not routed ([`Run::on_parent`]) but is decided as a lent gate ([`Nested::Lent`]), so a desktop command says it
    /// runs here ([`gate_router::LocalReason::DesktopUnderParent`]); a covered gate also says a routable one does
    /// ([`gate_router::LocalReason::RoutableUnderParent`]); a run that is never lent before its route ([`never_lent`]), given
    /// `--builder`, `--os`, `--desktop hidden` without `--local`, `--lock` or `--godot`, asks for no lend, so it is decided
    /// as itself whatever a critical request is doing; a `--desktop hidden` run kept here is lent its parent's slot as it
    /// waits. The route, and what the decision learnt of the gate's place in its worktree. The
    /// hash of the warm-up file the route asks the builder's work folder to be warm with is kept for the call. `given`
    /// holds the words as the caller wrote them for a run that dropped its `--no-build` before its route
    /// ([`route::route`]).
    fn route(&mut self, environment: &Environment, given: Option<&[String]>, console: &mut Console) -> (Route, Placed) {
        if !never_lent(self.request) && self.lend_before_queue(console) {
            self.lent = true;
            let decided = route::route(self.request, environment, (Nested::Lent, None, given), (self.root, &self.gate), console);
            assert!(
                matches!(decided.route, Route::Local { .. }),
                "a covered gate's decision keeps it here: {:?}",
                decided.route
            );
            return (decided.route, decided.placed);
        }
        // A gate inside a box run stays here as a covered gate does, saying nothing. A gate a commit run's slot covers
        // is asked as one under no parent, so a build in the commit's hooks still routes.
        // A gate under a `--local` gate, through any gates between, stays here saying that gate's reason, once a live
        // parent gate bears the variable out.
        let parent = self.nesting.nested();
        let local_parent = self.nesting.local_parent(environment.local_parent.as_deref());
        let route::Decided {
            mut route,
            placed: place,
            warm_hash,
            spare_folders,
            decision,
            sent,
        } = route::route(self.request, environment, (parent, local_parent, given), (self.root, &self.gate), console);
        self.sent = sent;
        self.warm_hash = warm_hash;
        self.spare_folders = spare_folders;
        self.would = Some(decision);
        self.may_reroute = !matches!(route, Route::Routed(_));
        self.tag = match &route {
            Route::Routed(remote) => Some(RemoteTag {
                host: remote.builder.alias.clone(),
                key: remote.key.clone(),
                critical_pid: None,
            }),
            // A commit's stage runs beside the commit, which stays the run here.
            Route::Local { .. } | Route::Refused(_) | Route::Stage(_) => None,
        };
        // The balanced pick was said with the route lines; nothing reads it off the run again.
        if let Route::Routed(remote) = &mut route {
            self.routing.balanced = remote.balanced.take();
        }
        (route, place)
    }

    /// The words a light run here would run once it dropped its `--no-build` ([`Run::here_words`]), worked out before
    /// its route, which the run then decides as a heavy run of those words: the run takes the request and nesting of a
    /// run here that runs them and asks for a heavy slot ([`Run::as_heavy`], [`Run::run_as`]). The proof of speed that
    /// keeps a light run here is of the `--no-build` words, not of the build the run would make. `None`, the run left
    /// as it is, for a run of any other slot, an `--alone` run (refused when it would drop, [`alone_refused`]), a run
    /// given `--builder` or `--os`, which routes as given, and a run that keeps its words.
    fn drop_before_route(&mut self, console: &mut Console) -> Option<HereWords> {
        if self.request.slot != Slot::Light || self.request.alone || self.request.names_builders() {
            return None;
        }
        let here = self.here_words(None, console)?;
        here.dropped.as_ref()?;
        let heavy = self.as_heavy(&here.words, console);
        self.run_as(heavy);
        Some(here)
    }

    /// The durations of a run that takes a slot of its own, read once it knows the command it journals and before it
    /// queues, its folder placed as the routing decision `placed` it when the decision asked git: `None` for a no-slot
    /// run, one a parent's slot covers or lends, and one whose journal lines cannot be written. A gate that routes beside
    /// the commit run whose slot covers it has them for its run on the builder ([`Run::back_under_commit`]).
    fn open_durations(&self, placed: &Placed) -> Option<RunDurations> {
        if matches!(self.request.slot, Slot::None) || !takes_own_slot(self.nesting, self.lent) {
            return None;
        }
        let identity = self.gate.journal_identity().ok()?;
        let run = RunIdentity {
            cwd: &identity.cwd,
            command: &identity.command,
            critical: matches!(self.request.slot, Slot::Critical),
            owner: RebuildOwner {
                pid: self.gate.pid,
                start_ms: self.gate.start_ms,
            },
        };
        Some(RunDurations::open(&self.root.path, &run, placed, &self.request.test_seams))
    }

    /// The estimate of the slot the run is about to take, keyed by where it takes it: on the builder of a routed attempt,
    /// else here. `None` for a run without durations or a key without history.
    fn estimate(&mut self, console: &mut Console) -> Option<Estimate> {
        let host = self.tag.as_ref().map(|tag| tag.host.as_str());
        self.durations.as_mut()?.estimate(host, console)
    }

    /// Journals the run's `release` line of `slots`, held `held_seconds`, with how the run `ended` and the run's remote
    /// tag, and files the run in the durations store in the same hold of the journal mutex when it took a slot of its own
    /// and reached a verdict.
    fn write_release(&mut self, slots: Vec<String>, held_seconds: f64, ended: Option<&Ended>, console: &mut Console) {
        let facts = ended.and_then(|ended| ended.facts);
        let routing = if self.routing.is_empty() {
            None
        } else {
            Some(Box::new(std::mem::take(&mut self.routing)))
        };
        let release = JournalEvent::Release {
            slots,
            held_seconds,
            status: ended.map(|ended| ended.status),
            facts,
            trace: std::mem::take(&mut self.trace),
            cold: self.cold,
            path: self.tailscale_path(console),
            routing,
        };
        let remote = self.tag.as_ref();
        let filing = self
            .durations
            .as_ref()
            .and_then(|durations| durations.filing(remote.map(|tag| tag.host.as_str()), facts, self.cold));
        let filed = self
            .journal
            .write_then(&release, remote, console, |time| filing.as_ref().map(|filing| filing.file(time)));
        if let (Some(durations), Some(Some(filed))) = (&mut self.durations, filed) {
            durations.filed(filed, console);
        }
    }

    /// Starts reading Tailscale's path to the builder of `remote`, whose call returned, on a thread of its own, ended by
    /// the run's Ctrl+C; `None`, with a note in the log, when the thread cannot be started.
    fn start_tailscale_read(&self, remote: &RemoteRun, console: &mut Console) -> Option<tailscale::PendingPath> {
        let seams = &self.request.test_seams;
        let read = tailscale::ReadOf {
            alias: remote.builder.alias.clone(),
            status_flag: seams.tailscale_status.clone(),
            worktree: remote.root.clone(),
            interrupt: self.host.interrupt,
            delay: seams.tailscale_delay_ms.map(Duration::from_millis),
            hold_start: seams.tailscale_hold_start_ms.map(Duration::from_millis),
        };
        tailscale::PendingPath::start(read)
            .map_err(|why| console.note(&format!("gate: tailscale path not read: {why}")))
            .ok()
    }

    /// Tailscale's path to the builder the routed run's call went to, as its `release` line says it: taken only when
    /// its read has finished, never waited on (but for `--test-tailscale-wait-ms`); `None` when unknown and for a run
    /// that made no builder call. The log alone notes `gate: tailscale path not read: <why>` for a read that failed,
    /// timed out or was interrupted, `gate: tailscale path not read in time for the release line` for one not finished,
    /// and `gate: tailscale path read failed` for one whose thread ended without an answer ([`tailscale::Taken::note`]).
    fn tailscale_path(&mut self, console: &mut Console) -> Option<String> {
        let pending = self.tailscale_read.take()?;
        let wait = self.request.test_seams.tailscale_wait_ms.map(Duration::from_millis);
        let taken = pending.taken(wait);
        if let Some(note) = taken.note() {
            console.note(&note);
        }
        taken.journal_word()
    }

    /// Rebuilds the durations store once the run has released, when a read of the run asked for it, unless a Ctrl+C
    /// comes before or during the rebuild.
    fn rebuild_durations(&mut self, console: &mut Console) {
        if let (Some(durations), Some(lock)) = (&mut self.durations, self.journal.mutex()) {
            durations.rebuild(lock, self.host.interrupt, console);
        }
    }

    /// Asks a light parent whose slot does not cover this run, once it dropped its `--no-build` and asks for a heavy
    /// slot, whether it lends that slot before the run queues, as [`Run::route`] asked of the nesting the run was read
    /// with; a run already lent its parent's slot keeps it, and a run that is never lent ([`never_lent`]) asks for none.
    fn lend_again(&mut self, console: &mut Console) {
        if !self.lent && !never_lent(self.request) {
            self.lent = self.lend_before_queue(console);
        }
    }

    /// Whether the light parent whose slot does not cover the run lends it that slot before it queues
    /// ([`wait::lent_before_queue`]), its lend marker written under the floor of its ceiling holding the beside mutex
    /// the lend was decided under. A marker that cannot be written lends nothing: the run queues.
    fn lend_before_queue(&mut self, console: &mut Console) -> bool {
        let Nesting::Under(parent) = self.nesting else {
            return false;
        };
        let Some(beside) = wait::lent_before_queue(self.root, &mut self.survey, console) else {
            return false;
        };
        self.lend = self.lend_marker(parent.pid, Figures::floor(self.request.timeout).ceiling, None, console);
        drop(beside);
        self.lend.is_some()
    }

    /// The lend marker of this run on the slot of its light parent `parent_pid`, under `ceiling`, with what the
    /// durations store `expected` of the run; `None` when it cannot be written, said.
    fn lend_marker(&self, parent_pid: u32, ceiling: u64, expected: Option<&Map<String, Value>>, console: &mut Console) -> Option<LendMarker> {
        let of = ClaimOf {
            gate: &self.gate,
            ceiling,
            log: self.log.path(),
            remote: None,
            reason: self.request.reason.as_deref(),
            expected,
        };
        LendMarker::write(&self.root.path, parent_pid, &of, console)
    }

    /// Journals the queue of the run `route` sends: with `notRouted` for a heavy or light gate kept here for a reason the
    /// journal names ([`route::not_routed`]), with the remote tag for a routed one. A gate a parent's slot covers
    /// journals `covered` with the parent's pid in place of the queue, then writes its covered marker ([`Covered`]). A
    /// gate its light parent lent its slot before it queued journals nothing here. A routed run keeps the moment of its
    /// queue line in [`Run::queued_at`], which its local take counts from when the full remote pool sent it back.
    /// A queue line of a run whose command runs here on a hidden desktop writes `desktop: "hidden"` after its last
    /// routing field; a routed run leaves it out, as its `remote` fields say it left this machine.
    fn queue(&mut self, route: &Route, console: &mut Console) {
        if self.lent {
            return;
        }
        if matches!(route, Route::Routed(_)) {
            self.queued_at = Some(Instant::now());
        }
        if let Some(parent) = self.nesting.covering() {
            let routable = match route {
                Route::Local {
                    reason: Some(gate_router::LocalReason::RoutableUnderParent { pattern }),
                } => Some(pattern.clone()),
                _ => None,
            };
            self.cover(parent.pid, routable, console);
            return;
        }
        let sent = self.sent.take();
        self.routing.not_routed = route::not_routed(route, sent.as_ref());
        self.routing.sent_words = sent.map(|sent| sent.text);
        self.routing.reason = route::queue_reason(route, self.request.reason.as_deref());
        let event = JournalEvent::Queue {
            log: self.log.path().to_string_lossy().into_owned(),
            not_routed: self.routing.not_routed.clone(),
            reason: self.routing.reason.clone(),
            pinned: self.request.builder.is_some(),
            sent_words: self.routing.sent_words.clone(),
            desktop_hidden: self.request.desktop_hidden && !matches!(route, Route::Routed(_)),
        };
        self.journal.write(&event, self.tag.as_ref(), console);
    }

    /// Journals `covered` with the pid of the parent gate `parent_pid` whose slot covers the run and, when its command
    /// would route without that parent ([`gate_router::LocalReason::RoutableUnderParent`]), the `routable` pattern it
    /// matches, then writes its covered marker ([`Covered`]).
    fn cover(&mut self, parent_pid: u32, routable: Option<String>, console: &mut Console) {
        self.journal
            .write(&JournalEvent::Covered { parent_pid, routable }, self.tag.as_ref(), console);
        self.covered = Some(Covered::write(&self.root.path, &self.gate, parent_pid, console));
    }

    /// Runs the command where `route` sends it: on the builder, and here after a fallback; or here ([`Run::here`]), as
    /// the words `local` says when it dropped the command's `--no-build` ([`Run::local_words`]). How the run ended, with
    /// the words a run here ran, whose passing build clears the worktree's nothing-back record
    /// ([`Run::clear_nothing_back`]); `None` when a Ctrl+C ended a wait for a slot or for the remote client to start.
    fn through(
        &mut self,
        route: &Route,
        plan: Plan,
        local: Option<HereWords>,
        hold: &mut Hold,
        console: &mut Console,
    ) -> Option<(Ended, Option<HereWords>)> {
        let planned = match route {
            Route::Local { .. } | Route::Stage(_) => self.plan_local(plan, local, console),
            Route::Routed(remote) => match self.routed(remote, hold, console) {
                Remotely::Ended(ended) => return Some((ended, None)),
                Remotely::Interrupted => return None,
                // A light run that dropped its `--no-build` before its route falls back to the words it left.
                Remotely::Here => self
                    .plan_local(plan, local, console)
                    .and_then(|(plan, _)| self.plan_here(remote, plan, console)),
                Remotely::Staged(_) => unreachable!("only a commit's stage ends staged"),
                Remotely::HandOver(handover) => {
                    self.handed_over = Some(handover);
                    return None;
                }
            },
            Route::Refused(_) => unreachable!("run returns a refused pin's usage status before the run goes through"),
        };
        let (plan, here) = match planned {
            Ok(planned) => planned,
            Err(ended) => return Some((ended, None)),
        };
        let stage = match route {
            Route::Stage(remote) => Some(remote.as_ref()),
            Route::Local { .. } | Route::Routed(_) | Route::Refused(_) => None,
        };
        let ended = self.here(plan, stage, hold, console)?;
        // A light run a critical request sent to a builder ran its words there; one that came back keeps them, since
        // its fallback cleared its tag ([`Run::give_up`]).
        Some((ended, here.filter(|_| self.tag.is_none())))
    }

    /// Runs the command here. A gate a parent's slot covers takes no slot; nor does one whose light parent lends it its
    /// slot while a critical request drains, before it queued or as it waits ([`Run::on_parent`]). Any other gate takes
    /// a slot into `hold`, one whose parent's slot does not cover it saying so first, before any wait line. A light run
    /// its start decision kept here that a critical request holds back with no place beside it asks once whether its
    /// command would route on heavy ([`route::route_as_heavy`]): when it would, it says so, closes its log and runs on
    /// the builder ([`Run::routed`]), its remote tag naming the request; a fallback, a command that would not route, or
    /// a log in another worktree of its repo sends it back to its wait here, keeping the instant it queued; a command
    /// the heavy decision refuses ends the run with the usage status ([`Run::route_held_back`]). A commit with a
    /// `stage` runs its pre-commit hooks on that builder once it holds its own slot, and starts only as the stage says
    /// ([`Run::stage`]). How the run ended; `None` when a Ctrl+C ended the wait for a slot or for the remote client to
    /// start.
    fn here(&mut self, plan: Plan, stage: Option<&RemoteRun>, hold: &mut Hold, console: &mut Console) -> Option<Ended> {
        self.open_log(console);
        let nesting = self.nesting;
        let floor = Figures::floor(self.request.timeout);
        if nesting.covering().is_some() {
            return Some(self.command(plan, floor, console));
        }
        if let Nesting::Under(parent) = nesting {
            if self.lent {
                return Some(self.on_parent(parent, plan, floor, console));
            }
            console.err(&parent.uncovered_line(self.request.slot));
        }
        loop {
            match self.take_own(hold, console) {
                Taking::Took(took, figures) => {
                    hold.took = Some(took);
                    return Some(self.staged_command(plan, stage, figures, console));
                }
                Taking::Lent(figures) => return Some(self.lent_as_it_waited(plan, hold, figures, console)),
                Taking::Interrupted => return None,
                // Only a remote pool has a wait limit, so a local take never times out.
                Taking::Full => unreachable!("a local pool is never full past a limit"),
                Taking::HeldBack { by, queued } => match self.route_held_back(by, queued, hold, console) {
                    Remotely::Ended(ended) => return Some(ended),
                    Remotely::Interrupted => return None,
                    // Back to its wait, in its first place.
                    Remotely::Here => {}
                    Remotely::Staged(_) => unreachable!("only a commit's stage ends staged"),
                    Remotely::HandOver(_) => unreachable!("a rerouted run never hands over"),
                },
            }
        }
    }

    /// Runs the commit's pre-commit hooks on the builder of its `stage` before the commit starts here, the commit's own
    /// slot held throughout: says so, then tries the stage's builders as a routed run tries its own
    /// ([`Run::try_builders`]), under the commit's `figures`. Its remote slot is taken into a hold of its own, whose take
    /// and release are not journalled; the run names the stage's builder as its remote tag only while the stage runs,
    /// and its log is closed while the client writes to it. The release's `stage` is set for a stage that fell back or
    /// whose command started ([`Run::journal_stage`]). The commit starts under what is left of its ceiling once a stage
    /// fell back before its command ran, or once its hooks passed ([`Run::after_stage`]); a Ctrl+C before its command
    /// started ends it as one before a command started does, its log reopened, so its slot is released as any run's.
    fn stage(&mut self, remote: &RemoteRun, figures: Figures, console: &mut Console) -> Staging {
        console.err(&format!("gate: running the commit's pre-commit hooks on {}", remote.builder.alias));
        let started = Instant::now();
        self.close_log(console);
        self.staging = Some(figures);
        self.tag = Some(RemoteTag {
            host: remote.builder.alias.clone(),
            key: remote.key.clone(),
            critical_pid: None,
        });
        let mut hold = Hold::nothing();
        let (remotely, _) = self.try_builders(remote, &mut hold, console);
        self.staging = None;
        // A fallback took the tag; the stage then names the builder it was decided for.
        let host = self.tag.take().map_or_else(|| remote.builder.alias.clone(), |tag| tag.host);
        if let Some(taken) = hold.taken.take() {
            slots::delete_claim(&taken.held, console);
            drop(taken);
            slots::wake_waiters(self.root, &mut self.survey, console);
        }
        self.journal_stage(&remotely, &host, &remote.key, started);
        let figures = left_after(figures, started.elapsed());
        match remotely {
            Remotely::Interrupted => {
                self.open_log(console);
                Staging::Ended(self.interrupted_before_start(console))
            }
            Remotely::Ended(ended) => Staging::Ended(ended),
            Remotely::Here => {
                self.open_log(console);
                Staging::Commit(figures, None)
            }
            Remotely::Staged(called) => {
                self.open_log(console);
                self.after_stage(&called, &host, figures, console)
            }
            Remotely::HandOver(_) => unreachable!("a commit's stage never hands over"),
        }
    }

    /// How the commit goes on once its stage's command ran on `host`, as the client's `outcome` says: it starts under
    /// `figures` once the hooks passed, saying so, unless a Ctrl+C came by then, which ends it with the fixes staged.
    /// It ends without starting when the stage was refused or its apply failed, as a failed gate, the sync-back having
    /// said why, when the hooks failed, with their status, and when their result never came back, saying so.
    fn after_stage(&mut self, outcome: &RemoteOutcome, host: &str, figures: Figures, console: &mut Console) -> Staging {
        let (line, interrupted) = match outcome.staged {
            Some(Staged::Applied(files)) => (
                format!("gate: staged the hooks' fixes to {files} files from {host}; committing"),
                "gate: the run was interrupted; the hooks' fixes are applied and staged",
            ),
            Some(Staged::Clean) => (
                format!("gate: the hooks passed on {host}; committing"),
                "gate: the run was interrupted; the hooks passed and nothing was changed",
            ),
            Some(other) => return Staging::Ended(self.stage_ended(unstarted_status(other), None, console)),
            None => return Staging::Ended(self.not_brought_back(host, console)),
        };
        console.err(&line);
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return Staging::Ended(self.stage_ended(i64::from(CONTROL_C_EXIT.cast_signed()), Some(interrupted), console));
        }
        Staging::Commit(figures, outcome.checked.clone())
    }

    /// Runs the command under `figures` once the run holds its slot: a commit with a `stage` first runs its pre-commit
    /// hooks on that builder ([`Run::stage`]) and starts only as the stage says, its child pointed at the forwarder
    /// hooks folder once the hooks passed there ([`Run::skip_hooks`]).
    fn staged_command(&mut self, plan: Plan, stage: Option<&RemoteRun>, figures: Figures, console: &mut Console) -> Ended {
        let Some(remote) = stage else {
            return self.command(plan, figures, console);
        };
        let (plan, figures) = match self.stage(remote, figures, console) {
            Staging::Ended(ended) => return ended,
            Staging::Commit(figures, None) => (plan, figures),
            Staging::Commit(figures, Some(Err(why))) => {
                console.err(&commit::forward::no_skip_line(&why));
                (plan, figures)
            }
            Staging::Commit(figures, Some(Ok(checked))) => match self.skip_hooks(plan, remote, checked, console) {
                Ok(plan) => (plan, figures),
                Err(ended) => return ended,
            },
        };
        self.command(plan, figures, console)
    }

    /// The plan of a commit's child once its stage on `remote` passed, having `checked` what it did: the old forwarder
    /// folders swept first ([`commit::forward::sweep`]), their failures noted in the log alone, then the real hooks
    /// folder read and this run's forwarder folder written ([`commit::forward::skip`]), and the child planned again with
    /// the variables that point it there. When no skip can be made, says why, and the child of `plan` runs the local
    /// hooks again.
    fn skip_hooks(&mut self, plan: Plan, remote: &RemoteRun, checked: Checked, console: &mut Console) -> Result<Plan, Ended> {
        for line in commit::forward::sweep(&self.root.path, SystemTime::now()) {
            console.note(&line);
        }
        let root = PathBuf::from(&remote.root);
        let bounds = git::GitBounds::of(&self.request.test_seams);
        let real = git::Git::find(&root)
            .map_err(git::GitError::Failed)
            .and_then(|found| commit::stage::real_hooks_folder(&root, &found, bounds))
            .map_err(String::from);
        let config_count_set = Variables::from_process().is_set("GIT_CONFIG_COUNT");
        let owner = (self.gate.pid, self.gate.start_ms);
        let skip = match commit::forward::skip(&self.root.path, owner, config_count_set, real, &checked) {
            Ok(skip) => skip,
            Err(why) => {
                console.err(&commit::forward::no_skip_line(&why));
                return Ok(plan);
            }
        };
        let set: Vec<(&str, &str)> = skip.variables.iter().map(|(name, value)| (*name, value.as_str())).collect();
        // The first plan said what it had to of the command's priority; this one says it no more.
        let adjusted = Adjusted {
            withheld: &[],
            set: &set,
            quiet: true,
        };
        let plan = self.replan_with(&plan.words, adjusted, console)?;
        self.forwarded = Some(Forwarded {
            forwarders: skip.forwarders,
            checked,
            root,
        });
        Ok(plan)
    }

    /// The status of a run whose command exited `exited`: for a commit run whose child was pointed at a forwarder
    /// folder, once the commit it made is checked against what its stage checked ([`commit::forward::commit_checked`]),
    /// a passing one is [`COMMIT_UNCHECKED`] when the commit is not the one checked or cannot be checked, its line said.
    /// The commit is never undone, and the folder is kept for the sweep. Any other run's is `exited`.
    fn check_commit(&mut self, exited: i64, console: &mut Console) -> i64 {
        let Some(forwarded) = self.forwarded.take() else {
            return exited;
        };
        let bounds = git::GitBounds::of(&self.request.test_seams);
        let checked = git::Git::find(&forwarded.root)
            .map_err(|why| commit::forward::cannot_check_line(&why))
            .and_then(|found| commit::forward::commit_checked(&forwarded.root, &found, bounds, &forwarded.checked));
        if let Err(line) = &checked {
            console.err(line);
        }
        forwarded.forwarders.end();
        match checked {
            Err(_) if exited == 0 => COMMIT_UNCHECKED,
            _ => exited,
        }
    }

    /// Ends a commit whose stage's command ran on `host` but whose result never came back, saying so: failed, or as an
    /// interrupt when a Ctrl+C is raised.
    fn not_brought_back(&mut self, host: &str, console: &mut Console) -> Ended {
        let line = format!("gate: commit refused: the hooks ran on {host} but their result could not be brought back; nothing was written");
        let status = if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            i64::from(CONTROL_C_EXIT.cast_signed())
        } else {
            GATE_FAILED
        };
        self.stage_ended(status, Some(&line), console)
    }

    /// Sets the release's `stage` for a stage of `host` and `key` that began at `started` and fell back, or whose
    /// command started, as `remotely` says it ended; a stage a Ctrl+C or a pinned end stopped before then sets none.
    fn journal_stage(&mut self, remotely: &Remotely, host: &str, key: &str, started: Instant) {
        let (status, outcome) = match remotely {
            Remotely::Interrupted | Remotely::Ended(_) => return,
            Remotely::Here => (None, StageOutcome::FellBack),
            Remotely::Staged(called) => stage_outcome(called),
            Remotely::HandOver(_) => unreachable!("a commit's stage never hands over"),
        };
        self.routing.stage = Some(StageFacts {
            host: host.to_owned(),
            key: key.to_owned(),
            status,
            outcome,
            seconds: started.elapsed().as_secs_f64(),
        });
    }

    /// Ends a commit that never starts after its stage with `status`, no verdict, saying `line` when there is one, and
    /// completes the log.
    fn stage_ended(&mut self, status: i64, line: Option<&str>, console: &mut Console) -> Ended {
        if let Some(line) = line {
            console.err(line);
        }
        self.log_owed_end_load(None, console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!("gate: could not write to {}: {error}", self.log.path().display()));
        }
        Ended { status, facts: None }
    }

    /// Asks once whether the light run the critical request of gate `by` held back, out of the queue it joined at
    /// `queued`, would route on heavy, and runs it on the builder when it would ([`Run::here`]). How the run ended
    /// there; [`Remotely::Here`] when it goes back to its wait here, its command not routing or its route fallen back.
    /// A run the heavy decision refuses ends with the usage status, its lines appended to its log as a run refused at
    /// its start writes them ([`ended_at_route`]). The lines the route says are held, not written to the log, as a heavy
    /// routed run's are before its log opens: a fallback removes the log the client wrote, and the reopened log takes
    /// them, the fallback line after them.
    fn route_held_back(&mut self, by: u32, queued: Instant, hold: &mut Hold, console: &mut Console) -> Remotely {
        self.may_reroute = false;
        self.queued_at = Some(queued);
        console.detach();
        let as_heavy = match &self.would {
            Some(decision) => route::route_as_heavy(self.request, decision, by, console),
            None => route::AsHeavy::Here,
        };
        let (remote, warm_hash, spare_folders) = match as_heavy {
            route::AsHeavy::Routed(remote, warm_hash, spare_folders) => (remote, warm_hash, spare_folders),
            route::AsHeavy::Here => {
                // It waits on, held back like any light gate, its log taking the notes the decision held.
                if let Some(writer) = &self.writer {
                    console.attach(writer);
                }
                return Remotely::Here;
            }
            route::AsHeavy::Refused => {
                self.close_log(console);
                finish_log(&self.log, console);
                return Remotely::Ended(Ended {
                    status: i64::from(USAGE_STATUS),
                    facts: None,
                });
            }
        };
        self.close_log(console);
        self.warm_hash = warm_hash;
        self.spare_folders = spare_folders;
        self.rerouted_for = Some(by);
        self.tag = Some(RemoteTag {
            host: remote.builder.alias.clone(),
            key: remote.key.clone(),
            critical_pid: Some(by),
        });
        let remotely = self.routed(&remote, hold, console);
        if matches!(remotely, Remotely::Here) {
            self.rerouted_for = None;
            self.queued_at = Some(queued);
            self.open_log(console);
        }
        remotely
    }

    /// Waits for and takes the run's own slot of its pool into `hold`, or the machine for a critical run; a no-slot run
    /// takes nothing and waits for nothing ([`Run::take_nothing`]).
    fn take_own(&mut self, hold: &mut Hold, console: &mut Console) -> Taking {
        match Takes::of(self.nesting.takes(self.request.slot)) {
            Takes::Pool(pool) => self.take(pool, self.queued_at, None, &mut hold.taken, console),
            Takes::Machine => self.take_machine(&mut hold.machine, console),
            Takes::Nothing => self.take_nothing(console),
        }
    }

    /// Starts a no-slot run at once: no ticket, claim or mutex, and no waiter woken. It journals a `take` of no slot,
    /// waited for nothing, naming the parent gate it runs under when there is one.
    fn take_nothing(&mut self, console: &mut Console) -> Taking {
        let took = Instant::now();
        let parent_pid = self.nesting.uncovering().map(|parent| parent.pid);
        self.routing.parent_pid = parent_pid;
        self.journal
            .write(&take_event(Vec::new(), 0.0, Vec::new(), parent_pid), self.tag.as_ref(), console);
        Taking::Took(took, Figures::floor(self.request.timeout))
    }

    /// Runs the command on the slot of the light parent that lent it as the gate waited ([`Run::on_parent`]), under the
    /// `figures` of its take; `hold`'s time starts at the end of the wait, which a release journalled for a command that
    /// never ran counts from.
    fn lent_as_it_waited(&mut self, plan: Plan, hold: &mut Hold, figures: Figures, console: &mut Console) -> Ended {
        let nesting = self.nesting;
        let Nesting::Under(parent) = nesting else {
            unreachable!("only a gate under a light parent is lent its parent's slot")
        };
        hold.took = Some(Instant::now());
        self.on_parent(parent, plan, figures, console)
    }

    /// Runs the command on the slot of the light parent `parent`, which lends it while a critical request drains:
    /// journals `parent` with the parent's pid, then says so and runs it, so a reader that sees the line finds its
    /// event. The run takes, claims and releases no slot. Its command keeps the marker of this gate as a heavy holder
    /// ([`Plan::prepare`]), so a gate nested in it runs covered by the lend and asks for none of its own. The command
    /// runs under `figures`.
    fn on_parent(&mut self, parent: &Parent, plan: Plan, figures: Figures, console: &mut Console) -> Ended {
        self.lent = true;
        self.journal.write(&JournalEvent::Parent { parent_pid: parent.pid }, None, console);
        console.err(&format!(
            "gate: running under the {} slot of gate {} while a critical request drains; taking no slot",
            parent.held.as_str(),
            parent.pid
        ));
        self.command(plan, figures, console)
    }

    /// Runs the routed command on the builder, and on the later builders of the route after a refusal for a reason
    /// worth another builder ([`RETRIED`]): a locked desktop run first takes this PC's desktop queue, waiting up to its
    /// ceiling behind another locked desktop run of this PC and ending `desktop` past it; then the run takes the
    /// client's work-folder key lock once, the worktree's on every builder, both held until the remote attempt ends
    /// ([`Run::take_locks`]), then tries each builder in turn ([`Run::attempt`]), its remote slot taken into `hold` and
    /// freed when it falls back. A key lock another run of the worktree holds is waited for up to its bound, and one
    /// that stays held, like a client not ready, falls back here before any remote slot is taken; a pinned, `--os`,
    /// desktop, `--lock` or `--godot` run ends instead ([`Run::pin_ended`]). Each later candidate is built when it is tried
    /// ([`Run::next_candidate`]) and says its route lines once the fallback line naming it is said; the run's remote tag
    /// names it from its take on. A run whose last attempt fell back runs here, its local take counting from the run's
    /// queue line only when that fallback was the full remote pool; one a Ctrl+C or the client ended ends as it did,
    /// and an `--os`, desktop, `--lock` or `--godot` run whose walk found no builder left ends failed.
    fn routed(&mut self, remote: &RemoteRun, hold: &mut Hold, console: &mut Console) -> Remotely {
        let (remotely, last) = self.try_builders(remote, hold, console);
        // Only a run whose last fallback is the full remote pool counts its local take from its own queue line; the
        // local take of every other fallback counts from the take itself, as a run that never fell back does.
        if last != Some(FallbackReason::Full) {
            self.queued_at = None;
        }
        remotely
    }

    /// The locks of the routed run `remote`'s remote attempt, taken in order, and the walk its attempts start from: a
    /// locked desktop run first takes this PC's desktop queue ([`Run::take_desktop_queue`]), so while another locked
    /// run is ahead of it it waits holding no key and no slot; then every run takes its work folder's key
    /// ([`Run::take_key`]). The walk's remote budget is already spent by the queue and key waits of a run that never
    /// runs here, a desktop, `--lock` or `--godot` run ([`key_walk`]). Else how
    /// the run goes on, as the take that failed ended it; a queue it could not take holds nothing.
    ///
    /// A run that took a later work folder of its worktree goes on as the run in that folder ([`RemoteRun::for_lane`]),
    /// returned with the locks; `None` for one in the worktree's own.
    fn take_locks(&mut self, remote: &RemoteRun, console: &mut Console) -> Result<(Locks, Walk, Option<RemoteRun>), Remotely> {
        self.lane = None;
        let (queue, queued) = self.take_desktop_queue(remote, console)?;
        // The key lock reads neither figure of the call; no take has resolved them yet. A sibling that fails its check
        // again sends nothing: the run falls back here before it takes the lock or a slot.
        let KeyTaken { held, waited } = self.take_key(remote, queued, console)?;
        let in_lane = self.lane.as_ref().filter(|lane| lane.number > 1).map(|lane| remote.for_lane(lane.number));
        let folder = in_lane.as_ref().unwrap_or(remote);
        // Under the key lock, once a run: the key is the same for every builder the run tries.
        worktree_record::leave(&self.root.path, &folder.root, &folder.repo, &folder.key, console);
        // One drain session for every attempt and poll of the run.
        let walk = key_walk(self.request, self.is_desktop(remote), queued, waited);
        Ok((Locks { _key: held, _queue: queue }, walk, in_lane))
    }

    /// The attempts of [`Run::routed`], and the reason of the last builder's fallback when a builder's attempt fell back,
    /// a walk over the later builders a Ctrl+C ended after it included, and `inputs` for a built-here record that cannot
    /// be removed before an attempt ([`Run::clear_built_here`]); `None` when the run fell back before any attempt for
    /// another reason, its locks not taken ([`Run::take_locks`]), or an attempt ended it.
    fn try_builders(&mut self, remote: &RemoteRun, hold: &mut Hold, console: &mut Console) -> (Remotely, Option<FallbackReason>) {
        // Nothing is held until an attempt takes a remote slot: a pinned run that ends before then counts no time held,
        // and a run that falls back here sets it again at its local take.
        hold.took = None;
        let pinned = self.request.builder.is_some();
        if let Err(why) = self.client.ready() {
            return (
                self.fell_back(remote, FallbackReason::Client, &RemoteOutcome::not_started(why), console),
                None,
            );
        }
        // The locks are held until the whole remote attempt, every builder it hops to included, has ended.
        let (_locks, mut walk, in_lane) = match self.take_locks(remote, console) {
            Ok(taken) => taken,
            Err(remotely) => return (remotely, None),
        };
        let remote = in_lane.as_ref().unwrap_or(remote);
        loop {
            // Before each attempt, whose builder may plan another drop, so a run killed on the builder leaves its
            // entries cleared. A record that cannot be removed would outlast the build there: the run falls back here.
            let goes = walk.current.as_deref().unwrap_or(remote);
            if let Err(line) = self.clear_built_here(goes) {
                console.err(&line);
                let reason = FallbackReason::Inputs;
                return (self.fell_back(goes, reason, &RemoteOutcome::not_started(line), console), Some(reason));
            }
            let refusal = match self.attempt_once_more(remote, &mut walk, hold, console) {
                Attempt::Done(remotely) => return (remotely, None),
                Attempt::Refused(refusal) => refusal,
            };
            // A stale gate whose own preflight refused a builder of the installed gate's build gives the attempt up as
            // any version fallback does and hands the run to that gate; returning lets the key lock go.
            if let Some(handover) = self.hands_over(&refusal.outcome) {
                let Refusal { reason, outcome, held } = refusal;
                hold.took = None;
                self.give_up(reason, &outcome, held, console);
                console.err(&format!(
                    "gate: this gate is {}, the installed one is {}; handing the run to it",
                    build_version(),
                    handover.version
                ));
                return (Remotely::HandOver(handover), Some(reason));
            }
            // The builder whose attempt was refused: the one whose slot the attempt took, or whose pool stayed full.
            let refused = walk.current.take();
            let current = refused.as_deref().unwrap_or(remote);
            if pinned {
                // A pinned run ends on its builder's refusal, its slot kept in the hold its release lets go; one the
                // full pool turned away took none, so its take is still unset.
                let Refusal { reason, outcome, held } = refusal;
                hold.taken = held;
                let said = self.drop_warm_record(current, reason);
                self.forget_builder(current, reason, console);
                return (self.pin_ended(reason, &outcome, said.as_deref(), NotHere::Pinned, console), Some(reason));
            }
            let reason = refusal.reason;
            match self.after_refusal(remote, current, refusal, (&mut walk, hold), console) {
                Ok(next) => walk.current = Some(next),
                Err(remotely) => return (remotely, Some(reason)),
            }
        }
    }

    /// Ends the attempt on `current` that the builder refused ([`Refusal`]): drops the warm-up record a `layout` refusal
    /// leaves stale ([`Run::drop_warm_record`]), gives the attempt up ([`Run::give_up`]), its slot let go and its lines
    /// noted before anything of the next builder is built, then looks for the next builder of the routed run `first`
    /// ([`Run::next_candidate`]). The next builder's run, once the fallback line naming it and its route lines are said
    /// and the run's remote tag names it; else how the run ends: here, saying so, or, when a Ctrl+C ended the walk, as
    /// an interrupt before the command started, saying only why the builder did not run it. An `--os`, desktop, `--lock` or
    /// `--godot` run never runs here ([`Run::never_here`]): its next builder is looked for before the attempt is given up, and a walk
    /// with none left ends the run on `current` ([`Run::pin_ended`]), its slot kept in `hold` for the release to let go.
    fn after_refusal(
        &mut self,
        first: &RemoteRun,
        current: &RemoteRun,
        refusal: Refusal,
        (walk, hold): (&mut Walk, &mut Hold),
        console: &mut Console,
    ) -> Result<Box<RemoteRun>, Remotely> {
        let Refusal { reason, outcome, held } = refusal;
        let said = self.drop_warm_record(current, reason);
        self.forget_builder(current, reason, console);
        // A connection lost once the command started ends the walk: the command may have run once already.
        let never_here = self.never_here(current);
        let early = never_here.map(|_| {
            if outcome.lost_mid_run {
                Next::Here
            } else {
                self.next_candidate(first, reason, walk, console)
            }
        });
        if let (Some(Next::Here), Some(not_here)) = (&early, never_here) {
            hold.taken = held;
            return Err(self.pin_ended(reason, &outcome, said.as_deref(), not_here, console));
        }
        // The refused attempt's slot is let go here: the run holds nothing until it takes another.
        hold.took = None;
        let host = self.give_up(reason, &outcome, held, console);
        let found = match early {
            Some(next) => next,
            None => self.next_candidate(first, reason, walk, console),
        };
        let next = match found {
            Next::Interrupted => {
                console.err(&fallback_head(&host, reason, outcome.detail.as_deref()));
                return Err(Remotely::Ended(self.interrupted_before_start(console)));
            }
            Next::Here => None,
            Next::Builder(next) => Some(next),
        };
        let goes = next.as_ref().map(|next| next.builder.alias.as_str());
        console.err(&fallback_line(&host, reason, outcome.detail.as_deref(), goes));
        if let Some(line) = &said {
            console.err(line);
        }
        let next = next.ok_or(Remotely::Here)?;
        next.lines().iter().for_each(|line| console.err(line));
        self.tag = Some(RemoteTag {
            host: next.builder.alias.clone(),
            key: next.key.clone(),
            critical_pid: self.rerouted_for,
        });
        Ok(next)
    }

    /// One attempt of the routed run `first` on the builder the `walk` goes to ([`Run::attempt`]), and, when the builder
    /// refused it `replaced` ([`Walk::tries_again`]), as a helper of another build that a push left while the box waited
    /// refuses, one more call of that same builder, pinned or not, under the slot the attempt took, which the run keeps,
    /// so no waiter takes it and the retry reaches no other builder: the new box runs the installed build
    /// ([`Run::try_again`]). A Ctrl+C raised by then ends the run as an interrupt before the command started, after
    /// the attempt is given up and the fallback head said, as [`Run::after_refusal`] ends it.
    fn attempt_once_more(&mut self, first: &RemoteRun, walk: &mut Walk, hold: &mut Hold, console: &mut Console) -> Attempt {
        let attempt = self.attempt(first, walk, hold, console);
        let current = walk.current.as_deref().unwrap_or(first).clone();
        let (refusal, figures) = match attempt {
            Attempt::Refused(refusal) => match walk.tries_again(&current, &refusal) {
                Some(figures) => (refusal, figures),
                None => return Attempt::Refused(refusal),
            },
            done @ Attempt::Done(_) => return done,
        };
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            let Refusal { reason, outcome, held } = refusal;
            hold.took = None;
            let host = self.give_up(reason, &outcome, held, console);
            console.err(&fallback_head(&host, reason, outcome.detail.as_deref()));
            return Attempt::Done(Remotely::Ended(self.interrupted_before_start(console)));
        }
        self.try_again(refusal, &current, hold, console);
        self.call_builder(&current, hold, (figures, &walk.session, &mut walk.waited), console)
    }

    /// Ends the attempt on `current` that a `replaced` refusal ended before the run calls the same builder once more
    /// under the remote slot the attempt took, which it keeps in `hold`: its claim stands, no waiter is woken and no
    /// ticket queued. Journals the fallback, then a take of that slot under the same tag with no wait, so a journal
    /// reader sees the run holding the builder's slot again; gathers the attempt's lines into the log's notes
    /// ([`Run::note_attempt`]), and says `gate: remote <host> replaced; trying <host> again`. Its route lines, said at
    /// its first attempt, are not said again.
    fn try_again(&mut self, refusal: Refusal, current: &RemoteRun, hold: &mut Hold, console: &mut Console) {
        let Refusal { reason, outcome, held } = refusal;
        self.routing.fell_back.push(reason);
        self.journal.write(&JournalEvent::Fallback { reason }, self.tag.as_ref(), console);
        if let Some(taken) = &held {
            let take = take_event(vec![taken.held.name().to_owned()], 0.0, Vec::new(), self.routing.parent_pid);
            self.journal.write(&take, self.tag.as_ref(), console);
        }
        hold.taken = held;
        self.note_attempt(&outcome, console);
        let host = self.tag.as_ref().map_or_else(String::new, |tag| tag.host.clone());
        let again = format!("{} again", current.builder.alias);
        console.err(&fallback_line(&host, reason, outcome.detail.as_deref(), Some(&again)));
    }

    /// Where the routed run `first` goes after a fallback for `reason`: the first builder in score order the `walk` has
    /// not tried, each looked at counted as tried, at most once a builder ([`Walk::tried`]): `first` itself when a
    /// several-pool wait took another builder's slot, else the first of its later candidates that is built
    /// ([`route::later_run`]), or was built for that wait, one skipped for a reason noted in the log naming it; here
    /// when the reason is not worth another builder ([`RETRIED`]) or no builder is left. A Ctrl+C raised before a
    /// candidate is built, or by the time its build returned, built or skipped, ends the walk.
    fn next_candidate(&self, first: &RemoteRun, reason: FallbackReason, walk: &mut Walk, console: &mut Console) -> Next {
        if !RETRIED.contains(&reason) {
            return Next::Here;
        }
        let Some(decision) = self.would.as_ref() else {
            return Next::Here;
        };
        let interrupted = || self.host.interrupt.is_some_and(Interrupt::is_raised);
        if walk.tried.insert(first.builder.alias.clone()) {
            if interrupted() {
                return Next::Interrupted;
            }
            return Next::Builder(Box::new(first.clone()));
        }
        for candidate in &first.later {
            if !walk.tried.insert(candidate.alias.clone()) {
                continue;
            }
            if interrupted() {
                return Next::Interrupted;
            }
            if let Some(at) = walk.built.iter().position(|run| run.builder.alias == candidate.alias) {
                return Next::Builder(Box::new(walk.built.remove(at)));
            }
            let built = self.build_candidate(decision, candidate, console);
            if interrupted() {
                return Next::Interrupted;
            }
            if let Some(run) = built {
                return Next::Builder(Box::new(run));
            }
        }
        Next::Here
    }

    /// The run of the later builder `candidate` ([`route::later_run`]) under the routing `decision`; `None` when it is
    /// skipped, noting in the log why, naming it, when the skip says why.
    fn build_candidate(&self, decision: &route::Decision, candidate: &LaterCandidate, console: &mut Console) -> Option<RemoteRun> {
        let asked = if self.rerouted_for.is_some() { Slot::Heavy } else { self.request.slot };
        let built = if self.staging.is_some() {
            route::later_stage_run(self.request, decision, candidate, console)
        } else {
            route::later_run(self.request, decision, candidate, asked, console)
        };
        // The seam raises the console interrupt once the walk has built a candidate, before the run tries it.
        if self.request.test_seams.interrupt_before_later
            && let Some(interrupt) = self.host.interrupt
        {
            interrupt.raise();
        }
        match built {
            Ok(run) => self.in_later_folder(run, console),
            Err(why) => {
                if let Some(why) = why {
                    console.note(&format!("gate: not trying {}: {why}", candidate.alias));
                }
                None
            }
        }
    }

    /// The later builder's run `run` in the work folder the run took: a run in a later work folder tries every builder
    /// in that folder ([`RemoteRun::for_lane`]), but never one whose run there keeps to the worktree's own
    /// ([`Run::keeps_one_folder`]), such as one that brings outputs back: that builder is skipped, noted in the log.
    fn in_later_folder(&self, run: RemoteRun, console: &mut Console) -> Option<RemoteRun> {
        let Some(lane) = self.lane.as_ref().filter(|lane| lane.number > 1) else {
            return Some(run);
        };
        if self.keeps_one_folder(&run) {
            console.note(&format!(
                "gate: {} not tried: its run there keeps the worktree's one work folder, and this run holds a later work folder of the worktree",
                run.builder.alias
            ));
            return None;
        }
        Some(run.for_lane(lane.number))
    }

    /// One builder's attempt of the routed run `first`, on the builder the `walk` goes to now: takes a remote slot into
    /// `hold`, waiting only for what is left of the run's remote budget ([`wait::remote_budget`]) after the time its
    /// earlier attempts waited, which this wait adds to, then calls the client ([`Run::call_builder`]). When that
    /// builder's pool has no room as the run queues, the wait lists every untried capable builder's pool at once
    /// ([`Run::listed_runs`]), building their runs before the budget's clock starts, and the run goes to whichever
    /// builder's slot frees first ([`Run::take_over`]). A full pool is a refusal; a several-pool wait that ran out leaves
    /// every builder it listed tried. A Ctrl+C ends the run here, with the remote slot released: one raised before the
    /// call, or during it over a refusal.
    fn attempt(&mut self, first: &RemoteRun, walk: &mut Walk, hold: &mut Hold, console: &mut Console) -> Attempt {
        // A light run a critical request sent here counts its remote take's wait from its first queue line.
        let since = self.queued_at.filter(|_| self.rerouted_for.is_some());
        let desktop = self.is_desktop(walk.current.as_deref().unwrap_or(first));
        let Some(listed) = self.listed_runs(first, walk, self.remote_left(desktop, walk.waited), console) else {
            return Attempt::Done(Remotely::Ended(self.interrupted_before_start(console)));
        };
        // The budget counts the wait alone, not the builds of the listed builders' runs.
        let left = self.remote_left(desktop, walk.waited);
        let begun = Instant::now();
        let current = walk.current.as_deref().unwrap_or(first);
        let pool = Pool::Remote(BuilderPool::of(&current.builder));
        let current_alias = current.builder.alias.clone();
        let also: Vec<&RemoteRun> = listed.iter().collect();
        let (taking, taken) = self.take_listed((pool, &also), since, Some(left), &mut hold.taken, console);
        walk.waited += begun.elapsed();
        let figures = match taking {
            Taking::Took(took, figures) => {
                hold.took = Some(took);
                figures
            }
            Taking::Lent(_) => unreachable!("only a local wait is lent a parent's slot"),
            Taking::Interrupted => return Attempt::Done(Remotely::Interrupted),
            Taking::Full => {
                walk.tried.insert(current_alias);
                walk.tried.extend(listed.into_iter().map(|run| run.builder.alias));
                return Attempt::refused(FallbackReason::Full, RemoteOutcome::default(), None);
            }
            Taking::HeldBack { .. } => unreachable!("only a local light wait is held back to route"),
        };
        if let Err(line) = self.take_over(first, walk, (listed, taken)) {
            return Attempt::refused(FallbackReason::Inputs, RemoteOutcome::not_started(line), hold.taken.take());
        }
        let run = walk.current.as_deref().unwrap_or(first);
        // A Ctrl+C that came once the remote slot was held, before the client was called, ends the run as an
        // interrupt before a command starts does here; the caller releases the slot with the run's tag.
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return Attempt::Done(Remotely::Ended(self.interrupted_before_start(console)));
        }
        // A commit's stage runs within the commit's own ceiling, not one of the builder's, and is never tried again.
        let figures = self.staging.unwrap_or(figures);
        walk.figures = self.staging.is_none().then_some(figures);
        self.call_builder(run, hold, (figures, &walk.session, &mut walk.waited), console)
    }

    /// Makes the builder whose slot a take of `listed`'s pools took, `taken` counted from 0 for the builder the walk
    /// was on, the one the `walk` is on and tried, the other listed builders' runs kept built for the walk. A run that
    /// came to another builder, whose route lines its take said ([`Run::take_listed`]), clears the worktree's
    /// built-here record for it ([`Run::clear_built_here`]).
    ///
    /// # Errors
    ///
    /// The line saying the record cannot be removed, so the attempt is not sent.
    fn take_over(&self, first: &RemoteRun, walk: &mut Walk, (mut listed, taken): (Vec<RemoteRun>, usize)) -> Result<(), String> {
        if let Some(index) = taken.checked_sub(1) {
            let run = listed.remove(index);
            if let Some(passed) = walk.current.replace(Box::new(run)) {
                walk.built.push(*passed);
            }
        }
        walk.built.extend(listed);
        let run = walk.current.as_deref().unwrap_or(first);
        walk.tried.insert(run.builder.alias.clone());
        if taken == 0 {
            return Ok(());
        }
        self.clear_built_here(run)
    }

    /// The other capable builders a several-pool wait of this attempt lists after the builder the `walk` goes to, in
    /// score order, each one's run built: none for a pinned run, a light run a critical request sent here, a run with
    /// nothing left of its remote budget `left`, and none when the pool of the builder it goes to, or of any of them,
    /// has room as the run queues, probed now: more free slots than live tickets ahead in it ([`PoolNow::has_room`]).
    /// The run then queues on the builder it goes to alone, whose score already counted its pool's wait; the runs built
    /// stay built for the walk, none counted tried. The candidates are every untried builder of the routed run `first`
    /// that builds ([`Run::untried_runs`]). `None` when a Ctrl+C ended the walk as they were built.
    fn listed_runs(&mut self, first: &RemoteRun, walk: &mut Walk, left: Duration, console: &mut Console) -> Option<Vec<RemoteRun>> {
        if left.is_zero() || self.request.builder.is_some() || self.rerouted_for.is_some() {
            return Some(Vec::new());
        }
        let current = BuilderPool::of(&walk.current.as_deref().unwrap_or(first).builder);
        if wait::pools_now(self.root, &[current], &mut self.survey, console)[0].has_room() {
            return Some(Vec::new());
        }
        let mut runs = self.untried_runs(first, walk, console)?;
        let pools: Vec<BuilderPool> = runs.iter().map(|run| BuilderPool::of(&run.builder)).collect();
        if !pools.is_empty()
            && wait::pools_now(self.root, &pools, &mut self.survey, console)
                .iter()
                .any(PoolNow::has_room)
        {
            walk.built.append(&mut runs);
        }
        Some(runs)
    }

    /// The run of every builder of the routed run `first` the `walk` has not tried, other than the one it goes to, in
    /// score order: `first` itself, then its later candidates, each taken from those built before or built now
    /// ([`Run::build_candidate`]); one skipped as it is built counts as tried. `None` when a Ctrl+C was raised before a
    /// candidate is looked at, or by the time its build returned, built or skipped, which ends the walk.
    fn untried_runs(&self, first: &RemoteRun, walk: &mut Walk, console: &mut Console) -> Option<Vec<RemoteRun>> {
        let Some(decision) = self.would.as_ref() else {
            return Some(Vec::new());
        };
        let interrupted = || self.host.interrupt.is_some_and(Interrupt::is_raised);
        let goes = walk.current.as_deref().unwrap_or(first).builder.alias.clone();
        let untried = |alias: &str, walk: &Walk| alias != goes && !walk.tried.contains(alias);
        let mut runs = Vec::new();
        if untried(&first.builder.alias, walk) {
            runs.push(first.clone());
        }
        for candidate in &first.later {
            if !untried(&candidate.alias, walk) {
                continue;
            }
            if interrupted() {
                return None;
            }
            if let Some(at) = walk.built.iter().position(|run| run.builder.alias == candidate.alias) {
                runs.push(walk.built.remove(at));
                continue;
            }
            let built = self.build_candidate(decision, candidate, console);
            if interrupted() {
                return None;
            }
            match built {
                Some(run) => runs.push(run),
                None => {
                    walk.tried.insert(candidate.alias.clone());
                }
            }
        }
        Some(runs)
    }

    /// What is left of the run's remote budget ([`wait::remote_budget`]), a `desktop`, `--lock` or `--godot` run's
    /// its ceiling, after `waited`, the time its remote waits took so far: none for a light run a critical request sent here, which
    /// never waits for the remote.
    fn remote_left(&self, desktop: bool, waited: Duration) -> Duration {
        remote_left(self.request, desktop, self.rerouted_for.is_some(), waited)
    }

    /// Whether the routed run `run` is a desktop run, which never runs here ([`desktop_run`]).
    fn is_desktop(&self, run: &RemoteRun) -> bool {
        desktop_run(run.desktop, self.staging.is_some(), self.rerouted_for.is_some())
    }

    /// Whether the routed run `run` is a locked desktop run, which waits in this PC's desktop queue
    /// ([`locked_desktop_run`]).
    fn is_locked_desktop(&self, run: &RemoteRun) -> bool {
        locked_desktop_run(run.desktop, self.staging.is_some(), self.rerouted_for.is_some())
    }

    /// Calls the client for the routed run `remote` under `figures`, the remote slot held in `hold`, and ends the run as
    /// the client ended it. A refusal or a client that cannot start is a refusal, with the slot still held. A Ctrl+C
    /// during the call over a refusal ends the run here, with the remote slot released. A call the builder refused
    /// `full` waits for a slot there within what is left of the run's remote budget after `waited`, which the wait adds
    /// to ([`behind_full`]), a call the builder's drain refused waits behind the drain ([`behind_drain`]), and a call
    /// the builder refused `version` while a fresh push-pending marker names this gate's build waits for the push
    /// ([`behind_push`]), unless the run is a commit's stage or a rerouted held-back run, each with the slot still held;
    /// a Ctrl+C during any wait ends the run here as one before the command started. A client
    /// that ended on its own keeps its own status, and the run writes or clears the worktree's nothing-back record
    /// ([`Run::leave_nothing_back`]).
    fn call_builder(
        &mut self,
        remote: &RemoteRun,
        hold: &mut Hold,
        (figures, session, waited): (Figures, &str, &mut Duration),
        console: &mut Console,
    ) -> Attempt {
        let mut started = Instant::now();
        let env = routed_env(&self.request.env, remote.source_revision.as_deref());
        let parts = CallParts {
            request: self.request,
            figures,
            log: &self.log,
            host: &self.host,
            root: self.root,
            spare_folders: &self.spare_folders,
            warmth: warmth_of(self.warm_hash.as_deref()),
            env: &env,
            session,
            commit_stage: self.staging.is_some(),
            // A run that keeps one folder on this builder waits the git limit for a worktree lock, as any such run.
            lane: self
                .lane
                .as_ref()
                .filter(|lane| lane.number > 1 || !self.keeps_one_folder(remote))
                .map(Lane::call),
        };
        let call = match call_of(parts, remote) {
            Ok(call) => call,
            Err(why) => return Attempt::refused(FallbackReason::Client, RemoteOutcome::not_started(why), hold.taken.take()),
        };
        let first = self.client.run(&call);
        let mut run_called = false;
        let wait = SlotWait {
            request: self.request,
            left: self.remote_left(self.is_desktop(remote), *waited),
            waited,
            run_called: &mut run_called,
            // A commit's stage holds the commit's slot, and a rerouted held-back run goes back to its local wait: neither
            // waits for a push.
            pending: if may_wait_for_push(self.staging.is_some(), self.rerouted_for.is_some()) {
                installed::push_pending_path(self.environment)
            } else {
                None
            },
        };
        // A full builder is waited for within the run's remote budget, a drain's refusal is no fallback, and neither is
        // a version refusal while this build's push is pending: the run waits, and goes on with the outcome of its
        // admitted attempt.
        let behind = after_waits(self.client.as_mut(), &call, first, wait, console);
        // Under the key lock the run holds: a run call that began, however the attempt ended, a Ctrl+C during a wait
        // after it included, left the builder a work folder.
        if run_called {
            worktree_record::add_builder(&self.root.path, &remote.key, &remote.builder.alias, console);
        }
        let Some(Behind { outcome, admitted }) = behind else {
            return Attempt::Done(Remotely::Ended(self.interrupted_before_start(console)));
        };
        // The last builder that said it is low on disk names the release's fact, a refused attempt's too.
        self.routing.low_disk = outcome.low_disk.clone().or(self.routing.low_disk.take());
        // A wait for a builder slot, behind the drain or for a pending push is no part of the run's time: its slot's hold
        // and its wall time count from the admission.
        if let Some(admitted) = admitted {
            started = admitted;
            hold.took = Some(admitted);
        }
        let interrupted = self.host.interrupt.is_some_and(Interrupt::is_raised);
        // A Ctrl+C before the box started a stage's command ends the stage as an interrupt, never as a fallback.
        if self.staging.is_some() && interrupted && !outcome.command_started {
            return Attempt::Done(Remotely::Interrupted);
        }
        // A commit's stage hands its outcome back to the commit, which acts on it; only a refusal before the box started
        // its command falls back, as any run's does, a refusal at the run call included.
        if self.staging.is_some() && (outcome.command_started || outcome.fallback().is_none()) {
            return Attempt::staged(outcome, hold);
        }
        // The path is read for every builder call that returned, a refused one that falls back here included, but for
        // one a Ctrl+C ended.
        if !interrupted {
            self.tailscale_read = self.start_tailscale_read(remote, console);
        }
        let fallback = outcome.fallback();
        // A Ctrl+C during the call wins over a refusal: the command never runs here.
        if let Some(reason) = fallback.filter(|_| interrupted) {
            // A `layout` refusal says the builder holds no usable work folder, whatever ended the run.
            let said = self.drop_warm_record(remote, reason);
            self.forget_builder(remote, reason, console);
            let ended = self.interrupted_before_start(console);
            if let Some(line) = said {
                console.err(&line);
            }
            return Attempt::Done(Remotely::Ended(ended));
        }
        if let Some(reason) = fallback {
            return Attempt::refused(reason, outcome, hold.taken.take());
        }
        let wall = started.elapsed();
        self.cold = outcome.raised.is_some();
        let words = unicode_words(&self.request.command);
        self.leave_nothing_back(remote, &outcome, words.as_deref(), console);
        // A cold run's line names the ceiling the box was given.
        let ceiling = outcome.raised.unwrap_or(figures.ceiling);
        self.restore_after = restore_candidate(remote, &outcome, words.as_deref(), ceiling, started);
        let stale = stale_lines(remote, &outcome, words.as_deref());
        // The hint's git call waits until the run has let its remote slot go ([`Run::restore_and_close`]).
        self.hint_after = command_failed(&outcome, interrupted).then(|| HintCheck::of(remote, git::GitBounds::of(&self.request.test_seams)));
        let passing = Passing {
            pass: Pass::On(&remote.builder.alias, wall, outcome.split, outcome.adjusted),
            ceiling,
            stale: &stale,
        };
        self.builder_call = BuilderCall::Ended;
        Attempt::Done(Remotely::Ended(self.remote_ended(&outcome, passing, wall, console)))
    }

    /// Drops the work folder's warm-up record after the client's refusal for `reason`, while the run still holds the
    /// work folder's key: a `layout` refusal deletes it while it is current for the run, `warm` on the run's builder
    /// for the warm-up file the route found ([`record_is_current`]), one already gone among them, and any other keeps
    /// it. A run of a repo whose warm-up is not set up neither reads nor deletes anything under `remote\warm`.
    /// The line to say once the run has fallen back, when the delete failed: why.
    fn drop_warm_record(&self, remote: &RemoteRun, reason: FallbackReason) -> Option<String> {
        if reason != FallbackReason::Layout {
            return None;
        }
        let path = v1::warm_record_path(&self.root.path, &remote.key);
        let current = self
            .warm_hash
            .as_deref()
            .is_some_and(|hash| record_is_current(&path, &remote.builder.alias, hash));
        match current.then(|| fs::remove_file(&path)) {
            Some(Err(error)) if error.kind() != io::ErrorKind::NotFound => Some(format!(
                "gate: cannot remove the warm-up record {}: {}",
                gate_router::escaped(&path.to_string_lossy()),
                gate_router::escaped(&error.to_string())
            )),
            _ => None,
        }
    }

    /// Takes the builder of `remote` off the worktree record's builders after its refusal for `reason`, while the run
    /// still holds the work folder's key: a `layout` refusal says the builder holds no usable work folder for it; any
    /// other reason keeps it listed.
    fn forget_builder(&self, remote: &RemoteRun, reason: FallbackReason, console: &mut Console) {
        if reason == FallbackReason::Layout {
            worktree_record::remove_builder(&self.root.path, &remote.key, &remote.builder.alias, console);
        }
    }

    /// Updates the worktree's nothing-back record after a routed run that ended on the builder, killed, interrupted or
    /// unreported among them. A dotnet command whose `--no-build` the builder dropped, as the client's outcome says
    /// ([`RemoteOutcome::dropped_no_build`]: a run whose send of the PC's build landed kept it), built there and brings
    /// nothing back: it writes the record when none stands, and never rewrites or clears one. A dotnet build ([`dotnet_builds`])
    /// that passed with its outputs brought back ([`brought_everything_back`]) clears the record, as a passing build here
    /// of its words would ([`Run::clear_nothing_back`]); any other dotnet build writes it, an unknown counting as not
    /// brought back. The record names the builder and the configuration, framework and runtime the words set
    /// ([`build_settings`]), but for the configuration only when the record it replaces names the same one, compared
    /// ignoring letter case with one naming none differing from one naming a value: a record holds the last build's
    /// alone, so a build here of another configuration must not leave a standing record that a later `--no-build` run
    /// of the older configuration would keep its word by. One that cannot be written, or whose presence cannot be read,
    /// is said. The command's
    /// `words`, `None` when one is not valid Unicode ([`unicode_words`]), are the caller's, so one reading of them serves
    /// this record and the stale line.
    fn leave_nothing_back(&self, remote: &RemoteRun, outcome: &RemoteOutcome, words: Option<&[String]>, console: &mut Console) {
        let Some(words) = words else {
            return;
        };
        let step = nothing_back_step(outcome, words);
        match step {
            NothingBackStep::Leave => return,
            NothingBackStep::Clear => return self.clear_nothing_back(HereWords::routed(remote, words.to_vec()), console),
            NothingBackStep::Write | NothingBackStep::WriteUnlessStanding => {}
        }
        // The worktree's record, whichever of its work folders the run ran in, read and written under its records lock.
        let base = self.base_key(remote);
        let _records = match hold_records(&self.root.root, base) {
            Ok(held) => held,
            Err(line) => return console.err(&line),
        };
        let path = v1::nothing_back_path(&self.root.path, base);
        if step == NothingBackStep::WriteUnlessStanding && record_stands(&path, console) {
            return;
        }
        write_nothing_back(&path, &remote.builder.alias, words, console);
    }

    /// Ends a run that has let its slots and its work folder's key go: after a routed dotnet build that passed and
    /// brought everything back ([`restore_candidate`]), runs a `dotnet restore` here of the target the command names
    /// when that target has no `obj\project.assets.json` on this PC ([`restore_due`]), so a later `--no-build`
    /// run here keeps its word; then says the verdict's closing lines it held ([`Run::verdict`]), which stay the run's
    /// last. The restore runs as a run here of its words would, in the command's working folder with its environment,
    /// on no slot, bounded by [`Run::restore_limit`], its output in a side file beside the log ([`restore::side_log`]),
    /// and says how it went ([`restore::said`]). The status `ended` holds was fixed before, the console interrupt read
    /// for it among the rest ([`Run::remote_ended`]): however the restore goes, a Ctrl+C during it included, the run's
    /// status and verdict are the routed command's. A run that did not pass restores nothing and says nothing of it, and
    /// so does a passing run that is no restore candidate, a publish or a build that moves its output among them; one
    /// that cannot restore its target here says why ([`Run::restore_here`]).
    fn restore_and_close(&mut self, ended: &Ended, console: &mut Console) {
        let candidate = self.restore_after.take();
        let hint = self.hint_after.take();
        let mut closing = std::mem::take(&mut self.closing);
        if let Some(build) = candidate.filter(|_| ended.status == 0) {
            self.restore_here(&build, console);
        }
        // A failed routed run's hints come before its verdict line, as a passed run's stale lines come before its passed
        // line; a run whose verdict held no line says none, and a Ctrl+C pressed since the run ended starts no git call.
        let interrupted = self.host.interrupt.is_some_and(Interrupt::is_raised);
        if let Some(check) = hint.filter(|_| !closing.is_empty() && !interrupted) {
            let hints = ignored_hint_lines(&check, console);
            closing.splice(0..0, hints.into_iter().map(Said::Err));
        }
        say(closing, console);
    }

    /// Ends a run that went through as `ended`, with the words `here` a run here ran: lets its `hold` go, restores here
    /// when a routed build needs it and says the verdict's closing lines ([`Run::restore_and_close`]), updates the
    /// worktree's nothing-back record after a passing run here ([`Run::settle_nothing_back`]) and rebuilds the duration
    /// history; the gate's exit status.
    fn ended_through(&mut self, hold: Hold, ended: &Ended, here: Option<HereWords>, console: &mut Console) -> u32 {
        self.release(hold, Some(ended), console);
        self.restore_and_close(ended, console);
        if ended.status == 0
            && let Some(here) = here
        {
            self.settle_nothing_back(here, console);
        }
        self.rebuild_durations(console);
        exit_status(ended.status)
    }

    /// The restore here of `build` ([`Run::restore_and_close`]), when its target needs one ([`restore_due`]), which says
    /// nothing otherwise. A target that needs one but is no project or solution file ([`restore::names_restorable`]),
    /// a Ctrl+C already pressed, or under [`restore::RESTORE_LEAST_LEFT`] of the routed command's ceiling left, in that
    /// order, skips it with a line saying why ([`restore::not_restoring`]).
    fn restore_here(&self, build: &RoutedBuild, console: &mut Console) {
        let Some(plan) = restore_due(build, console) else {
            return;
        };
        let limit = if !restore::names_restorable(plan.target()) {
            Err(NotRestoring::NotProjectOrSolution)
        } else if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            Err(NotRestoring::Interrupted)
        } else {
            self.restore_limit(build).ok_or(NotRestoring::TooLittleLeft)
        };
        let limit = match limit {
            Ok(limit) => limit,
            Err(why) => {
                console.err(&restore::not_restoring(&plan, &why));
                return;
            }
        };
        let side = restore::side_log(self.log.path());
        console.err("gate: restoring here");
        let started = Instant::now();
        let ran = self
            .restore_launch(&plan, console)
            .and_then(|launch| restore::run_restore(&launch, &side, limit, self.host.interrupt));
        for line in restore::said(&plan, &side, started.elapsed(), limit, ran) {
            console.err(&line);
        }
    }

    /// How long the restore here of `build` may take: [`restore::RESTORE_LIMIT`], or `--test-restore-limit-ms`, cut to
    /// what is left of the routed command's ceiling counted from the routed call's start; `None` when under
    /// [`restore::RESTORE_LEAST_LEFT`] is left.
    fn restore_limit(&self, build: &RoutedBuild) -> Option<Duration> {
        let limit = self
            .request
            .test_seams
            .restore_limit_ms
            .map_or(restore::RESTORE_LIMIT, Duration::from_millis);
        let left = build.ceiling.saturating_sub(build.started.elapsed());
        (left >= restore::RESTORE_LEAST_LEFT).then(|| limit.min(left))
    }

    /// The launch of `plan`'s words, planned as a run here of them is ([`Plan::prepare`]); else why it cannot be made,
    /// without the `gate: ` its line starts with. It is planned under the nesting a run here has, so a gate that routed
    /// beside the commit run whose slot covers it ([`Run::route_beside_commit`]) plans it under that cover again. A run
    /// no parent covers hands on no slot marker ([`SLOT_HELD_VARIABLE`]), as it released its slot before the restore
    /// starts. A covered run hands on its parent's, as that parent still holds its slot while the restore runs.
    fn restore_launch(&self, plan: &RestorePlan, console: &mut Console) -> Result<Launch, String> {
        let words: Vec<OsString> = plan.words().into_iter().map(OsString::from).collect();
        let nesting = self.here_nesting.unwrap_or(self.nesting);
        let at = Where {
            root: self.root,
            gate: &self.gate,
            nesting,
            log: self.log.path(),
        };
        // A restore runs under no ceiling clock, so it is given no ceiling reading.
        let withheld: &[&str] = if nesting.covering().is_none() {
            &[SLOT_HELD_VARIABLE, CEILING_FILE_VARIABLE]
        } else {
            &[CEILING_FILE_VARIABLE]
        };
        let adjusted = Adjusted {
            withheld,
            set: &[],
            quiet: false,
        };
        let planned = Plan::prepare_without(self.request, &words, &at, adjusted, console)
            .map_err(|NotRun { line, .. }| line.strip_prefix("gate: ").map(str::to_owned).unwrap_or(line))?;
        planned.launch
    }

    /// Takes the lock of the call's work-folder key: at once when no other run of the worktree holds it, and else after
    /// waiting up to the run's key-wait bound for the holder to let it go, saying the wait in a line with the holder's
    /// time left when its remote claim carries a usual run time, and a still-waiting line each heartbeat; the lock and
    /// how long the run waited for it. When a warm-up of the work folder holds the key, a run that keeps the short wait
    /// falls back at once, as it did before the wait, but a run that waits its ceiling ([`waits_its_ceiling`]) waits
    /// the warm-up out as it waits out any holder ([`warm_up_sends_busy`]). Else
    /// how the run goes on: `busy`, when the lock is held past the bound or cannot be opened or taken, which says why,
    /// here or, for a pinned, `--os`, desktop, `--lock` or `--godot` run, ended ([`Run::fell_back`]); or interrupted
    /// during the wait, which says so and journals the abandon.
    ///
    /// A desktop run's bound is what is left of its ceiling after `queued`, its wait in the desktop queue ([`key_bound`]).
    ///
    /// A run that may use the worktree's later work folders ([`Run::lanes_for`]) and finds its own held, by no warm-up,
    /// waits one slice for it and then takes the first later one free without waiting; past them all, each slice of its
    /// wait for its own is followed by a try of each later one, so it takes whichever is let go first. It never waits
    /// for one while holding another. A later folder taken is the run's from then on ([`Run::lane`]), and its key the
    /// run's tag's; a run that took none keeps the worktree's own key on every line it journals.
    fn take_key(&mut self, remote: &RemoteRun, queued: Duration, console: &mut Console) -> Result<KeyTaken, Remotely> {
        // The key lock reads neither figure of the call; no take has resolved them yet. A sibling that fails its check
        // again sends nothing: the run falls back here before it takes the lock or a slot.
        let env = routed_env(&self.request.env, remote.source_revision.as_deref());
        let parts = CallParts {
            request: self.request,
            figures: Figures::floor(self.request.timeout),
            log: &self.log,
            host: &self.host,
            root: self.root,
            spare_folders: &self.spare_folders,
            warmth: warmth_of(self.warm_hash.as_deref()),
            env: &env,
            // The key lock sends nothing, so it names no session.
            session: "",
            commit_stage: self.staging.is_some(),
            lane: None,
        };
        let lanes = lane_keys(&remote.key, self.lanes_for(remote));
        let desktop = self.is_desktop(remote);
        let patient = waits_its_ceiling(self.request, desktop, self.staged());
        let bound = key_bound(self.request, desktop, patient, queued);
        let mut plan = KeyPlan {
            lanes: &lanes,
            patient,
            probe_said: false,
        };
        let call = match call_of(parts, remote) {
            Ok(call) => call,
            Err(why) => return Err(self.fell_back(remote, FallbackReason::Client, &RemoteOutcome::not_started(why), console)),
        };
        // The seam raises the console interrupt before the take, so the zero wait meets it as the lock's busy.
        if self.request.test_seams.interrupt_before_key
            && let Some(interrupt) = self.host.interrupt
        {
            interrupt.raise();
        }
        let (end, waited) = if let Some(end) = self.key_at_once(&call, remote, &mut plan, console) {
            (end, Duration::ZERO)
        } else {
            let left = holder_time_left(&mut self.survey, &self.root.path, call.key, console);
            console.err(&key_wait_line(&remote.builder.alias, left));
            // The seam raises the console interrupt once the gate has said it waits, the key wait's line among them.
            if self.request.test_seams.interrupt_queued
                && let Some(interrupt) = self.host.interrupt
            {
                interrupt.raise();
            }
            self.waited_key(&call, remote, &mut plan, Bound::new(bound, KEY_HELD_OFF_LINE), console)
        };
        self.key_ended(end, (waited, bound, !lanes.is_empty()), remote, console)
    }

    /// How the routed run `remote` goes on once its take of a work folder ended as `end`, after `waited`, its key-wait
    /// bound `bound`: a work folder held is the run's, kept as [`Run::lane`] for every run that may use the later ones
    /// (`eligible`), whichever it took, and a later one named by the run's tag; else the run falls back busy, a line
    /// saying why first when one does, or ends as an interrupted wait.
    fn key_ended(
        &mut self,
        end: KeyEnd,
        (waited, bound, eligible): (Duration, Duration, bool),
        remote: &RemoteRun,
        console: &mut Console,
    ) -> Result<KeyTaken, Remotely> {
        // The key is the worktree's on every builder: a key held elsewhere is busy on all of them, so the run runs here,
        // or a pinned, `--os`, desktop, `--lock` or `--godot` run ends.
        let busy = |run: &mut Run<'_>, console: &mut Console| run.fell_back(remote, FallbackReason::Busy, &RemoteOutcome::default(), console);
        match end {
            KeyEnd::Held { held, lane } => {
                if lane > 1
                    && let Some(tag) = self.tag.as_mut()
                {
                    tag.key = lane_key(&remote.key, lane);
                }
                // Every run that may use the later work folders, whichever it took, is kept as one.
                self.lane = eligible.then(|| Lane {
                    number: lane,
                    base: remote.key.clone(),
                    worktree_wait: bound,
                });
                Ok(KeyTaken { held, waited })
            }
            KeyEnd::Busy => Err(busy(self, console)),
            KeyEnd::Said(line) => {
                console.err(&line);
                Err(busy(self, console))
            }
            KeyEnd::Interrupted => Err(self.interrupted_key_wait(remote, waited, console)),
        }
    }

    /// The take of the call's work folder before any wait is said: the worktree's own when it is free, or how the take
    /// ended, a Ctrl+C raised before it, a light run a critical request sent here and a warm-up a run that keeps the
    /// short wait meets ending it; then, for a run with later work folders that no warm-up of its own keeps, one slice
    /// of wait for its own and a try of each later one ([`Run::key_slice`]). `None` when the run goes on to wait.
    fn key_at_once<'k>(&self, call: &RemoteCall<'k>, remote: &RemoteRun, plan: &mut KeyPlan<'k>, console: &mut Console) -> Option<KeyEnd> {
        match self.client.hold_key(call) {
            Ok(held) => return Some(KeyEnd::Held { held, lane: 1 }),
            // Another run of the worktree holds the key, or the lock could not be taken without a line; the zero wait
            // never reads the interrupt, which the check after it sees.
            Err(None) => {}
            Err(Some(line)) => return Some(KeyEnd::Said(line)),
        }
        // A Ctrl+C raised before the take reads as the lock's busy; it ends the run as an interrupted wait does.
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return Some(KeyEnd::Interrupted);
        }
        // A light run a critical request sent here never waits for the key.
        if self.rerouted_for.is_some() {
            return Some(KeyEnd::Busy);
        }
        if self.warm_up_busy_or_one_folder(remote, plan, console) {
            return Some(KeyEnd::Busy);
        }
        if plan.lanes.is_empty() {
            return None;
        }
        self.key_slice(call, plan.lanes)
    }

    /// Whether a warm-up holding the worktree's own work folder sends the routed run `remote` busy at once
    /// ([`warm_up_sends_busy`]); a warm-up that does not keeps the run to that folder, its later ones taken out of
    /// `plan`, so a run that waits its ceiling waits for the warm-up as it did. The warm-up lock is probed only by a run
    /// it would send busy or keep from the later folders.
    fn warm_up_busy_or_one_folder(&self, remote: &RemoteRun, plan: &mut KeyPlan<'_>, console: &mut Console) -> bool {
        if plan.patient && plan.lanes.is_empty() {
            return false;
        }
        let warming = warm_up_holds(&self.root.path, &remote.key, console, &mut plan.probe_said);
        if warming {
            plan.lanes = &[];
        }
        warm_up_sends_busy(plan.patient, || warming)
    }

    /// The wait of the routed run `remote` for a work folder once it said it waits: slice by slice ([`Run::key_slice`])
    /// until one is held, a Ctrl+C, or `bound` is spent, which a live drain marker holds off and a holder about to end
    /// lengthens ([`PastBound`]), saying the still-waiting line each heartbeat; a warm-up that took the worktree's own
    /// folder meanwhile ends it for a run that keeps the short wait. How it ended, and how long it waited.
    fn waited_key<'k>(
        &self,
        call: &RemoteCall<'k>,
        remote: &RemoteRun,
        plan: &mut KeyPlan<'k>,
        mut bound: Bound,
        console: &mut Console,
    ) -> (KeyEnd, Duration) {
        let mut beat = Beat::new(self.request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
        let mut past = self.past_bound(call.key, remote, bound.limit);
        loop {
            if let Some(end) = self.key_slice(call, plan.lanes) {
                return (end, beat.waited());
            }
            // Each slice's wait is the slice itself, whose `Busy` comes before the client reads the interrupt.
            if self.host.interrupt.is_some_and(Interrupt::is_raised) {
                return (KeyEnd::Interrupted, beat.waited());
            }
            // A run of the worktree waiting behind a builder's drain may hold the key, which is the worktree's on every
            // builder: a live marker of any of them holds the bound off.
            if bound.spent(beat.waited(), &self.root.path, console) && !past.waits_on(beat.waited(), &self.root.path, console) {
                return (KeyEnd::Busy, beat.waited());
            }
            if let Some(waited) = beat.due() {
                past.read_again();
                // A warm-up that took the key during the wait is not waited for either, but by a run that waits its ceiling.
                if warm_up_sends_busy(plan.patient, || {
                    warm_up_holds(&self.root.path, &remote.key, console, &mut plan.probe_said)
                }) {
                    return (KeyEnd::Busy, beat.waited());
                }
                console.err(&format!(
                    "gate: still waiting for this worktree's work folder on {} ({} s)",
                    remote.builder.alias,
                    waited.as_secs()
                ));
            }
        }
    }

    /// What the wait for the work folder of `key` of the routed run `remote`, whose bound is `limit`, reads of the key's
    /// holder once past that bound ([`PastBound`]): a run that never runs here never waits past it.
    fn past_bound<'p>(&self, key: &'p str, remote: &'p RemoteRun, limit: Duration) -> PastBound<'p> {
        let ceiling = Duration::from_secs(self.request.timeout.floor());
        PastBound {
            key,
            host: &remote.builder.alias,
            allowed: self.not_here(remote).is_none(),
            ceiling,
            cap: limit + ceiling,
            left: None,
            read: false,
            said: false,
            survey: Survey::new(&self.gate),
        }
    }

    /// One slice of a wait for a work folder: up to [`KEY_WAIT_SLICE`] for the call's own, then a try of each of `lanes`
    /// without waiting ([`free_lane`]), so no run waits for one while it holds another. How the take ended, `None` while
    /// every one stays held.
    fn key_slice<'k>(&self, call: &RemoteCall<'k>, lanes: &'k [String]) -> Option<KeyEnd> {
        match self.client.hold_key_waiting(call, KEY_WAIT_SLICE) {
            Ok(KeyWait::Held(held)) => return Some(KeyEnd::Held { held, lane: 1 }),
            Ok(KeyWait::Interrupted) => return Some(KeyEnd::Interrupted),
            Ok(KeyWait::Busy) => {}
            Err(line) => return Some(KeyEnd::Said(line)),
        }
        match free_lane(self.client.as_ref(), call, lanes) {
            Ok(found) => found.map(|(held, lane)| KeyEnd::Held { held, lane }),
            Err(line) => Some(KeyEnd::Said(line)),
        }
    }

    /// How many work folders of its worktree the routed run `remote` may use: one for a run that keeps the worktree's own
    /// ([`Run::keeps_one_folder`]), else `--test-lanes`, else [`MOST_LANES`].
    fn lanes_for(&self, remote: &RemoteRun) -> u32 {
        if self.keeps_one_folder(remote) {
            return 1;
        }
        self.request.test_seams.lanes.unwrap_or(MOST_LANES)
    }

    /// Whether the routed run `remote` keeps to the worktree's own work folder: one that pulls its outputs back whole
    /// ([`pulls_outputs`]), carries siblings, uses the builder's desktop, is given an option only a builder can do
    /// ([`RunRequest::builder_only`]), is a commit's stage, or is a light run a critical request sent here.
    fn keeps_one_folder(&self, remote: &RemoteRun) -> bool {
        pulls_outputs(remote)
            || !remote.siblings.is_empty()
            || self.is_desktop(remote)
            || self.request.builder_only().is_some()
            || self.staged()
            || self.rerouted_for.is_some()
    }

    /// Whether the run is a commit's stage, or runs in a hook a commit's stage started.
    fn staged(&self) -> bool {
        self.staging.is_some() || self.nesting.hook_of_commit()
    }

    /// Takes this PC's desktop queue for the routed run `remote` when it is a locked desktop run
    /// ([`locked_desktop_run`]), before its work folder's key and any remote slot, so a run waiting for the builder's
    /// desktop holds neither: `Ok` with the queue's guard, `None` for any other run, and how long the run waited for it.
    /// A queue another run holds is waited for ([`Run::wait_in_desktop_queue`]). A queue that cannot be opened or
    /// taken says why and ends the run `busy`; a Ctrl+C raised before the take ends it as an interrupted wait does.
    fn take_desktop_queue(&mut self, remote: &RemoteRun, console: &mut Console) -> Result<(Option<OwnedMutexGuard>, Duration), Remotely> {
        if !self.is_locked_desktop(remote) {
            return Ok((None, Duration::ZERO));
        }
        let name = self.root.root.object_name(KernelObject::DesktopQueue);
        match remote::hold_mutex_waiting(&name, self.host.interrupt, Duration::ZERO) {
            Ok(KeyHold::Held(held)) => return Ok((Some(held), Duration::ZERO)),
            // Another locked desktop run of this PC holds it; the zero wait never reads the interrupt.
            Ok(KeyHold::Busy | KeyHold::Interrupted) => {}
            Err(line) => return Err(self.queue_failed(remote, &line, console)),
        }
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return Err(self.interrupted_queue_wait(Duration::ZERO, console));
        }
        console.err(DESKTOP_QUEUE_WAITING_LINE);
        // The seam raises the console interrupt once the gate has said it waits, the queue's line among them.
        if self.request.test_seams.interrupt_queued
            && let Some(interrupt) = self.host.interrupt
        {
            interrupt.raise();
        }
        self.wait_in_desktop_queue(remote, &name, console)
    }

    /// Waits for this PC's desktop queue, the mutex `name`, for the locked desktop run `remote` in slices of
    /// [`KEY_WAIT_SLICE`], the console interrupt looked at between them, saying it still waits every heartbeat: `Ok`
    /// with the queue's guard and how long the wait took. The bound is the run's ceiling ([`key_limit`]), which a live
    /// drain marker holds off as for the key; past it the run ends as the builder's own desktop wait ends it, `desktop`,
    /// having said so. A queue that cannot be opened or taken ends it `busy`; a Ctrl+C ends it as an interrupted wait.
    fn wait_in_desktop_queue(
        &mut self,
        remote: &RemoteRun,
        name: &str,
        console: &mut Console,
    ) -> Result<(Option<OwnedMutexGuard>, Duration), Remotely> {
        let mut bound = Bound::new(key_limit(self.request, true, true), QUEUE_HELD_OFF_LINE);
        let mut beat = Beat::new(self.request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
        loop {
            match remote::hold_mutex_waiting(name, self.host.interrupt, KEY_WAIT_SLICE) {
                Ok(KeyHold::Held(held)) => return Ok((Some(held), beat.waited())),
                Ok(KeyHold::Interrupted) => return Err(self.interrupted_queue_wait(beat.waited(), console)),
                Ok(KeyHold::Busy) => {}
                Err(line) => return Err(self.queue_failed(remote, &line, console)),
            }
            if self.host.interrupt.is_some_and(Interrupt::is_raised) {
                return Err(self.interrupted_queue_wait(beat.waited(), console));
            }
            if bound.spent(beat.waited(), &self.root.path, console) {
                // The ceiling itself, which `--test-key-wait-ms` may cut the bound below.
                console.err(&format!(
                    "gate: another locked desktop run held this PC's desktop queue for this run's whole ceiling ({} s); not running here",
                    self.request.timeout.floor()
                ));
                return Err(self.fell_back(remote, FallbackReason::Desktop, &RemoteOutcome::default(), console));
            }
            if let Some(waited) = beat.due() {
                console.err(&format!(
                    "gate: still waiting in this PC's desktop queue behind another locked desktop run ({} s)",
                    waited.as_secs()
                ));
            }
        }
    }

    /// Ends the locked desktop run `remote` whose desktop queue could not be opened or taken: says `line`, why, and
    /// ends it `busy`, as a work-folder key that cannot be taken ends a desktop run ([`Run::fell_back`]).
    fn queue_failed(&mut self, remote: &RemoteRun, line: &str, console: &mut Console) -> Remotely {
        console.err(line);
        self.fell_back(remote, FallbackReason::Busy, &RemoteOutcome::default(), console)
    }

    /// Ends a run whose wait in this PC's desktop queue was interrupted after `waited`, as an interrupted key wait ends
    /// ([`Run::abandon_wait`]).
    fn interrupted_queue_wait(&mut self, waited: Duration, console: &mut Console) -> Remotely {
        self.abandon_wait(
            "gate: interrupted while waiting in this PC's desktop queue behind another locked desktop run",
            waited,
            console,
        )
    }

    /// Ends a run whose wait for its work folder's key was interrupted after `waited`: says so with the builder, journals
    /// the abandon with how long it waited and the run's remote tag, and ends the run as an interrupted wait does, with
    /// no ticket and no claim to delete.
    fn interrupted_key_wait(&mut self, remote: &RemoteRun, waited: Duration, console: &mut Console) -> Remotely {
        let line = format!(
            "gate: interrupted while waiting for this worktree's work folder on {}",
            remote.builder.alias
        );
        self.abandon_wait(&line, waited, console)
    }

    /// Ends a run whose wait before any remote slot was interrupted after `waited`: says `line`, journals the abandon
    /// with how long it waited and the run's remote tag, and ends the run as an interrupted wait does, with no ticket
    /// and no claim to delete.
    fn abandon_wait(&mut self, line: &str, waited: Duration, console: &mut Console) -> Remotely {
        console.err(line);
        // A commit's stage writes no journal lines of its own.
        if self.staging.is_none() {
            self.journal.write(
                &JournalEvent::Abandon {
                    waited_seconds: waited.as_secs_f64(),
                },
                self.tag.as_ref(),
                console,
            );
        }
        Remotely::Interrupted
    }

    /// Gives up the remote attempt of the routed run `run` for `reason`, before it took a remote slot
    /// ([`Run::give_up`]), and says the run goes on here; a run given `--builder` or `--os`, a desktop run and a `--lock`
    /// or `--godot` run end instead ([`Run::pin_ended`]).
    fn fell_back(&mut self, run: &RemoteRun, reason: FallbackReason, outcome: &RemoteOutcome, console: &mut Console) -> Remotely {
        if let Some(not_here) = self.not_here(run) {
            return self.pin_ended(reason, outcome, None, not_here, console);
        }
        let host = self.give_up(reason, outcome, None, console);
        console.err(&fallback_line(&host, reason, outcome.detail.as_deref(), None));
        Remotely::Here
    }

    /// Why the routed run `run` never runs here once its builder did not run it: pinned with `--builder`, which wins, or
    /// not pinned and never here ([`Run::never_here`]); `None` for a run that falls back here.
    fn not_here(&self, run: &RemoteRun) -> Option<NotHere<'r>> {
        if self.request.builder.is_some() {
            Some(NotHere::Pinned)
        } else {
            self.never_here(run)
        }
    }

    /// Why the routed run `run` ends rather than running here once no builder ran it: it was given `--os`, which wins, or an
    /// option only a builder can do ([`RunRequest::builder_only`]), which names it before a desktop run does
    /// ([`Run::is_desktop`]); `None` for a run that runs here.
    fn never_here(&self, run: &RemoteRun) -> Option<NotHere<'r>> {
        let request: &'r RunRequest = self.request;
        if request.os.is_some() {
            return Some(NotHere::Os);
        }
        match request.builder_only() {
            Some((option, value)) => Some(NotHere::BuilderOnly { option, value }),
            None => self.is_desktop(run).then_some(NotHere::Desktop),
        }
    }

    /// Ends a run given `--builder` or `--os`, a desktop run or a `--lock` or `--godot` run, whose builder did not run it,
    /// for `reason`, as `not_here` says: no other builder is tried, nothing runs here and no fallback is journaled. Says why after the
    /// fallback head ([`not_here_line`]), then `said`, the line of a warm-up record the refusal dropped, and ends the
    /// log; the run ends failed, its release journaled with the run's remote tag.
    fn pin_ended(
        &mut self,
        reason: FallbackReason,
        outcome: &RemoteOutcome,
        said: Option<&str>,
        not_here: NotHere<'_>,
        console: &mut Console,
    ) -> Remotely {
        let host = self.tag.as_ref().map_or_else(String::new, |tag| tag.host.clone());
        console.err(&not_here_line(&host, reason, outcome, not_here));
        if let Some(line) = said {
            console.err(line);
        }
        self.log_owed_end_load(None, console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!("gate: could not write to {}: {error}", self.log.path().display()));
        }
        Remotely::Ended(Ended {
            status: GATE_FAILED,
            facts: None,
        })
    }

    /// Gives up the remote attempt for `reason`: journals the fallback, the attempt's last line with the remote tag,
    /// while the remote slot `held` is still held, then deletes its claim, lets it go and wakes the waiters, removes the
    /// log so the client's own bytes do not stand beside the notes that say them, and gathers the attempt's lines into
    /// the log's notes unsaid, all but the cold note of an attempt whose ceiling was raised: neither the run here nor
    /// the next builder runs under that raised ceiling, and a next builder that raises its own says its own note. The
    /// host the tag named, which the fallback line names.
    fn give_up(&mut self, reason: FallbackReason, outcome: &RemoteOutcome, held: Option<Taken>, console: &mut Console) -> String {
        if self.staging.is_some() {
            return self.stage_given_up(held, console);
        }
        self.routing.fell_back.push(reason);
        let tag = self.tag.take();
        self.journal.write(&JournalEvent::Fallback { reason }, tag.as_ref(), console);
        if let Some(taken) = held {
            slots::delete_claim(&taken.held, console);
            drop(taken);
            slots::wake_waiters(self.root, &mut self.survey, console);
        }
        self.note_attempt(outcome, console);
        tag.map_or_else(String::new, |tag| tag.host)
    }

    /// Removes the log of an attempt given up, so the client's own bytes do not stand beside the notes that say them,
    /// and gathers the attempt's `outcome` lines into the log's notes unsaid, all but the cold note of an attempt whose
    /// ceiling was raised ([`Run::give_up`]).
    fn note_attempt(&mut self, outcome: &RemoteOutcome, console: &mut Console) {
        // A run here starts from a log holding none of what the client wrote: the notes below say its lines again.
        if let Err(error) = self.log.discard() {
            console.err(&format!(
                "gate: cannot remove the log {} of the attempt: {error}",
                self.log.path().display()
            ));
        }
        let raised = outcome.raised.is_some();
        for line in &outcome.lines {
            if raised && line.starts_with(remote::COLD_NOTE_PREFIX) {
                continue;
            }
            console.note(line);
        }
    }

    /// Gives up a commit stage's attempt ([`Run::give_up`]), which is no remote run of the commit's: lets the remote
    /// slot `held` go, its claim deleted and the waiters woken, with no line in the journal, no fallback among the
    /// commit's routing facts, and the commit's log kept as the client left it, which holds the attempt's lines. The
    /// host the stage's tag named, which the fallback line names.
    fn stage_given_up(&mut self, held: Option<Taken>, console: &mut Console) -> String {
        let tag = self.tag.take();
        if let Some(taken) = held {
            slots::delete_claim(&taken.held, console);
            drop(taken);
            slots::wake_waiters(self.root, &mut self.survey, console);
        }
        tag.map_or_else(String::new, |tag| tag.host)
    }

    /// The plan of the run here after a fallback of any reason, and the words it runs: the first plan, the command as
    /// given, unless it is a dotnet `--no-build` command that would find no build here ([`Run::no_build_words`]), which
    /// drops the word, says the line a run here that drops it says ([`Run::dropped_line`]), and plans the words it left.
    /// A command with a word that is not valid Unicode is never routed ([`route`]), so the branch that keeps it as given
    /// cannot be reached. A gate that routed beside a commit run is put back under it first ([`Run::back_under_commit`]).
    /// Else how the run ended when the dropped command cannot be planned.
    fn plan_here(&mut self, remote: &RemoteRun, plan: Plan, console: &mut Console) -> Result<(Plan, Option<HereWords>), Ended> {
        let Some(words) = unicode_words(&self.request.command) else {
            self.back_under_commit(None, console);
            return Ok((plan, None));
        };
        let (words, dropped) = self.no_build_words(words, |_| Some(remote.root.clone()), console);
        self.back_under_commit(dropped.as_ref().map(|_| words.as_slice()), console);
        let Some(reason) = dropped else {
            return Ok((plan, Some(HereWords::routed(remote, words))));
        };
        console.err(&self.dropped_line(&reason));
        let plan = self.replan(&words.iter().map(OsString::from).collect::<Vec<_>>(), console)?;
        Ok((plan, Some(HereWords::routed(remote, words))))
    }

    /// The plan of a run here from the start: the first plan, unless `local` dropped the command's `--no-build`
    /// ([`Run::local_words`]); then a plan of the words it left. With the words it runs; else how the run ended when
    /// they cannot be planned.
    fn plan_local(&self, plan: Plan, local: Option<HereWords>, console: &mut Console) -> Result<(Plan, Option<HereWords>), Ended> {
        match local {
            Some(here) if here.dropped.is_some() => {
                let plan = self.replan(&here.words.iter().map(OsString::from).collect::<Vec<_>>(), console)?;
                Ok((plan, Some(here)))
            }
            local => Ok((plan, local)),
        }
    }

    /// The words of a run here from the start ([`Run::local_words`]), once the run took the words it left when it
    /// dropped its `--no-build` ([`take_dropped`]), so it now knows the command it journals and reads its durations by
    /// ([`Run::open_durations`]). A light run that dropped the word before its route (`dropped`,
    /// [`Run::drop_before_route`]) keeps those words, which a fallback here runs too, and says its drop line now: as a
    /// run here does when its route kept it here, else without where it builds ([`Run::dropped_line`]). An `--alone`
    /// run given neither `--builder` nor `--os` readies its log here, once its `--no-build` is known to stand
    /// ([`readies_log_first`]).
    ///
    /// # Errors
    ///
    /// The usage status of an `--alone` run whose `--no-build` would be dropped, refused with its line said
    /// ([`alone_refused`]), or the failed status of a log that cannot be readied ([`prepare_log`]).
    fn take_local(&mut self, route: &Route, placed: &Placed, dropped: Option<HereWords>, console: &mut Console) -> Result<Option<HereWords>, u32> {
        if let Some(here) = dropped {
            if let Some(reason) = &here.dropped {
                let line = match route {
                    Route::Routed(_) => format!("gate: dropped --no-build: {reason}"),
                    Route::Local { .. } | Route::Refused(_) | Route::Stage(_) => self.dropped_line(reason),
                };
                console.err(&line);
            }
            return Ok(Some(here));
        }
        let local = self.local_words(route, placed.place(), console);
        if self.request.alone {
            if alone_refused(local.as_ref(), console) {
                return Err(u32::from(USAGE_STATUS));
            }
            if !self.request.names_builders() {
                prepare_log(&self.log, console)?;
            }
        }
        take_dropped(self, local.as_ref(), console);
        Ok(local)
    }

    /// The words of a run here from the start, its worktree when it is known, and why its `--no-build` was dropped
    /// ([`Run::no_build_words`]). Its worktree comes from the route's `place`, else from one git call, asked only when
    /// the words have a `--no-build` word to drop; a command outside a worktree keeps its words. `None` for a routed
    /// run, and for a command with a word that is not valid Unicode, which runs as it is.
    fn local_words(&self, route: &Route, place: Option<&Place>, console: &mut Console) -> Option<HereWords> {
        if matches!(route, Route::Routed(_)) {
            return None;
        }
        self.here_words(place, console)
    }

    /// The words of a run here, its worktree when it is known, and why its `--no-build` was dropped, as
    /// [`Run::local_words`] says them of a run its route kept here. `None` for a command with a word that is not valid
    /// Unicode.
    fn here_words(&self, place: Option<&Place>, console: &mut Console) -> Option<HereWords> {
        let words = unicode_words(&self.request.command)?;
        let mut found = place.map(|place| Worktree {
            root: place.root.clone(),
            prefix: place.prefix.clone(),
        });
        let (words, dropped) = self.no_build_words(
            words,
            |console| {
                if found.is_none() {
                    found = self.worktree(false, console);
                }
                found.as_ref().map(|worktree| worktree.root.clone())
            },
            console,
        );
        Some(HereWords {
            words,
            worktree: found,
            dropped,
        })
    }

    /// The words a dotnet `--no-build` command of `words` runs in the worktree `root` finds, and why the word was
    /// dropped, `None` when it is kept: each exact `--no-build` word of a dotnet command that builds dropped
    /// ([`without_no_build`]) when the worktree has a nothing-back record or a project without
    /// `obj\project.assets.json` ([`Run::no_build_reason`]), else the words as given. `root` is asked once the words have
    /// one to drop, so a command that drops nothing pays no git call ([`Run::worktree`]).
    fn no_build_words(
        &self,
        words: Vec<String>,
        root: impl FnOnce(&mut Console) -> Option<String>,
        console: &mut Console,
    ) -> (Vec<String>, Option<String>) {
        let dropped = without_no_build(words.clone());
        if dropped.len() == words.len() {
            return (words, None);
        }
        let Some(root) = root(console) else {
            return (words, None);
        };
        match self.no_build_reason(&root, &words, console) {
            Some(reason) => (dropped, Some(reason)),
            None => (words, None),
        }
    }

    /// The request and nesting of this run once its `--no-build` is dropped: the run here is a build, so it asks for a
    /// heavy slot whatever slot the caller named, runs `words`, and is under its parent as a heavy gate is, a parent
    /// that stands in for an ended one looked for again for a heavy gate ([`Nesting::as_heavy`]).
    fn as_heavy(&self, words: &[String], console: &mut Console) -> (RunRequest, Nesting) {
        let request = RunRequest {
            slot: Slot::Heavy,
            command: words.iter().map(OsString::from).collect(),
            ..self.request.clone()
        };
        let trusted = self.request.test_seams.parent_job_trusted;
        let nesting = self.nesting.as_heavy(|| enclosing_of(self.root, Slot::Heavy, &[], trusted, console));
        (request, nesting)
    }

    /// The line a run says as it drops its `--no-build` for `reason`, naming where it builds: on the slot of the parent
    /// gate that covers or lent it, on no slot inside a box run, else on the critical slot of a critical run or a heavy
    /// slot of its own ([`dropped_line`]).
    fn dropped_line(&self, reason: &str) -> String {
        let lent_by = self.lent.then(|| self.nesting.uncovering()).flatten();
        let parent = self.nesting.covering().or(lent_by);
        dropped_line(reason, parent, matches!(self.nesting, Nesting::InBox), self.request.slot)
    }

    /// Why a dotnet `--no-build` run of `words` in the worktree at `root` drops the word, `None` when it keeps it: kept
    /// when the worktree's built-here record says the last build of what the words build ran here under their settings
    /// ([`no_build::last_build_ran_here`], the rule a routed run is kept here by); else dropped when the worktree has a
    /// nothing-back record that does not list the project the words name as built here
    /// ([`no_build::named_project_key`]) under the configuration, framework and runtime the words set
    /// ([`BuildSettings::same_as`]), or a project it builds has no `obj\project.assets.json`
    /// ([`Run::without_assets`]), asked only without such a record ([`no_build::drop_reason`]). A record that names a
    /// configuration other than the one the words set (compared as the send veto compares them, ignoring letter case) is
    /// set aside as no record: it says nothing of this build, so the obj check decides. A record naming no configuration
    /// stands for every run, and words setting no `-c` keep the old rule, dropped by any record that stands. A record
    /// that cannot be read counts as there, said.
    fn no_build_reason(&self, root: &str, words: &[String], console: &mut Console) -> Option<String> {
        if no_build::last_build_ran_here(&self.root.path, root, words).is_some() {
            return None;
        }
        let path = v1::nothing_back_path(&self.root.path, &work_folder_key(root));
        let record = no_build::read_record(&path).unwrap_or_else(|error| {
            console.err(&format!("gate: cannot read {}: {error}", path.display()));
            Some(NothingBack {
                host: None,
                settings: BuildSettings::default(),
                built: Vec::new(),
            })
        });
        let settings = build_settings(words);
        let record = record.filter(|record| {
            let built = no_build::named_project_key(words, Path::new(root)).is_some_and(|key| record.built.contains(&key));
            let same_settings = built && record.settings.same_as(&settings);
            let other_configuration = matches!(
                (&record.settings.configuration, &settings.configuration),
                (Some(left), Some(right)) if left.to_lowercase() != right.to_lowercase()
            );
            !(same_settings || other_configuration)
        });
        no_build::drop_reason(record, || self.without_assets(Path::new(root), words, console))
    }

    /// The first project of the worktree at `root` the dotnet command `words` builds with no `obj\project.assets.json`:
    /// of the project or solution it names ([`no_build::named_without_assets`]), else of the worktree's tracked projects
    /// ([`no_build::first_without_assets`]). `None` when each has it, when the worktree's build files may move it
    /// ([`no_build::moves_intermediates`]), and when the projects cannot be listed or the build files read, which is
    /// said.
    fn without_assets(&self, root: &Path, words: &[String], console: &mut Console) -> Option<String> {
        let cannot = |console: &mut Console, line: String| {
            console.err(&line);
            None
        };
        match no_build::moves_intermediates(root) {
            Ok(true) => return None,
            Ok(false) => {}
            Err(error) => return cannot(console, format!("gate: {error}")),
        }
        if let Some(target) = dotnet_target(words) {
            return no_build::named_without_assets(&target, root).unwrap_or_else(|error| cannot(console, format!("gate: {error}")));
        }
        match no_build::project_listing(root, git::limit(&self.request.test_seams)) {
            Ok(listing) => no_build::first_without_assets(root, &listing),
            Err(error) => cannot(console, format!("gate: cannot list the worktree's projects: {error}")),
        }
    }

    /// The git worktree the gate runs in ([`no_build::worktree`]); `None` outside a repository, and when git cannot be
    /// asked or fails otherwise, which is said, unless `quiet_without_git` and git cannot be found or started.
    fn worktree(&self, quiet_without_git: bool, console: &mut Console) -> Option<Worktree> {
        match no_build::worktree(git::limit(&self.request.test_seams)) {
            Ok(worktree) => worktree,
            Err(Unfound::NoGit(_)) if quiet_without_git => None,
            Err(error) => {
                console.err(&format!("gate: cannot find the command's git worktree: {}", error.text()));
                None
            }
        }
    }

    /// Updates the worktree's built-here and nothing-back records after a run here that passed, once its slot is
    /// released: a dotnet build in place writes the built-here entries of the projects it built
    /// ([`Run::built_here_entry`], [`Run::record_built_here`]); a dotnet build of the whole worktree clears the
    /// nothing-back record ([`Run::clear_nothing_back`]), and a build of one project adds that project to the record's
    /// `built` list ([`Run::record_change`], [`no_build::add_built`]) under the key lock the built-here write took,
    /// never waiting for it a second time. A key that cannot be added is said.
    fn settle_nothing_back(&self, mut here: HereWords, console: &mut Console) {
        let settings = build_settings(&here.words);
        let mut taken = None;
        if let Some((folder, projects)) = self.built_here_entry(&mut here, console) {
            taken = Some((self.record_built_here(&folder, &projects, &settings, console), folder));
        }
        match self.record_change(here, console) {
            Some(RecordChange::Clear {
                path,
                folder,
                settings: cleared,
            }) => remove_nothing_back(&self.root.root, (&path, &folder), &cleared, console),
            Some(RecordChange::Add { path, folder, project }) => {
                // The key lock a routed run writes the record under, so a fresh record it writes meanwhile is kept.
                let held = match taken {
                    Some((held, taken_folder)) if taken_folder == folder => held,
                    _ => self.hold_folder_key(&folder, console),
                };
                let added = held
                    .map_err(|reason| format!("gate: cannot add to {}: {reason}", path.display()))
                    .and_then(|_held| hold_records(&self.root.root, &folder).and_then(|_records| no_build::add_built(&path, &project, &settings)));
                if let Err(line) = added {
                    console.err(&line);
                }
            }
            None => {}
        }
    }

    /// The work-folder key and the built-here entries ([`v1::built_here_path`]) a passing run here of `here`'s words
    /// writes: for an SDK dotnet build other than `msbuild` ([`sdk_build_target`]) that builds in place
    /// ([`builds_in_place`]), the keys of the projects inside the worktree it builds ([`no_build::built_projects`]).
    /// `here`'s worktree is looked up when it has none and the words may have an entry, git that cannot be found or
    /// started counting as none, unsaid, and kept for the nothing-back record's update. `None` for any other words.
    fn built_here_entry(&self, here: &mut HereWords, console: &mut Console) -> Option<(String, Vec<String>)> {
        let target = sdk_build_target(&here.words).filter(|_| builds_in_place(&here.words))?;
        if target == BuildTarget::Other && !no_build::names_project(&here.words) {
            return None;
        }
        if here.worktree.is_none() {
            here.worktree = self.worktree(true, console);
        }
        let worktree = here.worktree.as_ref()?;
        let (_, projects) = no_build::built_projects(&here.words, Path::new(&worktree.root))?;
        Some((work_folder_key(&worktree.root), projects))
    }

    /// Writes the entries of `projects` under `settings` into the built-here record of the work-folder key `folder`
    /// ([`no_build::record_built_here`]) and removes its outputs-from record ([`v1::outputs_from_path`]), since the PC's
    /// outputs no longer are what a builder last sent, both under the key lock a routed run of the worktree holds. The
    /// lock is taken with a brief retry ([`KeyTake::Brief`]), as a local write holds it for milliseconds: a lock still
    /// held after it writes no entry, saying so in the log, and is then taken once more with a wait bounded hard at the
    /// key-wait bound ([`KeyTake::Bounded`]), said in the log first, for the outputs-from record alone, which a routed
    /// run's pull writes under that lock. A lock not taken either way, for any reason, still removes the outputs-from
    /// record, without it, saying so in the log. A record trimmed to fit its cap is said in the log; a record that
    /// cannot be written or removed, or a lock that cannot be opened or taken, is said.
    ///
    /// # Errors
    ///
    /// Why the lock is not held, so the caller does not wait for it again.
    fn record_built_here(
        &self,
        folder: &str,
        projects: &[String],
        settings: &BuildSettings,
        console: &mut Console,
    ) -> Result<OwnedMutexGuard, String> {
        let path = v1::built_here_path(&self.root.path, folder);
        let outputs_from = v1::outputs_from_path(&self.root.path, folder);
        // A routed run in a later work folder of the worktree is as much in flight as one in its own.
        let free = self
            .try_folder_key(folder, KeyTake::Brief, console)
            .map_err(|untaken| (untaken, folder.to_owned()))
            .and_then(|held| self.later_lanes_free(folder).map(|lanes| (held, lanes)));
        let taken = match free {
            Ok((held, _lanes)) => {
                let written = hold_records(&self.root.root, folder).and_then(|_records| no_build::record_built_here(&path, projects, settings));
                match written {
                    Ok(Some(left)) => console.note(&format!("gate: built-here record trimmed to {left} entries")),
                    Ok(None) => {}
                    Err(line) => console.err(&line),
                }
                Ok(held)
            }
            Err((Untaken::Held(_), held_folder)) => {
                console.note(&format!("gate: built-here record not written: work folder {held_folder} is held"));
                console.note(&format!("gate: waiting for the work folder's key to remove {}", outputs_from.display()));
                self.try_folder_key(folder, KeyTake::Bounded, console).map_err(Untaken::why)
            }
            Err((untaken, _)) => {
                let why = untaken.why();
                console.err(&format!("gate: cannot write {}: {why}", path.display()));
                Err(why)
            }
        };
        remove_record(&outputs_from, console);
        if let Err(why) = &taken {
            console.note(&format!("gate: removed {} without the work folder's key: {why}", outputs_from.display()));
        }
        taken
    }

    /// Removes the built-here record of the routed run `remote`'s work-folder key before its attempt, under the key lock
    /// the caller holds, when its words as sent build: its command as given is a dotnet build of any target
    /// ([`dotnet_builds`]), or the route dropped its `--no-build` with no send planned, since the builder may build the
    /// projects it references too and bring their outputs back ([`no_build::clear_built_here`]). A send that does not
    /// land and runs the dropped words removes it in the client ([`remote::client`]).
    ///
    /// # Errors
    ///
    /// The line saying the record cannot be removed, so the attempt is not sent.
    fn clear_built_here(&self, remote: &RemoteRun) -> Result<(), String> {
        let dropped = remote.dropped_no_build && remote.send.is_none();
        if !dropped && !unicode_words(&self.request.command).is_some_and(|words| dotnet_builds(&words)) {
            return Ok(());
        }
        let base = self.base_key(remote);
        let _records = hold_records(&self.root.root, base)?;
        no_build::clear_built_here(&v1::built_here_path(&self.root.path, base))
    }

    /// The own work-folder key of the worktree of the routed run `remote`, which names its records: the run's key, or
    /// the worktree's own for a run in a later work folder ([`Run::lane`]).
    fn base_key<'k>(&'k self, remote: &'k RemoteRun) -> &'k str {
        self.lane.as_ref().map_or(&remote.key, |lane| &lane.base)
    }

    /// The locks of the later work folders of the worktree whose own key is `folder`, each taken without waiting, so a
    /// build here writes its built-here entry only while no routed run of the worktree is in any of them: `--test-lanes`
    /// of them, else [`MOST_LANES`].
    ///
    /// # Errors
    ///
    /// A folder another run holds, as [`Untaken::Held`], or a lock that cannot be opened or taken, with that folder's key.
    fn later_lanes_free(&self, folder: &str) -> Result<Vec<OwnedMutexGuard>, (Untaken, String)> {
        let lanes = self.request.test_seams.lanes.unwrap_or(MOST_LANES);
        lane_keys(folder, lanes)
            .iter()
            .map(|key| match worktree_record::try_hold_key(&self.root.root, key) {
                Ok(Some(held)) => Ok(held),
                Ok(None) => Err((Untaken::Held(Duration::ZERO), key.clone())),
                Err(why) => Err((Untaken::Failed(why), key.clone())),
            })
            .collect()
    }

    /// Holds the lock of the work-folder key `folder`, the one a routed run of the worktree holds while it writes the
    /// worktree's nothing-back record ([`Run::take_key`]), waiting for another holder up to the run's key-wait bound,
    /// which a live drain marker holds off ([`KeyTake::HeldOff`]).
    ///
    /// # Errors
    ///
    /// Why the lock is not held: it cannot be opened or taken, another run held it for the whole bound, or a Ctrl+C
    /// ended the wait.
    fn hold_folder_key(&self, folder: &str, console: &mut Console) -> Result<OwnedMutexGuard, String> {
        self.try_folder_key(folder, KeyTake::HeldOff, console).map_err(|untaken| match untaken {
            Untaken::Held(bound) => format!("another run of the worktree held the work folder's key for {} ms", bound.as_millis()),
            Untaken::Interrupted => "Ctrl+C ended the wait for the work folder's key".to_owned(),
            Untaken::Failed(why) => why,
        })
    }

    /// Appends one line to the key-waits test seam's file, when it is set, for a take of the work folder's key that
    /// waits ([`KeyTake::Bounded`], [`KeyTake::HeldOff`]); a file that cannot be written is said.
    fn count_key_wait(&self, console: &mut Console) {
        let Some(path) = self.request.test_seams.key_waits.as_deref() else {
            return;
        };
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| io::Write::write_all(&mut file, b"wait\n"));
        if let Err(error) = appended {
            console.err(&format!("gate: cannot write {}: {error}", path.display()));
        }
    }

    /// Takes the lock of the work-folder key `folder` in slices, between which a Ctrl+C ends the take, for up to the
    /// bound `wait` sets ([`KeyTake`]); past a [`KeyTake::HeldOff`] bound, a live drain marker of any builder holds the
    /// bound off, said once, an entry the marker probe skips noted in the log once through `console`. The key-wait test
    /// seam sets every bound.
    ///
    /// # Errors
    ///
    /// Why the lock is not held ([`Untaken`]).
    fn try_folder_key(&self, folder: &str, wait: KeyTake, console: &mut Console) -> Result<OwnedMutexGuard, Untaken> {
        let name = self.root.root.object_name(KernelObject::Routed { hash: key_hash(folder) });
        let unseamed = if wait == KeyTake::Brief { BRIEF_KEY_WAIT } else { KEY_WAIT };
        let bound = self.request.test_seams.key_wait_ms.map_or(unseamed, Duration::from_millis);
        let begun = Instant::now();
        let mut said = drain::ProbeSaid::default();
        let mut past_bound_said = false;
        if wait != KeyTake::Brief {
            self.count_key_wait(console);
        }
        let mut reached = self
            .request
            .test_seams
            .built_here_key_reached
            .as_deref()
            .filter(|_| wait == KeyTake::Brief);
        loop {
            // A wait that times out gives its handle up, so each slice waits on one of its own.
            let mutex = NamedMutex::open(&name).map_err(|error| Untaken::Failed(format!("cannot open the mutex {name}: {error}")))?;
            match mutex.acquire_owned(KEY_WAIT_SLICE) {
                Ok(held) => return Ok(held),
                Err(AcquireError::Timeout) => {
                    if let Some(path) = reached.take()
                        && let Err(error) = fs::write(path, "")
                    {
                        console.err(&format!("gate: cannot write {}: {error}", path.display()));
                    }
                }
                Err(AcquireError::Failed(error)) => return Err(Untaken::Failed(format!("cannot take the mutex {name}: {error}"))),
            }
            if self.host.interrupt.is_some_and(Interrupt::is_raised) {
                return Err(Untaken::Interrupted);
            }
            if begun.elapsed() < bound {
                continue;
            }
            if wait != KeyTake::HeldOff {
                return Err(Untaken::Held(bound));
            }
            // The key is the worktree's on every builder: a live drain marker of any of them holds the bound off.
            let probed = drain::any_marker_stands(&self.root.path, &mut |path, error| said.skipped(console, path, error));
            match probed {
                Ok(true) => say_once(console, &mut past_bound_said, KEY_HELD_OFF_LINE),
                Ok(false) => return Err(Untaken::Held(bound)),
                Err(error) => {
                    return Err(Untaken::Failed(format!(
                        "another run of the worktree held the work folder's key for {} ms, and the drain markers cannot be probed: {error}",
                        bound.as_millis()
                    )));
                }
            }
        }
    }

    /// Removes the worktree's nothing-back record after a routed run that brought its outputs back
    /// ([`Run::leave_nothing_back`]), when the words it ran are a dotnet build of the whole worktree that rebuilt what the
    /// record stands for ([`Run::record_change`]); a build of one project there adds nothing. A record that cannot be
    /// removed is said.
    fn clear_nothing_back(&self, here: HereWords, console: &mut Console) {
        if let Some(RecordChange::Clear { path, folder, settings }) = self.record_change(here, console) {
            remove_nothing_back(&self.root.root, (&path, &folder), &settings, console);
        }
    }

    /// What a passing run of `here`'s words does to its worktree's nothing-back record (`here`'s worktree, else the one
    /// git gives, git that cannot be found or started counting as none, unsaid), for words that are an SDK dotnet build
    /// other than `msbuild` ([`sdk_build_target`]). One of a solution, or of nothing run at the worktree's root, clears
    /// it when it set the configuration, framework and runtime the record's build set ([`BuildSettings::same_as`]);
    /// one of a single project inside the worktree, built in place ([`builds_in_place`]), adds the project's key
    /// ([`no_build::named_project_key`]), which [`no_build::add_built`] does only under the same settings rule. `None`
    /// for any other words, and when there is no record to clear; a record that cannot be read is said and left. Words
    /// that name something other than a project built in place ([`no_build::names_project`]) look for no worktree, so
    /// they start no git process and say nothing.
    fn record_change(&self, here: HereWords, console: &mut Console) -> Option<RecordChange> {
        let target = sdk_build_target(&here.words)?;
        if target == BuildTarget::Other && !(builds_in_place(&here.words) && no_build::names_project(&here.words)) {
            return None;
        }
        let worktree = here.worktree.or_else(|| self.worktree(true, console))?;
        let folder = work_folder_key(&worktree.root);
        let path = v1::nothing_back_path(&self.root.path, &folder);
        let whole = match target {
            BuildTarget::Solution => true,
            BuildTarget::Unnamed => worktree.prefix.is_empty(),
            BuildTarget::Other => false,
        };
        if !whole {
            let project = builds_in_place(&here.words)
                .then(|| no_build::named_project_key(&here.words, Path::new(&worktree.root)))
                .flatten()?;
            return Some(RecordChange::Add { path, folder, project });
        }
        let record = match no_build::read_record(&path) {
            Ok(record) => record?,
            Err(error) => {
                console.err(&format!("gate: cannot read {}: {error}", path.display()));
                return None;
            }
        };
        let settings = build_settings(&here.words);
        record
            .settings
            .same_as(&settings)
            .then_some(RecordChange::Clear { path, folder, settings })
    }

    /// A plan of `words`, which a run here runs in place of the command as given; else how the run ended when they
    /// cannot be planned.
    fn replan(&self, words: &[OsString], console: &mut Console) -> Result<Plan, Ended> {
        self.replan_with(words, Adjusted::NONE, console)
    }

    /// [`Run::replan`], with the command's environment `adjusted`.
    fn replan_with(&self, words: &[OsString], adjusted: Adjusted<'_>, console: &mut Console) -> Result<Plan, Ended> {
        let at = Where {
            root: self.root,
            gate: &self.gate,
            nesting: self.nesting,
            log: self.log.path(),
        };
        Plan::prepare_without(self.request, words, &at, adjusted, console).map_err(|NotRun { status, line }| {
            console.err(&line);
            Ended {
                status: i64::from(status),
                facts: None,
            }
        })
    }

    /// Ends a run the client ran to its end: the verdict with the passed line on the run's host and, when the verdict
    /// passes, the lines naming the folders the run left stale ([`stale_lines`]); its markers not scanned when the
    /// client killed the run or the console was interrupted, and the facts its release carries, with the adjusted
    /// seconds the box said. Its verdict is the PC's own cut of the run call first, a stall or the backstop
    /// ([`RemoteOutcome::pc_cut`]), which a later kill line of a fetch after the cut never replaces; then the kill the
    /// box's kill tag named; then a transfer that failed; else the client's kill, by the kill line in the log, or the
    /// status.
    fn remote_ended(&mut self, outcome: &RemoteOutcome, passing: Passing<'_>, wall: Duration, console: &mut Console) -> Ended {
        self.trace.phases = phases(&outcome.split);
        let interrupted = self.host.interrupt.is_some_and(Interrupt::is_raised);
        // A client that wrote nothing left no log; the verdict reads one.
        if let Err(error) = OpenOptions::new().append(true).create(true).open(self.log.path()) {
            let problem = format!("cannot create the log {}: {error}", self.log.path().display());
            return self.gate_failed(&problem, None, console);
        }
        match self.verdict(outcome.status, Some(passing), outcome.killed || interrupted, &[], console) {
            Ok(status) => {
                let verdict = if let Some(kill) = outcome.pc_cut {
                    crate::remote::pc_cut_verdict(kill)
                } else if let Some(kill) = outcome.box_killed {
                    crate::remote::box_kill_verdict(kill)
                } else if outcome.transfer_failed {
                    Verdict::TransferFailed
                } else {
                    let kill = if outcome.killed { self.kill_line(console) } else { None };
                    Verdict::of(kill.as_deref(), outcome.status, status)
                };
                Ended {
                    status,
                    facts: Some(RunFacts {
                        wall_seconds: wall.as_secs_f64(),
                        adjusted_seconds: outcome.adjusted,
                        avg_cores: None,
                        peak_cores: None,
                        free_cores: None,
                        verdict,
                    }),
                }
            }
            Err(problem) => self.gate_failed(&problem, None, console),
        }
    }

    /// The log's last kill line, as the client's watchdog wrote it; `None` when it holds none, or, said, when it cannot
    /// be read.
    fn kill_line(&self, console: &mut Console) -> Option<String> {
        let is_kill = |line: &str| Verdict::of(Some(line), 0, 0) != Verdict::Passed;
        self.log
            .last_line(is_kill)
            .inspect_err(|error| console.err(&format!("gate: cannot read the log {}: {error}", self.log.path().display())))
            .ok()
            .flatten()
    }

    /// What a take of the run's slot is journalled and claimed with, naming `parent_pid` ([`Taker`]), with the survey
    /// the run reads the other gates with, which the caller borrows beside it. The claim carries `expected` and the
    /// run's `ceiling`.
    fn taker<'t>(&'t mut self, parent_pid: Option<u32>, expected: Option<&'t Map<String, Value>>, ceiling: u64) -> (Taker<'t>, &'t mut Survey) {
        let taker = Taker {
            root: self.root,
            gate: &self.gate,
            request: self.request,
            ceiling,
            log: &self.log,
            tag: self.tag.as_ref(),
            journal: &mut self.journal,
            parent_pid,
            expected,
            journals: self.staging.is_none(),
        };
        (taker, &mut self.survey)
    }

    /// The [`Taker`] of a run whose watch may take a slot once a covering parent ends, naming `parent_pid`, with the
    /// parts the caller borrows beside it: where the run keeps that slot ([`Run::late`]), and its covered marker
    /// ([`Run::covered`]). A run a parent's slot covers has no durations, so its late take's claim expects nothing; the
    /// claim carries the run's `ceiling`.
    fn late_taker(&mut self, parent_pid: Option<u32>, ceiling: u64) -> (Taker<'_>, &mut Option<LateSlot>, &mut Option<Covered>) {
        let taker = Taker {
            root: self.root,
            gate: &self.gate,
            request: self.request,
            ceiling,
            log: &self.log,
            tag: self.tag.as_ref(),
            journal: &mut self.journal,
            parent_pid,
            expected: None,
            journals: true,
        };
        (taker, &mut self.late, &mut self.covered)
    }

    /// Waits its turn for a slot of `pool` and takes it into `held` the moment it has it, then writes the claim and
    /// journals the take, with the remote tag while the run has one. `since` is the moment the wait counts from, the run's
    /// own `queue` line for a run the full remote pool sent back and for a light run the critical barrier held back, in
    /// its later waits here and its remote take, and `None` for every other wait, which counts from now;
    /// the wait, its still-waiting lines and its journal all count from that one instant. `left` limits a remote wait
    /// to what is left of the run's remote budget, `None` waiting for the whole budget ([`Wait::limit_to`]).
    /// When the slot was taken; else a Ctrl+C ended the wait, which deletes the ticket at once, wakes the waiters and
    /// journals the abandon, or a remote pool stayed full past the wait's limit, which deletes the ticket, or a light
    /// parent lent the run its slot, which deletes the ticket and wakes the waiters. A wait that said its waiting line
    /// makes the take say how long it waited, after the claim and its journal line and before the expected-time line.
    fn take(&mut self, pool: Pool, since: Option<Instant>, left: Option<Duration>, held: &mut Option<Taken>, console: &mut Console) -> Taking {
        self.take_listed((pool, &[]), since, left, held, console).0
    }

    /// [`Run::take`] of a slot of `pool`, or, with `also` the other listed builders' pools in score order each with its
    /// alias, of whichever listed pool frees a slot first ([`Wait::queue_listed`]), and the index in that wait's listed
    /// pools of the one it took, 0 for `pool`. The ticket is deleted straight after the take; then everything of the
    /// take follows the builder taken: the run's remote tag names it, and its estimate, re-read for it, gives the
    /// claim's `expected`, the ceiling and the expected-time line.
    fn take_listed(
        &mut self,
        (pool, also): (Pool, &[&RemoteRun]),
        since: Option<Instant>,
        left: Option<Duration>,
        held: &mut Option<Taken>,
        console: &mut Console,
    ) -> (Taking, usize) {
        let queued = since.unwrap_or_else(Instant::now);
        let estimate = self.estimate(console);
        let expected = estimate.as_ref().map(expected_field);
        let arrival = Arrival {
            gate: &self.gate,
            request: self.request,
            queued,
            arrived: self.arrived,
            builder: self.tag.as_ref().map(|tag| tag.host.as_str()),
            after_fallback: since.is_some(),
            under: match self.nesting {
                Nesting::Under(parent) => Some(UnderParent {
                    pid: parent.pid,
                    start_ms: parent.start_ms,
                    lends: true,
                }),
                // A parent that holds no slot has none to lend: it names only the pause marker the gate keeps.
                Nesting::Beside(parent) => Some(UnderParent {
                    pid: parent.pid,
                    start_ms: parent.start_ms,
                    lends: false,
                }),
                _ => None,
            },
            expected: expected.as_ref(),
        };
        let others: Vec<(BuilderPool, &str)> = also
            .iter()
            .map(|run| (BuilderPool::of(&run.builder), run.builder.alias.as_str()))
            .collect();
        let mut wait = Wait::queue_listed(self.root, (pool, &others), arrival, self.host, console);
        if let Some(left) = left {
            wait.limit_to(left);
        }
        // Only a light run its start decision kept here may be sent to a builder by a critical request; one that routed
        // and fell back here is never rerouted ([`Run::may_reroute`]).
        if matches!(pool, Pool::Local(gate_state::SlotKind::Light)) && self.would.is_some() && self.may_reroute && !self.request.names_builders() {
            wait.may_route();
        }
        if pool.is_remote() && self.rerouted_for.is_some() {
            wait.keep_spare();
        }
        let (taken, index) = loop {
            match wait.until_taken(&mut self.survey, console) {
                Waited::Taken { taken, pool } => break (held.insert(taken), pool),
                Waited::Lent(beside) => {
                    let Some(figures) = self.lent_as_it_waits(beside, estimate.as_ref(), expected.as_ref(), console) else {
                        wait.refuse_lend();
                        continue;
                    };
                    wait.end(console);
                    slots::wake_waiters(self.root, &mut self.survey, console);
                    return (Taking::Lent(figures), 0);
                }
                Waited::Interrupted => {
                    self.abandon(wait, pool, queued, console);
                    return (Taking::Interrupted, 0);
                }
                Waited::TimedOut => {
                    wait.end(console);
                    slots::wake_waiters(self.root, &mut self.survey, console);
                    return (Taking::Full, 0);
                }
                Waited::HeldBack(by) => {
                    wait.end(console);
                    slots::wake_waiters(self.root, &mut self.survey, console);
                    return (Taking::HeldBack { by, queued }, 0);
                }
            }
        };
        let waited = queued.elapsed().as_secs_f64();
        let took_line = wait.took_line(index, waited);
        // No listed pool is held back past the take: the ticket goes before any step of the builder taken.
        wait.end(console);
        let took = Instant::now();
        let (pool, estimate, expected) = match index.checked_sub(1).map(|other| also[other]) {
            None => (pool, estimate, expected),
            Some(run) => {
                // The builder taken says its route lines, as a later builder does, before its took line.
                run.lines().iter().for_each(|line| console.err(line));
                self.tag = Some(RemoteTag {
                    host: run.builder.alias.clone(),
                    key: run.key.clone(),
                    critical_pid: self.rerouted_for,
                });
                let estimate = self.estimate(console);
                let expected = estimate.as_ref().map(expected_field);
                (Pool::Remote(BuilderPool::of(&run.builder)), estimate, expected)
            }
        };
        let parent_pid = self.nesting.uncovering().map(|parent| parent.pid);
        self.routing.parent_pid = parent_pid;
        let (figures, resolved) = Figures::resolved(self.request.timeout, estimate.as_ref());
        let (mut taker, survey) = self.taker(parent_pid, expected.as_ref(), figures.ceiling);
        taker.took(taken, pool, waited, survey, console);
        if let Some(line) = took_line {
            console.err(&line);
        }
        say_expected(estimate.as_ref(), resolved, console);
        (Taking::Took(took, figures), index)
    }

    /// The figures of a run its light parent lent its slot as it waited, the lend decided holding the beside mutex
    /// `beside`: the command runs on the parent's slot under the ceiling the take's `estimate` resolves, which it says
    /// as a take of its own slot does, with no expected-time line. Its lend marker is written, with what the durations
    /// store `expected`, before the mutex is let go. `None` when the marker cannot be written: the run waits on.
    fn lent_as_it_waits(
        &mut self,
        beside: OwnedMutexGuard,
        estimate: Option<&Estimate>,
        expected: Option<&Map<String, Value>>,
        console: &mut Console,
    ) -> Option<Figures> {
        let Nesting::Under(parent) = self.nesting else {
            unreachable!("only a gate under a light parent is lent its parent's slot")
        };
        let (figures, resolved) = Figures::resolved(self.request.timeout, estimate);
        self.lend = Some(self.lend_marker(parent.pid, figures.ceiling, expected, console)?);
        drop(beside);
        if let Some(estimate) = estimate {
            say_ceiling(estimate, resolved, console);
        }
        Some(figures)
    }

    /// Waits for the machine as a critical gate and takes it into `held` once it holds every heavy slot and its light
    /// slot, then says the holds line, writes the critical claim, journals the take with what it found and wakes the
    /// waiters, so a reader that sees the take finds its claim, unless the claim could not be written. When the machine
    /// was taken; else a Ctrl+C ended the wait, which says so, journals the abandon, then releases what it took so far,
    /// deletes the ticket and wakes the waiters.
    fn take_machine(&mut self, held: &mut Option<Machine>, console: &mut Console) -> Taking {
        let queued = Instant::now();
        let estimate = self.estimate(console);
        let expected = estimate.as_ref().map(expected_field);
        let arrival = Arrival {
            gate: &self.gate,
            request: self.request,
            queued,
            arrived: self.arrived,
            builder: None,
            after_fallback: false,
            under: None,
            expected: expected.as_ref(),
        };
        let wait = MachineWait::queue(self.root, arrival, self.host, console);
        let (machine, snapshot) = match wait.until_held(&mut self.survey, console) {
            MachineWaited::Held(machine, snapshot) => (held.insert(machine), snapshot),
            MachineWaited::Interrupted(machine) => {
                console.err("gate: interrupted while waiting for the machine");
                let waited_seconds = queued.elapsed().as_secs_f64();
                self.journal.write(&JournalEvent::Abandon { waited_seconds }, None, console);
                machine.release(self.root, &mut self.survey, console);
                return Taking::Interrupted;
            }
        };
        let waited = queued.elapsed().as_secs_f64();
        let line = machine::holds_line(Timestamp::now(), waited, &snapshot, machine);
        let parent_pid = self.nesting.uncovering().map(|parent| parent.pid);
        self.routing.parent_pid = parent_pid;
        let take = JournalEvent::Take {
            slots: machine.names(),
            waited_seconds: waited,
            abandoned: machine.abandoned().to_vec(),
            machine: Some(snapshot),
            // A critical gate under a parent whose slot does not cover it is refused, so only a parent that holds no
            // slot is named here.
            parent_pid,
        };
        console.err(&line);
        let took = Instant::now();
        let (figures, resolved) = Figures::resolved(self.request.timeout, estimate.as_ref());
        let of = ClaimOf {
            gate: &self.gate,
            ceiling: figures.ceiling,
            log: self.log.path(),
            remote: None,
            reason: self.request.reason.as_deref(),
            expected: expected.as_ref(),
        };
        machine.write_claim(&of, console);
        self.journal.write(&take, None, console);
        slots::wake_waiters(self.root, &mut self.survey, console);
        say_expected(estimate.as_ref(), resolved, console);
        self.log_load(When::Start, None, console);
        Taking::Took(took, figures)
    }

    /// Writes the machine's load over a window at `when` to the log of a run that holds the machine alone, `job` being
    /// its command's once it has one; any other run writes nothing.
    fn log_load(&mut self, when: When, job: Option<&Job>, console: &mut Console) {
        if !self.request.alone {
            return;
        }
        let measuring = Measuring {
            pid: self.gate.pid,
            start_ms: self.gate.start_ms,
            root: &self.root.path,
            job,
            window: self.request.test_seams.load_window_ms.map_or(load::WINDOW, Duration::from_millis),
            interrupt: self.host.interrupt,
        };
        let block = load::log_load(when, &measuring, self.host.processors, console);
        self.load_blocks.push(block);
    }

    /// Writes the end window of a run that wrote its start window and not yet its end window, `job` being its
    /// command's when one started, so the start block always has its end block.
    fn log_owed_end_load(&mut self, job: Option<&Job>, console: &mut Console) {
        if self.load_blocks.len() == 1 {
            self.log_load(When::End, job, console);
        }
    }

    /// Leaves the queue of `pool` after a Ctrl+C: deletes the ticket, wakes the waiters, says so and journals the
    /// abandon, with the remote tag while the run has one.
    fn abandon(&mut self, wait: Wait<'_>, pool: Pool, queued: Instant, console: &mut Console) {
        wait.end(console);
        slots::wake_waiters(self.root, &mut self.survey, console);
        console.err(&format!("gate: interrupted while waiting for a {} slot", pool.name()));
        let waited_seconds = queued.elapsed().as_secs_f64();
        // A commit's stage writes no journal lines of its own.
        if self.staging.is_none() {
            self.journal.write(&JournalEvent::Abandon { waited_seconds }, self.tag.as_ref(), console);
        }
    }

    /// After a panic from the moment the slot was taken: completes the log as far as it can, the `.err` file and the
    /// notes so far, then releases the slot with the run's end unknown. The job of a started command was terminated
    /// as the panic left its watch.
    fn after_panic(&mut self, hold: Hold, console: &mut Console) {
        // The unwind dropped the command's job, which ended its events, so the consumer ends without a wait on them.
        self.end_streams(None, console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!(
                "gate: could not write to {} after the failure: {error}",
                self.log.path().display()
            ));
        }
        self.release(hold, None, console);
        self.finish_log(console);
    }

    /// Closes the log's writer ([`Run::close_log`]), then appends the notes held since, as the run's last lines.
    fn finish_log(&mut self, console: &mut Console) {
        self.close_log(console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!("gate: cannot write to {}: {error}", self.log.path().display()));
        }
    }

    /// Opens the log's writer, writes the gate's own process line to it first, then attaches the console, which
    /// writes the notes it held and every later one; once a run. A log that cannot be opened is said, and the
    /// command then does not start ([`Run::command`]).
    fn open_log(&mut self, console: &mut Console) {
        if self.writer.is_some() {
            return;
        }
        match LogWriter::open(self.log.path()) {
            Ok(writer) => {
                let root = stamp::root_text(self.gate.pid, gate_parent_pid());
                writer.gate_now(&[&root]);
                console.attach(&writer);
                self.writer = Some(writer);
            }
            Err(error) => console.err(&format!("gate: cannot open the log {}: {error}", self.log.path().display())),
        }
    }

    /// Detaches the console and closes the log's writer, so no handle to the log outlives the run's hold on it; a
    /// write to it that failed is said, held for [`Log::finish`].
    fn close_log(&mut self, console: &mut Console) {
        console.detach();
        if let Some(writer) = self.writer.take()
            && let Some(error) = writer.close()
        {
            console.err(&format!("gate: cannot write to {}: {error}", self.log.path().display()));
        }
    }

    /// Wires the command `suspended` to the log before it runs: the job's events to a consumer that writes them as
    /// process lines, and the command's two pipes to readers that write each line stamped and tagged as its stream's;
    /// what they read is counted in the bytes returned. What was started is kept in [`Run::streams`] even when a later
    /// part fails, so [`Run::end_streams`] ends it.
    fn start_streams(&mut self, job: &mut Job, suspended: &mut Suspended) -> Result<OutputBytes, String> {
        let writer = self.writer.clone().ok_or_else(|| "the log is not open".to_owned())?;
        let (stdout, stderr) = suspended
            .take_output()
            .ok_or_else(|| "the command's output pipes were not made".to_owned())?;
        let (events, received) = mpsc::channel();
        job.remember(Some(events))
            .map_err(|error| format!("cannot remember the processes of the command's job: {error}"))?;
        let consumer =
            spawn_consumer(Arc::clone(&writer), received).map_err(|error| format!("cannot start writing the job's process lines: {error}"))?;
        let streams = self.streams.insert(Streams { forwarders: None, consumer });
        let bytes = OutputBytes::default();
        let sink = Sink::Log {
            writer: &writer,
            bytes: &bytes,
        };
        let forwarders = Forwarders::start(stdout, stderr, Stamping::Tags(Tag::Out, Tag::Err), sink)
            .map_err(|error| format!("cannot start reading the command's output: {error}"))?;
        streams.forwarders = Some(forwarders);
        Ok(bytes)
    }

    /// Ends what writes the command's lines to the log, then seals it: the readers get [`DRAIN`] to reach the end of
    /// their pipes, longer while one is only behind; the job's members still running get [`EVENTS_WAIT`] to end, so
    /// their exit lines are written (`job`, `None` once the job is gone), and those a kill took off the job but which
    /// have not run their end yet are noted and waited for until they end; the consumer is joined. After the seal no
    /// line of the command and no process line reaches the log. Nothing is waited for twice.
    fn end_streams(&mut self, job: Option<&Job>, console: &mut Console) {
        if let Some(Streams { forwarders, consumer }) = self.streams.take() {
            if let Some(forwarders) = forwarders
                && !forwarders.drain(DRAIN).all_ended
            {
                console.note(&format!(
                    "gate: the command's output readers did not finish within {} s; their last lines may be missing",
                    DRAIN.as_secs()
                ));
            }
            if let Some(job) = job {
                job.finish_events(EVENTS_WAIT, |pids| {
                    let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
                    console.note(&format!(
                        "gate: waiting for {} ending process(es) of the command's job: {}",
                        pids.len(),
                        pids.join(", ")
                    ));
                });
            }
            if consumer.join().is_err() {
                console.err("gate: the thread writing the job's process lines failed");
            }
        }
        if let Some(writer) = &self.writer {
            writer.seal();
        }
    }

    /// Deletes the claim, journals the release with how the run `ended` (status and verdict unknown when it did not
    /// end on its own path), filing a run that reached a verdict in the durations store in the same journal hold
    /// ([`Run::write_release`]), and lets the slot go, then wakes the waiters. A critical gate journals the release of every
    /// slot it held first, then lets the machine go ([`Machine::release`]). A gate a parent's slot covers deletes its
    /// covered marker, then lets go the slot it took when that parent ended as its command ran ([`Late`]), as any slot
    /// is let go, its release naming the parent its late `take` named; it took no other slot, and journals no release
    /// when it took none. A gate a light parent lent its slot took no slot and journals no release; it deletes its lend
    /// marker and wakes the waiters.
    fn release(&mut self, hold: Hold, ended: Option<&Ended>, console: &mut Console) {
        if let Some(lend) = self.lend.take() {
            lend.end(self.root, &mut self.survey, console);
        }
        if let Some(mut covered) = self.covered.take() {
            covered.end(console);
        }
        if let Some(LateSlot { taken, took, parent_pid }) = self.late.take() {
            self.routing.parent_pid = parent_pid;
            self.let_go(Some(taken), took.elapsed().as_secs_f64(), ended, console);
        }
        if self.nesting.covering().is_some() || self.lent {
            return;
        }
        let held_seconds = hold.held_seconds();
        let Hold { taken, machine, .. } = hold;
        if let Some(machine) = machine {
            self.write_release(machine.names(), held_seconds, ended, console);
            machine.release(self.root, &mut self.survey, console);
            return;
        }
        self.let_go(taken, held_seconds, ended, console);
    }

    /// Deletes the claim of `taken`, the slot of a pool the run held `held_seconds`, journals the release with how the
    /// run `ended` and lets the slot go, then wakes the waiters; a run that took no slot journals a release of none.
    fn let_go(&mut self, taken: Option<Taken>, held_seconds: f64, ended: Option<&Ended>, console: &mut Console) {
        let slots = match &taken {
            Some(taken) => {
                slots::delete_claim(&taken.held, console);
                vec![taken.held.name().to_owned()]
            }
            None => Vec::new(),
        };
        self.write_release(slots, held_seconds, ended, console);
        if let Some(taken) = taken {
            drop(taken);
            slots::wake_waiters(self.root, &mut self.survey, console);
        }
    }

    /// Starts the command in the gate's job and sees it to its end under `figures`; a `--desktop hidden` run's on a
    /// hidden desktop of its own, or not at all when that cannot be made, never on this gate's desktop. The gate keeps
    /// the desktop until the command's run is over, so a process the command starts late still finds it.
    fn command(&mut self, plan: Plan, figures: Figures, console: &mut Console) -> Ended {
        let Plan { word, resolved, launch, .. } = plan;
        let launch = match launch {
            Ok(launch) => launch,
            Err(message) => return self.not_started(&word, resolved.as_deref(), &message, console),
        };
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return self.interrupted_before_start(console);
        }
        let hidden = self.request.desktop_hidden;
        let desktop = match hidden.then(|| hidden_desktop(&self.request.test_seams)).transpose() {
            Ok(desktop) => desktop,
            Err(error) => return self.gate_failed(&format!("cannot create the hidden desktop: {error}"), None, console),
        };
        let name = self.root.root.object_name(KernelObject::Job { gate_pid: self.gate.pid });
        let job = match command_job(&name, hidden, self.request.test_seams.job_breakaway) {
            Ok(job) => job,
            Err(error) => return self.gate_failed(&format!("cannot create the job {name}: {error}"), None, console),
        };
        // Written before the command starts, so the file its variable names is there from its first instruction, and
        // removed once its watch is over, however the run ended.
        let path = watch::ceiling_reading_path(self.log.path());
        let reading = CeilingReading::written(path, figures.ceiling, |line| console.err(line));
        let on = (&launch, desktop.as_ref());
        let ended = self.launched((word.as_str(), resolved.as_deref()), on, job, (figures, &reading), console);
        reading.end(|line| console.err(line));
        ended
    }

    /// Starts the command whose first word is `word`, found as `resolved`, by `launch` in `job`, on the hidden desktop
    /// `desktop` when there is one, and sees it to its end under `figures`, its ceiling reading `reading` rewritten at
    /// each sample.
    fn launched(
        &mut self,
        (word, resolved): (&str, Option<&str>),
        (launch, desktop): (&Launch, Option<&HiddenDesktop>),
        mut job: Job,
        (figures, reading): (Figures, &CeilingReading),
        console: &mut Console,
    ) -> Ended {
        let start = Start::now();
        let mut suspended = match suspended(launch, desktop, console) {
            Ok(suspended) => suspended,
            Err(LaunchError::CreateProcess { message, .. }) => return self.not_started(word, resolved, &message, console),
            Err(error) => return self.gate_failed(&error.to_string(), None, console),
        };
        // The job remembers every process put in it from the command on, so a kill still reaches what one that has
        // ended started outside it, and tells each one's coming and going to the log.
        let bytes = match self.start_streams(&mut job, &mut suspended) {
            Ok(bytes) => bytes,
            Err(problem) => {
                drop(suspended);
                self.end_streams(Some(&job), console);
                return self.gate_failed(&problem, None, console);
            }
        };
        match suspended.assign_and_resume(&job) {
            Ok(running) => self.watched(&job, &running, &start, &bytes, (figures, reading), console),
            Err(error) => {
                self.end_streams(Some(&job), console);
                self.gate_failed(&error.to_string(), None, console)
            }
        }
    }

    /// Says that a Ctrl+C came before the command started, which then never starts, and completes the log; the status
    /// is `STATUS_CONTROL_C_EXIT`, with no verdict.
    fn interrupted_before_start(&mut self, console: &mut Console) -> Ended {
        console.err("gate: interrupted before the command started");
        self.log_owed_end_load(None, console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!("gate: could not write to {}: {error}", self.log.path().display()));
        }
        Ended {
            status: i64::from(CONTROL_C_EXIT.cast_signed()),
            facts: None,
        }
    }

    /// Watches the started command to its exit, a kill or a Ctrl+C, then reaches the verdict. Should the gate fail
    /// or panic first, the job is terminated, so the command does not outlive the run. The command runs under `figures`,
    /// its ceiling reading `reading` rewritten at each sample.
    fn watched(
        &mut self,
        job: &Job,
        running: &Running,
        start: &Start,
        output: &OutputBytes,
        (figures, reading): (Figures, &CeilingReading),
        console: &mut Console,
    ) -> Ended {
        // A copy of the run's own reference, so the stopper holds no borrow of the run while it is watched.
        let root = self.root;
        let recorded = RefCell::new(Recorded::default());
        let started = Started {
            job,
            running,
            recorded: Some(&recorded),
            output,
            figures,
        };
        let mut stopper = Stopper {
            ends: Ender {
                reach: Reach { job, root: &root.root },
                running,
            },
            recorded: &recorded,
            armed: true,
        };
        let ended = match self.watch(started, (&recorded, reading), start, console) {
            Ok((watched, timing)) => self.after_watch(watched, timing, started, console),
            Err(problem) => self.gate_failed(&problem, Some(started), console),
        };
        stopper.armed = false;
        ended
    }

    /// Watches the command until it exits, is killed or the console is interrupted; how it ended and how long it ran,
    /// with the cores it kept busy, else the gate's problem. The watch's samples write what they find outside the job to
    /// `recorded`. A heavy or light run a parent's slot covers watches that parent too, and takes a slot of its own kind
    /// into [`Run::late`] when the parent ends first ([`Late`]), its covered marker in hand. Each sample rewrites the
    /// ceiling reading `reading`.
    fn watch(
        &mut self,
        started: Started<'_>,
        (recorded, reading): (&RefCell<Recorded>, &CeilingReading),
        start: &Start,
        console: &mut Console,
    ) -> Result<(Watched, Timing), String> {
        let (nesting, host, arrived) = (self.nesting, self.host, self.arrived);
        let Figures { ceiling, usual } = started.figures;
        let covering = nesting.covering();
        let (taker, held, covered) = self.late_taker(covering.map(|parent| parent.pid), ceiling);
        let (root, gate, request) = (taker.root, taker.gate, taker.request);
        let late = match (covering, Takes::of(request.slot), covered) {
            (Some(parent), Takes::Pool(pool), Some(covered)) => {
                let of = LateOf {
                    parent: parent.clone(),
                    pool,
                    processors: host.processors,
                    arrived,
                    taker,
                    held,
                    covered,
                };
                Late::watch(of, console)
            }
            _ => None,
        };
        let watching = Watching {
            job: started.job,
            running: started.running,
            output: started.output.clone(),
            ceiling,
            usual,
            interrupt: host.interrupt,
            runs_as: nesting.runs_as(request.slot),
            root,
            gate,
            hands_on: covering,
            recorded,
            late,
            reading,
        };
        let mut watcher =
            Watcher::begin(request, watching, start, host.processors).map_err(|error| format!("cannot begin to watch the command: {error}"))?;
        let watched = watcher.until_end(console).map_err(|error| format!("cannot watch the command: {error}"))?;
        let timing = Timing {
            wall: start.started.elapsed(),
            adjusted: watcher.adjusted_seconds(),
            paused: watcher.paused_time(),
            cores: watcher.cores(),
            nested_took_slot: false,
        };
        let trace = watcher.trace();
        drop(watcher);
        self.trace = trace;
        Ok((watched, timing))
    }

    /// Ends the run as the watch ended it: a command that exited has what it left in its job ended but the gates there
    /// ([`end_leftovers`]), then its verdict, so a leftover's last output is in the log the verdict scans and a failure
    /// to end one is said before the verdict line; one killed as stalled, timed out or past the backstop has its
    /// diagnostics written to the log, its kill line said, its job terminated, a stalled one's stall capture written
    /// beside the log and said ([`stall_capture::save`]), the pointer to the diagnostics said, and the verdict of status
    /// 124; an interrupted one is given 5 s to end before its job is stopped, and has the verdict of its own status,
    /// neither scanned for markers. A gate failure after a command's own exit ends its job, not what it left
    /// running outside it.
    fn after_watch(&mut self, watched: Watched, timing: Timing, started: Started<'_>, console: &mut Console) -> Ended {
        let started = Started {
            recorded: records_after(&watched, started.recorded),
            ..started
        };
        let Started { job, running, recorded, .. } = started;
        match watched {
            Watched::Exited(code) => {
                end_leftovers(job, &self.root.root, &[], console);
                let exited = i64::from(code.cast_signed());
                self.ended(&Outcome { exited, timing, kill: None }, false, &[], started, console)
            }
            Watched::Killed {
                line,
                hint,
                processes,
                diagnostics,
                capture,
            } => {
                console.note_block(&diagnostics);
                console.err(&line);
                if let Some(hint) = hint {
                    console.err(hint);
                }
                kill(&self.ender(job, running), recorded, processes, console);
                if let Some(capture) = capture {
                    stall_capture::save(capture, self.log.path(), console);
                }
                console.err(&format!("gate: diagnostics written to {}", self.log.path().display()));
                let exited = i64::from(STOPPED);
                self.ended(
                    &Outcome {
                        exited,
                        timing,
                        kill: Some(&line),
                    },
                    true,
                    &diagnostics,
                    started,
                    console,
                )
            }
            Watched::Interrupted => {
                let exited = interrupted(&self.ender(job, running), recorded, console);
                self.ended(&Outcome { exited, timing, kill: None }, true, &[], started, console)
            }
        }
    }

    /// Reaches the verdict of `outcome`, its markers not scanned when `unscanned`, and the facts its release carries.
    /// `diagnostics` is the block a kill wrote to the log, whose lines the verdict's tail leaves out.
    fn ended(&mut self, outcome: &Outcome<'_>, unscanned: bool, diagnostics: &[String], started: Started<'_>, console: &mut Console) -> Ended {
        self.end_streams(Some(started.job), console);
        self.log_load(When::End, Some(started.job), console);
        let exited = self.check_commit(outcome.exited, console);
        let timing = self.without_nested_cores(outcome.timing, console);
        let passing = Passing {
            pass: Pass::Here(timing),
            ceiling: started.figures.ceiling,
            stale: &[],
        };
        match self.verdict(exited, Some(passing), unscanned, diagnostics, console) {
            Ok(status) => Ended {
                status,
                facts: Some(run_facts(timing, Verdict::of(outcome.kill, exited, status))),
            },
            Err(problem) => self.gate_failed(&problem, Some(started), console),
        }
    }

    /// `timing` with its cores dropped when a gate under this run took a slot of its own during it, whose CPU the job
    /// counted as this run's ([`journal::nested_took_slot`]), or when the journal that tells cannot be read, which is
    /// noted in the log. A run whose cores are unknown reads nothing.
    fn without_nested_cores(&self, mut timing: Timing, console: &mut Console) -> Timing {
        if timing.cores.is_none() {
            return timing;
        }
        match journal::nested_took_slot(&self.root.path, self.gate.pid, self.gate.start) {
            Ok(false) => {}
            Ok(true) => {
                timing.nested_took_slot = true;
                timing.cores = None;
            }
            Err(error) => {
                console.note(&format!(
                    "gate: cannot tell whether a gate under this one took a slot of its own: {error}; its cores are unknown"
                ));
                timing.cores = None;
            }
        }
        timing
    }

    /// Says the start failure of `word`, found as `resolved`, with the system's `message`, and ends with status 127.
    fn not_started(&mut self, word: &str, resolved: Option<&str>, message: &str, console: &mut Console) -> Ended {
        let line = match resolved.filter(|resolved| *resolved != word) {
            Some(resolved) => format!("gate: could not start {word} ({resolved}): {message}"),
            None => format!("gate: could not start {word}: {message}"),
        };
        console.err(&line);
        self.log_owed_end_load(None, console);
        match self.verdict(NOT_STARTED, None, false, &[], console) {
            Ok(status) => Ended { status, facts: None },
            Err(problem) => self.gate_failed(&problem, None, console),
        }
    }

    /// Completes the log with the notes so far, and says the marker lines of a failure, the log's tail and the verdict
    /// line; the gate's status. `exited` is the command's status, and `passing` how long it ran and under what ceiling
    /// for the passed line, `None` when it never started; a run the gate ended itself is `unscanned`, its markers not
    /// read. `diagnostics` is the block a kill wrote to the log: the log keeps it, and the tail leaves exactly its lines
    /// out. A routed run's tail is not said: its command's output was already shown live, as the box sent it, so saying
    /// the last lines again would repeat them.
    fn verdict(
        &mut self,
        exited: i64,
        passing: Option<Passing<'_>>,
        unscanned: bool,
        diagnostics: &[String],
        console: &mut Console,
    ) -> Result<i64, String> {
        let shown = self.log.path().display().to_string();
        self.log
            .finish(console)
            .map_err(|error| format!("cannot complete the log {shown}: {error}"))?;
        let (found, tail) = self
            .read_back(unscanned, diagnostics)
            .map_err(|error| format!("cannot read the log {shown}: {error}"))?;
        let mut status = exited;
        if status == 0 && !found.is_empty() {
            console.err(&format!("gate: command exited 0 but its log reports a failure -> {shown}"));
            status = LOG_FAILURE;
        }
        if status != 0 {
            for (number, line) in &found {
                console.out(&format!("{number}:{line}"));
            }
        }
        let routed = matches!(passing, Some(Passing { pass: Pass::On(..), .. }));
        if !routed {
            for line in &tail {
                console.out(line);
            }
        }
        let closing = match passing {
            Some(passed) if status == 0 => self.passed_lines(passed, &shown),
            _ => vec![Said::Err(format!("gate: FAILED (status {status}). Full output: {shown}"))],
        };
        // A routed build whose restore here is still to run, and a failed routed run whose hint is still to be checked,
        // keep their verdict line for after it ([`Run::restore_and_close`]).
        if self.restore_after.is_some() || self.hint_after.is_some() {
            self.closing = closing;
        } else {
            say(closing, console);
        }
        Ok(status)
    }

    /// What a passed run says: the lines naming the folders it left stale when it has any, the cores hint, the route
    /// line, and the passed line.
    fn passed_lines(&self, passing: Passing<'_>, shown: &str) -> Vec<Said> {
        let Passing { pass, ceiling, stale } = passing;
        let mut lines: Vec<Said> = stale.iter().map(|line| Said::Err(line.clone())).collect();
        lines.extend(self.cores_hint(pass).map(Said::NoteOut));
        lines.push(Said::NoteOut(passed_line(pass, ceiling, shown)));
        lines
    }

    /// The cores line of a passed run that ran as `pass` says, when its slot did not fit ([`cores_hint_for`]).
    fn cores_hint(&self, pass: Pass<'_>) -> Option<String> {
        cores_hint_for(Judged {
            passed: true,
            own_slot: takes_own_slot(self.nesting, self.lent),
            slot: self.request.slot,
            commit: self.gate.commit(),
            timing: match pass {
                Pass::Here(timing) => Some(timing),
                Pass::On(..) => None,
            },
        })
    }

    /// The log's first marker lines, none when the run turned the scan off or is `unscanned`, and its tail: the last
    /// [`RunRequest::tail`] lines of the log with the block `diagnostics` a kill wrote dropped by position, so the
    /// command's own output and the kill's lines fill the tail whatever the block's size.
    fn read_back(&self, unscanned: bool, diagnostics: &[String]) -> io::Result<(Vec<Marker>, Vec<String>)> {
        let found = if self.request.no_markers || unscanned {
            Vec::new()
        } else {
            self.log.markers()?
        };
        let dropped = diagnostics.len() + self.load_blocks.iter().map(Vec::len).sum::<usize>();
        let wanted = self.request.tail.saturating_add(u64::try_from(dropped).unwrap_or(u64::MAX));
        let mut lines = self.log.tail(wanted)?;
        for block in &self.load_blocks {
            if let Some(at) = last_run(&lines, block) {
                lines.drain(at..at + block.len());
            }
        }
        Ok((found, tail_without_block(lines, diagnostics, self.request.tail)))
    }

    /// What a kill of the command in `job` reaches: the job, and the state root that names a gate's job.
    fn reach<'s>(&'s self, job: &'s Job) -> Reach<'s> {
        Reach { job, root: &self.root.root }
    }

    /// What ends the command `running` in `job`: the job with what its kill reaches outside it, and the command.
    fn ender<'s>(&'s self, job: &'s Job, running: &'s Running) -> Ender<'s> {
        Ender {
            reach: self.reach(job),
            running,
        }
    }

    /// Says the gate's own failure, terminates the job of a command that started, and completes the log; status 1.
    fn gate_failed(&mut self, problem: &str, started: Option<Started<'_>>, console: &mut Console) -> Ended {
        console.err(&format!("gate: the gate failed while running the command: {problem}"));
        let job = started.as_ref().map(|started| started.job);
        if let Some(Started { job, running, recorded, .. }) = started {
            stop(&self.ender(job, running), recorded, console);
            self.end_streams(Some(job), console);
        }
        self.log_owed_end_load(job, console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!(
                "gate: could not write to {} after the failure: {error}",
                self.log.path().display()
            ));
        }
        Ended {
            status: GATE_FAILED,
            facts: None,
        }
    }
}

/// Terminates the job, and ends the processes that left it, when dropped armed: on a return or a panic the run did not
/// plan for after the command started.
struct Stopper<'a, E: Ends> {
    /// The job and what its stop reaches outside it.
    ends: E,
    /// The processes outside the job the watch recorded, which the stop ends too.
    recorded: &'a RefCell<Recorded>,
    armed: bool,
}

impl<E: Ends> Drop for Stopper<'_, E> {
    fn drop(&mut self) {
        if self.armed {
            // The run is already leaving on a failure, with nowhere left to report a failed terminate to.
            let _ = self.ends.terminate(STOPPED, STOP_WAIT, earlier(Some(self.recorded)));
        }
    }
}

/// What the ends of a run stop: the command's job with the processes that left it, and the command itself.
trait Ends {
    /// What `earlier` found with what a look now finds outside the job ([`Reach::look`]).
    fn look(&self, earlier: Found) -> Found;
    /// Terminates the job with `status` and ends the processes outside it, `earlier`'s with those a look finds now
    /// ([`Reach::terminate`]).
    fn terminate(&self, status: u32, wait: Duration, earlier: Found) -> io::Result<Reached>;
    /// Waits at most `timeout` for the command; its exit code once it has exited, `None` while it still runs.
    fn wait(&self, timeout: Duration) -> io::Result<Option<u32>>;
}

/// The command's job, what its stop reaches outside it, and the command's process.
struct Ender<'a> {
    reach: Reach<'a>,
    running: &'a Running,
}

impl Ends for Ender<'_> {
    fn look(&self, earlier: Found) -> Found {
        self.reach.look(earlier)
    }

    fn terminate(&self, status: u32, wait: Duration, earlier: Found) -> io::Result<Reached> {
        self.reach.terminate(status, wait, earlier)
    }

    fn wait(&self, timeout: Duration) -> io::Result<Option<u32>> {
        self.running.wait(timeout)
    }
}

/// The command's started job and process, the processes outside the job its watch records, which every end of the run
/// but the command's own exit ends: `None` once the command has exited; and the figures it runs under.
#[derive(Clone, Copy)]
struct Started<'a> {
    job: &'a Job,
    running: &'a Running,
    recorded: Option<&'a RefCell<Recorded>>,
    /// The bytes the command's readers have read, which the watch's stall counts.
    output: &'a OutputBytes,
    figures: Figures,
}

/// The processes outside the job the watch `recorded` that an end of the run after `watched` reaches: none after the
/// command's own exit, which leaves what it left running outside its job.
fn records_after<'a>(watched: &Watched, recorded: Option<&'a RefCell<Recorded>>) -> Option<&'a RefCell<Recorded>> {
    match watched {
        Watched::Exited(_) => None,
        Watched::Killed { .. } | Watched::Interrupted => recorded,
    }
}

/// What the watch `recorded` outside the job, as a kill's earlier look: its processes, parents first; nothing when
/// there is no record. A record the watch is still writing, which no end of the run reads while a sample runs, is
/// nothing, so the stop on a panic never panics itself.
fn earlier(recorded: Option<&RefCell<Recorded>>) -> Found {
    recorded
        .and_then(|recorded| recorded.try_borrow().ok())
        .map_or_else(Found::default, |recorded| Found::recorded(&recorded))
}

/// Terminates the job `ends` names after a failure of the gate's own, ends the processes that left it, those the watch
/// `recorded` with them, and gives the command a moment to end.
fn stop(ends: &impl Ends, recorded: Option<&RefCell<Recorded>>, console: &mut Console) {
    match ends.terminate(STOPPED, STOP_WAIT, earlier(recorded)) {
        Ok(reached) => say_problems(&reached, console),
        Err(error) => {
            console.err(&format!("gate: and could not terminate the command's job: {error}"));
            return;
        }
    }
    await_stopped(ends, console);
}

/// Terminates the job `ends` names of a killed command, which held `processes` processes, ends the processes that left
/// it, those the watch `recorded` with them, and gives the command a moment to end.
fn kill(ends: &impl Ends, recorded: Option<&RefCell<Recorded>>, processes: u32, console: &mut Console) {
    match ends.terminate(STOPPED, STOP_WAIT, earlier(recorded)) {
        Ok(reached) => {
            console.err(&escaped::terminated_line(processes, &reached.ended));
            say_problems(&reached, console);
        }
        Err(error) => {
            console.err(&format!("gate: could not terminate the command's job: {error}"));
            return;
        }
    }
    await_stopped(ends, console);
}

/// Looks for the processes that left the command's job as soon as the interrupt arrives, while the in-job process that
/// started them may still run, then waits up to [`STOP_WAIT`] for the command, which had the Ctrl+C too, to end on its
/// own; its own status, with whatever it left in its job terminated and the processes that left it ended: those that
/// first look found and those a second look at the terminate finds. One still running then has its job terminated and
/// those processes ended the same way, and the status is `STATUS_CONTROL_C_EXIT`. The processes the watch `recorded`
/// outside the job are ended with those the first look found.
fn interrupted(ends: &impl Ends, recorded: Option<&RefCell<Recorded>>, console: &mut Console) -> i64 {
    console.err("gate: interrupted; stopping the command");
    let early = ends.look(earlier(recorded));
    match ends.wait(STOP_WAIT) {
        Ok(Some(code)) => {
            // What the command left running in its job, or outside it, does not outlive the gate after a Ctrl+C.
            match ends.terminate(CONTROL_C_EXIT, STOP_WAIT, early) {
                Ok(reached) => say_problems(&reached, console),
                Err(error) => console.err(&format!("gate: could not terminate the command's job: {error}")),
            }
            return i64::from(code.cast_signed());
        }
        Ok(None) => console.err("gate: the command was still running 5 s after the interrupt; terminating its job"),
        Err(error) => console.err(&format!(
            "gate: cannot wait for the command after the interrupt: {error}; terminating its job"
        )),
    }
    match ends.terminate(CONTROL_C_EXIT, STOP_WAIT, early) {
        Ok(reached) => {
            say_problems(&reached, console);
            await_stopped(ends, console);
        }
        Err(error) => console.err(&format!("gate: could not terminate the command's job: {error}")),
    }
    i64::from(CONTROL_C_EXIT.cast_signed())
}

/// Ends what a command that exited left in its `job`, before its verdict is reached: every process in it but the gates
/// it holds, with the processes each one started and those in its job under `root`, since each such gate ends what its
/// own command leaves when that command exits; but the console hosts, which end with their last client; and but the
/// processes of `keep`, which the caller ends itself. It goes over the job in passes ([`in_passes`], [`end_pass`]), so
/// what a leftover starts while one pass ends it is ended by the next. A run that left nothing says nothing; a
/// failure, or processes left after the last pass, is said once, on stderr and in the log, and the run's status stands.
pub(crate) fn end_leftovers(job: &Job, root: &StateRoot, keep: &[u32], console: &mut Console) {
    if let Some(problem) = in_passes(|ending| end_pass(job, root, keep, ending)) {
        console.err(&format!("gate: cannot end the run's job: {problem}"));
    }
}

/// What one pass over the run's job found: how many of its processes it would end, and ended when it was let, and what
/// it could not open, judge or end.
struct EndPass {
    left: usize,
    problems: Vec<String>,
}

/// Runs `pass` over the run's job, ending what it finds (`pass(true)`), until a pass finds nothing left to end, at most
/// [`END_PASSES`] times; one more pass then only counts (`pass(false)`). What to say: why a pass could not run; when
/// the passes left processes, how many, with the first problem of the last pass that ended processes or, after it, of
/// the counting pass, so a terminate refused up to the cap is said; else the first problem of the pass that found
/// nothing left, or `None` when it met none. A problem of an earlier pass is not said once a pass finds nothing left,
/// since the process it was about had gone by then, or was met again.
fn in_passes(mut pass: impl FnMut(bool) -> Result<EndPass, String>) -> Option<String> {
    let mut ending_problems = Vec::new();
    for _ in 0..END_PASSES {
        let found = match pass(true) {
            Ok(found) => found,
            Err(problem) => return Some(problem),
        };
        if found.left == 0 {
            return found.problems.into_iter().next();
        }
        ending_problems = found.problems;
    }
    let counted = match pass(false) {
        Ok(counted) => counted,
        Err(problem) => return Some(problem),
    };
    if counted.left == 0 {
        return counted.problems.into_iter().next();
    }
    let count = format!("{} of its processes still ran after {END_PASSES} passes", counted.left);
    Some(match ending_problems.into_iter().chain(counted.problems).next() {
        Some(first) => format!("{count}; first: {first}"),
        None => count,
    })
}

/// One pass of the run's end over `job`, ending what it finds when `ending`: the job's processes are listed, then the
/// machine's in a snapshot, the gates among them spared with what runs under them and the console hosts
/// ([`spared_gates`]), and the processes of `keep`, and every other one ended that its own handle shows in the job still
/// and still running ([`opened_members`]), a member whose own handle shows it ended not counted, and with the start and
/// the parent the snapshot lists for its pid ([`by_start`]), so a pid freed and taken by a new process since the
/// snapshot, a spared gate's command's child included, is passed over, and left to the next pass to look at again. The
/// processes ended are given [`TERMINATE_CHECK`] together to leave the job before the next pass lists it
/// ([`end_and_wait`]).
///
/// # Errors
///
/// The job's processes or the process snapshot cannot be read: nothing is ended.
fn end_pass(job: &Job, root: &StateRoot, keep: &[u32], ending: bool) -> Result<EndPass, String> {
    let members = job.process_ids().map_err(|error| failure("QueryInformationJobObject", &error))?;
    let mut problems = Vec::new();
    if members.is_empty() {
        return Ok(EndPass { left: 0, problems });
    }
    let tree = ProcessTree::new(Win32ProcessTable.snapshot_without_command_lines());
    let mut spared = spared_gates(&members, &tree, |gate| gate_job(root, gate), &mut problems)?;
    spared.extend(keep);
    let opened = opened_members(job, members.into_iter().filter(|pid| !spared.contains(pid)), &mut problems);
    let found = by_start(started(opened, &mut problems), &tree);
    let left = found.left();
    if ending {
        end_and_wait(&found.ended, &mut problems);
    }
    Ok(EndPass { left, problems })
}

/// Each of `members` that its own handle shows in `job` still, opened to be ended ([`opened_member`]); what cannot be
/// opened or judged is added to `problems`.
fn opened_members(job: &Job, members: impl Iterator<Item = u32>, problems: &mut Vec<String>) -> Vec<(u32, StoppableProcess)> {
    let mut opened = Vec::new();
    for pid in members {
        match opened_member(job, pid) {
            Ok(Some(process)) => opened.push((pid, process)),
            Ok(None) => {}
            Err(problem) => problems.push(problem),
        }
    }
    opened
}

/// A member's start and the id of the process that started it, as its own handle reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Origin {
    start: Timestamp,
    parent: u32,
}

/// Each of `opened` with its [`Origin`]; one whose start or parent cannot be read is left out, the failure added to
/// `problems`.
fn started(opened: Vec<(u32, StoppableProcess)>, problems: &mut Vec<String>) -> Vec<((u32, StoppableProcess), Origin)> {
    let mut started = Vec::new();
    for (pid, process) in opened {
        let start = match process.created() {
            Ok(start) => start,
            Err(error) => {
                problems.push(failure(&format!("GetProcessTimes({pid})"), &error));
                continue;
            }
        };
        match process.parent_pid() {
            Ok(parent) => started.push(((pid, process), Origin { start, parent })),
            Err(error) => problems.push(failure(&format!("reading the parent of {pid}"), &error)),
        }
    }
    started
}

/// What a pass found among the members it opened: those it ends, and how many it passed over as not the process the
/// snapshot listed under their pid.
struct ByStart<T> {
    ended: Vec<T>,
    passed_over: usize,
}

impl<T> ByStart<T> {
    /// How many members the pass leaves for the next one to look at: those it ends, which may not have left the job by
    /// then, and those it passed over, which the next pass's snapshot lists.
    fn left(&self) -> usize {
        self.ended.len() + self.passed_over
    }
}

/// The members of `started`, each a pid with its [`Origin`] as its own handle reads it, that a pass ends: every one the
/// snapshot `tree` lists under its pid with that same start and parent, as [`crate::stopping::judged`] compares them.
/// The others are passed over and counted: a pid the snapshot lacks, or lists with another start or parent, has been
/// taken by a process that started since the snapshot, or since the snapshot read the name and parent of the one
/// before it there, and one whose start the snapshot could not read cannot be judged.
fn by_start<T>(started: Vec<((u32, T), Origin)>, tree: &ProcessTree) -> ByStart<(u32, T)> {
    let listed = |pid: u32| {
        tree.get(pid).and_then(|process| {
            Some(Origin {
                start: process.created?,
                parent: process.parent_pid,
            })
        })
    };
    let (ended, passed_over): (Vec<_>, Vec<_>) = started.into_iter().partition(|((pid, _), origin)| listed(*pid) == Some(*origin));
    ByStart {
        ended: ended.into_iter().map(|(member, _)| member).collect(),
        passed_over: passed_over.len(),
    }
}

/// How long a process whose termination failed is given to end before the failure counts.
const TERMINATE_CHECK: Duration = Duration::from_secs(1);

/// Terminates every one of `doomed`, then gives them [`TERMINATE_CHECK`] together, from the first wait, to leave the
/// job before the next pass lists it, each wait taking what is left of that time ([`escaped::wait_left`]). A process
/// that was ending already counts as terminated; one that refused the terminate is added to `problems` only when its
/// wait has not seen it end.
fn end_and_wait(doomed: &[(u32, impl Endable)], problems: &mut Vec<String>) {
    let refusals: Vec<Option<io::Error>> = doomed.iter().map(|(_, process)| process.terminate(STOPPED).err()).collect();
    let mut deadline = None;
    for ((pid, process), refused) in doomed.iter().zip(refusals) {
        let (end, left) = escaped::wait_left(deadline, TERMINATE_CHECK, Instant::now());
        deadline = Some(end);
        // A failed wait leaves a terminated process to the next pass, which lists it again while it is in the job.
        let ended = matches!(process.wait(left), Ok(true));
        if let Some(error) = refused
            && !ended
        {
            problems.push(failure(&format!("TerminateProcess({pid})"), &error));
        }
    }
}

/// A process the run's end ends: terminated, then waited for.
trait Endable {
    /// Terminates it with `status`.
    fn terminate(&self, status: u32) -> io::Result<()>;
    /// Waits up to `timeout` for it to end; whether it has.
    fn wait(&self, timeout: Duration) -> io::Result<bool>;
}

impl Endable for StoppableProcess {
    fn terminate(&self, status: u32) -> io::Result<()> {
        // A process found ending already counts as terminated.
        StoppableProcess::terminate(self, status).map(|_| ())
    }

    fn wait(&self, timeout: Duration) -> io::Result<bool> {
        StoppableProcess::wait(self, timeout)
    }
}

/// The processes in the job of the gate `gate`, those in the jobs nested inside it included, looked for under `root`,
/// then under the default root ([`job_under_roots`]); `None` when no job has its name, as for a gate whose command has
/// not started.
fn gate_job(root: &StateRoot, gate: u32) -> io::Result<Option<Vec<u32>>> {
    job_under_roots(root, gate, |name| {
        OpenedJob::open_to_list(name).and_then(|opened| opened.map(|opened| opened.process_ids()).transpose())
    })
}

/// What `list` gives for the name of the job of the gate `gate` under `root`, or, when no job has that name and `root`
/// is not the default root, for its name under the default root, where a gate given no `--state-dir` or
/// `GATE_STATE_DIR` names its job. A failure under `root` is returned as it is, and the default root is not looked at.
fn job_under_roots(root: &StateRoot, gate: u32, list: impl Fn(&str) -> io::Result<Option<Vec<u32>>>) -> io::Result<Option<Vec<u32>>> {
    let job = KernelObject::Job { gate_pid: gate };
    let own = list(&root.object_name(job))?;
    if own.is_some() || root.is_default() {
        return Ok(own);
    }
    // A root judged against itself is the default root, whose object names no root path enters.
    let default = StateRoot::new(root.normalized(), Some(root.normalized()));
    list(&default.object_name(job))
}

/// The processes among `members` that a run's end leaves running: each one the snapshot `tree` names as a gate, the
/// processes above it in the job up to the first that is not a member, which launched it and wait on it, the processes
/// under it, and those in its job, as `gate_job` lists them; and each one it names as a console host
/// ([`is_console_host`]), which ends by itself with its console's last client, and whose end would take the console
/// from a spared gate still on it. A gate whose job cannot be listed is spared with what the snapshot shows under it,
/// and the failure added to `problems`.
///
/// # Errors
///
/// A snapshot that listed no process, which says nothing of which members are gates.
fn spared_gates(
    members: &[u32],
    tree: &ProcessTree,
    gate_job: impl Fn(u32) -> io::Result<Option<Vec<u32>>>,
    problems: &mut Vec<String>,
) -> Result<HashSet<u32>, String> {
    if tree.iter().next().is_none() {
        return Err(escaped::EMPTY_SNAPSHOT.to_owned());
    }
    let children = tree.children();
    let image = |pid: u32| tree.get(pid).map(|process| process.name.as_str());
    let mut spared: HashSet<u32> = members.iter().copied().filter(|&pid| image(pid).is_some_and(is_console_host)).collect();
    let gates = members.iter().filter(|&&pid| image(pid).is_some_and(escaped::is_gate));
    for &gate in gates {
        spared.insert(gate);
        let launchers = tree.ancestors(gate).take_while(|process| members.contains(&process.pid));
        spared.extend(launchers.map(|process| process.pid));
        spared.extend(children.descendants(gate).iter().map(|process| process.pid));
        match gate_job(gate) {
            Ok(inside) => spared.extend(inside.into_iter().flatten()),
            Err(error) => problems.push(failure(&format!("listing the job of gate {gate}"), &error)),
        }
    }
    Ok(spared)
}

/// Whether `image` is a console host's, `conhost.exe`, compared as a gate's image is ([`escaped::is_image`]).
fn is_console_host(image: &str) -> bool {
    escaped::is_image(image, CONSOLE_HOST_IMAGE)
}

/// The process `pid`, opened to be ended, when its own handle shows it in `job` and still running; `None` when no
/// process has that pid now, the one that has it is outside the job, or its own handle shows it ended, as the job's list
/// names a process for a while after it ended; the failure, when it cannot be opened or judged.
fn opened_member(job: &Job, pid: u32) -> Result<Option<StoppableProcess>, String> {
    let process = match StoppableProcess::open(pid) {
        Ok(Some(process)) => process,
        Ok(None) => return Ok(None),
        Err(error) => return Err(failure(&format!("OpenProcess({pid})"), &error)),
    };
    match process.in_job(job) {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(error) => return Err(failure(&format!("IsProcessInJob({pid})"), &error)),
    }
    // The job's list still names a member for a while after its handle is signalled; one that has ended is not left.
    match process.wait(Duration::ZERO) {
        Ok(true) => Ok(None),
        Ok(false) => Ok(Some(process)),
        Err(error) => Err(failure(&format!("WaitForSingleObject({pid})"), &error)),
    }
}

/// Says each problem ending the processes that left the job.
fn say_problems(reached: &Reached, console: &mut Console) {
    for problem in &reached.problems {
        console.err(problem);
    }
}

/// Waits up to [`STOP_WAIT`] for the command `ends` names, whose job was terminated; its exit code, or `None`, said,
/// when it did not end or could not be waited for.
fn await_stopped(ends: &impl Ends, console: &mut Console) -> Option<u32> {
    match ends.wait(STOP_WAIT) {
        Ok(Some(code)) => Some(code),
        Ok(None) => {
            console.err("gate: the command was still running 5 s after its job was terminated");
            None
        }
        Err(error) => {
            console.err(&format!("gate: cannot wait for the command after terminating its job: {error}"));
            None
        }
    }
}

/// The tail of `lines` for a kill that wrote `block`: the last contiguous run equal to `block` is dropped by position,
/// and the last `count` lines of what is left are the tail. Nothing is dropped by content, so a command line equal to a
/// block line is still shown.
fn tail_without_block(mut lines: Vec<String>, block: &[String], count: u64) -> Vec<String> {
    if let Some(at) = last_run(&lines, block) {
        lines.drain(at..at + block.len());
    }
    let wanted = usize::try_from(count).unwrap_or(usize::MAX);
    let extra = lines.len().saturating_sub(wanted);
    lines.drain(..extra);
    lines
}

/// The index the last run of `lines` equal to `block` starts at, or `None` when `block` occurs nowhere.
fn last_run(lines: &[String], block: &[String]) -> Option<usize> {
    (0..=lines.len().checked_sub(block.len())?)
        .rev()
        .find(|&at| &lines[at..at + block.len()] == block)
}

/// The passed line of a run that ran as `pass`, its ceiling as `ceiling` whole seconds and its log shown as `shown`.
///
/// A run here whose clock has reached its ceiling says so, naming the ceiling it ran past: the load-adjusted clock the
/// ceiling kill is enforced on, or the wall time the watch falls back to once the sampler has failed. The comparison is
/// the kill's own, so the line says it ran past exactly when the kill would have fired. A run on a builder says the
/// same of the clock the builder counted, then its parts.
fn passed_line(pass: Pass<'_>, ceiling: u64, shown: &str) -> String {
    match pass {
        Pass::Here(timing) => format!(
            "gate: passed in {} s ({}). Full output: {shown}",
            whole_seconds(timing.wall.as_secs_f64()),
            against_ceiling(timing.adjusted, timing.wall, ceiling)
        ),
        Pass::On(host, wall, split, adjusted) => format!(
            "gate: passed in {} s on {host} ({}; {}). Full output: {shown}",
            whole_seconds(wall.as_secs_f64()),
            against_ceiling(adjusted, split.command, ceiling),
            split_said(split)
        ),
    }
}

/// What a passed line says of the command's clock against its ceiling of `ceiling` whole seconds: its `adjusted`
/// seconds, or that they are unknown as the sampler failed, and the ceiling, or that the clock ran past it: the
/// load-adjusted clock, or the command's `wall` time once the sampler failed.
#[expect(
    clippy::cast_precision_loss,
    reason = "the ceiling is read as the double the clock counts in, as the ceiling kill reads it"
)]
fn against_ceiling(adjusted: Option<f64>, wall: Duration, ceiling: u64) -> String {
    let (adjusted, over) = match adjusted {
        Some(adjusted) => (format!("{} s", whole_seconds(adjusted)), adjusted >= ceiling as f64),
        None => ("unknown: the sampler failed".to_owned(), wall.as_secs_f64() >= ceiling as f64),
    };
    if over {
        format!("load-adjusted {adjusted}, past its ceiling of {ceiling} s")
    } else {
        format!("load-adjusted {adjusted}, ceiling {ceiling} s")
    }
}

/// One part of a routed run's time, as its passed line and its release's `phases` both name it.
struct Part {
    /// Its name in the passed line, such as `sent build`.
    said: &'static str,
    /// Its name in the release's `phases`, such as `sentBuild`.
    journalled: &'static str,
    /// How long it took.
    took: Duration,
}

/// The parts of a routed run's time, `split`, in the order they ran: the command's own time, then each transfer the run
/// made, the push always. The one list the passed line ([`split_said`]) and the release ([`phases`]) both read.
fn split_parts(split: Split) -> Vec<Part> {
    let part = |said, journalled, took| Part { said, journalled, took };
    let optional = [
        ("inputs", "inputs", split.inputs),
        ("lfs", "lfs", split.lfs),
        ("sent build", "sentBuild", split.sent_build),
        ("sync-back", "syncBack", split.sync_back),
        ("outputs", "outputs", split.outputs),
    ];
    let mut parts = vec![part("command", "command", split.command), part("push", "push", split.push)];
    parts.extend(
        optional
            .into_iter()
            .filter_map(|(said, journalled, took)| took.map(|took| part(said, journalled, took))),
    );
    parts
}

/// What a routed run's passed line says of its parts, `split` ([`split_parts`]), each in whole seconds.
fn split_said(split: Split) -> String {
    let parts: Vec<String> = split_parts(split)
        .into_iter()
        .map(|part| format!("{} {} s", part.said, whole_seconds(part.took.as_secs_f64())))
        .collect();
    parts.join(", ")
}

/// The `phases` a routed run's release gives of its parts, `split`: the parts its passed line says ([`split_parts`]),
/// in its order, by their journal names, in seconds; none for a client that timed none of them.
fn phases(split: &Split) -> Vec<(&'static str, f64)> {
    if *split == Split::default() {
        return Vec::new();
    }
    split_parts(*split)
        .into_iter()
        .map(|part| (part.journalled, part.took.as_secs_f64()))
        .collect()
}

/// `seconds` in whole seconds, rounded half to even as the PowerShell gate's `[math]::Round` rounds.
fn whole_seconds(seconds: f64) -> f64 {
    seconds.round_ties_even()
}

/// What the cores line of a run is decided from: whether it passed, whether it took its own slot (not covered by a
/// parent's, nor lent one), the slot kind it asked for, whether it is a commit run ([`ThisGate::commit`]), and
/// how long it ran here, `None` for a run on a builder.
#[derive(Clone, Copy)]
struct Judged {
    passed: bool,
    own_slot: bool,
    slot: Slot,
    commit: bool,
    timing: Option<Timing>,
}

/// The line a run says as it drops its `--no-build` for `reason`: building on the slot of `parent`, the parent gate that
/// covers or lent it, on no slot when it runs inside a box run (`in_box`), else on its critical slot when the run is of
/// the `slot` kind critical, and on a heavy slot of its own otherwise.
fn dropped_line(reason: &str, parent: Option<&Parent>, in_box: bool, slot: Slot) -> String {
    let building = match parent {
        Some(parent) => format!("building on the parent gate's {} slot", parent.held.as_str()),
        None if in_box => "building on no slot".to_owned(),
        None if slot == Slot::Critical => "building on its critical slot".to_owned(),
        None => "building on a heavy slot".to_owned(),
    };
    format!("gate: dropped --no-build: {reason}; {building}")
}

/// Whether a run under `nesting` took a slot of its own: not when a parent's slot covers it, inside a box run, nor when
/// a light parent lent it its slot (`lent`). A run here after a fallback from a builder takes its own local slot like any
/// other.
fn takes_own_slot(nesting: &Nesting, lent: bool) -> bool {
    nesting.covering().is_none() && !matches!(nesting, Nesting::InBox) && !lent
}

/// The facts the release of a run watched here carries, which ran as `timing` says and reached `verdict`: its wall
/// seconds leave out the time it was paused.
fn run_facts(timing: Timing, verdict: Verdict) -> RunFacts {
    RunFacts {
        wall_seconds: timing.wall.saturating_sub(timing.paused).as_secs_f64(),
        adjusted_seconds: timing.adjusted,
        avg_cores: timing.cores.map(|cores| cores.avg),
        peak_cores: timing.cores.map(|cores| cores.peak),
        free_cores: timing.cores.map(|cores| cores.free),
        verdict,
    }
}

/// The cores line of `judged`, when its slot did not fit: only a passed run that ran here on its own light or heavy
/// slot, or on no slot, for at least [`HINT_MIN_WALL`] of unpaused wall time, with no gate under it that took a slot of
/// its own, is judged, and only when its cores are known.
fn cores_hint_for(judged: Judged) -> Option<String> {
    let timing = judged.timing.filter(|_| judged.passed && judged.own_slot)?;
    if timing.nested_took_slot || timing.wall.saturating_sub(timing.paused) < HINT_MIN_WALL {
        return None;
    }
    let slot = match judged.slot {
        Slot::Light => SlotKind::Light,
        Slot::Heavy => SlotKind::Heavy,
        Slot::Critical => SlotKind::Critical,
        Slot::None => SlotKind::None,
    };
    let cores = timing.cores?;
    hint(cores, slot).map(|misfit| cores_line(cores, misfit, judged.commit))
}

/// The line that tells a run its slot did not fit, `misfit` as `cores` show it: the average and free cores to one
/// decimal, the peak to a whole number, halves to even. A run on no slot is told without the free cores. A commit run
/// (`commit`) is told of its hooks and of the `--slot` to pass.
fn cores_line(cores: Cores, misfit: Hint, commit: bool) -> String {
    let who = if commit { "the commit's hooks used" } else { "used" };
    let used = format!("gate: {who} {:.1} cores on average (peak {}", cores.avg, cores.peak.round_ties_even());
    let free = cores.free;
    match (misfit, commit) {
        (Hint::Hot, false) => format!("{used}, {free:.1} free) on a light slot; work that keeps more than 2 busy belongs on heavy"),
        (Hint::Hot, true) => format!("{used}, {free:.1} free) on a light slot; hooks that keep more than 2 busy belong on --slot heavy"),
        (Hint::Cold, false) => format!("{used}, {free:.1} free) on a heavy slot; work that keeps under 1.5 busy fits on light"),
        (Hint::Cold, true) => format!("{used}, {free:.1} free) on a heavy slot; hooks that keep under 1.5 busy fit on --slot light"),
        (Hint::Busy, _) => format!("{used}) on no slot; work that keeps 1.5 or more busy belongs on light or heavy"),
    }
}

/// The line a routed run says as it starts waiting for its worktree's work folder on `host`, which another of its runs
/// holds, with `left`, the holder's time left by its remote claim, when that claim carries a usual run time.
fn key_wait_line(host: &str, left: Option<String>) -> String {
    let line = format!("gate: waiting for this worktree's work folder on {host}, which another of its runs holds");
    match left {
        Some(left) => format!("{line} (about {left} left)"),
        None => line,
    }
}

/// The keys of the later work folders of the worktree whose own key is `base` a run that may use `lanes` of them takes:
/// lane 2's first ([`lane_key`]); none for one.
fn lane_keys(base: &str, lanes: u32) -> Vec<String> {
    (2..=lanes).map(|lane| lane_key(base, lane)).collect()
}

/// The first of `lanes`, the keys of later work folders from lane 2 on, whose lock `client` takes without waiting, and
/// its number, each tried through a copy of `call` naming it. `None` when every one is held.
///
/// # Errors
///
/// The line saying a lock could not be opened or taken.
fn free_lane<'k>(client: &dyn RemoteClient, call: &RemoteCall<'k>, lanes: &'k [String]) -> Result<Option<(Option<OwnedMutexGuard>, u32)>, String> {
    for (lane, key) in (2..).zip(lanes) {
        let named = RemoteCall { key, ..call.clone() };
        match client.hold_key(&named) {
            Ok(held) => return Ok(Some((held, lane))),
            Err(None) => {}
            Err(Some(line)) => return Err(line),
        }
    }
    Ok(None)
}

/// Whether the routed run `remote` pulls outputs back whole, which keeps it to its worktree's own work folder: it has
/// output or failure output globs, and the route did not withhold its outputs.
fn pulls_outputs(remote: &RemoteRun) -> bool {
    (!remote.outputs.is_empty() || !remote.failure_outputs.is_empty()) && !remote.outputs_withheld
}

/// How long the holder of the work folder of `key` under `state` has left by its remote claim, by the gate's figure
/// rule, for the key wait's first line: `None` when no live claim names `key`, when its claim carries no usual run time,
/// or once that time is at or past.
fn holder_time_left(survey: &mut Survey, state: &Path, key: &str, console: &mut Console) -> Option<String> {
    let claims = survey.live_claims(state, console).ok()?;
    key_wait_left(holder_claim(&claims, key)?, Timestamp::now())
}

/// The live claim of the work folder of `key` among `claims` with the latest `started`, when one names it: a holder
/// that let the key go keeps its claim until its run ends, so the latest one is the run that holds it now.
fn holder_claim<'c>(claims: &'c [v1::Claim], key: &str) -> Option<&'c v1::Claim> {
    claims
        .iter()
        .filter(|claim| claim.key.as_deref() == Some(key))
        .max_by_key(|claim| claim.started)
}

/// What the key wait's first line says of `claim` at `now`: the holder's time left by its usual run time, by the gate's
/// figure rule ([`span_text`]), or `None` when the claim carries no usual run time or that time is at or past.
fn key_wait_left(claim: &v1::Claim, now: Timestamp) -> Option<String> {
    let left = wait::usual(claim, now)?.left;
    (left > 0.0).then(|| span_text(left))
}

/// What the holder of the work folder of `key` under `state` has left of its usual run time by its live claim, in
/// seconds, below zero once past it: `None` when no live claim names `key` or its claim carries no usual.
fn holder_usual_left(survey: &mut Survey, state: &Path, key: &str, console: &mut Console) -> Option<f64> {
    let claims = survey.live_claims(state, console).ok()?;
    wait::usual(holder_claim(&claims, key)?, Timestamp::now()).map(|usual| usual.left)
}

/// Whether a key wait at its bound keeps waiting for a holder with `usual_left` left of its usual run time, for a run
/// whose own ceiling is `ceiling`: while that time plus [`HOLDER_GRACE`] is above zero and at most the ceiling; never for a
/// holder with no usual.
fn holder_ends_soon(usual_left: Option<f64>, ceiling: Duration) -> bool {
    let Some(left) = usual_left else {
        return false;
    };
    let grace_left = left + HOLDER_GRACE.as_secs_f64();
    grace_left > 0.0 && grace_left <= ceiling.as_secs_f64()
}

/// Whether a warm-up of the work folder of `key` under `state` holds the key's lock, by the warm-up lock beside it: a
/// run whose holder is a warm-up falls back at once rather than wait for a warm-up to end. A lock that cannot be
/// probed reads as no warm-up, said once through `said`, and the wait goes on.
fn warm_up_holds(state: &Path, key: &str, console: &mut Console, said: &mut bool) -> bool {
    let path = v1::warm_lock_path(state, key);
    match warm::lock_held(&path) {
        Ok(held) => held,
        Err(error) => {
            if !*said {
                *said = true;
                console.err(&format!(
                    "gate: cannot probe the warm-up lock {}: {}",
                    gate_router::escaped(&path.to_string_lossy()),
                    gate_router::escaped(&error.to_string())
                ));
            }
            false
        }
    }
}

/// The line a routed run says as it falls back for `reason` from the builder `host`: to the `next` builder it tries,
/// `trying <next>`, else here, `running here`; a client that could not start says why, `detail`.
fn fallback_line(host: &str, reason: FallbackReason, detail: Option<&str>, next: Option<&str>) -> String {
    let goes = next.map_or_else(|| "running here".to_owned(), |next| format!("trying {next}"));
    format!("{}; {goes}", fallback_head(host, reason, detail))
}

/// Why the builder `host` did not run the command, as a fallback line says it before where the run goes
/// ([`fallback_line`]): `gate: remote <host> <reason>`, or for a client that could not start, why, `detail`; a failed
/// snapshot push, `gate: the snapshot push to <host> failed`, with the hint `detail` carries, a partial clone's, in
/// parentheses.
fn fallback_head(host: &str, reason: FallbackReason, detail: Option<&str>) -> String {
    match reason {
        FallbackReason::Client => format!("gate: remote {host} client could not start: {}", detail.unwrap_or("no reason given")),
        FallbackReason::Push => {
            let hint = detail.map(|hint| format!(" ({hint})")).unwrap_or_default();
            format!("gate: the snapshot push to {host} failed{hint}")
        }
        _ => format!("gate: remote {host} {}", reason.as_str()),
    }
}

/// Whether a routed run of `request` waits out its work folder's other holders up to its own ceiling: a `desktop`,
/// `--lock` or `--godot` run, which never runs here ([`wait::never_runs_here`]), and a heavy run, which here would take a heavy slot
/// for its whole length and build again what the work folder already holds. A commit's stage (`staged`) and a light
/// run keep the short wait.
fn waits_its_ceiling(request: &RunRequest, desktop: bool, staged: bool) -> bool {
    wait::never_runs_here(request, desktop) || (request.slot == Slot::Heavy && !staged)
}

/// Whether a run of `request` is never lent its light parent's slot before its route, so it is decided as itself whatever
/// a critical request is doing: one given `--builder`, `--os` or `--desktop hidden` without `--local`, or given an option
/// only a builder can do ([`RunRequest::builder_only`]). A `--desktop hidden` run the decision routes keeps its route
/// there; one it keeps here is lent the slot as it waits.
fn never_lent(request: &RunRequest) -> bool {
    request.names_builders() || (request.desktop_hidden && !request.local) || request.builder_only().is_some()
}

/// A new hidden desktop for a command that runs here, or the failure the `--test-hidden-desktop-fails` seam asks for.
fn hidden_desktop(seams: &TestSeams) -> io::Result<HiddenDesktop> {
    if seams.hidden_desktop_fails {
        return Err(io::Error::other("--test-hidden-desktop-fails makes the desktop fail (test seam only)"));
    }
    HiddenDesktop::create_fresh()
}

/// The command's job `name`. A `hidden` run's ends all it holds when this gate lets it go, however this gate ends:
/// nothing in it may live on, unseen, after its gate. A packaged app a descendant of the command starts runs outside the
/// job, as in any run. Any other run's ends nothing by itself, and allows breakaway only
/// for the `--test-job-breakaway` seam, `breakaway`.
fn command_job(name: &str, hidden: bool, breakaway: bool) -> io::Result<Job> {
    if hidden {
        Job::create_kill_on_close(name)
    } else if breakaway {
        Job::create_breakaway(name)
    } else {
        Job::create(name)
    }
}

/// The command of `launch`, created suspended on this gate's desktop, or on the hidden `desktop` when there is one,
/// whose name is said once the command exists.
fn suspended(launch: &Launch, desktop: Option<&HiddenDesktop>, console: &mut Console) -> Result<Suspended, LaunchError> {
    let Some(desktop) = desktop else {
        return launch.start_suspended();
    };
    let suspended = launch.start_suspended_on(desktop)?;
    console.err(&format!("gate: running here on the hidden desktop {}", desktop.name()));
    Ok(suspended)
}

/// How long a routed run of `request` waits for its worktree's work folder while another of its runs holds it
/// ([`Run::take_key`]): `--test-key-wait-ms`, else the run's own ceiling for a `desktop`, `--lock` or `--godot` run,
/// which never runs here ([`wait::never_runs_here`]) and waits for the folder as long as it may run there, else the longer of
/// that ceiling and [`KEY_WAIT`] for a run that `patient` waits its ceiling ([`waits_its_ceiling`]), else
/// [`KEY_WAIT`].
fn key_limit(request: &RunRequest, desktop: bool, patient: bool) -> Duration {
    let ceiling = Duration::from_secs(request.timeout.floor());
    let unseamed = if wait::never_runs_here(request, desktop) {
        ceiling
    } else if patient {
        ceiling.max(KEY_WAIT)
    } else {
        KEY_WAIT
    };
    request.test_seams.key_wait_ms.map_or(unseamed, Duration::from_millis)
}

/// The bound of a routed run's wait for its work folder's key ([`Run::take_key`]): its [`key_limit`], less `queued`,
/// a `desktop` run's wait in this PC's desktop queue, which spent part of the same ceiling; none once the queue wait
/// spent it all. Any other run never queues and keeps its whole limit.
fn key_bound(request: &RunRequest, desktop: bool, patient: bool, queued: Duration) -> Duration {
    let limit = key_limit(request, desktop, patient);
    if desktop { limit.saturating_sub(queued) } else { limit }
}

/// Whether a warm-up holding the work folder's key, which `held` probes, sends a routed run `busy` at once: it does for
/// any run that keeps the short wait, and not for one that `patient` waits its ceiling out within its key limit
/// ([`waits_its_ceiling`], [`key_limit`]).
fn warm_up_sends_busy(patient: bool, held: impl FnOnce() -> bool) -> bool {
    !patient && held()
}

/// Whether a routed run asking for the desktop as `desktop` says is a desktop run, which never runs here: never a
/// commit's stage (`staging`), nor a light run a critical request sent to a builder (`rerouted`), which goes back to
/// its wait here after a refusal.
fn desktop_run(desktop: Option<gate_router::desktop::DesktopMode>, staging: bool, rerouted: bool) -> bool {
    desktop.is_some() && !staging && !rerouted
}

/// Whether a routed run asking for the desktop as `desktop` says is a locked desktop run, which waits in this PC's
/// desktop queue ([`Run::take_desktop_queue`]): a desktop run ([`desktop_run`]) of a locked pattern, which holds the
/// builder's desktop lock; never a session or hidden run, which takes no desktop lock.
fn locked_desktop_run(desktop: Option<gate_router::desktop::DesktopMode>, staging: bool, rerouted: bool) -> bool {
    desktop == Some(gate_router::desktop::DesktopMode::Locked) && desktop_run(desktop, staging, rerouted)
}

/// What is left of the remote budget ([`wait::remote_budget`]) of a routed run of `request`, a `desktop` run's its
/// ceiling, after `waited`, the time its remote waits, its key wait among them, took so far: none for a light run a
/// critical request sent here (`rerouted`), which never waits for the remote.
fn remote_left(request: &RunRequest, desktop: bool, rerouted: bool, waited: Duration) -> Duration {
    if rerouted {
        Duration::ZERO
    } else {
        wait::remote_budget(request, desktop).saturating_sub(waited)
    }
}

/// What a run pinned with `--builder` says after its builder's fallback head, in place of where the run goes.
const PIN_NOT_HERE: &str = "--builder given, so not running here";
/// What a run given `--os` says after its last builder's fallback head, in place of where the run goes.
const OS_NOT_HERE: &str = "--os given, so not running here";
/// What a desktop run says after its builder's fallback head, in place of where the run goes.
const DESKTOP_NOT_HERE: &str = "a desktop run never runs here";

/// Why a routed run whose builder did not run it ends instead of running here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotHere<'a> {
    /// The run was pinned with `--builder`.
    Pinned,
    /// The run was given `--os`, and no builder of that OS is left.
    Os,
    /// The run is a desktop run.
    Desktop,
    /// The run was given `option` with `value`, which only a builder can do ([`RunRequest::builder_only`]).
    BuilderOnly { option: &'static str, value: &'a str },
}

/// The line a routed run says as it ends, not running here, for `reason` from the builder `host` ([`NotHere`]): the
/// fallback head ([`fallback_head`]), then [`PIN_NOT_HERE`], [`OS_NOT_HERE`], [`DESKTOP_NOT_HERE`] or `a <option> <value> run never
/// runs here`; a run whose `outcome` says the run call's connection was lost after the start says before it that the
/// command may have run there.
fn not_here_line(host: &str, reason: FallbackReason, outcome: &RemoteOutcome, not_here: NotHere<'_>) -> String {
    let head = fallback_head(host, reason, outcome.detail.as_deref());
    let why = match not_here {
        NotHere::Pinned => PIN_NOT_HERE.to_owned(),
        NotHere::Os => OS_NOT_HERE.to_owned(),
        NotHere::Desktop => DESKTOP_NOT_HERE.to_owned(),
        NotHere::BuilderOnly { option, value } => format!("a {option} {value} run never runs here"),
    };
    if outcome.lost_mid_run {
        format!("{head} after the command started; it may have run there; {why}")
    } else {
        format!("{head}; {why}")
    }
}

/// The fallback reasons worth another builder: a builder that is full, busy, cannot be reached, is wedged, or lacks the version,
/// parity, install, tools or `--lock` the run needs may be one another builder has. Every other reason runs here, and an
/// `--os`, desktop, `--lock` or `--godot` run ends instead: the PC's own failures (`client`, a copy of a user tool this PC cannot read
/// among them, `inputs`, `lfs`, and `push`, a snapshot push that failed other than as a connection fails) and those of
/// the worktree, the desktop or a lost run.
const RETRIED: [FallbackReason; 9] = [
    FallbackReason::Full,
    FallbackReason::Busy,
    FallbackReason::Unreachable,
    FallbackReason::Version,
    FallbackReason::Parity,
    FallbackReason::Install,
    FallbackReason::Tools,
    FallbackReason::Lock,
    FallbackReason::Wedged,
];

/// A line holding a failure marker: its number, counted from 1, and its text as printed.
type Marker = (usize, String);

/// The `take` of a slot of a pool, naming `parent_pid` when the gate runs under a parent whose slot did not cover it.
fn take_event(slots: Vec<String>, waited_seconds: f64, abandoned: Vec<String>, parent_pid: Option<u32>) -> JournalEvent {
    JournalEvent::Take {
        slots,
        waited_seconds,
        abandoned,
        machine: None,
        parent_pid,
    }
}

/// The words a run here runs, its worktree when it is already known, and why the command's `--no-build` was dropped
/// from them when it was: what plans a run here from the start ([`Run::local_words`]) and clears the worktree's
/// nothing-back record once the run passes ([`Run::clear_nothing_back`]).
struct HereWords {
    words: Vec<String>,
    worktree: Option<Worktree>,
    dropped: Option<String>,
}

impl HereWords {
    /// `words`, in the worktree and folder `remote`'s route placed the run in.
    fn routed(remote: &RemoteRun, words: Vec<String>) -> HereWords {
        HereWords {
            words,
            worktree: Some(Worktree {
                root: remote.root.clone(),
                prefix: remote.subfolder.clone(),
            }),
            dropped: None,
        }
    }
}

/// What a passing run does to its worktree's nothing-back record at the path each holds ([`Run::record_change`]).
enum RecordChange {
    /// Removes it when it still stands for the build's `settings` ([`remove_if_still_same`]).
    Clear {
        path: PathBuf,
        folder: String,
        settings: BuildSettings,
    },
    /// Adds the key of the project built to its `built` list, under the lock of the worktree's work-folder key.
    Add { path: PathBuf, folder: String, project: String },
}

/// What a routed run on the builder does to the worktree's nothing-back record ([`Run::leave_nothing_back`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum NothingBackStep {
    /// Nothing: a command that is no dotnet build and whose `--no-build` was kept.
    Leave,
    /// Clears it, as a passing build here of the words would: a dotnet build that brought its outputs back.
    Clear,
    /// Writes it: any other dotnet build.
    Write,
    /// Writes it when none stands: a dotnet command whose `--no-build` the builder dropped, which built there.
    WriteUnlessStanding,
}

/// What a routed run whose client ended as `outcome`, its command's words `words`, does to the nothing-back record.
fn nothing_back_step(outcome: &RemoteOutcome, words: &[String]) -> NothingBackStep {
    if outcome.dropped_no_build {
        NothingBackStep::WriteUnlessStanding
    } else if !dotnet_builds(words) {
        NothingBackStep::Leave
    } else if brought_everything_back(outcome) {
        NothingBackStep::Clear
    } else {
        NothingBackStep::Write
    }
}

/// Removes the nothing-back record at `path` of the worktree whose own work-folder key is `folder`, under the state
/// root `state`, when it still stands for a build under `settings`, read again under the worktree's records lock
/// ([`hold_records`], [`remove_if_still_same`]): both nothing-back clears of a run here go through it. A lock that cannot
/// be taken is said and removes nothing.
fn remove_nothing_back(state: &StateRoot, (path, folder): (&Path, &str), settings: &BuildSettings, console: &mut Console) {
    match hold_records(state, folder) {
        Ok(_records) => remove_if_still_same(path, settings, console),
        Err(line) => console.err(&line),
    }
}

/// Removes the nothing-back record at `path` when it still stands for a build under `settings`, read again under the
/// worktree's records lock the caller holds: a record another run rewrote since the clear was decided is kept. One that
/// cannot be read is said and kept.
fn remove_if_still_same(path: &Path, settings: &BuildSettings, console: &mut Console) {
    match no_build::read_record(path) {
        Ok(Some(record)) if record.settings.same_as(settings) => remove_record(path, console),
        Ok(_) => {}
        Err(error) => console.err(&format!("gate: cannot read {}: {error}", path.display())),
    }
}

/// Whether the nothing-back record at `path` stands, a presence that cannot be read said and counted as standing, so
/// a dropped `--no-build` run never rewrites it.
fn record_stands(path: &Path, console: &mut Console) -> bool {
    match path.try_exists() {
        Ok(stands) => stands,
        Err(error) => {
            console.err(&format!("gate: cannot read {}: {error}", path.display()));
            true
        }
    }
}

/// Writes the nothing-back record at `path` of a routed run on the builder `host` whose dotnet command's `words` built
/// there and brought nothing back ([`Run::leave_nothing_back`]), naming the configuration only when the record it
/// replaces names the same one ([`kept_configuration`]). A record that cannot be read or written is said.
fn write_nothing_back(path: &Path, host: &str, words: &[String], console: &mut Console) {
    let settings = build_settings(words);
    let standing = match no_build::read_record(path) {
        Ok(standing) => standing,
        Err(error) => {
            console.err(&format!("gate: cannot read {}: {error}", path.display()));
            None
        }
    };
    let record = v1::NothingBackRecord {
        host: host.to_owned(),
        configuration: kept_configuration(standing.as_ref(), &settings),
        framework: settings.framework,
        runtime: settings.runtime,
        built: Vec::new(),
    };
    if let Err(error) = v1::write_nothing_back(path, &record) {
        console.err(&format!("gate: cannot write {}: {error}", path.display()));
    }
}

/// The configuration a nothing-back record of a build under `settings` names over `standing`, the record it replaces:
/// the build's, unless the standing one names another, compared ignoring letter case, one naming none differing from
/// one naming a value; then none.
fn kept_configuration(standing: Option<&NothingBack>, settings: &BuildSettings) -> Option<String> {
    let differs = |old: &Option<String>| match (old, &settings.configuration) {
        (Some(old), Some(new)) => old.to_lowercase() != new.to_lowercase(),
        (None, None) => false,
        _ => true,
    };
    match standing {
        Some(record) if differs(&record.settings.configuration) => None,
        _ => settings.configuration.clone(),
    }
}

/// Removes the nothing-back record at `path`; one that cannot be removed is said, one already gone is not.
fn remove_record(path: &Path, console: &mut Console) {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            console.err(&format!("gate: cannot remove {}: {error}", path.display()));
        }
        _ => {}
    }
}

/// Whether a routed run's `outcome` lets it clear the worktree's nothing-back record: it passed, as a run here must to
/// clear it, and its outputs are known to be brought back.
fn brought_everything_back(outcome: &RemoteOutcome) -> bool {
    outcome.status == 0 && outcome.brought_back == Some(true)
}

/// The routed run `remote`'s dotnet build of the command's `words` that builds in place ([`builds_in_place`]), passed
/// and brought everything back ([`brought_everything_back`]), whose target a restore here may need
/// ([`Run::restore_and_close`]), under the routed command's `ceiling` in whole seconds, counted from the routed call's
/// start `started`; `None` for any other run, a publish, a pack or a build whose output or assets go elsewhere among
/// them, and for words that are not all valid Unicode.
fn restore_candidate(remote: &RemoteRun, outcome: &RemoteOutcome, words: Option<&[String]>, ceiling: u64, started: Instant) -> Option<RoutedBuild> {
    let words = words?;
    (builds_in_place(words) && brought_everything_back(outcome)).then(|| RoutedBuild {
        words: words.to_vec(),
        root: PathBuf::from(&remote.root),
        ceiling: Duration::from_secs(ceiling),
        started,
    })
}

/// The restore `build` needs ([`restore::restore_words`], read against the working folder): one whose target, the
/// one the command names, has no `obj\project.assets.json` ([`no_build::named_without_assets`]). `None` for a
/// command that names no target or is no direct dotnet command, a target with its assets file, and a worktree whose
/// build files may move it ([`no_build::moves_intermediates`]); a working folder, build file or solution that cannot
/// be read is said.
fn restore_due(build: &RoutedBuild, console: &mut Console) -> Option<RestorePlan> {
    let folder = match std::env::current_dir() {
        Ok(folder) => folder,
        Err(error) => {
            console.err(&restore::cannot_run(&format!("cannot read the working directory: {error}")));
            return None;
        }
    };
    let plan = restore::restore_words(&build.words, &folder)?;
    let missing = no_build::moves_intermediates(&build.root).and_then(|moves| {
        if moves {
            Ok(None)
        } else {
            no_build::named_without_assets(plan.check(), &build.root)
        }
    });
    match missing {
        Ok(missing) => missing.map(|_| plan),
        Err(error) => {
            console.err(&format!("gate: {error}"));
            None
        }
    }
}

/// The most gitignored paths a failed routed run's hints name one by one; the rest are counted on one line.
const HINTED_PATHS: usize = 5;

/// Whether the command of a routed run that ended on the builder failed by its own status: it ended non-zero, and
/// neither a kill (the client's, the watchdog's or the box's), a failed transfer, a warm-up nor a Ctrl+C ended it. A
/// fallback and a commit stage never reach here. The start marker is not asked for: the scripted client never says
/// one, and a non-fallback end that started no command costs at most the hint lines one failed run says
/// ([`HINTED_PATHS`] and the line counting the rest).
fn command_failed(outcome: &RemoteOutcome, interrupted: bool) -> bool {
    outcome.status != 0 && !outcome.killed && outcome.box_killed.is_none() && !outcome.transfer_failed && outcome.warm.is_none() && !interrupted
}

/// What the hint of a routed run whose command failed on the builder ([`command_failed`]) checks once the run has let
/// its remote hold go ([`Run::restore_and_close`]): the gate's folder below the worktree root with a trailing `/`
/// (empty at the root), the words as this PC would run them, the worktree's tree, each carried sibling's by its
/// declared name and its repo as the routing file keys it, in order, and the bounds of the run's git calls.
struct HintCheck {
    prefix: String,
    words: Vec<String>,
    main: HintTree,
    siblings: Vec<(String, String, HintTree)>,
    bounds: git::GitBounds,
}

/// A tree [`HintCheck`] checks: its root, the files the run carried in it and its repo's `inputs` globs.
struct HintTree {
    root: String,
    carried: Vec<String>,
    globs: Vec<String>,
}

impl HintTree {
    /// The tree at `root` whose run's input globs are `inputs`: the exact paths after [`CARRIED_INPUT`] carried, the
    /// rest globs, the repo's own and each carried folder's (`<folder>/**`, the only carried entry holding a `*`).
    fn of(root: &str, inputs: &[String]) -> HintTree {
        let (carried, globs) = inputs.iter().fold((Vec::new(), Vec::new()), |(mut carried, mut globs), input| {
            match input.strip_prefix(CARRIED_INPUT) {
                Some(folder) if folder.contains('*') => globs.push(folder.to_owned()),
                Some(file) => carried.push(file.to_owned()),
                None => globs.push(input.clone()),
            }
            (carried, globs)
        });
        HintTree {
            root: root.to_owned(),
            carried,
            globs,
        }
    }
}

impl HintCheck {
    /// The check of the routed run `remote`, its git calls under `bounds`.
    fn of(remote: &RemoteRun, bounds: git::GitBounds) -> HintCheck {
        let prefix = if remote.subfolder.is_empty() {
            String::new()
        } else {
            format!("{}/", remote.subfolder)
        };
        HintCheck {
            prefix,
            words: remote.fallback.clone(),
            main: HintTree::of(&remote.root, &remote.inputs),
            siblings: remote
                .siblings
                .iter()
                .map(|sibling| (sibling.name.clone(), sibling.repo.clone(), HintTree::of(&sibling.root, &sibling.inputs)))
                .collect(),
            bounds,
        }
    }
}

/// The hint lines of a routed run whose command failed on the builder ([`HintCheck`]): each path its words name
/// ([`named_tree_paths`]) that is a file in its tree (the worktree's, or a carried sibling's), git reports ignored
/// there, no `inputs` glob of that tree's repo covers and the run did not carry, so the builder's snapshot had no copy
/// of it. A path in a sibling is named from the worktree root (`../<sibling>/<path>`), and its hint says to add it to
/// that sibling's repo's inputs, by the repo's name as the routing file keys it. A folder is never named: its files may
/// have been carried or covered one by one. At most [`HINTED_PATHS`] are named, the first in word order, then a line
/// counting the rest. When git cannot tell which are ignored, or a tree's inputs globs cannot be read, the log says
/// why and the run hints nothing.
fn ignored_hint_lines(check: &HintCheck, console: &mut Console) -> Vec<String> {
    let cannot_tell = |why: &str, console: &mut Console| console.note(&format!("gate: cannot tell which words are gitignored: {why}"));
    let names: Vec<&str> = check.siblings.iter().map(|(name, _, _)| name.as_str()).collect();
    let named = named_tree_paths(&check.words, &check.prefix, &names);
    let trees = std::iter::once(&check.main).chain(check.siblings.iter().map(|(_, _, tree)| tree));
    let mut ignored: Vec<(Option<usize>, Vec<String>)> = Vec::new();
    for (index, tree) in trees.enumerate() {
        let of = index.checked_sub(1);
        let root = Path::new(&tree.root);
        let globs = match Globs::inputs(&tree.globs, route::NOTHING_EXCLUDED) {
            Ok(globs) => globs,
            Err(why) => {
                cannot_tell(&why, console);
                return Vec::new();
            }
        };
        let candidates: Vec<String> = named
            .iter()
            .filter(|(tree, _)| *tree == of)
            .map(|(_, path)| path)
            .filter(|path| root.join(path).is_file())
            .filter(|path| !globs.matches(path))
            .filter(|path| !tree.carried.iter().any(|file| file.eq_ignore_ascii_case(path)))
            .cloned()
            .collect();
        if candidates.is_empty() {
            continue;
        }
        match route::ignored_paths(root, &candidates, check.bounds) {
            Ok(found) => ignored.push((of, candidates.into_iter().filter(|path| found.contains(path)).collect())),
            Err(why) => {
                cannot_tell(&why, console);
                return Vec::new();
            }
        }
    }
    // Each hinted path from the worktree root, with whose inputs would carry it: the repo's, or the sibling's repo.
    let hinted: Vec<(String, String)> = named
        .iter()
        .filter(|(tree, path)| ignored.iter().any(|(of, paths)| of == tree && paths.contains(path)))
        .map(|(tree, path)| match tree {
            None => (path.clone(), "the repo's".to_owned()),
            Some(index) => (format!("../{}/{path}", names[*index]), format!("{}'s", check.siblings[*index].1)),
        })
        .collect();
    let mut lines: Vec<String> = hinted
        .iter()
        .take(HINTED_PATHS)
        .map(|(path, whose)| {
            format!(
                concat!(
                    "gate: hint: {} is gitignored, so the builder had no copy of it; ",
                    "if the command reads it, add it to {} inputs in remote.json, or rerun with --local"
                ),
                path, whose
            )
        })
        .collect();
    if hinted.len() > HINTED_PATHS {
        lines.push(format!("gate: hint: and {} more gitignored path(s)", hinted.len() - HINTED_PATHS));
    }
    lines
}

/// The lines a passing routed build says of the folders it left stale, none when it says none: the folders in the
/// worktree the run's judging globs stop at that the run did not bring back. Only a dotnet build the gate treats as one
/// ([`dotnet_builds`]) that ended on the builder has any, and the run's verdict decides whether it is said
/// ([`Run::verdict`]), so a failed build, one whose log reports a failure among them, and a fallback (whose build ran
/// here) say nothing. The judging globs are [`judging_globs`]; a file the run brought back is no stale folder's. A pair's siblings are judged by
/// the same globs, and named after the main's on the same line, relative to the main worktree; a sibling's output is
/// never brought back. A tree that cannot be listed says why it could not, on a line of its own ([`stale::stale_lines`]).
fn stale_lines(remote: &RemoteRun, outcome: &RemoteOutcome, words: Option<&[String]>) -> Vec<String> {
    let Some(words) = words else {
        return Vec::new();
    };
    if outcome.status != 0 || !dotnet_builds(words) {
        return Vec::new();
    }
    let judging = judging_globs(&remote.outputs);
    let brought_back = if brought_everything_back(outcome) {
        remote.outputs.clone()
    } else {
        Vec::new()
    };
    let siblings: Vec<(&str, &str)> = remote
        .siblings
        .iter()
        .map(|sibling| (sibling.name.as_str(), sibling.root.as_str()))
        .collect();
    stale::stale_lines(&remote.root, &siblings, &judging, &brought_back, |root, globs| {
        walk_outputs(Path::new(root), globs).map(|found| found.into_iter().map(|file| file.path).collect())
    })
}

/// The globs [`stale_lines`] judges a tree's folders by: the run's `outputs` but those that name a `.tmp` folder
/// ([`names_tmp`]), so no `.tmp` folder is ever judged stale, and the defaults beside them, even in a repo whose
/// `outputs` list is empty ([`DEFAULT_OUTPUTS`]).
fn judging_globs(outputs: &[String]) -> Vec<String> {
    let mut judging: Vec<String> = outputs.iter().filter(|glob| !names_tmp(glob)).cloned().collect();
    judging.extend(DEFAULT_OUTPUTS.iter().map(|glob| (*glob).to_owned()));
    judging
}

/// The command's words as text, `None` when one of them is not valid Unicode.
fn unicode_words(command: &[OsString]) -> Option<Vec<String>> {
    command.iter().map(|word| word.to_str().map(str::to_owned)).collect()
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its folders must fail loudly")]
#[expect(
    clippy::disallowed_methods,
    reason = "a unit test starts cmd.exe directly, with no launch of its own open"
)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io;
    use std::process::Command;

    use std::time::Duration;

    use gate_args::Slot;
    use gate_watchdog::{Cores, Hint};

    use super::{
        Ends, Judged, Pass, Stopper, Timing, brought_everything_back, cores_hint_for, cores_line, drain_waiting_line, dropped_line, earlier,
        holder_claim, holder_ends_soon, interrupted, judging_globs, key_wait_left, key_wait_line, kill, log_in_state_root, passed_line,
        past_bound_line, records_after, routed_env, run_facts, stop, takes_own_slot,
    };
    use crate::console::Console;
    use crate::environment::Variables;
    use crate::escaped::{Found, Look, Reached, Recorded};
    use crate::nesting::{Nesting, Parent};
    use crate::remote::drain::{Drain, utc_clock};
    use crate::remote::{RemoteOutcome, Split};
    use crate::watch::Watched;
    use gate_router::DEFAULT_OUTPUTS;
    use gate_state::Verdict;
    use gate_state::v1::{Claim, ClaimKind};
    use jiff::Timestamp;
    use serde_json::{Map, Value};

    #[test]
    fn a_hint_tree_reads_a_carried_folder_as_a_glob() {
        let inputs = [
            "secrets/**".to_owned(),
            format!("{}.tmp/a.targets", gate_router::CARRIED_INPUT),
            format!("{}.tmp/mocks/a-src/**", gate_router::CARRIED_INPUT),
        ];
        let tree = super::HintTree::of("X:/dev/r", &inputs);
        assert_eq!(tree.carried, [".tmp/a.targets"], "an exact path is carried");
        assert_eq!(
            tree.globs,
            ["secrets/**", ".tmp/mocks/a-src/**"],
            "a carried folder covers its files as the repo's globs do"
        );
    }

    #[test]
    fn a_desktop_or_pinned_run_lost_mid_run_says_it_may_have_run_there() {
        use gate_state::FallbackReason;
        let lost = RemoteOutcome {
            lost_mid_run: true,
            ..RemoteOutcome::default()
        };
        assert_eq!(
            super::not_here_line("builder", FallbackReason::Rebooted, &lost, super::NotHere::Desktop),
            "gate: remote builder rebooted after the command started; it may have run there; a desktop run never runs here"
        );
        assert_eq!(
            super::not_here_line("builder", FallbackReason::Unreachable, &RemoteOutcome::default(), super::NotHere::Desktop),
            "gate: remote builder unreachable; a desktop run never runs here"
        );
        assert_eq!(
            super::not_here_line("builder", FallbackReason::Rebooted, &lost, super::NotHere::Pinned),
            "gate: remote builder rebooted after the command started; it may have run there; --builder given, so not running here"
        );
        assert_eq!(
            super::not_here_line("builder", FallbackReason::Unreachable, &RemoteOutcome::default(), super::NotHere::Pinned),
            "gate: remote builder unreachable; --builder given, so not running here"
        );
        assert_eq!(
            super::not_here_line("mac-1", FallbackReason::Rebooted, &lost, super::NotHere::Os),
            "gate: remote mac-1 rebooted after the command started; it may have run there; --os given, so not running here"
        );
    }

    #[test]
    fn poll_answer_waits_out_a_wedged_builder_as_it_does_an_unreachable_one() {
        use gate_state::FallbackReason;
        let now = Timestamp::now().as_second();
        let refused = |reason| RemoteOutcome {
            status: crate::remote::REFUSED,
            reason: Some(reason),
            ..RemoteOutcome::default()
        };
        let standing = Drain {
            place: Some(1),
            raised: now - 60,
            lapses: now + 3600,
        };
        let lapsed = Drain {
            place: None,
            raised: now - 1860,
            lapses: now - 60,
        };
        for (reason, why) in [(FallbackReason::Wedged, "wedged"), (FallbackReason::Unreachable, "unreachable")] {
            let mut console = Console::new();
            let answer = super::poll_answer(refused(reason), standing, &mut console);
            assert!(matches!(answer, super::Answer::Waiting(_)), "{reason:?} while its drain stands");
            assert_eq!(
                console.take_notes(),
                [format!(
                    "gate: the builder is {why} while its drain stands (it lapses at {} UTC); still waiting",
                    utc_clock(standing.lapses)
                )]
            );

            let mut console = Console::new();
            let ended = super::poll_answer(refused(reason), lapsed, &mut console);
            assert!(
                matches!(ended, super::Answer::Ended(outcome) if outcome.fallback() == Some(reason)),
                "{reason:?} falls back past the lapse"
            );
            assert!(console.take_notes().is_empty(), "no note past the lapse");
        }
    }

    #[test]
    fn an_os_run_waits_a_pinned_run_s_time_and_readies_its_log_once_accepted() {
        let mut request = crate::wait::scratch::request(Slot::Light);
        request.timeout = gate_args::Ceiling::Given(900);
        request.os = Some("macos");
        assert_eq!(
            crate::wait::remote_budget(&request, false),
            crate::wait::REMOTE_LIMIT,
            "60 s for a full pool, not its ceiling"
        );
        assert!(!super::waits_its_ceiling(&request, false, true), "nor for its work folder's key");
        assert!(super::never_lent(&request), "a parent's slot here cannot run it");
        assert!(!super::readies_log_first(&request), "a refused run leaves an earlier log alone");
    }

    #[test]
    fn a_rerouted_light_run_or_a_commit_stage_is_no_desktop_run() {
        let locked = Some(gate_router::desktop::DesktopMode::Locked);
        assert!(super::desktop_run(locked, false, false), "a routed run asking for the desktop is one");
        assert!(!super::desktop_run(None, false, false), "a run asking for none is not");
        assert!(!super::desktop_run(locked, true, false), "a commit's stage never is");
        assert!(
            !super::desktop_run(locked, false, true),
            "a light run a critical request rerouted goes back to its wait"
        );
    }

    #[test]
    fn only_a_locked_desktop_run_waits_in_the_desktop_queue() {
        use gate_router::desktop::DesktopMode;
        let locked = Some(DesktopMode::Locked);
        assert!(super::locked_desktop_run(locked, false, false), "a locked desktop run queues");
        assert!(
            !super::locked_desktop_run(Some(DesktopMode::Session), false, false),
            "a session run never does"
        );
        assert!(
            !super::locked_desktop_run(Some(DesktopMode::Hidden), false, false),
            "a hidden run never does"
        );
        assert!(!super::locked_desktop_run(None, false, false), "a run asking for no desktop never does");
        assert!(!super::locked_desktop_run(locked, true, false), "a commit's stage never does");
        assert!(!super::locked_desktop_run(locked, false, true), "a rerouted light run never does");
    }

    #[test]
    fn a_desktop_runs_queue_and_key_waits_together_spend_its_remote_budget() {
        let mut request = crate::wait::scratch::request(Slot::Heavy);
        request.timeout = gate_args::Ceiling::Given(900);
        let walk = super::Walk::after_key(Duration::from_secs(300), Duration::from_secs(100), true);
        assert_eq!(walk.waited, Duration::from_secs(400), "the queue wait and the key wait add up");
        assert_eq!(
            super::remote_left(&request, true, false, walk.waited),
            Duration::from_secs(500),
            "the queue, key and slot waits share the ceiling"
        );
        let other = super::Walk::after_key(Duration::from_secs(300), Duration::from_secs(100), false);
        assert_eq!(other.waited, Duration::ZERO, "any other run's remote budget starts whole");
    }

    #[test]
    fn a_lock_run_waits_its_ceiling_for_a_full_builder() {
        let mut request = crate::wait::scratch::request(Slot::Light);
        request.timeout = gate_args::Ceiling::Given(900);
        request.lock = Some("mac-signing".to_owned());
        let ceiling = Duration::from_mins(15);
        assert_eq!(
            crate::wait::remote_budget(&request, false),
            ceiling,
            "a --lock run waits for a full builder up to its ceiling, not 60 s"
        );
        assert_eq!(
            super::remote_left(&request, false, false, Duration::from_secs(100)),
            Duration::from_secs(800)
        );
        assert_eq!(
            super::key_limit(&request, false, false),
            ceiling,
            "and for its work folder's key the same"
        );
        assert!(super::waits_its_ceiling(&request, false, true), "even a light one");
        let walk = super::key_walk(&request, false, Duration::ZERO, Duration::from_secs(100));
        assert_eq!(walk.waited, Duration::from_secs(100), "its key wait spends the same budget");
        request.lock = None;
        assert_eq!(
            crate::wait::remote_budget(&request, false),
            crate::wait::REMOTE_LIMIT,
            "a run without one waits 60 s"
        );
        assert!(!super::wait::never_runs_here(&request, false), "and may run here");
    }

    #[test]
    fn a_godot_option_run_waits_its_ceiling_as_a_lock_run_does() {
        let mut request = crate::wait::scratch::request(Slot::Light);
        request.timeout = gate_args::Ceiling::Given(900);
        request.godot = Some("4.8.0".to_owned());
        let ceiling = Duration::from_mins(15);
        assert_eq!(crate::wait::remote_budget(&request, false), ceiling, "for a full builder");
        assert_eq!(super::key_limit(&request, false, false), ceiling, "for its work folder's key");
        assert!(super::waits_its_ceiling(&request, false, true), "even a light one");
        assert!(super::wait::never_runs_here(&request, false), "it never runs here");
        assert!(super::never_lent(&request), "nor on a parent's slot");
    }

    #[test]
    fn a_desktop_runs_key_bound_is_what_its_queue_wait_left_of_its_ceiling() {
        let mut request = crate::wait::scratch::request(Slot::Heavy);
        request.timeout = gate_args::Ceiling::Given(900);
        assert_eq!(
            super::key_bound(&request, true, true, Duration::from_secs(300)),
            Duration::from_secs(600),
            "the queue and key waits share the ceiling"
        );
        assert_eq!(
            super::key_bound(&request, true, true, Duration::from_secs(1000)),
            Duration::ZERO,
            "a queue wait past the ceiling leaves none"
        );
        assert_eq!(
            super::key_bound(&request, false, true, Duration::from_secs(300)),
            super::key_limit(&request, false, true),
            "any other run keeps its whole limit"
        );
    }

    #[test]
    fn a_patient_run_waits_out_a_warm_up_holding_its_key_and_any_other_run_goes_busy() {
        assert!(!super::warm_up_sends_busy(true, || true), "a patient run waits the warm-up out");
        assert!(super::warm_up_sends_busy(false, || true), "any other run goes busy at once");
        assert!(!super::warm_up_sends_busy(false, || false), "no warm-up holds the key");
    }

    #[test]
    fn a_desktop_runs_key_wait_spends_its_remote_budget() {
        let mut request = crate::wait::scratch::request(Slot::Heavy);
        request.timeout = gate_args::Ceiling::Given(900);
        let walk = super::Walk::after_key(Duration::ZERO, Duration::from_secs(100), true);
        assert_eq!(
            super::remote_left(&request, true, false, walk.waited),
            Duration::from_secs(800),
            "the key wait and the slot waits share the ceiling"
        );
        assert_eq!(
            super::remote_left(&request, true, true, walk.waited),
            Duration::ZERO,
            "a rerouted run never waits"
        );
    }

    #[test]
    fn a_non_desktop_runs_key_wait_leaves_its_remote_budget_whole() {
        let request = crate::wait::scratch::request(Slot::Heavy);
        let walk = super::Walk::after_key(Duration::ZERO, Duration::from_secs(100), false);
        assert_eq!(
            super::remote_left(&request, false, false, walk.waited),
            crate::wait::REMOTE_LIMIT,
            "any other run gets its whole 60 s after the key wait"
        );
    }

    #[test]
    fn a_desktop_runs_key_limit_is_its_ceiling_and_a_patient_runs_is_at_least_the_key_wait() {
        let mut request = crate::wait::scratch::request(Slot::Heavy);
        request.timeout = gate_args::Ceiling::Given(900);
        assert_eq!(
            super::key_limit(&request, false, true),
            Duration::from_mins(15),
            "a patient run waits up to its ceiling"
        );
        assert_eq!(
            super::key_limit(&request, true, true),
            Duration::from_mins(15),
            "a desktop run waits its ceiling"
        );
        assert_eq!(
            super::key_limit(&request, false, false),
            super::KEY_WAIT,
            "any other run waits the key wait"
        );
        request.test_seams.key_wait_ms = Some(250);
        assert_eq!(
            super::key_limit(&request, false, true),
            Duration::from_millis(250),
            "the seam wins for a patient run"
        );
        assert_eq!(
            super::key_limit(&request, false, false),
            Duration::from_millis(250),
            "the seam wins for any other run"
        );
    }

    #[test]
    fn a_heavy_run_with_a_short_ceiling_keeps_the_key_wait() {
        let mut request = crate::wait::scratch::request(Slot::Heavy);
        request.timeout = gate_args::Ceiling::Given(60);
        assert_eq!(
            super::key_limit(&request, false, true),
            super::KEY_WAIT,
            "a ceiling under the key wait keeps the key wait"
        );
    }

    #[test]
    fn a_heavy_run_waits_its_ceiling() {
        let request = crate::wait::scratch::request(Slot::Heavy);
        assert!(super::waits_its_ceiling(&request, false, false), "a heavy run waits its ceiling");
    }

    #[test]
    fn a_light_run_keeps_the_short_wait() {
        let request = crate::wait::scratch::request(Slot::Light);
        assert!(!super::waits_its_ceiling(&request, false, false), "a light run keeps the short wait");
    }

    #[test]
    fn a_commit_stage_keeps_the_short_wait() {
        let request = crate::wait::scratch::request(Slot::Heavy);
        assert!(!super::waits_its_ceiling(&request, false, true), "a commit's stage keeps the short wait");
    }

    #[test]
    fn a_desktop_run_waits_its_ceiling_whatever_its_slot() {
        let light = crate::wait::scratch::request(Slot::Light);
        let heavy = crate::wait::scratch::request(Slot::Heavy);
        assert!(super::waits_its_ceiling(&light, true, false), "a desktop light run waits its ceiling");
        assert!(super::waits_its_ceiling(&heavy, true, true), "a desktop commit stage waits its ceiling");
    }

    #[test]
    fn every_plan_unsets_an_inherited_checked_head_and_tree_and_only_a_set_one_reaches_the_command() {
        let inherited = Variables::from_process()
            .with("gate_stage_head", "inherited")
            .with("GATE_STAGE_TREE", "inherited")
            .with("KEPT", "1");

        let plain = super::Adjusted::NONE.applied(inherited);
        let given = super::Adjusted {
            withheld: &["KEPT"],
            set: &[("GATE_STAGE_HEAD", "h"), ("GATE_STAGE_TREE", "t")],
            quiet: false,
        }
        .applied(Variables::from_process().with("GATE_STAGE_HEAD", "inherited").with("KEPT", "1"));

        assert_eq!(
            (plain.get("GATE_STAGE_HEAD"), plain.get("GATE_STAGE_TREE")),
            (None, None),
            "inherited ones are unset"
        );
        assert_eq!(plain.get("KEPT").and_then(|value| value.to_str()), Some("1"), "others pass through");
        assert_eq!(
            given.get("GATE_STAGE_HEAD").and_then(|value| value.to_str()),
            Some("h"),
            "a set one replaces it"
        );
        assert_eq!(given.get("GATE_STAGE_TREE").and_then(|value| value.to_str()), Some("t"));
        assert!(!given.is_set("KEPT"), "a withheld one is unset");
    }

    /// The waits after a routed run's call ([`super::after_waits`]), driven by a client of the unit tests' own.
    #[cfg(feature = "test-seams")]
    mod waits {
        use std::collections::VecDeque;
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::time::{Duration, Instant, SystemTime};

        use gate_args::Slot;
        use gate_state::FallbackReason;
        use gate_win32::Interrupt;
        use gate_wire::build_version;
        use jiff::Timestamp;

        use crate::console::Console;
        use crate::installed;
        use crate::remote::drain::Drain;
        use crate::remote::{REFUSED, RemoteCall, RemoteClient, RemoteOutcome};
        use crate::run::{Behind, NotMine, Pending, PushWatch, SlotWait, after_waits, may_wait_for_push, nap};
        use crate::wait::scratch::{Scratch, request};

        /// A client each of whose calls began its run call and ended as `ended` makes it, and whose drain or slot poll
        /// raises the interrupt, as a Ctrl+C during the wait does, before it answers the same.
        struct BeganThenInterrupted {
            ended: fn() -> RemoteOutcome,
            interrupt: Interrupt,
        }

        impl RemoteClient for BeganThenInterrupted {
            fn run(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
                (self.ended)()
            }

            fn poll_drain(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
                self.interrupt.raise();
                (self.ended)()
            }
        }

        /// A refusal `full` of a call whose run call began.
        fn full_after_the_run_call() -> RemoteOutcome {
            RemoteOutcome {
                status: REFUSED,
                reason: Some(FallbackReason::Full),
                run_called: true,
                ..RemoteOutcome::default()
            }
        }

        /// The drain's refusal of a call whose run call began.
        fn drained_after_the_run_call() -> RemoteOutcome {
            let now = Timestamp::now().as_second();
            RemoteOutcome {
                status: REFUSED,
                draining: Some(Drain {
                    place: Some(1),
                    raised: now - 60,
                    lapses: now + 1800,
                }),
                run_called: true,
                ..RemoteOutcome::default()
            }
        }

        /// The call of a routed run of `HOST` under the scratch root `scratch`, logging to `log`, seeing `interrupt`.
        fn waiting_call<'a>(scratch: &'a Scratch, log: &'a Path, interrupt: Interrupt) -> RemoteCall<'a> {
            RemoteCall {
                commit_stage: false,
                cross_build: None,
                builder: &crate::test_support::HOST,
                key: "app-1a2b3c4d",
                lane: None,
                session: "0123456789abcdef0123456789abcdef",
                root: r"C:\no-such-worktree",
                root_id: gate_router::FolderId { volume: 0, file: [0; 16] },
                leaf: "app",
                siblings: Vec::new(),
                repo: "app",
                subfolder: "",
                words: &[],
                outputs: &[],
                outputs_withheld: false,
                bins_withheld: false,
                pre_restore: None,
                failure_outputs: &[],
                dropped_no_build: false,
                send: None,
                desktop: None,
                inputs: &[],
                user_tools: &[],
                log,
                timeout: 3600,
                usual: None,
                stall: 0,
                tail: 0,
                no_markers: false,
                bring_tracked: &[],
                lock: None,
                godot: None,
                env: &[],
                interrupt: Some(interrupt),
                state: &scratch.root.root,
                state_dir: scratch.path(),
                spare_folders: &[],
                warmth: crate::remote::Warmth::Unasked,
            }
        }

        #[test]
        fn a_ctrl_c_ending_a_full_or_drain_wait_after_the_run_call_began_still_lists_the_builder() {
            let scratch = Scratch::new("ctrl-c-after-run-call");
            let log = scratch.path().join("out.log");
            let interrupt = Interrupt::install().expect("the console handler is installed");
            let mut request = request(Slot::Heavy);
            request.test_seams.drain_poll_ms = Some(1);
            let call = waiting_call(&scratch, &log, interrupt);
            // The slot wait comes first: once the interrupt is raised, a refusal `full` waits no more, while a drain's
            // refusal still waits, and its first sleep meets the raised interrupt.
            for ended in [full_after_the_run_call as fn() -> RemoteOutcome, drained_after_the_run_call] {
                let mut client = BeganThenInterrupted { ended, interrupt };
                let (mut waited, mut run_called) = (Duration::ZERO, false);
                let wait = SlotWait {
                    request: &request,
                    left: Duration::from_secs(3600),
                    waited: &mut waited,
                    run_called: &mut run_called,
                    pending: None,
                };
                let mut console = Console::new();

                let behind = after_waits(&mut client, &call, ended(), wait, &mut console);

                assert!(behind.is_none(), "the Ctrl+C ends the wait");
                assert!(run_called, "the run call began, so the builder is listed: {:?}", ended());
            }
        }

        /// A client answering each run call and each drain or slot poll in turn from its lists, each answer raising
        /// the interrupt first when it says so, as a Ctrl+C during that call does.
        struct Scripted {
            runs: VecDeque<(RemoteOutcome, bool)>,
            polls: VecDeque<(RemoteOutcome, bool)>,
            interrupt: Interrupt,
        }

        impl Scripted {
            fn answer(&self, (outcome, raises): (RemoteOutcome, bool)) -> RemoteOutcome {
                if raises {
                    self.interrupt.raise();
                }
                outcome
            }
        }

        impl RemoteClient for Scripted {
            fn run(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
                let next = self.runs.pop_front().expect("a run call the test planned");
                self.answer(next)
            }

            fn poll_drain(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
                let next = self.polls.pop_front().expect("a poll the test planned");
                self.answer(next)
            }
        }

        /// A refusal `full`, by the box's run call when `run_called`, else by its preflight.
        fn full(run_called: bool) -> RemoteOutcome {
            RemoteOutcome {
                run_called,
                ..full_after_the_run_call()
            }
        }

        /// The drain's refusal, by the box's run call when `run_called`, else by its preflight.
        fn drained(run_called: bool) -> RemoteOutcome {
            RemoteOutcome {
                run_called,
                ..drained_after_the_run_call()
            }
        }

        /// Runs `after_waits` for `client` from its `first` outcome, a call its preflight refused; whether the wait
        /// ended by the Ctrl+C, and the flag `call_builder` reads to list the builder.
        fn waited(test: &str, first: RemoteOutcome, runs: Vec<(RemoteOutcome, bool)>, polls: Vec<(RemoteOutcome, bool)>) -> (bool, bool) {
            let scratch = Scratch::new(test);
            let log = scratch.path().join("out.log");
            let interrupt = Interrupt::install().expect("the console handler is installed");
            let mut request = request(Slot::Heavy);
            request.test_seams.drain_poll_ms = Some(1);
            let call = waiting_call(&scratch, &log, interrupt);
            let mut client = Scripted {
                runs: runs.into(),
                polls: polls.into(),
                interrupt,
            };
            let (mut waited, mut run_called) = (Duration::ZERO, false);
            let wait = SlotWait {
                request: &request,
                left: Duration::from_secs(3600),
                waited: &mut waited,
                run_called: &mut run_called,
                pending: None,
            };
            let behind = after_waits(&mut client, &call, first, wait, &mut Console::new());
            assert!(client.runs.is_empty() && client.polls.is_empty(), "every planned call was made");
            (behind.is_none(), run_called)
        }

        #[test]
        fn a_ctrl_c_ending_a_slot_wait_after_a_later_call_began_its_run_call_still_lists_the_builder() {
            // The preflight refuses full; the first poll passes, and the call after it is refused full at its run
            // call; a Ctrl+C during the second poll ends the wait.
            let (interrupted, run_called) = waited(
                "slot-wait-later-run-call",
                full(false),
                vec![(full(true), false)],
                vec![(RemoteOutcome::default(), false), (full(false), true)],
            );

            assert!(interrupted, "the Ctrl+C ends the wait");
            assert!(run_called, "a later call began its run call, so the builder is listed");
        }

        #[test]
        fn a_ctrl_c_ending_a_drain_wait_after_a_later_call_began_its_run_call_still_lists_the_builder() {
            // The preflight meets the drain; the first poll passes, and the drain refuses the call after it at its
            // run call; a Ctrl+C during the second poll ends the wait.
            let (interrupted, run_called) = waited(
                "drain-wait-later-run-call",
                drained(false),
                vec![(drained(true), false)],
                vec![(RemoteOutcome::default(), false), (drained(false), true)],
            );

            assert!(interrupted, "the Ctrl+C ends the wait");
            assert!(run_called, "a later call began its run call, so the builder is listed");
        }

        /// What a push-wait case's client does once it answered a poll, before the wait's next pass.
        enum Then {
            Nothing,
            /// Raises the interrupt, as a Ctrl+C during the poll does.
            Raise,
            /// Removes the marker, as `gate push` clears it.
            Remove,
            /// Writes the marker again holding this text.
            Write(&'static str),
            /// Dates the marker's last write 11 minutes back.
            Age,
        }

        /// A client answering each run call from its list, and each poll from its list then doing what the poll's
        /// [`Then`] says to the marker at `marker`.
        struct PushScripted {
            runs: VecDeque<RemoteOutcome>,
            polls: VecDeque<(RemoteOutcome, Then)>,
            marker: PathBuf,
            interrupt: Interrupt,
        }

        impl RemoteClient for PushScripted {
            fn run(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
                self.runs.pop_front().expect("a run call the test planned")
            }

            fn poll_drain(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
                let (outcome, then) = self.polls.pop_front().expect("a poll the test planned");
                match then {
                    Then::Nothing => {}
                    Then::Raise => self.interrupt.raise(),
                    Then::Remove => fs::remove_file(&self.marker).expect("the marker can be removed"),
                    Then::Write(text) => fs::write(&self.marker, text).expect("the marker can be written"),
                    Then::Age => aged(&self.marker, SystemTime::now() - Duration::from_mins(11)),
                }
                outcome
            }
        }

        /// Sets the last write of `marker` to `at`.
        fn aged(marker: &Path, at: SystemTime) {
            fs::File::options()
                .write(true)
                .open(marker)
                .and_then(|file| file.set_modified(at))
                .expect("the marker's last write can be set");
        }

        /// A refusal `version` by the builder's preflight, the builder saying it runs `theirs`.
        fn version_refused(theirs: &str) -> RemoteOutcome {
            RemoteOutcome {
                status: REFUSED,
                reason: Some(FallbackReason::Version),
                other_build: Some(theirs.to_owned()),
                ..RemoteOutcome::default()
            }
        }

        /// A refusal of the builder's preflight for `reason`, with no build named.
        fn refused(reason: FallbackReason) -> RemoteOutcome {
            RemoteOutcome {
                status: REFUSED,
                reason: Some(reason),
                ..RemoteOutcome::default()
            }
        }

        /// A call that passed and began its run call.
        fn ran() -> RemoteOutcome {
            RemoteOutcome {
                run_called: true,
                ..RemoteOutcome::default()
            }
        }

        /// What a push-wait case ended with: the waits' outcome, the time counted into the remote waits, the flag
        /// `call_builder` reads to list the builder, the notes said, whether every planned call was made, and the
        /// marker's path.
        struct Pushed {
            behind: Option<Behind>,
            waited: Duration,
            run_called: bool,
            notes: Vec<String>,
            all_called: bool,
            marker: PathBuf,
        }

        /// This build's marker text, as the install writes it.
        fn mine() -> String {
            format!("{}\n", build_version())
        }

        /// How a push-wait case starts: the marker's text (none written when `None`) and its last write when set; whether
        /// the run waits on it at all (its `pending` path); the first call's outcome; and whether a Ctrl+C was raised
        /// before the waits.
        struct Start {
            marker: Option<String>,
            written: Option<SystemTime>,
            waits: bool,
            first: RemoteOutcome,
            raised: bool,
        }

        impl Start {
            /// This build's fresh marker, waited on, from a refusal `version` naming `0.0.0-first`.
            fn mine() -> Start {
                Start {
                    marker: Some(mine()),
                    written: None,
                    waits: true,
                    first: version_refused("0.0.0-first"),
                    raised: false,
                }
            }
        }

        /// Runs `after_waits` as `start` says, the marker in the case's own scratch folder, the client answering `runs`
        /// and `polls` in turn.
        fn pushed(test: &str, start: Start, (runs, polls): (Vec<RemoteOutcome>, Vec<(RemoteOutcome, Then)>)) -> Pushed {
            let scratch = Scratch::new(test);
            let log = scratch.path().join("out.log");
            let marker = scratch.path().join("push-pending");
            if let Some(text) = &start.marker {
                fs::write(&marker, text).expect("the marker can be written");
            }
            if let Some(at) = start.written {
                aged(&marker, at);
            }
            let interrupt = Interrupt::install().expect("the console handler is installed");
            if start.raised {
                interrupt.raise();
            }
            let mut request = request(Slot::Heavy);
            request.test_seams.drain_poll_ms = Some(1);
            let call = waiting_call(&scratch, &log, interrupt);
            let mut client = PushScripted {
                runs: runs.into(),
                polls: polls.into(),
                marker: marker.clone(),
                interrupt,
            };
            let (mut waited, mut run_called) = (Duration::ZERO, false);
            let wait = SlotWait {
                request: &request,
                left: Duration::from_secs(3600),
                waited: &mut waited,
                run_called: &mut run_called,
                pending: start.waits.then(|| marker.clone()),
            };
            let mut console = Console::new();
            let behind = after_waits(&mut client, &call, start.first, wait, &mut console);
            let all_called = client.runs.is_empty() && client.polls.is_empty();
            Pushed {
                behind,
                waited,
                run_called,
                notes: console.take_notes(),
                all_called,
                marker,
            }
        }

        /// The line a run says as it starts to wait for the push to bring the unit tests' builder to this build.
        fn waiting_line() -> String {
            format!(
                "gate: waiting for the pending gate push to bring the builder {} to gate {}",
                crate::test_support::HOST.alias,
                build_version()
            )
        }

        /// How many of `notes` are `line`.
        fn said(notes: &[String], line: &str) -> usize {
            notes.iter().filter(|note| *note == line).count()
        }

        /// The line a run says as it stops waiting for the push for `why`.
        fn stopped_line(why: &str) -> String {
            format!("gate: stopped waiting for the builder {}: {why}", crate::test_support::HOST.alias)
        }

        #[test]
        fn a_version_refusal_with_a_fresh_marker_of_this_build_waits_and_runs_once_the_poll_passes() {
            let pushed = pushed(
                "push-wait-passes",
                Start::mine(),
                (vec![ran()], vec![(RemoteOutcome::default(), Then::Nothing)]),
            );

            assert!(pushed.all_called, "the poll, then the builder called again");
            let behind = pushed.behind.expect("no Ctrl+C");
            assert_eq!(behind.outcome.fallback(), None, "the call after the poll is the outcome");
            assert!(behind.admitted.is_some(), "the builder admitted the run at that call");
            assert!(pushed.run_called, "the call after the wait began its run call, so the builder is listed");
            assert_eq!(said(&pushed.notes, &waiting_line()), 1, "{:?}", pushed.notes);
            assert_eq!(pushed.waited, Duration::ZERO, "the push wait counts into no remote budget");
        }

        #[test]
        fn a_version_refusal_with_no_build_waits_for_the_push_too() {
            // A builder whose gate.exe is missing for a moment while it is pushed answers with no gate box: a version
            // refusal that names no build.
            let start = Start {
                first: refused(FallbackReason::Version),
                ..Start::mine()
            };
            let pushed = pushed(
                "push-wait-no-box-first",
                start,
                (vec![ran()], vec![(RemoteOutcome::default(), Then::Nothing)]),
            );

            assert!(pushed.all_called, "the run waited, polled and called the builder again");
            assert_eq!(pushed.behind.expect("no Ctrl+C").outcome.fallback(), None);
            assert_eq!(said(&pushed.notes, &waiting_line()), 1, "{:?}", pushed.notes);
        }

        #[test]
        fn a_version_poll_keeps_the_push_wait() {
            let pushed = pushed(
                "push-wait-version-poll",
                Start::mine(),
                (
                    vec![ran()],
                    vec![
                        (version_refused("0.0.0-other"), Then::Nothing),
                        (refused(FallbackReason::Version), Then::Nothing),
                        (RemoteOutcome::default(), Then::Nothing),
                    ],
                ),
            );

            assert!(pushed.all_called, "every version poll kept the wait, the passing one ended it");
            let behind = pushed.behind.expect("no Ctrl+C");
            assert_eq!(behind.outcome.fallback(), None);
            assert_eq!(said(&pushed.notes, &waiting_line()), 1, "one wait: {:?}", pushed.notes);
        }

        #[test]
        fn a_draining_poll_during_the_push_wait_waits_behind_the_drain() {
            let pushed = pushed(
                "push-wait-drain",
                Start::mine(),
                (
                    vec![ran()],
                    vec![(drained(false), Then::Nothing), (RemoteOutcome::default(), Then::Nothing)],
                ),
            );

            assert!(pushed.all_called, "the drain's poll, then its own poll and the call");
            let behind = pushed.behind.expect("no Ctrl+C");
            assert_eq!(behind.outcome.fallback(), None);
            assert!(
                pushed.notes.iter().any(|note| note.starts_with("gate: waiting behind the builder drain")),
                "{:?}",
                pushed.notes
            );
        }

        #[test]
        fn a_full_poll_during_the_push_wait_calls_the_builder_again() {
            let pushed = pushed("push-wait-full", Start::mine(), (vec![ran()], vec![(full(false), Then::Nothing)]));

            assert!(pushed.all_called, "the full poll ends the push wait and the builder is called again");
            assert_eq!(pushed.behind.expect("no Ctrl+C").outcome.fallback(), None);
        }

        #[test]
        fn an_unreachable_or_other_refused_poll_calls_the_builder_again() {
            for reason in [FallbackReason::Unreachable, FallbackReason::Busy, FallbackReason::Tools] {
                let pushed = pushed(
                    &format!("push-wait-other-{reason:?}"),
                    Start::mine(),
                    (vec![refused(reason)], vec![(refused(reason), Then::Nothing)]),
                );

                assert!(pushed.all_called, "{reason:?}: the poll ends the wait and the builder is called again");
                let behind = pushed.behind.expect("no Ctrl+C");
                assert_eq!(behind.outcome.fallback(), Some(reason), "the call's own refusal is the outcome");
            }
            // A poll whose call ended with a status and no reason is never the outcome either.
            let status = RemoteOutcome {
                status: 1,
                ..RemoteOutcome::default()
            };
            let pushed = pushed("push-wait-status-poll", Start::mine(), (vec![ran()], vec![(status, Then::Nothing)]));
            assert!(pushed.all_called);
            assert_eq!(
                pushed.behind.expect("no Ctrl+C").outcome.status,
                0,
                "the call after the poll is the outcome"
            );
        }

        #[test]
        fn a_marker_gone_mid_wait_calls_the_builder_once_more_and_goes_on_with_that_refusal() {
            let pushed = pushed(
                "push-wait-gone",
                Start::mine(),
                (vec![version_refused("0.0.0-again")], vec![(version_refused("0.0.0-other"), Then::Remove)]),
            );

            assert!(pushed.all_called, "one poll, then the builder called once more");
            let behind = pushed.behind.expect("no Ctrl+C");
            assert_eq!(
                behind.outcome.other_build.as_deref(),
                Some("0.0.0-again"),
                "the refusal of the call after the wait goes on, not the first"
            );
            assert_eq!(
                said(&pushed.notes, &stopped_line("the push is no longer pending")),
                1,
                "{:?}",
                pushed.notes
            );
            assert_eq!(said(&pushed.notes, &waiting_line()), 1, "no second wait: {:?}", pushed.notes);
        }

        #[test]
        fn a_marker_of_another_build_or_stale_mid_wait_calls_the_builder_once_more() {
            for (name, then, why) in [
                ("other", Then::Write("0.0.0-later\n"), "a later install is pending, gate 0.0.0-later"),
                ("stale", Then::Age, "the pending push is over 10 minutes old"),
            ] {
                let pushed = pushed(
                    &format!("push-wait-{name}"),
                    Start::mine(),
                    (vec![version_refused("0.0.0-again")], vec![(version_refused("0.0.0-other"), then)]),
                );

                assert!(pushed.all_called, "{name}");
                let behind = pushed.behind.expect("no Ctrl+C");
                assert_eq!(behind.outcome.other_build.as_deref(), Some("0.0.0-again"), "{name}");
                assert_eq!(said(&pushed.notes, &stopped_line(why)), 1, "{name}: {:?}", pushed.notes);
            }
        }

        #[test]
        fn a_marker_that_cannot_be_read_mid_wait_stops_it_and_says_so_to_the_log_once() {
            // The marker turns malformed after the first poll: the wait stops, the builder is called once more, and its
            // version refusal is judged against the same unreadable marker, said only the first time.
            let pushed = pushed(
                "push-wait-unreadable",
                Start::mine(),
                (
                    vec![version_refused("0.0.0-again")],
                    vec![(version_refused("0.0.0-other"), Then::Write("two\nlines\n"))],
                ),
            );

            assert!(pushed.all_called);
            let behind = pushed.behind.expect("no Ctrl+C");
            assert_eq!(behind.outcome.other_build.as_deref(), Some("0.0.0-again"));
            assert_eq!(
                said(&pushed.notes, &stopped_line("the push-pending marker cannot be read")),
                1,
                "{:?}",
                pushed.notes
            );
            let line = format!("gate: the push-pending marker {} is malformed", pushed.marker.display());
            assert_eq!(said(&pushed.notes, &line), 1, "said once for the wait: {:?}", pushed.notes);
        }

        #[test]
        fn a_ctrl_c_during_the_push_wait_ends_it() {
            // The Ctrl+C comes during a poll that passed: only the check after the poll keeps the run from calling the
            // builder again, which this client has no answer for.
            let pushed = pushed(
                "push-wait-ctrl-c",
                Start::mine(),
                (Vec::new(), vec![(RemoteOutcome::default(), Then::Raise)]),
            );

            assert!(pushed.all_called);
            assert!(pushed.behind.is_none(), "the Ctrl+C ends the wait");
        }

        #[test]
        fn a_ctrl_c_raised_before_the_refusal_takes_no_push_wait() {
            let start = Start {
                raised: true,
                ..Start::mine()
            };

            let pushed = pushed("push-wait-raised-before", start, (Vec::new(), Vec::new()));

            let behind = pushed.behind.expect("the refusal is the outcome, as with no wait");
            assert_eq!(behind.outcome.other_build.as_deref(), Some("0.0.0-first"));
            assert_eq!(said(&pushed.notes, &waiting_line()), 0, "{:?}", pushed.notes);
        }

        #[test]
        fn a_version_refusal_after_the_push_wait_admitted_waits_again_under_the_same_deadline() {
            let pushed = pushed(
                "push-wait-again",
                Start::mine(),
                (
                    vec![version_refused("0.0.0-back"), ran()],
                    vec![(RemoteOutcome::default(), Then::Nothing), (RemoteOutcome::default(), Then::Nothing)],
                ),
            );

            assert!(pushed.all_called, "two waits, each ended by a poll and a call");
            assert_eq!(pushed.behind.expect("no Ctrl+C").outcome.fallback(), None);
            assert_eq!(said(&pushed.notes, &waiting_line()), 2, "{:?}", pushed.notes);

            // The same marker seen again keeps the deadline it was given when first seen, and is no longer the run's
            // once that deadline passed, however fresh its last write says it is.
            let scratch = Scratch::new("push-wait-deadline");
            let mut watch = PushWatch::new(scratch.path().join("push-pending"));
            let wall = SystemTime::now();
            let marker = installed::PushPending {
                version: build_version(),
                written: wall - Duration::from_mins(1),
            };
            let first = Instant::now();
            let mut console = Console::new();
            assert_eq!(watch.judge(Ok(Some(marker.clone())), (wall, first), &mut console), Pending::Mine);
            let deadline = watch.deadline().expect("a deadline");
            assert_eq!(deadline, first + Duration::from_mins(9), "the life left at first sight");
            let later = first + Duration::from_secs(30);
            assert_eq!(watch.judge(Ok(Some(marker.clone())), (wall, later), &mut console), Pending::Mine);
            assert_eq!(watch.deadline(), Some(deadline), "the same identity keeps its deadline");
            assert_eq!(
                watch.judge(Ok(Some(marker.clone())), (wall, deadline), &mut console),
                Pending::NotMine(NotMine::Stale),
                "past its deadline, the wall clock aside"
            );
            let rewritten = installed::PushPending { written: wall, ..marker };
            assert_eq!(watch.judge(Ok(Some(rewritten)), (wall, deadline), &mut console), Pending::Mine);
            assert_eq!(
                watch.deadline(),
                Some(deadline + Duration::from_mins(10)),
                "a rewrite is a new identity with a new deadline"
            );
        }

        #[test]
        fn a_push_wait_sleeps_a_poll_but_never_past_the_marker_s_deadline() {
            let now = Instant::now();
            let poll = Duration::from_secs(5);

            assert_eq!(nap(poll, None, now), poll, "no deadline seen yet");
            assert_eq!(nap(poll, Some(now + Duration::from_mins(1)), now), poll, "a deadline far off");
            assert_eq!(
                nap(poll, Some(now + Duration::from_secs(2)), now),
                Duration::from_secs(2),
                "cut short at the deadline"
            );
            assert_eq!(nap(poll, Some(now), now), Duration::ZERO, "the deadline is now");
            assert_eq!(nap(poll, Some(now), now + Duration::from_secs(1)), Duration::ZERO, "the deadline passed");
        }

        #[test]
        fn no_marker_or_a_stale_or_other_build_marker_takes_no_push_wait() {
            for (name, marker, written) in [
                ("none", None, None),
                ("stale", Some(mine()), Some(SystemTime::now() - Duration::from_mins(11))),
                ("other", Some("0.0.0-later\n".to_owned()), None),
                ("malformed", Some("two\nlines\n".to_owned()), None),
            ] {
                let start = Start {
                    marker,
                    written,
                    ..Start::mine()
                };

                let pushed = pushed(&format!("push-wait-none-{name}"), start, (Vec::new(), Vec::new()));

                assert!(pushed.all_called, "{name}");
                let behind = pushed.behind.expect("no Ctrl+C");
                assert_eq!(
                    behind.outcome.other_build.as_deref(),
                    Some("0.0.0-first"),
                    "{name}: the first refusal goes on"
                );
                assert!(behind.admitted.is_none(), "{name}");
                assert_eq!(said(&pushed.notes, &waiting_line()), 0, "{name}: {:?}", pushed.notes);
                if name == "malformed" {
                    let line = format!("gate: the push-pending marker {} is malformed", pushed.marker.display());
                    assert_eq!(said(&pushed.notes, &line), 1, "said to the log once: {:?}", pushed.notes);
                }
            }
        }

        #[test]
        fn a_run_with_no_pending_path_takes_no_push_wait() {
            let start = Start {
                waits: false,
                ..Start::mine()
            };

            let pushed = pushed("push-wait-no-path", start, (Vec::new(), Vec::new()));

            let behind = pushed.behind.expect("no Ctrl+C");
            assert_eq!(behind.outcome.other_build.as_deref(), Some("0.0.0-first"), "the refusal goes on as today");
            assert_eq!(said(&pushed.notes, &waiting_line()), 0, "{:?}", pushed.notes);
        }

        #[test]
        fn only_a_plain_routed_run_may_wait_for_a_push() {
            assert!(may_wait_for_push(false, false), "a plain routed run");
            assert!(!may_wait_for_push(true, false), "a commit's stage");
            assert!(!may_wait_for_push(false, true), "a rerouted held-back run");
        }
    }

    #[test]
    fn stale_folders_are_not_judged_by_a_glob_naming_tmp() {
        let outputs: Vec<String> = [".tmp/x.json", "bin/**", "**/.TMP/dumps/*.dmp", "src/.tmp/a.txt", "out/*.tmp"]
            .iter()
            .map(|glob| (*glob).to_owned())
            .collect();
        let mut expected = vec!["bin/**".to_owned(), "out/*.tmp".to_owned()];
        expected.extend(DEFAULT_OUTPUTS.iter().map(|glob| (*glob).to_owned()));
        assert_eq!(
            judging_globs(&outputs),
            expected,
            "every glob naming a .tmp folder is left out; the rest, and the defaults, judge"
        );
        assert_eq!(judging_globs(&[]), expected[2..], "the defaults judge a repo with no outputs");
    }

    #[test]
    fn a_drain_with_no_barrier_says_its_waiting_line_without_the_times() {
        let none = Drain {
            place: Some(3),
            raised: 0,
            lapses: 0,
        };
        assert_eq!(drain_waiting_line(none), "gate: waiting behind the builder drain; place 3 in line");
        assert_eq!(
            drain_waiting_line(Drain { place: None, ..none }),
            "gate: waiting behind the builder drain"
        );
        assert_eq!(
            drain_waiting_line(Drain {
                raised: 100,
                lapses: 1900,
                ..none
            }),
            "gate: waiting behind the builder drain (raised 00:01 UTC, lapses 00:31 UTC); place 3 in line"
        );
    }

    /// `count` caller pairs of distinct names.
    fn caller_pairs(count: usize) -> Vec<(String, String)> {
        (0..count).map(|index| (format!("V{index}"), "x".to_owned())).collect()
    }

    #[test]
    fn the_source_revision_pair_is_added_while_the_variables_stay_under_the_box_s_cap() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let under = caller_pairs(gate_args::MOST_ENV_NAMES - 1);
        let env = routed_env(&under, Some(sha));
        assert_eq!(env.len(), gate_args::MOST_ENV_NAMES, "the pair fills the last name");
        assert_eq!(env.last(), Some(&("SourceRevisionId".to_owned(), sha.to_owned())));

        let full = caller_pairs(gate_args::MOST_ENV_NAMES);
        assert_eq!(routed_env(&full, Some(sha)), full, "a full list goes unpinned");

        let big = vec![("BIG".to_owned(), "x".repeat(gate_args::MOST_ENV_BYTES - "BIG".len()))];
        assert_eq!(routed_env(&big, Some(sha)), big, "a list at the byte cap goes unpinned");
    }

    /// A remote claim of the work folder of `key`, started at `started`, whose usual run time is `p50` when one.
    fn claim_of(key: &str, started: Timestamp, p50: Option<f64>) -> Claim {
        let expected: Option<Map<String, Value>> = p50.map(|p50| [("p50".to_owned(), Value::from(p50))].into_iter().collect());
        Claim {
            kind: ClaimKind::Remote,
            index: 0,
            pid: 1,
            process_start: started,
            started,
            cwd: String::new(),
            command: String::new(),
            log: String::new(),
            timeout_seconds: 900.0,
            remote: Some(true),
            host: Some("builder".to_owned()),
            key: Some(key.to_owned()),
            reason: None,
            expected,
        }
    }

    #[test]
    fn the_key_wait_names_the_latest_claim_of_the_work_folder() {
        let base = Timestamp::from_second(1_792_000_000).expect("a timestamp");
        let later = Timestamp::from_second(base.as_second() + 5).expect("a timestamp");
        let claims = [
            claim_of("k", base, Some(600.0)),
            claim_of("k", later, Some(600.0)),
            claim_of("other", base, Some(600.0)),
        ];

        let found = holder_claim(&claims, "k").expect("a claim names the key");

        assert_eq!(found.started, later, "the latest claim of the key, not the first the folder lists");
        assert!(holder_claim(&claims, "none").is_none(), "no claim names the key");
    }

    #[test]
    fn the_key_wait_time_left_is_the_holders_usual_time_by_the_figure_rule() {
        let base = Timestamp::from_second(1_792_000_000).expect("a timestamp");
        let at = |seconds: i64| Timestamp::from_second(base.as_second() + seconds).expect("a timestamp");
        let claim = |p50: Option<f64>| claim_of("k", base, p50);

        assert!(key_wait_left(&claim(None), at(0)).is_none(), "a claim with no usual run time names none");
        assert!(
            key_wait_left(&claim(Some(10.0)), at(20)).is_none(),
            "at or past the usual, the line leaves the time left out"
        );
        assert_eq!(
            key_wait_left(&claim(Some(10.4)), at(10)),
            Some("1 s".to_owned()),
            "0.4 s left is never 0 s"
        );
        assert_eq!(
            key_wait_left(&claim(Some(100.5)), at(11)),
            Some("2 min".to_owned()),
            "89.5 s left is whole minutes"
        );
        assert_eq!(key_wait_left(&claim(Some(610.0)), at(10)), Some("10 min".to_owned()), "600 s left");
    }

    #[test]
    fn a_holder_ends_soon_only_inside_its_grace_and_the_ceiling() {
        let long = Duration::from_secs(600);

        assert!(!holder_ends_soon(None, long), "a holder with no usual is never waited for");
        assert!(holder_ends_soon(Some(10.0), long), "10 s left is inside the ceiling");
        assert!(holder_ends_soon(Some(0.0), long), "a holder at its usual end is inside its grace");
        assert!(holder_ends_soon(Some(-29.0), long), "29 s past its usual is inside the 30 s grace");
        assert!(!holder_ends_soon(Some(-30.0), long), "30 s past its usual is the grace's end");
        assert!(!holder_ends_soon(Some(-31.0), long), "31 s past its usual is past the grace");
        assert!(holder_ends_soon(Some(570.0), long), "570 s left plus the grace is the ceiling");
        assert!(!holder_ends_soon(Some(571.0), long), "571 s left plus the grace passes the ceiling");
        assert!(
            !holder_ends_soon(Some(50.0), Duration::from_secs(60)),
            "50 s left plus the grace passes a 60 s ceiling"
        );
    }

    #[test]
    fn the_past_bound_line_says_the_time_left_only_while_some_is() {
        let past = "gate: waiting past the work folder wait on builder: the run holding it is past its usual time";

        assert_eq!(
            past_bound_line("builder", Some(10.0)),
            "gate: waiting past the work folder wait on builder: the run holding it usually ends in about 10 s",
            "10 s left is said by the figure rule"
        );
        assert_eq!(past_bound_line("builder", Some(0.0)), past, "none left at the usual's end");
        assert_eq!(past_bound_line("builder", Some(-5.0)), past, "past the usual");
        assert_eq!(past_bound_line("builder", None), past, "no usual read");
    }

    #[test]
    fn the_key_wait_line_says_the_time_left_only_when_there_is_one() {
        let line = "gate: waiting for this worktree's work folder on builder, which another of its runs holds";

        assert_eq!(key_wait_line("builder", None), line);
        assert_eq!(key_wait_line("builder", Some("10 min".to_owned())), format!("{line} (about 10 min left)"));
    }

    #[test]
    fn only_a_passing_routed_run_that_brought_its_outputs_back_clears_the_record() {
        let outcome = |status, brought_back| RemoteOutcome {
            status,
            brought_back,
            ..RemoteOutcome::default()
        };

        assert!(
            brought_everything_back(&outcome(0, Some(true))),
            "a passing run that brought everything back"
        );
        assert!(
            !brought_everything_back(&outcome(1, Some(true))),
            "a run whose status was forced to fail after a complete install"
        );
        assert!(!brought_everything_back(&outcome(0, Some(false))), "outputs not brought back");
        assert!(!brought_everything_back(&outcome(0, None)), "a client that cannot tell");
    }

    /// Ends that note the pids of the processes outside the job each terminate is given, whose look finds nothing more
    /// than it is given, and whose command has exited 0.
    struct Noted<'a>(&'a RefCell<Vec<Vec<u32>>>);

    impl Ends for Noted<'_> {
        fn look(&self, earlier: Found) -> Found {
            earlier
        }

        fn terminate(&self, _status: u32, _wait: Duration, earlier: Found) -> io::Result<Reached> {
            self.0.borrow_mut().push(earlier.pids());
            Ok(Reached {
                ended: Vec::new(),
                problems: Vec::new(),
            })
        }

        fn wait(&self, _timeout: Duration) -> io::Result<Option<u32>> {
            Ok(Some(0))
        }
    }

    #[test]
    fn a_stall_ceiling_or_backstop_kill_passes_the_records_to_terminate() {
        let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

        kill(&Noted(&terminated), Some(&recorded), 3, &mut Console::new());

        assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
    }

    #[test]
    fn a_ctrl_c_passes_the_records_to_terminate() {
        let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

        let exited = interrupted(&Noted(&terminated), Some(&recorded), &mut Console::new());

        assert_eq!(exited, 0, "the command's own status");
        assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
    }

    #[test]
    fn a_gate_failure_passes_the_records_to_terminate() {
        let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

        stop(&Noted(&terminated), Some(&recorded), &mut Console::new());

        assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
    }

    #[test]
    fn the_stopper_on_a_panic_passes_the_records_to_terminate() {
        let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

        drop(Stopper {
            ends: Noted(&terminated),
            recorded: &recorded,
            armed: true,
        });

        assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
    }

    #[test]
    fn a_gate_failure_after_the_command_s_own_exit_passes_no_records() {
        let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));
        let killed = Watched::Killed {
            line: String::new(),
            hint: None,
            processes: 1,
            diagnostics: Vec::new(),
            capture: None,
        };

        stop(
            &Noted(&terminated),
            records_after(&Watched::Exited(0), Some(&recorded)),
            &mut Console::new(),
        );

        assert_eq!(
            terminated.into_inner(),
            vec![Vec::<u32>::new()],
            "a normal exit leaves what it leaves running"
        );
        assert!(records_after(&killed, Some(&recorded)).is_some(), "a kill keeps them");
        assert!(records_after(&Watched::Interrupted, Some(&recorded)).is_some(), "a Ctrl+C keeps them");
    }

    #[test]
    fn only_an_end_of_the_run_that_passes_the_records_looks_under_the_job_s_ended_members() {
        let recorded = recorded();
        let killed = Watched::Killed {
            line: String::new(),
            hint: None,
            processes: 1,
            diagnostics: Vec::new(),
            capture: None,
        };

        let after_exit = earlier(records_after(&Watched::Exited(0), Some(&recorded)));
        let after_kill = earlier(records_after(&killed, Some(&recorded)));
        let after_interrupt = earlier(records_after(&Watched::Interrupted, Some(&recorded)));

        assert!(!after_exit.reaches_departed(), "a gate failure after the command's own exit leaves them");
        assert!(after_kill.reaches_departed(), "a kill reaches them");
        assert!(after_interrupt.reaches_departed(), "a Ctrl+C reaches them");
    }

    /// What a watch recorded of member 1's process 2 outside the job, which started 3.
    fn recorded() -> RefCell<Recorded> {
        let process = |pid: u32, parent_pid: u32, second: i64| proc_table::ProcessInfo {
            pid,
            parent_pid,
            name: "pwsh.exe".to_owned(),
            command_line: None,
            created: jiff::Timestamp::from_second(1_790_000_000 + second).ok(),
        };
        let tree = proc_table::ProcessTree::new(vec![process(1, 0, 0), process(2, 1, 1), process(3, 2, 2)]);
        let look = Look {
            before: vec![1],
            after: vec![1],
            since: jiff::Timestamp::UNIX_EPOCH,
            tree: &tree,
            departed: Vec::new(),
        };
        let recorded = RefCell::new(Recorded::default());
        recorded.borrow_mut().record(look);
        recorded
    }

    #[test]
    fn a_kill_a_gate_failure_and_a_panic_reach_what_the_watch_recorded_parents_first() {
        let recorded = recorded();

        assert_eq!(earlier(Some(&recorded)).pids(), vec![2, 3]);
        assert_eq!(earlier(None).pids(), Vec::<u32>::new(), "no record is nothing");
        let writing = recorded.borrow_mut();
        assert_eq!(
            earlier(Some(&recorded)).pids(),
            Vec::<u32>::new(),
            "a record a sample is still writing is nothing, never a panic"
        );
        drop(writing);
    }

    #[test]
    fn only_a_run_neither_covered_nor_lent_takes_its_own_slot() {
        let parent = Parent {
            held: Slot::Light,
            pid: 4242,
            start_ms: 1,
            marker: "light:4242:1".to_owned(),
            unjudged: None,
            stand_in: false,
            commit: false,
        };
        let rows: [(&str, Nesting, bool, bool); 7] = [
            ("covered by its parent's slot", Nesting::Covered(parent.clone()), false, false),
            ("inside a box run, which takes no slot", Nesting::InBox, false, false),
            ("lent its light parent's slot", Nesting::Under(parent.clone()), true, false),
            ("under a parent whose slot does not cover it", Nesting::Under(parent), false, true),
            ("under no parent, here after a fallback or from the start", Nesting::Own, false, true),
            ("with an ignored marker", Nesting::Malformed("x".to_owned()), false, true),
            (
                "under a marker it does not run inside the command of",
                Nesting::Unbound {
                    marker: "light:4242:1".to_owned(),
                    pid: 4242,
                },
                false,
                true,
            ),
        ];
        for (name, nesting, lent, want) in rows {
            assert_eq!(takes_own_slot(&nesting, lent), want, "{name}");
        }
    }

    #[test]
    fn a_dropped_no_build_inside_a_box_run_builds_on_no_slot() {
        let reason = r"app/App.csproj has no obj\project.assets.json here";
        let parent = Parent {
            held: Slot::Light,
            pid: 4242,
            start_ms: 1,
            marker: "light:4242:1".to_owned(),
            unjudged: None,
            stand_in: false,
            commit: false,
        };
        assert_eq!(
            dropped_line(reason, None, true, Slot::Heavy),
            format!("gate: dropped --no-build: {reason}; building on no slot")
        );
        assert_eq!(
            dropped_line(reason, None, false, Slot::Heavy),
            format!("gate: dropped --no-build: {reason}; building on a heavy slot")
        );
        assert_eq!(
            dropped_line(reason, Some(&parent), false, Slot::Heavy),
            format!("gate: dropped --no-build: {reason}; building on the parent gate's light slot")
        );
    }

    const HOT: Cores = Cores {
        avg: 3.0,
        peak: 4.0,
        free: 12.0,
    };
    const COLD: Cores = Cores {
        avg: 0.5,
        peak: 1.0,
        free: 12.0,
    };

    /// A passed run here on its own `slot` slot for `wall_s` seconds, `paused_s` of them paused, with `cores`.
    fn judged(slot: Slot, wall_s: u64, paused_s: u64, cores: Cores) -> Judged {
        Judged {
            passed: true,
            own_slot: true,
            slot,
            commit: false,
            timing: Some(Timing {
                wall: Duration::from_secs(wall_s),
                adjusted: Some(1.0),
                paused: Duration::from_secs(paused_s),
                cores: Some(cores),
                nested_took_slot: false,
            }),
        }
    }

    #[test]
    fn the_cores_line_is_said_only_for_a_misfit_of_a_judged_run() {
        let hot = judged(Slot::Light, 12, 0, HOT);
        let nested = Judged {
            timing: hot.timing.map(|timing| Timing {
                nested_took_slot: true,
                ..timing
            }),
            ..hot
        };
        let commit = |judged: Judged| Judged { commit: true, ..judged };
        let rows: [(&str, Judged, Option<&str>); 15] = [
            ("failed", Judged { passed: false, ..hot }, None),
            ("routed", Judged { timing: None, ..hot }, None),
            ("not on its own slot", Judged { own_slot: false, ..hot }, None),
            ("critical", judged(Slot::Critical, 12, 0, HOT), None),
            ("under 10 s unpaused", judged(Slot::Light, 12, 3, HOT), None),
            ("a gate under it took a slot", nested, None),
            ("hot", hot, Some("on a light slot")),
            ("cold", judged(Slot::Heavy, 10, 0, COLD), Some("on a heavy slot")),
            ("fitted", judged(Slot::Heavy, 12, 0, HOT), None),
            ("no slot, busy", judged(Slot::None, 12, 0, HOT), Some("on no slot")),
            ("no slot, quiet", judged(Slot::None, 12, 0, COLD), None),
            ("a hot commit", commit(hot), Some("the commit's hooks used 3.0 cores")),
            (
                "a cold commit",
                commit(judged(Slot::Heavy, 10, 0, COLD)),
                Some("hooks that keep under 1.5 busy fit on --slot light"),
            ),
            ("a fitted commit", commit(judged(Slot::Heavy, 12, 0, HOT)), None),
            ("a commit under 10 s unpaused", commit(judged(Slot::Light, 12, 3, HOT)), None),
        ];
        for (name, judged, want) in rows {
            let line = cores_hint_for(judged);
            match want {
                Some(part) => assert!(line.as_deref().is_some_and(|line| line.contains(part)), "{name}: {line:?}"),
                None => assert_eq!(line, None, "{name}"),
            }
        }
    }

    #[test]
    fn the_cores_line_says_each_misfit_with_its_rounding() {
        let hot = Cores {
            avg: 7.44,
            peak: 14.6,
            free: 9.26,
        };
        assert_eq!(
            cores_line(hot, Hint::Hot, false),
            "gate: used 7.4 cores on average (peak 15, 9.3 free) on a light slot; work that keeps more than 2 busy belongs on heavy"
        );
        assert_eq!(
            cores_line(hot, Hint::Hot, true),
            concat!(
                "gate: the commit's hooks used 7.4 cores on average (peak 15, 9.3 free) on a light slot; ",
                "hooks that keep more than 2 busy belong on --slot heavy"
            )
        );
        let cold = Cores {
            avg: 0.04,
            peak: 0.5,
            free: 12.0,
        };
        assert_eq!(
            cores_line(cold, Hint::Cold, false),
            "gate: used 0.0 cores on average (peak 0, 12.0 free) on a heavy slot; work that keeps under 1.5 busy fits on light"
        );
        assert_eq!(
            cores_line(cold, Hint::Cold, true),
            concat!(
                "gate: the commit's hooks used 0.0 cores on average (peak 0, 12.0 free) on a heavy slot; ",
                "hooks that keep under 1.5 busy fit on --slot light"
            )
        );
        let busy = Cores {
            avg: 1.54,
            peak: 2.5,
            free: 3.0,
        };
        assert_eq!(
            cores_line(busy, Hint::Busy, false),
            "gate: used 1.5 cores on average (peak 2) on no slot; work that keeps 1.5 or more busy belongs on light or heavy"
        );
    }

    /// A `Pass::Here` of a run of `wall_s` wall seconds and `adjusted` load-adjusted seconds, `None` once the sampler
    /// has failed.
    fn here(wall_s: f64, adjusted: Option<f64>) -> Pass<'static> {
        Pass::Here(Timing {
            wall: Duration::from_secs_f64(wall_s),
            adjusted,
            paused: Duration::ZERO,
            cores: None,
            nested_took_slot: false,
        })
    }

    #[test]
    fn a_release_s_wall_seconds_leave_the_paused_time_out() {
        let wall_seconds = |wall_s: u64, paused_s: u64| {
            let timing = Timing {
                wall: Duration::from_secs(wall_s),
                adjusted: None,
                paused: Duration::from_secs(paused_s),
                cores: None,
                nested_took_slot: false,
            };
            run_facts(timing, Verdict::Passed).wall_seconds
        };
        assert!((wall_seconds(20, 0) - 20.0).abs() < 1e-9, "nothing paused");
        assert!((wall_seconds(20, 12) - 8.0).abs() < 1e-9, "12 s of 20 s paused");
        assert!(wall_seconds(12, 20).abs() < 1e-9, "more paused than ran is no time, not a wrap");
    }

    #[test]
    fn a_passed_line_says_a_run_here_ran_past_a_ceiling_its_clock_reached() {
        let rows: [(&str, Pass<'_>, &str); 5] = [
            (
                "so far past the ceiling the kill could not have missed it",
                here(41.0, Some(41.0)),
                "gate: passed in 41 s (load-adjusted 41 s, past its ceiling of 1 s). Full output: out.log",
            ),
            (
                "at the ceiling, which the kill reaches at once",
                here(41.0, Some(1.0)),
                "gate: passed in 41 s (load-adjusted 1 s, past its ceiling of 1 s). Full output: out.log",
            ),
            (
                "under the ceiling",
                here(41.0, Some(0.4)),
                "gate: passed in 41 s (load-adjusted 0 s, ceiling 1 s). Full output: out.log",
            ),
            (
                "the sampler failed with the wall time past the ceiling",
                here(41.0, None),
                "gate: passed in 41 s (load-adjusted unknown: the sampler failed, past its ceiling of 1 s). Full output: out.log",
            ),
            (
                "the sampler failed with the wall time under the ceiling",
                here(0.4, None),
                "gate: passed in 0 s (load-adjusted unknown: the sampler failed, ceiling 1 s). Full output: out.log",
            ),
        ];
        for (name, pass, want) in rows {
            assert_eq!(passed_line(pass, 1, "out.log"), want, "{name}");
        }
    }

    #[test]
    fn a_passed_line_on_a_builder_splits_the_command_s_time_from_each_transfer_it_made() {
        let second = Duration::from_secs(1);
        let pushed = Split {
            command: Duration::from_millis(76_400),
            push: 224 * second,
            inputs: None,
            lfs: None,
            sent_build: None,
            sync_back: None,
            outputs: None,
        };
        let rows = [
            (
                "the push alone",
                pushed,
                Some(70.4),
                "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s). Full output: out.log",
            ),
            (
                "the outputs fetched",
                Split {
                    outputs: Some(Duration::from_millis(1_600)),
                    ..pushed
                },
                Some(70.4),
                "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, outputs 2 s). Full output: out.log",
            ),
            (
                "the inputs and the LFS content sent, in the order they ran",
                Split {
                    inputs: Some(2 * second),
                    lfs: Some(Duration::from_millis(4_400)),
                    ..pushed
                },
                Some(70.4),
                "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, inputs 2 s, lfs 4 s). \
                 Full output: out.log",
            ),
            (
                "the inputs and the PC's build sent, in the order they ran",
                Split {
                    inputs: Some(2 * second),
                    sent_build: Some(5 * second),
                    ..pushed
                },
                Some(70.4),
                "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, inputs 2 s, sent build 5 s). \
                 Full output: out.log",
            ),
            (
                "the sync-back and the outputs fetched, in the order they ran",
                Split {
                    sync_back: Some(3 * second),
                    outputs: Some(Duration::ZERO),
                    ..pushed
                },
                Some(70.4),
                "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, sync-back 3 s, outputs 0 s). \
                 Full output: out.log",
            ),
            (
                "the box's clock at the ceiling",
                pushed,
                Some(300.0),
                "gate: passed in 301 s on builder (load-adjusted 300 s, past its ceiling of 300 s; command 76 s, push 224 s). Full output: out.log",
            ),
            (
                "no figure from the box, the command's wall time under the ceiling",
                pushed,
                None,
                "gate: passed in 301 s on builder (load-adjusted unknown: the sampler failed, ceiling 300 s; command 76 s, push 224 s). \
                 Full output: out.log",
            ),
            (
                "no figure from the box, the command's wall time past the ceiling",
                Split {
                    command: 300 * second,
                    ..pushed
                },
                None,
                "gate: passed in 301 s on builder (load-adjusted unknown: the sampler failed, past its ceiling of 300 s; command 300 s, push \
                 224 s). Full output: out.log",
            ),
        ];
        for (name, split, adjusted, want) in rows {
            assert_eq!(
                passed_line(Pass::On("builder", 301 * second, split, adjusted), 300, "out.log"),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn a_log_reached_through_a_junction_into_the_state_root_is_inside_it() {
        let folder = crate::test_support::temp_dir().join(format!("gate-run-junction-{}", std::process::id()));
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("a folder left by an earlier run can be removed");
        }
        let state = folder.join("state");
        fs::create_dir_all(&state).expect("the state folder can be made");
        let link = folder.join("link");
        let made = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&link)
            .arg(&state)
            .output()
            .expect("cmd.exe runs");
        assert!(made.status.success(), "a junction needs no privilege: {made:?}");

        assert!(log_in_state_root(&link.join("x.log"), &state), "through the junction");
        assert!(log_in_state_root(&link.join("new").join("x.log"), &state), "into a folder not made yet");
        assert!(log_in_state_root(&folder.join("STATE").join("x.log"), &state), "in another case");
        assert!(
            !log_in_state_root(&folder.join("stateful.log"), &state),
            "a name that only starts the same"
        );
        assert!(!log_in_state_root(&folder.join("x.log"), &state), "beside the state folder");
        fs::remove_dir_all(&folder).expect("the test folder can be removed");
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test timestamp that does not parse must fail loudly")]
mod end_tests {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::io;
    use std::time::Duration;

    use jiff::Timestamp;
    use proc_table::{ProcessInfo, ProcessTree};

    use gate_state::{KernelObject, StateRoot};

    use super::{END_PASSES, EndPass, Endable, Origin, by_start, end_and_wait, in_passes, job_under_roots, opened_member, spared_gates};
    use crate::escaped::EMPTY_SNAPSHOT;

    /// `ERROR_ACCESS_DENIED`, as a refused terminate reports it.
    const ACCESS_DENIED: i32 = 5;

    /// A process a pass ends, which records each call made to it in `calls`: it refuses the terminate when `refuses`,
    /// and its waits see it ended when `ends`.
    struct Fake<'a> {
        pid: u32,
        refuses: bool,
        ends: bool,
        calls: &'a RefCell<Vec<String>>,
    }

    impl Endable for Fake<'_> {
        fn terminate(&self, _status: u32) -> io::Result<()> {
            self.calls.borrow_mut().push(format!("terminate {}", self.pid));
            if self.refuses {
                Err(io::Error::from_raw_os_error(ACCESS_DENIED))
            } else {
                Ok(())
            }
        }

        fn wait(&self, _timeout: Duration) -> io::Result<bool> {
            self.calls.borrow_mut().push(format!("wait {}", self.pid));
            Ok(self.ends)
        }
    }

    fn at(second: i64) -> Timestamp {
        Timestamp::from_second(1_791_900_000 + second).expect("a test timestamp is in range")
    }

    fn listed(pid: u32, parent_pid: u32, name: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid,
            name: name.to_owned(),
            command_line: None,
            created: Some(at(i64::from(pid))),
        }
    }

    #[expect(clippy::unnecessary_wraps, reason = "every pass a case fakes is one that ran")]
    fn pass(left: usize, problems: &[&str]) -> Result<EndPass, String> {
        Ok(EndPass {
            left,
            problems: problems.iter().map(|&problem| problem.to_owned()).collect(),
        })
    }

    #[test]
    fn an_empty_snapshot_spares_nothing_and_ends_nothing() {
        let mut problems = Vec::new();

        let spared = spared_gates(&[2, 3], &ProcessTree::new(Vec::new()), |_| Ok(None), &mut problems);

        assert_eq!(
            spared,
            Err(EMPTY_SNAPSHOT.to_owned()),
            "a pass with no snapshot fails before it ends anything"
        );
    }

    #[test]
    fn a_gate_is_spared_with_what_runs_under_it_and_in_its_job() {
        let tree = ProcessTree::new(vec![
            listed(1, 0, "fake-tool.exe"),
            listed(2, 1, "gate.exe"),
            listed(3, 2, "fake-tool.exe"),
            listed(4, 1, "VBCSCompiler.exe"),
        ]);
        let mut problems = Vec::new();

        let spared = spared_gates(&[2, 3, 4, 9], &tree, |gate| Ok((gate == 2).then(|| vec![3, 9])), &mut problems);

        assert_eq!(
            spared,
            Ok(HashSet::from([2, 3, 9])),
            "the gate, its child, and its job's orphan; not the server"
        );
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn a_gate_s_launcher_in_the_job_is_spared_with_it() {
        let tree = ProcessTree::new(vec![
            listed(1, 0, "fake-tool.exe"),
            listed(2, 1, "cmd.exe"),
            listed(3, 2, "gate.exe"),
            listed(4, 1, "fake-tool.exe"),
        ]);
        let mut problems = Vec::new();

        let spared = spared_gates(&[2, 3, 4], &tree, |_| Ok(None), &mut problems);

        assert_eq!(
            spared,
            Ok(HashSet::from([2, 3])),
            "the gate and its launcher in the job; not the command outside the job above them, nor the sibling leftover"
        );
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// What [`job_under_roots`] finds for the gate 7 under `root` among `jobs`, each a job name with the processes in
    /// it, or `None` for a name another object holds, which fails to open; and the names it looked up, in order.
    fn looked_up(root: &StateRoot, jobs: &[(&str, Option<Vec<u32>>)]) -> (Result<Option<Vec<u32>>, String>, Vec<String>) {
        let looked = RefCell::new(Vec::new());
        let found = job_under_roots(root, 7, |name| {
            looked.borrow_mut().push(name.to_owned());
            match jobs.iter().find(|(held, _)| *held == name) {
                None => Ok(None),
                Some((_, Some(inside))) => Ok(Some(inside.clone())),
                Some((_, None)) => Err(io::Error::other("the name is held by another object")),
            }
        });
        (found.map_err(|error| error.to_string()), looked.into_inner())
    }

    #[test]
    fn a_spared_gate_s_job_is_found_under_the_default_root() {
        let default_path = r"C:\Users\me\AppData\Local\gate\v1";
        let custom = StateRoot::new(r"D:\state", Some(default_path));
        let default = StateRoot::new(default_path, Some(default_path));
        let own = custom.object_name(KernelObject::Job { gate_pid: 7 });
        let under_default = r"Local\gate-job-7";

        assert_eq!(
            looked_up(&custom, &[(under_default, Some(vec![8]))]),
            (Ok(Some(vec![8])), vec![own.clone(), under_default.to_owned()]),
            "a nested gate under the default root has its job found"
        );
        assert_eq!(
            looked_up(&default, &[]),
            (Ok(None), vec![under_default.to_owned()]),
            "an ender under the default root looks once"
        );
        assert_eq!(
            looked_up(&custom, &[(&own, Some(vec![9])), (under_default, Some(vec![8]))]),
            (Ok(Some(vec![9])), vec![own.clone()]),
            "a job found under the ender's root is not looked for again"
        );
        assert_eq!(
            looked_up(&custom, &[(&own, None)]),
            (Err("the name is held by another object".to_owned()), vec![own.clone()]),
            "a failure under the ender's root is said, and the default root is not looked at"
        );
    }

    #[test]
    fn a_console_host_in_the_job_is_never_ended() {
        let tree = ProcessTree::new(vec![
            listed(1, 0, "fake-tool.exe"),
            listed(2, 1, "ConHost.exe"),
            listed(3, 1, "conhost.exe"),
            listed(4, 1, "VBCSCompiler.exe"),
        ]);
        let mut problems = Vec::new();

        let spared = spared_gates(
            &[2, 3, 4],
            &tree,
            |pid| Err(io::Error::other(format!("the job of {pid} was looked for"))),
            &mut problems,
        );

        assert_eq!(spared, Ok(HashSet::from([2, 3])), "each console host, in any letter case; not the server");
        assert!(
            problems.is_empty(),
            "a console host is no gate, so no job of its own is looked for: {problems:?}"
        );
    }

    #[test]
    fn a_console_host_name_is_compared_ascii_case_insensitively() {
        let tree = ProcessTree::new(vec![
            listed(1, 0, "fake-tool.exe"),
            listed(2, 1, "CONHOST.EXE"),
            listed(3, 1, "conho\u{17F}t.exe"),
            listed(4, 1, "GATE.EXE"),
        ]);
        let mut problems = Vec::new();

        let spared = spared_gates(&[2, 3, 4], &tree, |_| Ok(None), &mut problems);

        assert_eq!(
            spared,
            Ok(HashSet::from([2, 4])),
            "the console host and the gate in ASCII capitals; not a long s standing in for an s"
        );
    }

    #[test]
    fn a_refused_terminate_does_not_delay_the_others() {
        let calls = RefCell::new(Vec::new());
        let fake = |pid, refuses, ends| Fake {
            pid,
            refuses,
            ends,
            calls: &calls,
        };
        let doomed = [(7, fake(7, true, false)), (8, fake(8, false, true)), (9, fake(9, true, true))];
        let mut problems = Vec::new();

        end_and_wait(&doomed, &mut problems);

        assert_eq!(
            calls.into_inner(),
            ["terminate 7", "terminate 8", "terminate 9", "wait 7", "wait 8", "wait 9"],
            "every member is terminated before any is waited for"
        );
        assert_eq!(problems.len(), 1, "only the refusal of one still running is a problem: {problems:?}");
        assert!(
            problems.first().is_some_and(|problem| problem.starts_with("TerminateProcess(7) failed")),
            "{problems:?}"
        );
    }

    /// The member `pid` whose own handle reads its start as second `second` and its parent as `parent`.
    fn member(pid: u32, second: i64, parent: u32) -> ((u32, ()), Origin) {
        ((pid, ()), Origin { start: at(second), parent })
    }

    #[test]
    fn a_member_the_listing_lacks_is_passed_over() {
        let tree = ProcessTree::new(vec![listed(2, 0, "fake-tool.exe"), listed(3, 0, "fake-tool.exe")]);
        let starts = vec![member(2, 2, 0), member(3, 3, 0), member(4, 21, 0)];

        let found = by_start(starts, &tree);

        assert_eq!(found.ended, [(2, ()), (3, ())], "a pid the snapshot does not list is left running");
        assert_eq!(found.passed_over, 1);
    }

    #[test]
    fn a_member_whose_start_differs_from_the_listing_is_passed_over() {
        let mut unread = listed(4, 0, "fake-tool.exe");
        unread.created = None;
        let tree = ProcessTree::new(vec![listed(2, 0, "fake-tool.exe"), listed(3, 0, "fake-tool.exe"), unread]);
        let starts = vec![member(2, 2, 0), member(3, 20, 0), member(4, 4, 0)];

        let found = by_start(starts, &tree);

        assert_eq!(
            found.ended,
            [(2, ())],
            "a pid taken in the snapshot's tick by a process with another start is left running, as is one whose listed \
             start is unknown"
        );
        assert_eq!(found.passed_over, 2);
    }

    #[test]
    fn a_member_whose_parent_differs_from_the_listing_is_passed_over() {
        let tree = ProcessTree::new(vec![listed(2, 1, "fake-tool.exe"), listed(3, 1, "fake-tool.exe")]);
        let starts = vec![member(2, 2, 1), member(3, 3, 9)];

        let found = by_start(starts, &tree);

        assert_eq!(
            found.ended,
            [(2, ())],
            "a pid taken by a process with the listed start but another parent is left running"
        );
        assert_eq!(found.passed_over, 1);
    }

    #[test]
    fn a_pass_that_passes_over_a_new_member_is_followed_by_another() {
        let calls = RefCell::new(Vec::new());
        let tree = ProcessTree::new(vec![listed(2, 0, "fake-tool.exe")]);
        let mut listings = [vec![member(4, 21, 0)], vec![]].into_iter();

        let said = in_passes(|ending| {
            calls.borrow_mut().push(ending);
            let found = by_start(listings.next().expect("no more passes than planned"), &tree);
            pass(found.left(), &[])
        });

        assert_eq!(said, None, "the next pass found nothing left");
        assert_eq!(
            calls.into_inner(),
            [true, true],
            "a pass that only passed over a new member is followed by another"
        );
    }

    #[test]
    fn passes_at_the_cap_say_the_first_problem_with_the_count() {
        let said = in_passes(|_| pass(3, &["OpenProcess(7) failed", "OpenProcess(8) failed"]));

        assert_eq!(
            said,
            Some(format!(
                "3 of its processes still ran after {END_PASSES} passes; first: OpenProcess(7) failed"
            ))
        );
    }

    #[test]
    fn passes_go_on_while_each_finds_something_left_to_end() {
        let calls = RefCell::new(Vec::new());
        let mut left = [2, 1, 0].into_iter();

        let said = in_passes(|ending| {
            calls.borrow_mut().push(ending);
            pass(left.next().expect("no more passes than planned"), &[])
        });

        assert_eq!(said, None, "everything went, so nothing is said");
        assert_eq!(calls.into_inner(), [true, true, true]);
    }

    #[test]
    fn passes_stop_at_the_cap_and_say_how_many_processes_are_left() {
        let calls = RefCell::new(Vec::new());

        let said = in_passes(|ending| {
            calls.borrow_mut().push(ending);
            pass(3, &[])
        });

        assert_eq!(said, Some(format!("3 of its processes still ran after {END_PASSES} passes")));
        let mut expected = vec![true; END_PASSES];
        expected.push(false);
        assert_eq!(calls.into_inner(), expected, "five passes end, the last only counts");
    }

    #[test]
    fn a_pass_that_cannot_run_or_end_a_process_is_said_once() {
        let failed = in_passes(|_| Err::<EndPass, _>("the snapshot failed".to_owned()));
        let mut passes = [pass(1, &[]), pass(0, &["OpenProcess(7) failed", "OpenProcess(8) failed"])].into_iter();
        let unopened = in_passes(|_| passes.next().expect("two passes"));

        assert_eq!(failed, Some("the snapshot failed".to_owned()));
        assert_eq!(unopened, Some("OpenProcess(7) failed".to_owned()), "the first problem, once");
    }

    #[test]
    fn a_refused_terminate_that_lasts_to_the_cap_is_said_with_the_count() {
        let refusing = |ending: bool| {
            let refused: &[&str] = if ending { &["TerminateProcess(7) failed"] } else { &[] };
            pass(1, refused)
        };
        let mut left = [1; END_PASSES].into_iter().chain([0]);

        let lasting = in_passes(refusing);
        let gone_by_the_count = in_passes(|ending| {
            refusing(ending).map(|found| EndPass {
                left: left.next().expect("no more passes than planned"),
                ..found
            })
        });

        assert_eq!(
            lasting,
            Some(format!(
                "1 of its processes still ran after {END_PASSES} passes; first: TerminateProcess(7) failed"
            )),
            "the last ending pass's refusal, which only an ending pass can meet, is said with the count"
        );
        assert_eq!(gone_by_the_count, None, "a refused process gone by the counting pass is not said");
    }

    #[test]
    fn a_problem_of_an_earlier_pass_is_not_said_when_the_last_pass_found_none() {
        let mut passes = [pass(1, &["OpenProcess(7) failed"]), pass(0, &[])].into_iter();

        let said = in_passes(|_| passes.next().expect("two passes"));

        assert_eq!(said, None, "the process the first pass could not open had gone by the last");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a test that cannot make its job or start its member must fail loudly")]
    fn a_member_that_has_exited_is_not_opened_to_be_ended() {
        let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot is set"));
        let launch = gate_win32::Launch {
            application: system.join(r"System32\cmd.exe"),
            command_line: "cmd.exe /d /c exit 0".encode_utf16().collect(),
            directory: system,
            environment: gate_win32::EnvironmentBlock::new(std::env::vars_os()).expect("the block is built"),
            output: gate_win32::LaunchOutput::Piped,
            priority: None,
        };
        // Kill-on-close, so a failing case leaves nothing in it running.
        let job = gate_win32::Job::anonymous_kill_on_close().expect("the job is created");
        let running = launch
            .start_suspended()
            .expect("the member starts")
            .assign_and_resume(&job)
            .expect("the member is put in the job and resumed");
        // A hang guard, not a bound the case asserts on.
        assert_eq!(running.wait(Duration::from_secs(600)).expect("the member is waited for"), Some(0));

        // `running` holds the member's handle, as the gate holds its command's, so it still opens and still shows in the
        // job: the job's list names such a member for a while after its handle is signalled, longer than the run end's
        // passes on a busy machine.
        let opened = opened_member(&job, running.pid());

        assert!(
            matches!(opened, Ok(None)),
            "an exited member is nothing to end: {:?}",
            opened.map(|process| process.is_some())
        );
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot write its record must fail loudly")]
mod nothing_back_tests {
    use std::fs;

    use gate_router::build_settings;
    use gate_state::v1;

    use gate_state::StateRoot;

    use super::{remove_if_still_same, remove_nothing_back};
    use crate::console::Console;

    /// A record a build of another configuration rewrote after the clear was decided is kept; one that still stands
    /// for the clearing build's settings is removed.
    #[test]
    fn a_nothing_back_record_rewritten_since_the_clear_was_decided_is_kept() {
        let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-recheck-{}", std::process::id()));
        fs::create_dir_all(&folder).expect("the folder can be made");
        let path = folder.join("k.nothing-back");
        let record = v1::NothingBackRecord {
            host: "builder".to_owned(),
            configuration: Some("Debug".to_owned()),
            framework: None,
            runtime: None,
            built: Vec::new(),
        };
        v1::write_nothing_back(&path, &record).expect("the record can be written");
        let settings = |configuration: &str| build_settings(&["dotnet", "build", "-c", configuration].map(str::to_owned));

        remove_if_still_same(&path, &settings("Release"), &mut Console::new());
        let kept = path.exists();
        remove_if_still_same(&path, &settings("Debug"), &mut Console::new());

        assert!(kept, "a record of another configuration is kept");
        assert!(!path.exists(), "a record of the same settings is removed");
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }

    /// The clear both nothing-back sites make under the records lock: decided against a Release record, it keeps the
    /// Debug record another run wrote since.
    #[test]
    fn a_nothing_back_clear_decided_before_a_rewrite_keeps_the_rewritten_record() {
        let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-clear-{}", std::process::id()));
        fs::create_dir_all(&folder).expect("the folder can be made");
        let state = StateRoot::new(&folder.to_string_lossy(), None);
        let path = folder.join("k.nothing-back");
        let record = v1::NothingBackRecord {
            host: "builder".to_owned(),
            configuration: Some("Debug".to_owned()),
            framework: None,
            runtime: None,
            built: Vec::new(),
        };
        v1::write_nothing_back(&path, &record).expect("the record can be written");
        let release = build_settings(&["dotnet", "build", "-c", "Release"].map(str::to_owned));

        remove_nothing_back(&state, (&path, "k"), &release, &mut Console::new());

        assert!(path.exists(), "the record rewritten since the clear was decided is kept");
        fs::remove_dir_all(&folder).expect("the folder can be removed");
    }
}
