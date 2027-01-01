//! How a routed run meets a critical run of this PC that holds the builder it goes to, before it queues for a slot.

use std::time::{Duration, Instant};

use gate_router::RemoteRun;
use gate_state::FallbackReason;

use super::{Remotely, Walk};
use crate::console::Console;
use crate::remote::{RemoteOutcome, drain};
use crate::run::Run;
use crate::run::builder_wait::{HoldEnd, HoldSite, kept_off};
use crate::run::take::Attempt;

impl Run<'_> {
    /// How the routed run `first` goes on at the builder the `walk` goes to while a critical run of this PC holds it, before
    /// it queues for its pool, so with no remote slot: `None` once no marker stands there, and while one does when the run
    /// waits in one line for it and others ([`Run::lines_up`]), one of which no critical run holds: that builder stays
    /// untried, and the log alone notes, once a builder, that it is passed over for now. With every one of them held the run
    /// waits this builder's hold out. Else how the attempt ends: refused `critical`, never having called the builder, when
    /// the run goes elsewhere without such a line or may wait no longer; not run, once it waited behind holds for as long as
    /// it may ([`Run::held_out`]); or a Ctrl+C.
    pub(super) fn past_hold(&mut self, first: &RemoteRun, walk: &mut Walk, console: &mut Console) -> Option<Attempt> {
        let current = walk.current.as_deref().unwrap_or(first).clone();
        let alias = &current.builder.alias;
        let id = current.builder.id.as_deref();
        let measuring = drain::measuring_now(&self.root.path, id, console, &mut drain::ProbeSaid::default())?;
        walk.tried.insert(alias.clone());
        let Some(goes) = self.goes_elsewhere(first, walk, console) else {
            return Some(Attempt::Done(Remotely::Ended(self.interrupted_before_start(console))));
        };
        if goes {
            if !self.lines_up(&current, walk) {
                return Some(Attempt::refused(FallbackReason::Critical, kept_off(&measuring), None));
            }
            if self.any_unheld(walk, console) {
                walk.tried.remove(alias);
                if walk.noted_held.insert(alias.clone()) {
                    console.note(&format!("gate: not trying {alias}: {}", measuring.held_for()));
                }
                return None;
            }
        }
        let ended = self.parked(&current, walk, kept_off(&measuring), console);
        if goes && ended.is_none() {
            walk.tried.remove(alias);
        }
        ended
    }

    /// Whether the run, kept off its builder `current` by a hold and free to go elsewhere, waits in one line for that builder
    /// and the untried ones, whose runs the `walk` has built: never one that holds a builder itself, a light run a critical
    /// request sent here or one at a builder asked again, nor with no untried builder left. Such a run has the budget it
    /// kept given back ([`Run::give_back`]); with nothing left of it all the same, it lists no other builder
    /// ([`Run::listed_runs`]), and so does not line up.
    fn lines_up(&self, current: &RemoteRun, walk: &mut Walk) -> bool {
        let apart = self.request.holds_builder() || self.rerouted_for.is_some() || walk.asked_back();
        if apart || untried(walk).next().is_none() {
            return false;
        }
        self.give_back(current, walk);
        !self.remote_left(self.is_desktop(current), walk.waited).is_zero()
    }

    /// Whether no critical run of this PC holds one of the untried builders whose runs the `walk` has built.
    fn any_unheld(&self, walk: &Walk, console: &mut Console) -> bool {
        let mut said = drain::ProbeSaid::default();
        untried(walk).any(|run| drain::measuring_now(&self.root.path, run.builder.id.as_deref(), console, &mut said).is_none())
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
}

/// The runs the `walk` has built of builders it has not tried.
fn untried(walk: &Walk) -> impl Iterator<Item = &RemoteRun> {
    walk.built.iter().filter(|run| !walk.tried.contains(&run.builder.alias))
}
