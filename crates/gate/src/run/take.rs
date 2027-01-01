//! Taking the local slots or the machine: lending, the load blocks, and abandoning what was taken.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gate_args::RunRequest;
use gate_router::RemoteRun;
use gate_router::balance::{PassFigures, Standings};
use gate_state::{Estimate, FallbackReason, JournalEvent, RemoteTag};
use gate_win32::{Job, OwnedMutexGuard};
use jiff::Timestamp;
use serde_json::{Map, Value};

use crate::acquire;
use crate::console::Console;
use crate::covered::Covered;
use crate::durations::expected_field;
use crate::journal::RunJournal;
use crate::late::LateSlot;
use crate::load::{self, Measuring, When};
use crate::log::Log;
use crate::machine::{self, Machine, MachineWait, MachineWaited};
use crate::nesting::Nesting;
use crate::remote::RemoteOutcome;
use crate::resolve::ResolvedRoot;
use crate::slots::{self, BuilderPool, ClaimOf, Pool, Survey, Taken, ThisGate};
use crate::wait::{AlsoListed, Arrival, UnderParent, Wait, Waited};

use super::commit_stage::StageClock;
use super::key_wait::Figures;
use super::remote_call::{Hold, Refusal, Remotely, take_event};
use super::{Run, say_ceiling, say_expected};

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

/// How a wait for a slot ended.
pub(super) enum Taking {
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

/// Why a run left its wait for a remote slot for a hold.
pub(super) enum LeftHeld {
    /// A critical run of this PC holds every builder it listed ([`Waited::Held`]).
    All,
    /// It waited beside holds for as long as it may ([`Waited::HeldOut`]).
    Out,
}

/// How long a take waits for its slot ([`Run::take_listed`]).
#[derive(Default)]
pub(super) struct TakeBounds {
    /// What is left of the run's remote budget; `None` for the whole budget.
    pub(super) left: Option<Duration>,
    /// What is left of the time the run may wait beside holds, which `left` does not count; `None` when it does.
    pub(super) hold_left: Option<Duration>,
    /// How much of the wait `left` did not count, set once the wait ended.
    pub(super) uncounted: Duration,
}

/// How one builder's attempt of a routed run ended ([`Run::attempt`]).
pub(super) enum Attempt {
    /// The run ends as this says.
    Done(Remotely),
    /// The builder sent the run back.
    Refused(Refusal),
}

impl Attempt {
    /// The attempt the builder refused for `reason`, with the client's `outcome` and the remote slot `held`.
    pub(super) fn refused(reason: FallbackReason, outcome: RemoteOutcome, held: Option<Taken>) -> Attempt {
        Attempt::Refused(Refusal {
            reason,
            outcome: Box::new(outcome),
            held,
        })
    }

