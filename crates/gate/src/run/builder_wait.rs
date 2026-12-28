//! The waits on a builder before or between calls: its drain, a pending push, a full pool, a critical run that holds it.

use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gate_wire::build_version;

use gate_args::RunRequest;
use gate_state::{FallbackReason, v1};
use gate_win32::Interrupt;
use jiff::Timestamp;

use crate::console::Console;
use crate::installed;
use crate::remote::drain::{self, Drain, HELD_FOR, MarkerKind, Measuring, utc_clock};
use crate::remote::{RemoteCall, RemoteClient, RemoteOutcome};
use crate::wait;

use super::commit_stage::StageClock;
use super::key_wait::{Beat, slept};
use super::remote_call::Kept;

/// The outcome a routed run of `request` goes on with once `first`, the outcome of its `call`, ended: `first` itself,
/// unless the builder's drain refused it. Then the run waits behind the drain, its key and remote slot kept: it says
/// the waiting line and the still-waiting line every heartbeat, and polls the builder ([`RemoteClient::poll_drain`])
/// every drain poll, more slowly while a critical run of this PC holds the builder ([`Asks`]), each poll's barrier the
/// last one seen. An unreachable poll is still waiting, said in the log only,
/// until that barrier lapses, and is the outcome after. Any other poll the drain does not refuse starts a fresh attempt,
/// whose outcome it is, unless the drain refused that attempt too, which says the waiting line again and waits again
/// from the poll; a poll whose preflight passed is the builder's admission, and says the run's admitted line first.
/// While it waits it holds its drain marker ([`drain::Marker`]), let go once the wait ends. `run_called` is set once
/// `first` or any attempt of the wait began its run call, a wait a Ctrl+C ends included. `None` for a Ctrl+C during
/// the wait. A commit's `stage` waits no longer than its clock lets it, and is then refused `full`. `measures` is whether
/// the run is itself the critical run that holds the builder.
fn behind_drain(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    first: RemoteOutcome,
    (request, run_called, stage, measures): (&RunRequest, &mut bool, Option<StageClock>, bool),
    console: &mut Console,
) -> Option<Behind> {
    *run_called |= first.run_called;
    let Some(mut drain) = first.draining else {
        return Some(Behind {
            outcome: first,
            admitted: None,
        });
    };
    let mut wait = DrainWait {
        asks: Asks::of(request, measures),
        beat: Beat::new(request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis)),
        stage,
        noted: HashSet::new(),
    };
    loop {
        console.wait(&drain_waiting_line(drain));
        let marker = held_marker(HoldSite::of(call), MarkerKind::Drain, console);
        let waited = waited_out(client, call, drain, &mut wait, console);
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
            console.wait(&drain_admitted_line(drain, Timestamp::now().as_second()));
        }
        let admitted = Instant::now();
        let ran = call_again(client, call, stage);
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

/// Calls the builder once more after a wait: a commit's `stage` with what is left of the commit's ceiling now, any other
/// run as it called it first.
fn call_again(client: &mut dyn RemoteClient, call: &RemoteCall<'_>, stage: Option<StageClock>) -> RemoteOutcome {
    let Some(stage) = stage else {
        return client.run(call);
    };
    client.run(&RemoteCall {
        timeout: stage.left().ceiling,
        ..call.clone()
    })
}

/// What a routed run's waits after its call may use: the run's request, whose seams set each wait's poll
/// (`--test-drain-poll-ms`) and heartbeat (`--test-heartbeat-ms`), what is left of the run's remote budget for its waits
/// for a builder slot, the time the run's slot waits have taken, which those waits add to (a wait for a push adds
/// nothing), and the push-pending marker a version refusal waits on.
pub(super) struct SlotWait<'w> {
    pub(super) request: &'w RunRequest,
    pub(super) left: Duration,
    /// The budget the run kept for a hold ([`Kept`]), and what is left with it, given back as a wait behind one begins; `None`
    /// for a run that kept none, or gets none back.
    pub(super) kept: Option<(Duration, &'w mut Kept)>,
    pub(super) waited: &'w mut Duration,
    /// The clock of a commit's stage, which bounds its slot and drain waits; `None` for any other run.
    pub(super) stage: Option<StageClock>,
    /// Set once any call of the attempt began its run call, however the waits end, a Ctrl+C included.
    pub(super) run_called: &'w mut bool,
    /// The push-pending marker ([`installed::push_pending_path`]) a run that the builder refused `version` waits on
    /// ([`behind_push`]); `None` for a run that never waits for a push: a commit's stage and a rerouted held-back run.
    pub(super) pending: Option<PathBuf>,
    /// The wait of a run that holds its builder ([`RunRequest::holds_builder`]), which waits for the builder to empty in
    /// place of a slot there; `None` for any other run.
    pub(super) emptying: Option<Emptying<'w>>,
    /// The waits of the attempt behind critical runs that hold the builder.
    pub(super) holds: Holds<'w>,
}

/// Whether a routed run may wait for a pending gate push after its builder refused it `version`: never a commit's
/// stage (`commit_stage`), which holds the commit's slot, nor a rerouted held-back run (`rerouted`), which goes back to
/// its local wait.
pub(super) fn may_wait_for_push(commit_stage: bool, rerouted: bool) -> bool {
    !commit_stage && !rerouted
}

/// How the push-pending marker of a routed run's wait for a gate push judged, read once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Pending {
    /// A fresh marker naming this gate's own build, before its deadline: the run waits.
    Mine,
    /// Any other marker, or none: the run does not wait, for this reason.
    NotMine(NotMine),
}

/// Why the push-pending marker is not a routed run's to wait on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NotMine {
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
pub(super) fn nap(poll: Duration, deadline: Option<Instant>, now: Instant) -> Duration {
    deadline.map_or(poll, |deadline| poll.min(deadline.saturating_duration_since(now)))
}

