//! A builder that was unreachable earlier in a run is asked once more once the run's other builders are spent.

use std::collections::HashSet;

use gate_router::{LaterCandidate, RemoteRun};
use gate_state::FallbackReason;
use gate_win32::Interrupt;

use crate::console::Console;
use crate::remote::RemoteOutcome;

use super::Run;
use super::remote_call::{Next, Walk};

/// The builders of a walk that refused the run `unreachable`, and those asked again since, each at most once.
#[derive(Default)]
pub(super) struct AskAgain {
    /// The aliases of the builders to ask again.
    unreachable: HashSet<String>,
    /// The aliases of the builders asked again.
    asked: HashSet<String>,
}

impl AskAgain {
    /// Whether the builder `alias` was asked again.
    pub(super) fn asked(&self, alias: &str) -> bool {
        self.asked.contains(alias)
    }

    /// Whether any builder was asked again.
    pub(super) fn any_asked(&self) -> bool {
        !self.asked.is_empty()
    }

    /// Takes the builder `alias` off the record and counts it as asked again; `false` when it is not recorded.
    fn take(&mut self, alias: &str) -> bool {
        let recorded = self.unreachable.remove(alias);
        if recorded {
            self.asked.insert(alias.to_owned());
        }
        recorded
    }
}

/// The kind of run a builder refused, as far as going back to the builder goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Refusing {
    /// A run that may go back to the builder.
    Plain,
    /// A commit's stage.
    CommitStage,
    /// A light run a critical request sent to a builder.
    Rerouted,
    /// A run that holds a builder itself.
    HoldsBuilder,
    /// A run that went back to a builder a hold kept it off.
    Returned,
}

/// What a refusal's record goes by ([`worth_asking_again`]).
#[derive(Clone, Copy)]
struct Refused {
    reason: FallbackReason,
    /// The connection was lost once the command started, so it may have run there.
    lost_mid_run: bool,
    /// The kind of run that was refused.
    run: Refusing,
    /// The builder was asked again before.
    asked_again: bool,
    /// The refusal is that of a setup call this PC cut ([`RemoteOutcome::setup_cut`]).
    setup_cut: bool,
}

/// Whether the builder of a refusal is recorded to be asked again: only an unreachable one that cannot have run the
/// command and whose setup call this PC did not cut, which could take as long again, of a run that may go back to it.
fn worth_asking_again(refused: Refused) -> bool {
    refused.reason == FallbackReason::Unreachable
        && !refused.lost_mid_run
        && refused.run == Refusing::Plain
        && !refused.asked_again
        && !refused.setup_cut
}

impl Walk {
    /// The kind of a run of `kind` as a refusal of this walk reads it: once it went back to a held builder, with its budget
    /// restored, it records no builder to ask again.
    fn refusing_as(&self, kind: Refusing) -> Refusing {
        if self.returned && kind == Refusing::Plain {
            Refusing::Returned
        } else {
            kind
        }
    }
}

