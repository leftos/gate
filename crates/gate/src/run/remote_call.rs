//! The builder walk: the attempts, the call, the fallback and the pin refusals.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, io};

use gate_wire::build_version;

use gate_args::{Ceiling, RunRequest, Slot};
use gate_router::warm::{RecordRead, RecordState};
use gate_router::{LaterCandidate, RemoteRun, misses_godot_s_build};
use gate_state::{Estimate, FallbackReason, FellBackMissing, JournalEvent, RemoteTag, v1};
use gate_win32::Interrupt;

use crate::console::Console;
use crate::durations::{Resolved, Usual, resolve_ceiling};
use crate::godot_built_here;
use crate::installed;
use crate::log::Log;
use crate::machine::Machine;
use crate::remote::drain;
use crate::remote::{self, LaneCall, RemoteCall, RemoteOutcome, git};
use crate::resolve::ResolvedRoot;
use crate::route;
use crate::slots::{self, BuilderPool, Pool, Taken};
use crate::wait::{self, Host, PoolNow};
use crate::warm;
use crate::worktree_record;

use super::ask_again::AskAgain;

use super::builder_wait::{
    Behind, Emptying, HoldEnd, HoldSite, HoldTimes, Holds, SlotWait, Starts, after_waits, box_line, kept_off, may_wait_for_push, never_called,
};
use super::commit_stage::{HandOver, StageClock};
use super::key_wait::{Figures, KeyTaken, Lane, Locks, desktop_run, locked_desktop_run, slot_wait_left};
use super::no_build_record::HereWords;
use super::program::Plan;
use super::restore_hints::{HintCheck, command_failed, restore_candidate, stale_lines};
use super::take::{Attempt, LeftHeld, TakeBounds, Taking};
use super::{BuilderCall, Ended, GATE_FAILED, Pass, Passing, Run, unicode_words};

impl Figures {
    /// The figures of a run that takes no slot of its own: its `ceiling`'s floor, and no p90.
    pub(super) fn floor(ceiling: Ceiling) -> Figures {
        Figures {
            ceiling: ceiling.floor(),
            usual: None,
        }
    }

    /// The figures a take resolves for `ceiling` from the `estimate` of the slot it takes, with how it resolved the
    /// ceiling.
    pub(super) fn resolved(ceiling: Ceiling, estimate: Option<&Estimate>) -> (Figures, Resolved) {
        let resolved = resolve_ceiling(ceiling, estimate);
        let figures = Figures {
            ceiling: resolved.seconds,
            usual: estimate.and_then(Usual::of),
        };
        (figures, resolved)
    }

    /// The figures a take of a slot of `request`'s run resolves from its `estimate` ([`Figures::resolved`]), a ceiling that
    /// history raised held to [`RunRequest::MOST_CRITICAL_SECONDS`] for a run that holds a builder.
    pub(super) fn of_take(request: &RunRequest, estimate: Option<&Estimate>) -> (Figures, Resolved) {
        const MOST: u64 = RunRequest::MOST_CRITICAL_SECONDS;
        let (mut figures, mut resolved) = Figures::resolved(request.timeout, estimate);
        if request.holds_builder() && figures.ceiling > MOST {
            figures.ceiling = MOST;
            resolved.seconds = MOST;
            resolved.raised = resolved.raised.filter(|(_, floor)| *floor < MOST);
        }
        (figures, resolved)
    }
}

/// The parts of a run its client's call is made of, borrowed apart from the run's client.
#[derive(Clone, Copy)]
pub(super) struct CallParts<'r> {
    pub(super) request: &'r RunRequest,
    /// The command's words as given ([`RemoteCall::given`]).
    pub(super) given: &'r [String],
    /// The figures of the run's take.
    pub(super) figures: Figures,
    pub(super) log: &'r Log,
    pub(super) host: &'r Host,
    pub(super) root: &'r ResolvedRoot,
    /// What the call knows of the work folder's warm-up, or asks of it.
    pub(super) warmth: remote::Warmth<'r>,
    /// The folders the box's clear after an interrupted command spares ([`Run::route`]).
    pub(super) spare_folders: &'r [String],
    /// The variables the call sends the builder ([`routed_env`]).
    pub(super) env: &'r [(String, String)],
    /// The run's drain session, made once before its first attempt.
    pub(super) session: &'r str,
    /// Whether the call is a commit's pre-commit stage ([`RemoteCall::commit_stage`]).
    pub(super) commit_stage: bool,
    /// What a run that may use its worktree's later work folders carries beside its key, whichever folder it took
    /// ([`RemoteCall::lane`]).
    pub(super) lane: Option<LaneCall<'r>>,
}

/// The variables a routed run sends the builder: the caller's pairs, then `SourceRevisionId` set to the worktree's
/// `HEAD` sha, so any build the command runs there is pinned to it, unless a caller's pair names it, the letter case
/// ignored, the route read no sha, or the pair would put the variables over the box's cap ([`gate_args::over_cap`]):
/// such a run goes unpinned, saying nothing.
pub(super) fn routed_env(pairs: &[(String, String)], source_revision: Option<&str>) -> Vec<(String, String)> {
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
pub(super) fn warmth_of(warm_hash: Option<&str>) -> remote::Warmth<'_> {
    warm_hash.map_or(remote::Warmth::Unasked, remote::Warmth::Consented)
}

