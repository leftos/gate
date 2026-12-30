//! The pnpm install before a run's command.

use std::fs;
use std::path::Path;

use gate_win32::OpenedJob;
use regex::Regex;
use serde_json::{Value, json};

use super::calls::{ReadBack, gate_box, lines, path_for_run, payload};
use super::engine_fixtures::{ENGINE_ENV_NAME, STALE_ENGINE_ENV, engine_env};
use super::fixtures::{
    TOOLS_MANIFEST, TOOLS_MANIFEST_PATH, after_checkout, field, has_ref, held_restore, let_go, push_snapshot, refused_line, renamed,
    restricted_dacl_line, run_box_with_path, snapshot, spawned_pid, stopped_line_for, stub_dotnet, stub_dotnet_running, wait_until_gone,
};
use super::inputs;
use super::stubs::{
    NODE_MODULES_IGNORED, PNPM_LOCKFILE, PNPM_LOCKFILE_PATH, command_call, install_call, installs, packages_record, path_for_pnpm, pnpm_box,
    pnpm_calls, said_took, stub_git, stub_pnpm,
};
use crate::support::{Case, FAKE_TOOL, Outcome, box_payload, junction, shown, wait_until, wait_until_closed};

/// Whether `outcome` said the pnpm install's elapsed line, ending in `tail` after the seconds.
fn said_install_took(outcome: &Outcome, tail: &str) -> bool {
    said_took(outcome, "pnpm", tail)
}

#[test]
fn box_run_installs_pnpm_packages_before_a_pnpm_command() {
    let case = Case::new("box_run_pnpm_install");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(
        &case,
        &mut payload,
        &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let stub = stub_pnpm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), command_call(work, "run x")],
        "the install in the work root with CI=true, then the command: {outcome:?}"
    );
    assert!(
        outcome.stdout.contains("install: out"),
        "the install's output passes through: {outcome:?}"
    );
    assert!(said_install_took(&outcome, ""), "the elapsed line, no folder for the root: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "the root's line: {record:?}");
    assert!(Path::new(work).join("node_modules").is_dir(), "the install's folder stays");
}

#[test]
fn box_run_skips_the_pnpm_install_while_the_lockfile_and_node_modules_are_unchanged() {
    let case = Case::new("box_run_pnpm_unchanged");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "{first:?}");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), command_call(work, "run x"), command_call(work, "run x")],
        "one install, the command in both runs: {second:?}"
    );
    assert!(!second.stderr.contains("gate: pnpm install took"), "{second:?}");
}

