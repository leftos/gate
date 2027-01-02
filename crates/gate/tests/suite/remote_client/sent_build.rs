//! A `--no-build` run that sends this PC's build, and when it drops the word instead.

use gate_router::{DROPPED_NO_BUILD_LINE, DROPPED_UNSENT_LINE, repo_name};
use regex::Regex;
use serde_json::json;
use std::fs;

use super::client::{
    BIN, BUSY_LINE, CLIENT_IGNORED, PC_SDKS_ANSWERING, Tuned, client_gate_tuned, dotnet_gate, fallbacks, finish_with_pid, pending_marker,
};
use super::faults::{BOX_SEAMS_VARIABLE, out_log, work_folder};
use super::outputs_fixtures::{
    SENT_DLL, SENT_TEST, STAND_IN_DOTNET, box_dotnet, build_case, build_not_sent, built_here_record, passing_build, plant_record, planted_state,
    says_a_line_starting, sent_build_case, sent_routing, worktree_text, wrapped_build,
};
use super::repo::{HOST, write};
use super::runs::{KEY_WAITING, pair_case, sibling_repository};
use crate::support::{
    Case, Go, calls, copy_tool, events, finish, free_channel_port, log_texts, nothing_back, shown, ssh_steps, start, write_remote_json,
};

#[test]
fn a_sent_build_lands_and_the_builder_keeps_no_build() {
    let case = sent_build_case("client-sent-build-lands", None);
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "inputs", "inputs", "run"],
        "the send's diff and put, then the run"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == "--no-build"),
        "the builder kept it: {outcome:?}"
    );
    assert!(!outcome.stderr.contains(DROPPED_NO_BUILD_LINE), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(work_folder(&case).join(SENT_DLL)).ok().as_deref(),
        Some("the PC's build"),
        "the work folder holds the PC's build"
    );
    assert_eq!(nothing_back(&case), None, "a kept --no-build leaves no nothing-back record: {outcome:?}");
    assert!(!pending_marker(&case).exists(), "nor an outputs-pending marker: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// With `data` on the builder, the PC's build is sent over the data channel: the put's log line says its bytes, and
/// the work folder holds the PC's build, as the ssh send leaves it.
#[test]
fn a_sent_build_with_data_goes_over_the_data_channel() {
    let case = sent_build_case("client-sent-build-channel", None);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST, "slots": 2, "data": "127.0.0.1",
        "repos": { &repo: ["*tool*", "*dotnet*"] }, "outputs": { &repo: BIN }, "sendBuild": [repo],
    });
    write_remote_json(&case, &routing.to_string());
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let mut gate = dotnet_gate(&case, "out.log", &steps, &SENT_TEST);
    let port = free_channel_port();
    gate.env(
        BOX_SEAMS_VARIABLE,
        format!("--test-box-channel-ports {port}-{port} --test-box-channel-accept-ms 3600000 --test-box-channel-idle-ms 3600000"),
    );

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "inputs", "inputs", "run"],
        "the send's diff and put, then the run"
    );
    let log = out_log(&case);
    assert!(
        Regex::new(r"(?m)^gate: data channel: put \d+ in \d+\.\d s\r?$")
            .expect("the pattern compiles")
            .is_match(&log),
        "the sent build went over the channel: {log}"
    );
    assert!(!log.contains("gate: data channel not used"), "{log}");
    assert_eq!(
        fs::read_to_string(work_folder(&case).join(SENT_DLL)).ok().as_deref(),
        Some("the PC's build"),
        "the work folder holds the PC's build"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// A withheld run whose send of the PC's build lands keeps `--no-build` and builds nothing on the builder, so it
/// writes no marker of its own; nor does its passing end clear the one an earlier run left, though it carries failure
/// output globs.
#[test]
fn a_withheld_no_build_run_with_failure_outputs_whose_send_lands_leaves_an_earlier_marker() {
    let case = sent_failure_case("client-sent-build-failure-outputs");
    let marker = planted_state(&case, "outputs-pending", "");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run"], "the send landed: {outcome:?}");
    assert!(!outcome.stderr.contains(DROPPED_NO_BUILD_LINE), "{outcome:?}");
    assert!(marker.exists(), "the earlier run's marker stays: {outcome:?}");
}

/// A withheld run whose send of the PC's build lands builds nothing on the builder, so it writes no marker of its own.
#[test]
fn a_withheld_no_build_run_whose_send_lands_writes_no_marker() {
    let case = sent_failure_case("client-sent-build-failure-outputs-no-marker");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run"], "the send landed: {outcome:?}");
    assert!(!pending_marker(&case).exists(), "no marker is written: {outcome:?}");
}

/// A withheld run whose send of the PC's build lands, whose command writes a crash dump and fails: it has no marker,
/// but still brings back the files under its failure output globs.
#[test]
fn a_failing_withheld_no_build_run_whose_send_lands_brings_its_failure_outputs_back() {
    let case = sent_failure_case("client-sent-build-failure-outputs-failing");
    let steps = ssh_steps(&case, "ssh", &["ok"; 5]);
    let command = [
        r".\dotnet.exe",
        "test",
        "write",
        r"dumps\a.dmp",
        "dump",
        "exit",
        "3",
        "argv",
        "App.csproj",
        "-c",
        "Release",
        "--no-build",
    ];

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "inputs", "inputs", "run", "outputs"],
        "the send landed: {outcome:?}"
    );
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
    assert!(says_a_line_starting(&outcome, "gate: the failed run's outputs: 1 file(s)"), "{outcome:?}");
    assert!(!pending_marker(&case).exists(), "no marker is written: {outcome:?}");
}

