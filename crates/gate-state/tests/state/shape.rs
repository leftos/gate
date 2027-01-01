//! The serialised state's shape: the keys `GET /api/gate/slots` serves, in their order, at every level.

use gate_state::{Behind, BuilderHold, HeldBackRun, SlotKind, v1};
use serde_json::{Value, json};

use crate::support::{CRITICAL_GATE, HEAVY_GATE, LIGHT_GATE, Machine, NOW, START, claim, keys, ms, remote_claim, remote_ticket, ticket, ticks};

/// A `remote.json` with two `builders` entries, the macOS `mac-1` whose pool id is `1f0efc62` and the Windows `win-a`.
const BUILDERS_REMOTE: &str = include_str!("fixtures/remote-builders.json");

const TOP: [&str; 9] = [
    "now",
    "machine",
    "processors",
    "critical",
    "queue",
    "pools",
    "remote",
    "builders",
    "covered",
];
const COVERED: [&str; 6] = ["pid", "start", "parentPid", "command", "cwd", "since"];
const POOL: [&str; 7] = ["kind", "count", "default", "set", "problem", "slots", "waiting"];
const REMOTE: [&str; 6] = ["count", "problem", "slots", "hold", "heldBack", "boxSlots"];
/// A `builders` entry's pool: its id, alias, ssh destination, os, size, problem, routed flag and slots, then its hold,
/// the runs held back and the builder's own slots.
const BUILDER: [&str; 11] = [
    "id", "name", "host", "os", "count", "problem", "routed", "slots", "hold", "heldBack", "boxSlots",
];
/// A remote ticket's keys: a ticket's, with `remote` after `holds`.
const QUEUE_REMOTE: [&str; 8] = ["kind", "holds", "remote", "pid", "arrived", "ageSeconds", "cwd", "commandLine"];
const SLOT: [&str; 9] = ["index", "name", "state", "claim", "stale", "processes", "lastLine", "critical", "extra"];
const CRITICAL: [&str; 2] = ["holder", "waiting"];
const HOLDER: [&str; 8] = ["index", "name", "state", "claim", "stale", "processes", "lastLine", "critical"];
const QUEUE: [&str; 7] = ["kind", "holds", "pid", "arrived", "ageSeconds", "cwd", "commandLine"];
const WAITING: [&str; 4] = ["pid", "since", "cwd", "commandLine"];
const CLAIM: [&str; 9] = [
    "kind",
    "index",
    "pid",
    "processStart",
    "started",
    "cwd",
    "command",
    "log",
    "timeoutSeconds",
];

fn array(value: &Value, key: &str) -> Vec<Value> {
    value.get(key).and_then(Value::as_array).expect("the key holds an array").clone()
}

fn assert_shape(value: &Value) {
    assert_eq!(keys(value), TOP);
    let critical = value.get("critical").expect("the state has a critical row");
    assert_eq!(keys(critical), CRITICAL);
    assert_eq!(keys(critical.get("holder").expect("the critical row has a holder")), HOLDER);
    for waiting in array(critical, "waiting") {
        assert_eq!(keys(&waiting), WAITING);
    }
    for ticket in array(value, "queue") {
        let expected: &[&str] = if ticket.get("remote").is_some() { &QUEUE_REMOTE } else { &QUEUE };
        assert_eq!(keys(&ticket), expected);
    }
    for pool in array(value, "pools") {
        assert_eq!(keys(&pool), POOL);
        assert_rows(&pool);
    }
    let remote = value.get("remote").expect("the state has a remote key");
    if !remote.is_null() {
        assert_eq!(keys(remote), REMOTE);
        for slot in array(remote, "slots") {
            assert_eq!(keys(&slot), SLOT);
        }
    }
    for builder in array(value, "builders") {
        assert_eq!(keys(&builder), BUILDER);
        for slot in array(&builder, "slots") {
            assert_eq!(keys(&slot), SLOT);
        }
    }
    for covered in array(value, "covered") {
        assert_eq!(keys(&covered), COVERED);
    }
}

