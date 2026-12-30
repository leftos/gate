//! What a run clears from its work folder before the command: a broken venv, and what a stopped run wrote.

use std::fs;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::json;
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::calls::{ReadBack, box_call, gate_box, lines, payload};
use super::fixtures::{
    HALF_WRITTEN, command_record, field, killed_mid_write, pair_payload, pair_snapshot, pair_tree, ran_next, renamed, run_box, snapshot, start_box,
};
use crate::support::{Case, FAKE_TOOL, Outcome, box_payload, junction, wait_until_closed};

/// The line the box says before it clears what an interrupted command left.
const CLEARING: &str = "gate: remote clearing what an interrupted command left in the work folder";

#[test]
fn box_run_after_a_clean_run_clears_nothing() {
    let case = Case::new("box_run_after_clean");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\kept.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(!command_record(&payload).exists(), "a clean end removes the record: {first:?}");

    let second = run_box(&case, &ran_next(&payload));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        Path::new(field(&payload, "Work")).join(r"bin\kept.txt").exists(),
        "what a passed command wrote stays: {second:?}"
    );
    assert!(!second.stderr.contains("interrupted command"), "no clearing line: {second:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The line a run of one repo says once it removed its tree's broken `.venv`.
const VENV_CLEARED: &str = "gate: remote cleared a broken .venv in .";

/// Lays the work folder of a run of `case` out with a first run, its `.venv` ignored, then has `plant` make what the
/// second run finds at the tree's `.venv`; the second run's outcome, its command passed, and the work folder.
fn venv_run(case: &Case, plant: impl FnOnce(&Path)) -> (Outcome, PathBuf) {
    venv_run_of(case, &[(".gitignore", ".venv\n"), ("a.txt", "a\n")], plant)
}

/// [`venv_run`] of a snapshot of `files`.
fn venv_run_of(case: &Case, files: &[(&str, &str)], plant: impl FnOnce(&Path)) -> (Outcome, PathBuf) {
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(case, &mut payload, files);
    let first = run_box(case, &payload);
    assert_eq!(first.code, Some(0), "the run that lays the work folder out: {first:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    plant(&work.join(".venv"));
    let second = run_box(case, &renamed(&payload, 1));
    assert_eq!(second.code, Some(0), "the command runs: {second:?}");
    assert!(second.stdout.contains("ran"), "{second:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
    (second, work)
}

/// Makes the folder `venv` as a cut-short venv creation leaves it: its `Lib\site-packages` with a file in it and an
/// empty `Scripts`.
fn half_made_venv(venv: &Path) {
    fs::create_dir_all(venv.join(r"Lib\site-packages")).expect("the venv's packages folder can be made");
    fs::write(venv.join(r"Lib\site-packages\x.py"), "x\n").expect("a package file can be written");
    fs::create_dir_all(venv.join("Scripts")).expect("the venv's Scripts folder can be made");
}

#[test]
fn box_run_clears_a_venv_without_its_pyvenv_cfg_before_the_command() {
    let case = Case::new("box_run_venv_no_cfg");

    let (second, work) = venv_run(&case, half_made_venv);

    assert!(!work.join(".venv").exists(), "the broken .venv is removed: {second:?}");
    assert!(lines(&second.stderr).contains(&VENV_CLEARED), "{second:?}");
}

#[test]
fn box_run_clears_a_venv_whose_pyvenv_cfg_has_no_python_exe() {
    let case = Case::new("box_run_venv_no_python");

    let (second, work) = venv_run(&case, |venv| {
        half_made_venv(venv);
        fs::write(venv.join("pyvenv.cfg"), "home = C:\\Python\n").expect("the pyvenv.cfg can be written");
    });

    assert!(!work.join(".venv").exists(), "the venv with no interpreter is removed: {second:?}");
    assert!(lines(&second.stderr).contains(&VENV_CLEARED), "{second:?}");
}

#[test]
fn box_run_keeps_a_venv_with_its_pyvenv_cfg_and_python_exe() {
    let case = Case::new("box_run_venv_healthy");

    let (second, work) = venv_run(&case, |venv| {
        half_made_venv(venv);
        fs::write(venv.join("pyvenv.cfg"), "home = C:\\Python\n").expect("the pyvenv.cfg can be written");
        fs::write(venv.join(r"Scripts\python.exe"), "MZ").expect("the python.exe can be written");
    });

    assert!(
        work.join(r".venv\Scripts\python.exe").exists(),
        "a healthy .venv is untouched: {second:?}"
    );
    assert!(work.join(r".venv\Lib\site-packages\x.py").exists(), "{second:?}");
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_keeps_a_wsl_made_venv_with_its_pyvenv_cfg_and_bin_python() {
    let case = Case::new("box_run_venv_wsl");

    let (second, work) = venv_run(&case, |venv| {
        fs::create_dir_all(venv.join("bin")).expect("the venv's bin folder can be made");
        fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").expect("the pyvenv.cfg can be written");
        fs::write(venv.join(r"bin\python"), "ELF").expect("the interpreter can be written");
    });

    assert!(work.join(r".venv\bin\python").exists(), "a venv WSL made is whole: {second:?}");
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_keeps_a_broken_venv_under_which_git_tracks_a_file() {
    let case = Case::new("box_run_venv_tracked");

    let (second, work) = venv_run_of(&case, &[("a.txt", "a\n"), (".venv/keep.txt", "k\n")], |_| {});

    assert!(work.join(r".venv\keep.txt").exists(), "a .venv holding a tracked file stays: {second:?}");
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_says_a_broken_venv_it_cannot_remove_and_runs_the_command() {
    let case = Case::new("box_run_venv_held");
    let mut held = None;

    let (second, work) = venv_run(&case, |venv| {
        half_made_venv(venv);
        // Held without delete sharing, so the removal fails on it.
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(venv.join(r"Lib\site-packages\x.py"))
            .expect("the package file can be held");
        held = Some(file);
    });

    drop(held);
    assert!(
        lines(&second.stderr)
            .iter()
            .any(|line| line.starts_with("gate: remote could not clear the broken .venv in .: ")),
        "{second:?}"
    );
    assert!(work.join(r".venv\Lib\site-packages\x.py").exists(), "{second:?}");
}

#[test]
fn box_run_with_a_pair_names_the_sibling_whose_broken_venv_it_cleared() {
    let case = Case::new("box_run_venv_pair");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n"), (".gitignore", ".venv\n")];
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", lib)]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "the run that lays the work folder out: {first:?}");
    let venv = Path::new(&pair_tree(&payload, "lib")).join(".venv");
    half_made_venv(&venv);

    let second = run_box(&case, &renamed(&payload, 1));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(!venv.exists(), "{second:?}");
    assert!(
        lines(&second.stderr).contains(&"gate: remote cleared a broken .venv in lib"),
        "{second:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_neither_follows_nor_removes_a_junction_named_venv() {
    let case = Case::new("box_run_venv_junction");
    let elsewhere = case.folder().join("elsewhere");
    half_made_venv(&elsewhere);

    let (second, work) = venv_run(&case, |venv| junction(venv, &elsewhere));

    assert!(fs::symlink_metadata(work.join(".venv")).is_ok(), "the junction stays: {second:?}");
    assert!(
        elsewhere.join(r"Lib\site-packages\x.py").exists(),
        "what it leads to is untouched: {second:?}"
    );
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_after_a_stopped_run_clears_what_it_wrote() {
    let case = Case::new("box_run_after_stop");
    let mut payload = box_payload(
        &case,
        "k",
        &[FAKE_TOOL, "write", HALF_WRITTEN, "{", "err", "mid-write", "sleep", "600000"],
    );
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    // The command's own line, not the box's start marker, so the stop lands once the command has written.
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "the stop ended the command: {outcome:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    assert!(work.join(HALF_WRITTEN).exists(), "the stopped command left its file");
    assert!(command_record(&payload).exists(), "a stopped command leaves its record");
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(
        !work.join(HALF_WRITTEN).exists(),
        "the next run removes what the stopped command wrote: {next:?}"
    );
    let said = lines(&next.stderr);
    assert!(said.contains(&CLEARING), "{next:?}");
    // The count takes in the files the stopped run's own checkout wrote within the clear's slack, which come back with
    // the next checkout.
    let cleared =
        Regex::new(r"^gate: remote cleared [1-9]\d* file\(s\) an interrupted command left in the work folder$").expect("the pattern compiles");
    assert!(said.iter().any(|line| cleared.is_match(line)), "{next:?}");
    assert!(
        !command_record(&payload).exists(),
        "the clear and the clean run remove the record: {next:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_after_a_stopped_run_spares_the_folders_its_payload_names() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_run_after_stop_spared");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "write",
            SPARED,
            "log",
            "write",
            HALF_WRITTEN,
            "{",
            "err",
            "mid-write",
            "sleep",
            "600000",
        ],
    );
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n.tmp/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "the stop ended the command: {outcome:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    assert!(
        work.join(SPARED).exists() && work.join(HALF_WRITTEN).exists(),
        "the stopped command left both files"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(work.join(SPARED).exists(), "the spared folder's file survives the clear: {next:?}");
    assert!(!work.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {next:?}");
    assert!(lines(&next.stderr).contains(&CLEARING), "{next:?}");
    assert!(
        !command_record(&payload).exists(),
        "the clear and the clean run remove the record: {next:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A routed run that sends inputs calls the inputs verb before its run, so that verb's layout runs the clear after the
/// stopped run, sparing what its own payload names; the run after it finds nothing left to clear.
#[test]
fn box_run_after_a_stopped_run_spares_the_folders_an_inputs_call_names() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_run_after_stop_inputs_spared");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "write",
            SPARED,
            "log",
            "write",
            HALF_WRITTEN,
            "{",
            "err",
            "mid-write",
            "sleep",
            "600000",
        ],
    );
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n.tmp/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(running.finish_read().code, Some(124), "the stop ended the command");
    let work = PathBuf::from(field(&payload, "Work"));
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let mut inputs = ran_next(&payload);
    inputs["Step"] = json!("diff");
    let (calling, mut stdin) = box_call(&case, &["box", "inputs"], &self::payload(&inputs)).start_with_stdin();
    stdin.write_all(b"{\"files\":{}}\n").expect("the manifest can be sent");
    drop(stdin);
    let inputs_call = calling.finish_read();

    assert_eq!(inputs_call.code, Some(0), "{inputs_call:?}");
    assert!(
        lines(&inputs_call.stderr).contains(&CLEARING),
        "the inputs verb clears first: {inputs_call:?}"
    );
    assert!(
        work.join(SPARED).exists(),
        "the spared folder's file survives the inputs verb's clear: {inputs_call:?}"
    );
    assert!(!work.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {inputs_call:?}");
    assert!(!command_record(&payload).exists(), "the clear removes the record: {inputs_call:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &renamed(&ran_next(&payload), 3));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!lines(&next.stderr).contains(&CLEARING), "nothing is left to clear: {next:?}");
    assert!(work.join(SPARED).exists(), "the spared file survives the run: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// An LFS call lays the work folder out under its lock as the inputs verb does, so when it is the first verb after a
/// stopped run, its layout runs the clear, sparing what its own payload names.
#[test]
fn box_lfs_after_a_stopped_run_spares_the_folders_its_payload_names() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_lfs_after_stop_spared");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "write",
            SPARED,
            "log",
            "write",
            HALF_WRITTEN,
            "{",
            "err",
            "mid-write",
            "sleep",
            "600000",
        ],
    );
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n.tmp/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(running.finish_read().code, Some(124), "the stop ended the command");
    let work = PathBuf::from(field(&payload, "Work"));
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let mut lfs = ran_next(&payload);
    lfs["Step"] = json!("diff");
    let (calling, mut stdin) = box_call(&case, &["box", "lfs"], &self::payload(&lfs)).start_with_stdin();
    // An empty manifest: the diff needs no object, and its layout still runs first.
    stdin.write_all(b"\n").expect("the manifest can be sent");
    drop(stdin);
    let lfs_call = calling.finish_read();

    assert_eq!(lfs_call.code, Some(0), "{lfs_call:?}");
    assert!(lines(&lfs_call.stderr).contains(&CLEARING), "the LFS verb clears first: {lfs_call:?}");
    assert!(
        work.join(SPARED).exists(),
        "the spared folder's file survives the LFS verb's clear: {lfs_call:?}"
    );
    assert!(!work.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {lfs_call:?}");
    assert!(!command_record(&payload).exists(), "the clear removes the record: {lfs_call:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// On a pair run the spare list names folders below the main repo's tree alone: the same folder in a sibling's tree is
/// cleared like any other file the stopped command wrote.
#[test]
fn box_run_of_a_pair_spares_only_the_main_tree_s_folder() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_run_pair_spared");
    let sibling_spared = format!(r"..\lib\{SPARED}");
    let command = [
        FAKE_TOOL,
        "write",
        SPARED,
        "log",
        "write",
        &sibling_spared,
        "log",
        "write",
        HALF_WRITTEN,
        "{",
        "err",
        "mid-write",
        "sleep",
        "600000",
    ];
    let mut payload = pair_payload(&case, &["lib"], &command);
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    let ignored = ".gitignore";
    pair_snapshot(
        &case,
        &mut payload,
        &[(ignored, "bin/\n.tmp/\n"), ("a.txt", "a\n")],
        &[("lib", &[(ignored, ".tmp/\n"), ("b.txt", "b\n")])],
    );
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(running.finish_read().code, Some(124), "the stop ended the command");
    let (main, lib) = (PathBuf::from(pair_tree(&payload, "app")), PathBuf::from(pair_tree(&payload, "lib")));
    assert!(
        main.join(SPARED).exists() && lib.join(SPARED).exists() && main.join(HALF_WRITTEN).exists(),
        "the stopped command left every file"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(lines(&next.stderr).contains(&CLEARING), "{next:?}");
    assert!(main.join(SPARED).exists(), "the main tree's spared folder survives: {next:?}");
    assert!(!lib.join(SPARED).exists(), "the sibling's folder of the same name is cleared: {next:?}");
    assert!(!main.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_clear_never_enters_a_junction_or_git() {
    let case = Case::new("box_run_clear_junction_git");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "laid"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\nsub/\nlinked/\n"), ("a.txt", "a\n")]);
    let work = killed_mid_write(&case, &payload);
    let outside = case.folder().join("outside");
    fs::create_dir_all(&outside).expect("the folder outside can be made");
    fs::write(outside.join("fresh.txt"), "x").expect("a fresh file outside can be written");
    junction(&work.join("linked"), &outside);
    fs::write(work.join(r".git\fresh-canary"), "x").expect("a fresh file in .git can be written");
    fs::create_dir_all(work.join("sub")).expect("a subfolder can be made");
    fs::write(work.join(r"sub\.git"), "x").expect("a fresh .git file can be written");

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!work.join(HALF_WRITTEN).exists(), "the clear ran: {next:?}");
    assert!(outside.join("fresh.txt").exists(), "nothing behind the junction is removed: {next:?}");
    assert!(fs::symlink_metadata(work.join("linked")).is_ok(), "the junction stays: {next:?}");
    assert!(work.join(r".git\fresh-canary").exists(), "nothing in .git is removed: {next:?}");
    assert!(work.join(r"sub\.git").exists(), "a .git file at any depth is skipped: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_clear_that_cannot_remove_a_file_refuses_with_layout() {
    let case = Case::new("box_run_clear_refuses");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "laid"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let work = killed_mid_write(&case, &payload);
    // Read sharing alone: no delete sharing, so the clear cannot remove it while it is held.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1)
        .open(work.join(HALF_WRITTEN))
        .expect("the half-written file can be held");

    let next = ran_next(&payload);
    let outcome = run_box(&case, &next);
    drop(held);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let refusal = format!(
        "gate: remote could not clear what an interrupted command left in the work folder: {}: ",
        work.join(HALF_WRITTEN).display()
    );
    assert!(said.iter().any(|line| line.starts_with(&refusal)), "{refusal:?} in {outcome:?}");
    let tag = format!("gate-remote-refused: {} layout", field(&next, "Nonce"));
    assert!(said.contains(&tag.as_str()), "{outcome:?}");
    // The layout line does not say the path and the error again.
    let not_routed = |line: &&str| {
        line.starts_with("gate: not routed: the builder could not clear ")
            && line.ends_with("'s work folder: what an interrupted command left in it could not be cleared")
    };
    assert!(said.iter().any(not_routed), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran"), "the command never ran: {outcome:?}");
    assert!(
        command_record(&payload).exists(),
        "a clear that did not finish keeps the record: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}
