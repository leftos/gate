//! The work folder's key, its lanes, the desktop queue and the bounds of their waits.

use std::fs::OpenOptions;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use std::{fs, io};

use gate_args::RunRequest;
use gate_router::{MOST_LANES, RemoteRun, lane_key};
use gate_state::{FallbackReason, JournalEvent, KernelObject, key_hash, v1};
use gate_win32::{AcquireError, Interrupt, NamedMutex, OwnedMutexGuard};
use jiff::Timestamp;

use crate::console::Console;
use crate::durations::{Usual, span_text};
use crate::remote::drain;
use crate::remote::{self, KEY_WAIT_SLICE, KeyHold, KeyWait, LaneCall, RemoteCall, RemoteClient, RemoteOutcome};
use crate::slots::Survey;
use crate::wait::{self, Uncounted};
use crate::warm;
use crate::worktree_record;

use super::commit_stage::StageClock;
use super::remote_call::{CallParts, Remotely, call_of, routed_env, waits_its_ceiling, warmth_of};
use super::{BRIEF_KEY_WAIT, HOLDER_GRACE, KEY_WAIT, KeyTake, Run, Untaken};

/// The figures a run runs under, which its claims, its watch, its remote call and its passed line read: its ceiling in
/// whole seconds, and the usual p90 of the slot it took, which the hang hint reads, the local watch's or the remote
/// client's; `None` without one.
#[derive(Clone, Copy)]
pub(super) struct Figures {
    pub(super) ceiling: u64,
    pub(super) usual: Option<Usual>,
}

/// The work folder of its worktree a routed run that may use the later ones took ([`Run::take_key`]).
pub(super) struct Lane {
    /// Its number, 1 for the worktree's own ([`lane_key`]).
    pub(super) number: u32,
    /// The worktree's own work-folder key, which names its records.
    pub(super) base: String,
    /// The run's key-wait bound, which its waits for a worktree lock take too ([`LaneCall::worktree_wait`]).
    worktree_wait: Duration,
}

impl Lane {
    /// What the run's client calls carry of it.
    pub(super) fn call(&self) -> LaneCall<'_> {
        LaneCall {
            base: &self.base,
            worktree_wait: self.worktree_wait,
        }
    }
}

/// The work folder's key a routed run took ([`Run::take_key`]).
pub(super) struct KeyTaken {
    /// The key's lock; `None` for a client that takes none.
    pub(super) held: Option<OwnedMutexGuard>,
    /// How long the run waited for it, the time its bound did not count left out ([`Bound::counted`]).
    pub(super) waited: Duration,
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

/// When a wait's still-waiting lines are due: every period from the wait's start.
pub(super) struct Beat {
    begun: Instant,
    period: Duration,
    next: Duration,
}

impl Beat {
    pub(super) fn new(period: Duration) -> Beat {
        Beat {
            begun: Instant::now(),
            period,
            next: period,
        }
    }

