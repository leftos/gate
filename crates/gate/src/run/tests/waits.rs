//! Tests of the waits on a builder before or between calls.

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
use crate::run::builder_wait::{Behind, Emptying, NotMine, Pending, PushWatch, SlotWait, after_waits, box_line, may_wait_for_push, nap};
use crate::run::commit_stage::StageClock;
use crate::run::key_wait::Figures;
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
        critical: false,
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
        declared_no_outputs: false,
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
            stage: None,
            run_called: &mut run_called,
            pending: None,
            emptying: None,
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
        stage: None,
        run_called: &mut run_called,
        pending: None,
        emptying: None,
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

#[test]
fn a_commit_stage_s_drain_wait_past_its_bound_is_refused_full() {
    let scratch = Scratch::new("stage-drain-wait-over");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let request = request(Slot::Heavy);
    let call = waiting_call(&scratch, &log, interrupt);
    // No call and no poll is planned: the client fails the test when the wait makes one.
    let mut client = Scripted {
        runs: VecDeque::new(),
        polls: VecDeque::new(),
        interrupt,
    };
    let mut stage = StageClock::start(Figures { ceiling: 7200, usual: None });
    stage.claim(Duration::from_secs(3600));
    let (mut waited, mut run_called) = (Duration::ZERO, false);
    let wait = SlotWait {
        request: &request,
        left: Duration::from_secs(3600),
        waited: &mut waited,
        stage: Some(stage),
        run_called: &mut run_called,
        pending: None,
        emptying: None,
    };

    let behind = after_waits(&mut client, &call, drained(false), wait, &mut Console::new()).expect("no Ctrl+C ended the wait");

    assert_eq!(behind.outcome.fallback(), Some(FallbackReason::Full), "{:?}", behind.outcome);
    assert!(behind.admitted.is_none(), "the builder never admitted it");
}

/// A refusal of the builder's preflight for `reason`, the box saying `line`.
fn refused_saying(reason: FallbackReason, line: &str) -> RemoteOutcome {
    RemoteOutcome {
        lines: vec!["gate: remote version x".to_owned(), line.to_owned(), "gate: another line".to_owned()],
        ..refused(reason)
    }
}

/// How the wait of a run that holds its builder ended.
struct Emptied {
    behind: Option<Behind>,
    stays: bool,
}

/// Runs `after_waits` for a run that holds its builder from its `first` outcome, the client answering `runs` and `polls`
/// in turn, every one of which must be made; what is `left` of its budget, how long it bears a silent builder, and whether
/// another builder is left (`elsewhere`).
fn emptied(
    test: &str,
    first: RemoteOutcome,
    (runs, polls): (Vec<RemoteOutcome>, Vec<RemoteOutcome>),
    (left, silence, elsewhere): (Duration, Duration, bool),
) -> Emptied {
    let scratch = Scratch::new(test);
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let mut request = request(Slot::Critical);
    request.test_seams.drain_poll_ms = Some(1);
    let call = waiting_call(&scratch, &log, interrupt);
    let quiet = |outcomes: Vec<RemoteOutcome>| outcomes.into_iter().map(|outcome| (outcome, false)).collect();
    let mut client = Scripted {
        runs: quiet(runs),
        polls: quiet(polls),
        interrupt,
    };
    let (mut waited, mut run_called, mut stays) = (Duration::ZERO, false, false);
    let wait = SlotWait {
        request: &request,
        left,
        waited: &mut waited,
        stage: None,
        run_called: &mut run_called,
        pending: None,
        emptying: Some(Emptying::new(&request, silence, elsewhere, &mut stays)),
    };
    let behind = after_waits(&mut client, &call, first, wait, &mut Console::new());
    assert!(client.runs.is_empty() && client.polls.is_empty(), "every planned call was made");
    Emptied { behind, stays }
}

/// A budget and a silence no machine reaches.
const LONG: Duration = Duration::from_secs(3600);

/// The reason the wait of `emptied` ended the run with, never admitted.
fn ended_for(emptied: &Emptied) -> Option<FallbackReason> {
    let behind = emptied.behind.as_ref().expect("no Ctrl+C ended the wait");
    assert!(behind.admitted.is_none(), "the builder never admitted it");
    behind.outcome.fallback()
}

#[test]
fn a_critical_run_waits_while_its_builder_is_silent_for_less_than_its_limit() {
    let polls = vec![
        refused(FallbackReason::Unreachable),
        refused(FallbackReason::Busy),
        refused(FallbackReason::Wedged),
        refused(FallbackReason::Going),
        RemoteOutcome::default(),
        RemoteOutcome::default(),
    ];
    // The call after the first passed poll finds the builder silent again before it runs there.
    let runs = vec![refused(FallbackReason::Unreachable), ran()];
    let emptied = emptied("critical-silent", refused(FallbackReason::Going), (runs, polls), (LONG, LONG, false));

    let behind = emptied.behind.expect("no Ctrl+C ended the wait");
    assert_eq!(behind.outcome.fallback(), None, "{:?}", behind.outcome);
    assert!(behind.admitted.is_some() && behind.outcome.run_called);
}

