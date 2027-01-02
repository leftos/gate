//! What a failing run brings back: test reports and failure-output files.

use std::path::PathBuf;

use std::fs;

use super::client::{BIN, Tuned, client_gate, client_gate_tuned, outputs_case, pending_marker};
use super::faults::{BOX_SEAMS_VARIABLE, STALLED_LINE, VOLUME_STEP_VARIABLE, WATCHED_MS, builder_stuck_lines, made_but_maybe, never, verdict};
use super::outputs_fixtures::{
    FAILING_WITH_A_DUMP, PAST_THE_CAP, WRITE_BUILT, box_killed_after_its_dump, box_output_archive, cap_record_text, crafted_archive,
    failing_with_a_report, failure_case, fetch_stopped_at, fetched_archives, low_budget_run, plant_cap_hit, reports_case, says_a_line_starting,
    worktree_text,
};
use crate::support::{Go, calls, finish, shown, ssh_steps, start};

#[test]
fn a_failing_run_brings_its_test_reports_back() {
    let case = reports_case("client-outputs-failing-reports");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &failing_with_a_report()));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "{outcome:?}");
    assert_eq!(worktree_text(&case, r"TestResults\r.trx"), "<TestRun />", "the report is installed");
    assert!(
        !case.folder().join("bin").join("built.txt").exists(),
        "nothing under bin is installed: {outcome:?}"
    );
    assert!(
        says_a_line_starting(&outcome, "gate: the failed run's test reports: 1 file(s)"),
        "{outcome:?}"
    );
    assert!(!says_a_line_starting(&outcome, "gate: outputs:"), "{outcome:?}");
    assert!(pending_marker(&case).exists(), "a failed run leaves the marker: {outcome:?}");
}

#[test]
fn a_failing_run_whose_test_reports_cannot_be_fetched_keeps_its_status() {
    let case = reports_case("client-outputs-failing-reports-unfetched");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "exit 3"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &failing_with_a_report()));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(
        says_a_line_starting(&outcome, "gate: the failed run's test reports not brought back:"),
        "{outcome:?}"
    );
    assert!(
        !case.folder().join("TestResults").join("r.trx").exists(),
        "nothing is installed: {outcome:?}"
    );
}

#[test]
fn a_failing_run_whose_box_packed_no_report_says_nothing() {
    let case = reports_case("client-outputs-failing-no-report");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\built.txt", "box", "exit", "3"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "the box packed nothing: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    let said = format!("{}{}", outcome.stdout, outcome.stderr);
    assert!(!said.contains("test reports"), "{outcome:?}");
    assert!(!said.contains("outputs not brought back"), "{outcome:?}");
    assert!(pending_marker(&case).exists(), "a failed run leaves the marker: {outcome:?}");
}

#[test]
fn a_failing_run_with_a_failure_output_glob_brings_its_file_back_keeps_its_status_and_names_the_outputs() {
    let case = failure_case("client-failure-outputs", &BIN, &["dumps/*.dmp"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &FAILING_WITH_A_DUMP));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "{outcome:?}");
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed");
    assert!(
        !case.folder().join("bin").join("built.txt").exists(),
        "nothing under bin is installed: {outcome:?}"
    );
    assert!(says_a_line_starting(&outcome, "gate: the failed run's outputs: 1 file(s)"), "{outcome:?}");
    assert!(!says_a_line_starting(&outcome, "gate: the failed run's test reports"), "{outcome:?}");
    assert!(pending_marker(&case).exists(), "a failed run leaves the marker: {outcome:?}");
}

/// The real box kills a command at its 1 s ceiling after it wrote a dump its failure output glob names: the box packs
/// the killed run's narrowed set, and the client brings the dump back while the run stays killed, with no stop, no
/// sync-back and the pending marker kept.
#[test]
fn a_command_the_box_kills_at_its_ceiling_brings_its_failure_outputs_back_and_stays_timed_out() {
    let (case, steps, outcome) = box_killed_after_its_dump("client-box-killed-dump", &["ok", "ok"], &[]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "timed-out", "{outcome:?}");
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
    assert!(
        !case.folder().join("bin").join("built.txt").exists(),
        "nothing under bin is installed: {outcome:?}"
    );
    assert!(
        says_a_line_starting(&outcome, "gate: pulling the killed run's outputs from"),
        "{outcome:?}"
    );
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "no stop: {outcome:?}");
    assert!(!outcome.stderr.contains("gate: synced back"), "{outcome:?}");
    assert!(pending_marker(&case).exists(), "a killed run leaves the marker: {outcome:?}");
}

/// The box kills a command at its 1 s ceiling after it wrote its dump, and each attempt of the killed run's pull is
/// dropped before the banner until its retries run out: the run says the TRANSFER FAILED line naming the kill and
/// stays timed out.
#[test]
fn a_killed_run_whose_pull_fails_every_retry_says_transfer_failed_and_stays_timed_out() {
    let (case, _steps, outcome) = box_killed_after_its_dump("client-box-killed-dump-banner", &["fail-banner"; 12], &[]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "timed-out", "{outcome:?}");
    let start = "gate: TRANSFER FAILED: the box killed the command at its ceiling on";
    assert!(says_a_line_starting(&outcome, start), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.contains(start) && line.contains("the killed run's outputs not brought back: ")),
        "the line names the killed run's outputs: {outcome:?}"
    );
    assert!(!case.folder().join("dumps").join("a.dmp").exists(), "nothing is installed: {outcome:?}");
}

