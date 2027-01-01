//! The start decision, the queue and release lines, and the reroute of a held-back light gate.

use std::collections::HashSet;
use std::ffi::OsString;
use std::time::{Duration, Instant};

use gate_args::{RunRequest, Slot};
use gate_router::{Nested, RemoteRun, Route};
use gate_state::{Estimate, JournalEvent, RebuildOwner, RemoteTag};
use serde_json::{Map, Value};

use crate::answer::USAGE_STATUS;
use crate::console::Console;
use crate::covered::Covered;
use crate::durations::{RunDurations, RunIdentity};
use crate::journal::RunJournal;
use crate::nesting::{Nesting, Parent, covers};
use crate::resolve::Environment;
use crate::route::{self, Placed, RunWords, RunsUnder};
use crate::slots::{ClaimOf, LendMarker, Takes};
use crate::tailscale;
use crate::wait;

use super::key_wait::Figures;
use super::no_build_record::{HereWords, alone_refused, take_dropped};
use super::program::{Adjusted, NotRun, Plan, Where};
use super::remote_call::{Hold, Remotely, take_event};
use super::take::Taking;
use super::{Ended, Run, ended_at_route, finish_log, never_lent, prepare_log, takes_own_slot, unicode_words};

impl<'a> Run<'a> {
    /// The route the run goes by, decided by `environment` ([`Run::route`]), and the words it runs here
    /// ([`Run::take_local`]). A light run here that would drop its `--no-build` drops it first and is decided as a heavy
    /// run of the words it left ([`Run::drop_before_route`]), its repo's `.gate/local.toml` matched against the words as
    /// given too. A routed gate a commit run's slot covers then routes beside
    /// that run, its nesting kept in `beside` ([`Run::route_beside_commit`]), and the run reads its durations
    /// ([`Run::open_durations`]). A refused run journals its refusal ([`route::refused_event`]), its one line.
    ///
    /// # Errors
    ///
    /// The status a refused route ends the run with ([`ended_at_route`]), or the one [`Run::take_local`] ends it with.
    pub(super) fn settle_route(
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
            // Once the log is finished, so it holds what it held before the line.
            if let Route::Refused(refusal) = &route {
                let event = route::refused_event(self.request, refusal, self.sent.as_ref());
                self.journal.write(&event, None, console);
            }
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
    pub(super) fn run_as_heavy(&mut self, words: &[String], console: &mut Console) {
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
    pub(super) fn run_as_critical(&mut self, words: &[String]) {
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
    /// back here, with no durations, which it opened for its run on the builder, and so with no trial left to count, in the
    /// store or a rebuild of it ([`Balanced::end_trial`](gate_router::balance::Balanced::end_trial)). One that drops its `--no-build`
    /// (`dropped` holds the words it runs) where the commit's slot does not cover a heavy gate runs as heavy
    /// ([`Run::run_as_heavy`]), as such a run here from the start does. One the commit's slot then covers says and
    /// journals its cover now, before its plan, so its journal ends whatever comes next. Any other run is left as it is.
    pub(super) fn back_under_commit(&mut self, dropped: Option<&[String]>, console: &mut Console) {
        let Some(nesting) = self.here_nesting.take() else {
            return;
        };
        self.nesting = nesting;
        self.durations = None;
        if let Some(balanced) = &mut self.routing.balanced {
            balanced.end_trial();
        }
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

impl Run<'_> {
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
            let under = RunsUnder {
                nested: Nested::Lent,
                inside_a_gate: self.nesting.inside_a_gate(),
                local_parent: None,
            };
            let words = RunWords {
                given,
                heavy_dropped: &|_, _| None,
            };
            let decided = route::route(self.request, environment, (under, words), (self.root, &self.gate), console);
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
        let under = RunsUnder {
            nested: self.nesting.nested(),
            inside_a_gate: self.nesting.inside_a_gate(),
            local_parent: self.nesting.local_parent(environment.local_parent.as_deref()),
        };
        let words = RunWords {
            given,
            heavy_dropped: &|place, said| self.heavy_dropped_words(place, said),
        };
        let route::Decided {
            mut route,
            placed: place,
            warm_hash,
            spare_folders,
            decision,
            sent,
        } = route::route(self.request, environment, (under, words), (self.root, &self.gate), console);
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
    pub(super) fn estimate(&mut self, console: &mut Console) -> Option<Estimate> {
        let host = self.tag.as_ref().map(|tag| tag.host.as_str());
        self.durations.as_mut()?.estimate(host, console)
    }

    /// The builder the run's decision sent it to as a trial, wherever the run ended up: the alias of the balanced entry
    /// marked so, until the release takes the routing facts.
    fn trial_builder(&self) -> Option<String> {
        let balanced = self.routing.balanced.as_ref()?;
        balanced.entries.iter().find(|entry| entry.trial).map(|entry| entry.alias.clone())
    }

    /// Ends the trial the decision sent the run on ([`Balanced::end_trial`](gate_router::balance::Balanced::end_trial)) when its
    /// builder is not among those `tried`: a run that took another builder's slot first learnt nothing of that one, so no
    /// trial is counted there.
    pub(super) fn end_untried_trial(&mut self, tried: &HashSet<String>) {
        let untried = self.trial_builder().is_some_and(|trial| !tried.contains(&trial));
        if untried && let Some(balanced) = &mut self.routing.balanced {
            balanced.end_trial();
        }
    }

    /// Journals the run's `release` line of `slots`, held `held_seconds`, with how the run `ended` and the run's remote
    /// tag, and files the run in the durations store in the same hold of the journal mutex when it took a slot of its own
    /// and reached a verdict. A trial its decision sent it on that it missed, refused there or ended without a counted
    /// verdict, counts there in the same hold ([`gate_state::missed_trial`]).
    pub(super) fn write_release(&mut self, slots: Vec<String>, held_seconds: f64, ended: Option<&Ended>, console: &mut Console) {
        let facts = ended.and_then(|ended| ended.facts);
        let trial = self.trial_builder();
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
            trace: Box::new(std::mem::take(&mut self.trace)),
            cold: self.cold,
            path: self.tailscale_path(console),
            routing,
        };
        let remote = self.tag.as_ref();
        let filing = self
            .durations
            .as_ref()
            .and_then(|durations| durations.filing(remote.map(|tag| tag.host.as_str()), facts, self.cold, trial.as_deref()));
        let filed = self
            .journal
            .write_then(&release, remote, console, |time| filing.as_ref().map(|filing| filing.file(time)));
        if let (Some(durations), Some(Some(filed))) = (&mut self.durations, filed) {
            for filed in filed {
                durations.filed(filed, console);
            }
        }
    }

    /// Starts reading Tailscale's path to the builder of `remote`, whose call returned, on a thread of its own, ended by
    /// the run's Ctrl+C; `None`, with a note in the log, when the thread cannot be started.
    pub(super) fn start_tailscale_read(&self, remote: &RemoteRun, console: &mut Console) -> Option<tailscale::PendingPath> {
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
    /// its read has finished, never waited on (but for `--test-tailscale-wait-ms`); `None` when unknown and for a
    /// `client` fallback, most of which made no builder call. The log alone notes `gate: tailscale path not read: <why>`
    /// for a read that failed, timed out or was interrupted, `gate: tailscale path not read in time for the release line`
    /// for one not finished, and `gate: tailscale path read failed` for one whose thread ended without an answer
    /// ([`tailscale::Taken::note`]).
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
    pub(super) fn rebuild_durations(&mut self, console: &mut Console) {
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
    pub(super) fn lend_marker(
        &self,
        parent_pid: u32,
        ceiling: u64,
        expected: Option<&Map<String, Value>>,
        console: &mut Console,
    ) -> Option<LendMarker> {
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
    pub(super) fn queue(&mut self, route: &Route, console: &mut Console) {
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

    /// Asks once whether the light run the critical request of gate `by` held back, out of the queue it joined at
    /// `queued`, would route on heavy, and runs it on the builder when it would ([`Run::here`]). How the run ended
    /// there; [`Remotely::Here`] when it goes back to its wait here, its command not routing or its route fallen back.
    /// A run the heavy decision refuses ends with the usage status, its lines appended to its log as a run refused at
    /// its start writes them ([`ended_at_route`]). The lines the route says are held, not written to the log, as a heavy
    /// routed run's are before its log opens: a fallback removes the log the client wrote, and the reopened log takes
    /// them, the fallback line after them.
    pub(super) fn route_held_back(&mut self, by: u32, queued: Instant, hold: &mut Hold, console: &mut Console) -> Remotely {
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
    pub(super) fn take_own(&mut self, hold: &mut Hold, console: &mut Console) -> Taking {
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
    pub(super) fn lent_as_it_waited(&mut self, plan: Plan, hold: &mut Hold, figures: Figures, console: &mut Console) -> Ended {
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
    pub(super) fn on_parent(&mut self, parent: &Parent, plan: Plan, figures: Figures, console: &mut Console) -> Ended {
        self.lent = true;
        self.journal.write(&JournalEvent::Parent { parent_pid: parent.pid }, None, console);
        console.err(&format!(
            "gate: running under the {} slot of gate {} while a critical request drains; taking no slot",
            parent.held.as_str(),
            parent.pid
        ));
        self.command(plan, figures, console)
    }

    /// The plan of a run here from the start: the first plan, unless `local` dropped the command's `--no-build`
    /// ([`Run::local_words`]); then a plan of the words it left. With the words it runs; else how the run ended when
    /// they cannot be planned.
    pub(super) fn plan_local(&self, plan: Plan, local: Option<HereWords>, console: &mut Console) -> Result<(Plan, Option<HereWords>), Ended> {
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
    /// ([`readies_log_first`](super::program::readies_log_first)).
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

    /// A plan of `words`, which a run here runs in place of the command as given; else how the run ended when they
    /// cannot be planned.
    pub(super) fn replan(&self, words: &[OsString], console: &mut Console) -> Result<Plan, Ended> {
        self.replan_with(words, Adjusted::NONE, console)
    }

    /// [`Run::replan`], with the command's environment `adjusted`.
    pub(super) fn replan_with(&self, words: &[OsString], adjusted: Adjusted<'_>, console: &mut Console) -> Result<Plan, Ended> {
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
}
