//! Waiting for a work folder another run holds, and a Ctrl+C during that wait.

use std::path::{Path, PathBuf};
use std::process::Command;

use gate_state::KernelObject;
use regex::Regex;
use std::fs;

use super::client::{BUSY_LINE, Tuned, client_case_of, client_gate, client_gate_tuned, fallbacks, finish_with_pid, key_of, own};
use super::faults::CONTROL_C_EXIT;
use super::outputs_fixtures::assert_expected;
use super::runs::{HOLDER_QUEUED, KEY_INTERRUPTED, KEY_WAITING, KEY_WAITING_UNCLAIMED, KEY_WAITING_WARM_UP, base_key, held_warm_up, logged_lines};
use crate::durations::seed_warm;
use crate::support::{Case, Go, Running, assert_in_order, calls, events, finish, hold_folder_mutex, shown, ssh_steps, start};

#[test]
fn a_second_routed_run_of_one_worktree_falls_back_busy_past_the_bound() {
    // One slot, which the first run holds: the second waits for the key's lock up to a bound this run crosses at once,
    // then falls back as it did before there was a wait. The holder ran the command once, so its claim carries no usual
    // run time and the wait's first line names none.
    let case = client_case_of("client-busy", 1);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100", "--test-lanes", "1"],
        ..Tuned::default()
    };

    let (pid, second) = finish_with_pid(client_gate_tuned(
        &case,
        "second.log",
        &second_steps,
        &tuned,
        &[r".\tool.exe", "out", "ran here"],
    ));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_in_order(&second.stderr, &[KEY_WAITING, BUSY_LINE]);
    assert!(
        second.stderr.lines().any(|line| line == KEY_WAITING),
        "a holder with no usual run time leaves the line without a time left: {second:?}"
    );
    assert!(second.stdout.contains("ran here"), "it ran here: {second:?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the second run made no ssh call");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
    fs::write(go.path(), "").expect("the go file can be made");
    let first = first.finish();
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(first.stdout.contains("ran there"), "{first:?}");
    assert_eq!(calls(&first_steps), ["preflight", "run"]);
}

/// The line a routed run pinned to the builder says when its work folder stays busy past the bound.
const PIN_BUSY: &str = "gate: remote builder busy; --builder given, so not running here";
/// The start of every line a routed run says when its wait for the work folder goes past its bound.
const PAST_BOUND: &str = "gate: waiting past the work folder wait on builder";

/// A case whose one routed run warmed the builder's work folder and whose command's usual is 3000 s (`seed_warm`), and
/// its first run of the command, holding the work folder's key until the go file is made: the holder's claim carries
/// that usual. The first run, its steps, the go file and the command.
fn holder_with_usual(name: &str) -> (Case, Running, PathBuf, Go, [&'static str; 3]) {
    let case = client_case_of(name, 1);
    let steps = ssh_steps(&case, "seed", &["ok"; 12]);
    let command = [r".\tool.exe", "out", "ran"];
    let outcome = finish(client_gate(&case, "history.log", &steps, &command));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    seed_warm(&case, " out ran", 3000.0, None);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let mut first = start(client_gate(&case, "first.log", &first_steps, &command));
    let taken = first.wait_for_stderr_while_running("the first run's push", |stderr| stderr.contains("gate: pushed snapshot"));
    assert_expected(&taken);
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    (case, first, first_steps, go, command)
}

#[test]
fn a_second_routed_run_of_one_worktree_waits_past_the_bound_for_a_holder_about_to_end() {
    // The holder's claim carries a usual of 3000 s, inside the second run's 3600 s ceiling with its grace: at its bound, which this
    // run crosses at once, the second keeps waiting for the holder, takes the key once it is let go and routes.
    let (case, first, first_steps, go, command) = holder_with_usual("client-key-past-bound");
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100", "--test-remote-wait-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };
    let mut second = start(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &command));
    let pid = second.id();
    second.wait_for_stderr_while_running("the line saying the wait goes past its bound", |stderr| {
        stderr.lines().any(|line| line.starts_with(PAST_BOUND))
    });

    fs::write(go.path(), "").expect("the go file can be made");
    let first = first.finish();
    let second = second.finish();

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        !second.stderr.contains(BUSY_LINE),
        "a holder about to end is waited for past the bound, so the run did not fall back: {second:?}"
    );
    assert_eq!(
        second.stderr.matches(PAST_BOUND).count(),
        1,
        "the past-bound line is said once: {second:?}"
    );
    assert_eq!(calls(&first_steps), ["preflight", "run"]);
    assert_eq!(calls(&second_steps), ["preflight", "run"], "the second run routed: {second:?}");
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "the second run fell back for nothing");
}

