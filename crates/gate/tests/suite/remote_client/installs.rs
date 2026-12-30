//! Installs of one worktree's outputs: two that would overlap, and one killed during its moves.

use std::fs;

use serde_json::Value;

use crate::remote_client::{
    NO_BUILD_RELEASE_TEST, PATIENT, Tuned, base_key, client_gate_tuned, data_glob_case, park_reached, worktree_waiting, wrapped_dotnet,
};
use crate::support::{Go, assert_in_order, calls, finish, shown, ssh_steps, start};

/// Two runs whose `--no-build` was dropped, in two work folders of one worktree, each bring two data files back. Both are
/// past their snapshots before either installs, so the one line of a wait for the worktree is the second's install's.
#[test]
fn two_installs_of_one_worktree_never_overlap() {
    let case = data_glob_case("client-installs-apart");
    let (first_go, second_go) = (Go(case.folder().join("ssh").join("go-1")), Go(case.folder().join("ssh").join("go-2")));
    let park = Go(case.folder().join("ssh").join("park"));
    let parked = format!("install-moved:{}", shown(park.path()));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(first_go.path())), "ok"]);
    let second_steps = ssh_steps(&case, "second", &["ok", &format!("hold {}", shown(second_go.path())), "ok"]);
    let first_tuned = Tuned {
        extra: &[&PATIENT[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let second_tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let first_words = ["write", r".tmp\a1.jsonl", "a1", "write", r".tmp\a2.jsonl", "a2"];
    let second_words = ["write", r".tmp\b1.jsonl", "b1", "write", r".tmp\b2.jsonl", "b2"];
    let first_command = wrapped_dotnet(&first_words, &NO_BUILD_RELEASE_TEST);
    let second_command = wrapped_dotnet(&second_words, &NO_BUILD_RELEASE_TEST);

    let first = start(client_gate_tuned(&case, "first.log", &first_steps, &first_tuned, &first_command));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second = start(client_gate_tuned(&case, "second.log", &second_steps, &second_tuned, &second_command));
    second.wait_until("the second run's run call", || calls(&second_steps).len() == 2);
    fs::write(first_go.path(), "").expect("the go file can be made");
    first.wait_until("the first install's first move", || park_reached(&park).exists());
    fs::write(second_go.path(), "").expect("the go file can be made");
    second.wait_for_stderr(&worktree_waiting(&case));
    fs::write(park.path(), "").expect("the go file can be made");
    let (first, second) = (first.finish(), second.finish());

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?}\n{second:?}");
    assert_in_order(&second.stderr, &["gate: installing outputs", &worktree_waiting(&case)]);
    let record = gate_state::v1::outputs_installed_path(&case.root(), &base_key(&case));
    let text = fs::read_to_string(&record).expect("the installed record is there");
    let record: Value = serde_json::from_str(&text).expect("the installed record is JSON");
    let paths: Vec<&String> = record["files"].as_object().expect("the record holds files").keys().collect();
    assert_eq!(paths, [".tmp/a1.jsonl", ".tmp/a2.jsonl", ".tmp/b1.jsonl", ".tmp/b2.jsonl"], "{text}");
}

/// A run killed after its install moved one of two files leaves the installed record naming both as being moved, so no
/// moved file is left undescribed; a later run installs whole and leaves no such key.
#[test]
fn a_killed_install_s_moved_files_are_named_in_the_installed_record() {
    let case = data_glob_case("client-install-killed");
    let park = Go(case.folder().join("ssh").join("park"));
    let parked = format!("install-moved:{}", shown(park.path()));
    let words = ["write", r".tmp\a1.jsonl", "a1", "write", r".tmp\a2.jsonl", "a2"];
    let command = wrapped_dotnet(&words, &NO_BUILD_RELEASE_TEST);
    let first_steps = ssh_steps(&case, "first", &["ok"; 4]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let record = gate_state::v1::outputs_installed_path(&case.root(), &base_key(&case));
    let read = || -> Value {
        let text = fs::read_to_string(&record).expect("the installed record is there");
        serde_json::from_str(&text).expect("the installed record is JSON")
    };
    let keys = |value: &Value| -> Vec<String> { value.as_object().map_or_default(|map| map.keys().cloned().collect()) };
    let both = [".tmp/a1.jsonl", ".tmp/a2.jsonl"];

    let first = start(client_gate_tuned(&case, "first.log", &first_steps, &tuned, &command));
    first.wait_until("the install's first move", || park_reached(&park).exists());
    let killed = first.kill();

    let value = read();
    assert_eq!(keys(&value["moving"]), both, "{value}\n{killed:?}");

    let second_steps = ssh_steps(&case, "second", &["ok"; 4]);
    let second_tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let second = finish(client_gate_tuned(&case, "second.log", &second_steps, &second_tuned, &command));

    assert_eq!(second.code, Some(0), "{second:?}");
    let value = read();
    assert_eq!(keys(&value["files"]), both, "{value}\n{second:?}");
    assert!(value.get("moving").is_none(), "{value}");
}
