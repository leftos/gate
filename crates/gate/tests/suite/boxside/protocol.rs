//! The box's protocol: the version line, the usage and request errors every verb exits 2 with, and the refusal of a box
//! image its user may write.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::thread;

use serde_json::json;

use super::calls::{BOX_USAGE, Folders, ReadBack, bare_box_call, bare_box_command, box_call, gate_box, lines, passed, payload};
use super::fixtures::inflight_payload;
use crate::support::{Case, Outcome, box_payload, build_version, finish, start_with_stdin};

#[test]
fn preflight_version_line_is_the_build_version() {
    let case = Case::new("preflight_version_line_is_the_build_version");
    let folders = Folders::new(&case);
    let version = build_version(&case);

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    assert!(
        passed(&outcome).contains(&format!("gate: remote version {version}").as_str()),
        "{outcome:?}"
    );
}

#[test]
fn box_usage_and_payload_errors_exit_2() {
    let case = Case::new("box_usage_and_payload_errors_exit_2");
    let folders = Folders::new(&case);
    let shapes: [&[&str]; 4] = [
        &["box"],
        &["box", "launch", "--stdin"],
        &["box", "preflight"],
        &["box", "preflight", "e30="],
    ];
    for args in shapes {
        let outcome = finish(bare_box_command(&case, args));

        assert_eq!(outcome.code, Some(2), "{args:?}");
        assert_eq!(outcome.stdout, "", "{args:?}");
        assert_eq!(outcome.stderr, BOX_USAGE, "{args:?}: the box usage alone");
    }

    let not_an_object = bare_box_call(&case, &["box", "preflight"], &payload(&json!(["Bare", "Work"]))).finish_read();
    assert_eq!(not_an_object.code, Some(2));
    assert_eq!(not_an_object.stdout, "");
    assert_eq!(not_an_object.stderr, "gate: box payload is not base64 JSON: the JSON is not an object\n");

    let lacking = bare_box_call(&case, &["box", "preflight"], &payload(&json!({"Bare": folders.bare}))).finish_read();
    assert_eq!(lacking.code, Some(2));
    assert_eq!(lacking.stdout, "");
    assert_eq!(lacking.stderr, "gate: box payload lacks Work\n");
    assert!(!Path::new(&folders.bare).exists(), "nothing is made for a payload the box refuses");

    assert!(!case.run(&["--help"]).stdout.contains("box"), "gate box is hidden from the usage");
}

#[test]
fn a_box_call_without_a_request_on_stdin_is_a_usage_error() {
    let case = Case::new("box_request_missing");
    let folders = Folders::new(&case);

    let (running, stdin) = start_with_stdin(bare_box_command(&case, &["box", "preflight", "--stdin"]));
    drop(stdin);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, "gate: the box request is missing on standard input\n");
    assert!(!Path::new(&folders.bare).exists(), "nothing is made without a request");
}

/// The most bytes the box reads of its request line: 16 MiB.
const REQUEST_LIMIT: usize = 16 * 1024 * 1024;

#[test]
fn a_box_request_over_the_cap_is_a_usage_error() {
    let case = Case::new("box_request_over_cap");

    let (running, mut stdin) = start_with_stdin(bare_box_command(&case, &["box", "preflight", "--stdin"]));
    // The box stops reading at the cap and exits, so the write is a thread's: the case waits on the box, not the write,
    // which fails once the box has gone or ends in the pipe and the box's own buffer; either way the box said its line.
    let writer = thread::spawn(move || drop(stdin.write_all(&vec![b'A'; REQUEST_LIMIT + 1])));
    let outcome = running.finish_read();
    writer.join().expect("the writer thread ends");

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "gate: the box request on standard input reaches 16 MiB without a newline\n"
    );
}

#[test]
fn a_box_request_that_is_not_base64_json_is_a_usage_error() {
    let case = Case::new("box_request_not_base64");

    for request in ["not-base64!", ""] {
        let outcome = bare_box_call(&case, &["box", "preflight"], request).finish_read();

        assert_eq!(outcome.code, Some(2), "{request:?}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{request:?}: {outcome:?}");
        assert!(
            outcome.stderr.starts_with("gate: box payload is not base64 JSON: "),
            "{request:?}: {outcome:?}"
        );
        assert_eq!(lines(&outcome.stderr).len(), 1, "{request:?}: {outcome:?}");
    }
}

