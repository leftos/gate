//! The work folder's lock: waited for, refused as busy, and stamped when taken and released.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

use super::calls::{ReadBack, box_call, gate_box, passed, payload};
use super::fixtures::{
    BARE_BEAT, WAITING_FOR_K, beating_call, field, held_work_lock, let_go, modified, refused_line, renamed, run_box, run_box_trying_once,
    said_starting, snapshot, start_box,
};
use crate::support::{Case, FAKE_TOOL, box_payload, shown, wait_until_closed};

/// How the line of a box that took the work folder `k` after such a wait begins, before the seconds it waited.
const TOOK_K: &str = "gate: remote took work folder k after ";

/// A run that finds its work folder held says it waits, beats while it does, and runs once the folder is let go,
/// saying that it took it.
#[test]
fn a_run_behind_a_held_work_lock_waits_then_runs() {
    let case = Case::new("box_run_waits_for_the_folder");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let held = held_work_lock(&payload);

    let running = beating_call(&case, "run", &payload).start();
    running.wait_for_stderr(WAITING_FOR_K);
    running.wait_for_stderr(BARE_BEAT);
    drop(held);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker.exists(), "the command ran: {outcome:?}");
    assert_eq!(said_starting(&outcome, WAITING_FOR_K), 1, "the wait is said once: {outcome:?}");
    assert_eq!(said_starting(&outcome, TOOK_K), 1, "the take is said once: {outcome:?}");
}

#[test]
fn a_client_gone_while_waiting_for_the_work_folder_starts_nothing() {
    let case = Case::new("box_run_wait_client_gone");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let _held = held_work_lock(&payload);

    let (running, stderr) = box_call(&case, &["box", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stderr(WAITING_FOR_K);
    stderr.close();
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(!marker.exists(), "the command never ran: {outcome:?}");
}

#[test]
fn box_run_a_second_run_on_a_held_lock_is_busy() {
    let case = Case::new("box_run_busy");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut held = box_payload(&case, "k", &[FAKE_TOOL, "err", "started", "wait", &go_word]);
    snapshot(&case, &mut held, &[("a.txt", "a\n")]);
    let first = start_box(&case, &held);
    first.wait_for_stderr("started");

    let second = run_box_trying_once(&case, &renamed(&held, 1));

    assert_eq!(second.code, Some(75), "{second:?}");
    assert_eq!(second.stdout, "");
    assert_eq!(
        second.stderr,
        format!("{}\ngate: remote work folder k is busy\n", refused_line(&renamed(&held, 1), "busy"))
    );
    let_go(&go);
    let outcome = first.finish_read();
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    wait_until_closed(Path::new(field(&held, "Lock")));
}

/// Makes the work folder lock of `payload` a plain file last written two days back; that time.
fn lock_written_long_ago(payload: &Value) -> SystemTime {
    let lock = Path::new(field(payload, "Lock"));
    fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
    let long_ago = SystemTime::now() - Duration::from_hours(48);
    let file = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)
        .expect("the lock can be made");
    file.set_modified(long_ago).expect("the lock's last write can be set");
    long_ago
}

/// A run writes the lock's last-write time when it takes the lock and again when it lets it go, so the lock ends no
/// older than what the command wrote.
#[test]
fn a_run_stamps_the_work_lock_when_it_takes_and_releases_it() {
    let case = Case::new("box_run_lock_stamped");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let long_ago = lock_written_long_ago(&payload);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let lock = modified(Path::new(field(&payload, "Lock")));
    assert!(lock > long_ago, "the lock was stamped: {outcome:?}");
    assert!(lock >= modified(&marker), "the lock was stamped as the run let it go: {outcome:?}");
}

/// An inputs call takes the lock as a run does, and stamps it.
#[test]
fn an_inputs_call_stamps_the_work_lock() {
    let case = Case::new("box_inputs_lock_stamped");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    payload["Step"] = json!("diff");
    passed(&gate_box(&case, "preflight", &self::payload(&payload), None));
    let long_ago = lock_written_long_ago(&payload);

    let (running, mut stdin) = box_call(&case, &["box", "inputs"], &self::payload(&payload)).start_with_stdin();
    stdin.write_all(b"{\"files\":{}}\n").expect("the manifest can be sent");
    drop(stdin);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        modified(Path::new(field(&payload, "Lock"))) > long_ago,
        "the lock was stamped: {outcome:?}"
    );
}
