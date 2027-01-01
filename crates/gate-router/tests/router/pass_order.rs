//! The order a pass of a run's wait tries its listed pools in, by the slots left for the run in each.

use gate_router::balance::{PassFigures, pass_order};

use crate::decide::figures;

/// A builder with `left` slots left for the run and a learned `duration`, holding the work folder.
fn pool(left: u32, duration: Option<f64>) -> PassFigures {
    PassFigures {
        figures: figures(left, duration),
        first: false,
        trial: false,
    }
}

/// A [`pool`] learned at `duration` that is first for the command.
fn first(left: u32, duration: f64) -> PassFigures {
    PassFigures {
        first: true,
        ..pool(left, Some(duration))
    }
}

/// A [`pool`] without a duration the decision sent the run to as a trial.
fn trial(left: u32) -> PassFigures {
    PassFigures {
        trial: true,
        ..pool(left, None)
    }
}

/// A builder nothing is known of, with `left` slots left.
fn alike(left: u32) -> PassFigures {
    let mut alike = PassFigures::ALIKE;
    alike.figures.free_slots = left;
    alike
}

/// Checks the order of each case, a name, its pools and the indexes expected.
fn assert_orders(cases: &[(&str, &[PassFigures], &[usize])]) {
    for (name, pools, order) in cases {
        assert_eq!(pass_order(pools), *order, "{name}");
    }
}

#[test]
fn a_pool_with_a_slot_left_goes_before_every_one_with_none() {
    assert_orders(&[
        ("full and faster", &[pool(0, Some(50.0)), pool(1, Some(300.0))], &[1, 0]),
        (
            "every one full, by finish",
            &[pool(0, Some(300.0)), pool(0, Some(50.0)), pool(0, Some(100.0))],
            &[1, 2, 0],
        ),
        ("no pool", &[], &[]),
    ]);
}

#[test]
fn a_first_builder_leads_only_with_a_slot_left() {
    assert_orders(&[
        ("with room", &[pool(6, Some(50.0)), first(6, 300.0)], &[1, 0]),
        ("on its last slot", &[pool(6, Some(50.0)), first(1, 300.0)], &[1, 0]),
        ("full", &[first(0, 50.0), pool(1, Some(300.0))], &[1, 0]),
        ("both full", &[pool(0, Some(50.0)), first(0, 300.0)], &[0, 1]),
    ]);
}

#[test]
fn a_builder_down_to_its_last_slots_gives_way_to_a_roomier_one_within_half_again() {
    assert_orders(&[
        ("2 left, one at half again", &[pool(2, Some(100.0)), pool(3, Some(150.0))], &[1, 0]),
        ("2 left, one past it", &[pool(2, Some(100.0)), pool(6, Some(151.0))], &[0, 1]),
        ("3 left", &[pool(3, Some(100.0)), pool(6, Some(110.0))], &[0, 1]),
        ("both on their last", &[pool(1, Some(100.0)), pool(2, Some(140.0))], &[0, 1]),
    ]);
}

#[test]
fn the_decision_s_trial_leads_while_it_has_more_than_two_slots_left_and_no_pass_makes_one() {
    assert_orders(&[
        ("3 left", &[pool(6, Some(100.0)), trial(3)], &[1, 0]),
        ("2 left", &[pool(6, Some(100.0)), trial(2)], &[0, 1]),
        ("2 left and listed first, as any builder", &[trial(2), pool(6, Some(100.0))], &[1, 0]),
        ("beside a first builder with room", &[first(6, 100.0), trial(6)], &[0, 1]),
        ("no duration and no trial", &[pool(6, Some(100.0)), pool(6, None)], &[0, 1]),
    ]);
}

#[test]
fn builders_nothing_is_known_of_keep_the_listed_order_but_for_the_last_slots() {
    assert_orders(&[
        ("each with one", &[alike(1), alike(1)], &[0, 1]),
        ("each with room", &[alike(3), alike(6), alike(1)], &[0, 1, 2]),
        ("the first full", &[alike(0), alike(1), alike(1)], &[1, 2, 0]),
        ("the first on its last", &[alike(2), alike(6)], &[1, 0]),
    ]);
}
