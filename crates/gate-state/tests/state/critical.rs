//! The critical request: its holder row, the slots it holds and the gates waiting for it.

use gate_state::{DashboardState, SHORT_RUN_P90_SECONDS, SHORT_RUN_SLOT, SlotCount, SlotKind, SlotState, Waiting, has_short_run_slot, known_short};
use serde_json::{Value, json};

use crate::support::{CRITICAL_GATE, LIGHT_GATE, Machine, START, claim, pool};

fn light_critical(state: &DashboardState) -> Vec<(u32, bool)> {
    pool(state, SlotKind::Light)
        .slots
        .iter()
        .map(|slot| (slot.index, slot.critical))
        .collect()
}

fn critical_waiting(state: &DashboardState) -> Vec<u32> {
    state.critical.waiting.iter().map(|waiting| waiting.pid).collect()
}

#[test]
fn known_short_needs_five_runs_and_a_p90_of_60_s_or_less() {
    let table: [(Value, bool, &str); 10] = [
        (
            json!({"p50": 3.2, "p90": 43.7, "n": 30, "key": "local:: | git commit"}),
            true,
            "a short history",
        ),
        (json!({"p90": 1.0, "n": 4}), false, "four runs"),
        (json!({"p90": 1.0, "n": 5}), true, "five runs"),
        (json!({"p90": SHORT_RUN_P90_SECONDS, "n": 5}), true, "a p90 of the limit"),
        (json!({"p90": 60.001, "n": 5}), false, "a p90 past the limit"),
        (json!({"p90": "1", "n": 5}), false, "a p90 that is no number"),
        (json!({"p90": 1.0, "n": "5"}), false, "a run count that is no number"),
        (json!({"n": 5}), false, "no p90"),
        (json!({"p90": 1.0}), false, "no run count"),
        (
            json!({"p90": 1.0, "n": 5, "later": {"p90": 900.0}}),
            true,
            "a key this build does not know",
        ),
    ];
    for (expected, short, why) in table {
        assert_eq!(known_short(expected.as_object()), short, "{why}: {expected}");
    }
    assert!(!known_short(None), "no history");
}

#[test]
fn the_slot_kept_for_short_runs_is_past_every_count_and_there_from_a_count_of_3() {
    assert!(
        (0..u32::from(SlotCount::MAX)).all(|index| index != SHORT_RUN_SLOT),
        "no count makes it an ordinary slot"
    );
    let counts: Vec<u32> = (1..=u32::from(SlotCount::MAX)).filter(|count| has_short_run_slot(*count)).collect();
    assert_eq!(counts, (3..=u32::from(SlotCount::MAX)).collect::<Vec<u32>>());
}

#[test]
fn idle_slot_rows_are_not_critical() {
    let machine = Machine::new("idle_slot_rows_are_not_critical");
    let state = machine.state();

    for pool in &state.pools {
        for slot in &pool.slots {
            assert!(!slot.critical, "{}", slot.name);
        }
    }
    let holder = &state.critical.holder;
    assert_eq!((holder.index, holder.name.as_str(), holder.state), (0, "gate-critical", SlotState::Free));
    assert!(!holder.critical);
    assert_eq!(holder.extra, None, "the critical row has no extra key");
    assert_eq!(state.critical.waiting, Vec::<Waiting>::new());
}

#[test]
fn critical_claim_marks_its_slot() {
    let mut machine = Machine::new("critical_claim_marks_its_slot");
    let critical = claim(700, None, "C:\\work");
    machine.write_claim("gate-critical.json", &critical.to_string());
    machine.add_process(700, 1, "pwsh.exe", Some(CRITICAL_GATE), Some(START));
    machine.write_claim("gate-light-slot-0.json", &claim(600, None, "C:\\work").to_string());
    machine.add_process(600, 1, "pwsh.exe", Some(LIGHT_GATE), Some(START));
    machine.hold_light_slots(1);
    let state = machine.state();

    assert_eq!(state.critical.holder.state, SlotState::Busy);
    assert_eq!(state.critical.holder.claim, Some(critical));
    assert!(!state.critical.holder.critical);
    let expected: Vec<(u32, bool)> = (0..7).map(|index| (index, index > 0)).collect();
    assert_eq!(
        light_critical(&state),
        expected,
        "the held slots are the critical gate's; the busy one is not"
    );
    assert!(
        pool(&state, SlotKind::Heavy).slots.iter().all(|slot| !slot.critical),
        "free slots are not critical"
    );
}

#[test]
fn open_critical_mutex_marks_held_slots() {
    let mut machine = Machine::new("open_critical_mutex_marks_held_slots");
    machine.open.insert("gate-critical".to_owned());
    machine.hold_light_slots(5);
    let state = machine.state();

    assert_eq!(state.critical.holder.state, SlotState::Held);
    let expected: Vec<(u32, bool)> = (0..7).map(|index| (index, index >= 5)).collect();
    assert_eq!(light_critical(&state), expected);
}

#[test]
fn held_slots_are_not_critical_without_critical_holder() {
    let mut machine = Machine::new("held_slots_are_not_critical_without_critical_holder");
    machine.hold_light_slots(0);
    let state = machine.state();

    assert_eq!(state.critical.holder.state, SlotState::Free);
    assert!(light_critical(&state).iter().all(|(_, critical)| !critical));
}

#[test]
fn critical_waiting_lists_critical_gates_when_pools_free() {
    let mut machine = Machine::new("critical_waiting_lists_critical_gates_when_pools_free");
    machine.add_process(701, 1, "pwsh.exe", Some(CRITICAL_GATE), Some(START));
    machine.cwds.insert(701, "C:\\work".to_owned());
    machine.add_process(300, 1, "pwsh.exe", Some(LIGHT_GATE), Some(START));
    let state = machine.state();

    assert_eq!(critical_waiting(&state), [701]);
    let waiting = state.critical.waiting.first().expect("one critical gate waits");
    assert_eq!(waiting.cwd.as_deref(), Some("C:\\work"));
    assert_eq!(waiting.command_line, CRITICAL_GATE);
    assert!(pool(&state, SlotKind::Light).waiting.is_empty(), "nothing bars the light pool");
}

#[test]
fn critical_holder_is_not_waiting() {
    let mut machine = Machine::new("critical_holder_is_not_waiting");
    machine.write_claim("gate-critical.json", &claim(700, None, "C:\\work").to_string());
    machine.add_process(700, 1, "pwsh.exe", Some(CRITICAL_GATE), Some(START));
    machine.add_process(701, 1, "pwsh.exe", Some(CRITICAL_GATE), Some(START));
    let state = machine.state();

    assert_eq!(state.critical.holder.state, SlotState::Busy);
    assert_eq!(critical_waiting(&state), [701]);
}