#[test]
fn a_second_routed_run_of_one_worktree_falls_back_busy_when_its_holder_outlasts_its_ceiling() {
    // The holder's usual of 3000 s, and its grace, run past the second run's 60 s ceiling: the second falls back at its
    // bound as it did before it read the holder's usual.
    let (case, first, first_steps, go, command) = holder_with_usual("client-key-outlasts");
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        timeout: "60",
        extra: &["--test-key-wait-ms", "100", "--test-remote-wait-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };

    let (pid, second) = finish_with_pid(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &command));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_in_order(&second.stderr, &[KEY_WAITING, BUSY_LINE]);
    assert!(
        !second.stderr.contains(PAST_BOUND),
        "a holder that outlasts the run's ceiling is not waited for past the bound: {second:?}"
    );
    assert!(second.stdout.contains("ran"), "it ran here: {second:?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the second run made no ssh call");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
    fs::write(go.path(), "").expect("the go file can be made");
    let first = first.finish();
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(calls(&first_steps), ["preflight", "run"]);
}

#[test]
fn a_pinned_routed_run_of_one_worktree_never_waits_past_the_bound() {
    // A run pinned with `--builder` ends rather than run here, so it never waits past its bound for a holder about to
    // end: at the bound it ends as a pinned run whose work folder is busy.
    let (case, first, first_steps, go, command) = holder_with_usual("client-key-pinned");
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &[
            "--test-key-wait-ms",
            "100",
            "--test-remote-wait-ms",
            "3600000",
            "--test-lanes",
            "1",
            "--builder",
            "builder",
        ],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &command));
    let said = second.wait_for_stderr_where("the pinned run's end or the past-bound line", |stderr| {
        stderr.contains(PIN_BUSY) || stderr.contains(PAST_BOUND)
    });
    assert!(!said.contains(PAST_BOUND), "a pinned run never waits past its bound: {said}");

    let second = second.finish();

    assert_eq!(second.code, Some(1), "{second:?}");
    assert!(second.stderr.contains(PIN_BUSY), "{second:?}");
    assert!(!second.stderr.contains(PAST_BOUND), "a pinned run never waits past its bound: {second:?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the pinned run made no ssh call");
    fs::write(go.path(), "").expect("the go file can be made");
    let first = first.finish();
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(calls(&first_steps), ["preflight", "run"]);
}

#[test]
fn a_second_routed_run_of_one_worktree_waits_for_its_holder_and_routes() {
    // The bound is far longer than the wait: once the first run lets the key go, the second takes it and routes.
    let case = client_case_of("client-key-waits", 1);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "600000", "--test-remote-wait-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(
        &case,
        "second.log",
        &second_steps,
        &tuned,
        &[r".\tool.exe", "out", "ran here"],
    ));
    let pid = second.id();
    second.wait_for_stderr(KEY_WAITING);

    fs::write(go.path(), "").expect("the go file can be made");
    let first = first.finish();
    let second = second.finish();

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        !second.stderr.contains(BUSY_LINE),
        "the wait outlived the holder, so it did not fall back: {second:?}"
    );
    assert!(second.stdout.contains("ran here"), "it ran there: {second:?}");
    assert_eq!(calls(&second_steps), ["preflight", "run"]);
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "the second run fell back for nothing");
}