    /// The time waited so far when a still-waiting line is due now, which moves the next one to the first period
    /// after it, skipping any missed; else `None`.
    pub(super) fn due(&mut self) -> Option<Duration> {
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

/// What the live claims say of the run that holds a work folder.
enum Holder {
    /// No live claim names the folder's key: a run writes its claim when it takes its builder slot, so a holder still
    /// queued for one has none.
    Unclaimed,
    /// The holder's claim: the builder it names, and what the holder has left of its usual run time, in seconds, below
    /// zero once past it; `None` for a claim that carries no usual.
    Claimed { host: Option<String>, left: Option<f64> },
    /// No readable live claim names the folder's key, and the claims, or one of them, could not be read, so the holder may
    /// have a claim all the same.
    Unread,
}

impl Holder {
    /// The builder the holder's claim names; `None` without a claim that names one.
    fn host(self) -> Option<String> {
        match self {
            Holder::Claimed { host, .. } => host,
            Holder::Unclaimed | Holder::Unread => None,
        }
    }
}

/// What a routed run's wait for its work folder reads of the key's holder once the wait is past its bound
/// ([`Run::waited_key`]): it waits on while the holder ends soon by its usual run time ([`holder_ends_soon`]), up to the
/// bound and the run's own ceiling, or, for a run with an `unclaimed` limit, while no claim names the holder, up to that
/// limit; it falls back busy for a holder whose claim carries no usual.
struct PastBound<'p> {
    /// The work folder's key, whose holder's live claim the wait reads.
    key: &'p str,
    /// Whether the wait may go past its bound at all: not for a run that never runs here (a desktop, --lock, --godot,
    /// --os or pinned run, [`Run::not_here`]), which ends rather than run here.
    allowed: bool,
    /// The run's own ceiling.
    ceiling: Duration,
    /// How long the whole wait may last: its bound and the run's ceiling.
    cap: Duration,
    /// How long the whole wait may last while no claim names the holder; `None` for a run that keeps its bound then: one
    /// that waits its ceiling, a commit's stage, or a gate in a commit's hooks.
    unclaimed: Option<Duration>,
    /// The holder as last read; `None` when it is to be read again, at the first pass past the bound and after each
    /// heartbeat.
    holder: Option<Holder>,
    /// Whether the past-bound line was said.
    said: bool,
    /// Whether the line of a holder no claim names was said.
    unclaimed_said: bool,
    /// The reader of the live claims, each problem in reading them said once a wait.
    survey: Survey,
}

impl PastBound<'_> {
    /// Whether a wait of `waited`, past its bound, waits on for the key's holder under `state`, read when no read of it
    /// stands; the first time it does, the wait says so.
    fn waits_on(&mut self, waited: Duration, state: &Path, console: &mut Console) -> bool {
        if !self.allowed {
            return false;
        }
        let holder = match self.holder.take() {
            Some(read) => read,
            None => holder_now(&mut self.survey, state, self.key, console),
        };
        let waits = match &holder {
            Holder::Unclaimed => self.waits_unclaimed(waited, console),
            Holder::Claimed { host, left } => self.waits_claimed(waited, (host.as_deref(), *left), console),
            Holder::Unread => false,
        };
        self.holder = Some(holder);
        waits
    }

    /// Whether a wait of `waited` waits on for a holder no live claim names, saying so the first time.
    fn waits_unclaimed(&mut self, waited: Duration, console: &mut Console) -> bool {
        if self.unclaimed.is_none_or(|limit| waited >= limit) {
            return false;
        }
        say_once(console, &mut self.unclaimed_said, UNCLAIMED_LINE);
        true
    }

    /// Whether a wait of `waited` waits on for a holder whose claim names the builder `host` and leaves `left` of its
    /// usual run time, saying so the first time.
    fn waits_claimed(&mut self, waited: Duration, (host, left): (Option<&str>, Option<f64>), console: &mut Console) -> bool {
        if waited >= self.cap || !holder_ends_soon(left, self.ceiling) {
            return false;
        }
        say_once(console, &mut self.said, &past_bound_line(host, left));
        true
    }

    /// Has the next pass past the bound read the holder again, as each heartbeat does.
    fn read_again(&mut self) {
        self.holder = None;
    }

