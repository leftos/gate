//! A critical run's load windows, on the box: the blocks it says before its command starts and after it ended, and the
//! runs that say none.

use regex::Regex;
use serde_json::Value;

use super::slots::{T, claim, counted, critical, preflight_passes, root_of, timed_out_tag};
use super::{BoxCall, ReadBack, box_call, snapshot, started_line};
use crate::support::{Case, FAKE_TOOL, Outcome, UNTIL_KILLED, box_payload};

/// The start of every line of the start window.
const START: &str = "gate: load at start";
/// The start of every line of the end window.
const END: &str = "gate: load at end";
/// The seams of a window short enough that no case waits on it.
const SHORT: [&str; 2] = ["--test-box-load-window-ms", "100"];

/// A critical run's payload of `command` in `case`, its preflight passed at [`T`].
fn measured(case: &Case, command: &[&str]) -> Value {
    let root = root_of(case);
    let mut base = box_payload(case, "k", command);
    snapshot(case, &mut base, &[("a.txt", "a\n")]);
    counted(&root, 1);
    let payload = critical(&base, "c1");
    preflight_passes(case, &payload, T);
    payload
}

/// The run of `payload` at the box's second [`T`] with `extra` seams, not yet started.
fn run_of(case: &Case, payload: &Value, extra: &[&str]) -> BoxCall {
    let now = T.to_string();
    let mut args = vec!["box", "--test-box-now", &now, "--test-box-drain-readable-only", "true"];
    args.extend_from_slice(extra);
    args.push("run");
    box_call(case, &args, &super::payload(payload))
}

fn ran(case: &Case, payload: &Value, extra: &[&str]) -> Outcome {
    run_of(case, payload, extra).finish_read()
}

/// Where the first line of `text` holding `needle` starts.
fn at(text: &str, needle: &str) -> usize {
    let found = text.find(needle);
    assert!(found.is_some(), "no {needle:?} in {text}");
    found.expect("a text that was found")
}

/// Asserts `text` holds the block starting `prefix`: its headline and remainder with figures that parse, and its
/// claims line.
fn assert_block(text: &str, prefix: &str) {
    for line in [
        r" over \d+\.\d s: \d+\.\d\d of \d+ cores busy outside this gate",
        r":   unattributed \d+\.\d\d cores",
        r": other gates: none",
    ] {
        let pattern = Regex::new(&format!("{prefix}{line}")).expect("the pattern");
        assert!(pattern.is_match(text), "no {pattern} in {text}");
    }
}

#[test]
fn an_ordinary_run_says_no_load_line() {
    let case = Case::new("load_ordinary");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = ran(&case, &payload, &SHORT);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: load at"), "{outcome:?}");
}

#[test]
fn a_critical_run_says_its_load_before_the_start_marker_and_after_its_command() {
    let case = Case::new("load_critical_passed");
    let payload = measured(&case, &[FAKE_TOOL, "err", "the last words"]);

    let outcome = ran(&case, &payload, &SHORT);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_block(&outcome.stderr, START);
    assert_block(&outcome.stderr, END);
    assert!(at(&outcome.stderr, START) < at(&outcome.stderr, &started_line(&payload)), "{outcome:?}");
    assert!(at(&outcome.stderr, "the last words") < at(&outcome.stderr, END), "{outcome:?}");
    assert_eq!(claim(&root_of(&case), 64), None, "the builder is let go");
}

#[test]
fn a_critical_run_ended_at_the_hold_s_limit_says_its_kill_and_then_its_end_load() {
    let case = Case::new("load_critical_limit");
    let payload = measured(&case, &[FAKE_TOOL, "sleep", UNTIL_KILLED]);
    let mut seams = SHORT.to_vec();
    seams.extend(["--test-box-critical-limit-ms", "2000"]);

    let outcome = ran(&case, &payload, &seams);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let tag = at(&outcome.stderr, &timed_out_tag(&payload));
    assert!(
        at(&outcome.stderr, "gate: TIMED OUT ") < tag && tag < at(&outcome.stderr, END),
        "{outcome:?}"
    );
    assert_block(&outcome.stderr, END);
}

#[test]
fn a_critical_run_with_less_than_a_window_left_says_no_load_line() {
    let case = Case::new("load_critical_short_hold");
    let payload = measured(&case, &[FAKE_TOOL, "out", "ran"]);

    let outcome = ran(&case, &payload, &["--test-box-load-window-ms", "700000"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: load at"), "{outcome:?}");
}

#[test]
fn a_load_sampler_that_fails_says_so_and_leaves_the_status() {
    let case = Case::new("load_critical_sampler");
    let payload = measured(&case, &[FAKE_TOOL, "out", "ran"]);
    let mut seams = SHORT.to_vec();
    seams.extend(["--test-box-sampler-fail", "true"]);

    let outcome = ran(&case, &payload, &seams);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    for prefix in [START, END] {
        let line = format!("{prefix}: cannot read the system's CPU times: ");
        assert!(outcome.stderr.contains(&line), "{outcome:?}");
    }
}

#[test]
fn a_stop_during_a_critical_command_is_answered_and_the_run_ends() {
    let case = Case::new("load_critical_stop");
    let payload = measured(&case, &[FAKE_TOOL, "err", "started", "sleep", UNTIL_KILLED]);
    let running = run_of(&case, &payload, &SHORT).start();
    running.wait_for_stderr("started\n");

    let stopped = super::gate_box(&case, "stop", &super::payload(&payload), None);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(124), "a stop ends the run with its status: {outcome:?}");
    assert_block(&outcome.stderr, START);
    assert!(!outcome.stderr.contains(END), "a stopped run measures no end window: {outcome:?}");
    assert_eq!(claim(&root_of(&case), 64), None, "the builder is let go");
}

#[test]
fn a_critical_run_whose_client_is_gone_says_no_end_load() {
    let case = Case::new("load_critical_gone");
    let go = case.folder().join("go");
    let go_word = crate::support::shown(&go);
    let payload = measured(&case, &[FAKE_TOOL, "err", "started", "wait", &go_word, "out", "x", "sleep", "10000"]);

    let running = run_of(&case, &payload, &SHORT).start_with_closed_stdout();
    running.wait_for_stderr("started");
    super::let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(!outcome.stderr.contains(END), "{outcome:?}");
}