#[test]
fn box_run_installs_again_when_the_lockfile_changes() {
    let case = Case::new("box_run_pnpm_lockfile_changed");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");

    let changed = push_snapshot(&case, &payload, &[(PNPM_LOCKFILE_PATH, "lockfileVersion: '9.1'\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(installs(&case), 2, "the changed lockfile installs again: {second:?}");
    assert!(said_install_took(&second, ""), "{second:?}");
    assert_ne!(
        fs::read_to_string(packages_record(&payload)).expect("the record is read"),
        record,
        "the record holds the new hash"
    );
}

#[test]
fn box_run_installs_again_when_node_modules_is_gone() {
    let case = Case::new("box_run_pnpm_node_modules_gone");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    fs::remove_dir_all(Path::new(field(&payload, "Work")).join("node_modules")).expect("node_modules can be removed");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(installs(&case), 2, "a missing node_modules installs again: {second:?}");
}

#[test]
fn box_run_installs_in_the_dir_folder_and_names_it() {
    let case = Case::new("box_run_pnpm_dir");
    let mut payload = box_payload(&case, "k", &["pnpm", "--dir", "sub", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, ("sub/pnpm-lock.yaml", PNPM_LOCKFILE)]);
    let stub = stub_pnpm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(&format!(r"{work}\sub")), command_call(work, "--dir sub run x")],
        "the install in the folder `--dir` names: {outcome:?}"
    );
    assert!(said_install_took(&outcome, " in sub"), "the line names the folder: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^sub\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "the folder's line: {record:?}");
}

#[test]
fn box_run_does_not_install_without_a_lockfile_or_for_another_program() {
    let case = Case::new("box_run_pnpm_no_lockfile");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, ("package.json", "{}\n")]);
    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        pnpm_calls(&case),
        [command_call(field(&payload, "Work"), "run x")],
        "no install: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("pnpm install"), "nothing is said: {outcome:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");

    let other = Case::new("box_run_pnpm_other_program");
    let marker = other.folder().join("marker");
    let mut payload = box_payload(&other, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&other, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let outcome = pnpm_box(&other, &payload, &path_for_pnpm(&[stub_pnpm(&other, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker.exists(), "the command ran: {outcome:?}");
    assert!(pnpm_calls(&other).is_empty(), "another program installs nothing: {outcome:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_refuses_tools_when_the_pnpm_install_fails() {
    let case = Case::new("box_run_pnpm_install_fails");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    assert_eq!(
        pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read().code,
        Some(0)
    );
    let record = fs::read(packages_record(&payload)).expect("the record is written");

    let changed = push_snapshot(&case, &payload, &[(PNPM_LOCKFILE_PATH, "lockfileVersion: '9.1'\n")]);
    payload["Snapshot"] = json!(changed);
    let second = renamed(&payload, 1);
    let outcome = pnpm_box(&case, &second, &path_for_pnpm(&[stub_pnpm(&case, 3, "")])).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = refused_line(&second, "tools");
    let failed = said.iter().position(|line| *line == "gate: remote package restore failed (status 3)");
    let tagged = said.iter().position(|line| *line == tag);
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its pnpm packages");
    assert!(
        matches!((failed, tagged, refused), (Some(failed), Some(tagged), Some(refused)) if failed < tagged && tagged + 1 == refused),
        "the status line, then the tag just before the packages line: {outcome:?}"
    );
    assert!(said_install_took(&outcome, ""), "the elapsed line of a failed install: {outcome:?}");
    assert!(
        !said.iter().any(|line| line.starts_with("gate-remote-started: ")),
        "the command never started: {outcome:?}"
    );
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case).last(),
        Some(&install_call(work)),
        "the failed install was the last call: {outcome:?}"
    );
    assert_eq!(installs(&case), 2, "{outcome:?}");
    assert_eq!(
        fs::read(packages_record(&payload)).expect("the record is read"),
        record,
        "the record stands"
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "the refused run made no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A crashed install's exit status, heap corruption, as `cmd` writes it.
const HEAP_CORRUPTION: i32 = -1_073_740_940;
/// The line the box says before it runs a pnpm install that crashed with [`HEAP_CORRUPTION`] once more.
const CRASHED_ONCE_MORE: &str = "gate: remote pnpm install crashed (status 0xC0000374); installing once more";

/// The batch lines that end a stub's first install with [`HEAP_CORRUPTION`], noted by a file in the case's folder, so
/// each later install goes on to the stub's own exit.
fn crashing_once(case: &Case) -> String {
    let crashed = shown(&case.folder().join("crashed"));
    format!("if not exist \"{crashed}\" (type nul>\"{crashed}\" & exit /b {HEAP_CORRUPTION})\r\n")
}

/// The run of a `pnpm run x` case whose stub pnpm ends its install with `exit` after `before`, and its payload.
fn pnpm_run(case: &Case, exit: i32, before: &str) -> (Value, Outcome) {
    let payload = pnpm_payload(case, &[]);
    let path = path_for_pnpm(&[stub_pnpm(case, exit, before)]);
    let outcome = pnpm_box(case, &payload, &path).finish_read();
    (payload, outcome)
}

/// How often `outcome` said that a crashed install is run once more.
fn said_crashed(outcome: &Outcome) -> usize {
    lines(&outcome.stderr).iter().filter(|line| line.contains("install crashed")).count()
}

/// Asserts that `outcome` refused the run for an install that failed with `status` after `installs_run` installs, and
/// recorded nothing.
fn assert_refused_install(case: &Case, payload: &Value, outcome: &Outcome, status: i32, installs_run: usize) {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let failed = format!("gate: remote package restore failed (status {status})");
    assert!(lines(&outcome.stderr).contains(&failed.as_str()), "{failed:?} in {outcome:?}");
    assert_eq!(installs(case), installs_run, "{outcome:?}");
    assert_eq!(pnpm_calls(case).len(), installs_run, "the command never ran: {outcome:?}");
    assert!(!Path::new(&packages_record(payload)).exists(), "no record");
}

#[test]
fn box_run_installs_once_more_after_an_install_crashes() {
    let case = Case::new("box_run_pnpm_install_crashes_once");

    let (payload, outcome) = pnpm_run(&case, 0, &crashing_once(&case));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(lines(&outcome.stderr).contains(&CRASHED_ONCE_MORE), "{outcome:?}");
    assert_eq!(said_crashed(&outcome), 1, "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), install_call(work), command_call(work, "run x")],
        "two installs, then the command: {outcome:?}"
    );
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    assert_eq!(record.lines().count(), 1, "one line for the folder: {record:?}");
}

#[test]
fn box_run_refuses_tools_when_the_install_crashes_twice() {
    let case = Case::new("box_run_pnpm_install_crashes_twice");
    // 0xC0000005, an access violation.
    let second = -1_073_741_819;

    let (payload, outcome) = pnpm_run(&case, second, &crashing_once(&case));

    assert_refused_install(&case, &payload, &outcome, second, 2);
    assert_eq!(said_crashed(&outcome), 1, "a second crash is not run again: {outcome:?}");
}

#[test]
fn box_run_refuses_tools_when_the_install_after_a_crash_fails() {
    let case = Case::new("box_run_pnpm_install_crashes_then_fails");

    let (payload, outcome) = pnpm_run(&case, 3, &crashing_once(&case));

    assert_refused_install(&case, &payload, &outcome, 3, 2);
    assert_eq!(said_crashed(&outcome), 1, "{outcome:?}");
}

#[test]
fn box_run_an_ordinary_install_failure_is_not_retried() {
    let case = Case::new("box_run_pnpm_install_fails_once");

    let (payload, outcome) = pnpm_run(&case, 3, "");

    assert_refused_install(&case, &payload, &outcome, 3, 1);
    assert_eq!(said_crashed(&outcome), 0, "{outcome:?}");
}

#[test]
fn box_run_an_install_ended_by_control_c_is_not_retried() {
    let case = Case::new("box_run_pnpm_install_control_c");
    // 0xC000013A, STATUS_CONTROL_C_EXIT.
    let control_c = -1_073_741_510;

    let (payload, outcome) = pnpm_run(&case, control_c, "");

    assert_refused_install(&case, &payload, &outcome, control_c, 1);
    assert_eq!(said_crashed(&outcome), 0, "{outcome:?}");
}

#[test]
fn box_run_an_install_ended_by_a_libuv_error_is_not_retried() {
    let case = Case::new("box_run_pnpm_install_libuv_error");
    // libuv's EPERM, which npm exits with.
    let eperm = -4048;

    let (payload, outcome) = pnpm_run(&case, eperm, "");

    assert_refused_install(&case, &payload, &outcome, eperm, 1);
    assert_eq!(said_crashed(&outcome), 0, "{outcome:?}");
}

#[test]
fn box_run_refuses_tools_when_pnpm_cannot_start() {
    let case = Case::new("box_run_pnpm_cannot_start");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[])).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    // The win32 error `ERROR_FILE_NOT_FOUND`, as `locate` reports a word it does not find.
    let cannot_start = format!("gate: remote could not start the pnpm install: {}", gate_win32::win32_message(2));
    assert_eq!(
        lines(after_checkout(&payload, &outcome.stderr)),
        [
            cannot_start.as_str(),
            "gate: remote package restore failed (status 1)",
            refused_line(&payload, "tools").as_str(),
            "gate: remote work folder k could not restore its pnpm packages",
        ],
        "{outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
    assert!(!has_ref(&payload, "refs/gate-back/k"), "the refused run made no back commit");
}

#[test]
fn box_run_skips_the_install_when_node_modules_is_not_ignored() {
    let case = Case::new("box_run_pnpm_not_ignored");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "the command still runs: {outcome:?}");
    assert!(
        lines(&outcome.stderr).contains(&"gate: remote pnpm install skipped: node_modules is not ignored in ."),
        "{outcome:?}"
    );
    assert_eq!(
        pnpm_calls(&case),
        [command_call(field(&payload, "Work"), "run x")],
        "no install: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_stops_a_pnpm_install_and_names_its_job() {
    let case = Case::new("box_run_pnpm_stop_during_install");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let stub = stub_pnpm(&case, 0, &held_restore(&case.folder().join("never")));
    let running = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).start();
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = running.finish_read();

    let job = format!("{}-packages", field(&payload, "Job"));
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(stopped.stdout, format!("gate: remote stopped job {job}\n"), "{stopped:?}");
    assert_eq!(stopped.stderr, "", "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the install fails the run: {outcome:?}");
    let said = stopped_line_for(&job);
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(field(&payload, "Work"))],
        "the command never ran: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record is written");
    wait_until_gone(helper);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A pnpm case's payload of `pnpm run x` with `files` snapshotted beside the ignore file and the lockfile.
fn pnpm_payload(case: &Case, files: &[(&str, &str)]) -> Value {
    let mut payload = box_payload(case, "k", &["pnpm", "run", "x"]);
    let mut all = vec![NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)];
    all.extend_from_slice(files);
    snapshot(case, &mut payload, &all);
    payload
}

#[test]
fn box_run_installs_again_when_npmrc_changes() {
    let case = Case::new("box_run_pnpm_npmrc_changed");
    let mut payload = pnpm_payload(&case, &[(".npmrc", "a=1\n")]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let changed = push_snapshot(&case, &payload, &[(".npmrc", "a=2\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(installs(&case), 2, "a changed .npmrc installs again: {second:?}");
}

#[test]
fn box_run_runs_the_pnpm_install_with_the_restricted_token() {
    let case = Case::new("box_run_pnpm_token");
    let payload = pnpm_payload(&case, &[]);
    let token = case.folder().join("token.txt");
    let stub = stub_pnpm(&case, 0, &format!("\"{FAKE_TOOL}\" token >\"{}\"\r\n", shown(&token)));

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the install wrote its token's facts");
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.contains(&"not-elevated"), "{lines:?}");
    assert!(lines.contains(&"owner user"), "{lines:?}");
    assert!(lines.contains(&restricted_dacl_line().as_str()), "the restricted token's DACL: {lines:?}");
}

#[test]
fn a_sent_project_restore_runs_with_the_restricted_token() {
    let case = Case::new("box_sent_run_restore_token");
    let payload = inputs::cold_sent_run(&case);
    let token = case.folder().join("token.txt");
    let stub = stub_dotnet_running(&case, 0, &format!("\"{FAKE_TOOL}\" token >\"{}\"\r\n", shown(&token)));

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the restore wrote its token's facts");
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.contains(&"not-elevated"), "{lines:?}");
    assert!(lines.contains(&"owner user"), "{lines:?}");
    assert!(lines.contains(&restricted_dacl_line().as_str()), "the restricted token's DACL: {lines:?}");
}

#[test]
fn box_run_a_killed_box_takes_its_pnpm_install_with_it() {
    let case = Case::new("box_run_pnpm_killed_box");
    let payload = pnpm_payload(&case, &[]);
    let stub = stub_pnpm(&case, 0, &held_restore(&case.folder().join("never")));
    let running = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).start();
    let helper = spawned_pid(&running.wait_for_stdout("\n"));
    let install_job = format!("{}-packages", field(&payload, "Job"));
    // Listed through a handle closed again at once, so the box's is once more the job's only one.
    let install = OpenedJob::open(&install_job)
        .expect("the install's job can be looked for")
        .expect("the install runs in its job")
        .process_ids()
        .expect("the install's processes can be listed");
    assert!(install.contains(&helper), "the helper is in the install's job: {install:?}");

    let killed = running.kill();

    for pid in install {
        wait_until_gone(pid);
    }
    assert_eq!(
        pnpm_calls(&case),
        [install_call(field(&payload, "Work"))],
        "the command never ran: {killed:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_packages_record_that_is_a_folder_fails_with_status_1() {
    let case = Case::new("box_run_pnpm_record_folder");
    let payload = pnpm_payload(&case, &[]);
    let record = packages_record(&payload);
    fs::create_dir_all(&record).expect("a folder can be put where the record goes");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(1), "a record that cannot be written fails the box: {outcome:?}");
    let refused = format!("gate: remote could not write {record}: ");
    assert!(
        outcome.stderr.lines().any(|line| line.starts_with(&refused)),
        "{refused:?} in {outcome:?}"
    );
    assert_eq!(
        pnpm_calls(&case),
        [install_call(field(&payload, "Work"))],
        "the install ran before the write, the command never: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_an_unreadable_packages_record_installs_and_says_so() {
    let case = Case::new("box_run_pnpm_record_unreadable");
    let payload = pnpm_payload(&case, &[]);
    let record = packages_record(&payload);
    // Not UTF-8, so the record opens but cannot be read as text.
    fs::write(&record, [0xff_u8, 0xfe, b'\n']).expect("the record can be written");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = format!("gate: remote could not read {record}: ");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with(&said) && line.ends_with("; installing the packages")),
        "{said:?} in {outcome:?}"
    );
    assert_eq!(installs(&case), 1, "{outcome:?}");
    let text = fs::read_to_string(&record).expect("the record is rewritten");
    assert!(
        Regex::new(r"^\.\t[0-9a-f]{64}\n$").expect("the pattern compiles").is_match(&text),
        "{text:?}"
    );
}

#[test]
fn box_run_an_unreadable_package_file_fails_with_status_1() {
    let case = Case::new("box_run_pnpm_package_file_unreadable");
    // A folder where `package.json` is expected: a file in it makes git check the folder out.
    let payload = pnpm_payload(&case, &[("package.json/x.txt", "x\n")]);

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let said = format!(
        "gate: remote could not read the package file {}: ",
        Path::new(field(&payload, "Work")).join("package.json").display()
    );
    assert!(outcome.stderr.lines().any(|line| line.starts_with(&said)), "{said:?} in {outcome:?}");
    assert!(pnpm_calls(&case).is_empty(), "no install, no command: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_stop_set_before_the_pnpm_install_runs_none() {
    let case = Case::new("box_run_pnpm_stop_before_install");
    let payload = pnpm_payload(&case, &[]);
    let stub = stub_pnpm(&case, 0, "");
    let go = case.folder().join("go");
    stub_git(&stub, &go);
    let running = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).start();
    wait_until("the box parked in its back ref reset, before the install", || {
        go.with_extension("parked").exists()
    });

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop before the install fails the run: {outcome:?}");
    let said = stopped_line_for(field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(pnpm_calls(&case).is_empty(), "no install, no command: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_node_modules_junction_installs_again() {
    let case = Case::new("box_run_pnpm_node_modules_junction");
    let payload = pnpm_payload(&case, &[]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "the first run, which lays node_modules out: {first:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
    let node_modules = Path::new(field(&payload, "Work")).join("node_modules");
    fs::remove_dir_all(&node_modules).expect("node_modules can be removed");
    let elsewhere = case.folder().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("the junction's target can be made");
    junction(&node_modules, &elsewhere);

    let renamed_payload = renamed(&payload, 1);
    let second = pnpm_box(&case, &renamed_payload, &path).finish_read();

    assert_eq!(
        second.code,
        Some(0),
        "the second run, over the junction: {second:?}; the calls the stub saw: {:?}; the first run: {first:?}",
        pnpm_calls(&case)
    );
    assert_eq!(
        installs(&case),
        2,
        "a junction is no node_modules: {second:?}; the calls the stub saw: {:?}",
        pnpm_calls(&case)
    );
    wait_until_closed(Path::new(field(&renamed_payload, "Lock")));
}

#[test]
fn box_run_skips_the_install_when_the_lockfile_folder_is_reached_through_a_junction() {
    let case = Case::new("box_run_pnpm_linked_folder");
    let mut payload = box_payload(&case, "k", &["pnpm", "--dir", "linked", "run", "x"]);
    snapshot(&case, &mut payload, &[(".gitignore", "node_modules/\nlinked\n")]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    // The first run lays the work folder out; the junction made after it is ignored, so no checkout removes it.
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let elsewhere = case.folder().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("the junction's target can be made");
    fs::write(elsewhere.join("pnpm-lock.yaml"), PNPM_LOCKFILE).expect("the lockfile can be written");
    junction(&Path::new(field(&payload, "Work")).join("linked"), &elsewhere);

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "the command still runs: {second:?}");
    assert!(
        lines(&second.stderr).contains(&"gate: remote pnpm install skipped: linked is reached through a link"),
        "{second:?}"
    );
    assert_eq!(installs(&case), 0, "{second:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_restores_dotnet_tools_before_pnpm_packages() {
    let case = Case::new("box_run_pnpm_after_tools");
    let payload = pnpm_payload(&case, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let path = path_for_pnpm(&[stub_dotnet(&case, 0), stub_pnpm(&case, 0, "")]);

    let outcome = pnpm_box(&case, &payload, &path).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tools = said.iter().position(|line| line.starts_with("gate: dotnet tool restore took "));
    let packages = said.iter().position(|line| line.starts_with("gate: pnpm install took "));
    assert!(
        matches!((tools, packages), (Some(tools), Some(packages)) if tools < packages),
        "the tool restore, then the install: {outcome:?}"
    );
    let (out_tools, out_packages) = (outcome.stdout.find("restore: out"), outcome.stdout.find("install: out"));
    assert!(
        matches!((out_tools, out_packages), (Some(tools), Some(packages)) if tools < packages),
        "{outcome:?}"
    );
}

#[test]
fn box_run_a_tools_refusal_runs_no_pnpm_install() {
    let case = Case::new("box_run_pnpm_tools_refused");
    let payload = pnpm_payload(&case, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let path = path_for_pnpm(&[stub_dotnet(&case, 1), stub_pnpm(&case, 0, "")]);

    let outcome = pnpm_box(&case, &payload, &path).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(
        lines(&outcome.stderr).contains(&"gate: remote work folder k could not restore its dotnet tools"),
        "{outcome:?}"
    );
    assert_eq!(installs(&case), 0, "{outcome:?}");
    assert!(!outcome.stderr.contains("pnpm"), "nothing of pnpm is said: {outcome:?}");
}

#[test]
fn box_run_the_pnpm_install_gets_safe_directory() {
    let case = Case::new("box_run_pnpm_safe_directory");
    let payload = pnpm_payload(&case, &[]);
    let variables = case.folder().join("variables.txt");
    let stub = stub_pnpm(&case, 0, &format!("set GIT_CONFIG >\"{}\"\r\n", shown(&variables)));

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&variables).expect("the install wrote its git variables");
    let index = said
        .lines()
        .find_map(|line| line.strip_prefix("GIT_CONFIG_KEY_")?.strip_suffix("=safe.directory"))
        .expect("the install's variables hold a safe.directory entry");
    assert!(
        said.lines().any(|line| line == format!("GIT_CONFIG_VALUE_{index}=*")),
        "safe.directory is `*`: {said:?}"
    );
}

/// The dotnet tool restore and the package install of a run whose `EngineEnv` names a variable start without the value
/// the box inherited for it, as they start without its `UE_ROOT`.
#[test]
fn box_run_restores_start_without_an_inherited_engine_env_name() {
    let case = Case::new("box_run_restores_engine_env");
    let mut payload = pnpm_payload(&case, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    payload["EngineEnv"] = engine_env();
    let seen = case.folder().join("seen.txt");
    let say = |program: &str| format!(">>\"{}\" echo {program} [%{ENGINE_ENV_NAME}%]\r\n", shown(&seen));
    let path = path_for_pnpm(&[stub_dotnet_running(&case, 0, &say("dotnet")), stub_pnpm(&case, 0, &say("pnpm"))]);
    let mut call = pnpm_box(&case, &payload, &path);
    call.env(ENGINE_ENV_NAME, STALE_ENGINE_ENV);

    let outcome = call.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&seen).expect("the restores wrote what they saw");
    assert_eq!(
        lines(&said),
        ["dotnet []", "pnpm []"],
        "neither restore saw the inherited value: {outcome:?}"
    );
}
