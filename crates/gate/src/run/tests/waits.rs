//! Tests of the waits on a builder before or between calls.

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gate_args::Slot;
use gate_state::FallbackReason;
use gate_win32::Interrupt;
use gate_wire::build_version;
use jiff::Timestamp;

use crate::console::Console;
use crate::installed;
use crate::remote::drain::{self, Drain, MarkerKind};
use crate::remote::{REFUSED, RemoteCall, RemoteClient, RemoteOutcome};
use crate::run::builder_wait::{
    Asks, Behind, Emptying, HoldEnd, HoldSite, HoldTimes, Holds, NotMine, Pending, PushWatch, SlotWait, after_waits, box_line, may_wait_for_push, nap,
};
use crate::run::commit_stage::StageClock;
use crate::run::key_wait::{Bound, Figures, KEY_LINES};
use crate::wait::scratch::{Scratch, request};

/// The waits behind holds of an ordinary run of `call` with no other builder, for as long as an hour, every step of them a
/// millisecond apart.
fn unheld<'w>(call: &RemoteCall<'w>, behind: &'w mut Duration) -> Holds<'w> {
    let step = Duration::from_millis(1);
    Holds {
        site: HoldSite::of(call),
        times: HoldTimes {
            watch: step,
            poll: step,
            turn: step,
            heartbeat: LONG,
            unanswered: LONG,
        },
        critical: false,
        elsewhere: false,
        limit: Some(LONG),
        behind,
        own: None,
        said: drain::ProbeSaid::default(),
    }
}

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
        outputs_list: None,
        outputs_withheld: false,
        bins_withheld: false,
        given: &[],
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
        let (mut waited, mut behind, mut run_called) = (Duration::ZERO, Duration::ZERO, false);
        let wait = SlotWait {
            request: &request,
            left: Duration::from_secs(3600),
            waited: &mut waited,
            stage: None,
            run_called: &mut run_called,
            kept: None,
            pending: None,
            emptying: None,
            holds: unheld(&call, &mut behind),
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
    let (mut waited, mut behind, mut run_called) = (Duration::ZERO, Duration::ZERO, false);
    let wait = SlotWait {
        request: &request,
        left: Duration::from_secs(3600),
        waited: &mut waited,
        stage: None,
        run_called: &mut run_called,
        kept: None,
        pending: None,
        emptying: None,
        holds: unheld(&call, &mut behind),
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
    let (mut waited, mut behind, mut run_called) = (Duration::ZERO, Duration::ZERO, false);
    let wait = SlotWait {
        request: &request,
        left: Duration::from_secs(3600),
        waited: &mut waited,
        stage: Some(stage),
        run_called: &mut run_called,
        kept: None,
        pending: None,
        emptying: None,
        holds: unheld(&call, &mut behind),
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
    let (mut waited, mut behind, mut run_called, mut stays) = (Duration::ZERO, Duration::ZERO, false, false);
    let wait = SlotWait {
        request: &request,
        left,
        waited: &mut waited,
        stage: None,
        run_called: &mut run_called,
        kept: None,
        pending: None,
        emptying: Some(Emptying::new(&request, silence, &mut stays)),
        holds: Holds {
            critical: true,
            elsewhere,
            times: HoldTimes {
                unanswered: silence,
                ..HoldTimes::of(&request)
            },
            ..unheld(&call, &mut behind)
        },
    };
    let behind = after_waits(&mut client, &call, first, wait, &mut Console::new());
    assert!(client.runs.is_empty() && client.polls.is_empty(), "every planned call was made");
    Emptied { behind, stays }
}

/// A client whose polls admit the run and whose run call takes a while, then refuses it; `length` is what the call took.
struct SlowCall {
    length: Duration,
}

impl RemoteClient for SlowCall {
    fn run(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
        let begun = Instant::now();
        thread::sleep(Duration::from_millis(50));
        self.length = begun.elapsed();
        refused(FallbackReason::Tools)
    }

    fn poll_drain(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
        RemoteOutcome::default()
    }
}

/// After a full builder, one a critical run waits for to empty, and a hold a commit's budget counts.
#[test]
fn a_call_made_after_a_wait_spends_nothing_of_the_budget() {
    for (test, first, critical) in [
        ("slow-call-full", FallbackReason::Full, false),
        ("slow-call-going", FallbackReason::Going, true),
        ("slow-call-held", FallbackReason::Critical, false),
    ] {
        let scratch = Scratch::new(test);
        let log = scratch.path().join("out.log");
        let interrupt = Interrupt::install().expect("the console handler is installed");
        let mut request = request(if critical { Slot::Critical } else { Slot::Heavy });
        request.test_seams.drain_poll_ms = Some(1);
        let call = waiting_call(&scratch, &log, interrupt);
        let mut client = SlowCall { length: Duration::ZERO };
        let (mut waited, mut behind, mut run_called, mut stays) = (Duration::ZERO, Duration::ZERO, false, false);
        let wait = SlotWait {
            request: &request,
            left: LONG,
            waited: &mut waited,
            stage: None,
            run_called: &mut run_called,
            kept: None,
            pending: None,
            emptying: critical.then(|| Emptying::new(&request, LONG, &mut stays)),
            holds: Holds {
                critical,
                limit: None,
                ..unheld(&call, &mut behind)
            },
        };
        let begun = Instant::now();
        let ended = after_waits(&mut client, &call, refused(first), wait, &mut Console::new()).expect("no Ctrl+C");
        let total = begun.elapsed();

        assert_eq!(ended.outcome.fallback(), Some(FallbackReason::Tools), "{test}");
        assert!(
            client.length > Duration::ZERO && waited > Duration::ZERO,
            "{test}: it waited, then called"
        );
        assert!(waited <= total.saturating_sub(client.length), "{test}: the call's own time is no wait");
    }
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
    let (mut waited, mut behind, mut run_called) = (Duration::ZERO, Duration::ZERO, false);
    let wait = SlotWait {
        request: &request,
        left: Duration::from_secs(3600),
        waited: &mut waited,
        stage: None,
        run_called: &mut run_called,
        kept: None,
        pending: start.waits.then(|| marker.clone()),
        emptying: None,
        holds: unheld(&call, &mut behind),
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

/// How a wait behind a hold is set up: whether the run is critical itself, the most it waits, how many markers of another
/// critical run stand one after another, each ended once the run waits behind it, and whether a Ctrl+C comes instead.
struct HoldCase {
    critical: bool,
    limit: Option<Duration>,
    markers: usize,
    interrupts: bool,
}

/// An ordinary run behind one marker.
const ONE_MARKER: HoldCase = HoldCase {
    critical: false,
    limit: Some(LONG),
    markers: 1,
    interrupts: false,
};

/// How a [`HoldCase`] ended: the waits' outcome, the time counted into the remote budget and into the holds, and the lines.
struct HoldRun {
    behind: Option<Behind>,
    waited: Duration,
    held: Duration,
    notes: Vec<String>,
}

/// A client that fails the test when a call of it comes while another run's measuring marker stands, and that finds the
/// critical run's own marker standing at each run call.
struct OffTheMarker {
    calls: Scripted,
    state: PathBuf,
    critical: bool,
}

impl OffTheMarker {
    /// The repo of the critical run whose marker stands.
    fn standing(&self) -> Option<String> {
        let standing = drain::measuring(&self.state, None, &mut |path, error| unreachable!("{}: {error}", path.display()));
        standing.expect("the markers can be listed").and_then(|measuring| measuring.repo)
    }
}

impl RemoteClient for OffTheMarker {
    fn run(&mut self, call: &RemoteCall<'_>) -> RemoteOutcome {
        assert_eq!(
            self.standing().as_deref(),
            self.critical.then_some("app"),
            "only its own marker stands at a run call"
        );
        self.calls.run(call)
    }

    fn poll_drain(&mut self, call: &RemoteCall<'_>) -> RemoteOutcome {
        assert_ne!(self.standing().as_deref(), Some("other"), "no poll while the marker stands");
        self.calls.poll_drain(call)
    }
}

/// How many hold-wait markers stand for `host` under `state`, asserting no drain marker does. A hold-wait marker shows
/// that a run is waiting, not that it has looked yet.
fn waiters(state: &Path) -> usize {
    let drains = drain::marker_stands(state, None, &mut |_, _| ()).expect("the markers can be listed");
    assert!(!drains, "a wait behind a hold holds no drain marker");
    fs::read_dir(MarkerKind::HoldWait.folder(state, None)).map_or(0, Iterator::count)
}

/// Runs the first call and the waits of a run as `case` says, its client answering `runs` and `polls` in turn, all of which
/// must be made.
fn held_run(test: &str, case: &HoldCase, (runs, polls): (Vec<RemoteOutcome>, Vec<RemoteOutcome>)) -> HoldRun {
    let scratch = Scratch::new(test);
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let mut request = request(if case.critical { Slot::Critical } else { Slot::Heavy });
    request.test_seams.drain_poll_ms = Some(1);
    let call = waiting_call(&scratch, &log, interrupt);
    let quiet = |outcomes: Vec<RemoteOutcome>| outcomes.into_iter().map(|outcome| (outcome, false)).collect();
    let mut client = OffTheMarker {
        calls: Scripted {
            runs: quiet(runs),
            polls: quiet(polls),
            interrupt,
        },
        state: scratch.path().to_owned(),
        critical: case.critical,
    };
    let sessions = ["a", "b", "c"].iter().take(case.markers);
    let markers: Vec<drain::Marker> = sessions
        .map(|name| drain::Marker::measuring(scratch.path(), None, name, ("other", "bench")).expect("a marker can be held"))
        .collect();
    let (mut waited, mut held, mut run_called, mut stays) = (Duration::ZERO, Duration::ZERO, false, false);
    let mut console = Console::new();
    let over = AtomicBool::new(false);
    let behind = thread::scope(|threads| {
        // Ends the markers, or raises the interrupt, only once the run says by its drain marker that it waits.
        threads.spawn(|| {
            while !over.load(Ordering::Acquire) {
                let (state, said) = (scratch.path(), &mut drain::ProbeSaid::default());
                let waits = drain::hold_stood(state, None, &mut Console::new(), said) && waiters(state) > 0;
                if waits {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            if case.interrupts {
                interrupt.raise();
            }
            if case.interrupts || case.limit.is_some_and(|limit| limit < LONG) {
                // The markers stand until the wait ended without them.
                while !over.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
            } else {
                for marker in markers {
                    marker.end().expect("the marker is let go");
                }
            }
        });
        let mut holds = Holds {
            critical: case.critical,
            limit: case.limit,
            ..unheld(&call, &mut held)
        };
        let first = holds.begin(&mut client, &call, None, &mut console);
        let wait = SlotWait {
            request: &request,
            left: LONG,
            waited: &mut waited,
            stage: None,
            run_called: &mut run_called,
            kept: None,
            pending: None,
            emptying: case.critical.then(|| Emptying::new(&request, LONG, &mut stays)),
            holds,
        };
        let behind = after_waits(&mut client, &call, first, wait, &mut console);
        over.store(true, Ordering::Release);
        behind
    });
    assert!(
        client.calls.runs.is_empty() && client.calls.polls.is_empty(),
        "every planned call was made"
    );
    assert_eq!(
        client.standing().filter(|repo| repo == "app"),
        None,
        "the run's own marker ended with its attempt"
    );
    HoldRun {
        behind,
        waited,
        held,
        notes: console.take_notes(),
    }
}

/// The line a run says as it starts to wait behind the critical run of `repo`.
fn hold_line(repo: &str) -> String {
    format!(
        "gate: waiting for {}: held for a measuring run of {repo}",
        crate::test_support::HOST.alias
    )
}

#[test]
fn a_run_behind_a_marker_makes_no_call_until_it_is_gone_and_spends_no_budget() {
    // The builder is full once the hold ended, which the run waits out with its whole budget.
    let answers = (
        vec![refused(FallbackReason::Full), ran()],
        vec![refused(FallbackReason::Full), RemoteOutcome::default()],
    );
    let held = held_run("hold-marker", &ONE_MARKER, answers);

    let behind = held.behind.expect("no Ctrl+C");
    assert_eq!(behind.outcome.fallback(), None);
    assert!(behind.admitted.is_some(), "its time counts from its admission");
    assert_eq!(said(&held.notes, &hold_line("other")), 1, "{:?}", held.notes);
    assert!(held.held > Duration::ZERO, "the hold is counted apart");

    let alone = held_run("hold-marker-alone", &ONE_MARKER, (vec![ran()], Vec::new()));
    assert_eq!(alone.waited, Duration::ZERO, "a hold spends nothing of the remote budget");
}

#[test]
fn a_run_goes_on_waiting_behind_the_next_measuring_run_in_one_sum() {
    let case = HoldCase { markers: 3, ..ONE_MARKER };
    let held = held_run("hold-chain", &case, (vec![ran()], Vec::new()));
    assert_eq!(held.behind.expect("no Ctrl+C").outcome.fallback(), None);

    // The builder is held again at the call after the first hold: the second wait adds to the first.
    let again = refused_saying(
        FallbackReason::Critical,
        "gate: remote builder is held for a measuring run of app since now: bench",
    );
    let answers = (vec![again, ran()], vec![refused(FallbackReason::Critical), RemoteOutcome::default()]);
    let held = held_run("hold-again", &ONE_MARKER, answers);
    assert_eq!(held.behind.expect("no Ctrl+C").outcome.fallback(), None);
    assert_eq!(
        (said(&held.notes, &hold_line("other")), said(&held.notes, &hold_line("app"))),
        (1, 1),
        "{:?}",
        held.notes
    );

    let scratch = Scratch::new("hold-sum");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let call = waiting_call(&scratch, &log, interrupt);
    let mut behind = LONG / 2;
    let mut holds = unheld(&call, &mut behind);
    assert_eq!(holds.count(LONG / 4), Duration::ZERO, "nothing of it goes to the remote budget");
    assert_eq!(behind, LONG * 3 / 4);
}

#[test]
fn a_wait_behind_a_hold_ends_at_its_limit_still_refused_critical() {
    let case = HoldCase {
        limit: Some(Duration::from_millis(20)),
        ..ONE_MARKER
    };
    let held = held_run("hold-limit", &case, (Vec::new(), Vec::new()));

    let behind = held.behind.expect("no Ctrl+C");
    assert_eq!(behind.outcome.fallback(), Some(FallbackReason::Critical));
    assert!(behind.admitted.is_none());
    assert!(held.held >= Duration::from_millis(20), "it waited its limit out: {:?}", held.held);
}

#[test]
fn a_hold_a_commit_bounds_counts_into_its_remote_budget() {
    let case = HoldCase { limit: None, ..ONE_MARKER };
    let held = held_run("hold-commit", &case, (vec![ran()], Vec::new()));
    assert_eq!(held.behind.expect("no Ctrl+C").outcome.fallback(), None);
    assert!(held.waited > Duration::ZERO && held.held == Duration::ZERO);
}

#[test]
fn a_run_refused_critical_with_no_marker_asks_until_the_builder_answers_otherwise() {
    let case = HoldCase { markers: 0, ..ONE_MARKER };
    let line = "gate: remote builder is held for a measuring run of app since 2026-10-27T10:00:00Z: bench";
    let answers = (
        vec![refused_saying(FallbackReason::Critical, line), ran()],
        vec![
            refused(FallbackReason::Critical),
            refused(FallbackReason::Unreachable),
            refused(FallbackReason::Critical),
            RemoteOutcome::default(),
        ],
    );
    let held = held_run("hold-polled", &case, answers);

    assert_eq!(held.behind.expect("no Ctrl+C").outcome.fallback(), None);
    assert_eq!(held.waited, Duration::ZERO);
    assert_eq!(said(&held.notes, &hold_line("app")), 1, "{:?}", held.notes);
    assert!(held.notes.iter().all(|note| !note.contains("slots are all held")), "{:?}", held.notes);
}

#[test]
fn a_builder_that_stops_answering_past_the_limit_ends_the_hold_wait_as_that_refusal() {
    let scratch = Scratch::new("hold-silent");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let call = waiting_call(&scratch, &log, interrupt);
    for reason in [FallbackReason::Unreachable, FallbackReason::Busy, FallbackReason::Wedged] {
        let mut client = Scripted {
            runs: VecDeque::new(),
            polls: VecDeque::from([(refused(reason), false)]),
            interrupt,
        };
        let mut behind = Duration::ZERO;
        let mut holds = unheld(&call, &mut behind);
        holds.times.unanswered = Duration::ZERO;
        let first = refused(FallbackReason::Critical);
        let ended = holds.wait(Some((&mut client, &call)), first, LONG, &mut Console::new());
        let refusal = match ended {
            Some(HoldEnd::Refused(outcome)) => outcome.fallback(),
            _ => None,
        };
        assert_eq!(refusal, Some(reason), "the wait ends as the refusal");
    }
}

#[test]
fn a_ctrl_c_ends_a_wait_behind_a_hold_with_no_call() {
    let case = HoldCase {
        interrupts: true,
        ..ONE_MARKER
    };
    assert!(held_run("hold-ctrl-c", &case, (Vec::new(), Vec::new())).behind.is_none());
}

#[test]
fn a_critical_run_behind_anothers_marker_waits_with_none_of_its_own_then_holds_its_own() {
    let case = HoldCase {
        critical: true,
        limit: None,
        markers: 2,
        interrupts: false,
    };
    // Held by another PC's run at the first call, then with the builder's work still going.
    let answers = (
        vec![refused(FallbackReason::Critical), refused(FallbackReason::Going), ran()],
        vec![RemoteOutcome::default(), RemoteOutcome::default()],
    );
    let held = held_run("hold-critical", &case, answers);
    assert_eq!(held.behind.expect("no Ctrl+C").outcome.fallback(), None);
    assert!(held.waited > Duration::ZERO, "its one budget counts the hold");

    // The poll that ends its wait finds the builder's other work going, with its claim there: its own marker stands again
    // while it waits for the builder to empty, and so at its run call.
    let case = HoldCase { markers: 0, ..case };
    let answers = (
        vec![refused(FallbackReason::Critical), ran()],
        vec![refused(FallbackReason::Going), RemoteOutcome::default()],
    );
    let held = held_run("hold-critical-going", &case, answers);
    assert_eq!(held.behind.expect("no Ctrl+C").outcome.fallback(), None);
}

/// A client whose first run call meets a second critical run of this PC, which took the builder as the first one's marker
/// went, and whose next one runs.
struct TakenOver<'t> {
    state: PathBuf,
    second: &'t Mutex<Option<drain::Marker>>,
    calls: usize,
}

impl RemoteClient for TakenOver<'_> {
    fn run(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
        self.calls += 1;
        if self.calls > 1 {
            return ran();
        }
        let marker = drain::Marker::measuring(&self.state, None, "second", ("second", "bench")).expect("a marker can be held");
        *self.second.lock().expect("no test thread panicked") = Some(marker);
        let line = "gate: remote builder is held for a measuring run of second since 2026-10-27T10:00:00Z: bench";
        refused_saying(FallbackReason::Critical, line)
    }

    fn poll_drain(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
        let standing = drain::measuring(&self.state, None, &mut |_, _| ()).expect("the markers can be listed");
        assert_eq!(standing, None, "no poll while a marker of this PC stands");
        RemoteOutcome::default()
    }
}

#[test]
fn a_run_behind_a_critical_run_waits_for_the_one_that_takes_over_in_the_same_sum() {
    let scratch = Scratch::new("hold-taken-over");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let request = request(Slot::Heavy);
    let call = waiting_call(&scratch, &log, interrupt);
    let first = drain::Marker::measuring(scratch.path(), None, "first", ("first", "bench")).expect("a marker can be held");
    let second = Mutex::new(None);
    let mut client = TakenOver {
        state: scratch.path().to_owned(),
        second: &second,
        calls: 0,
    };
    let (mut waited, mut behind, mut run_called) = (Duration::ZERO, LONG / 2, false);
    let mut console = Console::new();
    let ended = thread::scope(|threads| {
        threads.spawn(|| {
            let pause = || thread::sleep(Duration::from_millis(1));
            while waiters(scratch.path()) == 0 {
                pause();
            }
            first.end().expect("the marker is let go");
            // The run lets its hold-wait marker go before it calls, so one that stands beside the second marker is of its
            // second wait.
            loop {
                let mut taken = second.lock().expect("no test thread panicked");
                if taken.is_some() && waiters(scratch.path()) > 0 {
                    taken.take().map(drain::Marker::end);
                    break;
                }
                drop(taken);
                pause();
            }
        });
        let mut holds = unheld(&call, &mut behind);
        let refused = holds.begin(&mut client, &call, None, &mut console);
        let wait = SlotWait {
            request: &request,
            left: LONG,
            waited: &mut waited,
            stage: None,
            run_called: &mut run_called,
            kept: None,
            pending: None,
            emptying: None,
            holds,
        };
        after_waits(&mut client, &call, refused, wait, &mut console)
    });

    assert_eq!(ended.expect("no Ctrl+C").outcome.fallback(), None);
    assert_eq!(client.calls, 2);
    let notes = console.take_notes();
    assert_eq!(
        (said(&notes, &hold_line("first")), said(&notes, &hold_line("second"))),
        (1, 1),
        "{notes:?}"
    );
    assert!(behind > LONG / 2, "both waits add to what the run waited before");
    assert_eq!(waited, Duration::ZERO);
}

/// The box refuses the run while the second critical run measures, and that run ends before the refusal is back.
struct GoneByTheRefusal<'t>(TakenOver<'t>);

impl RemoteClient for GoneByTheRefusal<'_> {
    fn run(&mut self, call: &RemoteCall<'_>) -> RemoteOutcome {
        let outcome = self.0.run(call);
        if let Some(marker) = self.0.second.lock().expect("no test thread panicked").take() {
            marker.end().expect("the marker is let go");
        }
        outcome
    }

    fn poll_drain(&mut self, call: &RemoteCall<'_>) -> RemoteOutcome {
        self.0.poll_drain(call)
    }
}

#[test]
fn a_run_whose_critical_refusal_outlives_the_run_that_caused_it_asks_the_builder_then_runs() {
    let scratch = Scratch::new("hold-gone-by-refusal");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let request = request(Slot::Heavy);
    let call = waiting_call(&scratch, &log, interrupt);
    let second = Mutex::new(None);
    let mut client = GoneByTheRefusal(TakenOver {
        state: scratch.path().to_owned(),
        second: &second,
        calls: 0,
    });
    let (mut waited, mut behind, mut run_called) = (Duration::ZERO, Duration::ZERO, false);
    let mut console = Console::new();
    let mut holds = unheld(&call, &mut behind);
    let refused = holds.begin(&mut client, &call, None, &mut console);
    let wait = SlotWait {
        request: &request,
        left: LONG,
        waited: &mut waited,
        stage: None,
        run_called: &mut run_called,
        kept: None,
        pending: None,
        emptying: None,
        holds,
    };
    let ended = after_waits(&mut client, &call, refused, wait, &mut console);
    assert_eq!(ended.expect("no Ctrl+C").outcome.fallback(), None);
    assert_eq!(client.0.calls, 2);
    assert_eq!(said(&console.take_notes(), &hold_line("second")), 1);
}

/// A client that notes the `name` of each run that calls the builder, which runs at once.
struct Named<'n> {
    name: &'static str,
    calls: &'n Mutex<Vec<&'static str>>,
}

impl RemoteClient for Named<'_> {
    fn run(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
        self.calls.lock().expect("no test thread panicked").push(self.name);
        ran()
    }

    fn poll_drain(&mut self, _call: &RemoteCall<'_>) -> RemoteOutcome {
        unreachable!("a run behind a marker of this PC asks the builder nothing")
    }
}

