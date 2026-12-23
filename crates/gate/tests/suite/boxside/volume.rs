//! `gate box volume`: whether the builder's work volume answers a write, and the kernel event that stands while one is
//! stuck. A case stands in for a stuck volume by parking the check's write until a file exists.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gate_win32::{NamedEvent, NamedMutex};
use gate_wire::WEDGED_LINE;
use serde_json::{Value, json};

use super::{BoxCall, ReadBack, box_call, payload, refused_line};
use crate::support::{Case, FAKE_TOOL, Outcome, box_payload, build_version, shown};

const ANSWERS: &str = "gate: remote volume answers";
const STUCK: &str = "gate: remote volume stuck: a write has not returned for 20 s";

/// The case's builder root, made empty.
fn root_of(case: &Case) -> PathBuf {
    let root = case.folder().join("remote");
    fs::create_dir_all(&root).expect("the root can be made");
    root
}

/// `gate box volume` of the root `root` with `seams` before the verb, not started.
fn check(case: &Case, root: &Path, seams: &[&str]) -> BoxCall {
    let mut args = vec!["box"];
    args.extend_from_slice(seams);
    args.push("volume");
    box_call(case, &args, &payload(&json!({ "Root": shown(root) })))
}

/// `gate box preflight` of `request`, run to its end.
fn preflight(case: &Case, request: &Value) -> Outcome {
    box_call(case, &["box", "preflight"], &payload(request)).finish_read()
}

/// The name of the stuck event of the work root `root`, as the box derives it: from the root's text alone.
fn event_name(root: &Path) -> String {
    let hash = gate_state::root_hash(&gate_state::normalize_root(&shown(root)));
    format!(r"Local\gate-volume-stuck-{hash}")
}

/// Whether the stuck event of the root `root` exists; the handle that found it is closed again.
fn event_stands(root: &Path) -> bool {
    NamedEvent::open_existing(&event_name(root))
        .expect("the event can be looked for")
        .is_some()
}

/// How many entries the folder `folder` holds.
fn entries(folder: &Path) -> usize {
    fs::read_dir(folder).expect("the folder can be listed").count()
}

#[test]
fn a_volume_that_answers_a_write_is_said_and_leaves_no_file_and_no_event() {
    let case = Case::new("a_volume_that_answers_a_write_is_said_and_leaves_no_file_and_no_event");
    let root = root_of(&case);
    // No Windows process has the pid 1, so this is never the check's own file.
    let leftover = root.join("volume-check-1");
    fs::write(&leftover, "left").expect("a leftover can be written");

    let outcome = check(&case, &root, &[]).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{ANSWERS}\n"), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(leftover.exists(), "another check's file is left alone");
    assert_eq!(entries(&root), 1, "the check's own file is gone");
    assert!(!event_stands(&root), "no event stands");
}

#[test]
fn a_write_that_does_not_return_is_said_stuck_and_its_event_lives_until_it_returns() {
    let case = Case::new("a_write_that_does_not_return_is_said_stuck_and_its_event_lives_until_it_returns");
    let root = root_of(&case);
    let park = case.folder().join("go");
    let seams = ["--test-volume-park", &shown(&park), "--test-volume-window-ms", "200"];

    let stuck = check(&case, &root, &seams).start();
    stuck.wait_for_stdout(STUCK);
    assert!(event_stands(&root), "the event stands once the line is said");
    fs::write(&park, "").expect("the write can be let go");
    let outcome = stuck.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{STUCK}\n"), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(!event_stands(&root), "the event goes with the write");
    assert_eq!(entries(&root), 0, "the late write leaves no file");
}