    /// The builder the holder's live claim under `state` names now, for the still-waiting line; `None` for no claim.
    fn host_now(&mut self, state: &Path, console: &mut Console) -> Option<String> {
        holder_now(&mut self.survey, state, self.key, console).host()
    }
}

/// What a wait for the work folder says once it goes past its bound for a holder no live claim names.
const UNCLAIMED_LINE: &str = "gate: waiting past the work folder wait: the run holding it has not started on a builder yet";

/// How a line about a work folder names the builder its holder runs on, by the `host` of the holder's live claim:
/// nothing when no claim names one.
fn on_holder(host: Option<&str>) -> String {
    host.map_or_else(String::new, |host| format!(" on {host}"))
}

/// The line a wait for the work folder says once it goes past its bound for a holder on the builder `host` with `left`
/// of its usual run time: what is left, by the gate's figure rule ([`span_text`]), while some is.
pub(super) fn past_bound_line(host: Option<&str>, left: Option<f64>) -> String {
    let head = format!("gate: waiting past the work folder wait{}", on_holder(host));
    match left.filter(|left| *left > 0.0) {
        Some(left) => format!("{head}: the run holding it usually ends in about {}", span_text(left)),
        None => format!("{head}: the run holding it is past its usual time"),
    }
}

/// The bound of a routed run's wait for its work folder's key or for this PC's desktop queue, which a live drain marker
/// of any builder holds off ([`Run::take_key`], [`Run::wait_in_desktop_queue`]).
pub(super) struct Bound {
    /// How long the wait may last while no marker stands.
    limit: Duration,
    /// Whether the limit ends the wait whatever marker stands: that of a run that holds a builder, whose one budget
    /// covers all its waits.
    firm: bool,
    /// Whether the time a hold of any builder stands is not counted ([`drain::any_hold_stood`]), as a run behind it may hold
    /// what this one waits for: not for a run on a commit's clock, nor for one that holds a builder
    /// ([`Run::past_holds`]).
    pub(super) past_holds: bool,
    /// The time not counted.
    uncounted: Uncounted,
    /// What the marker probe said of a marker it could not read, said once.
    marker_said: drain::ProbeSaid,
    /// What the wait has yet to say of what keeps it up: [`KEY_LINES`] or [`QUEUE_LINES`].
    lines: BoundLines,
}

/// What a bounded wait says, each once, of what keeps it up.
#[derive(Clone, Copy)]
pub(super) struct BoundLines {
    /// A live drain marker holds its bound, which passed, off.
    held_off: Option<&'static str>,
    /// A hold keeps the time from counting.
    uncounted: Option<&'static str>,
}

impl Bound {
    pub(super) fn new(limit: Duration, lines: BoundLines) -> Bound {
        Bound {
            limit,
            firm: false,
            past_holds: false,
            uncounted: Uncounted::default(),
            marker_said: drain::ProbeSaid::default(),
            lines,
        }
    }

    /// Looks, `waited` into the wait, whether a hold under `state` keeps the time from counting.
    fn uncounts(&mut self, waited: Duration, state: &Path, console: &mut Console) -> bool {
        let stands = self.past_holds && drain::any_hold_stood(state, console, &mut self.marker_said);
        self.uncounted.look(waited, stands);
        stands
    }

    /// The part of a wait that took `waited` in all that counts, after a last look.
    pub(super) fn counted(&mut self, waited: Duration, state: &Path, console: &mut Console) -> Duration {
        self.uncounts(waited, state, console);
        self.uncounted.counted(waited)
    }