#[test]
fn a_passing_run_does_not_bring_back_a_file_only_a_failure_output_glob_matches() {
    let case = failure_case("client-failure-outputs-passing", &BIN, &["dumps/*.dmp"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\built.txt", "box", "write", r"dumps\a.dmp", "dump"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\built.txt"), "box", "the build comes back");
    assert!(
        !case.folder().join("dumps").join("a.dmp").exists(),
        "the dump stays on the builder: {outcome:?}"
    );
}

#[test]
fn a_failing_run_with_only_failure_outputs_builds_the_manifest_and_brings_its_file_back() {
    let case = failure_case("client-failure-outputs-only", &[], &["dumps/*.dmp"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &FAILING_WITH_A_DUMP));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "{outcome:?}");
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed");
    assert!(
        !case.folder().join("bin").join("built.txt").exists(),
        "no output glob names bin: {outcome:?}"
    );
}

/// A failing run that brings its test reports back leaves the count: the record one hit in is planted, and the run's
/// own fetch of its reports leaves it.
#[test]
fn a_failing_run_bringing_reports_between_two_fetches_past_the_cap_leaves_the_count() {
    let case = reports_case("client-outputs-cap-then-failing-reports");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    plant_cap_hit(&case, 1);

    let failed = low_budget_run(&case, &steps, "second.log", &failing_with_a_report());
    let after_failed = cap_record_text(&case);

    assert_eq!(failed.code, Some(3), "{failed:?}");
    assert_eq!(
        worktree_text(&case, r"TestResults\r.trx"),
        "<TestRun />",
        "the report came back: {failed:?}"
    );
    assert_eq!(after_failed.as_deref(), Some(r#"{"v":1,"hits":1}"#), "the failing run leaves the count");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
}

/// A passing run's fetch past the cap counts one hit; the failing run after it fetches its reports past the cap too,
/// which neither counts a second hit nor clears the first.
#[test]
fn a_failing_run_s_reports_past_the_fetch_cap_keep_its_status_and_the_count() {
    let case = reports_case("client-outputs-failing-reports-capped");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", PAST_THE_CAP, "ok", "ok", PAST_THE_CAP]);

    let first = low_budget_run(&case, &steps, "first.log", &WRITE_BUILT);
    let failed = low_budget_run(&case, &steps, "second.log", &failing_with_a_report());

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(failed.code, Some(3), "the command's own status: {failed:?}");
    let line = "gate: the failed run's test reports not brought back: the archive passed 2.0 MiB";
    assert!(failed.stderr.contains(line), "{failed:?}");
    assert!(!failed.stderr.contains("passed the cap again"), "{failed:?}");
    assert_eq!(
        cap_record_text(&case).as_deref(),
        Some(r#"{"v":1,"hits":1}"#),
        "the count is unchanged: {failed:?}"
    );
    assert!(
        !case.folder().join("TestResults").join("r.trx").exists(),
        "nothing is installed: {failed:?}"
    );
}

/// The box's archive of the failed run's reports is swapped for one holding `bin/built.txt`, which the run's full globs
/// match but the narrowed ones do not: the install refuses it, as it refuses a member outside the globs, the run keeps
/// its status, and the refusal, which a passing run's would clear the marker for, leaves it.
#[test]
fn a_refused_install_of_a_failing_run_s_reports_keeps_its_status_and_the_marker() {
    let case = reports_case("client-outputs-failing-reports-refused");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &failing_with_a_report()));
    run.wait_until("the outputs call", || calls(&steps).len() == 3);
    fs::write(box_output_archive(&case), crafted_archive("bin/built.txt", "box")).expect("the archive can be replaced");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    let line = "gate: the failed run's test reports not brought back: the archive member bin/built.txt is not under the output globs";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(
        !case.folder().join("bin").join("built.txt").exists(),
        "nothing of it is installed: {outcome:?}"
    );
    assert!(pending_marker(&case).exists(), "a failed run leaves the marker: {outcome:?}");
}

/// The reports' pull sends a few bytes, then nothing: the watchdog stops it, and the run ends killed, as a passing
/// run's does, not on the command's status.
#[test]
fn a_failing_run_s_reports_pull_the_watchdog_stops_ends_124() {
    let case = reports_case("client-outputs-failing-reports-stalled");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("bytes-hold 100 {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "outputs", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };

    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &failing_with_a_report());
    gate.env(VOLUME_STEP_VARIABLE, "ok");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(outcome.stderr.contains(STALLED_LINE), "{outcome:?}");
    assert!(
        says_a_line_starting(
            &outcome,
            "gate: the failed run's test reports not brought back: the fetch was stopped by the watchdog"
        ),
        "{outcome:?}"
    );
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}

/// The outputs call sends a few bytes, then nothing: the watchdog of `--test-remote-watch-call outputs` stops it.
#[test]
fn a_fetch_the_watchdog_stops_keeps_124_and_says_so() {
    let case = outputs_case("client-outputs-fetch-stalled", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("bytes-hold 100 {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "outputs", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let command = [r".\tool.exe", "write", r"bin\new.txt", "built"];

    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &command);
    gate.env(VOLUME_STEP_VARIABLE, "ok")
        .env(BOX_SEAMS_VARIABLE, "--test-volume-window-ms 40000");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let stalled = outcome.stderr.find(STALLED_LINE).expect("the STALLED line");
    let stopped = fetch_stopped_at(&outcome.stderr, 100);
    assert!(stalled < stopped, "the kill line comes first: {outcome:?}");
    let made = calls(&steps);
    assert!(
        made_but_maybe(&made, &["preflight", "run", "outputs", "volume"], "outputs"),
        "no stop, and one volume check: {made:?}"
    );
    assert_eq!(builder_stuck_lines(&outcome), 0, "the work volume answers: {outcome:?}");
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new(), "the partial archive is removed");
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}
