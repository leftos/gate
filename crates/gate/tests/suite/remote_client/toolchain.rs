//! The tool manifest checked against the builder's tools, and a builder low on disk.

use std::ffi::OsString;
use std::path::PathBuf;

use gate_router::repo_name;
use serde_json::{Value, json};
use std::fs;

use super::client::{Tuned, client_case, client_gate_tuned, finish_with_pid, own};
use super::repo::{HOST, write};
use super::toolchains::{BUILDER_SDK, MANIFEST, a_toolchain_refusal, a_toolchain_served, box_path_with_tools, listing, mismatch_of};
use crate::support::{ANSWERING, Case, FAKE_TOOL, Go, Outcome, git, log_texts, shown, ssh_steps, wait_until_closed, write_remote_json};

/// A routed run of the case `case` whose builder's preflight is given the box seams `seams` after [`ANSWERING`]: the
/// run's outcome and its release line.
fn low_disk_run(case: &Case, seams: &str) -> (Outcome, Value) {
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let preflight_seams = format!("{ANSWERING} {seams}");
    let tuned = Tuned {
        preflight_seams: &preflight_seams,
        ..Tuned::default()
    };
    let (pid, outcome) = finish_with_pid(client_gate_tuned(case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));
    let release = own(case, pid)
        .into_iter()
        .find(|event| event["event"] == "release")
        .expect("the run journalled its release");
    (outcome, release)
}

/// The box seams of a builder with 50 GiB free of 1000 GiB, under its low mark of 200 GiB.
const LOW_SPACE: &str = "--test-box-space 53687091200:1073741824000";

/// The low-disk lines a run said on its console.
fn low_disk_lines(outcome: &Outcome) -> Vec<&str> {
    outcome.stderr.lines().filter(|line| line.contains(" is low on disk: ")).collect()
}

#[test]
fn a_builder_low_on_disk_that_started_its_prune_is_said_and_journalled() {
    let case = client_case("client-low-disk-started");
    let record = case.folder().join("prune-start.record");
    let seams = format!("{LOW_SPACE} --test-box-prune-start record:{}", shown(&record));

    let (outcome, release) = low_disk_run(&case, &seams);

    assert_eq!(outcome.code, Some(0), "the run goes on: {outcome:?}");
    assert_eq!(
        low_disk_lines(&outcome),
        [format!(
            "gate: remote {HOST} is low on disk: 50 GiB free of 1000 GiB; the builder is pruning"
        )],
        "{outcome:?}"
    );
    assert_eq!(
        release["lowDisk"],
        json!({"builder": HOST, "freeGiB": 50, "prune": "started"}),
        "{release}"
    );
    assert_eq!(
        fs::read_to_string(&record).expect("the start is recorded"),
        "start\n",
        "the prune is started once"
    );
}

#[test]
fn a_builder_low_on_disk_whose_prune_did_not_start_says_why_and_journals_it() {
    let seams = format!("{LOW_SPACE} --test-box-prune-start fail:the-scheduler-is-away");

    let (outcome, release) = low_disk_run(&client_case("client-low-disk-failed"), &seams);

    assert_eq!(outcome.code, Some(0), "the run goes on: {outcome:?}");
    assert_eq!(
        low_disk_lines(&outcome),
        [format!(
            "gate: remote {HOST} is low on disk: 50 GiB free of 1000 GiB; its prune did not start: the-scheduler-is-away"
        )],
        "{outcome:?}"
    );
    assert_eq!(
        release["lowDisk"],
        json!({"builder": HOST, "freeGiB": 50, "prune": "failed"}),
        "{release}"
    );
}

#[test]
fn a_builder_that_says_no_free_or_prune_line_says_nothing_of_its_disk() {
    let (outcome, release) = low_disk_run(&client_case("client-low-disk-older-box"), "");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(low_disk_lines(&outcome), Vec::<&str>::new(), "{outcome:?}");
    assert!(release.get("lowDisk").is_none(), "{release}");
}

/// A builder that finds no tool the manifest declares is refused `parity`, though the tree is no .NET tree, which the
/// SDK check skips.
#[test]
fn a_tool_the_builder_lacks_is_refused_parity_in_a_tree_that_is_not_dotnet() {
    let case = client_case("client-tool-missing");
    write(&case, MANIFEST, "[tools]\npnpm = \"10\"\n");
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &["pnpm"]);

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "pnpm 10.0.0 or later", "none")], None);
}