/// A [`sent_build_case`] whose repo has the failure output glob `dumps/*.dmp` too, `dumps/` ignored by git.
fn sent_failure_case(name: &str) -> Case {
    let case = sent_build_case(name, None);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\ndumps/\n"));
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*", "*dotnet*"] },
        "outputs": { &repo: BIN },
        "failureOutputs": { &repo: ["dumps/*.dmp"] },
        "sendBuild": [repo],
    });
    write_remote_json(&case, &routing.to_string());
    case
}

#[test]
fn a_send_the_box_fails_takes_the_drop_with_its_line() {
    let case = sent_build_case("client-sent-build-fails", None);
    let steps = ssh_steps(&case, "ssh", &["ok", "say-exit 1 gate: remote inputs diff failed: not today", "ok"]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "run"], "the send's diff, then the run");
    assert!(outcome.stderr.contains(DROPPED_NO_BUILD_LINE), "{outcome:?}");
    assert!(
        !outcome.stdout.lines().any(|line| line == "--no-build"),
        "the builder dropped it: {outcome:?}"
    );
    assert!(build_not_sent(&case, "out.log", "not today"), "{outcome:?}");
    assert!(nothing_back(&case).is_some(), "the drop built on the builder: {outcome:?}");
    assert!(pending_marker(&case).exists(), "and withheld its outputs: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "never a local run");
}

/// The run call is held until the case removes the file the send installed, so the box's record of the sent build no
/// longer holds what the work folder does.
#[test]
fn a_run_the_box_refuses_for_its_sent_build_runs_again_with_the_drop() {
    let case = sent_build_case("client-sent-build-refused", None);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", &format!("hold {}", shown(go.path())), "ok"]);
    let running = start(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));
    running.wait_until("the run call", || calls(&steps).len() == 4);
    fs::remove_file(work_folder(&case).join(SENT_DLL)).expect("the sent file can be removed");
    drop(go);

    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run", "run"], "one run again");
    assert!(outcome.stderr.contains(DROPPED_NO_BUILD_LINE), "{outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line == "-c"),
        "the run again ran the command: {outcome:?}"
    );
    assert!(
        !outcome.stdout.lines().any(|line| line == "--no-build"),
        "with --no-build dropped: {outcome:?}"
    );
    assert!(nothing_back(&case).is_some(), "the drop built on the builder: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "never a local run");
}

