//! A gate started inside a box run: the ceiling file it reads, the slot it does not take, and what it refuses.

use std::path::Path;

use serde_json::{Value, json};

use super::calls::{ReadBack, box_call, payload};
use super::fixtures::{field, run_box, run_box_with_seams, snapshot};
use super::stubs::{IN_BOX_LINE, assert_took_no_slot, box_run_of, box_run_of_a_gate, handed, inner_gate, owned};
use crate::support::{Case, FAKE_TOOL, GATE, UNTIL_KILLED, box_payload, log_texts, shown};

/// The variable naming the file a command reads its ceiling from.
const CEILING_FILE: &str = "GATE_CEILING_FILE";

/// The ceiling reading file of the work folder of `payload`: `{work}.ceiling`.
fn ceiling_record_of(payload: &Value) -> String {
    format!("{}.ceiling", field(payload, "Work"))
}

#[test]
fn box_run_tells_its_command_its_ceiling_file() {
    let case = Case::new("box_run_ceiling_file");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env", CEILING_FILE, "env-file", CEILING_FILE]);
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let mut lines = outcome.stdout.lines();
    assert_eq!(lines.next(), Some(ceiling_record_of(&payload).as_str()), "{outcome:?}");
    let reading: Value = serde_json::from_str(lines.next().expect("the command printed the file")).expect("the reading is JSON");
    assert_eq!(reading["v"], 1, "{reading}");
    assert_eq!(reading["ceiling_s"], 600, "the payload's Timeout: {reading}");
    assert!(reading["adjusted_s"].as_f64().is_some_and(|seconds| seconds >= 0.0), "{reading}");
}

#[test]
fn box_run_removes_its_ceiling_file_when_the_command_ends() {
    let case = Case::new("box_run_ceiling_file_removed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file", CEILING_FILE]);
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.starts_with(r#"{"v":1,"#),
        "the file was there while the command ran: {outcome:?}"
    );
    assert!(!Path::new(&ceiling_record_of(&payload)).exists(), "the reading is removed: {outcome:?}");
}

#[test]
fn box_run_without_a_timeout_gives_its_command_no_ceiling_file() {
    let case = Case::new("box_run_ceiling_file_none");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file", CEILING_FILE]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "env-file: GATE_CEILING_FILE unset\n", "{outcome:?}");
}

#[test]
fn box_run_whose_first_sample_fails_writes_null_adjusted_seconds_at_once() {
    let case = Case::new("box_run_ceiling_file_null");
    // The command starts before the box's first read, so it reads until the null is there; no periodic sample comes
    // within the case, so only the failed first read can write it.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file-null", CEILING_FILE]);
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "600000", "--test-box-sampler-fail", "true"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let reading: Value = serde_json::from_str(outcome.stdout.trim_end()).expect("the reading is JSON");
    assert_eq!(reading["adjusted_s"], Value::Null, "{reading}");
    assert_eq!(reading["ceiling_s"], 600, "{reading}");
}

#[test]
fn box_run_does_not_hand_on_an_inherited_ceiling_file() {
    let case = Case::new("box_run_ceiling_file_inherited");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file", CEILING_FILE]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let mut call = box_call(&case, &["box", "run"], &self::payload(&payload));
    call.command.env(CEILING_FILE, shown(&case.folder().join("parent.ceiling.json")));

    let outcome = call.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "env-file: GATE_CEILING_FILE unset\n", "{outcome:?}");
}

#[test]
fn a_gate_started_inside_a_box_run_keeps_its_ceiling_and_takes_no_slot() {
    let case = Case::new("box_inner_gate_ceiling");

    let outcome = box_run_of_a_gate(&case, "1", &[FAKE_TOOL, "sleep", UNTIL_KILLED]);

    assert_eq!(outcome.code, Some(124), "the inner gate's ceiling killed its command: {outcome:?}");
    let stderr: Vec<&str> = outcome.stderr.lines().collect();
    assert!(stderr.contains(&IN_BOX_LINE), "{outcome:?}");
    assert!(
        stderr
            .iter()
            .any(|line| line.starts_with("gate: TIMED OUT after ") || line.starts_with("gate: BACKSTOP: ")),
        "the inner gate's own ceiling kill line: {outcome:?}"
    );
    assert!(
        !stderr.iter().any(|line| line.starts_with("gate: not routed")),
        "the inner gate stays here silently: {outcome:?}"
    );
    assert_took_no_slot(&case, "inner");
}