#[test]
fn a_critical_run_ends_as_the_refusal_once_its_builder_is_silent_past_its_limit() {
    for reason in [FallbackReason::Unreachable, FallbackReason::Busy, FallbackReason::Wedged] {
        let emptied = emptied(
            "critical-silent-past",
            refused(FallbackReason::Going),
            (Vec::new(), vec![refused(FallbackReason::Going), refused(reason)]),
            (LONG, Duration::ZERO, true),
        );
        assert_eq!(ended_for(&emptied), Some(reason));
        assert!(emptied.stays, "it goes to no other builder");
    }
}

#[test]
fn a_critical_run_does_not_wait_for_a_builder_that_never_answered_or_was_lost_at_its_run_call() {
    let never = emptied(
        "critical-never-answered",
        refused(FallbackReason::Unreachable),
        (Vec::new(), Vec::new()),
        (LONG, LONG, true),
    );
    assert_eq!(ended_for(&never), Some(FallbackReason::Unreachable));
    assert!(!never.stays);

    let lost = RemoteOutcome {
        run_called: true,
        ..refused(FallbackReason::Unreachable)
    };
    let lost = emptied(
        "critical-lost-run-call",
        refused(FallbackReason::Going),
        (vec![lost], vec![RemoteOutcome::default()]),
        (LONG, LONG, false),
    );
    let behind = lost.behind.expect("no Ctrl+C ended the wait");
    assert_eq!(
        behind.outcome.fallback(),
        Some(FallbackReason::Unreachable),
        "its command is never sent twice"
    );
}

#[test]
fn a_critical_run_leaves_a_held_builder_only_for_another_and_never_one_that_said_going() {
    let leaves = |first, polls| emptied("critical-elsewhere", refused(first), (Vec::new(), polls), (LONG, LONG, true));
    let left = leaves(FallbackReason::Critical, Vec::new());
    assert_eq!(ended_for(&left), Some(FallbackReason::Critical));
    assert!(!left.stays);
    let uncounted = leaves(
        FallbackReason::Going,
        vec![
            refused(FallbackReason::Critical),
            refused(FallbackReason::Full),
            refused(FallbackReason::Uncounted),
        ],
    );
    assert_eq!(ended_for(&uncounted), Some(FallbackReason::Uncounted), "it waited on through the others");
    assert!(uncounted.stays);
}

#[test]
fn a_critical_run_with_no_budget_left_ends_with_what_its_builder_said_last() {
    let line = gate_wire::slots::going_line(&["app: cargo test".to_owned()]);
    let emptied = emptied(
        "critical-no-budget",
        refused_saying(FallbackReason::Going, &line),
        (Vec::new(), Vec::new()),
        (Duration::ZERO, LONG, true),
    );
    assert_eq!(ended_for(&emptied), Some(FallbackReason::Going));
    let behind = emptied.behind.expect("no Ctrl+C ended the wait");
    assert_eq!(box_line(&behind.outcome), Some(line.as_str()));
}

#[test]
fn a_critical_run_behind_a_drain_waits_for_the_drain_then_for_the_builder() {
    let emptied = emptied(
        "critical-drain",
        drained(false),
        (
            vec![refused(FallbackReason::Going), ran()],
            vec![RemoteOutcome::default(), drained(false), RemoteOutcome::default()],
        ),
        (LONG, LONG, false),
    );
    let behind = emptied.behind.expect("no Ctrl+C ended the wait");
    assert_eq!(behind.outcome.fallback(), None, "{:?}", behind.outcome);
}

#[test]
fn the_box_s_line_is_found_among_what_it_said() {
    let claim = gate_wire::slots::SessionClaim {
        kind: gate_wire::slots::SessionKind::Ordinary,
        session: "0123456789abcdef0123456789abcdef".to_owned(),
        repo: "app".to_owned(),
        command: "bench".to_owned(),
        pc: "pc".to_owned(),
        taken: "2026-10-27T10:00:00Z".to_owned(),
    };
    for line in [
        gate_wire::slots::going_line(&["app: cargo test".to_owned()]),
        gate_wire::slots::critical_line(&claim),
        gate_wire::slots::full_line(1, 1),
        gate_wire::slots::UNCOUNTED_LINE.to_owned(),
    ] {
        assert_eq!(box_line(&refused_saying(FallbackReason::Going, &line)), Some(line.as_str()));
    }
    assert_eq!(box_line(&refused(FallbackReason::Going)), None);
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
        stage: None,
        run_called: &mut run_called,
        pending: start.waits.then(|| marker.clone()),
        emptying: None,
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
