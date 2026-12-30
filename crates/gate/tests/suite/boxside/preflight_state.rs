//! What a preflight reports of the state it finds: a new, cold or warm work folder, the bare's auto gc, and the SDKs
//! dotnet lists.

use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::{Value, json};

use super::calls::{Folders, ReadBack, box_call, gate_box, git, lines, passed, path_with_git, payload};
use super::engine_fixtures::UNREACHED_PROBE_DRAIN_MS;
use super::fixtures::{command_record, field, hold_lock, pair_payload, pair_snapshot, renamed, run_box, snapshot};
use crate::support::{Case, FAKE_TOOL, Go, Outcome, allow_breakaway, box_payload, build_version, wait_until_closed};

#[test]
fn preflight_says_why_a_failing_dotnet_gives_no_sdks_line() {
    let case = Case::new("preflight_failing_dotnet");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(stub.join("dotnet.cmd"), "@exit /b 3\r\n").expect("the dotnet stub can be written");

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stdout.contains("gate: remote sdks"), "{outcome:?}");
    assert!(
        lines(&outcome.stdout).last().is_some_and(|line| line.starts_with("gate: remote boot ")),
        "{outcome:?}"
    );
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: remote could not read the SDK list: dotnet --list-sdks exited with status 3"),
        "{outcome:?}"
    );
}

#[test]
fn preflight_refuses_a_path_not_absolute_on_a_drive() {
    let case = Case::new("preflight_refuses_a_path_not_absolute_on_a_drive");
    let folders = Folders::new(&case);
    let newline = format!("{}\nx", folders.bare);
    let refused = [
        ("Bare", "-bare", folders.work.as_str()),
        ("Bare", newline.as_str(), folders.work.as_str()),
        ("Work", folders.bare.as_str(), r"remote\k"),
    ];
    for (key, bare, work) in refused {
        let value = if key == "Bare" { bare } else { work };

        let outcome = gate_box(&case, "preflight", &payload(&json!({"Bare": bare, "Work": work})), None);

        assert_eq!(outcome.code, Some(2), "{outcome:?}");
        assert_eq!(outcome.stdout, "", "{key} {value:?}");
        assert_eq!(
            outcome.stderr,
            format!("gate: box payload {key} is not an absolute path on a drive: {value:?}\n")
        );
        assert_eq!(case.folder_entries(), Vec::<String>::new(), "nothing is made for {key} {value:?}");
    }
}

#[test]
fn preflight_twice_creates_nothing_the_second_time() {
    let case = Case::new("preflight_twice_creates_nothing_the_second_time");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    let printed = passed(&outcome);
    assert!(!printed.iter().any(|line| line.starts_with("gate: remote created")), "{outcome:?}");
    assert_eq!(printed[0], format!("gate: remote version {}", build_version(&case)));
    assert_eq!(printed[1], "gate: remote warm none", "{outcome:?}");
    assert_eq!(printed[2], "gate: remote new work tree", "{outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "still no work folder: {outcome:?}");
    assert!(!Path::new(&format!("{}.lock", folders.work)).exists(), "still no work lock: {outcome:?}");
}

/// A folder only a preflight has seen is not made warm: a second preflight with no run between, as after a client
/// that fell back before its run call, still says the tree is new.
#[test]
fn a_second_preflight_with_no_run_between_still_says_new_work_tree() {
    let case = Case::new("preflight_new_until_a_run");
    let folders = Folders::new(&case);
    let new_tree = |printed: &[&str]| printed.iter().filter(|line| **line == "gate: remote new work tree").count();

    let first = gate_box(&case, "preflight", &folders.payload(), None);
    let second = gate_box(&case, "preflight", &folders.payload(), None);

    for outcome in [&first, &second] {
        assert_eq!(new_tree(&passed(outcome)), 1, "said once: {outcome:?}");
        assert!(said_cold(outcome), "right after the warm line: {outcome:?}");
    }
}

/// The `receive.autogc` the bare repository `bare` itself holds; the case fails when it holds none.
fn own_auto_gc(bare: &str) -> String {
    git(&[&format!("--git-dir={bare}"), "config", "--local", "--get-all", "receive.autogc"])
}

#[test]
fn preflight_turns_auto_gc_off_in_a_new_bare() {
    let case = Case::new("preflight_autogc_new");
    let folders = Folders::new(&case);

    passed(&gate_box(&case, "preflight", &folders.payload(), None));

    assert_eq!(own_auto_gc(&folders.bare), "false");
}

#[test]
fn preflight_turns_auto_gc_off_in_an_existing_bare() {
    let case = Case::new("preflight_autogc_existing");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));
    let git_dir = format!("--git-dir={}", folders.bare);
    for before in ["unset", "true", "no number or word git reads"] {
        if before == "unset" {
            git(&[&git_dir, "config", "--unset-all", "receive.autogc"]);
        } else {
            git(&[&git_dir, "config", "receive.autogc", before]);
        }

        let outcome = gate_box(&case, "preflight", &folders.payload(), None);

        let printed = passed(&outcome);
        assert!(
            printed[0].starts_with("gate: remote version "),
            "{before}: nothing is created: {outcome:?}"
        );
        assert_eq!(own_auto_gc(&folders.bare), "false", "{before}: {outcome:?}");
    }
}