#[test]
fn a_second_routed_run_of_one_worktree_says_the_holders_time_left() {
    // The one routed run is cold and warms the builder's work folder, and `seed_warm` makes the command's usual 600 s
    // from its cold sample, so the holder's remote claim carries that expected time and the wait's line says what is
    // left of it.
    let case = client_case_of("client-key-eta", 1);
    let steps = ssh_steps(&case, "seed", &["ok"; 12]);
    let command = [r".\tool.exe", "out", "ran"];
    let outcome = finish(client_gate(&case, "history.log", &steps, &command));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    seed_warm(&case, " out ran", 600.0, None);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let mut first = start(client_gate(&case, "first.log", &first_steps, &command));
    let taken = first.wait_for_stderr_while_running("the first run's push", |stderr| stderr.contains("gate: pushed snapshot"));
    assert_expected(&taken);
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "600000", "--test-remote-wait-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &command));
    let left = Regex::new(r" \(about (\d+) (s|min) left\)$").expect("the pattern is valid");
    let said = second.wait_for_stderr_where("the key wait's line with the time left", |stderr| {
        stderr.lines().any(|line| line.starts_with(KEY_WAITING) && left.is_match(line))
    });

    let line = said
        .lines()
        .find(|line| line.starts_with(KEY_WAITING))
        .expect("the key wait's line was said");
    let found = left.captures(line).expect("the line says the holder's time left");
    let figure: u64 = found[1].parse().expect("the time left is a whole number");
    let seconds = if &found[2] == "min" { figure * 60 } else { figure };
    assert!((1..=600).contains(&seconds), "what is left of the holder's seeded usual 600 s: {line:?}");
    fs::write(go.path(), "").expect("the go file can be made");
    let first = first.finish();
    let second = second.finish();
    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?}\n{second:?}");
}

#[test]
fn a_second_routed_run_of_one_worktree_says_it_still_waits() {
    let case = client_case_of("client-key-still-waits", 1);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &[
            "--test-key-wait-ms",
            "600000",
            "--test-heartbeat-ms",
            "50",
            "--test-remote-wait-ms",
            "3600000",
            "--test-lanes",
            "1",
        ],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(
        &case,
        "second.log",
        &second_steps,
        &tuned,
        &[r".\tool.exe", "out", "ran here"],
    ));
    let pid = second.id();
    second.wait_for_stderr(KEY_WAITING);
    second.wait_for_stderr("gate: still waiting for this worktree's work folder on builder (");

    fs::write(go.path(), "").expect("the go file can be made");
    let first = first.finish();
    let second = second.finish();

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?}\n{second:?}");
    assert!(!second.stderr.contains(BUSY_LINE), "{second:?}");
    assert_eq!(calls(&second_steps), ["preflight", "run"]);
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new());
}

/// A routed run of the case on `slot` logging to `second.log` with the key-wait bound `bound_ms` and the remote budget
/// `remote_ms`, a still-waiting line every 50 ms, which keeps to the worktree's own work folder.
fn key_waiter(case: &Case, steps: &Path, slot: &str, [bound_ms, remote_ms]: [&str; 2]) -> Command {
    let tuned = Tuned {
        slot,
        extra: &[
            "--test-key-wait-ms",
            bound_ms,
            "--test-remote-wait-ms",
            remote_ms,
            "--test-heartbeat-ms",
            "50",
            "--test-lanes",
            "1",
        ],
        ..Tuned::default()
    };
    client_gate_tuned(case, "second.log", steps, &tuned, &[r".\tool.exe", "out", "ran"])
}