/// The critical run's turn lasts until a Ctrl+C here, so its call never comes first however slow the other run is.
#[test]
fn a_waiting_run_calls_before_a_critical_run_whose_turn_goes_on() {
    let scratch = Scratch::new("hold-turn");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let request = request(Slot::Heavy);
    let call = waiting_call(&scratch, &log, interrupt);
    let marker = drain::Marker::measuring(scratch.path(), None, "first", ("first", "bench")).expect("a marker can be held");
    let calls = Mutex::new(Vec::new());
    let attempt = |name: &'static str, critical: bool| {
        let call = RemoteCall {
            session: name,
            ..call.clone()
        };
        let mut client = Named { name, calls: &calls };
        let (mut waited, mut behind, mut run_called) = (Duration::ZERO, Duration::ZERO, false);
        let mut holds = Holds {
            critical,
            ..unheld(&call, &mut behind)
        };
        holds.times.turn = LONG;
        if !critical {
            // A critical run that takes no turn looks far sooner, so its call comes first.
            holds.times.watch = Duration::from_millis(50);
        }
        let mut console = Console::new();
        let first = holds.begin(&mut client, &call, None, &mut console);
        let wait = SlotWait {
            request: &request,
            left: LONG,
            waited: &mut waited,
            stage: None,
            run_called: &mut run_called,
            kept: None,
            pending: None,
            emptying: None,
            holds,
        };
        after_waits(&mut client, &call, first, wait, &mut console).is_some()
    };
    thread::scope(|threads| {
        let critical = threads.spawn(|| attempt("critical", true));
        let ordinary = threads.spawn(|| attempt("ordinary", false));
        while waiters(scratch.path()) < 2 {
            thread::sleep(Duration::from_millis(1));
        }
        marker.end().expect("the marker is let go");
        assert!(ordinary.join().expect("the run ends"), "it ran");
        assert_eq!(waiters(scratch.path()), 1, "the critical run still waits, in its turn");
        interrupt.raise();
        assert!(!critical.join().expect("the run ends"), "the Ctrl+C ended it in its turn");
    });
    assert_eq!(*calls.lock().expect("no test thread panicked"), ["ordinary"]);
}