#[test]
fn a_second_preflight_leaves_the_bare_s_config_unwritten() {
    let case = Case::new("preflight_autogc_unwritten");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));
    assert_eq!(own_auto_gc(&folders.bare), "false", "the first preflight set it");
    let config = Path::new(&folders.bare).join("config");
    let read = || {
        let written = fs::metadata(&config).and_then(|metadata| metadata.modified());
        (
            fs::read(&config).expect("the bare's config can be read"),
            written.expect("the config's last write can be read"),
        )
    };
    let before = read();

    passed(&gate_box(&case, "preflight", &folders.payload(), None));

    assert_eq!(read(), before);
}

/// A `config.lock` an ended git left in a whole bare repository keeps its config from being written: the preflight says
/// so on one line and passes, and the lock stays.
#[test]
fn a_preflight_beside_a_config_lock_in_the_bare_says_one_line_and_passes() {
    let case = Case::new("preflight_autogc_locked");
    let folders = Folders::new(&case);
    git(&["init", "--bare", "-q", &folders.bare]);
    let lock = Path::new(&folders.bare).join("config.lock");
    fs::write(&lock, "").expect("a git's lock can be left");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().filter(|line| line.starts_with("gate: ")).collect();
    assert_eq!(said.len(), 1, "one line: {outcome:?}");
    let why = said[0].strip_prefix("gate: remote bare k: cannot turn off git's own clean-up: ");
    assert!(why.is_some_and(|why| why.contains("could not lock config file")), "{outcome:?}");
    assert!(outcome.stdout.contains("gate: remote version "), "the preflight goes on: {outcome:?}");
    assert!(lock.is_file(), "the lock is left: {outcome:?}");
}

/// The folder `remote\work` of `folders`, where the key's lock `k.lock` lies, made.
fn made_work_root(folders: &Folders) -> PathBuf {
    let work_root = Path::new(&folders.work).parent().expect("a work folder has a folder").to_path_buf();
    fs::create_dir_all(&work_root).expect("the work root can be made");
    work_root
}