#[test]
fn a_run_behind_a_held_work_folder_has_its_waiting_line_in_the_log_while_it_waits() {
    let case = client_case_of("client-key-logged", 1);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let running = start(key_waiter(&case, &steps, "heavy", ["600000", "3600000"]));
    let waiting = "gate: waiting for this worktree's work folder";
    let still = "gate: still waiting for this worktree's work folder";

    running.wait_until("the wait's lines in the log", || {
        logged_lines(&case, "second.log", waiting) == 1 && logged_lines(&case, "second.log", still) > 0
    });
    drop(held);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(logged_lines(&case, "second.log", waiting), 1, "{outcome:?}");
    assert_eq!(
        logged_lines(&case, "second.log", still),
        outcome.stderr.lines().filter(|line| line.starts_with(still)).count(),
        "each still-waiting line said stands in the log once: {outcome:?}"
    );
}

#[test]
fn a_wait_for_a_work_folder_no_claim_names_the_holder_of_names_no_builder() {
    let case = client_case_of("client-key-unclaimed", 1);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let running = start(key_waiter(&case, &steps, "heavy", ["600000", "3600000"]));

    running.wait_for_stderr("gate: still waiting for this worktree's work folder");
    drop(held);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == KEY_WAITING_UNCLAIMED), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: still waiting for this worktree's work folder ("),
        "{outcome:?}"
    );
}

#[test]
fn a_light_run_outlasts_its_bound_behind_a_holder_with_no_claim_and_routes_once_it_lets_go() {
    let case = client_case_of("client-key-queued-holder", 1);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let running = start(key_waiter(&case, &steps, "light", ["100", "3600000"]));

    running.wait_for_stderr(HOLDER_QUEUED);
    drop(held);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(HOLDER_QUEUED).count(), 1, "said once: {outcome:?}");
    assert!(!outcome.stderr.contains(BUSY_LINE), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "it routed: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_light_run_behind_a_holder_with_no_claim_falls_back_busy_once_the_remote_wait_is_spent() {
    let case = client_case_of("client-key-queued-spent", 1);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);

    let outcome = finish(key_waiter(&case, &steps, "light", ["1", "1000"]));
    drop(held);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[KEY_WAITING_UNCLAIMED, BUSY_LINE]);
    assert_eq!(calls(&steps), Vec::<String>::new(), "it made no ssh call: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["busy"]);
}