#[test]
fn a_wait_for_the_drain_or_a_push_asks_less_often_while_another_run_measures() {
    let scratch = Scratch::new("hold-asks");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let call = waiting_call(&scratch, &log, interrupt);
    let site = HoldSite::of(&call);
    let request = request(Slot::Heavy);
    let mut console = Console::new();
    let mut pause = |measures| Asks::of(&request, measures).pause(site, &mut console).as_secs();
    assert_eq!(pause(false), 5);
    let waiting = drain::Marker::hold(scratch.path(), (MarkerKind::HoldWait, None), "w").expect("a marker can be held");
    assert_eq!(pause(false), 5, "a run that waits there is disturbed by no ask");
    let marker = drain::Marker::measuring(scratch.path(), None, "a", ("other", "bench")).expect("a marker can be held");
    assert_eq!(pause(false), 30);
    assert_eq!(pause(true), 5, "the critical run itself");
    marker.end().expect("the marker is let go");
    waiting.end().expect("the marker is let go");
    assert_eq!(pause(false), 5);
}

#[test]
fn a_measuring_run_that_comes_while_a_run_waits_for_a_slot_stops_its_polls() {
    let scratch = Scratch::new("hold-while-full");
    let log = scratch.path().join("out.log");
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let mut request = request(Slot::Heavy);
    request.test_seams.drain_poll_ms = Some(1);
    let call = waiting_call(&scratch, &log, interrupt);
    let marker = drain::Marker::measuring(scratch.path(), None, "a", ("other", "bench")).expect("a marker can be held");
    let mut client = Scripted {
        runs: VecDeque::new(),
        polls: VecDeque::new(),
        interrupt,
    };
    let (mut waited, mut behind, mut run_called) = (Duration::ZERO, Duration::ZERO, false);
    let wait = SlotWait {
        request: &request,
        left: LONG,
        waited: &mut waited,
        stage: None,
        run_called: &mut run_called,
        kept: None,
        pending: None,
        emptying: None,
        holds: Holds {
            elsewhere: true,
            ..unheld(&call, &mut behind)
        },
    };
    let left = after_waits(&mut client, &call, full(false), wait, &mut Console::new()).expect("no Ctrl+C");
    assert_eq!(left.outcome.fallback(), Some(FallbackReason::Critical), "it leaves for another builder");
    marker.end().expect("the marker is let go");
}

