//! `gate run`: a log inside the state root refused, the parent gate's slot marker read and a critical gate under a heavy
//! or light one refused, a gate under an orphaned script refused, the program found and the words written into its
//! command line, a batch word refused, the log's mutex taken so no other gate writes the same log, the log readied, a
//! slot queued for and taken unless a parent's slot covers the gate, the command started in its job with its environment
//! and priority and waited for, the log completed, the failure markers scanned, the tail and the verdict line said, and
//! the slot released.

use std::ffi::OsString;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gate_args::RunRequest;
use gate_router::{RemoteRun, Route};
use gate_state::{Estimate, RemoteTag, RoutingFacts, RunFacts, RunTrace, Verdict};
use gate_watchdog::Cores;
use gate_win32::{Interrupt, OwnedMutexGuard};
use jiff::Timestamp;

use crate::answer::{self, Invoked, USAGE_STATUS};
use crate::boxside::forward::Forwarders;
use crate::console::Console;
use crate::covered::Covered;
use crate::durations::{Resolved, RunDurations, ceiling_hint, expected_line, raised_ceiling_line};
use crate::godot_built_here;
use crate::journal::RunJournal;
use crate::late::LateSlot;
use crate::log::Log;
use crate::log_writer::LogWriter;
use crate::nesting::Nesting;
use crate::programs::Programs;
use crate::remote::{RemoteClient, Split};
use crate::resolve::{Environment, ResolvedRoot};
use crate::route;
use crate::slots::{self, LendMarker, Survey, Taken, ThisGate, epoch_ms};
use crate::tailscale;
use crate::wait::{self, Host};

mod ask_again;
mod builder_wait;
mod commit_stage;
mod ending;
mod handover;
mod key_holder;
mod key_wait;
mod launching;
mod no_build_record;
mod program;
mod prune_sweep;
mod remote_call;
mod report;
mod restore_hints;
mod routing;
mod take;

#[cfg(test)]
use builder_wait::{Answer, poll_answer};
use commit_stage::{Forwarded, HandOver, StageClock};
pub(crate) use ending::end_leftovers;
use ending::{Started, stop};
use key_wait::{Figures, Lane};
#[cfg(test)]
use key_wait::{desktop_run, key_bound, key_limit, locked_desktop_run, remote_left, warm_up_sends_busy};
use no_build_record::HereWords;
#[cfg(test)]
use program::Adjusted;
use program::{NotRun, Plan, Where, admitted, exit_status, orphan_refusal, readies_log_first, ready, say_nesting, say_orphan, take_log};
pub(crate) use program::{Written, find_program, is_within, resolved, written};
use remote_call::{Hold, Remotely};
#[cfg(test)]
use remote_call::{NotHere, Walk, key_walk, not_here_line, waits_its_ceiling};
use restore_hints::HintCheck;
#[cfg(test)]
use restore_hints::HintTree;
pub(crate) use take::Taker;
use take::Taking;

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
/// here as `busy` ([`Run::take_key`]), but a run that waits its ceiling
/// ([`waits_its_ceiling`](remote_call::waits_its_ceiling), [`key_limit`](key_wait::key_limit)).
/// A light run waits past it, up to its remote budget in all, while no claim names the holder. It is also the bound of
/// a finished local build's one waiting take of the key, which no drain marker holds off ([`KeyTake::Bounded`]).
const KEY_WAIT: Duration = Duration::from_secs(90);
/// How long past its usual run time a work folder's holder may still be waited for at the key-wait bound ([`holder_ends_soon`](key_wait::holder_ends_soon)).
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
}