#[test]
fn a_light_run_falls_back_busy_at_its_bound_behind_a_claimed_holder_with_a_long_usual() {
    let (case, first, _, go, command) = holder_with_usual("client-key-light-outlasts");
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        slot: "light",
        timeout: "60",
        extra: &["--test-key-wait-ms", "100", "--test-remote-wait-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };

    let (pid, second) = finish_with_pid(client_gate_tuned(&case, "second.log", &steps, &tuned, &command));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_in_order(&second.stderr, &[KEY_WAITING, BUSY_LINE]);
    assert!(!second.stderr.contains(HOLDER_QUEUED), "its claim names the holder: {second:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
    drop(go);
    assert_eq!(first.finish().code, Some(0));
}

/// A claim that cannot be read may be the holder's, so a light run keeps its bound rather than wait for a holder with
/// no claim.
#[test]
fn a_light_run_keeps_its_bound_behind_a_held_work_folder_while_a_claim_cannot_be_read() {
    let case = client_case_of("client-key-unread-claim", 1);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let claim = gate_state::v1::claim_path(&case.root(), KernelObject::HeavySlot(5)).expect("a slot has a claim");
    fs::create_dir_all(claim.parent().expect("the claim has a folder")).expect("the claims folder can be made");
    fs::write(&claim, "not a claim").expect("the claim can be written");
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let running = start(key_waiter(&case, &steps, "light", ["100", "3600000"]));

    let said = running.wait_for_stderr_where("the busy fallback or the wait past the bound", |stderr| {
        stderr.contains(BUSY_LINE) || stderr.contains(HOLDER_QUEUED)
    });
    assert!(!said.contains(HOLDER_QUEUED), "the unread claim may name the holder: {said}");
    let outcome = running.finish();
    drop(held);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains(HOLDER_QUEUED), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["busy"]);
}

/// Writes a claim of a remote slot on the builder `win-2` that names the work folder of `key`, carries no usual run time
/// and is held by this process, so it is live.
fn claim_folder_on_win_2(case: &Case, key: &str) {
    let start = gate_win32::process_start_of(std::process::id())
        .expect("this process's start can be read")
        .expect("this process runs");
    let claim = gate_state::v1::Claim {
        kind: gate_state::v1::ClaimKind::Heavy,
        index: 5,
        pid: std::process::id(),
        process_start: start,
        started: start,
        cwd: shown(&case.folder()),
        command: "cargo build".to_owned(),
        log: shown(&case.folder().join("claimed.log")),
        timeout_seconds: 60.0,
        remote: Some(true),
        host: Some("win-2".to_owned()),
        key: Some(key.to_owned()),
        reason: None,
        expected: None,
    };
    let path = gate_state::v1::claim_path(&case.root(), KernelObject::RemoteSlot(5)).expect("a slot has a claim");
    gate_state::v1::write_claim(&path, &claim).expect("the claim can be written");
}

#[test]
fn a_light_run_past_its_bound_falls_back_busy_once_a_claim_with_no_usual_names_the_holder() {
    let case = client_case_of("client-key-claimed-later", 1);
    let key = base_key(&case);
    let held = hold_folder_mutex(&case, &key);
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let running = start(key_waiter(&case, &steps, "light", ["100", "3600000"]));
    running.wait_for_stderr(HOLDER_QUEUED);

    claim_folder_on_win_2(&case, &key);
    let outcome = running.finish();
    drop(held);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[KEY_WAITING_UNCLAIMED, HOLDER_QUEUED, BUSY_LINE]);
    assert_eq!(calls(&steps), Vec::<String>::new(), "it made no ssh call: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["busy"]);
}

#[test]
fn a_still_waiting_line_names_the_builder_of_a_claim_written_during_the_wait() {
    let case = client_case_of("client-key-claimed-while-waiting", 1);
    let key = base_key(&case);
    let held = hold_folder_mutex(&case, &key);
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let running = start(key_waiter(&case, &steps, "heavy", ["600000", "3600000"]));
    running.wait_for_stderr("gate: still waiting for this worktree's work folder (");

    claim_folder_on_win_2(&case, &key);
    running.wait_for_stderr("gate: still waiting for this worktree's work folder on win-2 (");
    drop(held);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
}

/// A run that let the key go keeps its claim until it ends, so a claim on another builder may stand while a warm-up runs in
/// the folder: the warm-up is the holder.
#[test]
fn a_running_warm_up_is_named_before_a_claim_on_its_work_folder() {
    let case = client_case_of("client-key-warm-up-before-claim", 1);
    let key = base_key(&case);
    let held = hold_folder_mutex(&case, &key);
    claim_folder_on_win_2(&case, &key);
    let warm = held_warm_up(&case, &key);
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);

    let outcome = finish(key_waiter(&case, &steps, "heavy", ["1", "3600000"]));
    drop(warm);
    drop(held);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[KEY_WAITING_WARM_UP, BUSY_LINE]);
    assert!(!outcome.stderr.contains("win-2"), "{outcome:?}");
}

#[test]
fn a_still_waiting_line_names_a_warm_up_that_took_the_work_folder_during_the_wait() {
    let case = client_case_of("client-key-warm-up-while-waiting", 1);
    let key = base_key(&case);
    let held = hold_folder_mutex(&case, &key);
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let running = start(key_waiter(&case, &steps, "heavy", ["600000", "3600000"]));
    running.wait_for_stderr("gate: still waiting for this worktree's work folder (");

    let warm = held_warm_up(&case, &key);
    running.wait_for_stderr("gate: still waiting for this worktree's work folder on builder, which a warm-up holds (");
    drop(warm);
    drop(held);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
}