#[test]
fn a_run_waits_the_times_its_holds_are_given() {
    let mut request = request(Slot::Heavy);
    let times = HoldTimes::of(&request);
    let seconds = |time: Duration| time.as_secs();
    assert_eq!((seconds(times.watch), seconds(times.poll), seconds(times.turn)), (1, 30, 10));
    assert_eq!(seconds(times.unanswered), 120);
    assert_eq!(crate::wait::hold_limit(&request), Duration::from_mins(90));
    request.test_seams.remote_wait_ms = Some(5);
    assert_eq!(
        crate::wait::hold_limit(&request),
        Duration::from_mins(90),
        "the remote budget's seam is another"
    );
    request.test_seams.hold_wait_ms = Some(7);
    assert_eq!(crate::wait::hold_limit(&request), Duration::from_millis(7));
}

#[test]
fn a_key_wait_does_not_count_the_time_a_hold_stands() {
    let scratch = Scratch::new("hold-key-bound");
    let (state, mut console) = (scratch.path(), Console::new());
    let minutes = Duration::from_mins;
    let hold = |kind| match kind {
        MarkerKind::Measuring => drain::Marker::measuring(state, None, "a", ("other", "bench")).expect("a marker can be held"),
        kind => drain::Marker::hold(state, (kind, None), "b").expect("a marker can be held"),
    };
    let mut bound = Bound::new(minutes(4), KEY_LINES);
    bound.past_holds = true;
    assert!(!bound.spent(minutes(1), state, &mut console));
    // A measurement, then the moment its waiters' markers outlive it, then a second one: none of it counts.
    let marker = hold(MarkerKind::Measuring);
    assert!(!bound.spent(minutes(31), state, &mut console), "half an hour of measuring");
    let waiting = hold(MarkerKind::HoldWait);
    marker.end().expect("the marker is let go");
    assert!(!bound.spent(minutes(41), state, &mut console), "a waiter's marker alone");
    waiting.end().expect("the marker is let go");
    assert!(!bound.spent(minutes(41), state, &mut console), "three minutes of its bound are left");
    assert!(!bound.spent(minutes(43), state, &mut console), "one is");
    let marker = hold(MarkerKind::Measuring);
    assert!(!bound.spent(minutes(73), state, &mut console), "a second hold");
    marker.end().expect("the marker is let go");
    assert_eq!(
        bound.counted(minutes(73), state, &mut console),
        minutes(3),
        "what a remote budget is spent by"
    );
    assert!(!bound.spent(minutes(73), state, &mut console), "it does not end as the hold does");
    assert!(bound.spent(minutes(74), state, &mut console));
    let notes = console.take_notes();
    let line = "gate: still waiting for the worktree's key: a measuring run holds a builder, so this time does not count";
    assert_eq!(said(&notes, line), 1, "{notes:?}");
    assert_eq!(notes.len(), 1, "no line of a drain: {notes:?}");

    let mut commit = Bound::new(minutes(2), KEY_LINES);
    let (marker, waiting) = (hold(MarkerKind::Measuring), hold(MarkerKind::HoldWait));
    assert!(commit.spent(minutes(2), state, &mut console), "a run on a commit's clock keeps its bound");
    let drain = hold(MarkerKind::Drain);
    assert!(!commit.spent(minutes(3), state, &mut console), "a drain holds it off as ever");
    for marker in [marker, waiting, drain] {
        marker.end().expect("the marker is let go");
    }
}