/// A run made again after the box refuses its sent build sends an `--env` path in the worktree as its place in the work
/// folder on the run again, its line said once.
#[test]
fn a_run_the_box_refuses_for_its_sent_build_runs_again_with_an_env_path_translated_once() {
    let case = sent_build_case("client-sent-build-env-path", None);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", &format!("hold {}", shown(go.path())), "ok"]);
    let path = format!("ZZ_GATE_ENV_PATH={}\\.tmp\\r.json", case.folder().display());
    let extra = [PC_SDKS_ANSWERING[0], PC_SDKS_ANSWERING[1], "--env", path.as_str()];
    let tuned = Tuned {
        extra: &extra,
        ..Tuned::default()
    };
    let command = [
        r".\dotnet.exe",
        "test",
        "env",
        "ZZ_GATE_ENV_PATH",
        "argv",
        "App.csproj",
        "-c",
        "Release",
        "--no-build",
    ];
    let running = start(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));
    running.wait_until("the run call", || calls(&steps).len() == 4);
    fs::remove_file(work_folder(&case).join(SENT_DLL)).expect("the sent file can be removed");
    drop(go);

    let outcome = running.finish();
    let expected = work_folder(&case).join(r".tmp\r.json").display().to_string();
    let said = "gate: remote: --env ZZ_GATE_ENV_PATH named a path in the worktree and was sent as its place in the builder's work folder";

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run", "run"], "one run again");
    assert!(outcome.stderr.contains(DROPPED_NO_BUILD_LINE), "{outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line == expected.as_str()),
        "the command sees the work folder's path {expected}: {outcome:?}"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == "-c"),
        "the run again ran the command: {outcome:?}"
    );
    let lines = outcome.stderr.lines().filter(|line| *line == said).count();
    assert_eq!(lines, 1, "the line is said once: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "never a local run");
}