#[test]
fn a_builder_without_the_uv_the_manifest_declares_is_refused_parity() {
    let case = client_case("client-uv-missing");
    write(&case, MANIFEST, "[tools]\nuv = \"0.9\"\n");
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &["uv"]);

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "uv 0.9.0 or later", "none")], None);
}

#[test]
fn a_tool_older_than_the_manifest_s_minimum_is_refused_parity() {
    let case = client_case("client-tool-too-old");
    write(&case, MANIFEST, "[tools]\ncargo-nextest = \"0.9.100\"\n");
    let nextest = "echo cargo-nextest 0.9.80 (abc 2026-01-01)\r\n";
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[("cargo-nextest", nextest)], &[]);

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "cargo-nextest 0.9.100 or later", "0.9.80")], None);
}

/// The SDK's mismatch line comes first, then each tool's in the manifest's order, not the names', then one parity line.
#[test]
fn the_sdk_s_mismatch_line_comes_before_the_tools_in_the_manifest_s_order() {
    let case = client_case("client-tool-order");
    write(&case, "global.json", r#"{"sdk": {"version": "999.0.0"}}"#);
    write(&case, "src/App/App.csproj", "<Project />\n");
    write(&case, MANIFEST, "[tools]\npnpm = \"10\"\ncargo-nextest = \"0.9.100\"\n");
    let nextest = "echo cargo-nextest 0.9.80 (abc 2026-01-01)\r\n";
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[("cargo-nextest", nextest)], &["pnpm"]);

    a_toolchain_refusal(
        &case,
        &box_path,
        &[
            mismatch_of(&case, ".NET SDK 999.0.0 (rollForward patch)", BUILDER_SDK),
            mismatch_of(&case, "pnpm 10.0.0 or later", "none"),
            mismatch_of(&case, "cargo-nextest 0.9.100 or later", "0.9.80"),
        ],
        None,
    );
}

#[test]
fn a_tool_the_builder_serves_goes_remote() {
    let case = client_case("client-tool-served");
    write(&case, MANIFEST, "[tools]\ncargo-nextest = \"0.9.100\"\npnpm = \"\"\n");
    let nextest = "echo cargo-nextest 0.9.148 (abc 2026-10-07)\r\n";
    let tools = [("cargo-nextest", nextest), ("pnpm", "echo 10.0.0\r\n")];
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &tools, &[]);

    let outcome = a_toolchain_served(&case, &box_path, ANSWERING, None);

    assert!(!outcome.stderr.contains("did not probe"), "{outcome:?}");
}

/// What the builder's own `rustc` answers in a rust pin case.
const BUILDER_RUSTC: &str = "echo rustc 1.99.1 (abc 2026-10-01)\r\n";

/// A case named `name` whose repo needs rust 1.100 and whose `rust-toolchain.toml` pins `channel`, and the `PATH` of
/// a builder whose own rust is 1.99.1.
fn rust_pin_case(name: &str, channel: &str) -> (Case, OsString) {
    let case = client_case(name);
    write(&case, MANIFEST, "[tools]\nrust = \"1.100\"\n");
    write(&case, "rust-toolchain.toml", &format!("[toolchain]\nchannel = \"{channel}\"\n"));
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[("rustc", BUILDER_RUSTC)], &[]);
    (case, box_path)
}

/// A rust older than the manifest's minimum serves a repo whose own toolchain file pins one that reaches it, as rustup
/// installs that one when the command runs.
#[test]
fn a_repo_whose_toolchain_file_pins_a_newer_rust_than_the_builder_s_routes() {
    let (case, box_path) = rust_pin_case("client-rust-pin-newer", "1.100.0");

    a_toolchain_served(&case, &box_path, ANSWERING, None);
}

/// A `rust-toolchain` counts before the `rust-toolchain.toml` beside it, as rustup prefers it, and may hold the bare
/// version.
#[test]
fn a_repo_whose_rust_toolchain_file_pins_a_newer_rust_routes_before_its_toml_one() {
    let (case, box_path) = rust_pin_case("client-rust-pin-legacy", "1.98.1");
    write(&case, "rust-toolchain", "1.100.0\n");

    a_toolchain_served(&case, &box_path, ANSWERING, None);
}

#[test]
fn a_repo_whose_toolchain_file_pins_an_older_rust_than_it_needs_runs_here() {
    let (case, box_path) = rust_pin_case("client-rust-pin-older", "1.98.1");

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "rust 1.100.0 or later", "1.99.1")], None);
}