    /// Whether a wait of `waited` is past the bound with no live drain marker under `state` holding it off: a run
    /// waiting behind a builder's drain may hold what this one waits for. A marker that holds the bound off is said
    /// once, in the bound's own held-off line. While a hold keeps the time from counting ([`Bound::past_holds`]) no wait is
    /// past its bound, which is said once too.
    pub(super) fn spent(&mut self, waited: Duration, state: &Path, console: &mut Console) -> bool {
        if self.uncounts(waited, state, console) {
            say_left(console, &mut self.lines.uncounted);
            return false;
        }
        if self.uncounted.counted(waited) < self.limit {
            return false;
        }
        if self.firm || !drain::any_marker_stood(state, console, &mut self.marker_said) {
            return true;
        }
        say_left(console, &mut self.lines.held_off);
        false
    }
}

/// What a locked desktop run says as it starts to wait in this PC's desktop queue ([`Run::take_desktop_queue`]).
const DESKTOP_QUEUE_WAITING_LINE: &str = "gate: waiting in this PC's desktop queue behind another locked desktop run";

/// What a wait in this PC's desktop queue says of what keeps it up.
const QUEUE_LINES: BoundLines = BoundLines {
    held_off: Some("gate: still waiting in this PC's desktop queue past its bound: a builder's drain marker holds the bound off"),
    uncounted: Some("gate: still waiting in this PC's desktop queue: a measuring run holds a builder, so this time does not count"),
};

/// The locks a routed run holds for its whole remote attempt ([`Run::take_locks`]). Fields drop in declaration order:
/// the work folder's key is let go first, then this PC's desktop queue, the reverse of their take.
pub(super) struct Locks {
    /// The work folder's key lock; `None` for a client that takes none.
    pub(super) _key: Option<OwnedMutexGuard>,
    /// This PC's desktop queue; `None` for any run but a locked desktop run.
    pub(super) _queue: Option<OwnedMutexGuard>,
}

/// Sleeps `period` in slices of [`KEY_WAIT_SLICE`], the console `interrupt` looked at before each; whether it slept
/// the whole period, `false` once the interrupt is raised.
pub(super) fn slept(period: Duration, interrupt: Option<Interrupt>) -> bool {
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

/// What a wait for the worktree's key says of what keeps it up.
pub(super) const KEY_LINES: BoundLines = BoundLines {
    held_off: Some("gate: still waiting for the worktree's key past its bound: a routed run waits on a builder (its drain or a pending gate push)"),
    uncounted: Some("gate: still waiting for the worktree's key: a measuring run holds a builder, so this time does not count"),
};

/// What the last line of a run that holds a builder says it waited for when its budget ended waiting for its work folder.
const KEY_STAYED_HELD: &str = "another run kept this worktree's work folder";

/// Says `line`, if it is still to say, which it then no longer is.
fn say_left(console: &mut Console, line: &mut Option<&'static str>) {
    if let Some(line) = line.take() {
        console.wait(line);
    }
}

/// Says `line` unless `said` says it was, and marks it said.
fn say_once(console: &mut Console, said: &mut bool, line: &str) {
    if !std::mem::replace(said, true) {
        console.wait(line);
    }
}

impl Run<'_> {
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
    pub(super) fn take_key(&mut self, remote: &RemoteRun, queued: Duration, console: &mut Console) -> Result<KeyTaken, Remotely> {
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
        let firm = self.request.holds_builder();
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
        let (end, waited, counted) = if let Some(end) = self.key_at_once(&call, remote, &mut plan, console) {
            (end, Duration::ZERO, Duration::ZERO)
        } else {
            let line = key_waiting(&mut self.survey, &self.root.path, call.key, console);
            console.wait(&line);
            // The seam raises the console interrupt once the gate has said it waits, the key wait's line among them.
            if self.request.test_seams.interrupt_queued
                && let Some(interrupt) = self.host.interrupt
            {
                interrupt.raise();
            }
            let mut bound = Bound {
                firm,
                past_holds: self.past_holds(desktop),
                ..Bound::new(bound, KEY_LINES)
            };
            let (end, waited) = self.waited_key(&call, remote, &mut plan, &mut bound, console);
            (end, waited, bound.counted(waited, &self.root.path, console))
        };
        self.key_ended(end, (waited, bound, !lanes.is_empty()), remote, console)
            .map(|taken| KeyTaken { waited: counted, ..taken })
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
            KeyEnd::Busy if self.request.holds_builder() => {
                let held = RemoteOutcome::refused(FallbackReason::Busy, KEY_STAYED_HELD.to_owned());
                Err(self.fell_back(remote, FallbackReason::Busy, &held, console))
            }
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
    /// lengthens ([`PastBound`]), though neither past what a commit's stage may wait ([`Run::key_wait_over`]), saying the still-waiting line each heartbeat; a warm-up that took the worktree's own
    /// folder meanwhile ends it for a run that keeps the short wait. How it ended, and how long it waited.
    fn waited_key<'k>(
        &self,
        call: &RemoteCall<'k>,
        remote: &RemoteRun,
        plan: &mut KeyPlan<'k>,
        bound: &mut Bound,
        console: &mut Console,
    ) -> (KeyEnd, Duration) {
        let mut beat = Beat::new(self.request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
        let mut past = self.past_bound(call.key, remote, (bound.limit, plan.patient));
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
            if self.key_wait_over(beat.waited(), (&mut *bound, &mut past), console) {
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
                let host = past.host_now(&self.root.path, console);
                console.wait(&format!(
                    "gate: still waiting for this worktree's work folder{} ({} s)",
                    on_holder(host.as_deref()),
                    waited.as_secs()
                ));
            }
        }
    }

    /// Whether a wait of `waited` for the work folder ends busy: past its `bound` with nothing holding it off or lengthening
    /// it (`past`, which reads the counted part of the wait too), or, for a commit's stage, once its clock lets it wait no
    /// longer, whatever does.
    fn key_wait_over(&self, waited: Duration, (bound, past): (&mut Bound, &mut PastBound<'_>), console: &mut Console) -> bool {
        self.staging.is_some_and(|stage| stage.wait(None).is_zero())
            || (bound.spent(waited, &self.root.path, console) && !past.waits_on(bound.uncounted.counted(waited), &self.root.path, console))
    }

    /// What the wait for the work folder of `key` of the routed run `remote`, whose bound is `limit`, reads of the key's
    /// holder once past that bound ([`PastBound`]): a run that never runs here never waits past it. A run that is not
    /// `patient`, so keeps the short wait, and is not staged waits its remote budget in all for a holder no claim names.
    fn past_bound<'p>(&self, key: &'p str, remote: &RemoteRun, (limit, patient): (Duration, bool)) -> PastBound<'p> {
        let ceiling = Duration::from_secs(self.request.timeout.floor());
        PastBound {
            key,
            allowed: self.not_here(remote).is_none(),
            ceiling,
            cap: limit + ceiling,
            unclaimed: (!patient && !self.staged()).then(|| wait::remote_budget(self.request, self.is_desktop(remote))),
            holder: None,
            said: false,
            unclaimed_said: false,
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
    /// ([`RunRequest::builder_only`]), holds a builder ([`RunRequest::holds_builder`]), is a commit's stage, or is a
    /// light run a critical request sent here.
    pub(super) fn keeps_one_folder(&self, remote: &RemoteRun) -> bool {
        pulls_outputs(remote)
            || !remote.siblings.is_empty()
            || self.is_desktop(remote)
            || self.request.builder_only().is_some()
            || self.request.holds_builder()
            || self.staged()
            || self.rerouted_for.is_some()
    }

    /// Whether the run is a commit's stage, or runs in the hooks of a commit run.
    pub(super) fn staged(&self) -> bool {
        self.staging.is_some() || self.nesting.hook_of_commit()
    }

    /// Whether a commit's clock bounds the waits of the run, a `desktop` run or not: a commit's stage, or a gate in a commit's
    /// hooks that may run here. No hold keeps the time from counting for it.
    pub(super) fn on_commit_clock(&self, desktop: bool) -> bool {
        self.staged() && !wait::never_runs_here(self.request, desktop)
    }

    /// Whether the run's bounded waits do not count the time a hold stands ([`Bound::past_holds`]): not on a commit's clock,
    /// nor for a run that holds a builder, whose one budget covers all its waits.
    fn past_holds(&self, desktop: bool) -> bool {
        !self.request.holds_builder() && !self.on_commit_clock(desktop)
    }

    /// Takes this PC's desktop queue for the routed run `remote` when it is a locked desktop run
    /// ([`locked_desktop_run`]), before its work folder's key and any remote slot, so a run waiting for the builder's
    /// desktop holds neither: `Ok` with the queue's guard, `None` for any other run, and how long the run waited for it.
    /// A queue another run holds is waited for ([`Run::wait_in_desktop_queue`]). A queue that cannot be opened or
    /// taken says why and ends the run `busy`; a Ctrl+C raised before the take ends it as an interrupted wait does.
    pub(super) fn take_desktop_queue(&mut self, remote: &RemoteRun, console: &mut Console) -> Result<(Option<OwnedMutexGuard>, Duration), Remotely> {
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
        console.wait(DESKTOP_QUEUE_WAITING_LINE);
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
    /// with the queue's guard and how long the wait took, the time beside a hold left out.
    /// The bound is the run's ceiling ([`key_limit`]), which a live
    /// drain marker holds off as for the key; past it the run ends as the builder's own desktop wait ends it, `desktop`,
    /// having said so. A queue that cannot be opened or taken ends it `busy`; a Ctrl+C ends it as an interrupted wait.
    fn wait_in_desktop_queue(
        &mut self,
        remote: &RemoteRun,
        name: &str,
        console: &mut Console,
    ) -> Result<(Option<OwnedMutexGuard>, Duration), Remotely> {
        let mut bound = Bound {
            past_holds: self.past_holds(true),
            ..Bound::new(key_limit(self.request, true, true), QUEUE_LINES)
        };
        let mut beat = Beat::new(self.request.test_seams.heartbeat_ms.map_or(wait::HEARTBEAT, Duration::from_millis));
        loop {
            match remote::hold_mutex_waiting(name, self.host.interrupt, KEY_WAIT_SLICE) {
                Ok(KeyHold::Held(held)) => {
                    let counted = bound.counted(beat.waited(), &self.root.path, console);
                    return Ok((Some(held), counted));
                }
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
                console.wait(&format!(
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

    /// Ends a run whose wait for its work folder's key was interrupted after `waited`: says so with the builder the
    /// holder's live claim names now, none without one, journals the abandon with how long it waited and the run's
    /// remote tag, and ends the run as an interrupted wait does, with no ticket and no claim to delete.
    fn interrupted_key_wait(&mut self, remote: &RemoteRun, waited: Duration, console: &mut Console) -> Remotely {
        let host = holder_now(&mut self.survey, &self.root.path, &remote.key, console).host();
        let line = format!(
            "gate: interrupted while waiting for this worktree's work folder{}",
            on_holder(host.as_deref())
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

    /// The locks of the later work folders of the worktree whose own key is `folder`, each taken without waiting, so a
    /// build here writes its built-here entry only while no routed run of the worktree is in any of them: `--test-lanes`
    /// of them, else [`MOST_LANES`].
    ///
    /// # Errors
    ///
    /// A folder another run holds, as [`Untaken::Held`], or a lock that cannot be opened or taken, with that folder's key.
    pub(super) fn later_lanes_free(&self, folder: &str) -> Result<Vec<OwnedMutexGuard>, (Untaken, String)> {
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

    /// Appends one line to the key-waits test seam's file, when it is set, for a take of the work folder's key that
    /// waits ([`KeyTake::Bounded`]); a file that cannot be written is said.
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
    /// bound `wait` sets ([`KeyTake`]), which no drain marker holds off. The key-wait test seam sets every bound.
    ///
    /// # Errors
    ///
    /// Why the lock is not held ([`Untaken`]).
    pub(super) fn try_folder_key(&self, folder: &str, wait: KeyTake, console: &mut Console) -> Result<OwnedMutexGuard, Untaken> {
        let name = self.root.root.object_name(KernelObject::Routed { hash: key_hash(folder) });
        let unseamed = if wait == KeyTake::Brief { BRIEF_KEY_WAIT } else { KEY_WAIT };
        let bound = self.request.test_seams.key_wait_ms.map_or(unseamed, Duration::from_millis);
        let begun = Instant::now();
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
            if begun.elapsed() >= bound {
                return Err(Untaken::Held(bound));
            }
        }
    }
}

/// The line a routed run says as it starts waiting for its worktree's work folder, which another of its runs holds on
/// the builder `host`, when its remote claim names it, with `left`, the holder's time left by that claim, when it carries
/// a usual run time.
pub(super) fn key_wait_line(host: Option<&str>, left: Option<String>) -> String {
    let line = format!(
        "gate: waiting for this worktree's work folder{}, which another of its runs holds",
        on_holder(host)
    );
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
/// output or failure output globs, and the route did not withhold its outputs. A command the routing file declares to
/// bring nothing back ([`RemoteRun::declared_no_outputs`]) has neither.
fn pulls_outputs(remote: &RemoteRun) -> bool {
    (!remote.outputs.is_empty() || !remote.failure_outputs.is_empty()) && !remote.outputs_withheld
}

/// The key wait's first line ([`key_wait_line`]) for the holder of the work folder of `key` by its live claim under
/// `state`: one naming no builder and no time left when no claim names `key`, or the claims cannot be read, which the
/// survey said.
fn key_waiting(survey: &mut Survey, state: &Path, key: &str, console: &mut Console) -> String {
    let claims = survey.live_claims(state, console).unwrap_or_default();
    let claim = holder_claim(&claims, key);
    key_wait_line(
        claim.and_then(|claim| claim.host.as_deref()),
        claim.and_then(|claim| key_wait_left(claim, Timestamp::now())),
    )
}

/// The live claim of the work folder of `key` among `claims` with the latest `started`, when one names it: a holder
/// that let the key go keeps its claim until its run ends, so the latest one is the run that holds it now.
pub(super) fn holder_claim<'c>(claims: &'c [v1::Claim], key: &str) -> Option<&'c v1::Claim> {
    claims
        .iter()
        .filter(|claim| claim.key.as_deref() == Some(key))
        .max_by_key(|claim| claim.started)
}

/// What the key wait's first line says of `claim` at `now`: the holder's time left by its usual run time, by the gate's
/// figure rule ([`span_text`]), or `None` when the claim carries no usual run time or that time is at or past.
pub(super) fn key_wait_left(claim: &v1::Claim, now: Timestamp) -> Option<String> {
    let left = wait::usual(claim, now)?.left;
    (left > 0.0).then(|| span_text(left))
}

/// The holder of the work folder of `key` as the live claims under `state` have it now: its claim when a readable one
/// names `key`, whatever else could not be read.
fn holder_now(survey: &mut Survey, state: &Path, key: &str, console: &mut Console) -> Holder {
    let Ok(folder) = survey.said_claims_folder(state, console) else {
        return Holder::Unread;
    };
    let unread = folder.claim_unread || folder.entry_failed;
    let claims: Vec<v1::Claim> = folder.claims.into_iter().map(|(_, claim)| claim).collect();
    match holder_claim(&claims, key) {
        Some(claim) => Holder::Claimed {
            host: claim.host.clone(),
            left: wait::usual(claim, Timestamp::now()).map(|usual| usual.left),
        },
        None if unread => Holder::Unread,
        None => Holder::Unclaimed,
    }
}

/// Whether a key wait at its bound keeps waiting for a holder with `usual_left` left of its usual run time, for a run
/// whose own ceiling is `ceiling`: while that time plus [`HOLDER_GRACE`] is above zero and at most the ceiling; never for a
/// holder with no usual.
pub(super) fn holder_ends_soon(usual_left: Option<f64>, ceiling: Duration) -> bool {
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

/// How long a routed run of `request` waits for its worktree's work folder while another of its runs holds it
/// ([`Run::take_key`]): `--test-key-wait-ms`, else the whole remote budget ([`wait::remote_budget`]) for a run that holds
/// a builder, else the run's own ceiling for a `desktop`, `--lock` or `--godot` run,
/// which never runs here ([`wait::never_runs_here`]) and waits for the folder as long as it may run there, else the longer of
/// that ceiling and [`KEY_WAIT`] for a run that `patient` waits its ceiling ([`waits_its_ceiling`]), else
/// [`KEY_WAIT`].
pub(super) fn key_limit(request: &RunRequest, desktop: bool, patient: bool) -> Duration {
    let ceiling = Duration::from_secs(request.timeout.floor());
    let unseamed = if request.holds_builder() {
        wait::remote_budget(request, desktop)
    } else if wait::never_runs_here(request, desktop) {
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
pub(super) fn key_bound(request: &RunRequest, desktop: bool, patient: bool, queued: Duration) -> Duration {
    let limit = key_limit(request, desktop, patient);
    if desktop { limit.saturating_sub(queued) } else { limit }
}

/// Whether a warm-up holding the work folder's key, which `held` probes, sends a routed run `busy` at once: it does for
/// any run that keeps the short wait, and not for one that `patient` waits its ceiling out within its key limit
/// ([`waits_its_ceiling`], [`key_limit`]).
pub(super) fn warm_up_sends_busy(patient: bool, held: impl FnOnce() -> bool) -> bool {
    !patient && held()
}

/// Whether a routed run asking for the desktop as `desktop` says is a desktop run, which never runs here: never a
/// commit's stage (`staging`), nor a light run a critical request sent to a builder (`rerouted`), which goes back to
/// its wait here after a refusal.
pub(super) fn desktop_run(desktop: Option<gate_router::desktop::DesktopMode>, staging: bool, rerouted: bool) -> bool {
    desktop.is_some() && !staging && !rerouted
}

/// Whether a routed run asking for the desktop as `desktop` says is a locked desktop run, which waits in this PC's
/// desktop queue ([`Run::take_desktop_queue`]): a desktop run ([`desktop_run`]) of a locked pattern, which holds the
/// builder's desktop lock; never a session or hidden run, which takes no desktop lock.
pub(super) fn locked_desktop_run(desktop: Option<gate_router::desktop::DesktopMode>, staging: bool, rerouted: bool) -> bool {
    desktop == Some(gate_router::desktop::DesktopMode::Locked) && desktop_run(desktop, staging, rerouted)
}

/// What is left of the remote budget ([`wait::remote_budget`]) of a routed run of `request`, a `desktop` run's its
/// ceiling, after `waited`, the time its remote waits, its key wait among them, took so far: none for a light run a
/// critical request sent here (`rerouted`), which never waits for the remote.
pub(super) fn remote_left(request: &RunRequest, desktop: bool, rerouted: bool, waited: Duration) -> Duration {
    if rerouted {
        Duration::ZERO
    } else {
        wait::remote_budget(request, desktop).saturating_sub(waited)
    }
}

/// How long a routed run of `request` may still wait for a builder slot after `waited`: what is left of its remote budget
/// ([`remote_left`]), or, for a run `staged` on a commit's ceiling that may run here, a commit's stage and a gate in a
/// commit's hooks alike, of the short one ([`wait::stage_budget`]). The clock of a commit's `stage` cuts it further
/// ([`StageClock::wait`]); a gate in a commit's hooks has none.
pub(super) fn slot_wait_left(
    request: &RunRequest,
    (desktop, rerouted): (bool, bool),
    (staged, stage): (bool, Option<StageClock>),
    waited: Duration,
) -> Duration {
    let short = staged && !rerouted && !wait::never_runs_here(request, desktop);
    let left = if short {
        wait::stage_budget(request).saturating_sub(waited)
    } else {
        remote_left(request, desktop, rerouted, waited)
    };
    stage.map_or(left, |stage| stage.wait(Some(left)))
}