/// The box's restore of the project a send left there fails, so the box refuses the run for its sent build, which runs
/// again with the drop, on the builder.
#[test]
fn a_sent_build_whose_restore_fails_on_the_box_runs_the_dropped_words() {
    let case = sent_build_case("client-sent-build-restore-fails", None);
    box_dotnet(&case, 1);
    let steps = ssh_steps(&case, "ssh", &["ok"; 5]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run", "run"], "one run again");
    let said = log_texts(&case.folder().join("out.log"));
    assert!(said.contains("gate: remote restore of App.csproj failed (status 1)"), "{said}");
    assert!(outcome.stderr.contains(DROPPED_NO_BUILD_LINE), "{outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line == "-c"),
        "the run again ran the command: {outcome:?}"
    );
    assert!(
        !outcome.stdout.lines().any(|line| line == "--no-build"),
        "with --no-build dropped: {outcome:?}"
    );
    assert!(nothing_back(&case).is_some(), "the drop built on the builder: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "never a local run");
}

#[test]
fn a_restore_file_missing_on_the_pc_sends_nothing_and_takes_the_drop() {
    let case = sent_build_case("client-sent-build-no-restore", Some("App.csproj.nuget.g.targets"));
    let steps = ssh_steps(&case, "ssh", &["ok"; 2]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no inputs call");
    assert!(outcome.stderr.contains(DROPPED_NO_BUILD_LINE), "{outcome:?}");
    assert!(!outcome.stdout.lines().any(|line| line == "--no-build"), "{outcome:?}");
    assert!(build_not_sent(&case, "out.log", "nuget.g.targets"), "{outcome:?}");
}

/// How many of `stderr`'s lines are the dropped line.
fn dropped_lines(stderr: &str) -> usize {
    stderr.lines().filter(|line| *line == DROPPED_NO_BUILD_LINE).count()
}

/// A repo `sendBuild` does not list, with no built-here record: the route plans no send.
#[test]
fn a_repo_send_build_does_not_list_takes_the_drop_with_today_s_line() {
    let case = sent_build_case("client-sent-build-unlisted", None);
    sent_routing(&case, false);
    let steps = ssh_steps(&case, "ssh", &["ok"; 2]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no inputs call");
    assert_eq!(dropped_lines(&outcome.stderr), 1, "{outcome:?}");
    assert!(!outcome.stderr.contains(DROPPED_UNSENT_LINE), "{outcome:?}");
    assert!(!outcome.stdout.lines().any(|line| line == "--no-build"), "{outcome:?}");
    assert!(!build_not_sent(&case, "out.log", ""), "no send was planned: {outcome:?}");
}

/// The built-here record of a [`sent_build_case`]'s worktree saying its project at the root was last built here in
/// Release, as a passing local `dotnet build App.csproj -c Release` writes it.
const BUILT_HERE_RELEASE: &str = r#"{"v":1,"projects":{".":{"configuration":"Release"}}}"#;

/// A [`sent_build_case`] whose repo `sendBuild` does not list, whose project's last build ran here in Release.
fn built_here_sent_case(name: &str) -> Case {
    let case = sent_build_case(name, None);
    sent_routing(&case, false);
    planted_state(&case, "built-here", BUILT_HERE_RELEASE);
    case
}

#[test]
fn an_unlisted_repo_s_no_build_test_built_here_sends_the_pc_s_build_and_the_builder_keeps_no_build() {
    let case = built_here_sent_case("client-sent-build-built-here");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "inputs", "inputs", "run"],
        "the send's diff and put, then the run"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == "--no-build"),
        "the builder kept it: {outcome:?}"
    );
    assert_eq!(dropped_lines(&outcome.stderr), 0, "{outcome:?}");
    assert!(!outcome.stderr.contains(DROPPED_UNSENT_LINE), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(work_folder(&case).join(SENT_DLL)).ok().as_deref(),
        Some("the PC's build"),
        "the work folder holds the PC's build"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_built_here_send_the_box_fails_takes_the_drop_saying_the_build_could_not_be_sent() {
    let case = built_here_sent_case("client-sent-build-built-here-fails");
    let steps = ssh_steps(&case, "ssh", &["ok", "say-exit 1 gate: remote inputs diff failed: not today", "ok"]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "run"], "the send's diff, then the run");
    assert_eq!(
        outcome.stderr.lines().filter(|line| *line == DROPPED_UNSENT_LINE).count(),
        1,
        "{outcome:?}"
    );
    assert_eq!(dropped_lines(&outcome.stderr), 0, "not today's line: {outcome:?}");
    assert!(
        !outcome.stdout.lines().any(|line| line == "--no-build"),
        "the builder dropped it: {outcome:?}"
    );
    assert!(build_not_sent(&case, "out.log", "not today"), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "never a local run");
    assert!(!built_here_record(&case).exists(), "the dropped words built on the builder: {outcome:?}");
}

/// A send that does not land while its built-here record cannot be removed says why on stderr once, falls back here
/// `inputs`, and runs here.
#[test]
fn a_send_whose_built_here_record_cannot_be_removed_says_why_on_stderr_and_runs_here() {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    let case = built_here_sent_case("client-sent-build-clear-fails");
    let open = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ_WRITE)
        .open(built_here_record(&case))
        .expect("the record can be held");
    let steps = ssh_steps(&case, "ssh", &["ok", "say-exit 1 gate: remote inputs diff failed: not today", "ok"]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));
    drop(open);

    let cannot = "gate: remote build not sent: cannot remove the built-here record: ";
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.lines().filter(|line| line.starts_with(cannot)).count(), 1, "{outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line == "--no-build"),
        "the run ran here and kept the word: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), ["inputs"], "{outcome:?}");
    assert!(built_here_record(&case).exists(), "the record stays: {outcome:?}");
}

/// The second run routes with the built-here entry standing and plans its send, then waits for the key the first
/// holds; meanwhile the entry goes, as a routed build's removal takes it, and a nothing-back record of the run's
/// configuration stands. Read again under the key, the entry no longer matches, so the record stops the send.
#[test]
fn a_built_here_send_whose_entry_is_gone_under_the_key_is_stopped_by_a_standing_nothing_back_record() {
    let case = built_here_sent_case("client-sent-build-entry-gone");
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(dotnet_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok"; 4]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "600000", "--test-remote-wait-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &SENT_TEST));
    second.wait_for_stderr(KEY_WAITING);
    fs::remove_file(built_here_record(&case)).expect("the built-here record can be removed");
    plant_record(&case, r#"{"v":1,"host":"builder","configuration":"Release"}"#);

    drop(go);
    let first = first.finish();
    let second = second.finish();

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?} {second:?}");
    assert_eq!(calls(&second_steps), ["preflight", "run"], "nothing sent: {second:?}");
    assert!(build_not_sent(&case, "second.log", "nothing-back"), "{second:?}");
    assert_eq!(second.stderr.lines().filter(|line| *line == DROPPED_UNSENT_LINE).count(), 1, "{second:?}");
    assert!(!second.stdout.lines().any(|line| line == "--no-build"), "{second:?}");
}