/// A tool the builder found but whose version it could not read is not checked against its minimum: it is skipped with
/// its line, and the run goes remote.
#[test]
fn a_tool_found_with_no_readable_version_is_skipped_with_its_line() {
    let case = client_case("client-tool-present");
    write(&case, MANIFEST, "[tools]\npnpm = \"10\"\n");
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[("pnpm", "echo pnpm, no version here\r\n")], &[]);

    let outcome = a_toolchain_served(&case, &box_path, ANSWERING, None);

    let skipped = "gate: builder did not probe pnpm: found, version not readable; not checking it";
    assert!(outcome.stderr.lines().any(|line| line == skipped), "{skipped}: {outcome:?}");
}

/// A builder whose SDK list cannot be read says no sdks line, which skips the SDK check; its tools are still checked.
#[test]
fn a_builder_with_no_sdks_line_still_has_its_tools_checked() {
    let case = client_case("client-tool-no-sdks");
    write(&case, "src/App/App.csproj", "<Project />\n");
    write(&case, MANIFEST, "[tools]\npnpm = \"10\"\n");
    let box_path = box_path_with_tools(&case, "exit /b 3\r\n", &[], &["pnpm"]);

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "pnpm 10.0.0 or later", "none")], None);
}

/// Each tool the run cannot check is skipped with its line, and the run goes remote: a bad entry, a tool the builder's
/// probe does not answer for in its 1 s bound, an unknown name, and a name that is no tool name at all. Only the
/// probe's bound ends the hanging one, and no other line waits on a probe, so no load changes what the run says.
#[test]
fn each_tool_the_run_cannot_check_is_skipped_with_its_line_and_the_run_goes_remote() {
    let case = client_case("client-tool-skipped");
    write(
        &case,
        MANIFEST,
        "[tools]\nffmpeg = \"x\"\nnode = \"24\"\nnodejs = \"24\"\n\"No de\" = \"1\"\n",
    );
    let go = Go(case.folder().join("ssh").join("node-go"));
    let held = case.folder().join("ssh").join("node-held");
    let hang = format!("\"{FAKE_TOOL}\" wait \"{}\" >\"{}\"\r\n", go.path().display(), held.display());
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[("node", hang.as_str())], &[]);

    let outcome = a_toolchain_served(&case, &box_path, "--test-probe-limit-ms 1000 --test-dotnet-limit-ms 3600000", None);

    let skipped = [
        "gate: .gate/toolchain.toml: tools.ffmpeg is not a version: \"x\"; skipping it",
        "gate: builder did not probe node: no answer in 1 s; not checking it",
        "gate: .gate/toolchain.toml names unknown tool nodejs; skipping it",
        "gate: .gate/toolchain.toml names unknown tool \"No de\"; skipping it",
    ];
    let said: Vec<&str> = outcome
        .stderr
        .lines()
        .filter(|line| line.starts_with("gate: .gate/toolchain.toml") || line.starts_with("gate: builder did not probe "))
        .collect();
    assert_eq!(said, skipped, "{outcome:?}");
    // A stub that started holds its output file open until its job's kill ends it; one the kill came first never made it.
    if held.exists() {
        wait_until_closed(&held);
    }
}

/// A manifest that is not TOML is skipped whole with its line, and the run goes remote.
#[test]
fn an_unreadable_manifest_is_skipped_with_its_line_and_the_run_goes_remote() {
    let case = client_case("client-tool-unreadable");
    write(&case, MANIFEST, "[tools\npnpm = \"10\"\n");
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);

    let outcome = a_toolchain_served(&case, &box_path, ANSWERING, None);

    let said: Vec<&str> = outcome
        .stderr
        .lines()
        .filter(|line| line.starts_with("gate: .gate/toolchain.toml"))
        .collect();
    assert!(
        said.len() == 1 && said[0].starts_with("gate: .gate/toolchain.toml: line 1, column ") && said[0].ends_with("; skipping it"),
        "{outcome:?}"
    );
}

/// The manifest is found at the repo root whatever the letter case of its folder and file names.
#[test]
fn a_manifest_named_in_another_case_is_read() {
    let case = client_case("client-tool-manifest-case");
    write(&case, ".Gate/Toolchain.TOML", "[tools]\npnpm = \"10\"\n");
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &["pnpm"]);

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "pnpm 10.0.0 or later", "none")], None);
}

/// The manifest is read from the snapshot, which carries the worktree's uncommitted edits: the committed manifest
/// declares nothing, the edit a tool the builder lacks.
#[test]
fn an_uncommitted_manifest_edit_is_read() {
    let case = client_case("client-tool-uncommitted");
    write(&case, MANIFEST, "[tools]\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "no tools"]);
    write(&case, MANIFEST, "[tools]\npnpm = \"10\"\n");
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &["pnpm"]);

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "pnpm 10.0.0 or later", "none")], None);
}

