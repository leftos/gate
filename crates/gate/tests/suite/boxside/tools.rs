//! The builder-wide lock around `gate box run`'s `dotnet tool restore`, `{root}\tools.lock`: one restore at a time on a
//! builder root, a waiter let on however the holder ends, and a wait that ends on its bound, a stop or a gone client
//! starting nothing.

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{
    ReadBack, TOOLS_MANIFEST, TOOLS_MANIFEST_HASH, TOOLS_MANIFEST_PATH, box_call, counter_lines, field, gate_box, held_restore, lines, path_for_run,
    payload, refused_line, run_box_with_path, snapshot, start_box_with_path, stopped_line_for, stub_dotnet, stub_dotnet_running,
};
use crate::support::{Case, FAKE_TOOL, Outcome, box_payload, shown};

/// The line a box says once when another box holds the restore lock.
const WAITING: &str = "gate: remote waiting for the dotnet tool restore lock";

/// The file the command of the run of `key` makes.
fn marker(case: &Case, key: &str) -> PathBuf {
    case.folder().join(format!("marker-{key}"))
}

/// The payload of a run in the work folder `key` of the case's one builder root, whose snapshot holds a tool manifest
/// and whose command makes [`marker`].
fn tools_payload(case: &Case, key: &str) -> Value {
    let mut payload = box_payload(case, key, &[FAKE_TOOL, "mark", &shown(&marker(case, key))]);
    snapshot(case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    payload
}

/// The work folder's tools record of `payload`.
fn record(payload: &Value) -> String {
    format!("{}.tools", field(payload, "Work"))
}

/// The builder root's restore lock, held by the test until dropped as a box's restore holds it.
fn held_lock(case: &Case) -> File {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(case.folder().join("remote").join("tools.lock"))
        .expect("the restore lock can be held")
}

/// A stub dotnet exiting `exit` that fails with 9 when another of these is inside, announces itself (`entered`) and is
/// held until `go` exists.
fn alone_dotnet(case: &Case, exit: i32, go: &Path) -> PathBuf {
    let inside = shown(&case.folder().join("inside"));
    let script = format!(
        "mkdir \"{inside}\" 2>nul || exit /b 9\r\necho entered\r\n\"{FAKE_TOOL}\" wait \"{}\"\r\nrmdir \"{inside}\"\r\n",
        shown(go)
    );
    stub_dotnet_running(case, exit, &script)
}

/// How many of the box's stderr lines are [`WAITING`].
fn waits(outcome: &Outcome) -> usize {
    lines(&outcome.stderr).iter().filter(|line| **line == WAITING).count()
}

/// Checks the run of `payload` started no dotnet and no command and left no record.
fn nothing_ran(case: &Case, payload: &Value, outcome: &Outcome) {
    assert_eq!(counter_lines(case), Vec::<String>::new(), "no dotnet started: {outcome:?}");
    assert!(!marker(case, field(payload, "Key")).exists(), "the command never ran: {outcome:?}");
    assert!(!Path::new(&record(payload)).exists(), "no record is written: {outcome:?}");
}

/// Checks the run of `payload` restored its tools and ran its command.
fn restored_and_ran(case: &Case, payload: &Value, outcome: &Outcome) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker(case, field(payload, "Key")).exists(), "the command ran: {outcome:?}");
    assert_eq!(
        fs::read_to_string(record(payload)).expect("the record is written"),
        TOOLS_MANIFEST_HASH,
        "{outcome:?}"
    );
}

#[test]
fn a_second_new_folder_waits_for_the_first_restore() {
    let case = Case::new("box_tools_lock_second_waits");
    let go = case.folder().join("go");
    let (first, second) = (tools_payload(&case, "a"), tools_payload(&case, "b"));
    let path = path_for_run(&[alone_dotnet(&case, 0, &go)]);

    let holder = start_box_with_path(&case, &first, Some(&path));
    holder.wait_for_stdout("entered");
    let waiter = start_box_with_path(&case, &second, Some(&path));
    waiter.wait_for_stderr(WAITING);
    fs::write(&go, "").expect("the held restore can be let go");
    let (held, waited) = (holder.finish_read(), waiter.finish_read());

    restored_and_ran(&case, &first, &held);
    restored_and_ran(&case, &second, &waited);
    assert_eq!(counter_lines(&case).len(), 2, "each folder restored once: {held:?} {waited:?}");
    assert_eq!((waits(&held), waits(&waited)), (0, 1), "the waiter says so once: {held:?} {waited:?}");
}

#[test]
fn a_failing_restore_lets_the_waiting_one_run() {
    let case = Case::new("box_tools_lock_failing_holder");
    let go = case.folder().join("go");
    let (first, second) = (tools_payload(&case, "a"), tools_payload(&case, "b"));
    let failing = path_for_run(&[alone_dotnet(&case, 7, &go)]);
    let passing = path_for_run(&[alone_dotnet(&case, 0, &go)]);

    let holder = start_box_with_path(&case, &first, Some(&failing));
    holder.wait_for_stdout("entered");
    let waiter = start_box_with_path(&case, &second, Some(&passing));
    waiter.wait_for_stderr(WAITING);
    fs::write(&go, "").expect("the held restore can be let go");
    let (held, waited) = (holder.finish_read(), waiter.finish_read());

    assert_eq!(held.code, Some(75), "{held:?}");
    assert!(
        lines(&held.stderr).contains(&"gate: remote tool restore failed (status 7)"),
        "the holder's own restore failed: {held:?}"
    );
    assert!(!Path::new(&record(&first)).exists(), "a failed restore writes no record: {held:?}");
    restored_and_ran(&case, &second, &waited);
}