/// As above, but the entry is replaced by one of another configuration while the second run waits for the key: the
/// standing nothing-back record stops the send, and the drop, which builds on the builder, removes the record.
#[test]
fn a_built_here_send_the_nothing_back_record_stops_removes_the_built_here_record() {
    let case = built_here_sent_case("client-sent-build-veto-clears");
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(dotnet_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok"; 4]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "600000", "--test-remote-wait-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };
    let second = start(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &SENT_TEST));
    second.wait_for_stderr(KEY_WAITING);
    planted_state(&case, "built-here", r#"{"v":1,"projects":{".":{"configuration":"Debug"}}}"#);
    plant_record(&case, r#"{"v":1,"host":"builder","configuration":"Release"}"#);

    drop(go);
    let first = first.finish();
    let second = second.finish();

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?} {second:?}");
    assert_eq!(calls(&second_steps), ["preflight", "run"], "nothing sent: {second:?}");
    assert!(build_not_sent(&case, "second.log", "nothing-back"), "{second:?}");
    assert!(!built_here_record(&case).exists(), "the dropped words built on the builder: {second:?}");
}

/// A built-here send the box refuses at the run call runs again with the drop, which builds on the builder, so the
/// built-here record is removed.
#[test]
fn a_built_here_send_the_box_refuses_at_the_run_removes_the_built_here_record() {
    let case = built_here_sent_case("client-sent-build-refused-clears");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", &format!("hold {}", shown(go.path())), "ok"]);
    let running = start(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));
    running.wait_until("the run call", || calls(&steps).len() == 4);
    fs::remove_file(work_folder(&case).join(SENT_DLL)).expect("the sent file can be removed");
    drop(go);

    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run", "run"], "one run again");
    assert!(
        !outcome.stdout.lines().any(|line| line == "--no-build"),
        "with --no-build dropped: {outcome:?}"
    );
    assert!(!built_here_record(&case).exists(), "the drop built on the builder: {outcome:?}");
}

/// As above, with a standing nothing-back record that lists the project: the drop empties its built list, and the record
/// stands with its host and configuration.
#[test]
fn a_built_here_send_the_box_refuses_at_the_run_empties_the_nothing_back_record_s_built_list() {
    let case = built_here_sent_case("client-sent-build-refused-empties");
    plant_record(&case, r#"{"v":1,"host":"builder","configuration":"Release","built":["."]}"#);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", &format!("hold {}", shown(go.path())), "ok"]);
    let running = start(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));
    running.wait_until("the run call", || calls(&steps).len() == 4);
    fs::remove_file(work_folder(&case).join(SENT_DLL)).expect("the sent file can be removed");
    drop(go);

    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run", "run"], "one run again");
    assert_eq!(
        nothing_back(&case).as_deref(),
        Some(r#"{"v":1,"host":"builder","configuration":"Release"}"#),
        "the drop built on the builder: {outcome:?}"
    );
}

/// A routed build setting no configuration leaves a nothing-back record of any configuration; a passing local build of
/// the project in Debug then writes its built-here entry, but not to the record's `built` list, whose settings differ.
/// The send a routed `-c Debug` test plans from that entry is not stopped by the standing record.
#[test]
fn a_send_planned_from_a_built_here_entry_is_not_stopped_by_a_standing_nothing_back_record() {
    let case = build_case("client-sent-build-built-since");
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\n"));
    write(&case, "dotnet.cmd", STAND_IN_DOTNET);
    write(&case, "App.csproj", "<Project />\n");
    passing_build(&case, &["ok", "ok"], &wrapped_build(&["out", "ran there"], &[]));
    let record = nothing_back(&case);
    let here = Tuned {
        extra: &["--local", "--reason", "built here"],
        ..Tuned::default()
    };
    let unused = ssh_steps(&case, "ssh-local", &[]);
    let local = finish(client_gate_tuned(
        &case,
        "local.log",
        &unused,
        &here,
        &[r".\dotnet.cmd", "build", "App.csproj", "-c", "Debug"],
    ));
    write(&case, r"bin\Debug\App.dll", "the PC's build");
    for restore in ["App.csproj.nuget.g.props", "App.csproj.nuget.g.targets"] {
        write(&case, &format!(r"obj\{restore}"), "<Project />\n");
    }
    let steps = ssh_steps(&case, "ssh-sent", &["ok"; 4]);

    let outcome = finish(dotnet_gate(
        &case,
        "out.log",
        &steps,
        &[r".\dotnet.cmd", "test", "App.csproj", "-c", "Debug", "--no-build"],
    ));

    assert!(record.is_some(), "the routed build left its record");
    assert_eq!(local.code, Some(0), "{local:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run"], "the send landed: {outcome:?}");
    assert!(outcome.stdout.contains("--no-build"), "the builder kept it: {outcome:?}");
    assert!(!build_not_sent(&case, "out.log", "outputs are not back"), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(work_folder(&case).join(r"bin\Debug\App.dll")).ok().as_deref(),
        Some("the PC's build")
    );
}