/// A preflight beside a work lock another process holds (a run, a prune) is the same as when the lock is free: it
/// writes nothing in the work folder, opens no lock and still says the tree is new, so the client raises the ceiling
/// of a cold run. The run after it is refused busy.
#[test]
fn a_preflight_whose_work_lock_is_held_writes_nothing_in_the_work_folder_and_says_it_is_new() {
    let case = Case::new("preflight_work_lock_held");
    let folders = Folders::new(&case);
    let held = hold_lock(&made_work_root(&folders), "k.lock");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    drop(held);
    let printed = passed(&outcome);
    assert!(printed.contains(&"gate: remote new work tree"), "{outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "nothing is made in the work folder: {outcome:?}");
    assert!(
        Path::new(&folders.bare).join("HEAD").is_file(),
        "the bare repository is still made: {outcome:?}"
    );
}

/// A folder where the key's lock goes means nothing to a preflight, which never opens the lock: it passes with no
/// line about the lock and makes nothing in the work folder. The run after it says why it cannot open the lock.
#[test]
fn a_preflight_whose_work_lock_is_a_folder_says_nothing_and_writes_nothing() {
    let case = Case::new("preflight_work_lock_folder");
    let folders = Folders::new(&case);
    fs::create_dir_all(made_work_root(&folders).join("k.lock")).expect("a folder can be made where the lock goes");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    passed(&outcome);
    assert!(!outcome.stderr.contains("lock"), "no line about the lock: {outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "nothing is made in the work folder: {outcome:?}");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let ran = run_box(&case, &payload);

    assert_eq!(ran.code, Some(1), "the run fails on the folder at the lock: {ran:?}");
    assert!(
        ran.stderr.contains("gate: remote could not open the work folder lock"),
        "the run says why: {ran:?}"
    );
}

/// The preflight's lines of `outcome`, a passed one, and whether it says the work folder is cold: the new work tree
/// line right after the warm line.
fn said_cold(outcome: &Outcome) -> bool {
    let printed = passed(outcome);
    let warm = printed.iter().position(|line| line.starts_with("gate: remote warm "));
    warm.and_then(|at| printed.get(at + 1)).copied() == Some("gate: remote new work tree")
}

#[test]
fn a_preflight_reports_a_work_folder_an_interrupted_command_left_as_cold() {
    let case = Case::new("preflight_interrupted_cold");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let warm = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(!said_cold(&warm), "a folder a clean run left is warm: {warm:?}");
    fs::write(command_record(&payload), "").expect("the record can be written");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "{cold:?}");
    assert!(command_record(&payload).exists(), "the preflight never clears: {cold:?}");
}

#[test]
fn a_preflight_reports_a_pair_s_first_run_as_cold() {
    let case = Case::new("preflight_pair_first_cold");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    let first = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(said_cold(&first), "a pair's work folder with no layout record yet: {first:?}");
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");

    let after = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(!said_cold(&after), "the run recorded the pair's layout: {after:?}");
}

#[test]
fn a_pair_whose_layout_record_names_another_layout_gets_the_cold_raise() {
    let case = Case::new("preflight_pair_relaid_cold");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let record = format!("{}.layout", field(&payload, "Work"));

    for other in ["pair other lib", "changing"] {
        fs::write(&record, other).expect("the layout record can be written");
        let cold = gate_box(&case, "preflight", &self::payload(&payload), None);
        assert!(said_cold(&cold), "a record of {other:?} has the run clear the whole folder: {cold:?}");
    }
}

#[test]
fn a_folder_at_the_command_record_s_name_gets_the_cold_raise() {
    let case = Case::new("preflight_record_folder_cold");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fs::create_dir(command_record(&payload)).expect("a folder can stand in for the record");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "a folder at the record's name has the run clear: {cold:?}");
}

#[test]
fn a_preflight_after_a_run_started_in_the_folder_says_it_is_warm() {
    let case = Case::new("preflight_after_a_run_warm");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let before = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(said_cold(&before), "no command has started in the folder yet: {before:?}");

    let ran = run_box(&case, &payload);

    assert_eq!(ran.code, Some(0), "{ran:?}");
    let text = fs::read_to_string(ran_record(&payload)).expect("the run wrote the ran record");
    assert!(text.parse::<Timestamp>().is_ok(), "the record holds the start's UTC time: {text:?}");
    let after = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(!said_cold(&after), "a command started in the folder: {after:?}");
}

#[test]
fn a_warm_up_leaves_the_folder_ran() {
    let case = Case::new("warm_up_leaves_ran");
    let mut payload = box_payload(&case, "k", &[]);
    payload.as_object_mut().expect("the payload is an object").remove("Command");
    payload["WarmCommands"] = json!([[FAKE_TOOL, "out", "warm"]]);
    payload["WarmHash"] = json!("5f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0");
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let warmed = run_box(&case, &payload);

    assert_eq!(warmed.code, Some(0), "{warmed:?}");
    assert!(ran_record(&payload).is_file(), "the warm-up's command wrote the ran record: {warmed:?}");
    let after = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(!said_cold(&after), "the run after a warm-up is not raised: {after:?}");
}