#[test]
fn every_box_verb_reads_its_request_from_stdin() {
    let case = Case::new("box_request_every_verb");
    let folders = Folders::new(&case);
    let request = folders.payload();

    let preflight = box_call(&case, &["box", "preflight"], &request).finish_read();
    assert_eq!(preflight.code, Some(0), "{preflight:?}");
    assert!(Path::new(&folders.bare).exists(), "the preflight made the bare repository: {preflight:?}");

    let run = payload(&box_payload(&case, "k", &[]));
    let stop = box_call(&case, &["box", "stop"], &run).finish_read();
    assert_eq!(stop.code, Some(0), "no job to stop is no failure: {stop:?}");
    assert_eq!((stop.stdout.as_str(), stop.stderr.as_str()), ("", ""), "{stop:?}");

    let boot = box_call(&case, &["box", "boot"], &payload(&json!({}))).finish_read();
    assert_eq!(boot.code, Some(0), "{boot:?}");
    assert!(boot.stdout.starts_with("gate: remote boot "), "{boot:?}");

    let outputs = box_call(&case, &["box", "outputs"], &run).finish_read();
    assert_eq!(outputs.code, Some(2), "the request reached the verb, which wants a Name: {outputs:?}");
    assert_eq!(outputs.stderr, "gate: box payload lacks Name\n");

    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let inflight = box_call(&case, &["box", "inflight"], &inflight_payload(&root)).finish_read();
    assert_eq!(inflight.code, Some(0), "{inflight:?}");
    assert_eq!(inflight.stdout, "gate: remote in flight 0\n", "{inflight:?}");
}

/// `gate box` with `args` after `box` and `GATE_TEST_BOX_TRUST=check`, run to its end with its stdin left open and
/// empty, so a box that read it would never end.
fn box_judging_its_image(case: &Case, args: &[&str]) -> Outcome {
    let mut words = vec!["box"];
    words.extend_from_slice(args);
    let mut command = bare_box_command(case, &words);
    command.env("GATE_TEST_BOX_TRUST", "check");
    let (running, stdin) = start_with_stdin(command);
    let outcome = running.finish_read();
    drop(stdin);
    outcome
}

#[test]
fn a_box_whose_own_image_this_user_owns_refuses_every_verb() {
    let case = Case::new("box_image_untrusted");
    let gate = Path::new(env!("CARGO_BIN_EXE_gate"));
    let prefix = "gate: the builder's gate install is not trusted: ";

    for args in [&["preflight", "--stdin"][..], &["--test-box-register", "ok", "register-desktop"][..]] {
        let outcome = box_judging_its_image(&case, args);

        assert_eq!(outcome.code, Some(1), "{args:?}: {outcome:?}");
        // The preflight says its version line first, so a PC client of another version falls back on the version rather
        // than a bare status 1; every other verb says nothing on stdout.
        let version = format!("gate: remote version {}\n", build_version(&case));
        let expected = if args[0] == "preflight" { version.as_str() } else { "" };
        assert_eq!(outcome.stdout, expected, "{args:?}: {outcome:?}");
        let line = outcome.stderr.strip_suffix('\n').unwrap_or(&outcome.stderr);
        assert!(!line.contains('\n'), "one line: {args:?}: {outcome:?}");
        let why = line.strip_prefix(prefix).map(str::to_lowercase);
        // The object at fault is gate.exe itself or a folder above it, named by its final path.
        let named = why.is_some_and(|why| {
            gate.ancestors()
                .any(|object| why.starts_with(&format!("{} ", object.display()).to_lowercase()))
        });
        assert!(named, "the refusal names the gate or a folder above it: {args:?}: {outcome:?}");
    }
}

/// The preflight's install refusal says its version line first, so a PC client of another version falls back on the
/// version rather than a bare status 1.
#[test]
fn the_preflights_install_refusal_says_the_version_line_first() {
    let case = Case::new("box_preflight_install_version_first");

    let outcome = box_judging_its_image(&case, &["preflight", "--stdin"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("gate: remote version {}\n", build_version(&case)), "{outcome:?}");
    assert!(
        outcome.stderr.starts_with("gate: the builder's gate install is not trusted: "),
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr.lines().count(), 1, "one install line after the version line: {outcome:?}");
}
