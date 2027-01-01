//! Routed runs of the commands the routing file's `onlyReports` lists: what a passing and a failing one bring back, and the
//! outputs the next run of the worktree asks for.

use std::fs;

use gate_router::{DECLARED_ONLY_REPORTS_LINE, repo_name};
use serde_json::json;

use crate::remote_client::{
    BUSY_LINE, CLIENT_IGNORED, HOST, KEY_WAITING_UNCLAIMED, Tuned, base_key, client_case, client_gate, client_gate_tuned, fallbacks, finish_with_pid,
    last_request, own, pending_marker, plant_outputs_from, taken_key, worktree_text, write, write_remote_json,
};
use crate::support::{Case, Outcome, assert_in_order, calls, finish, hold_folder_mutex, shown, ssh_steps};

/// A case whose routing file brings back every file under a top `bin` folder and under a `TestResults` folder, and a failed
/// run's dumps, and lists the commands `listed` matches in `onlyReports`; its `.gitignore` leaves all three out.
fn only_reports_case(name: &str, listed: &str) -> Case {
    globs_case(name, listed, (&["bin/**", "**/TestResults/**"], &["dumps/*.dmp"]))
}

/// An [`only_reports_case`] with the output globs `outputs` and the failure output globs `failure` in place of its own.
fn globs_case(name: &str, listed: &str, (outputs, failure): (&[&str], &[&str])) -> Case {
    let case = client_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\ndumps/\nTestResults/\n"));
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: outputs },
        "failureOutputs": { &repo: failure },
        "onlyReports": { &repo: [listed] },
    });
    write_remote_json(&case, &routing.to_string());
    case
}

/// A declared run of `case` that writes `bin\built.txt`, the dump `dumps\a.dmp` and the report `TestResults\r.trx`, then exits
/// `status`: its outcome, checked for what every such run does whatever its status.
fn declared_run(case: &Case, status: &str) -> Outcome {
    let steps = ssh_steps(case, "ssh", &["ok", "ok", "ok"]);
    let command = [
        r".\tool.exe",
        "write",
        r"bin\built.txt",
        "box",
        "write",
        r"dumps\a.dmp",
        "dump",
        "write",
        r"TestResults\r.trx",
        "<TestRun />",
        "exit",
        status,
    ];

    let outcome = finish(client_gate(case, "out.log", &steps, &command));

    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == DECLARED_ONLY_REPORTS_LINE), "{outcome:?}");
    assert_eq!(worktree_text(case, r"TestResults\r.trx"), "<TestRun />", "the report is installed");
    assert!(
        !case.folder().join("bin").join("built.txt").exists(),
        "nothing under bin is installed: {outcome:?}"
    );
    assert!(pending_marker(case).exists(), "the next run asks for every output: {outcome:?}");
    outcome
}

#[test]
fn a_passing_run_declared_for_its_reports_brings_its_report_alone_and_leaves_the_marker() {
    let case = only_reports_case("client-only-reports-pass", "*tool*");

    let outcome = declared_run(&case, "0");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !case.folder().join("dumps").join("a.dmp").exists(),
        "a passing run brings no failure output: {outcome:?}"
    );
}

#[test]
fn a_failing_run_declared_for_its_reports_brings_its_dump_and_its_report_back() {
    let case = only_reports_case("client-only-reports-fail", "*tool*");

    let outcome = declared_run(&case, "3");

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed");
}

/// The record names the builder both runs go to, so the marker alone makes the second run ask for every output.
#[test]
fn the_next_pull_after_a_declared_run_asks_for_every_output() {
    let case = only_reports_case("client-only-reports-next", "*tool* out listed*");
    let steps = ssh_steps(&case, "first", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(client_gate(&case, "first.log", &steps, &[r".\tool.exe", "out", "listed"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == DECLARED_ONLY_REPORTS_LINE), "{outcome:?}");
    assert_eq!(taken_key(&case, pid), base_key(&case).as_str(), "{outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");

    plant_outputs_from(&case, HOST);
    // The run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let next_steps = ssh_steps(&case, "next", &["ok", &fed, "ok"]);
    let next = finish(client_gate(&case, "next.log", &next_steps, &[r".\tool.exe", "out", "pulls"]));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!next.stderr.contains(DECLARED_ONLY_REPORTS_LINE), "{next:?}");
    let request = last_request(&next_steps);
    assert_eq!(request["OutputsFull"], json!(true), "{request}");
}

/// The marker the first run left would make a run ask for every report the builder's work folder holds: a declared run asks
/// for what its own command wrote alone.
#[test]
fn a_second_declared_run_brings_back_only_the_report_it_wrote() {
    let case = only_reports_case("client-only-reports-second", "*tool*");
    let first_steps = ssh_steps(&case, "first", &["ok", "ok", "ok"]);
    let writes = |report| [r".\tool.exe", "write", report, "<TestRun />"];
    let first = finish(client_gate(&case, "first.log", &first_steps, &writes(r"TestResults\old.trx")));
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(pending_marker(&case).exists(), "{first:?}");
    fs::remove_file(case.folder().join("TestResults").join("old.trx")).expect("the first run's report came back");

    // The run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let second_steps = ssh_steps(&case, "second", &["ok", &fed, "ok"]);
    let second = finish(client_gate(&case, "second.log", &second_steps, &writes(r"TestResults\new.trx")));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(worktree_text(&case, r"TestResults\new.trx"), "<TestRun />", "{second:?}");
    assert!(
        !case.folder().join("TestResults").join("old.trx").exists(),
        "an earlier run's report stays on the builder: {second:?}"
    );
    let request = last_request(&second_steps);
    assert_eq!(request["OutputsFull"], json!(false), "{request}");
    assert!(
        pending_marker(&case).exists(),
        "the marker stays for a run that is not declared: {second:?}"
    );
}

/// A listed run of `case` while another holds the worktree's own work folder: its process, outcome and ssh calls.
fn run_beside_a_holder(case: &Case) -> (u32, Outcome, Vec<String>) {
    let held = hold_folder_mutex(case, &base_key(case));
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100"],
        ..Tuned::default()
    };
    let (pid, outcome) = finish_with_pid(client_gate_tuned(case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "listed"]));
    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    (pid, outcome, calls(&steps))
}

/// Two runs that install reports into one worktree at a time would refuse each other's files, so such a run keeps the
/// worktree's own work folder.
#[test]
fn a_declared_run_with_a_report_glob_never_takes_a_later_work_folder() {
    let case = only_reports_case("client-only-reports-one-folder", "*tool*");

    let (pid, outcome, calls) = run_beside_a_holder(&case);

    assert_in_order(&outcome.stderr, &[KEY_WAITING_UNCLAIMED, BUSY_LINE]);
    assert_eq!(calls, Vec::<String>::new(), "the run made no ssh call");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
}

#[test]
fn a_declared_run_with_no_glob_left_takes_a_later_work_folder_and_leaves_no_marker() {
    let case = globs_case("client-only-reports-lane", "*tool*", (&["bin/**"], &[]));

    let (pid, outcome, calls) = run_beside_a_holder(&case);

    assert_eq!(calls, ["preflight", "run"], "{outcome:?}");
    assert_eq!(taken_key(&case, pid), format!("{}-2", base_key(&case)).as_str(), "{outcome:?}");
    assert!(!pending_marker(&case).exists(), "{outcome:?}");
}
