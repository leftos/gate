//! The waits on a builder before or between calls: its drain, a pending push, a full pool.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use gate_wire::build_version;

use gate_args::RunRequest;
use gate_state::{FallbackReason, v1};
use gate_win32::Interrupt;
use jiff::Timestamp;

use crate::console::Console;
use crate::installed;
use crate::remote::drain::{self, Drain, utc_clock};
use crate::remote::{RemoteCall, RemoteClient, RemoteOutcome};
use crate::wait;

use super::commit_stage::StageClock;
use super::key_wait::{Beat, slept};

/// The outcome a routed run of `request` goes on with once `first`, the outcome of its `call`, ended: `first` itself,
/// unless the builder's drain refused it. Then the run waits behind the drain, its key and remote slot kept: it says
/// the waiting line and the still-waiting line every heartbeat, and polls the builder ([`RemoteClient::poll_drain`])
/// every drain poll, each poll's barrier the last one seen. An unreachable poll is still waiting, said in the log only,
/// until that barrier lapses, and is the outcome after. Any other poll the drain does not refuse starts a fresh attempt,
/// whose outcome it is, unless the drain refused that attempt too, which says the waiting line again and waits again
/// from the poll; a poll whose preflight passed is the builder's admission, and says the run's admitted line first.
/// While it waits it holds its drain marker ([`drain::Marker`]), let go once the wait ends. `run_called` is set once
/// `first` or any attempt of the wait began its run call, a wait a Ctrl+C ends included. `None` for a Ctrl+C during
/// the wait. A commit's `stage` waits no longer than its clock lets it, and is then refused `full`.
pub(super) fn behind_drain(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    first: RemoteOutcome,
    (request, run_called, stage): (&RunRequest, &mut bool, Option<StageClock>),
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
        poll: request.test_seams.drain_poll_ms.map_or(wait::DRAIN_POLL, Duration::from_millis),
        beat: Beat::new(request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis)),
        stage,
        noted: HashSet::new(),
    };
    loop {
        console.wait(&drain_waiting_line(drain));
        let marker = held_marker(call, console);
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
/// it hold their bounds off; the poll and heartbeat read from the seams of `request` as [`SlotWait`] says. It says the
/// waiting line, and each pass sleeps a drain poll, never past the marker's deadline, says the still-waiting line when
/// a heartbeat is due, judges the marker of `watch` and, while it is still this build's and fresh, polls the builder's
/// preflight alone ([`RemoteClient::poll_drain`]). A poll refused `version` keeps waiting; a poll the drain refused is
/// [`PushEnd::Drained`]; any other poll, or a marker no longer this build's and fresh, said, is [`PushEnd::Recall`],
/// and the run calls the builder again. Its time counts into no remote budget. `None` for a Ctrl+C during the wait.
pub(super) fn behind_push(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
    (request, watch): (&RunRequest, &mut PushWatch),
    console: &mut Console,
) -> Option<PushEnd> {
    let alias = &call.builder.alias;
    let own = build_version();
    console.wait(&format!(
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
/// the remote budget but for a commit's stage; one the builder refused `full` while some of the budget is `left` waits for a slot there
/// ([`behind_full`]), or, for a run that holds its builder, for the builder to empty ([`Emptying::wait`]), whose own time
/// alone counts into the `waited` of `wait`; one the builder refused `version` while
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
        left,
        waited,
        stage,
        run_called,
        pending,
        mut emptying,
    } = wait;
    let mut watch = pending.map(PushWatch::new);
    let (mut outcome, mut admitted, mut spent) = (first, None, Duration::ZERO);
    loop {
        let behind = behind_drain(client, call, outcome, (request, &mut *run_called, stage), console)?;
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
        let rest = stage.map_or(rest, |stage| stage.wait(Some(rest)));
        let waits = match emptying.as_mut() {
            Some(emptying) => emptying.waits_on(&outcome, call),
            None => waits_for_slot(&outcome, rest, call),
        };
        if !waits {
            return Some(Behind { outcome, admitted });
        }
        let begun = Instant::now();
        let ended = match emptying.as_mut() {
            Some(emptying) => emptying.wait(client, call, (outcome, rest), console),
            None => behind_full(client, call, outcome, (request, rest), console),
        };
        let took = begun.elapsed();
        spent += took;
        *waited += took;
        match ended? {
            // A run that falls back from its wait was never admitted, whatever call an earlier poll admitted.
            SlotEnd::Spent(refused) | SlotEnd::Refused(refused) => {
                return Some(Behind {
                    outcome: refused,
                    admitted: None,
                });
            }
            SlotEnd::Drained(polled) => outcome = polled,
            SlotEnd::Polled => {
                admitted = Some(Instant::now());
                outcome = call_again(client, call, stage);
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
pub(super) enum SlotEnd {
    /// A poll neither the builder's pool nor its drain refused: the run calls the builder again.
    Polled,
    /// A poll the builder's drain refused, this one: the run waits behind the drain.
    Drained(RemoteOutcome),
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
    /// Whether another builder is left for a run refused `critical`, which then goes there rather than wait.
    elsewhere: bool,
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
    /// builder silent for `unanswered`; `elsewhere` when another builder is left, and `stays` set once it may no longer go
    /// there.
    pub(super) fn new(request: &RunRequest, unanswered: Duration, elsewhere: bool, stays: &'w mut bool) -> Emptying<'w> {
        let seams = &request.test_seams;
        Emptying {
            poll: seams.drain_poll_ms.map_or(wait::DRAIN_POLL, Duration::from_millis),
            beat: Beat::new(seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis)),
            unanswered,
            elsewhere,
            stays,
            last: None,
            said: String::new(),
            silent_since: None,
        }
    }

    /// Whether the run of `call` waits after `outcome`: the builder's other work goes on, another run holds the builder and
    /// no other builder is left, or, once the wait has started, the builder does not answer. Never after a Ctrl+C raised
    /// during the call, which then ends the run as it would end it.
    fn waits_on(&mut self, outcome: &RemoteOutcome, call: &RemoteCall<'_>) -> bool {
        !call.interrupt.is_some_and(Interrupt::is_raised) && (self.held(outcome) || (self.last.is_some() && unanswered(outcome)))
    }

    /// Whether `outcome` says the run waits for its builder: `going`, or `full` from a box that counts it so, after which it
    /// never leaves that builder; or `critical` while it may not go elsewhere.
    fn held(&mut self, outcome: &RemoteOutcome) -> bool {
        match outcome.fallback() {
            Some(FallbackReason::Going | FallbackReason::Full) => {
                *self.stays = true;
                true
            }
            Some(FallbackReason::Critical) => *self.stays || !self.elsewhere,
            _ => false,
        }
    }

    /// Waits for the builder of `call` to empty after `first`, for what is `left` of the run's budget, its remote slot here
    /// kept: polls every poll. A poll that says the run still waits goes on, and so does one without an answer until the
    /// builder was silent for its limit; that one, a poll refused `uncounted` and one refused `critical` while another
    /// builder is left end the wait as [`SlotEnd::Refused`], and any other as [`SlotEnd`] says. `None` for a Ctrl+C.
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
        if polled.draining.is_some() {
            return Some(SlotEnd::Drained(polled));
        }
        match polled.fallback() {
            Some(FallbackReason::Uncounted | FallbackReason::Critical) => Some(SlotEnd::Refused(polled)),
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
/// `full` keeps waiting; any other ends the wait as [`SlotEnd`] says. `None` for a Ctrl+C during the wait.
pub(super) fn behind_full(
    client: &mut dyn RemoteClient,
    call: &RemoteCall<'_>,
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

/// Whether `outcome` is the builder's own refusal of a run that finds no room there: `full`, its slots all held, or
/// `critical`, another run holding the builder alone.
fn builder_full(outcome: &RemoteOutcome) -> bool {
    matches!(outcome.fallback(), Some(FallbackReason::Full | FallbackReason::Critical))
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
    poll: Duration,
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
        let nap = wait.stage.map_or(wait.poll, |stage| stage.wait(Some(wait.poll)));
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

/// The drain marker of the wait of `call` behind its builder's drain, held; `None`, said, when it cannot be, and the
/// run waits without one.
fn held_marker(call: &RemoteCall<'_>, console: &mut Console) -> Option<drain::Marker> {
    match drain::Marker::hold(call.state_dir, call.builder.id.as_deref(), call.session) {
        Ok(marker) => Some(marker),
        Err(error) => {
            let folder = v1::drain_marker_dir(call.state_dir, call.builder.id.as_deref());
            console.wait(&format!(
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
        console.wait(&format!(
            "gate: cannot remove the drain marker {}: {}",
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