#[test]
fn a_second_check_beside_a_stuck_one_answers_at_once_and_writes_nothing() {
    let case = Case::new("a_second_check_beside_a_stuck_one_answers_at_once_and_writes_nothing");
    let root = root_of(&case);
    let (first_park, second_park) = (case.folder().join("first"), case.folder().join("second"));
    let first_seams = ["--test-volume-park", &shown(&first_park), "--test-volume-window-ms", "200"];

    let first = check(&case, &root, &first_seams).start();
    first.wait_until("the first check's write parks", || case.folder().join("first.parked").exists());
    first.wait_for_stdout(STUCK);
    let second = check(&case, &root, &["--test-volume-park", &shown(&second_park)]).finish_read();
    let stands = event_stands(&root);
    let second_parked = case.folder().join("second.parked").exists();
    fs::write(&first_park, "").expect("the first write can be let go");
    let first = first.finish_read();

    assert_eq!(second.code, Some(75), "{second:?}");
    assert_eq!(second.stdout, format!("{STUCK}\n"), "{second:?}");
    assert_eq!(second.stderr, "", "{second:?}");
    assert!(stands, "the first check's event outlives the second check");
    assert!(!second_parked, "the second check started no write");
    assert_eq!(first.code, Some(0), "{first:?}");
}

#[test]
fn a_root_that_cannot_be_written_is_an_answer() {
    let case = Case::new("a_root_that_cannot_be_written_is_an_answer");
    let root = case.folder().join("missing");

    let outcome = check(&case, &root, &[]).finish_read();

    // ERROR_PATH_NOT_FOUND.
    let error = io::Error::from_raw_os_error(3);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{ANSWERS} ({error})\n"), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(!root.exists(), "the check makes no root");
    assert!(!event_stands(&root), "an error raises no event");
}

#[test]
fn a_preflight_beside_a_stuck_volume_refuses_wedged_and_makes_nothing() {
    let case = Case::new("a_preflight_beside_a_stuck_volume_refuses_wedged_and_makes_nothing");
    let payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let root = case.folder().join("remote");
    assert!(!root.exists(), "the root starts absent");
    let event = NamedEvent::create(&event_name(&root)).expect("the stuck event can be made");

    let refused = preflight(&case, &payload);

    assert_eq!(refused.code, Some(75), "{refused:?}");
    assert_eq!(refused.stdout, format!("gate: remote version {}\n", build_version(&case)), "{refused:?}");
    assert_eq!(
        refused.stderr,
        format!("{}\n{WEDGED_LINE}\n", refused_line(&payload, "wedged")),
        "{refused:?}"
    );
    assert!(!root.exists(), "the refused preflight makes nothing on the work volume");

    drop(event);
    let passed = preflight(&case, &payload);
    assert_eq!(passed.code, Some(0), "{passed:?}");
}

#[test]
fn a_preflight_that_cannot_look_for_the_stuck_event_says_so_and_passes() {
    let case = Case::new("a_preflight_that_cannot_look_for_the_stuck_event_says_so_and_passes");
    let payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let root = case.folder().join("remote");
    let _look_alike = NamedMutex::open(&event_name(&root)).expect("the mutex takes the event's name");

    let passed = preflight(&case, &payload);

    assert_eq!(passed.code, Some(0), "{passed:?}");
    let errors: Vec<&str> = passed.stderr.lines().collect();
    assert_eq!(errors.len(), 1, "one line on stderr: {passed:?}");
    assert!(errors[0].starts_with("gate: remote cannot look for the event "), "{passed:?}");
}

#[test]
fn a_wedged_preflight_with_no_nonce_says_wedged_line_without_a_tag() {
    let case = Case::new("a_wedged_preflight_with_no_nonce_says_wedged_line_without_a_tag");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    payload.as_object_mut().expect("the payload is an object").remove("Nonce");
    let root = case.folder().join("remote");
    let _event = NamedEvent::create(&event_name(&root)).expect("the stuck event can be made");

    let refused = preflight(&case, &payload);

    assert_eq!(refused.code, Some(75), "{refused:?}");
    assert_eq!(refused.stdout, format!("gate: remote version {}\n", build_version(&case)), "{refused:?}");
    assert_eq!(refused.stderr, format!("{WEDGED_LINE}\n"), "the line alone, with no tag: {refused:?}");
    assert!(!root.exists(), "the refused preflight makes nothing on the work volume");
}
