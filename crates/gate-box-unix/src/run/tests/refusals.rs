//! The cases of a run refused before its command: what this builder does not build, a malformed request, and inputs that do not match.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

use gate_inputs::hash::sha256_of;
use gate_wire::{Refusal, escaped, refused_line};
use serde_json::json;

use crate::console::{Output, RecordingSink, Stream};
use crate::files;
use crate::heartbeat::Periods;
use crate::run::readying::inputs_matched;
use crate::run::{REFUSED_STATUS, Request, Unready};

use super::{
    Case, DIGEST, KEY, NO_FILES, NONCE, after_checkout, assert_refused, decoded, fed, free_watches, outputs_case, outputs_said, ran, run_fed,
    stderr_of, unbuilt_layout, whole_run,
};

#[test]
fn a_desktop_run_is_refused_desktop() {
    let case = Case::new("desktop");
    let desktop = json!({ "Desktop": true, "DesktopWait": 60 });
    assert_refused(&case, &desktop, Refusal::Desktop, "gate: remote Desktop is not built on this builder");
}

#[test]
fn a_bad_run_lock_name_or_a_run_lock_without_its_wait_is_a_usage_line_and_takes_no_work_lock() {
    let case = Case::new("run-lock-usage");
    let commit = "a".repeat(40);
    for (extra, line) in [
        (
            json!({ "RunLock": "Mac", "RunLockWait": 60 }),
            "gate: box payload RunLock is not a lock name: Mac",
        ),
        (json!({ "RunLock": "mac-signing" }), "gate: box payload RunLock comes with RunLockWait"),
    ] {
        let (status, said) = ran(&case.json(&commit, &extra));
        assert_eq!(status, 2, "{line}: {said:?}");
        assert_eq!(said, [line]);
        assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
    }
}

#[test]
fn a_lock_run_whose_repo_or_pc_is_not_a_text_is_a_usage_line() {
    let case = Case::new("run-lock-repo-pc");
    let commit = "a".repeat(40);
    for key in ["Repo", "Pc"] {
        let mut extra = json!({ "RunLock": "mac-signing", "RunLockWait": 60 });
        extra[key] = json!(5);
        let json = case.json(&commit, &extra);
        let payload = decoded(&json);
        let line = match key {
            "Repo" => payload.repo().map(drop).expect_err("a number is no Repo"),
            _ => payload.pc().map(drop).expect_err("a number is no Pc"),
        };
        let (status, said) = ran(&json);
        assert_eq!(status, 2, "{key}: {said:?}");
        assert_eq!(said, [line]);
        assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
    }
}

#[test]
fn a_lock_wait_with_no_pump_beats_at_the_heartbeat_period() {
    let periods = Periods {
        heartbeat: Duration::from_millis(1234),
        ..Periods::default()
    };
    let total = Duration::from_secs(60);
    let unpumped = super::lock_bound(false, periods, total);
    assert_eq!(unpumped.beat, Some(periods.heartbeat), "no pump: the wait beats itself");
    assert_eq!(unpumped.total, total);
    assert_eq!(super::lock_bound(true, periods, total).beat, None, "a pump beats instead");
}

#[test]
fn a_commit_stage_run_is_refused_layout() {
    let case = Case::new("commit-stage");
    let stage = json!({ "CommitStage": true, "Head": "c".repeat(40) });
    assert_refused(&case, &stage, Refusal::Layout, &unbuilt_layout("CommitStage"));
}

/// The `inputs` refusal of `why`: its tag, then the inputs line.
fn inputs_refusal(why: &str) -> [String; 2] {
    [
        refused_line(NONCE, Refusal::Inputs),
        format!("gate: remote inputs of work folder {KEY} are not the ones sent: {}", escaped(why)),
    ]
}

impl Case {
    /// Writes `files` in the laid-out work folder as installed inputs, and their record sealed with [`DIGEST`].
    fn inputs_installed(&self, files: &[(&str, &str)]) {
        let mut recorded = serde_json::Map::new();
        for (path, text) in files {
            let full = format!("{}/{path}", self.work());
            fs::write(&full, text).expect("the input is written");
            let metadata = fs::metadata(&full).expect("the input is looked at");
            let file = json!({
                "size": metadata.len(),
                "sha256": sha256_of(text.as_bytes()).expect("the input hashes").0,
                "modified": metadata.mtime() * 1_000_000_000 + metadata.mtime_nsec(),
                "id": format!("{}-{}", metadata.dev(), metadata.ino()),
            });
            recorded.insert((*path).to_owned(), file);
        }
        let record = json!({ "digest": DIGEST, "files": recorded }).to_string();
        fs::write(format!("{}.inputs", self.work()), record).expect("the inputs record is written");
    }