/// What a routed run's waits for a gate push watch across its attempts: the push-pending marker's path; the identity
/// last seen (the marker's version and last write) with its deadline, the time that identity was first seen plus what
/// was left then of its life; and whether the run's log was told the marker cannot be read.
pub(super) struct PushWatch {
    path: PathBuf,
    seen: Option<(installed::PushPending, Instant)>,
    said_unreadable: bool,
}

impl PushWatch {
    pub(super) fn new(path: PathBuf) -> PushWatch {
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
    pub(super) fn judge(
        &mut self,
        read: Result<Option<installed::PushPending>, String>,
        (wall, now): (SystemTime, Instant),
        console: &mut Console,
    ) -> Pending {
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
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.seen.as_ref().map(|(_, deadline)| *deadline)
    }
}

/// Waits for the pending gate push to bring the builder of `call`, which refused the run `version`, to this gate's own
/// build, its key and remote slot kept and its drain marker ([`drain::Marker`]) held throughout, so runs queued behind
/// it hold their bounds off; the poll and heartbeat read from the seams of `request` as [`SlotWait`] says, the poll slower
/// while a critical run of this PC, other than this one when it `measures`, holds the builder ([`Asks`]). It says the
/// waiting line, and each pass sleeps a drain poll, never past the marker's deadline, says the still-waiting line when
/// a heartbeat is due, judges the marker of `watch` and, while it is still this build's and fresh, polls the builder's
/// preflight alone ([`RemoteClient::poll_drain`]). A poll refused `version` keeps waiting; a poll the drain refused is
/// [`PushEnd::Drained`]; any other poll, or a marker no longer this build's and fresh, said, is [`PushEnd::Recall`],
/// and the run calls the builder again. Its time counts into no remote budget. `None` for a Ctrl+C during the wait.
fn behind_push(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    (request, watch, measures): (&RunRequest, &mut PushWatch, bool),
    console: &mut Console,
) -> Option<PushEnd> {
    let alias = &call.builder.alias;
    let own = build_version();
    console.wait(&format!(
        "gate: waiting for the pending gate push to bring the builder {alias} to gate {own}"
    ));
    let marker = held_marker(HoldSite::of(call), MarkerKind::Drain, console);
    let ended = pushed_out(client, call, (request, watch, measures), console);
    end_marker(marker, console);
    ended
}

/// The passes of [`behind_push`]'s wait, as it says.
fn pushed_out(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    (request, watch, measures): (&RunRequest, &mut PushWatch, bool),
    console: &mut Console,
) -> Option<PushEnd> {
    let alias = &call.builder.alias;
    let own = build_version();
    let mut asks = Asks::of(request, measures);
    let mut beat = Beat::new(request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
    loop {
        let poll = asks.pause(HoldSite::of(call), console);
        if !slept(nap(poll, watch.deadline(), Instant::now()), call.interrupt) {
            return None;
        }
        if let Some(waited) = beat.due() {
            console.wait(&format!(
                "gate: still waiting for the pending gate push to bring the builder {alias} to gate {own} ({} s)",
                waited.as_secs()
            ));
        }
        if let Pending::NotMine(why) = watch.judged(console) {
            console.wait(&format!("gate: stopped waiting for the builder {alias}: {}", why.why()));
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

/// How often a wait for the builder's drain or for a pending push asks the builder.
pub(super) struct Asks {
    /// The drain poll.
    pub(super) every: Duration,
    /// The pause while a critical run of this PC measures there, which each ask disturbs: well within the time the box keeps
    /// a waiter's place in line after its last ask.
    pub(super) held: Duration,
    /// Whether the run is itself that critical run, which disturbs nobody.
    measures: bool,
    said: drain::ProbeSaid,
}

impl Asks {
    /// The pauses of a run of `request`, both `--test-drain-poll-ms` where it is given.
    pub(super) fn of(request: &RunRequest, measures: bool) -> Asks {
        let seam = request.test_seams.drain_poll_ms.map(Duration::from_millis);
        Asks {
            every: seam.unwrap_or(wait::DRAIN_POLL),
            held: seam.unwrap_or(wait::HOLD_POLL),
            measures,
            said: drain::ProbeSaid::default(),
        }
    }

    /// The pause before the next ask of the builder at `site`.
    pub(super) fn pause(&mut self, site: HoldSite<'_>, console: &mut Console) -> Duration {
        if !self.measures && drain::measuring_now(site.state, site.id, console, &mut self.said).is_some() {
            self.held
        } else {
            self.every
        }
    }
}

/// How a routed run's wait for a pending gate push ([`behind_push`]) ended, when no Ctrl+C ended it.
pub(super) enum PushEnd {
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
    (request, watch, measures): (&RunRequest, &mut PushWatch, bool),
    run_called: &mut bool,
    console: &mut Console,
) -> Option<(RemoteOutcome, Option<Instant>)> {
    match behind_push(client, call, (request, watch, measures), console)? {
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
/// the remote budget but for a commit's stage; one the builder refused `full` while some of the budget is `left` waits for a slot there
/// ([`behind_full`]), or, for a run that holds its builder, for the builder to empty ([`Emptying::wait`]), whose own time
/// alone counts into the `waited` of `wait`; one refused `critical` waits for the run that holds the builder to end
/// ([`Holds::wait`]) unless the run goes elsewhere ([`Holds::waits_on`]), with the budget it `kept` left after;
/// one the builder refused `version` while
/// the push-pending marker of `wait` is fresh and names this gate's build waits for the push ([`behind_push`]), its time
/// counted into no budget; any other is the outcome. A slot or push wait a poll ends, or a push wait whose marker stops
/// being this build's, calls the builder once more, and the builder admitted the run just before the last such call, or
/// the drain wait's admitted one. `None` for a Ctrl+C during any wait.
pub(super) fn after_waits(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    first: RemoteOutcome,
    wait: SlotWait<'_>,
    console: &mut Console,
) -> Option<Behind> {
    let SlotWait {
        request,
        mut left,
        mut kept,
        waited,
        stage,
        run_called,
        pending,
        emptying,
        holds,
    } = wait;
    let mut watch = pending.map(PushWatch::new);
    let mut waits = BuilderWaits {
        request,
        stage,
        emptying,
        holds,
    };
    let (mut outcome, mut admitted, mut spent) = (first, None, Duration::ZERO);
    let behind = loop {
        let measures = waits.holds.own.is_some();
        let behind = behind_drain(client, call, outcome, (request, &mut *run_called, stage, measures), console)?;
        admitted = behind.admitted.or(admitted);
        outcome = behind.outcome;
        if let Some(watch) = watch.as_mut()
            && watch.waits_on(&outcome, call, console)
        {
            let (next, at) = after_push(client, call, (request, watch, measures), &mut *run_called, console)?;
            outcome = next;
            admitted = at.or(admitted);
            continue;
        }
        let rest = left.saturating_sub(spent);
        let rest = stage.map_or(rest, |stage| stage.wait(Some(rest)));
        if waits.hold_bound(&outcome, rest, call).is_some()
            && let Some((whole, value)) = kept.take().and_then(|(whole, kept)| Some((whole, kept.give_back()?)))
        {
            (left, spent, *waited) = (whole, Duration::ZERO, value);
        }
        let (went, took) = waits.go_on((client, call), (outcome, rest), &mut *run_called, console)?;
        spent += took;
        *waited += took;
        match went {
            Went::NoWait(outcome) => break Behind { outcome, admitted },
            // A run that falls back from its wait was never admitted, whatever call an earlier poll admitted.
            Went::Ended(outcome) => break Behind { outcome, admitted: None },
            Went::On { outcome: next, admitted: at } => {
                outcome = next;
                admitted = at.or(admitted);
            }
        }
    };
    waits.holds.let_go(console);
    Some(behind)
}

/// The waits of one attempt for its builder's slot, for it to empty, and for a critical run that holds it to end.
struct BuilderWaits<'w> {
    request: &'w RunRequest,
    stage: Option<StageClock>,
    emptying: Option<Emptying<'w>>,
    holds: Holds<'w>,
}

/// How a run goes on after an outcome one of [`BuilderWaits`] may be for.
enum Went {
    /// None of them is: the outcome is the attempt's.
    NoWait(RemoteOutcome),
    /// The wait ended the attempt with this refusal.
    Ended(RemoteOutcome),
    /// The outcome the run is judged by next, a poll's or that of the call it made, and when the builder admitted that call.
    On { outcome: RemoteOutcome, admitted: Option<Instant> },
}

impl BuilderWaits<'_> {
    /// How long the run waits behind a hold after `outcome`, `rest` being left of the remote budget ([`Holds::waits_on`]).
    fn hold_bound(&self, outcome: &RemoteOutcome, rest: Duration, call: &RemoteCall<'_>) -> Option<Duration> {
        let stays = self.emptying.as_ref().is_some_and(|emptying| *emptying.stays);
        self.holds.waits_on(outcome, (stays, rest), call)
    }

    /// Waits after `outcome` as [`after_waits`] says, `rest` being left of the remote budget: how the run goes on, and the
    /// time that counts into that budget; `run_called` is set once a call made here began its run call. `None` for a Ctrl+C.
    fn go_on(
        &mut self,
        (client, call): (&mut dyn RemoteClient, &RemoteCall<'_>),
        (outcome, rest): (RemoteOutcome, Duration),
        run_called: &mut bool,
        console: &mut Console,
    ) -> Option<(Went, Duration)> {
        let begun = Instant::now();
        if let Some(bound) = self.hold_bound(&outcome, rest, call) {
            let ended = self.holds.wait(Some((client, call)), outcome, bound, console);
            let counted = self.holds.count(begun.elapsed());
            let went = self.holds.after((client, call), ended?, (self.stage, run_called), console);
            return Some((went, counted));
        }
        self.slot_waited((client, call), (outcome, rest), run_called, console)
    }

    /// [`BuilderWaits::go_on`] for a slot of the builder, or for it to empty, all of whose time counts; the time of the call
    /// it makes once the wait ended is no wait.
    fn slot_waited(
        &mut self,
        (client, call): (&mut dyn RemoteClient, &RemoteCall<'_>),
        (outcome, rest): (RemoteOutcome, Duration),
        run_called: &mut bool,
        console: &mut Console,
    ) -> Option<(Went, Duration)> {
        let waits = match self.emptying.as_mut() {
            Some(emptying) => emptying.waits_on(&outcome, call),
            None => waits_for_slot(&outcome, rest, call),
        };
        if !waits {
            return Some((Went::NoWait(outcome), Duration::ZERO));
        }
        let begun = Instant::now();
        let ended = match self.emptying.as_mut() {
            Some(emptying) => emptying.wait(client, call, (outcome, rest), console),
            None => behind_full(client, (call, &mut self.holds), outcome, (self.request, rest), console),
        };
        let took = begun.elapsed();
        let went = match ended? {
            SlotEnd::Spent(refused) | SlotEnd::Refused(refused) => Went::Ended(refused),
            SlotEnd::Again(outcome) => Went::On { outcome, admitted: None },
            SlotEnd::Polled => {
                let admitted = Some(Instant::now());
                let outcome = call_again(client, call, self.stage);
                *run_called |= outcome.run_called;
                Went::On { outcome, admitted }
            }
        };
        Some((went, took))
    }
}

/// Whether the run of `call` waits for a slot on its builder after `outcome`: the builder refused it `full`, some of the
/// run's remote budget is `left`, and no Ctrl+C was raised during the call, which then ends the run as it would end it.
fn waits_for_slot(outcome: &RemoteOutcome, left: Duration, call: &RemoteCall<'_>) -> bool {
    outcome.fallback() == Some(FallbackReason::Full) && !left.is_zero() && !call.interrupt.is_some_and(Interrupt::is_raised)
}

/// How a routed run's wait for a slot on its builder ([`behind_full`]) ended, when no Ctrl+C ended it.
pub(super) enum SlotEnd {
    /// A poll neither the builder's pool nor its drain refused: the run calls the builder again.
    Polled,
    /// A poll the builder's drain or a run that holds the builder refused, this one: the run waits behind that.
    Again(RemoteOutcome),
    /// The budget was spent: the run is refused `full`, with the outcome of the call that started the wait, or, for a wait
    /// for the builder to empty, with the last outcome that said what it waited for.
    Spent(RemoteOutcome),
    /// A poll of a wait for the builder to empty that ends it with this refusal ([`Emptying::wait`]).
    Refused(RemoteOutcome),
}

/// What the lines a box says as it refuses a run that holds the builder start with: what the run waits for, or why it
/// cannot run there.
const HELD_LINES: [&str; 4] = [
    "gate: waiting for the builder to empty: ",
    "gate: remote builder is held for a measuring run of ",
    "gate: remote builder is full: ",
    "gate: a critical run needs the builder's slot count",
];

/// The box's own line among the lines of `outcome`, the last that says why it did not admit a run that holds the builder
/// ([`HELD_LINES`]); `None` when it said none.
pub(super) fn box_line(outcome: &RemoteOutcome) -> Option<&str> {
    let held = |line: &&String| HELD_LINES.iter().any(|head| line.starts_with(head));
    outcome.lines.iter().rev().find(held).map(String::as_str)
}

/// Whether `outcome` is a refusal by its preflight that says nothing of the builder's work: the builder is unreachable,
/// busy or wedged for now. One at the run call or after it is not, since that call is not made twice for it.
fn unanswered(outcome: &RemoteOutcome) -> bool {
    let silent = matches!(
        outcome.fallback(),
        Some(FallbackReason::Unreachable | FallbackReason::Busy | FallbackReason::Wedged)
    );
    silent && !outcome.run_called
}

/// The wait of a run that holds its builder ([`RunRequest::holds_builder`]) for that builder to empty, over every call of
/// one attempt: it polls the builder's preflight alone with the run's one session, so the claim the box holds for it
/// stands from poll to poll, and says the box's line when it changes and every heartbeat.
pub(super) struct Emptying<'w> {
    /// How long each poll of the builder is after the last.
    poll: Duration,
    beat: Beat,
    /// How long the builder may go without an answer ([`unanswered`]) before the wait ends.
    unanswered: Duration,
    /// Set once the builder said it holds the run's claim while its work ends: the run then never leaves it.
    stays: &'w mut bool,
    /// The last outcome that said what the run waits for; `None` before the wait starts.
    last: Option<RemoteOutcome>,
    /// The line last said; empty before any.
    said: String,
    /// When the builder stopped answering; `None` while it answers.
    silent_since: Option<Instant>,
}

impl<'w> Emptying<'w> {
    /// The wait of a run of `request`, whose seams set its poll and heartbeat as [`SlotWait`] says, which gives up on a
    /// builder silent for `unanswered`; `stays` set once it may no longer go to another builder.
    pub(super) fn new(request: &RunRequest, unanswered: Duration, stays: &'w mut bool) -> Emptying<'w> {
        let seams = &request.test_seams;
        Emptying {
            poll: seams.drain_poll_ms.map_or(wait::DRAIN_POLL, Duration::from_millis),
            beat: Beat::new(seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis)),
            unanswered,
            stays,
            last: None,
            said: String::new(),
            silent_since: None,
        }
    }

    /// Whether the run of `call` waits after `outcome`: the builder's other work goes on, or, once the wait has started, the
    /// builder does not answer. Never after a Ctrl+C raised
    /// during the call, which then ends the run as it would end it.
    fn waits_on(&mut self, outcome: &RemoteOutcome, call: &RemoteCall<'_>) -> bool {
        !call.interrupt.is_some_and(Interrupt::is_raised) && (self.held(outcome) || (self.last.is_some() && unanswered(outcome)))
    }

    /// Whether `outcome` says the run waits for its builder: `going`, or `full` from a box that counts it so, after which it
    /// never leaves that builder.
    fn held(&mut self, outcome: &RemoteOutcome) -> bool {
        match outcome.fallback() {
            Some(FallbackReason::Going | FallbackReason::Full) => {
                *self.stays = true;
                true
            }
            _ => false,
        }
    }

    /// Waits for the builder of `call` to empty after `first`, for what is `left` of the run's budget, its remote slot here
    /// kept: polls every poll. A poll that says the run still waits goes on, and so does one without an answer until the
    /// builder was silent for its limit; that one and a poll refused `uncounted` end the wait as [`SlotEnd::Refused`], and
    /// any other as [`SlotEnd`] says. `None` for a Ctrl+C.
    fn wait(
        &mut self,
        client: &mut dyn RemoteClient,
        call: &RemoteCall<'_>,
        (first, left): (RemoteOutcome, Duration),
        console: &mut Console,
    ) -> Option<SlotEnd> {
        let begun = Instant::now();
        if let Some(silent) = self.heard(first, &call.builder.alias, console) {
            return Some(SlotEnd::Refused(silent));
        }
        loop {
            let rest = left.saturating_sub(begun.elapsed());
            if rest.is_zero() {
                return Some(SlotEnd::Spent(self.last.take().unwrap_or_default()));
            }
            if !slept(self.poll.min(rest), call.interrupt) {
                return None;
            }
            if self.beat.due().is_some() {
                console.wait(&self.said);
            }
            let polled = client.poll_drain(call);
            if call.interrupt.is_some_and(Interrupt::is_raised) {
                return None;
            }
            if let Some(ended) = self.polled(polled, &call.builder.alias, console) {
                return Some(ended);
            }
        }
    }

    /// How the poll that ended `polled` ends the wait on the builder `alias`, as [`Emptying::wait`] says; `None` when the
    /// run waits on.
    fn polled(&mut self, polled: RemoteOutcome, alias: &str, console: &mut Console) -> Option<SlotEnd> {
        if self.held(&polled) || unanswered(&polled) {
            return self.heard(polled, alias, console).map(SlotEnd::Refused);
        }
        self.silent_since = None;
        if polled.draining.is_some() || polled.fallback() == Some(FallbackReason::Critical) {
            return Some(SlotEnd::Again(polled));
        }
        match polled.fallback() {
            Some(FallbackReason::Uncounted) => Some(SlotEnd::Refused(polled)),
            _ => Some(SlotEnd::Polled),
        }
    }

    /// Takes in `outcome` of the builder `alias`, one the run waits on after: its line said when it differs from the one
    /// said last, the builder no longer silent; or one without an answer, which says nothing. `None` when the wait
    /// goes on; `outcome` back once the builder was silent for its limit, which ends it.
    fn heard(&mut self, outcome: RemoteOutcome, alias: &str, console: &mut Console) -> Option<RemoteOutcome> {
        if unanswered(&outcome) {
            let silent = self.silent_since.get_or_insert_with(Instant::now).elapsed();
            return (silent >= self.unanswered).then_some(outcome);
        }
        self.silent_since = None;
        let line = box_line(&outcome).map_or_else(|| format!("gate: waiting for the builder {alias} to empty"), str::to_owned);
        if line != self.said {
            console.wait(&line);
            self.said = line;
        }
        self.last = Some(outcome);
        None
    }
}

/// Waits for a slot on the builder of `call`, which refused the run `full` in `first`, its own slots all held, for what
/// is `left` of the run's remote budget, its remote slot here kept, the poll and the heartbeat read from the seams of
/// `request` as [`SlotWait`] says. It says the waiting line, polls the builder's preflight alone
/// ([`RemoteClient::poll_drain`]) every drain poll, and says the still-waiting line every heartbeat. A poll refused
/// `full` keeps waiting; any other ends the wait as [`SlotEnd`] says, and so does a critical run of this PC that took the
/// builder meanwhile (`holds`), before any poll of it. `None` for a Ctrl+C during the wait.
fn behind_full(
    client: &mut dyn RemoteClient,
    (call, holds): (&RemoteCall<'_>, &mut Holds<'_>),
    first: RemoteOutcome,
    (request, left): (&RunRequest, Duration),
    console: &mut Console,
) -> Option<SlotEnd> {
    let alias = &call.builder.alias;
    console.wait(&format!("gate: waiting for a slot on the builder {alias} (its slots are all held)"));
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
            console.wait(&format!("gate: still waiting for a slot on the builder {alias} ({} s)", waited.as_secs()));
        }
        if let ControlFlow::Break(ended) = slot_asked(client, (call, holds), console) {
            return ended;
        }
    }
}

/// One ask of [`behind_full`] once its poll is due, none while a critical run of this PC holds the builder. Breaks with how
/// the wait ended, `None` for a Ctrl+C.
fn slot_asked(
    client: &mut dyn RemoteClient,
    (call, holds): (&RemoteCall<'_>, &mut Holds<'_>),
    console: &mut Console,
) -> ControlFlow<Option<SlotEnd>> {
    if let Some(measuring) = holds.standing(console) {
        return ControlFlow::Break(Some(SlotEnd::Again(kept_off(&measuring))));
    }
    let polled = client.poll_drain(call);
    if call.interrupt.is_some_and(Interrupt::is_raised) {
        return ControlFlow::Break(None);
    }
    if polled.draining.is_some() {
        return ControlFlow::Break(Some(SlotEnd::Again(polled)));
    }
    match polled.fallback() {
        Some(FallbackReason::Full) => ControlFlow::Continue(()),
        Some(FallbackReason::Critical) => ControlFlow::Break(Some(SlotEnd::Again(polled))),
        _ => ControlFlow::Break(Some(SlotEnd::Polled)),
    }
}

/// The refusal `critical` of a run that never called its builder, as the marker of `measuring` stands there; its detail
/// says what the builder is held for.
pub(super) fn kept_off(measuring: &Measuring) -> RemoteOutcome {
    RemoteOutcome::refused(FallbackReason::Critical, measuring.held_for())
}

/// Whether `detail`, a refusal's, is that of a run a marker of this PC kept off its builder ([`kept_off`]).
pub(super) fn never_called(reason: FallbackReason, detail: Option<&str>) -> bool {
    reason == FallbackReason::Critical && detail.is_some_and(|detail| detail.starts_with(HELD_FOR))
}

/// What the refusal `critical` of `outcome` says the builder is held for: its detail for a run that never called it, else
/// the repo the box's own line names.
fn held_text(outcome: &RemoteOutcome) -> String {
    if let Some(detail) = outcome.detail.as_deref().filter(|detail| detail.starts_with(HELD_FOR)) {
        return detail.to_owned();
    }
    let repo = box_line(outcome).and_then(|line| line.strip_prefix(HELD_LINES[1])?.split_once(" since "));
    let repo = repo.map(|(repo, _)| repo.to_owned());
    Measuring { repo }.held_for()
}

/// The builder a wait stands on and the run that waits.
#[derive(Clone, Copy)]
pub(super) struct HoldSite<'s> {
    /// The state root.
    pub(super) state: &'s Path,
    /// The builder's id, `None` for `host`, and its alias.
    pub(super) id: Option<&'s str>,
    pub(super) alias: &'s str,
    pub(super) session: &'s str,
    pub(super) interrupt: Option<Interrupt>,
}

impl<'s> HoldSite<'s> {
    /// The site of `call`.
    pub(super) fn of(call: &RemoteCall<'s>) -> HoldSite<'s> {
        HoldSite {
            state: call.state_dir,
            id: call.builder.id.as_deref(),
            alias: &call.builder.alias,
            session: call.session,
            interrupt: call.interrupt,
        }
    }
}

/// How often and how long a wait behind a run that holds a builder does each of its steps.
#[derive(Clone, Copy)]
pub(super) struct HoldTimes {
    /// How often it looks at the measuring markers.
    pub(super) watch: Duration,
    /// How often it asks a builder no marker stands for.
    pub(super) poll: Duration,
    /// What a critical run lets pass once the marker it waited behind is gone ([`wait::HOLD_TURN`]).
    pub(super) turn: Duration,
    pub(super) heartbeat: Duration,
    /// How long the builder may go without an answer ([`unanswered`]) before the wait ends.
    pub(super) unanswered: Duration,
}

impl HoldTimes {
    /// The times of a run of `request`: its drain poll and heartbeat seams where they are given.
    pub(super) fn of(request: &RunRequest) -> HoldTimes {
        let seam = request.test_seams.drain_poll_ms.map(Duration::from_millis);
        HoldTimes {
            watch: seam.unwrap_or(wait::HOLD_WATCH),
            poll: seam.unwrap_or(wait::HOLD_POLL),
            turn: seam.unwrap_or(wait::HOLD_TURN),
            heartbeat: request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis),
            unanswered: wait::CRITICAL_UNANSWERED,
        }
    }
}

/// The waits of a routed run on one builder behind the critical runs that hold it, and, for a run that is one itself
/// (`critical`), its own measuring marker. The marker is held from before the run's first call to the end of its
/// attempt, but for its waits behind another's: a run that waits holds none, so the runs behind it see only a run that
/// measures.
pub(super) struct Holds<'w> {
    pub(super) site: HoldSite<'w>,
    pub(super) times: HoldTimes,
    pub(super) critical: bool,
    /// Whether the run goes to another builder rather than wait on this one.
    pub(super) elsewhere: bool,
    /// The most the run waits behind holds in all; `None` for a run whose waits count into its remote budget, which then
    /// bounds them.
    pub(super) limit: Option<Duration>,
    /// The time the run waited behind holds so far, on every builder.
    pub(super) behind: &'w mut Duration,
    pub(super) own: Option<drain::Marker>,
    pub(super) said: drain::ProbeSaid,
}

/// How a wait behind a run that holds a builder ended, when no Ctrl+C ended it.
pub(super) enum HoldEnd {
    /// The marker the run watched is gone: the run calls the builder.
    Gone,
    /// The builder's preflight passed, or refused the run for what no wait is for: the run calls the builder at once.
    Polled,
    /// A poll refused for another wait's reason, this one.
    Again(RemoteOutcome),
    /// The bound was spent, with the last refusal `critical`.
    Spent(RemoteOutcome),
    /// The builder did not answer for as long as the wait bears, this being the last poll.
    Refused(RemoteOutcome),
}

/// How an attempt on a builder starts ([`Holds::first`]).
pub(super) enum Starts {
    /// It calls the builder, unless a marker keeps it off.
    Calls,
    /// It calls the builder once more, which admitted its preflight already ([`Holds::first`]).
    CallsAgain,
    /// It goes on from this refusal, with no call for it.
    Refused(Box<RemoteOutcome>),
}

/// What one wait behind a hold has seen so far.
struct HoldSeen {
    /// The last refusal `critical`.
    last: RemoteOutcome,
    /// Whether a marker of this PC stood.
    marker: bool,
    /// When the builder was last asked.
    asked: Instant,
    /// When the builder stopped answering; `None` while it answers.
    silent_since: Option<Instant>,
}

impl Holds<'_> {
    /// The outcome the attempt of `call` starts from, as `starts` says. A retry looks at no marker ([`Holds::begin`]): the
    /// builder holds its claim, which a run kept off now would leave there while it waits.
    pub(super) fn first(
        &mut self,
        starts: Starts,
        (client, call): (&mut dyn RemoteClient, &RemoteCall<'_>),
        stage: Option<StageClock>,
        console: &mut Console,
    ) -> RemoteOutcome {
        match starts {
            Starts::Calls => self.begin(client, call, stage, console),
            Starts::CallsAgain => {
                self.hold_own(call, console);
                call_again(client, call, stage)
            }
            Starts::Refused(outcome) => *outcome,
        }
    }

    /// The critical run of this PC whose marker stands for the builder.
    fn standing(&mut self, console: &mut Console) -> Option<Measuring> {
        drain::measuring_now(self.site.state, self.site.id, console, &mut self.said)
    }

    /// Calls the builder of `call` for the first time, or once a marker is gone, unless another run's marker stands, which
    /// keeps the run off it with no call ([`kept_off`]). A critical run takes its own marker first. A commit's `stage` is
    /// sent what is left of its ceiling.
    pub(super) fn begin(
        &mut self,
        client: &mut dyn RemoteClient,
        call: &RemoteCall<'_>,
        stage: Option<StageClock>,
        console: &mut Console,
    ) -> RemoteOutcome {
        if self.own.is_none()
            && let Some(measuring) = self.standing(console)
        {
            return kept_off(&measuring);
        }
        self.hold_own(call, console);
        call_again(client, call, stage)
    }

    /// Holds the measuring marker of the critical run of `call`, which goes on without one, said, when it cannot be held;
    /// nothing for any other run, or one that holds its marker.
    fn hold_own(&mut self, call: &RemoteCall<'_>, console: &mut Console) {
        if !self.critical || self.own.is_some() {
            return;
        }
        let (site, command) = (self.site, call.words.join(" "));
        match drain::Marker::measuring(site.state, site.id, site.session, (call.repo, &command)) {
            Ok(marker) => self.own = Some(marker),
            Err(error) => {
                let folder = v1::measuring_marker_dir(site.state, site.id);
                console.wait(&format!(
                    "gate: cannot hold a measuring marker in {}: {}; this PC's other runs may call the builder",
                    gate_router::escaped(&folder.to_string_lossy()),
                    gate_router::escaped(&error.to_string())
                ));
            }
        }
    }

    /// Lets the run's own measuring marker go.
    pub(super) fn let_go(&mut self, console: &mut Console) {
        end_marker(self.own.take(), console);
    }

    /// How long the run of `call` may wait behind the hold `outcome` says, `rest` being left of its remote budget; `None` when
    /// it does not wait: another refusal, a Ctrl+C raised during the call, no time left, or another builder to go to,
    /// which a run that `stays` never does.
    fn waits_on(&self, outcome: &RemoteOutcome, (stays, rest): (bool, Duration), call: &RemoteCall<'_>) -> Option<Duration> {
        let goes = self.elsewhere && !stays;
        if outcome.fallback() != Some(FallbackReason::Critical) || goes || call.interrupt.is_some_and(Interrupt::is_raised) {
            return None;
        }
        let bound = self.limit.map_or(rest, |limit| limit.saturating_sub(*self.behind));
        (!bound.is_zero()).then_some(bound)
    }

    /// Counts `took`, the time of one wait: into the time behind holds, or, for a run whose waits its remote budget bounds,
    /// back to be counted into that.
    pub(super) fn count(&mut self, took: Duration) -> Duration {
        if self.limit.is_none() {
            return took;
        }
        *self.behind += took;
        Duration::ZERO
    }

    /// Waits for the run that holds the builder, which refused this one in `first`, to end, for up to `left`, holding a
    /// hold-wait marker, so the runs behind this one do not count the time, and no measuring marker of its own. It says the
    /// waiting line, and the still-waiting line every heartbeat. While a marker of this PC stands it only watches that;
    /// with none it asks the builder's preflight every poll through `asks`, `None` for a run with no remote slot, which
    /// waits behind a marker alone. `None` for a Ctrl+C.
    pub(super) fn wait(
        &mut self,
        mut asks: Option<(&mut dyn RemoteClient, &RemoteCall<'_>)>,
        first: RemoteOutcome,
        left: Duration,
        console: &mut Console,
    ) -> Option<HoldEnd> {
        self.let_go(console);
        let marker = held_marker(self.site, MarkerKind::HoldWait, console);
        console.wait(&format!("gate: waiting for {}: {}", self.site.alias, held_text(&first)));
        let mut beat = Beat::new(self.times.heartbeat);
        let begun = Instant::now();
        let mut seen = HoldSeen {
            marker: never_called(FallbackReason::Critical, first.detail.as_deref()),
            last: first,
            asked: begun,
            silent_since: None,
        };
        let ended = loop {
            let rest = left.saturating_sub(begun.elapsed());
            if rest.is_zero() {
                break Some(HoldEnd::Spent(seen.last));
            }
            if let ControlFlow::Break(ended) = self.looked(&mut asks, &mut seen, rest, console) {
                break ended;
            }
            if !slept(self.times.watch.min(rest), self.site.interrupt) {
                break None;
            }
            if let Some(waited) = beat.due() {
                console.wait(&format!(
                    "gate: still waiting for {}: {} ({} s)",
                    self.site.alias,
                    held_text(&seen.last),
                    waited.as_secs()
                ));
            }
        };
        end_marker(marker, console);
        // A Ctrl+C that came as the hold ended makes no call.
        ended.filter(|_| !self.site.interrupt.is_some_and(Interrupt::is_raised))
    }

    /// One look of [`Holds::wait`], with `rest` of its bound left: at the marker, and, when none stood, at the builder once
    /// its poll is due. Breaks with how the wait ended, `None` for a Ctrl+C.
    fn looked(
        &mut self,
        asks: &mut Option<(&mut dyn RemoteClient, &RemoteCall<'_>)>,
        seen: &mut HoldSeen,
        rest: Duration,
        console: &mut Console,
    ) -> ControlFlow<Option<HoldEnd>> {
        if let Some(measuring) = self.standing(console) {
            seen.marker = true;
            seen.silent_since = None;
            if measuring.repo.is_some() {
                seen.last = kept_off(&measuring);
            }
            return ControlFlow::Continue(());
        }
        if seen.marker {
            return self.gone(rest, console);
        }
        let Some((client, call)) = asks else {
            return ControlFlow::Break(Some(HoldEnd::Gone));
        };
        if seen.asked.elapsed() < self.times.poll {
            return ControlFlow::Continue(());
        }
        let polled = client.poll_drain(call);
        seen.asked = Instant::now();
        if self.site.interrupt.is_some_and(Interrupt::is_raised) {
            return ControlFlow::Break(None);
        }
        seen.answered(polled, self.times.unanswered)
    }

    /// The marker the wait stood behind is gone, `rest` of its bound left: a critical run lets its turn pass first and waits
    /// on when another marker came meanwhile or the bound ended it.
    fn gone(&mut self, rest: Duration, console: &mut Console) -> ControlFlow<Option<HoldEnd>> {
        if !self.critical {
            return ControlFlow::Break(Some(HoldEnd::Gone));
        }
        if !slept(self.times.turn.min(rest), self.site.interrupt) {
            return ControlFlow::Break(None);
        }
        if rest <= self.times.turn || self.standing(console).is_some() {
            return ControlFlow::Continue(());
        }
        ControlFlow::Break(Some(HoldEnd::Gone))
    }

    /// How the run of `call` goes on once a wait behind a hold ended as `ended`: it calls the builder of `client` again once
    /// the marker is gone or a poll passed, a poll's admission used at once; `run_called` is set once that call began its
    /// run call. A critical run holds its own marker again before it calls, and before it goes on into another wait on the
    /// builder, which has its claim by then.
    fn after(
        &mut self,
        (client, call): (&mut dyn RemoteClient, &RemoteCall<'_>),
        ended: HoldEnd,
        (stage, run_called): (Option<StageClock>, &mut bool),
        console: &mut Console,
    ) -> Went {
        let admitted = Some(Instant::now());
        let outcome = match ended {
            HoldEnd::Spent(refused) | HoldEnd::Refused(refused) => return Went::Ended(refused),
            HoldEnd::Again(outcome) => {
                self.hold_own(call, console);
                return Went::On { outcome, admitted: None };
            }
            HoldEnd::Gone => self.begin(client, call, stage, console),
            HoldEnd::Polled => {
                self.hold_own(call, console);
                call_again(client, call, stage)
            }
        };
        *run_called |= outcome.run_called;
        Went::On { outcome, admitted }
    }
}

impl HoldSeen {
    /// Takes in the poll that ended `polled` of a builder no marker stands for, which may go `limit` without an answer:
    /// `critical` waits on, and so does no answer until then.
    fn answered(&mut self, polled: RemoteOutcome, limit: Duration) -> ControlFlow<Option<HoldEnd>> {
        if unanswered(&polled) {
            let silent = self.silent_since.get_or_insert_with(Instant::now).elapsed();
            return if silent >= limit {
                ControlFlow::Break(Some(HoldEnd::Refused(polled)))
            } else {
                ControlFlow::Continue(())
            };
        }
        self.silent_since = None;
        if polled.draining.is_some() {
            return ControlFlow::Break(Some(HoldEnd::Again(polled)));
        }
        match polled.fallback() {
            Some(FallbackReason::Critical) => {
                self.last = polled;
                ControlFlow::Continue(())
            }
            Some(FallbackReason::Full | FallbackReason::Going | FallbackReason::Uncounted) => ControlFlow::Break(Some(HoldEnd::Again(polled))),
            _ => ControlFlow::Break(Some(HoldEnd::Polled)),
        }
    }
}

/// How a routed run goes on after its call: the outcome of its last attempt, and when the builder admitted that
/// attempt after a wait for a slot there or behind its drain, `None` for a run that never waited and for one that fell
/// back from its wait.
pub(super) struct Behind {
    pub(super) outcome: RemoteOutcome,
    pub(super) admitted: Option<Instant>,
}

/// What a whole wait behind the builder drain goes by, every stretch of it ([`behind_drain`]).
struct DrainWait {
    /// How long each poll of the builder is after the last.
    asks: Asks,
    beat: Beat,
    /// The clock of a commit's stage, `None` for any other run.
    stage: Option<StageClock>,
    /// The notes of a builder out of reach the log has already ([`poll_answer`]).
    noted: HashSet<String>,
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
/// wait: polls the builder every poll of `wait` and says the still-waiting line whenever its beat says it is due; `None`
/// once a Ctrl+C ends the wait. A commit's stage whose clock lets it wait no longer is refused `full`.
fn waited_out(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    mut drain: Drain,
    wait: &mut DrainWait,
    console: &mut Console,
) -> Option<WaitEnd> {
    loop {
        let poll = wait.asks.pause(HoldSite::of(call), console);
        let nap = wait.stage.map_or(poll, |stage| stage.wait(Some(poll)));
        if !slept(nap, call.interrupt) {
            return None;
        }
        if wait.stage.is_some() && nap.is_zero() {
            let why = "the builder's drain outlasted the stage's wait".to_owned();
            return Some(WaitEnd::Ended(Box::new(RemoteOutcome::refused(FallbackReason::Full, why))));
        }
        if let Some(waited) = wait.beat.due() {
            console.wait(&drain_still_waiting_line(waited, drain.place));
        }
        match poll_answer(client.poll_drain(call), drain, &mut wait.noted, console) {
            Answer::Waiting(standing) => drain = standing,
            Answer::Ended(outcome) => return Some(WaitEnd::Ended(outcome)),
            Answer::Polled { passed } => return Some(WaitEnd::Polled { last: drain, passed }),
        }
    }
}

/// The marker of `kind` of a wait at `site`, held; `None`, said, when it cannot be, and the run waits without one.
fn held_marker(site: HoldSite<'_>, kind: MarkerKind, console: &mut Console) -> Option<drain::Marker> {
    match drain::Marker::hold(site.state, (kind, site.id), site.session) {
        Ok(marker) => Some(marker),
        Err(error) => {
            let folder = kind.folder(site.state, site.id);
            console.wait(&format!(
                "gate: cannot hold a {} in {}: {}; the run waits without one",
                kind.name(),
                gate_router::escaped(&folder.to_string_lossy()),
                gate_router::escaped(&error.to_string())
            ));
            None
        }
    }
}

/// Lets `marker` go, saying why its file could not be removed.
fn end_marker(marker: Option<drain::Marker>, console: &mut Console) {
    let Some(marker) = marker else {
        return;
    };
    let path = marker.path().to_owned();
    if let Err(error) = marker.end() {
        console.wait(&format!(
            "gate: cannot remove the marker {}: {}",
            gate_router::escaped(&path.to_string_lossy()),
            gate_router::escaped(&error.to_string())
        ));
    }
}

/// What one drain poll answered a run waiting behind the drain that last said `drain`.
pub(super) enum Answer {
    /// The drain still holds the run back, as this says.
    Waiting(Drain),
    /// The builder could not be reached, or was wedged, after the last barrier lapsed: the run falls back with this outcome.
    Ended(Box<RemoteOutcome>),
    /// The drain no longer refused the poll, whose preflight `passed` when the builder admitted the run.
    Polled { passed: bool },
}

/// What the poll that ended `polled` answered a run whose last drain seen is `drain`: an unreachable or wedged
/// builder, or a poll the client killed, is still waiting while that drain's barrier stands, noted in the log alone, each
/// text the first time the wait notes it, by the texts it has `noted`.
pub(super) fn poll_answer(polled: RemoteOutcome, drain: Drain, noted: &mut HashSet<String>, console: &mut Console) -> Answer {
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
        let note = format!(
            "gate: the builder is {why} while its drain stands (it lapses at {} UTC); still waiting",
            utc_clock(drain.lapses)
        );
        if !noted.contains(&note) {
            console.wait_note(&note);
            noted.insert(note);
        }
        return Answer::Waiting(drain);
    }
    Answer::Ended(Box::new(polled))
}

/// The line a routed run says once as it starts to wait behind the builder's `drain`, the barrier's times left out when
/// the box said none stands, and its place when the box gave it none.
pub(super) fn drain_waiting_line(drain: Drain) -> String {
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