/// Makes a declarations folder under the case's LOCALAPPDATA holding each `(name, text)` of `files`, and writes the
/// routing file [`client_case`] writes, naming that folder for the case's repo; the folder.
fn declarations_folder(case: &Case, files: &[(&str, &str)]) -> PathBuf {
    let folder = case.local_app_data().join("declarations");
    fs::create_dir_all(&folder).expect("the declarations folder can be made");
    for (name, text) in files {
        fs::write(folder.join(name), text).expect("a declaration file can be written");
    }
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: [] },
        "declarations": { &repo: folder.to_string_lossy() },
    });
    write_remote_json(case, &routing.to_string());
    folder
}

/// A snapshot whose tree has no manifest reads the copy in the declarations folder, which feeds parity as a tree's
/// does, and the log says where it was read from.
#[test]
fn a_manifest_in_the_declarations_folder_is_read_when_the_tree_has_none() {
    let case = client_case("client-tool-declared");
    let folder = declarations_folder(&case, &[("toolchain.toml", "[tools]\npnpm = \"10\"\n")]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &["pnpm"]);

    let outcome = a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "pnpm 10.0.0 or later", "none")], None);

    let read = format!("gate: .gate/toolchain.toml read from {}", folder.join("toolchain.toml").display());
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|line| line == read), "{read}: {log}");
    assert!(!outcome.stderr.contains("read from"), "the line is the log's alone: {outcome:?}");
}

/// The tree's own manifest wins: the declarations folder's copy, which declares a tool the builder lacks, is not read,
/// and the log alone notes the copy the tree's manifest shadows.
#[test]
fn the_tree_s_manifest_wins_over_the_declarations_folder() {
    let case = client_case("client-tool-declared-tree-wins");
    write(&case, MANIFEST, "[tools]\n");
    let folder = declarations_folder(&case, &[("toolchain.toml", "[tools]\npnpm = \"10\"\n")]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &["pnpm"]);

    let outcome = a_toolchain_served(&case, &box_path, ANSWERING, None);

    let log = log_texts(&case.folder().join("out.log"));
    assert!(!log.contains("read from"), "{log}");
    let note = format!("gate: .gate/toolchain.toml shadows {}", folder.join("toolchain.toml").display());
    assert!(log.lines().any(|line| line == note), "{note}: {log}");
    assert!(!outcome.stderr.contains("shadows"), "the note is the log's alone: {outcome:?}");
}

/// A snapshot whose `.gate` is a file has no manifest of its own, yet reads no declarations folder: the repo's `.gate`
/// answers for it.
#[test]
fn a_snapshot_whose_gate_is_a_file_reads_no_declarations_folder() {
    let case = client_case("client-tool-declared-gate-file");
    write(&case, ".gate", "not a folder\n");
    declarations_folder(&case, &[("toolchain.toml", "[tools]\npnpm = \"10\"\n")]);
    let marker = case.folder().join("pnpm-probed");
    let pnpm = format!(">\"{}\" echo ran\r\necho 10.0.0\r\n", marker.display());
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[("pnpm", &pnpm)], &["pnpm"]);

    a_toolchain_served(&case, &box_path, ANSWERING, None);

    let log = log_texts(&case.folder().join("out.log"));
    assert!(!log.contains("read from"), "{log}");
    assert!(
        !marker.exists(),
        "the builder was asked for pnpm, which only the declarations folder's copy declares"
    );
}

/// A copy in the declarations folder that is not TOML is skipped whole with its line, naming its full path, and the run
/// goes remote.
#[test]
fn an_unreadable_manifest_in_the_declarations_folder_is_skipped_with_its_path() {
    let case = client_case("client-tool-declared-unreadable");
    let folder = declarations_folder(&case, &[("toolchain.toml", "[tools\npnpm = \"10\"\n")]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);

    let outcome = a_toolchain_served(&case, &box_path, ANSWERING, None);

    let start = format!("gate: {}: line 1, column ", folder.join("toolchain.toml").display());
    let said: Vec<&str> = outcome.stderr.lines().filter(|line| line.contains("toolchain.toml")).collect();
    assert!(
        said.len() == 1 && said[0].starts_with(&start) && said[0].ends_with("; skipping it"),
        "{start}: {outcome:?}"
    );
}