#[test]
fn a_single_payload_against_a_pair_recorded_folder_gets_the_cold_raise() {
    let case = Case::new("preflight_single_on_pair_cold");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fs::write(format!("{}.layout", field(&payload, "Work")), "pair app lib").expect("the layout record can be written");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "a run of one repo clears a pair's folder: {cold:?}");
}

#[test]
fn a_remade_tree_with_a_stale_ran_record_says_new_until_a_run_starts() {
    let case = Case::new("remade_tree_stale_ran");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let ran = ran_record(&payload);
    let stale = "2026-01-01T00:00:00.0000000Z";
    fs::write(&ran, stale).expect("the ran record can be written");
    fs::remove_dir_all(Path::new(field(&payload, "Work")).join(".git")).expect("the tree's .git can be removed");

    let first = gate_box(&case, "preflight", &self::payload(&payload), None);
    let second = gate_box(&case, "preflight", &self::payload(&payload), None);

    for outcome in [&first, &second] {
        assert!(said_cold(outcome), "no command has started in the remade tree: {outcome:?}");
    }
    assert_eq!(fs::read_to_string(&ran).expect("the preflight leaves the record"), stale);
    let again = run_box(&case, &renamed(&payload, 1));
    assert_eq!(again.code, Some(0), "the run makes the tree again: {again:?}");
    let text = fs::read_to_string(&ran).expect("the run's command wrote the record again");
    assert!(
        text != stale && text.parse::<Timestamp>().is_ok(),
        "a fresh record for the remade tree: {text:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_folder_at_the_ran_record_s_name_reads_as_new() {
    let case = Case::new("ran_record_folder_new");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    fs::create_dir(ran_record(&payload)).expect("a folder can stand in for the record");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "only a plain file counts as ran: {cold:?}");
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "the folder refuses no run: {ran:?}");
    fs::write(format!("{}.layout", field(&payload, "Work")), "changing").expect("the layout record can be written");
    let relaid = run_box(&case, &renamed(&payload, 1));
    assert_eq!(relaid.code, Some(0), "nor a run that clears the work folder: {relaid:?}");
    assert!(
        ran_record(&payload).is_file(),
        "the clear removed the folder and the command wrote the record: {relaid:?}"
    );
}

#[test]
fn a_relaid_folder_loses_its_ran_record() {
    let case = Case::new("relaid_loses_ran");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran_record(&payload).is_file(), "{ran:?}");
    fs::write(format!("{}.layout", field(&payload, "Work")), "changing").expect("the layout record can be written");
    // A command that never starts, so nothing writes the record again after the clear.
    let mut unstarted = renamed(&payload, 1);
    unstarted["Command"] = json!(["gate-suite-no-such-program"]);

    let relaid = run_box(&case, &unstarted);

    assert_eq!(relaid.code, Some(127), "{relaid:?}");
    assert!(!ran_record(&payload).exists(), "the clear removed the ran record: {relaid:?}");
    let after = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(said_cold(&after), "no command has started in the cleared folder: {after:?}");
}

/// A run of one repo readies its tree again when `origin` is missing, adding it again for the tree's own bare.
#[test]
fn box_run_repairs_a_missing_origin() {
    let case = Case::new("run_repairs_missing_origin");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    git(&["-C", work, "remote", "remove", "origin"]);

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(
        git(&["-C", work, "config", "--get", "remote.origin.url"]),
        field(&payload, "Bare"),
        "the run added the tree's origin again"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn preflight_sdks_line_from_dotnet() {
    let case = Case::new("preflight_sdks_line_from_dotnet");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("dotnet.cmd"),
        "@echo off\r\necho 8.0.404 [C:\\Program Files\\dotnet\\sdk]\r\necho 9.0.100 [C:\\Program Files\\dotnet\\sdk]\r\n",
    )
    .expect("the dotnet stub can be written");

    let mut command = box_call(
        &case,
        &[
            "box",
            "--test-dotnet-limit-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &folders.payload(),
    );
    command.env("PATH", path_with_git(&[stub]));
    let outcome = command.finish_read();

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks 8.0.404,9.0.100"), "{outcome:?}");
}

#[test]
fn preflight_sdks_none_without_dotnet() {
    let case = Case::new("preflight_sdks_none_without_dotnet");
    let folders = Folders::new(&case);

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[])));

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks none"), "{outcome:?}");
}