/// A sibling pair's main repo, unlisted, whose project's last build ran here: the real client sends the PC's build to
/// the box, which lays it out in the main repo's leaf folder, and the builder keeps `--no-build`.
#[test]
fn a_pair_s_built_here_no_build_test_lands_its_send_in_the_leaf_folder() {
    let (case, leaf, name, sibling) = pair_case("client-pair-sent-build", &BIN, sibling_repository);
    let repo = repo_name(&leaf);
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*", "*dotnet*"] },
        "outputs": { &repo: BIN },
        "siblings": { &repo: [&name] },
    });
    write_remote_json(&case, &routing.to_string());
    copy_tool(&case, "dotnet.exe");
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\n"));
    write(&case, "App.csproj", "<Project />\n");
    write(&case, SENT_DLL, "the PC's build");
    for restore in ["App.csproj.nuget.g.props", "App.csproj.nuget.g.targets"] {
        write(&case, &format!(r"obj\{restore}"), "<Project />\n");
    }
    planted_state(&case, "built-here", BUILT_HERE_RELEASE);
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));
    let landed = fs::read_to_string(work_folder(&case).join(&leaf).join(SENT_DLL)).ok();
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "inputs", "inputs", "run"],
        "the send's diff and put, then the run"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == "--no-build"),
        "the builder kept it: {outcome:?}"
    );
    assert_eq!(dropped_lines(&outcome.stderr), 0, "{outcome:?}");
    assert!(!outcome.stderr.contains(DROPPED_UNSENT_LINE), "{outcome:?}");
    assert_eq!(landed.as_deref(), Some("the PC's build"), "the copy is under the leaf folder");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_built_here_no_build_run_s_send_lands_and_the_builder_keeps_no_build() {
    let case = built_here_sent_case("client-sent-build-run");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let command = [r".\dotnet.exe", "run", "argv", "--project", "App.csproj", "-c", "Release", "--no-build"];

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "inputs", "inputs", "run"],
        "the send's diff and put, then the run"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == "--no-build"),
        "the builder kept it: {outcome:?}"
    );
    assert_eq!(dropped_lines(&outcome.stderr), 0, "{outcome:?}");
    assert_eq!(
        fs::read_to_string(work_folder(&case).join(SENT_DLL)).ok().as_deref(),
        Some("the PC's build"),
        "the work folder holds the PC's build"
    );
}

/// Plants `record` as the nothing-back record of a case `name` and asserts its one run takes the drop and sends
/// nothing.
fn nothing_back_record_takes_the_drop(name: &str, record: &str) {
    let case = sent_build_case(name, None);
    plant_record(&case, record);
    let steps = ssh_steps(&case, "ssh", &["ok"; 2]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "nothing sent");
    assert_eq!(dropped_lines(&outcome.stderr), 1, "{outcome:?}");
    assert!(!outcome.stdout.lines().any(|line| line == "--no-build"), "{outcome:?}");
    assert!(build_not_sent(&case, "out.log", "nothing-back"), "{outcome:?}");
}