    /// How a commit stage's call with the client's `outcome` ended: handed back to the commit once the box said it
    /// started the command ([`RemoteOutcome::command_started`]); else a refusal for the client, whatever kept it from
    /// starting, with the stage's remote slot from `hold`.
    pub(super) fn staged(outcome: RemoteOutcome, hold: &mut Hold) -> Attempt {
        if outcome.command_started {
            return Attempt::Done(Remotely::Staged(Box::new(outcome)));
        }
        let reason = outcome.fallback().unwrap_or(FallbackReason::Client);
        Attempt::refused(reason, outcome, hold.taken.take())
    }
}

impl Run<'_> {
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
    pub(super) fn late_taker(&mut self, parent_pid: Option<u32>, ceiling: u64) -> (Taker<'_>, &mut Option<LateSlot>, &mut Option<Covered>) {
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
    /// makes the take say how long it waited, after the claim and its journal line and before the expected-time line, and
    /// then a light run that started for being known to be short, on the slot kept for such runs or ahead of a critical
    /// request, says so ([`Wait::short_lines`]).
    pub(super) fn take(
        &mut self,
        pool: Pool,
        since: Option<Instant>,
        left: Option<Duration>,
        held: &mut Option<Taken>,
        console: &mut Console,
    ) -> Taking {
        let mut bounds = TakeBounds {
            left,
            ..TakeBounds::default()
        };
        match self.take_listed((pool, &[], &Standings::default()), since, &mut bounds, held, console) {
            Ok((taking, _)) => taking,
            Err(_) => unreachable!("only a remote wait leaves a held builder"),
        }
    }

    /// [`Run::take`] of a slot of `pool`, or, with `also` the runs of the other listed builders in score order, of
    /// whichever listed pool has one first ([`Wait::queue_listed`]), each pass ranking them by the decision's `standings`,
    /// and the index in that wait's listed pools of the one it took, 0 for `pool`. The ticket is deleted
    /// straight after the take; then everything of the take follows the builder taken: the run's remote tag names it, and its
    /// estimate, re-read for it, gives the claim's `expected`, the ceiling and the expected-time line.
    ///
    /// # Errors
    ///
    /// Why the run left the wait for a hold ([`LeftHeld`]), the ticket deleted and the waiters woken.
    pub(super) fn take_listed(
        &mut self,
        (pool, also, standings): (Pool, &[&RemoteRun], &Standings),
        since: Option<Instant>,
        bounds: &mut TakeBounds,
        held: &mut Option<Taken>,
        console: &mut Console,
    ) -> Result<(Taking, usize), LeftHeld> {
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
            under: self.under_parent(),
            expected: expected.as_ref(),
        };
        let others: Vec<AlsoListed<'_>> = also
            .iter()
            .map(|run| AlsoListed {
                pool: BuilderPool::of(&run.builder),
                alias: &run.builder.alias,
                ranks: standings.of(&run.builder.alias),
            })
            .collect();
        let ranks = self.tag.as_ref().map_or(PassFigures::ALIKE, |tag| standings.of(&tag.host));
        let mut wait = Wait::queue_listed(self.root, (pool, ranks, &others), arrival, self.host, console);
        self.limit_wait(&mut wait, bounds);
        // Only a light run its start decision kept here may be sent to a builder by a critical request; one that routed
        // and fell back here is never rerouted ([`Run::may_reroute`]).
        if matches!(pool, Pool::Local(gate_state::SlotKind::Light)) && self.would.is_some() && self.may_reroute && !self.request.names_builders() {
            wait.may_route();
        }
        if pool.is_remote() && self.rerouted_for.is_some() {
            wait.keep_spare();
        }
        let (taken, index) = loop {
            let ended = wait.until_taken(&mut self.survey, console);
            bounds.uncounted = wait.uncounted();
            match ended {
                Waited::Taken { taken, pool } => break (held.insert(taken), pool),
                Waited::Lent(beside) => {
                    let Some(figures) = self.lent_as_it_waits(beside, estimate.as_ref(), expected.as_ref(), console) else {
                        wait.refuse_lend();
                        continue;
                    };
                    wait.end(console);
                    slots::wake_waiters(self.root, &mut self.survey, console);
                    return Ok((Taking::Lent(figures), 0));
                }
                Waited::Interrupted => {
                    self.abandon(wait, pool, queued, console);
                    return Ok((Taking::Interrupted, 0));
                }
                left @ (Waited::TimedOut | Waited::Held | Waited::HeldOut | Waited::HeldBack(_)) => {
                    wait.end(console);
                    slots::wake_waiters(self.root, &mut self.survey, console);
                    return left_with(&left, queued).map(|taking| (taking, 0));
                }
            }
        };
        let waited = queued.elapsed().as_secs_f64();
        let took_line = wait.took_line(index, waited);
        let short_lines = wait.short_lines(taken, estimate.as_ref());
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
        let (figures, resolved) = Figures::of_take(self.request, estimate.as_ref());
        // A commit's stage runs under what is left of the commit's own ceiling, not one of the builder's.
        let figures = self.staging.map_or(figures, StageClock::left);
        let (mut taker, survey) = self.taker(parent_pid, expected.as_ref(), figures.ceiling);
        taker.took(taken, pool, waited, survey, console);
        say_took(took_line.as_deref(), &short_lines, console);
        say_expected(estimate.as_ref(), resolved, console);
        Ok((Taking::Took(took, figures), index))
    }

    /// The parent whose slot the run waits under, for its take ([`Arrival::under`]).
    fn under_parent(&self) -> Option<UnderParent> {
        let (parent, lends) = match self.nesting {
            Nesting::Under(parent) => (parent, true),
            // A parent that holds no slot has none to lend: it names only the pause marker the gate keeps.
            Nesting::Beside(parent) => (parent, false),
            _ => return None,
        };
        Some(UnderParent {
            pid: parent.pid,
            start_ms: parent.start_ms,
            lends,
        })
    }

    /// Limits `wait` to the `left` of `bounds`, when given ([`Wait::limit_to`]), which no drain marker holds off for a run that holds a
    /// builder ([`Wait::stop_at`]), and a commit's stage's also to what its clock lets it wait, which none holds off
    /// either. A wait given a `hold_left` keeps the time beside a hold from its limit ([`Wait::uncount_holds`]).
    fn limit_wait(&self, wait: &mut Wait<'_>, bounds: &TakeBounds) {
        if let Some(left) = bounds.hold_left {
            wait.uncount_holds(left);
        }
        if let Some(left) = bounds.left {
            wait.limit_to(left);
            if self.request.holds_builder() {
                wait.stop_at(left);
            }
        }
        if let Some(stage) = self.staging {
            wait.stop_at(stage.wait(None));
        }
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
    pub(super) fn take_machine(&mut self, held: &mut Option<Machine>, console: &mut Console) -> Taking {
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
    pub(super) fn log_load(&mut self, when: When, job: Option<&Job>, console: &mut Console) {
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
    pub(super) fn log_owed_end_load(&mut self, job: Option<&Job>, console: &mut Console) {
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
}

/// What a wait that `left` the queue with no slot, neither taken, lent nor interrupted, comes to, its run `queued` since then.
///
/// # Errors
///
/// The hold it was left for.
fn left_with(left: &Waited, queued: Instant) -> Result<Taking, LeftHeld> {
    match left {
        Waited::Held => Err(LeftHeld::All),
        Waited::HeldOut => Err(LeftHeld::Out),
        Waited::HeldBack(by) => Ok(Taking::HeldBack { by: *by, queued }),
        Waited::TimedOut => Ok(Taking::Full),
        Waited::Taken { .. } | Waited::Lent(_) | Waited::Interrupted => unreachable!("each is acted on as the wait ends so"),
    }
}

/// Says the line of a slot taken after a wait, `took_line`, as a wait's own, then its `short_lines`.
fn say_took(took_line: Option<&str>, short_lines: &[String], console: &mut Console) {
    if let Some(line) = took_line {
        console.wait(line);
    }
    for line in short_lines {
        console.err(line);
    }
}