#[test]
fn a_restore_lock_that_stays_held_refuses_tools() {
    let case = Case::new("box_tools_lock_stays_held");
    let payload = tools_payload(&case, "k");
    let _held = held_lock(&case);
    let mut call = box_call(&case, &["box", "--test-box-lock-wait-ms", "1000", "run"], &self::payload(&payload));
    call.env("PATH", path_for_run(&[stub_dotnet(&case, 0)]));

    let outcome = call.finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = refused_line(&payload, "tools");
    assert!(
        said.ends_with(&[
            "gate: remote the dotnet tool restore lock stayed held past 1 s; nothing ran",
            &tag,
            "gate: remote work folder k could not restore its dotnet tools",
        ]),
        "the run-out line, then the tag and the tools line last: {outcome:?}"
    );
    assert_eq!(waits(&outcome), 1, "the wait is said once: {outcome:?}");
    nothing_ran(&case, &payload, &outcome);
}

#[test]
fn a_restore_that_leaves_a_process_refuses_tools_and_writes_no_record() {
    let case = Case::new("box_tools_restore_leaves");
    let payload = tools_payload(&case, "k");
    let mut call = box_call(&case, &["box", "--test-box-kill-leaves", "1", "run"], &self::payload(&payload));
    call.env("PATH", path_for_run(&[stub_dotnet(&case, 0)]));

    let outcome = call.finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let holding = format!("gate: remote job {}-tools still has 1 process(es) ", field(&payload, "Job"));
    let held = said.iter().position(|line| line.starts_with(&holding));
    let refusal = [
        refused_line(&payload, "tools"),
        "gate: remote work folder k could not restore its dotnet tools".to_owned(),
    ];
    let refused = said.windows(2).position(|pair| pair == refusal);
    assert!(
        matches!((held, refused), (Some(held), Some(refused)) if held < refused),
        "the still-holding line, then the tag directly followed by the tools line: {outcome:?}"
    );
    assert!(
        !said.iter().any(|line| line.starts_with("gate: remote tool restore failed")),
        "the restore itself passed: {outcome:?}"
    );
    assert_eq!(counter_lines(&case).len(), 1, "the restore ran: {outcome:?}");
    assert!(!Path::new(&record(&payload)).exists(), "no record is written: {outcome:?}");
    assert!(!marker(&case, "k").exists(), "the command never ran: {outcome:?}");
}

#[test]
fn a_stop_while_waiting_for_the_restore_lock_starts_nothing() {
    let case = Case::new("box_tools_lock_stop");
    let payload = tools_payload(&case, "k");
    let _held = held_lock(&case);
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(&[stub_dotnet(&case, 0)])));
    running.wait_for_stderr(WAITING);

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the wait fails the run: {outcome:?}");
    let said = stopped_line_for(field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    nothing_ran(&case, &payload, &outcome);
}

#[test]
fn a_client_gone_while_waiting_for_the_restore_lock_starts_nothing() {
    let case = Case::new("box_tools_lock_client_gone");
    let payload = tools_payload(&case, "k");
    let _held = held_lock(&case);
    let mut call = box_call(&case, &["box", "run"], &self::payload(&payload));
    call.env("PATH", path_for_run(&[stub_dotnet(&case, 0)]));

    let (running, stderr) = call.start_with_closable_stderr();
    running.wait_for_stderr(WAITING);
    stderr.close();
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    nothing_ran(&case, &payload, &outcome);
}

#[test]
fn a_killed_box_lets_the_next_restore_run() {
    let case = Case::new("box_tools_lock_killed_holder");
    let (first, second) = (tools_payload(&case, "a"), tools_payload(&case, "b"));
    // The two stubs are in folders of their own, named by their exit status; the holder's never gets to exit.
    let endless = path_for_run(&[stub_dotnet_running(&case, 7, &held_restore(&case.folder().join("never")))]);
    let passing = path_for_run(&[stub_dotnet(&case, 0)]);

    let holder = start_box_with_path(&case, &first, Some(&endless));
    holder.wait_for_stdout("spawned ");
    let waiter = start_box_with_path(&case, &second, Some(&passing));
    waiter.wait_for_stderr(WAITING);
    let killed = holder.kill();
    let waited = waiter.finish_read();

    restored_and_ran(&case, &second, &waited);
    assert!(!marker(&case, "a").exists(), "the killed box ran no command: {killed:?}");
}

#[test]
fn a_restore_whose_record_matches_takes_no_lock() {
    let case = Case::new("box_tools_lock_record_matches");
    let payload = tools_payload(&case, "k");
    fs::write(record(&payload), TOOLS_MANIFEST_HASH).expect("the record can be written");
    let _held = held_lock(&case);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub_dotnet(&case, 0)])));

    restored_and_ran(&case, &payload, &outcome);
    assert_eq!(counter_lines(&case), Vec::<String>::new(), "no dotnet started: {outcome:?}");
    assert_eq!(waits(&outcome), 0, "nothing was waited for: {outcome:?}");
}