    /// The tree's exclude file, `None` when there is none.
    fn exclude_text(&self) -> Option<String> {
        fs::read_to_string(format!("{}/.git/info/exclude", self.work())).ok()
    }
}

#[test]
fn an_inputs_digest_is_refused_inputs() {
    let case = Case::new("inputs");
    let commit = case.snapshot(&[("a.txt", "a\n")]);

    let (status, said) = ran(&case.json(&commit, &json!({ "InputsDigest": DIGEST })));

    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, inputs_refusal(&format!("{}.inputs does not exist", case.work())));
    assert!(Path::new(&format!("{}/.git", case.work())).is_dir(), "the work folder is laid out first");
}

#[test]
fn a_matching_inputs_record_lets_the_run_start_its_command_and_its_input_outlives_the_checkout() {
    let case = Case::new("inputs-matched");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    case.inputs_installed(&[("in.txt", "input\n")]);
    let mut json = case.commanded(&commit, &["/bin/sh", "-c", "cat in.txt"]);
    json["InputsDigest"] = json!(DIGEST);

    let (status, said) = whole_run(&json);

    assert_eq!(status, 0, "{said:?}");
    let out: Vec<&str> = said
        .iter()
        .filter(|(stream, _)| *stream == Stream::Out)
        .map(|(_, line)| line.as_str())
        .collect();
    assert_eq!(out, ["input"], "{said:?}");
    assert_eq!(case.exclude_text().as_deref(), Some("/in.txt\n"));
}

#[test]
fn a_changed_input_refuses_the_run_inputs_and_never_starts_its_command() {
    let case = Case::new("inputs-changed");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    case.inputs_installed(&[("in.txt", "input\n")]);
    fs::write(format!("{}/in.txt", case.work()), "changed input\n").expect("the input changes");
    let marker = case.base.with_file_name("started");
    let mut json = case.commanded(&commit, &["/bin/sh", "-c", &format!("touch '{}'", marker.display())]);
    json["InputsDigest"] = json!(DIGEST);

    let (status, said) = whole_run(&json);

    let lines: Vec<String> = said.into_iter().map(|(_, line)| line).collect();
    assert_eq!(status, REFUSED_STATUS, "{lines:?}");
    assert_eq!(lines, inputs_refusal("the input in.txt is not the copy installed"));
    assert!(!marker.exists(), "the command never started");
}

#[test]
fn a_run_without_an_inputs_digest_leaves_the_exclude_file_alone() {
    let case = Case::new("inputs-none");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    case.inputs_installed(&[("in.txt", "input\n")]);
    let before = case.exclude_text();

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.exclude_text(), before, "the exclude file is as the layout left it");
}

#[test]
fn a_work_lock_lost_before_the_inputs_check_writes_no_exclude_file_and_fails_the_run() {
    let case = Case::new("inputs-lock-lost");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    case.inputs_installed(&[("in.txt", "input\n")]);
    let exclude = format!("{}/.git/info/exclude", case.work());
    fs::write(&exclude, "before\n").expect("the exclude file is written");
    let payload = decoded(&case.json(&commit, &json!({ "InputsDigest": DIGEST })));
    let request = Request::read(&payload).expect("the request reads");
    let lock = files::held_for_test(Path::new(&case.lock()));
    fs::remove_file(case.lock())
        .and_then(|()| fs::write(case.lock(), ""))
        .expect("another file takes the lock's name");
    let output = Output::new(RecordingSink::default());

    let checked = inputs_matched(&request, &lock, &output);

    assert!(matches!(checked, Err(Unready::Ended(1))), "{:?}", output.sink().said());
    assert_eq!(
        stderr_of(&output),
        [format!(
            "gate: remote could not write {exclude}: the work folder lock {} is no longer held",
            case.lock()
        )]
    );
    assert_eq!(case.exclude_text().as_deref(), Some("before\n"), "no exclude file is written");
}