/// The keys of a pool's slots and waiting gates.
fn assert_rows(pool: &Value) {
    for slot in array(pool, "slots") {
        assert_eq!(keys(&slot), SLOT);
    }
    for waiting in array(pool, "waiting") {
        assert_eq!(keys(&waiting), WAITING);
    }
}

#[test]
fn remote_pool_and_ticket_keys_follow_dashboard_order() {
    let mut machine = Machine::new("remote_pool_and_ticket_keys_follow_dashboard_order");
    machine.write_remote(r#"{"slots": 2}"#);
    machine.write_claim("gate-remote-slot-0.json", &remote_claim(800, 0).to_string());
    machine.add_process(800, 1, "pwsh.exe", Some(HEAVY_GATE), Some(START));
    machine.add_process(801, 1, "pwsh.exe", Some(HEAVY_GATE), Some(START));
    machine.add_process(802, 1, "pwsh.exe", Some(LIGHT_GATE), Some(START));
    machine.write_ticket("waiting", "801.json", &remote_ticket(801, ticks(NOW)).to_string());
    machine.write_ticket("waiting", "802.json", &ticket("light", 802, ticks(NOW), false).to_string());
    let state = serde_json::to_value(machine.state()).expect("the state serialises");

    assert_shape(&state);
    let remote = state.get("remote").expect("the state has a remote pool");

    let slots = array(remote, "slots");
    let busy = slots.first().expect("remote slot 0 is listed");
    let mut claim_keys = CLAIM.to_vec();
    claim_keys.extend(["remote", "host", "key"]);
    assert_eq!(keys(busy.get("claim").expect("a busy slot has its claim")), claim_keys);
    assert_eq!(array(&state, "queue").len(), 2);
}

#[test]
fn builder_pool_keys_follow_their_order() {
    let mut machine = Machine::new("builder_pool_keys_follow_their_order");
    machine.write_remote(BUILDERS_REMOTE);
    machine.write_claim("gate-remote-1f0efc62-slot-0.json", &remote_claim(800, 0).to_string());
    machine.add_process(800, 1, "pwsh.exe", Some(HEAVY_GATE), Some(START));
    let state = serde_json::to_value(machine.state()).expect("the state serialises");

    assert_shape(&state);
    let builders = array(&state, "builders");
    assert_eq!(builders.len(), 2, "the file's two builders entries");
    let mac = builders.first().expect("mac-1's pool is first");
    assert_eq!(keys(mac), BUILDER);
    let busy = array(mac, "slots").into_iter().next().expect("mac-1's slot 0 is listed");
    let mut claim_keys = CLAIM.to_vec();
    claim_keys.extend(["remote", "host", "key"]);
    assert_eq!(keys(busy.get("claim").expect("a busy slot has its claim")), claim_keys);
}

#[test]
fn serialised_key_order_matches_script() {
    let mut machine = Machine::new("serialised_key_order_matches_script");
    let idle = serde_json::to_value(machine.state()).expect("the idle state serialises");
    assert_shape(&idle);
    let kinds: Vec<Value> = array(&idle, "pools").iter().filter_map(|pool| pool.get("kind").cloned()).collect();
    assert_eq!(kinds, ["heavy", "light"]);

    machine.write_claim("gate-light-slot-0.json", &claim(600, None, "C:\\work").to_string());
    machine.add_process(600, 1, "pwsh.exe", Some(LIGHT_GATE), Some(START));
    machine.hold_light_slots(1);
    machine.add_process(601, 1, "pwsh.exe", Some(LIGHT_GATE), Some(START));
    let busy = serde_json::to_value(machine.state()).expect("the busy state serialises");
    assert_shape(&busy);

    let light = array(&busy, "pools")
        .into_iter()
        .find(|pool| pool.get("kind").and_then(Value::as_str) == Some(SlotKind::Light.as_str()));
    let light = light.expect("the light pool is listed");
    assert_eq!(array(&light, "waiting").len(), 1);
    let slots = array(&light, "slots");
    let first = slots.first().expect("light slot 0 is listed");
    assert_eq!(first.get("state").and_then(Value::as_str), Some("busy"));
    assert_eq!(keys(first.get("claim").expect("a busy slot has its claim")), CLAIM);
    let second = slots.get(1).expect("light slot 1 is listed");
    assert_eq!(second.get("state").and_then(Value::as_str), Some("held"));
}

#[test]
fn state_keys_follow_dashboard_order() {
    let machine = Machine::new("state_keys_follow_dashboard_order");
    let idle = serde_json::to_value(machine.state()).expect("the idle state serialises");
    assert_eq!(keys(&idle), TOP);
}

#[test]
fn covered_keys_follow_dashboard_order() {
    let mut machine = Machine::v1("covered_keys_follow_dashboard_order");
    machine.add_process(54000, 1, "gate.exe", None, Some(START));
    let marker = v1::CoveredMarker {
        pid: 54000,
        process_start: ms(START),
        parent_pid: 52000,
        command: "cargo fmt --check".to_owned(),
        cwd: r"C:\work\repo".to_owned(),
        since: ms(NOW),
        kind: None,
    };
    v1::write_covered(&v1::covered_path(&machine.v1_root(), 54000, ms(START)), &marker).expect("the marker can be written");
    let state = serde_json::to_value(machine.state()).expect("the state serialises");

    assert_shape(&state);
    assert_eq!(array(&state, "covered").len(), 1);
}

#[test]
fn critical_and_queue_keys_follow_dashboard_order() {
    let mut machine = Machine::new("critical_and_queue_keys_follow_dashboard_order");
    machine.write_claim("gate-critical.json", &claim(700, None, "C:\\work").to_string());
    machine.add_process(700, 1, "pwsh.exe", Some(CRITICAL_GATE), Some(START));
    machine.add_process(701, 1, "pwsh.exe", Some(CRITICAL_GATE), Some(START));
    machine.write_ticket("waiting", "701.json", &ticket("critical", 701, ticks(NOW), false).to_string());
    let state = serde_json::to_value(machine.state()).expect("the state serialises");

    assert_shape(&state);
    let critical = state.get("critical").expect("the state has a critical row");
    assert_eq!(array(critical, "waiting").len(), 1);
    assert_eq!(array(&state, "queue").len(), 1);
}

#[test]
fn a_pool_without_a_hold_still_has_its_three_keys() {
    let machine = Machine::v1("a_pool_without_a_hold_still_has_its_three_keys");
    machine.write_remote(BUILDERS_REMOTE);
    let state = serde_json::to_value(machine.state()).expect("the state serialises");

    assert_shape(&state);
    let mut pools = array(&state, "builders");
    pools.push(state.get("remote").expect("the state has a remote key").clone());
    for pool in pools {
        let said = ["hold", "heldBack", "boxSlots"].map(|key| pool.get(key).cloned());
        assert_eq!(said, [Some(Value::Null), Some(json!([])), Some(Value::Null)]);
    }
}

#[test]
fn hold_and_held_back_keys_follow_their_order() {
    let hold = BuilderHold {
        pid: 500,
        since: None,
        repo: None,
        command: None,
        admitted: None,
        still_going: None,
    };
    let hold = serde_json::to_value(hold).expect("a hold serialises");
    assert_eq!(keys(&hold), ["pid", "since", "repo", "command", "admitted", "stillGoing"]);
    for (behind, text) in [(Behind::Hold, "hold"), (Behind::Drain, "drain")] {
        let run = HeldBackRun {
            pid: 501,
            behind,
            since: None,
            cwd: None,
            command_line: None,
        };
        let run = serde_json::to_value(run).expect("a held back run serialises");
        assert_eq!(keys(&run), ["pid", "behind", "since", "cwd", "commandLine"]);
        assert_eq!(run.get("behind").and_then(Value::as_str), Some(text));
    }
}