/// Why [`Run::try_folder_key`] did not take the work folder's key.
enum Untaken {
    /// Another holder kept it for the whole bound, this long.
    Held(Duration),
    /// A Ctrl+C ended the take.
    Interrupted,
    /// The lock could not be opened or taken: the line's text.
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

/// This gate as its own process reads it, a failure said and answered with the exit status.
fn this_gate(request: &RunRequest, console: &mut Console) -> Result<ThisGate, u32> {
    ThisGate::read(request).map_err(|line| {
        console.err(&line);
        exit_status(GATE_FAILED)
    })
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
/// an `--alone` gate whose `--no-build` would be dropped ([`alone_refused`](no_build_record::alone_refused)). A run pinned with `--builder` that its
/// builder did not run, or given `--os` that no builder of that OS ran, ends with 1.
pub(crate) fn run(request: &RunRequest, log: &Path, root: &ResolvedRoot, started: &answer::Started<'_>, console: &mut Console) -> u32 {
    let answer::Started { environment, invoked } = *started;
    let (nesting, asked) = match admitted(request, log, root, environment, console) {
        Ok(admitted) => admitted,
        Err(status) => return status,
    };
    say_handover(environment, console);
    if let Some(orphan) = orphan_refusal(&nesting) {
        say_orphan(&orphan, console);
        return u32::from(USAGE_STATUS);
    }
    let request = &*asked;
    let gate = match this_gate(request, console) {
        Ok(gate) => gate,
        Err(status) => return status,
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
        tail_from: 0,
        here_nesting: None,
        heavy_store: Some(&mut heavy),
        trace: RunTrace::default(),
        writer: None,
        streams: None,
        programs: Programs::default(),
        rerouted_for: None,
        lane: None,
        may_reroute: false,
        godot_seen: godot_built_here::Seen::default(),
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

/// Notes in the log the gate that handed this run over, when one did.
fn say_handover(environment: &Environment, console: &mut Console) {
    if let Some(old) = &environment.handed_over {
        console.note(&format!("gate: run handed over by gate {}", old.to_string_lossy()));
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
    /// The clock of the commit's one ceiling while its pre-commit stage runs on a builder ([`Run::stage`]), whose figures
    /// the stage's take and call run under in place of the builder's; `None` at any other time.
    staging: Option<StageClock>,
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
    /// The slot a run a parent's slot covers took when that parent ended as its command ran ([`Late`](crate::late::Late)), until its
    /// release.
    late: Option<LateSlot>,
    /// The durations of a run that takes a slot of its own ([`Run::open_durations`]).
    durations: Option<RunDurations>,
    /// Each block of load lines a run holding the machine alone wrote to its log ([`Run::log_load`]), which the log's
    /// tail leaves out, so they reach the log only.
    load_blocks: Vec<Vec<String>>,
    /// The byte of the log the run's closing tail starts from: 0, or for a commit whose stage ran on a builder, the
    /// log's length as its command started ([`Run::staged_command`]), so the stage's lines, said live, are not said
    /// again.
    tail_from: u64,
    /// Where the run's time went, which its `release` line says: what the watch of a command run here found
    /// ([`Watcher::trace`](crate::watch::Watcher::trace)) and what its job used ([`Run::say_cpu`]), or the parts of a
    /// routed run the client timed; empty for a run that reached neither.
    trace: RunTrace,
    /// The log's writer from the run here's start ([`Run::here`]) until the run closes it ([`Run::close_log`]).
    writer: Option<Arc<LogWriter>>,
    /// The readers of the started command's output and the consumer of its job's process events, until the run's end
    /// ends them ([`Run::end_streams`]).
    streams: Option<Streams>,
    /// What each program of the started command used, tallied from its job's process events once the run's end has ended
    /// them ([`Run::end_streams`]); empty until then.
    programs: Programs,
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
    /// The marks of this PC's Debug builds of the Godot projects a routed build makes, as they stood before its first
    /// attempt, which it removes when it passes ([`Run::clear_godot_marks`]); empty for every other run.
    godot_seen: godot_built_here::Seen,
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
    /// interrupted before it started: such a run may start the background prune sweep ([`start_prune_sweep`](prune_sweep::start_prune_sweep)).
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
/// turns its job's events into process lines and, once they end, gives their tally by program.
struct Streams {
    forwarders: Option<Forwarders>,
    consumer: JoinHandle<Programs>,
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

/// What a passed line says of how long the command ran: here, by the wall clock and load-adjusted, or on a builder,
/// by the wall clock, the whole routed run's and its parts', and load-adjusted as the builder counted it, `None` when
/// it said no figure.
#[derive(Clone, Copy)]
enum Pass<'h> {
    Here(Timing),
    On(&'h str, Duration, Split, Option<f64>),
}

/// A run whose verdict may pass: how long it ran, as its passed line says, the ceiling it ran under in whole seconds,
/// and the lines a passing routed build says of the folders it left stale ([`stale_lines`](restore_hints::stale_lines)).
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

impl Run<'_> {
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

    /// Deletes the claim, journals the release with how the run `ended` (status and verdict unknown when it did not
    /// end on its own path), filing a run that reached a verdict in the durations store in the same journal hold
    /// ([`Run::write_release`]), and lets the slot go, then wakes the waiters. A critical gate journals the release of every
    /// slot it held first, then lets the machine go ([`Machine::release`](crate::machine::Machine::release)). A gate a parent's slot covers deletes its
    /// covered marker, then lets go the slot it took when that parent ended as its command ran ([`Late`](crate::late::Late)), as any slot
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

/// Whether a run of `request` is never lent its light parent's slot before its route, so it is decided as itself whatever
/// a critical request is doing: one given `--builder`, `--os` or `--desktop hidden` without `--local`, or given an option
/// only a builder can do ([`RunRequest::builder_only`]). A `--desktop hidden` run the decision routes keeps its route
/// there; one it keeps here is lent the slot as it waits.
fn never_lent(request: &RunRequest) -> bool {
    request.names_builders() || (request.desktop_hidden && !request.local) || request.builder_only().is_some()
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
mod tests;

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test timestamp that does not parse must fail loudly")]
mod end_tests;

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot write its record must fail loudly")]
mod nothing_back_tests;