/// A gate pinned with `--builder` inside a box run is refused as one under a covering parent's slot is: exit 2, said
/// before it readies its log, journals or runs anything.
#[test]
fn a_pinned_gate_inside_a_box_run_is_refused() {
    let case = Case::new("box_inner_gate_pinned");
    let mut words = inner_gate(&case, "inner", "heavy", "120", &owned(&[FAKE_TOOL, "out", "inner ran"]));
    let command = words.iter().position(|word| word == "--").expect("the words have a command");
    words.splice(command..command, ["--builder", "mac-1"].map(str::to_owned));

    let outcome = box_run_of(&case, &words);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    let said = format!("{}{}", outcome.stdout, outcome.stderr);
    assert!(
        said.lines()
            .any(|line| line == "gate: --builder mac-1 cannot route this run: a parent gate's slot covers this gate"),
        "{outcome:?}"
    );
    assert!(!said.contains("inner ran"), "the command never ran: {outcome:?}");
    assert!(!case.folder().join("inner.log").exists(), "the inner gate readied no log");
    assert!(
        !case.folder().join("inner-state").join("events.jsonl").exists(),
        "the inner gate journals nothing"
    );
}

#[test]
fn a_gate_started_inside_a_box_run_passes_its_command_s_status() {
    let case = Case::new("box_inner_gate_passes");

    let outcome = box_run_of_a_gate(&case, "120", &[FAKE_TOOL, "out", "inner ran"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let stderr: Vec<&str> = outcome.stderr.lines().collect();
    assert!(stderr.contains(&IN_BOX_LINE), "{outcome:?}");
    // The box forwards the inner gate's console with the command's output, so the verdict line comes on its stdout.
    assert!(
        outcome.stdout.lines().any(|line| line.starts_with("gate: passed in ")),
        "the inner gate's own verdict: {outcome:?}"
    );
    let log = log_texts(&case.folder().join("inner.log"));
    assert!(log.contains("inner ran"), "{log}");
    assert_took_no_slot(&case, "inner");
}

#[test]
fn a_gate_started_inside_a_box_run_hands_its_command_the_box_names_and_no_marker() {
    let case = Case::new("box_inner_gate_env");
    let command = [FAKE_TOOL, "env", "GATE_SLOT_HELD", "env", "GATE_BOX_JOB", "env", "GATE_BOX_EXE"];
    let words = inner_gate(&case, "inner", "heavy", "120", &owned(&command));
    let words_text: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut payload = box_payload(&case, "k", &words_text);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = log_texts(&case.folder().join("inner.log"));
    // The inner gate's own note, said before its command starts, comes first in the log: the command's lines follow.
    let said: Vec<&str> = log.lines().filter(|line| !line.starts_with("gate: ")).take(3).collect();
    assert_eq!(
        said,
        ["fake-tool: GATE_SLOT_HELD is not set", handed(field(&payload, "Job")).as_str(), GATE],
        "no marker, and the box's names unchanged: {log}"
    );
}

#[test]
fn a_gate_two_levels_inside_a_box_run_takes_no_slot_either() {
    let case = Case::new("box_inner_gate_deep");
    let deep = inner_gate(&case, "deep", "heavy", "120", &owned(&[FAKE_TOOL, "out", "deep ran"]));

    let outcome = box_run_of(&case, &inner_gate(&case, "inner", "heavy", "120", &deep));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let inner_log = log_texts(&case.folder().join("inner.log"));
    assert!(
        inner_log.contains(IN_BOX_LINE),
        "the deeper gate said it runs inside the box run: {inner_log}"
    );
    assert!(!inner_log.contains("GATE_BOX_JOB"), "the deeper gate trusted the box job: {inner_log}");
    assert_took_no_slot(&case, "inner");
    assert_took_no_slot(&case, "deep");
}

#[test]
fn a_critical_gate_started_inside_a_box_run_takes_no_slot() {
    let case = Case::new("box_inner_gate_critical");

    let outcome = box_run_of(&case, &inner_gate(&case, "inner", "critical", "120", &owned(&[FAKE_TOOL, "exit", "0"])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == IN_BOX_LINE), "{outcome:?}");
    assert!(!outcome.stderr.contains("holds the machine"), "no machine taken: {outcome:?}");
    assert_took_no_slot(&case, "inner");
}

#[test]
fn an_alone_critical_gate_started_inside_a_box_run_is_a_usage_error() {
    let case = Case::new("box_inner_gate_alone");
    let mut words = inner_gate(&case, "inner", "critical", "120", &owned(&[FAKE_TOOL, "exit", "0"]));
    let at = words.iter().position(|word| word == "--").expect("the words have a command");
    words.insert(at, "--alone".to_owned());

    let outcome = box_run_of(&case, &words);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: --alone cannot hold the machine alone from inside a gate's command"),
        "{outcome:?}"
    );
    assert!(
        !outcome.stderr.lines().any(|line| line == IN_BOX_LINE),
        "refused before its nesting is said: {outcome:?}"
    );
    assert!(
        !case.folder().join("inner-state").join("events.jsonl").exists(),
        "the refused gate journals nothing"
    );
}
