//! The builders' remote pools as a routing decision reads them, where one a critical run of this PC holds has no room.

use std::collections::HashSet;
use std::path::Path;

use gate_state::v1;

use super::{PoolNow, pools_now};
use crate::console::Say;
use crate::remote::drain;
use crate::resolve::ResolvedRoot;
use crate::slots::{BuilderPool, Survey};

impl PoolNow {
    /// The pool of a builder a critical run holds: no slot free and none expected to free. Nobody counts as waiting ahead
    /// in it, as a run that waits for it alone takes no other pool's slot.
    fn held() -> PoolNow {
        PoolNow {
            free: 0,
            ahead: HashSet::new(),
            release_rate: Some(0.0),
        }
    }
}

/// What [`pools_now`] finds of the remote pools `builders` of the builders under `root`, for a routing decision: a builder a
/// critical run of this PC holds, by a live measuring marker read once here, has no room and frees no slot
/// ([`PoolNow::held`]). A marker or a folder of them that cannot be read counts as no marker, as it does for the waits
/// ([`drain::measuring_now`]), and is said once through `survey` to `say`.
pub(crate) fn decision_pools(root: &ResolvedRoot, builders: &[BuilderPool], survey: &mut Survey, say: &mut impl Say) -> Vec<PoolNow> {
    let mut pools = pools_now(root, builders, survey, say);
    for (pool, builder) in pools.iter_mut().zip(builders) {
        if is_held(&root.path, *builder, survey, say) {
            *pool = PoolNow::held();
        }
    }
    pools
}

/// Whether a critical run of this PC holds the builder of the pool `builder` under the state root `state`.
fn is_held(state: &Path, builder: BuilderPool, survey: &mut Survey, say: &mut impl Say) -> bool {
    let id = builder.id.map(|id| id.to_string());
    let measuring = drain::measuring(state, id.as_deref(), &mut |path, error| {
        survey.say_once("cannot read the measuring marker", &path.display().to_string(), error, say);
    });
    measuring.map_or_else(
        |error| {
            let folder = v1::measuring_marker_dir(state, id.as_deref());
            survey.say_once("cannot probe the measuring markers in", &folder.display().to_string(), error, say);
            false
        },
        |run| run.is_some(),
    )
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a marker the test cannot hold must fail the test loudly")]
mod tests {
    use gate_args::Slot;
    use gate_router::balance::{BuilderFigures, PassFigures, pass_order};
    use gate_state::PoolId;

    use super::super::scratch::{Scratch, request};
    use super::super::{REMOTE_LIMIT, line_wait};
    use super::{PoolNow, decision_pools};
    use crate::remote::drain::Marker;
    use crate::slots::{BuilderPool, Survey, ThisGate};

    /// The id of the first builder, the better one.
    const BETTER: &str = "1f0efc62";

    /// The pools of the better builder, of two slots, and of `host`, of one, as a decision under `scratch` reads them
    /// with nothing to say.
    fn read(scratch: &Scratch) -> Vec<PoolNow> {
        let gate = ThisGate::read(&request(Slot::Heavy)).expect("this process's start can be read");
        let better = PoolId::parse(BETTER).expect("8 lower-case hex digits are a pool id");
        let pools = [BuilderPool { slots: 2, id: Some(better) }, BuilderPool { slots: 1, id: None }];
        let mut said: Vec<String> = Vec::new();
        let read = decision_pools(&scratch.root, &pools, &mut Survey::new(&gate), &mut said);
        assert_eq!(said, Vec::<String>::new());
        read
    }

    /// Holds the builder whose id is `id`, as a critical run of this PC does.
    fn measuring(scratch: &Scratch, id: Option<&str>) -> Marker {
        Marker::measuring(scratch.path(), id, "session", ("measured", "bench")).expect("the marker can be held")
    }

    /// The order a run ranks `pools` in, the first builder the faster.
    fn ranked(pools: &[PoolNow]) -> Vec<usize> {
        let figures: Vec<PassFigures> = pools
            .iter()
            .zip([10.0, 100.0])
            .map(|(pool, seconds)| PassFigures {
                figures: BuilderFigures {
                    free_slots: pool.room(),
                    duration: Some(seconds),
                    ..PassFigures::ALIKE.figures
                },
                ..PassFigures::ALIKE
            })
            .collect();
        pass_order(&figures)
    }

    #[test]
    fn a_held_builder_has_no_free_slot_and_the_other_is_picked_until_the_hold_ends() {
        let scratch = Scratch::new("held-pools-room");
        let marker = measuring(&scratch, Some(BETTER));

        let held = read(&scratch);
        marker.end().expect("the marker can be removed");
        let free = read(&scratch);

        let room = |pools: &[PoolNow]| pools.iter().map(PoolNow::room).collect::<Vec<u32>>();
        assert_eq!((room(&held), ranked(&held)), (vec![0, 1], vec![1, 0]));
        assert_eq!((room(&free), ranked(&free)), (vec![2, 1], vec![0, 1]));
    }

    #[test]
    fn a_line_expects_no_slot_of_a_held_builder() {
        let scratch = Scratch::new("held-pools-line");
        let _better = measuring(&scratch, Some(BETTER));
        let mut one = read(&scratch);
        assert!(line_wait(&one, Some(50.0)).abs() < f64::EPSILON, "the other has room: {one:?}");

        // The other is full, its one holder expected to free its slot in 100 s.
        (one[1].free, one[1].release_rate) = (0, Some(1.0 / 100.0));
        let _host = measuring(&scratch, None);
        let all = read(&scratch);

        assert!((line_wait(&one, Some(50.0)) - 100.0).abs() < 1e-9, "the other's release alone: {one:?}");
        let most = REMOTE_LIMIT.as_secs_f64();
        assert!(
            (line_wait(&all, Some(50.0)) - most).abs() < f64::EPSILON,
            "every builder is held: {all:?}"
        );
    }
}