#[test]
fn a_folder_at_the_exclude_file_s_name_is_moved_aside_said_and_the_run_goes_on() {
    let case = Case::new("inputs-moved");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    case.inputs_installed(&[("in.txt", "input\n")]);
    let exclude = format!("{}/.git/info/exclude", case.work());
    if Path::new(&exclude).exists() {
        fs::remove_file(&exclude).expect("the exclude file is removed");
    }
    fs::create_dir_all(&exclude).expect("a folder takes the exclude file's name");

    let (status, said) = ran(&case.json(&commit, &json!({ "InputsDigest": DIGEST })));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(
        said.first(),
        Some(&format!("gate: remote moved aside the folder {exclude} to {exclude}.gate-moved-1")),
        "{said:?}"
    );
    assert_eq!(after_checkout(said.get(1..).unwrap_or_default()), Vec::<String>::new());
    assert_eq!(case.exclude_text().as_deref(), Some("/in.txt\n"));
}

#[test]
fn a_pair_s_matching_inputs_record_writes_each_tree_s_exclude_file_and_lets_the_run_start() {
    let case = Case::new("inputs-pair-matched");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    case.inputs_installed(&[("lib/x.txt", "sibling input\n"), ("repo/in.txt", "input\n")]);

    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({ "InputsDigest": DIGEST })));

    assert_eq!(status, 0, "{said:?}");
    let exclude = |tree: &str| fs::read_to_string(format!("{}/.git/info/exclude", case.tree(tree))).ok();
    assert_eq!(exclude("repo").as_deref(), Some("/in.txt\n"), "the leaf's lists only its own");
    assert_eq!(exclude("lib").as_deref(), Some("/x.txt\n"), "the sibling's lists only its own");
}

#[test]
fn the_inputs_check_runs_after_a_layout_change_cleared_the_record() {
    let case = Case::new("inputs-relaid");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    case.laid_out(&main);
    case.inputs_installed(&[]);

    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({ "InputsDigest": DIGEST })));

    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, inputs_refusal(&format!("{}.inputs does not exist", case.work())));
    assert_eq!(case.layout_record(), "pair repo lib");
}

#[test]
fn a_sent_digest_is_refused_sent() {
    let case = Case::new("sent");
    let sent = json!({ "SentDigest": DIGEST });
    assert_refused(&case, &sent, Refusal::Sent, "gate: remote SentDigest is not built on this builder");
}

#[test]
fn a_command_named_like_a_package_manager_but_not_one_restores_nothing() {
    for (name, command) in [("pnpm-helper", ["pnpm-helper"]), ("npmrc-check", ["./npmrc-check"])] {
        let case = Case::new(&format!("not-packages-{name}"));
        let payload = decoded(&case.json(&"a".repeat(40), &json!({ "Command": command })));
        let request = Request::read(&payload).expect("the request reads");

        assert!(request.unbuilt.is_none(), "{command:?} is not refused");
        let work = Path::new(request.tree());
        // Every path a lockfile and every folder a folder: only a manager's command could lead to an install.
        let found = crate::packages::lockfile_for(&request.command, work, work, &|_| Ok(true), &|_| Ok(true));
        assert!(matches!(found, Ok(None)), "{command:?} is no package manager's");
    }
}

#[test]
fn a_warm_up_is_refused_layout() {
    let case = Case::new("warm-up");
    let warm = json!({ "Command": null, "WarmCommands": [["true"]], "WarmHash": DIGEST, "Timeout": 60 });
    assert_refused(&case, &warm, Refusal::Layout, &unbuilt_layout("WarmCommands"));
}

#[test]
fn outputs_or_outputs_full_are_taken() {
    let (case, commit) = outputs_case("outputs-taken");
    let (status, said) = run_fed(
        &case.outputs_json(&commit, "true", &json!(["bin/**"])),
        &mut fed(NO_FILES),
        &free_watches(),
    );
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(outputs_said(&said), ["gate-remote-outputs: 0"], "{said:?}");

    let full = case.json(&commit, &json!({ "OutputsFull": true }));
    let (status, said) = run_fed(&full, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 0, "{said:?}");
    assert!(outputs_said(&said).is_empty(), "no globs bring nothing: {said:?}");
}
