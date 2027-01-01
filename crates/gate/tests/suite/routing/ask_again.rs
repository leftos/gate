//! A builder that was unreachable earlier in a run is asked once more once the run's other builders are spent.

use std::fs;

use serde_json::{Value, json};

use crate::critical_builder::measuring;
use crate::remote_client::{Tuned, client_case, client_gate_tuned, fallbacks};
use crate::routing::{
    HOST, MAC, SECOND_MAC, SLOT_FIRST, held_builder_slot, let_go, os_case, own, routed_words, several_pool_holder, stub, two_builder_case,
};
use crate::support::{Case, Outcome, assert_in_order, shown, ssh_steps, start, write_remote_json};

/// Runs `tool.exe out ran here` of `case` through the scripted client's `steps`, `extra` before the command; the
/// gate's pid and outcome.
fn scripted_run(case: &Case, steps: &[&str], extra: &[&str]) -> (u32, Outcome) {
    let steps = shown(&stub(case, steps));
    let running = case.start(&routed_words("out.log", &steps, extra, &[r".\tool.exe", "out", "ran here"]));
    let pid = running.id();
    (pid, running.finish())
}

/// The `host` of the last journal line of the event `event`.
fn last_host<'a>(events: &'a [Value], event: &str) -> Option<&'a str> {
    events.iter().rfind(|line| line["event"] == event).and_then(|line| line["host"].as_str())
}

#[test]
fn a_run_that_waited_out_a_full_builder_asks_the_unreachable_one_again_and_runs_there() {
    let case = client_case("routing-ask-again-full");
    let repo = gate_router::repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: [] },
        "builders": [{ "host": SLOT_FIRST, "os": "windows", "repos": { &repo: ["*tool*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    let (first, next) = (case.folder().join("builder").join("a"), case.folder().join("builder").join("b"));
    fs::create_dir_all(&first).expect("the first builder's folder can be made");
    let hold = held_builder_slot(&case, &next);
    let mut answers = vec!["on builder-a", "drop", "ok", "ok", "ok", "ok", "ok", "ok"];
    answers.push("on builder");
    answers.extend(["ok"; 20]);
    let steps = ssh_steps(&case, "ssh", &answers);
    let folders = format!("{SLOT_FIRST}={}|{HOST}={}", shown(&first), shown(&next));
    let words = ["--test-drain-poll-ms", "20", "--test-remote-wait-ms", "200"];
    let tuned = Tuned {
        extra: &words,
        folders: Some(&folders),
        ..Tuned::default()
    };
    let running = start(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));
    let pid = running.id();
    let outcome = running.finish();
    hold.kill();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(
        &outcome.stderr,
        &[
            &format!("gate: remote {SLOT_FIRST} unreachable; trying {HOST}"),
            &format!("gate: remote {HOST} full; trying {SLOT_FIRST} again"),
        ],
    );
    assert!(!outcome.stderr.contains("running here"), "nothing ran here: {outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    let own = own(&case, pid);
    assert_eq!(fallbacks(&own), ["unreachable", "full"], "{own:#?}");
    assert_eq!(last_host(&own, "take"), Some(SLOT_FIRST), "{own:#?}");
    assert_eq!(last_host(&own, "release"), Some(SLOT_FIRST), "{own:#?}");
}

#[test]
fn a_builder_unreachable_again_is_not_asked_a_third_time_and_the_command_runs_here() {
    let case = two_builder_case("routing-ask-again-once");
    let go = case.folder().join("go");
    let holder = several_pool_holder(&case, "holder.log", r".\tool.exe", &["--builder", HOST], &go);
    let (pid, outcome) = scripted_run(&case, &["on mac-1", "refuse unreachable"], &["--test-remote-wait-ms", "400"]);
    let_go(&go);
    assert_eq!(holder.finish().code, Some(0));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(
        &outcome.stderr,
        &[
            &format!("gate: remote {MAC} unreachable; trying {HOST}"),
            &format!("gate: remote {HOST} full; trying {MAC} again"),
            &format!("gate: remote {MAC} unreachable; running here"),
        ],
    );
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    let own = own(&case, pid);
    assert_eq!(fallbacks(&own), ["unreachable", "full", "unreachable"], "{own:#?}");
    let local = own.iter().rfind(|line| line["event"] == "take").expect("the local take");
    let waited = local["waitedSeconds"].as_f64().expect("the local take says how long the run waited");
    assert!(
        waited >= 0.35,
        "the local take counts the wait from the run's queue line: {waited} s {own:#?}"
    );
}

#[test]
fn a_builder_asked_again_that_a_measuring_run_holds_is_not_waited_for() {
    let case = two_builder_case("routing-ask-again-held");
    let go = case.folder().join("go");
    let wait = format!("wait {}", shown(&go));
    let steps = shown(&stub(&case, &["on mac-1", "refuse unreachable", "on builder", &wait, "refuse full"]));
    let words = ["--test-remote-wait-ms", "1", "--test-hold-wait-ms", "200"];
    let running = case.start(&routed_words("out.log", &steps, &words, &[r".\tool.exe", "out", "ran here"]));
    let pid = running.id();
    running.wait_for_journal_event("fallback");
    let marker = measuring(&case, MAC);
    let_go(&go);
    let outcome = running.finish();
    drop(marker);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("not run"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    let own = own(&case, pid);
    assert_eq!(fallbacks(&own), ["unreachable", "full", "critical"], "{own:#?}");
}

#[test]
fn two_unreachable_builders_run_here_at_once() {
    let case = two_builder_case("routing-ask-again-both-down");
    let steps = ["on mac-1", "refuse unreachable", "on builder", "refuse unreachable"];
    let (pid, outcome) = scripted_run(&case, &steps, &[]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains(" again"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    let own = own(&case, pid);
    assert_eq!(fallbacks(&own), ["unreachable", "unreachable"], "{own:#?}");
}

#[test]
fn a_builder_lost_after_the_command_started_is_not_asked_again() {
    let case = two_builder_case("routing-ask-again-lost");
    let steps = ["on mac-1", "lost-after-start", "refuse unreachable", "on builder", "refuse full"];
    let (pid, outcome) = scripted_run(&case, &steps, &["--test-remote-wait-ms", "1"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains(" again"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    let own = own(&case, pid);
    assert_eq!(fallbacks(&own), ["unreachable", "full"], "{own:#?}");
}

#[test]
fn every_unreachable_builder_is_asked_again_once_in_score_order() {
    let case = os_case("routing-ask-again-order");
    let steps = [
        "on mac-1",
        "refuse unreachable",
        "on mac-2",
        "refuse unreachable",
        "on builder",
        "refuse full",
    ];
    let (_, outcome) = scripted_run(&case, &steps, &["--test-remote-wait-ms", "1"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(
        &outcome.stderr,
        &[
            &format!("gate: remote {HOST} full; trying {MAC} again"),
            &format!("gate: remote {MAC} unreachable; trying {SECOND_MAC} again"),
            &format!("gate: remote {SECOND_MAC} unreachable; running here"),
        ],
    );
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
}