/// The client's call for `remote`, with the run's log, limits and interrupt, made of the run's `parts` so the run's
/// client can be borrowed apart from them.
///
/// # Errors
///
/// Why a sibling the route carries fails its check again ([`remote::carried`]); no call is made then.
pub(super) fn call_of<'r>(parts: CallParts<'r>, remote: &'r RemoteRun) -> Result<RemoteCall<'r>, String> {
    let siblings = remote::carried(&remote.root, &remote.siblings)?;
    let CallParts {
        request,
        given,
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
        critical: request.holds_builder(),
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
        given,
        outputs: &remote.outputs,
        outputs_list: remote.outputs_list.as_deref(),
        outputs_withheld: remote.outputs_withheld,
        bins_withheld: remote.bins_withheld,
        declared_no_outputs: remote.declared != gate_router::Declared::No,
        failure_outputs: &remote.failure_outputs,
        dropped_no_build: remote.dropped_no_build,
        send: remote.send.as_ref(),
        cross_build: remote.cross_build.as_ref(),
        pre_restore: remote.pre_restore.as_deref(),
        inputs: &remote.inputs,
        user_tools: &remote.user_tools,
        desktop: remote.asked_desktop(),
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
pub(super) struct Hold {
    pub(super) taken: Option<Taken>,
    pub(super) machine: Option<Machine>,
    /// When the run took what it holds; `None` once a builder's refusal let the remote slot go, until the run takes
    /// another, so a release journalled then counts no time held.
    pub(super) took: Option<Instant>,
}

impl Hold {
    /// A hold of nothing yet, its take counted from now until a slot or the machine is taken.
    pub(super) fn nothing() -> Hold {
        Hold {
            taken: None,
            machine: None,
            took: Some(Instant::now()),
        }
    }

    /// How long the run has held what it holds, in seconds: none once a refusal let the remote slot go
    /// ([`Hold::took`]).
    pub(super) fn held_seconds(&self) -> f64 {
        self.took.map_or(0.0, |took| took.elapsed().as_secs_f64())
    }
}

/// A builder's refusal of a routed run's attempt: the reason, the client's outcome and the remote slot still held.
pub(super) struct Refusal {
    pub(super) reason: FallbackReason,
    pub(super) outcome: Box<RemoteOutcome>,
    pub(super) held: Option<Taken>,
}

/// A routed run's walk over its builders ([`Run::try_builders`]).
pub(super) struct Walk {
    /// The time the run's remote waits took so far, which its remote budget is spent by.
    pub(super) waited: Duration,
    /// The drain session of every attempt and poll of the run.
    session: String,
    /// The aliases of the builders the run has tried, each at most once: one whose slot it took, one whose pool stayed
    /// full, one skipped as it was built, and every builder a several-pool wait that ran out listed. A builder asked again
    /// ([`Walk::again`]) stays counted as tried.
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
    /// How long the latest refused attempt took, its waits included ([`Run::attempt_took`]); zero before any.
    took: Duration,
    /// Whether the builder the walk is on holds the claim of a run that holds a builder while its other work ends: the run
    /// then never leaves it ([`Emptying`]).
    stays: bool,
    /// The runs of the builders a critical run's hold kept the run off, which it goes back to in turn once no other is left.
    held: Vec<RemoteRun>,
    /// Whether the run went back to one of them: it then waits at each in place, looking for no other builder.
    pub(super) returned: bool,
    /// The budget the run goes back to each held builder with, or has given back once it meets a hold ([`Run::give_back`]).
    kept: Kept,
    /// The time the run waited behind holds so far ([`Holds`]), which no remote budget counts.
    pub(super) behind: Duration,
    /// The builders that refused the run unreachable and those asked again since ([`Run::ask_again`]).
    pub(super) again: AskAgain,
}

/// The remote budget a refused run keeps for a hold it may meet later, as the time its remote waits had taken
/// ([`Walk::waited`]): nothing reads it but a wait behind a hold.
#[derive(Default)]
pub(super) struct Kept {
    /// [`Walk::waited`] as the latest attempt began.
    began: Duration,
    /// The value kept; `None` before any refusal, and once it was given back until the next one.
    value: Option<Duration>,
}

impl Kept {
    /// Keeps what the refused attempt began with, unless an earlier value is kept.
    fn keep(&mut self) {
        self.value.get_or_insert(self.began);
    }

    /// The value kept, given back once: the attempt counts as begun with it.
    pub(super) fn give_back(&mut self) -> Option<Duration> {
        let kept = self.value.take()?;
        self.began = kept;
        Some(kept)
    }
}

/// What a call of a builder in a walk goes by ([`Run::call_builder`]).
struct Calling<'w> {
    /// The figures of the take of the remote slot it is made under.
    figures: Figures,
    /// The walk's drain session.
    session: &'w str,
    /// The time the run's remote waits took so far, which the call's waits add to.
    waited: &'w mut Duration,
    /// Whether another builder is left for a run refused `critical` ([`Run::elsewhere`]).
    elsewhere: bool,
    /// The walk's [`Walk::stays`].
    stays: &'w mut bool,
    /// The walk's [`Walk::behind`].
    behind: &'w mut Duration,
    /// The walk's [`Walk::kept`]; `None` once the run went back to a held builder, which it does with that budget.
    kept: Option<&'w mut Kept>,
    /// How the attempt starts.
    starts: Starts,
}

/// The walk of a routed run of `request`, a `desktop` run or not, once it waited `queued` in this PC's desktop queue and
/// `key_waited` for its work folder's key ([`Walk::after_key`]), judged by whether it never runs here
/// ([`wait::never_runs_here`]).
pub(super) fn key_walk(request: &RunRequest, desktop: bool, queued: Duration, key_waited: Duration) -> Walk {
    Walk::after_key(queued, key_waited, wait::never_runs_here(request, desktop))
}

impl Walk {
    /// The walk of a run that waited `queued` in this PC's desktop queue and `key_waited` for its work folder's key: the
    /// queue and key waits of a run that `never_here` runs here ([`wait::never_runs_here`]) count as remote waits, so
    /// they and the remote slot waits share its one budget, its ceiling; any other run has its remote budget start
    /// whole. A new drain session, nothing tried yet.
    pub(super) fn after_key(queued: Duration, key_waited: Duration, never_here: bool) -> Walk {
        Walk {
            waited: if never_here { queued + key_waited } else { Duration::ZERO },
            session: remote::payload::run_nonce(),
            tried: HashSet::new(),
            built: Vec::new(),
            current: None,
            replaced: HashSet::new(),
            figures: None,
            took: Duration::ZERO,
            stays: false,
            held: Vec::new(),
            returned: false,
            kept: Kept::default(),
            behind: Duration::ZERO,
            again: AskAgain::default(),
        }
    }

    /// Counts a wait for a remote slot that took `took` in all, but for the time beside holds `bounds` says, into the remote
    /// budget, and that time into the run's one sum behind holds.
    pub(super) fn count_take(&mut self, took: Duration, bounds: &TakeBounds) {
        self.waited += took.saturating_sub(bounds.uncounted);
        self.behind += bounds.uncounted;
    }

    /// Whether the run gives the budget it kept back for a hold at the builder `alias`: not once it went back to a held
    /// builder, which it did with that budget, nor at a builder it asks again.
    pub(super) fn may_give_back(&self, alias: &str) -> bool {
        !self.returned && !self.again.asked(alias)
    }

    /// What is left of `limit`, the most the run waits behind holds, for its queue at the builder `alias`; none at a
    /// builder asked again, whose queue the remote budget alone bounds.
    pub(super) fn queue_hold_left(&self, alias: &str, limit: Option<Duration>) -> Option<Duration> {
        limit.filter(|_| !self.again.asked(alias)).map(|limit| limit.saturating_sub(self.behind))
    }

    /// Whether the builder the walk is on is one it asked again, which it never waits behind a hold of.
    fn asked_back(&self) -> bool {
        self.current.as_ref().is_some_and(|run| self.again.asked(&run.builder.alias))
    }

    /// The reason the walk's local take is counted by after its last fallback for `reason`: a walk that asked a builder
    /// again ended on the full pool, as only a full pool starts that step, whatever that builder said since.
    fn counted(&self, reason: FallbackReason) -> FallbackReason {
        if self.again.any_asked() { FallbackReason::Full } else { reason }
    }

    /// Keeps the run of the builder `current`, which a hold kept this run off, to go back to, unless it did go back.
    fn held_back(&mut self, current: &RemoteRun) {
        if !self.returned {
            self.held.push(current.clone());
        }
    }

    /// The first in score order of the builders of the routed run `first` that a hold kept the run off and that it did not go
    /// back to yet, which it now does; `None` when none is left.
    fn next_held(&mut self, first: &RemoteRun) -> Option<RemoteRun> {
        let place = |run: &RemoteRun| first.later.iter().position(|later| later.alias == run.builder.alias);
        let (at, _) = self.held.iter().enumerate().min_by_key(|(_, run)| place(run))?;
        self.returned = true;
        Some(self.held.remove(at))
    }

    /// The call of the builder the walk is on under `figures`, another builder left when `elsewhere`.
    fn calling(&mut self, figures: Figures, elsewhere: bool) -> Calling<'_> {
        let keeps = !self.returned && !self.asked_back();
        Calling {
            figures,
            session: &self.session,
            waited: &mut self.waited,
            elsewhere,
            stays: &mut self.stays,
            behind: &mut self.behind,
            kept: keeps.then_some(&mut self.kept),
            starts: Starts::Calls,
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
pub(super) enum Next {
    /// To this later builder.
    Builder(Box<RemoteRun>),
    /// Here.
    Here,
    /// Nowhere: a Ctrl+C ended the walk over the later builders.
    Interrupted,
}

/// How an attempt's take of its remote slot ended ([`Run::slot_taken`]).
enum SlotTake {
    /// The slot is held; the figures the run runs under.
    Took(Figures),
    /// The attempt ended with no slot, or the slot is given up with it.
    Ended(Attempt),
}

/// How a routed run's remote attempt ended.
pub(super) enum Remotely {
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

/// `figures` with `spent` taken off the ceiling, whole seconds, at least one left: a commit's stage and the commit
/// share the commit's one ceiling.
pub(super) fn left_after(figures: Figures, spent: Duration) -> Figures {
    Figures {
        ceiling: figures.ceiling.saturating_sub(spent.as_secs()).max(1),
        ..figures
    }
}

impl<'r> Run<'r> {
    /// Runs the routed command on the builder, and on the later builders of the route after a refusal for a reason
    /// worth another builder ([`worth_another_builder`]): a locked desktop run first takes this PC's desktop queue, waiting up to its
    /// ceiling behind another locked desktop run of this PC and ending `desktop` past it; then the run takes the
    /// client's work-folder key lock once, the worktree's on every builder, both held until the remote attempt ends
    /// ([`Run::take_locks`]), then tries each builder in turn ([`Run::attempt`]), its remote slot taken into `hold` and
    /// freed when it falls back. A key lock another run of the worktree holds is waited for up to its bound, and one
    /// that stays held, like a client not ready, falls back here before any remote slot is taken; a pinned, `--os`,
    /// desktop, `--lock` or `--godot` run ends instead ([`Run::pin_ended`]). Each later candidate is built when it is tried
    /// ([`Run::next_candidate`]) and says its route lines once the fallback line naming it is said; the run's remote tag
    /// names it from its take on. A run whose last attempt fell back runs here, its local take counting from the run's
    /// queue line only when that fallback was the full remote pool, a builder another run holds alone, or the run asked a
    /// builder again; one a Ctrl+C or the client ended ends as it did,
    /// and an `--os`, desktop, `--lock` or `--godot` run whose walk found no builder left ends failed.
    pub(super) fn routed(&mut self, remote: &RemoteRun, hold: &mut Hold, console: &mut Console) -> Remotely {
        let (remotely, last) = self.try_builders_logged(remote, hold, console);
        // Only a run whose last fallback is the full remote pool, or a builder another run holds alone, counts its
        // local take from its own queue line, as does one that asked a builder again ([`Walk::counted`]); the
        // local take of every other fallback counts from the take itself, as a run that never fell back does.
        if !matches!(last, Some(FallbackReason::Full | FallbackReason::Critical)) {
            self.queued_at = None;
        }
        remotely
    }

    /// [`Run::try_builders`] with the lines of its waits written to the run's log as they are said
    /// ([`Console::live_waits`]).
    pub(super) fn try_builders_logged(&mut self, remote: &RemoteRun, hold: &mut Hold, console: &mut Console) -> (Remotely, Option<FallbackReason>) {
        console.live_waits(&self.log);
        let tried = self.try_builders(remote, hold, console);
        console.end_live_waits();
        tried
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
    /// a walk over the later builders a Ctrl+C ended after it included, and `inputs` for a built-here record that
    /// cannot be removed, or a nothing-back record's `built` list that cannot be emptied, before an attempt
    /// ([`Run::clear_built_here`]); `None` when the run fell back before any attempt for
    /// another reason, its locks not taken ([`Run::take_locks`]), or an attempt ended it. A walk that asked a builder again
    /// gives `full` for that reason, as only a full pool starts that step ([`Walk::counted`]).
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
        self.godot_seen = self.seen_godot_marks(remote, in_lane.is_some(), console);
        let remote = in_lane.as_ref().unwrap_or(remote);
        loop {
            // Before each attempt, whose builder may plan another drop, so a run killed on the builder leaves its
            // entries cleared. A record that cannot be removed, or a `built` list that
            // cannot be emptied, would outlast the build there: the run falls back here.
            let goes = walk.current.as_deref().unwrap_or(remote);
            if let Err(line) = self.clear_built_here(goes) {
                console.err(&line);
                let reason = FallbackReason::Inputs;
                return (
                    self.fell_back(goes, reason, &RemoteOutcome::refused(reason, line), console),
                    Some(walk.counted(reason)),
                );
            }
            let begun = Instant::now();
            let refusal = match self.attempt_once_more(remote, &mut walk, hold, console) {
                Attempt::Done(remotely) => return (remotely, None),
                Attempt::Refused(refusal) => refusal,
            };
            walk.took = self.attempt_took(begun);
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
                Err(remotely) => return (remotely, Some(walk.counted(reason))),
            }
        }
    }

    /// Ends the attempt on `current` that the builder refused ([`Refusal`]): drops the warm-up record a `layout` refusal
    /// leaves stale ([`Run::drop_warm_record`]), gives the attempt up ([`Run::give_up`]), its slot let go and its lines
    /// noted before anything of the next builder is built, then looks for the next builder of the routed run `first`
    /// ([`Run::next_candidate`], [`Run::next_or_held`]), recording an unreachable one to be asked again
    /// ([`Run::keep_unreachable`]). The next builder's run, once the fallback line naming it and its route lines are said
    /// and the run's remote tag names it (a builder asked again says no route lines);
    /// else how the run ends: here, saying so, or, when a Ctrl+C ended the walk, as
    /// an interrupt before the command started, saying only why the builder did not run it. An `--os`, desktop, `--lock` or
    /// `--godot` run never runs here ([`Run::never_here`]): its next builder is looked for before the attempt is given up, and a walk
    /// with none left ends the run on `current` ([`Run::pin_ended`]), its slot kept in `hold` for the release to let go.
    /// A commit's stage whose ceiling has too little left for another builder runs here, its fallback line naming the
    /// builder it did not try ([`Run::keeps_time_here`]).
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
        self.keep_held(reason, current, walk);
        self.keep_unreachable((reason, &outcome), current, walk);
        // A run that never runs here ends its walk when the connection was lost once the command started, as the command
        // may have run once already, or when its builder holds its claim; any other run goes on to its next builder,
        // as a fallback here would run it again.
        let never_here = self.never_here(current);
        let early = never_here.map(|_| {
            if outcome.lost_mid_run || walk.stays {
                Next::Here
            } else {
                self.next_or_held(first, (reason, &outcome), walk, console)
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
            None => self.next_or_held(first, (reason, &outcome), walk, console),
        };
        let next = match found {
            Next::Interrupted => {
                console.err(&fallback_head(&host, reason, outcome.detail.as_deref()));
                return Err(Remotely::Ended(self.interrupted_before_start(console)));
            }
            Next::Here => None,
            Next::Builder(next) => Some(next),
        };
        let keeps_time = self.keeps_time_here(walk.took);
        let again = next.as_ref().is_some_and(|next| walk.again.asked(&next.builder.alias));
        let goes = Goes::after(next.as_deref(), keeps_time, again);
        console.err(&fallback_line(&host, reason, outcome.detail.as_deref(), goes));
        if let Some(line) = &said {
            console.err(line);
        }
        let next = next.filter(|_| !keeps_time).ok_or(Remotely::Here)?;
        next.lines().iter().filter(|_| !again).for_each(|line| console.err(line));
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
                None => return self.elsewhere_or_waits(refusal, first, (walk, hold), console),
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
        let elsewhere = self.elsewhere(first, walk);
        let calling = Calling {
            starts: Starts::CallsAgain,
            ..walk.calling(figures, elsewhere)
        };
        self.call_builder(&current, hold, calling, console)
    }

    /// Keeps the builder of `current`, which the run was refused for `reason`, to go back to when a hold kept the run off it
    /// ([`Walk::held_back`]); never for a run that holds a builder, which waits on its last one in place, nor a builder
    /// asked again, which the run never waits behind a hold of. After every refusal
    /// the run keeps the budget the attempt began with ([`Kept`]): a builder the walk comes to later may be held, and the run
    /// would else wait that hold out with a budget it spent meanwhile.
    fn keep_held(&self, reason: FallbackReason, current: &RemoteRun, walk: &mut Walk) {
        walk.kept.keep();
        let goes_back = !self.request.holds_builder() && !walk.again.asked(&current.builder.alias);
        if reason == FallbackReason::Critical && goes_back {
            walk.held_back(current);
        }
    }

    /// Gives the run, which meets a hold at its builder `current`, back the budget it kept ([`Kept`]), once a value: not a run
    /// that went back to a held builder, which did so with it, nor at a builder asked again ([`Walk::may_give_back`]), nor
    /// one whose remote budget counts the time behind holds ([`Run::hold_limit`]).
    fn give_back(&self, current: &RemoteRun, walk: &mut Walk) {
        if walk.may_give_back(&current.builder.alias) && self.hold_limit(self.is_desktop(current)).is_some() {
            walk.waited = walk.kept.give_back().unwrap_or(walk.waited);
        }
    }

    /// [`Run::give_back`] before the run queues for the pool of the builder the `walk` goes to, when a hold stands for that
    /// builder: the runs that wait for it fill the pool.
    fn give_back_beside_waiters(&self, first: &RemoteRun, walk: &mut Walk, console: &mut Console) {
        let current = walk.current.as_deref().unwrap_or(first).clone();
        if drain::hold_stood(&self.root.path, current.builder.id.as_deref(), console, &mut drain::ProbeSaid::default()) {
            self.give_back(&current, walk);
        }
    }

    /// Whether the routed run `first` goes elsewhere once its builder refused it `critical`: while a builder of its route is
    /// untried, or, for a run that holds none itself, an earlier one held it back, which it waits on rather than on this
    /// one. Never a pinned run, one that went back to a held builder ([`Walk::returned`]), nor a commit's stage with too
    /// little of its ceiling left ([`Run::keeps_time_here`]). Always at a builder asked again ([`Walk::asked_back`]), which
    /// the run never waits behind a hold of, whether or not another builder is left.
    fn elsewhere(&self, first: &RemoteRun, walk: &Walk) -> bool {
        if walk.asked_back() {
            return true;
        }
        if self.request.builder.is_some() || walk.returned || self.keeps_time_here(Duration::ZERO) {
            return false;
        }
        let untried = |alias: &String| !walk.tried.contains(alias);
        let mut aliases = std::iter::once(&first.builder.alias).chain(first.later.iter().map(|later| &later.alias));
        aliases.any(untried) || self.returns_to_held(walk)
    }

    /// Whether the run goes back to a builder that held it back rather than wait on the one it is on.
    fn returns_to_held(&self, walk: &Walk) -> bool {
        !self.request.holds_builder() && !walk.held.is_empty()
    }

    /// Whether the routed run `first`, kept off its builder by a hold, does go elsewhere ([`Run::elsewhere`]): only when an
    /// untried builder's run can be built ([`Run::untried_runs`]), or an earlier builder held it back. The runs built stay
    /// built for the walk. Always at a builder asked again. `None` when a Ctrl+C ended the walk as they were built.
    fn goes_elsewhere(&self, first: &RemoteRun, walk: &mut Walk, console: &mut Console) -> Option<bool> {
        if !self.elsewhere(first, walk) {
            return Some(false);
        }
        if walk.asked_back() {
            return Some(true);
        }
        let mut runs = self.untried_runs(first, walk, console)?;
        let goes = !runs.is_empty() || self.returns_to_held(walk);
        walk.built.append(&mut runs);
        Some(goes)
    }

    /// The most a routed run, a `desktop` run or not, waits behind holds in all ([`wait::hold_limit`]); `None` for one whose
    /// remote budget counts and bounds those waits: a run that holds a builder itself, a light run a critical request sent
    /// here, which has none, and a commit's stage or a gate in a commit's hooks that may run here.
    fn hold_limit(&self, desktop: bool) -> Option<Duration> {
        let bounded = self.request.holds_builder() || self.rerouted_for.is_some() || self.on_commit_clock(desktop);
        (!bounded).then(|| wait::hold_limit(self.request))
    }

    /// What is left of the time the run may wait behind a hold on the builder of `run`, as [`Run::hold_limit`] says.
    fn hold_left(&self, run: &RemoteRun, walk: &Walk) -> Duration {
        let desktop = self.is_desktop(run);
        match self.hold_limit(desktop) {
            Some(limit) => limit.saturating_sub(walk.behind),
            None => self.remote_left(desktop, walk.waited),
        }
    }

    /// The next builder of the routed run `first` ([`Run::next_candidate`]) after a fallback for the reason and outcome of
    /// `refused`, or, with none left, a builder that was unreachable, asked once more ([`Run::ask_again`]), and then the first
    /// in score order that a hold kept the run off, with the remote budget the run had before the hold; then the next of
    /// them, until none is left. Whether such a run waited behind holds for as long as it
    /// may is judged there, as the builder may be free by now. One that counts those waits into its remote budget goes back
    /// only with some of it left.
    fn next_or_held(&self, first: &RemoteRun, (reason, outcome): (FallbackReason, &RemoteOutcome), walk: &mut Walk, console: &mut Console) -> Next {
        let next = self.next_candidate(first, reason, outcome, walk, console);
        if !matches!(next, Next::Here) || !worth_another_builder(reason, outcome) {
            return next;
        }
        if let Some(asked) = self.ask_again(first, reason, walk, console) {
            return asked;
        }
        let Some(held) = walk.next_held(first) else {
            return next;
        };
        if self.hold_limit(self.is_desktop(&held)).is_some() {
            walk.waited = walk.kept.value.unwrap_or(walk.waited);
        } else if self.hold_left(&held, walk).is_zero() {
            return next;
        }
        Next::Builder(Box::new(held))
    }

    /// The attempt a builder's `refusal` ends, but for a run refused `critical` while another builder was left, none of
    /// which can be tried after all ([`Run::goes_elsewhere`]): that run waits on the same builder, its slot kept, for the
    /// run that holds it to end.
    fn elsewhere_or_waits(&mut self, refusal: Refusal, first: &RemoteRun, (walk, hold): (&mut Walk, &mut Hold), console: &mut Console) -> Attempt {
        // A stage keeps no figures in its walk, as no `replaced` refusal has it call a builder again.
        let figures = walk.figures.or(self.staging.map(StageClock::left));
        let Some(figures) = figures.filter(|_| refusal.reason == FallbackReason::Critical && self.elsewhere(first, walk)) else {
            return Attempt::Refused(refusal);
        };
        // A Ctrl+C raised as they are built ends the walk as it looks for the next one.
        if self.goes_elsewhere(first, walk, console).unwrap_or(true) {
            return Attempt::Refused(refusal);
        }
        hold.taken = refusal.held;
        let current = walk.current.as_deref().unwrap_or(first).clone();
        let calling = Calling {
            starts: Starts::Refused(refusal.outcome),
            ..walk.calling(figures, false)
        };
        self.call_builder(&current, hold, calling, console)
    }

    /// Keeps the routed run `first` off the builder the `walk` goes to while a critical run of this PC holds it, before the
    /// run queues for its pool, so with no remote slot: `None` once no marker stands there. Else how the attempt ends:
    /// refused `critical`, never having called the builder, when the run goes elsewhere or may wait no longer; not run,
    /// once it waited behind holds for as long as it may ([`Run::held_out`]); or a Ctrl+C.
    fn past_hold(&mut self, first: &RemoteRun, walk: &mut Walk, console: &mut Console) -> Option<Attempt> {
        let current = walk.current.as_deref().unwrap_or(first).clone();
        let id = current.builder.id.as_deref();
        let measuring = drain::measuring_now(&self.root.path, id, console, &mut drain::ProbeSaid::default())?;
        walk.tried.insert(current.builder.alias.clone());
        let Some(goes) = self.goes_elsewhere(first, walk, console) else {
            return Some(Attempt::Done(Remotely::Ended(self.interrupted_before_start(console))));
        };
        if goes {
            return Some(Attempt::refused(FallbackReason::Critical, kept_off(&measuring), None));
        }
        self.parked(&current, walk, kept_off(&measuring), console)
    }

    /// Waits with no remote slot for the critical run of this PC that keeps the run off its builder `current`, as `first` says,
    /// for what the run has left of the time it may; how the attempt ends as [`Run::past_hold`] says, `None` once no marker
    /// stands. The run has the budget it kept given back first ([`Run::give_back`]).
    fn parked(&mut self, current: &RemoteRun, walk: &mut Walk, first: RemoteOutcome, console: &mut Console) -> Option<Attempt> {
        self.give_back(current, walk);
        let left = self.hold_left(current, walk);
        if left.is_zero() {
            return Some(self.hold_spent(current, walk.behind, first, console));
        }
        let site = HoldSite {
            state: &self.root.path,
            id: current.builder.id.as_deref(),
            alias: &current.builder.alias,
            session: &walk.session,
            interrupt: self.host.interrupt,
        };
        let mut holds = self.holds(site, (self.is_desktop(current), false), &mut walk.behind);
        let begun = Instant::now();
        let ended = holds.wait(None, first, left, console);
        walk.waited += holds.count(begun.elapsed());
        match ended {
            None => Some(Attempt::Done(Remotely::Ended(self.interrupted_before_start(console)))),
            Some(HoldEnd::Spent(outcome)) => Some(self.hold_spent(current, walk.behind, outcome, console)),
            Some(HoldEnd::Refused(outcome) | HoldEnd::Again(outcome)) => Some(Attempt::refused(FallbackReason::Critical, outcome, None)),
            Some(HoldEnd::Gone | HoldEnd::Polled) => None,
        }
    }

    /// How the attempt on `current` ends once the run, still kept off it as `outcome` says, may wait no longer: not run when it
    /// waited `behind` holds for as long as it may ([`Run::held_out`]), else refused `critical`, its remote budget spent.
    fn hold_spent(&mut self, current: &RemoteRun, behind: Duration, outcome: RemoteOutcome, console: &mut Console) -> Attempt {
        if self.held_out(current, behind) {
            return Attempt::Done(self.held_too_long(console));
        }
        Attempt::refused(FallbackReason::Critical, outcome, None)
    }

    /// The waits of the run behind the holds of the builder at `site`, a `desktop` run or not, going `elsewhere` or not, the
    /// time waited so far `behind` them.
    fn holds<'w>(&self, site: HoldSite<'w>, (desktop, elsewhere): (bool, bool), behind: &'w mut Duration) -> Holds<'w> {
        Holds {
            site,
            times: HoldTimes::of(self.request),
            critical: self.request.holds_builder(),
            elsewhere,
            limit: self.hold_limit(desktop),
            behind,
            own: None,
            said: drain::ProbeSaid::default(),
        }
    }

    /// Whether the routed run `run` waited `behind` holds for as long as it may, which ends it as not run.
    fn held_out(&self, run: &RemoteRun, behind: Duration) -> bool {
        self.hold_limit(self.is_desktop(run)).is_some_and(|limit| behind >= limit)
    }

    /// Ends a run that waited behind holds for as long as it may ([`wait::HOLD_LIMIT`]), saying so: it runs neither here nor
    /// on another builder, as a pinned run its builder did not run ends.
    fn held_too_long(&mut self, console: &mut Console) -> Remotely {
        let minutes = wait::HOLD_LIMIT.as_secs() / 60;
        console.err(&format!("gate: not run: the builder was held for measuring runs for {minutes} minutes"));
        self.not_run(console)
    }

    /// Ends the attempt on `current` that a `replaced` refusal ended before the run calls the same builder once more
    /// under the remote slot the attempt took, which it keeps in `hold`: its claim stands, no waiter is woken and no
    /// ticket queued. Journals the fallback, then a take of that slot under the same tag with no wait, so a journal
    /// reader sees the run holding the builder's slot again; gathers the attempt's lines into the log's notes
    /// ([`Run::note_attempt`]), and says `gate: remote <host> replaced; trying <host> again`. Its route lines, said at
    /// its first attempt, are not said again.
    fn try_again(&mut self, refusal: Refusal, current: &RemoteRun, hold: &mut Hold, console: &mut Console) {
        let Refusal { reason, outcome, held } = refusal;
        let tag = self.tag.clone();
        self.journal_fallback(reason, &outcome, tag.as_ref(), console);
        if let Some(taken) = &held {
            let take = take_event(vec![taken.held.name().to_owned()], 0.0, Vec::new(), self.routing.parent_pid);
            self.journal.write(&take, self.tag.as_ref(), console);
        }
        hold.taken = held;
        self.note_attempt(&outcome, console);
        let host = self.tag.as_ref().map_or_else(String::new, |tag| tag.host.clone());
        let again = format!("{} again", current.builder.alias);
        console.err(&fallback_line(&host, reason, outcome.detail.as_deref(), Goes::To(&again)));
    }

    /// Where the routed run `first` goes after a fallback for `reason`: the first builder in score order the `walk` has
    /// not tried, each looked at counted as tried, at most once a builder ([`Walk::tried`]): `first` itself when a
    /// several-pool wait took another builder's slot, else the first of its later candidates that is built
    /// ([`route::later_run`]), or was built for that wait, one skipped for a reason noted in the log naming it; here
    /// when the fallback is not worth another builder ([`worth_another_builder`]) or no builder is left. A Ctrl+C raised before a
    /// candidate is built, or by the time its build returned, built or skipped, ends the walk.
    fn next_candidate(&self, first: &RemoteRun, reason: FallbackReason, outcome: &RemoteOutcome, walk: &mut Walk, console: &mut Console) -> Next {
        if !worth_another_builder(reason, outcome) {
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
    pub(super) fn build_candidate(&self, decision: &route::Decision, candidate: &LaterCandidate, console: &mut Console) -> Option<RemoteRun> {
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
    /// earlier attempts waited, which this wait adds to but for its time beside a hold ([`Run::hold_limit`]),
    /// then calls the client ([`Run::call_builder`]). When that
    /// builder's pool has no room as the run queues, the wait lists every untried capable builder's pool at once
    /// ([`Run::listed_runs`]), building their runs before the budget's clock starts, and the run goes to whichever
    /// builder's slot frees first ([`Run::take_over`]). A builder a critical run of this PC holds is not queued for, and a
    /// wait left once one holds every listed builder starts again ([`Run::past_hold`]). A full pool is a refusal; a
    /// several-pool wait that ran out leaves
    /// every builder it listed tried. A Ctrl+C ends the run here, with the remote slot released: one raised before the
    /// call, or during it over a refusal.
    fn attempt(&mut self, first: &RemoteRun, walk: &mut Walk, hold: &mut Hold, console: &mut Console) -> Attempt {
        walk.kept.began = walk.waited;
        let figures = match self.slot_taken(first, walk, hold, console) {
            SlotTake::Took(figures) => figures,
            SlotTake::Ended(attempt) => return attempt,
        };
        let run = walk.current.as_deref().unwrap_or(first).clone();
        // A Ctrl+C that came once the remote slot was held, before the client was called, ends the run as an
        // interrupt before a command starts does here; the caller releases the slot with the run's tag.
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return Attempt::Done(Remotely::Ended(self.interrupted_before_start(console)));
        }
        // A commit's stage is never tried again on the same builder.
        walk.figures = self.staging.is_none().then_some(figures);
        let elsewhere = self.elsewhere(first, walk);
        self.call_builder(&run, hold, walk.calling(figures, elsewhere), console)
    }

    /// Takes the remote slot of an attempt into `hold` as [`Run::attempt`] says, on the builder the `walk` goes to or one its wait
    /// lists beside it, which the walk is on then.
    fn slot_taken(&mut self, first: &RemoteRun, walk: &mut Walk, hold: &mut Hold, console: &mut Console) -> SlotTake {
        let (taking, taken, listed) = match self.queued_for_slot(first, walk, hold, console) {
            Ok(taken) => taken,
            Err(attempt) => return SlotTake::Ended(*attempt),
        };
        let figures = match taking {
            Taking::Took(took, figures) => {
                hold.took = Some(took);
                figures
            }
            Taking::Lent(_) => unreachable!("only a local wait is lent a parent's slot"),
            Taking::Interrupted => return SlotTake::Ended(Attempt::Done(Remotely::Interrupted)),
            Taking::Full => return SlotTake::Ended(self.stayed_full(first, walk, listed)),
            Taking::HeldBack { .. } => unreachable!("only a local light wait is held back to route"),
        };
        if let Err(line) = self.take_over(first, walk, (listed, taken)) {
            let outcome = RemoteOutcome::refused(FallbackReason::Inputs, line);
            return SlotTake::Ended(Attempt::refused(FallbackReason::Inputs, outcome, hold.taken.take()));
        }
        SlotTake::Took(figures)
    }

    /// The queueing of [`Run::slot_taken`], started again whenever a critical run of this PC came to hold every builder it
    /// listed: how the wait ended, the index of the pool it took a slot of, and the runs of the builders listed beside the
    /// one the `walk` is on.
    ///
    /// # Errors
    ///
    /// How the attempt ends when the run leaves the queue, or never joins it, for a hold or a Ctrl+C.
    fn queued_for_slot(
        &mut self,
        first: &RemoteRun,
        walk: &mut Walk,
        hold: &mut Hold,
        console: &mut Console,
    ) -> Result<(Taking, usize, Vec<RemoteRun>), Box<Attempt>> {
        // A light run a critical request sent here counts its remote take's wait from its first queue line.
        let since = self.queued_at.filter(|_| self.rerouted_for.is_some());
        let desktop = self.is_desktop(walk.current.as_deref().unwrap_or(first));
        loop {
            if let Some(ended) = self.past_hold(first, walk, console) {
                return Err(Box::new(ended));
            }
            self.give_back_beside_waiters(first, walk, console);
            let Some(listed) = self.listed_runs(first, walk, self.remote_left(desktop, walk.waited), console) else {
                return Err(Box::new(Attempt::Done(Remotely::Ended(self.interrupted_before_start(console)))));
            };
            // The budget counts the wait alone, not the builds of the listed builders' runs.
            let mut bounds = TakeBounds {
                left: Some(self.remote_left(desktop, walk.waited)),
                hold_left: walk.queue_hold_left(&walk.current.as_deref().unwrap_or(first).builder.alias, self.hold_limit(desktop)),
                ..TakeBounds::default()
            };
            let begun = Instant::now();
            let pool = Pool::Remote(BuilderPool::of(&walk.current.as_deref().unwrap_or(first).builder));
            let also: Vec<&RemoteRun> = listed.iter().collect();
            let taken = self.take_listed((pool, &also), since, &mut bounds, &mut hold.taken, console);
            walk.count_take(begun.elapsed(), &bounds);
            match taken {
                Ok((taking, taken)) => return Ok((taking, taken, listed)),
                Err(LeftHeld::Out) => return Err(Box::new(Attempt::Done(self.held_too_long(console)))),
                Err(LeftHeld::All) => walk.built.extend(listed),
            }
        }
    }

    /// The refusal `full` of an attempt whose wait for the pool of the builder the `walk` goes to, and those of the `listed`
    /// ones, ran out, which leaves each of them tried.
    fn stayed_full(&self, first: &RemoteRun, walk: &mut Walk, listed: Vec<RemoteRun>) -> Attempt {
        let current = walk.current.as_deref().unwrap_or(first).builder.alias.clone();
        walk.tried.insert(current);
        walk.tried.extend(listed.into_iter().map(|run| run.builder.alias));
        let outcome = if self.request.holds_builder() {
            RemoteOutcome::refused(FallbackReason::Full, POOL_STAYED_FULL.to_owned())
        } else {
            RemoteOutcome::default()
        };
        Attempt::refused(FallbackReason::Full, outcome, None)
    }

    /// Makes the builder whose slot a take of `listed`'s pools took, `taken` counted from 0 for the builder the walk
    /// was on, the one the `walk` is on and tried, the other listed builders' runs kept built for the walk. A run that
    /// came to another builder, whose route lines its take said ([`Run::take_listed`]), clears the worktree's
    /// built-here record and its nothing-back record's `built` list for it ([`Run::clear_built_here`]).
    ///
    /// # Errors
    ///
    /// The line saying which of the two cannot be cleared, so the attempt is not sent.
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
    /// rank order, each one's run built: none for a pinned run, a light run a critical request sent here, a run with
    /// nothing left of its remote budget `left`, and none when the pool of the builder it goes to, or of any of them,
    /// has room as the run queues, probed now: more free slots than live tickets ahead in it ([`PoolNow::has_room`]); but
    /// while a hold stands for the builder it goes to, whose waiters fill its pool, one with room is listed all the same. The
    /// pool of a builder a critical run of this PC holds counts as having none, and is listed too, but for a run that holds a
    /// builder itself, which lets a turn pass once that marker is gone ([`wait::HOLD_TURN`]) and would take a slot before it.
    /// The run then queues on the builder it goes to alone. The decision ranked the builders as they stood then, one with
    /// room first, so a full pick beside a builder with room means the pools changed since; the run waits on its pick alone
    /// all the same. The runs built stay built for the walk, none counted tried. The candidates are every untried builder of
    /// the routed run `first` that builds ([`Run::untried_runs`]). `None` when a Ctrl+C ended the walk as they were built.
    fn listed_runs(&mut self, first: &RemoteRun, walk: &mut Walk, left: Duration, console: &mut Console) -> Option<Vec<RemoteRun>> {
        if left.is_zero() || self.request.builder.is_some() || self.rerouted_for.is_some() {
            return Some(Vec::new());
        }
        let current = BuilderPool::of(&walk.current.as_deref().unwrap_or(first).builder);
        if wait::pools_now(self.root, &[current], &mut self.survey, console)[0].has_room() {
            return Some(Vec::new());
        }
        let mut runs = self.untried_runs(first, walk, console)?;
        // The pool of a builder a critical run of this PC holds has no room now, whatever its slots say. It is listed all the
        // same: the wait passes it over until the hold ends, and does not count the time.
        let mut said = drain::ProbeSaid::default();
        let mut unmeasured = |run: &RemoteRun| drain::measuring_now(&self.root.path, run.builder.id.as_deref(), console, &mut said).is_none();
        if self.request.holds_builder() {
            let (free, held) = runs.into_iter().partition(&mut unmeasured);
            walk.built.extend::<Vec<RemoteRun>>(held);
            runs = free;
        }
        let pools: Vec<BuilderPool> = runs
            .iter()
            .filter(|run| unmeasured(run))
            .map(|run| BuilderPool::of(&run.builder))
            .collect();
        let goes = walk.current.as_deref().unwrap_or(first);
        if self.queues_alone(goes, &pools, console) {
            walk.built.extend(runs);
            return Some(Vec::new());
        }
        Some(runs)
    }

    /// Whether the run queues for the full pool of the builder of `goes` alone, though it may take a slot of any of `pools`:
    /// one of those has room, and no hold stands for that builder. The decision that chose `goes` put a builder with room
    /// first, so the pools changed since.
    fn queues_alone(&mut self, goes: &RemoteRun, pools: &[BuilderPool], console: &mut Console) -> bool {
        let id = goes.builder.id.as_deref();
        if pools.is_empty() || drain::hold_stood(&self.root.path, id, console, &mut drain::ProbeSaid::default()) {
            return false;
        }
        wait::pools_now(self.root, pools, &mut self.survey, console).iter().any(PoolNow::has_room)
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
    /// never waits for the remote. A commit's stage and a gate in a commit's hooks have a shorter one ([`slot_wait_left`]).
    fn remote_left(&self, desktop: bool, waited: Duration) -> Duration {
        let runs = (desktop, self.rerouted_for.is_some());
        slot_wait_left(self.request, runs, (self.staged(), self.staging), waited)
    }

    /// Whether the routed run `run` is a desktop run, which never runs here ([`desktop_run`]).
    pub(super) fn is_desktop(&self, run: &RemoteRun) -> bool {
        desktop_run(run.desktop, self.staging.is_some(), self.rerouted_for.is_some())
    }

    /// Whether the routed run `run` is a locked desktop run, which waits in this PC's desktop queue
    /// ([`locked_desktop_run`]).
    pub(super) fn is_locked_desktop(&self, run: &RemoteRun) -> bool {
        locked_desktop_run(run.desktop, self.staging.is_some(), self.rerouted_for.is_some())
    }

    /// Calls the client for the routed run `remote` under `figures`, the remote slot held in `hold`, and ends the run as
    /// the client ended it. A refusal or a client that cannot start is a refusal, with the slot still held. A Ctrl+C
    /// during the call over a refusal ends the run here, with the remote slot released. A call the builder refused
    /// `full` waits for a slot there within what is left of the run's remote budget after `waited`, which the wait adds
    /// to ([`behind_full`](super::builder_wait::behind_full)), a run that holds its builder waits within it for the builder
    /// to empty ([`Emptying`]), a call refused `critical`, or not made as a marker of this PC stands, waits for the run that
    /// holds the builder to end unless this one goes elsewhere ([`Holds`]), a call the builder's drain refused waits behind the drain
    /// ([`behind_drain`](super::builder_wait::behind_drain)), and a call
    /// the builder refused `version` while a fresh push-pending marker names this gate's build waits for the push
    /// ([`behind_push`](super::builder_wait::behind_push)), unless the run is a commit's stage or a rerouted held-back run, each with the slot still held;
    /// a Ctrl+C during any wait ends the run here as one before the command started. A client
    /// that ended on its own keeps its own status, and the run writes or clears the worktree's nothing-back record
    /// ([`Run::leave_nothing_back`]).
    fn call_builder(&mut self, remote: &RemoteRun, hold: &mut Hold, calling: Calling<'_>, console: &mut Console) -> Attempt {
        let Calling {
            figures,
            session,
            waited,
            elsewhere,
            stays,
            behind,
            kept,
            starts,
        } = calling;
        let mut started = Instant::now();
        let env = routed_env(&self.request.env, remote.source_revision.as_deref());
        let given = unicode_words(&self.request.command).unwrap_or_default();
        let parts = CallParts {
            request: self.request,
            given: &given,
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
        let desktop = self.is_desktop(remote);
        let mut holds = self.holds(HoldSite::of(&call), (desktop, elsewhere), &mut *behind);
        let first = holds.first(starts, (self.client.as_mut(), &call), self.staging, console);
        let mut run_called = false;
        let kept = kept.filter(|_| self.hold_limit(desktop).is_some());
        let wait = SlotWait {
            request: self.request,
            left: self.remote_left(desktop, *waited),
            kept: kept.and_then(|kept| kept.value.map(|value| (self.remote_left(desktop, value), kept))),
            waited,
            stage: self.staging,
            run_called: &mut run_called,
            pending: self.push_to_wait_for(),
            emptying: self
                .request
                .holds_builder()
                .then(|| Emptying::new(self.request, wait::CRITICAL_UNANSWERED, stays)),
            holds,
        };
        // A full builder is waited for within the run's remote budget, a drain's refusal is no fallback, and neither is
        // a version refusal while this build's push is pending: the run waits, and goes on with the outcome of its
        // admitted attempt.
        let ended = after_waits(self.client.as_mut(), &call, first, wait, console);
        // Under the key lock the run holds: a run call that began, however the attempt ended, a Ctrl+C during a wait
        // after it included, left the builder a work folder.
        if run_called {
            worktree_record::add_builder(&self.root.path, &remote.key, &remote.builder.alias, console);
        }
        let Behind { outcome, admitted } = match self.waits_ended(remote, ended, *behind, console) {
            Ok(behind) => behind,
            Err(remotely) => return Attempt::Done(remotely),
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
        let fallback = outcome.fallback();
        // The path is read for every builder call that returned, a refused one that falls back here included, but for
        // one a Ctrl+C ended and for a `client` fallback, most of which made no builder call.
        if !interrupted && fallback != Some(FallbackReason::Client) {
            self.tailscale_read = self.start_tailscale_read(remote, console);
        }
        // A Ctrl+C during the call wins over a refusal: the command never runs here.
        if let Some(reason) = fallback.filter(|_| interrupted) {
            return self.interrupted_over(remote, reason, console);
        }
        if let Some(reason) = fallback {
            return Attempt::refused(reason, outcome, hold.taken.take());
        }
        self.ran_there(remote, &outcome, (figures, started, interrupted), console)
    }

    /// The push-pending marker the run's attempts may wait on ([`SlotWait::pending`]). A commit's stage holds the commit's slot,
    /// and a rerouted held-back run goes back to its local wait: neither waits for a push.
    fn push_to_wait_for(&self) -> Option<PathBuf> {
        may_wait_for_push(self.staging.is_some(), self.rerouted_for.is_some())
            .then(|| installed::push_pending_path(self.environment))
            .flatten()
    }

    /// Ends the attempt on `remote` a Ctrl+C ended over the builder's refusal for `reason`.
    fn interrupted_over(&mut self, remote: &RemoteRun, reason: FallbackReason, console: &mut Console) -> Attempt {
        // A `layout` refusal says the builder holds no usable work folder, whatever ended the run.
        let said = self.drop_warm_record(remote, reason);
        self.forget_builder(remote, reason, console);
        let ended = self.interrupted_before_start(console);
        if let Some(line) = said {
            console.err(&line);
        }
        Attempt::Done(Remotely::Ended(ended))
    }

    /// What the waits of the attempt on `remote` `ended` with, which the run acts on.
    ///
    /// # Errors
    ///
    /// How the run ends: by a Ctrl+C, or as not run, still refused `critical`, having waited `behind` holds for
    /// as long as it may ([`Run::held_out`]).
    fn waits_ended(&mut self, remote: &RemoteRun, ended: Option<Behind>, behind: Duration, console: &mut Console) -> Result<Behind, Remotely> {
        let Some(ended) = ended else {
            return Err(Remotely::Ended(self.interrupted_before_start(console)));
        };
        if ended.outcome.fallback() == Some(FallbackReason::Critical) && self.held_out(remote, behind) {
            return Err(self.held_too_long(console));
        }
        Ok(ended)
    }

    /// Ends the run whose command the builder of `remote` ran as the client's `outcome` says, under `figures`, its time
    /// counted from `started`, a Ctrl+C raised during it when `interrupted`.
    fn ran_there(
        &mut self,
        remote: &RemoteRun,
        outcome: &RemoteOutcome,
        (figures, started, interrupted): (Figures, Instant, bool),
        console: &mut Console,
    ) -> Attempt {
        let wall = started.elapsed();
        self.cold = outcome.raised.is_some();
        let words = unicode_words(&self.request.command);
        self.leave_nothing_back(remote, outcome, words.as_deref(), console);
        self.clear_godot_marks(remote, outcome, console);
        // A cold run's line names the ceiling the box was given.
        let ceiling = outcome.raised.unwrap_or(figures.ceiling);
        self.restore_after = restore_candidate(remote, outcome, words.as_deref(), ceiling, started);
        let stale = stale_lines(remote, outcome, words.as_deref());
        // The hint's git call waits until the run has let its remote slot go ([`Run::restore_and_close`]).
        self.hint_after = command_failed(outcome, interrupted).then(|| HintCheck::of(remote, git::GitBounds::of(&self.request.test_seams)));
        let passing = Passing {
            pass: Pass::On(&remote.builder.alias, wall, outcome.split, outcome.adjusted),
            ceiling,
            stale: &stale,
        };
        self.builder_call = BuilderCall::Ended;
        Attempt::Done(Remotely::Ended(self.remote_ended(outcome, passing, wall, console)))
    }

    /// The marks of the Godot projects whose Debug build the routed run `remote` makes, before its first attempt
    /// ([`godot_built_here::seen`]): none for a run `in_lane`, a later work folder of its worktree, which no play of the
    /// worktree's own folder reads, none for a build Godot does not load ([`misses_godot_s_build`]), and none, saying why
    /// in the log, for a record that cannot be read.
    fn seen_godot_marks(&self, remote: &RemoteRun, in_lane: bool, console: &mut Console) -> godot_built_here::Seen {
        let Some(words) = unicode_words(&self.request.command).filter(|words| !in_lane && !misses_godot_s_build(words)) else {
            return godot_built_here::Seen::default();
        };
        let projects = godot_built_here::debug_built(&words, &remote.root, &remote.subfolder);
        godot_built_here::seen(&self.root.path, &remote.key, &projects).unwrap_or_else(|line| {
            console.note(&line);
            godot_built_here::Seen::default()
        })
    }

    /// Removes the marks the routed run saw ([`Run::seen_godot_marks`]) once its command exited 0 on the builder of
    /// `remote`, a transfer that failed after it included: that build is the newer one. Marks that cannot be removed are
    /// said, and keep the project's plays here.
    fn clear_godot_marks(&self, remote: &RemoteRun, outcome: &RemoteOutcome, console: &mut Console) {
        if (outcome.status == 0 || outcome.transfer_failed)
            && let Err(line) = godot_built_here::clear(&self.root.root, &self.root.path, &remote.key, &self.godot_seen)
        {
            console.err(&line);
        }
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

    /// Gives up the remote attempt of the routed run `run` for `reason`, before it took a remote slot
    /// ([`Run::give_up`]), and says the run goes on here; a run given `--builder` or `--os`, a desktop run and a `--lock`
    /// or `--godot` run end instead ([`Run::pin_ended`]).
    pub(super) fn fell_back(&mut self, run: &RemoteRun, reason: FallbackReason, outcome: &RemoteOutcome, console: &mut Console) -> Remotely {
        if let Some(not_here) = self.not_here(run) {
            return self.pin_ended(reason, outcome, None, not_here, console);
        }
        let host = self.give_up(reason, outcome, None, console);
        console.err(&fallback_line(&host, reason, outcome.detail.as_deref(), Goes::Here));
        Remotely::Here
    }

    /// Why the routed run `run` never runs here once its builder did not run it: pinned with `--builder`, which wins, or
    /// not pinned and never here ([`Run::never_here`]); `None` for a run that falls back here.
    pub(super) fn not_here(&self, run: &RemoteRun) -> Option<NotHere<'r>> {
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
    /// fallback head ([`not_here_line`]), or for a run that holds a builder that it did not empty
    /// ([`not_emptied_line`]), then `said`, the line of a warm-up record the refusal dropped, and ends the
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
        let held = self.request.holds_builder().then(|| not_emptied_line(reason, outcome)).flatten();
        console.err(&held.unwrap_or_else(|| not_here_line(&host, reason, outcome, not_here)));
        if let Some(line) = said {
            console.err(line);
        }
        self.not_run(console)
    }

    /// Ends the log of a run its builder did not run and that does not run here, its last line said: failed, its release
    /// journaled with the run's remote tag.
    fn not_run(&mut self, console: &mut Console) -> Remotely {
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
        let tag = self.tag.take();
        self.journal_fallback(reason, outcome, tag.as_ref(), console);
        if let Some(taken) = held {
            slots::delete_claim(&taken.held, console);
            drop(taken);
            slots::wake_waiters(self.root, &mut self.survey, console);
        }
        self.note_attempt(outcome, console);
        tag.map_or_else(String::new, |tag| tag.host)
    }

    /// Adds an attempt given up for `reason` to the run's routing facts, with what its `outcome` found the builder to lack
    /// when it knows, and journals its fallback, naming the same, with the remote tag `tag`.
    fn journal_fallback(&mut self, reason: FallbackReason, outcome: &RemoteOutcome, tag: Option<&RemoteTag>, console: &mut Console) {
        let missing = outcome.missing.clone();
        if !missing.is_empty() {
            self.routing.fell_back_missing.push(FellBackMissing {
                attempt: self.routing.fell_back.len(),
                missing: missing.clone(),
            });
        }
        self.routing.fell_back.push(reason);
        self.journal.write(&JournalEvent::Fallback { reason, missing }, tag, console);
    }

    /// Removes the log of an attempt given up, so the client's own bytes do not stand beside the notes that say them,
    /// and gathers the attempt's `outcome` lines into the log's notes unsaid, all but the cold note of an attempt whose
    /// ceiling was raised ([`Run::give_up`]).
    fn note_attempt(&mut self, outcome: &RemoteOutcome, console: &mut Console) {
        // A run here starts from a log holding none of what the client wrote: the notes below say its lines again, and
        // the console writes again what the waits had written.
        match self.log.discard() {
            Ok(()) => console.log_discarded(),
            Err(error) => console.err(&format!(
                "gate: cannot remove the log {} of the attempt: {error}",
                self.log.path().display()
            )),
        }
        let raised = outcome.raised.is_some();
        for line in &outcome.lines {
            if raised && line.starts_with(remote::COLD_NOTE_PREFIX) {
                continue;
            }
            console.note_kept(line);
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
    pub(super) fn plan_here(&mut self, remote: &RemoteRun, plan: Plan, console: &mut Console) -> Result<(Plan, Option<HereWords>), Ended> {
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
}

/// Where a routed run's fallback line says it goes: to a builder, to one it asks again, or here.
#[derive(Clone, Copy)]
enum Goes<'a> {
    /// To this builder.
    To(&'a str),
    /// To this builder, which was unreachable earlier in the run.
    Again(&'a str),
    Here,
    /// Here, a commit's stage whose ceiling has too little left to try this builder.
    HereNotTo(&'a str),
}

impl<'a> Goes<'a> {
    /// Where a run whose `next` builder was found goes: to it, unless the run `keeps_time` for the hooks here; here with
    /// none. `again` says the `next` builder is asked again.
    fn after(next: Option<&'a RemoteRun>, keeps_time: bool, again: bool) -> Goes<'a> {
        match next.map(|next| next.builder.alias.as_str()) {
            None => Goes::Here,
            Some(next) if keeps_time => Goes::HereNotTo(next),
            Some(next) if again => Goes::Again(next),
            Some(next) => Goes::To(next),
        }
    }
}

/// The line a routed run says as it falls back for `reason` from the builder `host`, saying where it `goes`: `trying
/// <next>`, `trying <next> again` for a builder asked again, `running here`, or, for a commit's stage that keeps the
/// time left for the hooks here, that and the builder it did not try; a client that could not start says why,
/// `detail`. A run a marker of this PC kept off the builder ([`never_called`]) that goes to another says the head alone.
fn fallback_line(host: &str, reason: FallbackReason, detail: Option<&str>, goes: Goes<'_>) -> String {
    let goes = match goes {
        // The next builder's own lines say where the run goes.
        Goes::To(_) if never_called(reason, detail) => return fallback_head(host, reason, detail),
        Goes::To(next) => format!("trying {next}"),
        Goes::Again(next) => format!("trying {next} again"),
        Goes::Here => "running here".to_owned(),
        Goes::HereNotTo(next) => format!("running here, {next} not tried: the hooks here need the time left"),
    };
    format!("{}; {goes}", fallback_head(host, reason, detail))
}

/// Why the builder `host` did not run the command, as a fallback line says it before where the run goes
/// ([`fallback_line`]): `gate: remote <host> <reason>`, or for a client that could not start, why, `detail`; a failed
/// snapshot push, `gate: the snapshot push to <host> failed`, with the hint `detail` carries, a partial clone's, in
/// parentheses; and one a marker of this PC kept the run off, which was never called, what it is held for.
fn fallback_head(host: &str, reason: FallbackReason, detail: Option<&str>) -> String {
    match reason {
        FallbackReason::Client => format!("gate: remote {host} client could not start: {}", detail.unwrap_or("no reason given")),
        FallbackReason::Push => {
            let hint = detail.map_or_default(|hint| format!(" ({hint})"));
            format!("gate: the snapshot push to {host} failed{hint}")
        }
        _ if never_called(reason, detail) => format!("gate: not trying {host}: {}", detail.unwrap_or_default()),
        _ => format!("gate: remote {host} {}", reason.as_str()),
    }
}

/// Whether a routed run of `request` waits out its work folder's other holders up to its own ceiling: a `desktop`,
/// `--lock` or `--godot` run, which never runs here ([`wait::never_runs_here`]), and a heavy run, which here would take a heavy slot
/// for its whole length and build again what the work folder already holds. A commit's stage (`staged`) and a light
/// run keep the short wait.
pub(super) fn waits_its_ceiling(request: &RunRequest, desktop: bool, staged: bool) -> bool {
    wait::never_runs_here(request, desktop) || (request.slot == Slot::Heavy && !staged)
}

/// What a run pinned with `--builder` says after its builder's fallback head, in place of where the run goes.
const PIN_NOT_HERE: &str = "--builder given, so not running here";
/// What a run given `--os` says after its last builder's fallback head, in place of where the run goes.
const OS_NOT_HERE: &str = "--os given, so not running here";
/// What a desktop run says after its builder's fallback head, in place of where the run goes.
const DESKTOP_NOT_HERE: &str = "a desktop run never runs here";

/// Why a routed run whose builder did not run it ends instead of running here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotHere<'a> {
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
pub(super) fn not_here_line(host: &str, reason: FallbackReason, outcome: &RemoteOutcome, not_here: NotHere<'_>) -> String {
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

/// What the last line of a run that holds a builder says it waited for when its budget ended waiting for a remote slot.
const POOL_STAYED_FULL: &str = "this PC's other runs kept its remote slots";

/// The line a run that holds a builder says as it ends, not run, for `reason`: its budget ended before the builder was
/// empty, with what it last waited for, the box's own line or the wait on this PC the `outcome`'s detail names; or the
/// builder has no slot count, in the box's words. `None` for any other end, which [`not_here_line`] says.
pub(super) fn not_emptied_line(reason: FallbackReason, outcome: &RemoteOutcome) -> Option<String> {
    let said = box_line(outcome).map(|line| line.strip_prefix("gate: ").unwrap_or(line));
    match reason {
        FallbackReason::Uncounted => Some(format!("gate: not run: {}", said.unwrap_or("the builder has no slot count"))),
        FallbackReason::Going | FallbackReason::Critical | FallbackReason::Full | FallbackReason::Busy => {
            let known = said.or(outcome.detail.as_deref());
            let last = if reason == FallbackReason::Busy {
                known?
            } else {
                known.unwrap_or(reason.as_str())
            };
            let minutes = wait::CRITICAL_LIMIT.as_secs() / 60;
            Some(format!("gate: not run: the builder did not empty within {minutes} minutes: {last}"))
        }
        _ => None,
    }
}

/// Whether a run that fell back for `reason` with `outcome` is worth another builder. `inputs` and `lfs` are only when
/// the box itself refused at its run call ([`RemoteOutcome::run_called`]): before it, the cause is mostly this PC's, such
/// as a file or an LFS object it cannot send, and every builder would cost a slot wait, a preflight, a push and a
/// transfer to fail the same way. `push` is unless the client gave its partial-clone hint ([`RemoteOutcome::detail`]),
/// as objects this PC's clone lacks fail a push to any builder. Every other reason is when [`RETRIED`] lists it.
fn worth_another_builder(reason: FallbackReason, outcome: &RemoteOutcome) -> bool {
    match reason {
        FallbackReason::Inputs | FallbackReason::Lfs => outcome.run_called,
        FallbackReason::Push => outcome.detail.is_none(),
        _ => RETRIED.contains(&reason),
    }
}

/// The fallback reasons always worth another builder, as another may not share them: a builder may be full, held by one
/// run alone, busy,
/// unreachable or wedged, may lack the version, parity, install, tools or `--lock` the run needs, may have rebooted, and
/// may hold a work folder of another layout or a refused work root. `inputs`, `lfs` and `push` depend on the outcome
/// ([`worth_another_builder`]). `client` (this PC could not make the call) and `desktop` are never worth one: they run
/// here, and an `--os`, desktop, `--lock` or `--godot` run ends instead.
const RETRIED: [FallbackReason; 13] = [
    FallbackReason::Full,
    FallbackReason::Critical,
    FallbackReason::Busy,
    FallbackReason::Unreachable,
    FallbackReason::Version,
    FallbackReason::Parity,
    FallbackReason::Install,
    FallbackReason::Tools,
    FallbackReason::Lock,
    FallbackReason::Wedged,
    FallbackReason::Layout,
    FallbackReason::Rebooted,
    FallbackReason::Root,
];

/// A line holding a failure marker: its number, counted from 1, and its text as printed.
pub(super) type Marker = (usize, String);

/// The `take` of a slot of a pool, naming `parent_pid` when the gate runs under a parent whose slot did not cover it.
pub(super) fn take_event(slots: Vec<String>, waited_seconds: f64, abandoned: Vec<String>, parent_pid: Option<u32>) -> JournalEvent {
    JournalEvent::Take {
        slots,
        waited_seconds,
        abandoned,
        machine: None,
        parent_pid,
    }
}