/// The builder's `dotnet --list-sdks` that never answers is ended with its job at the bound `--test-dotnet-limit-ms`
/// sets: the preflight says why it has no SDK list and still passes, and nothing the stub started is left running. Only
/// the bound ends the call, so no load changes what the preflight says.
#[test]
fn preflight_a_dotnet_that_does_not_answer_is_an_unreadable_sdk_list() {
    let case = Case::new("preflight_dotnet_hangs");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    let go = Go(case.folder().join("dotnet-go"));
    let held = case.folder().join("dotnet-held");
    let hang = format!(
        "@echo off\r\n\"{FAKE_TOOL}\" wait \"{}\" >\"{}\"\r\n",
        go.path().display(),
        held.display()
    );
    fs::write(stub.join("dotnet.cmd"), hang).expect("the dotnet stub can be written");
    let mut command = box_call(&case, &["box", "--test-dotnet-limit-ms", "1000", "preflight"], &folders.payload());
    command.env("PATH", path_with_git(&[stub]));

    let outcome = command.finish_read();

    // A stub that started holds its output file open until its job's kill ends it; one the kill came first never made it.
    if held.exists() {
        wait_until_closed(&held);
    }
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stdout.contains("gate: remote sdks"), "{outcome:?}");
    let unreadable = "gate: remote could not read the SDK list: dotnet --list-sdks did not answer in 1 s";
    assert!(outcome.stderr.lines().any(|line| line == unreadable), "{unreadable}: {outcome:?}");
}

/// The builder's `dotnet --list-sdks` runs in the system folder, not the folder `gate box` was started in: the stub
/// writes the folder it runs in.
#[test]
fn preflight_runs_dotnet_in_the_system_folder() {
    let case = Case::new("preflight_dotnet_folder");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    let ran_in = case.folder().join("dotnet-folder");
    let body = format!("@echo off\r\n>\"{}\" echo %CD%\r\necho 8.0.404 [C:\\stub]\r\n", ran_in.display());
    fs::write(stub.join("dotnet.cmd"), body).expect("the dotnet stub can be written");

    let mut command = box_call(
        &case,
        &[
            "box",
            "--test-dotnet-limit-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &folders.payload(),
    );
    command.env("PATH", path_with_git(&[stub]));
    let outcome = command.finish_read();

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks 8.0.404"), "{outcome:?}");
    let ran_in = fs::read_to_string(&ran_in).expect("the stub wrote the folder it ran in");
    let system = gate_win32::system_directory().expect("the system folder can be read");
    let system = system.to_string_lossy();
    assert!(
        ran_in.trim_end().eq_ignore_ascii_case(system.trim_end_matches('\\')),
        "{system}: {ran_in:?}"
    );
}

/// A `dotnet.cmd` in the folder `gate box` was started in, which no `PATH` folder names, is not run for the SDK list:
/// the preflight says it has none, and the stub leaves no mark.
#[test]
fn preflight_does_not_run_a_dotnet_in_its_working_folder() {
    let case = Case::new("preflight_dotnet_in_working_folder");
    let folders = Folders::new(&case);
    let marker = case.folder().join("dotnet-ran");
    let decoy = format!("@echo off\r\n>\"{}\" echo ran\r\necho 997.0.100 [C:\\decoy]\r\n", marker.display());
    fs::write(case.folder().join("dotnet.cmd"), decoy).expect("the dotnet in the working folder can be written");

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[])));

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks none"), "{outcome:?}");
    assert!(!marker.exists(), "the dotnet.cmd in the working folder ran");
}

/// The ran record of the work folder of `payload`, `{Work}.ran`.
fn ran_record(payload: &Value) -> PathBuf {
    PathBuf::from(format!("{}.ran", field(payload, "Work")))
}