#[test]
fn a_ctrl_c_while_waiting_for_the_work_folder_abandons_the_wait() {
    let case = client_case_of("client-key-ctrl-c", 1);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    // The seam raises the console interrupt once the gate has said it waits, the key wait's line included.
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "3600000", "--test-interrupt-queued", "--test-lanes", "1"],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(
        &case,
        "second.log",
        &second_steps,
        &tuned,
        &[r".\tool.exe", "out", "ran here"],
    ));
    let pid = second.id();
    let outcome = second.finish();

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[KEY_WAITING, &format!("{KEY_INTERRUPTED}\n")]);
    let own = own(&case, pid);
    let names: Vec<&str> = own.iter().map(|event| event["event"].as_str().expect("an event has a name")).collect();
    assert_eq!(names, ["queue", "abandon"], "{own:#?}");
    assert!(own.iter().all(|event| event["remote"] == true), "{own:#?}");
    assert!(own[1]["waitedSeconds"].is_number(), "{own:#?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the second run made no ssh call");
    fs::write(go.path(), "").expect("the go file can be made");
    assert_eq!(first.finish().code, Some(0));
}

#[test]
fn a_ctrl_c_while_waiting_for_a_work_folder_whose_holder_has_no_claim_names_no_builder() {
    let case = client_case_of("client-key-ctrl-c-unclaimed", 1);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "3600000", "--test-interrupt-queued", "--test-lanes", "1"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "second.log", &steps, &tuned, &[r".\tool.exe", "out", "ran"]));
    drop(held);

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    let interrupted = "gate: interrupted while waiting for this worktree's work folder";
    assert!(outcome.stderr.lines().any(|line| line == interrupted), "{outcome:?}");
}

#[test]
fn a_ctrl_c_already_raised_at_the_key_take_abandons_before_busy() {
    let case = client_case_of("client-key-ctrl-c-before", 1);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    // The seam raises the console interrupt before the zero-wait take, which reads the taken lock as busy: the run must
    // end as an interrupted key wait, not fall back `busy`, and without a waiting line it never said.
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "3600000", "--test-interrupt-before-key", "--test-lanes", "1"],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(
        &case,
        "second.log",
        &second_steps,
        &tuned,
        &[r".\tool.exe", "out", "ran here"],
    ));
    let pid = second.id();
    let outcome = second.finish();

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == KEY_INTERRUPTED), "{outcome:?}");
    assert!(!outcome.stderr.contains(KEY_WAITING), "it never waited: {outcome:?}");
    assert!(!outcome.stderr.contains(BUSY_LINE), "an interrupt is not a busy fallback: {outcome:?}");
    let own = own(&case, pid);
    let names: Vec<&str> = own.iter().map(|event| event["event"].as_str().expect("an event has a name")).collect();
    assert_eq!(names, ["queue", "abandon"], "{own:#?}");
    assert!(own.iter().all(|event| event["remote"] == true), "{own:#?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the second run made no ssh call");
    fs::write(go.path(), "").expect("the go file can be made");
    assert_eq!(first.finish().code, Some(0));
}

#[test]
fn a_light_run_behind_a_warm_up_falls_back_busy_without_waiting() {
    // A work folder with no warm-up consent of its own is warmed by a warm-up the route never probes the lock for, and
    // the run reaches the key with a warm-up holding it. The warm-up lock is held here as a warm-up holds it, its record
    // saying `warming`, and the light run falls back at once rather than wait a warm-up out, as it keeps the short wait.
    let case = client_case_of("client-warm-holder", 1);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let held = held_warm_up(&case, &key_of(&events(&case)));
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "3600000"],
        slot: "light",
        ..Tuned::default()
    };

    let (pid, second) = finish_with_pid(client_gate_tuned(
        &case,
        "second.log",
        &second_steps,
        &tuned,
        &[r".\tool.exe", "out", "ran here"],
    ));

    drop(held);
    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        !second
            .stderr
            .lines()
            .any(|line| line.starts_with("gate: waiting for this worktree's work folder")),
        "a warm-up's work folder is not waited for: {second:?}"
    );
    assert!(second.stderr.contains(BUSY_LINE), "{second:?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the second run made no ssh call");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
    fs::write(go.path(), "").expect("the go file can be made");
    assert_eq!(first.finish().code, Some(0));
}