impl Run<'_> {
    /// The kind of this run, as [`worth_asking_again`] reads it.
    fn refusing(&self) -> Refusing {
        if self.staging.is_some() {
            Refusing::CommitStage
        } else if self.rerouted_for.is_some() {
            Refusing::Rerouted
        } else if self.request.holds_builder() {
            Refusing::HoldsBuilder
        } else {
            Refusing::Plain
        }
    }

    /// Records the builder of `current`, which refused the run for `reason` with `outcome`, to be asked again, when
    /// [`worth_asking_again`].
    pub(super) fn keep_unreachable(&self, (reason, outcome): (FallbackReason, &RemoteOutcome), current: &RemoteRun, walk: &mut Walk) {
        let alias = &current.builder.alias;
        let refused = Refused {
            reason,
            lost_mid_run: outcome.lost_mid_run,
            run: walk.refusing_as(self.refusing()),
            asked_again: walk.again.asked(alias),
            setup_cut: outcome.setup_cut,
        };
        if worth_asking_again(refused) {
            walk.again.unreachable.insert(alias.clone());
        }
    }

    /// The recorded builder of the routed run `first` to ask again after a fallback for `reason` with no untried builder
    /// left: the first in score order, once the latest refusal is a full pool or the walk already asked a builder again.
    /// A later one whose run is skipped as it is built is passed over. `None` when none is to be asked; a Ctrl+C raised
    /// before a builder is built, or by the time its build returned, ends the walk.
    pub(super) fn ask_again(&self, first: &RemoteRun, reason: FallbackReason, walk: &mut Walk, console: &mut Console) -> Option<Next> {
        if reason != FallbackReason::Full && walk.again.asked.is_empty() {
            return None;
        }
        let interrupted = || self.host.interrupt.is_some_and(Interrupt::is_raised);
        if walk.again.take(&first.builder.alias) {
            return Some(if interrupted() {
                Next::Interrupted
            } else {
                Next::Builder(Box::new(first.clone()))
            });
        }
        first.later.iter().find_map(|candidate| self.ask_later(candidate, walk, console))
    }

    /// [`Run::ask_again`] of the later builder `candidate`; `None` when it is not recorded, or is skipped as it is built.
    fn ask_later(&self, candidate: &LaterCandidate, walk: &mut Walk, console: &mut Console) -> Option<Next> {
        let decision = self.would.as_ref()?;
        if !walk.again.take(&candidate.alias) {
            return None;
        }
        let interrupted = || self.host.interrupt.is_some_and(Interrupt::is_raised);
        if interrupted() {
            return Some(Next::Interrupted);
        }
        let built = self.build_candidate(decision, candidate, console);
        if interrupted() {
            return Some(Next::Interrupted);
        }
        built.map(|run| Next::Builder(Box::new(run)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_builder_asked_again_is_given_no_budget_back() {
        let mut walk = Walk::after_key(Duration::ZERO, Duration::ZERO, false);
        walk.again.asked.insert("mac-1".to_owned());
        assert!(!walk.may_give_back("mac-1"));
        assert!(walk.may_give_back("builder"));
    }

    #[test]
    fn a_builder_asked_again_has_no_time_beside_holds_to_queue_with() {
        let mut walk = Walk::after_key(Duration::ZERO, Duration::ZERO, false);
        walk.again.asked.insert("mac-1".to_owned());
        let limit = Some(Duration::from_secs(60));
        assert_eq!(walk.queue_hold_left("mac-1", limit), None);
        assert_eq!(walk.queue_hold_left("builder", limit), limit);
    }

    #[test]
    fn only_a_builder_lost_before_the_command_started_is_asked_again() {
        let recorded = Refused {
            reason: FallbackReason::Unreachable,
            lost_mid_run: false,
            run: Refusing::Plain,
            asked_again: false,
            setup_cut: false,
        };
        assert!(worth_asking_again(recorded));
        let mut returned = Walk::after_key(Duration::ZERO, Duration::ZERO, false);
        returned.returned = true;
        let broken = [
            (
                "another reason",
                Refused {
                    reason: FallbackReason::Full,
                    ..recorded
                },
            ),
            (
                "lost mid run",
                Refused {
                    lost_mid_run: true,
                    ..recorded
                },
            ),
            (
                "a commit's stage",
                Refused {
                    run: Refusing::CommitStage,
                    ..recorded
                },
            ),
            (
                "a rerouted run",
                Refused {
                    run: Refusing::Rerouted,
                    ..recorded
                },
            ),
            (
                "a run holding a builder",
                Refused {
                    run: Refusing::HoldsBuilder,
                    ..recorded
                },
            ),
            (
                "asked again before",
                Refused {
                    asked_again: true,
                    ..recorded
                },
            ),
            ("a setup call cut", Refused { setup_cut: true, ..recorded }),
            (
                "a run that went back to a held builder",
                Refused {
                    run: returned.refusing_as(Refusing::Plain),
                    ..recorded
                },
            ),
        ];
        for (case, refused) in broken {
            assert!(!worth_asking_again(refused), "{case}");
        }
    }
}