/// A nothing-back record of the run's own host and configuration: the run takes the drop and sends nothing.
#[test]
fn a_standing_nothing_back_record_of_the_run_s_configuration_takes_the_drop_and_sends_nothing_for_same() {
    nothing_back_record_takes_the_drop("client-sent-build-record-same", r#"{"v":1,"host":"builder","configuration":"release"}"#);
}

/// A nothing-back record of the run's host with no configuration: the run takes the drop and sends nothing.
#[test]
fn a_standing_nothing_back_record_of_the_run_s_configuration_takes_the_drop_and_sends_nothing_for_any() {
    nothing_back_record_takes_the_drop("client-sent-build-record-any", r#"{"v":1,"host":"builder"}"#);
}

/// A nothing-back record that cannot be read: the run takes the drop and sends nothing.
#[test]
fn a_standing_nothing_back_record_of_the_run_s_configuration_takes_the_drop_and_sends_nothing_for_unreadable() {
    nothing_back_record_takes_the_drop("client-sent-build-record-unreadable", "not a record");
}

#[test]
fn a_standing_nothing_back_record_of_another_configuration_still_sends() {
    let case = sent_build_case("client-sent-build-record-other", None);
    plant_record(&case, r#"{"v":1,"host":"builder","configuration":"Debug"}"#);
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(dotnet_gate(&case, "out.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "inputs", "inputs", "run"], "{outcome:?}");
    assert!(outcome.stdout.lines().any(|line| line == "--no-build"), "{outcome:?}");
    assert_eq!(dropped_lines(&outcome.stderr), 0, "{outcome:?}");
}

/// The first run holds the worktree's work folder past the second's bound, so the second, a send's, falls back busy
/// before any send and runs here with `--no-build` kept over the PC's own build, saying no dropped line.
#[test]
fn a_busy_fallback_of_a_send_keeps_no_build_and_says_no_dropped_line() {
    let case = sent_build_case("client-sent-build-busy", None);
    write(&case, r"obj\project.assets.json", "{}\n");
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(dotnet_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100", "--test-dotnet-limit-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };

    let (_, second) = finish_with_pid(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &SENT_TEST));
    drop(go);
    let first = first.finish();

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?} {second:?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the second never reached the builder");
    assert!(second.stderr.contains(BUSY_LINE), "{second:?}");
    assert_eq!(dropped_lines(&second.stderr), 0, "{second:?}");
    assert!(
        second.stdout.lines().any(|line| line == "-c") && second.stdout.lines().any(|line| line == "--no-build"),
        "the run here kept it: {second:?}"
    );
}

/// A send's busy fallback whose worktree holds a nothing-back record for its configuration drops `--no-build` and
/// says the local line once; the client never reached the builder to say its own.
#[test]
fn a_busy_fallback_of_a_send_with_a_record_drops_no_build_and_says_the_local_line() {
    let case = sent_build_case("client-sent-build-busy-record", None);
    write(&case, r"obj\project.assets.json", "{}\n");
    plant_record(&case, r#"{"v":1,"host":"builder","configuration":"release"}"#);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(dotnet_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100", "--test-dotnet-limit-ms", "3600000", "--test-lanes", "1"],
        ..Tuned::default()
    };

    let (_, second) = finish_with_pid(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &SENT_TEST));
    drop(go);
    let first = first.finish();

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?} {second:?}");
    assert_eq!(calls(&second_steps), Vec::<String>::new(), "the second never reached the builder");
    assert_eq!(dropped_lines(&second.stderr), 0, "the client never said the builder's line: {second:?}");
    assert_eq!(
        second
            .stderr
            .matches("gate: dropped --no-build: the last build ran on builder and brought nothing back; building on a heavy slot")
            .count(),
        1,
        "the local line once: {second:?}"
    );
    assert!(
        !second.stdout.lines().any(|line| line == "--no-build"),
        "the run here dropped it: {second:?}"
    );
    assert!(
        nothing_back(&case).is_some(),
        "the run here builds one project, which clears no record: {second:?}"
    );
}
