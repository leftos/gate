//! The cases of the restores before a run's command: its tools, its pre-restore and its packages, and a stop during one.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gate_wire::{Refusal, busy_line, pre_restore_line, refused_line, tools_line};
use serde_json::{Value, json};

use crate::console::Console;
use crate::console::{Output, RecordingSink};
use crate::git::test_program::{self, real_git};
use crate::lines::{job_record_text, recorded_group};
use crate::run::REFUSED_STATUS;
use crate::run::readying::prepare;
use crate::stop::stop;

use super::{
    Case, HANG_GUARD, KEY, MANIFEST, MANIFEST_PATH, NONCE, PRE_RESTORE, SHIM_PATH, decoded, live_record_text, own_session, quiet_periods, ran,
    restores, shim_login, sleeping_group, stderr_of, tmp_cleared,
};

/// Set in the child of [`a_restore_under_a_box_that_ignores_sigterm_still_ends_on_the_first_signal`] that runs the
/// case, so only that child ignores `SIGTERM`.
const IGNORED_TERM: &str = "GATE_BOX_TEST_RESTORE_IGNORES_TERM";

/// Readies the run of `json` along this thread's login `PATH` ([`shim_login`]); the status, 0 for a run ready for
/// its command (its lock let go), and the lines it said, each checked to be on stderr.
fn ran_along_shim(json: &Value) -> (u8, Vec<String>) {
    let payload = decoded(json);
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = prepare(&payload, &output, quiet_periods(), shim_login).map_or_else(
        |status| status,
        |mut ready| {
            tmp_cleared(&mut ready);
            0
        },
    );
    (status, stderr_of(&output))
}

/// Whether `said` holds the line of a restore's time.
fn said_took(said: &[String]) -> bool {
    said.iter().any(|line| line.starts_with("gate: dotnet tool restore took "))
}

#[test]
fn a_tree_with_no_tool_manifest_restores_nothing() {
    let case = Case::new("tools-none");
    let log = case.dotnet_shim("exit 0");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let (status, said) = ran_along_shim(&case.json(&commit, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert!(restores(&log).is_empty(), "no restore ran: {said:?}");
    assert!(!said_took(&said), "{said:?}");
    assert!(!case.tools_record().exists(), "no tools record");
}

#[test]
fn a_changed_manifest_runs_the_restore_once_and_records_its_hash() {
    let case = Case::new("tools-changed");
    let log = case.dotnet_shim("exit 0");
    let first = case.snapshot(&[(MANIFEST_PATH, MANIFEST)]);
    let (status, said) = ran_along_shim(&case.json(&first, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    let work = fs::canonicalize(case.work()).expect("the work folder is there");
    assert_eq!(
        restores(&log),
        [format!("{} tool restore", work.display())],
        "one restore in the work folder"
    );
    assert!(said_took(&said), "{said:?}");
    let recorded = fs::read_to_string(case.tools_record()).expect("the tools record is written");
    assert!(
        recorded.len() == 64 && recorded.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "a SHA-256 in hex: {recorded:?}"
    );

    let second = case.snapshot(&[(MANIFEST_PATH, "{\n  \"version\": 2\n}\n")]);
    let (status, said) = ran_along_shim(&case.json(&second, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(restores(&log).len(), 2, "one more restore for the changed manifest: {said:?}");
    let rerecorded = fs::read_to_string(case.tools_record()).expect("the tools record is written");
    assert_ne!(rerecorded, recorded, "the changed manifest's hash is recorded");
}

#[test]
fn a_pair_run_never_restores_from_a_manifest_above_its_main_tree() {
    let case = Case::new("tools-pair-bound");
    let log = case.dotnet_shim("exit 0");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let json = case.pair_json(&main, &lib, &json!({}));
    let (status, said) = ran_along_shim(&json);
    assert_eq!(status, 0, "{said:?}");
    // The work folder holds the pair's trees; a manifest beside them, as a command may leave one, is outside the
    // main tree the walk is bounded by.
    let above = Path::new(&case.work()).join(MANIFEST_PATH);
    fs::create_dir_all(above.parent().expect("the manifest has a folder")).expect("the manifest's folder is made");
    fs::write(&above, MANIFEST).expect("the manifest is written");
    let (status, said) = ran_along_shim(&json);
    assert_eq!(status, 0, "{said:?}");
    assert!(above.is_file(), "the layout kept the work folder's own files: {said:?}");
    assert!(restores(&log).is_empty(), "no restore ran: {said:?}");
    assert!(!case.tools_record().exists(), "no tools record");
}

#[test]
fn an_unchanged_manifest_skips_the_restore() {
    let case = Case::new("tools-unchanged");
    let log = case.dotnet_shim("exit 0");
    let first = case.snapshot(&[(MANIFEST_PATH, MANIFEST)]);
    let (status, said) = ran_along_shim(&case.json(&first, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(restores(&log).len(), 1, "the first run restores: {said:?}");

    let second = case.snapshot(&[("b.txt", "b\n")]);
    let (status, said) = ran_along_shim(&case.json(&second, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(restores(&log).len(), 1, "no restore for the unchanged manifest: {said:?}");
    assert!(!said_took(&said), "{said:?}");
}

#[test]
fn a_restore_that_fails_refuses_the_run_75_with_the_tools_tag() {
    let case = Case::new("tools-fails");
    let seen = case.base.with_file_name("restore-tmpdir");
    let log = case.dotnet_shim(&format!("printf %s \"$TMPDIR\" > '{}'\nexit 3", seen.display()));
    let commit = case.snapshot(&[(MANIFEST_PATH, MANIFEST)]);
    let (status, said) = ran_along_shim(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(restores(&log).len(), 1, "{said:?}");
    let tmpdir = fs::read_to_string(&seen).expect("the restore wrote its TMPDIR");
    assert!(
        tmpdir.starts_with("/tmp/gate.") && tmpdir.ends_with('/'),
        "the restore ran in the run's folder: {tmpdir}"
    );
    assert!(!Path::new(&tmpdir).exists(), "the refused run removed its folder: {tmpdir}");
    let failed = said.iter().position(|line| line == "gate: remote tool restore failed (status 3)");
    assert!(
        failed.is_some_and(|at| said[at + 1..] == [refused_line(NONCE, Refusal::Tools), tools_line(KEY)]),
        "the failed line, then the tools tag and line, last: {said:?}"
    );
    assert!(!case.tools_record().exists(), "no tools record");
}

#[test]
fn a_missing_dotnet_refuses_the_run_75_with_the_tools_tag() {
    let case = Case::new("tools-missing");
    let empty = case.base.with_file_name("no-dotnet");
    fs::create_dir_all(&empty).expect("the empty folder is made");
    // The git steps run the real git by its path; the login PATH holds no dotnet.
    test_program::set(&real_git());
    SHIM_PATH.with(|cell| *cell.borrow_mut() = empty.display().to_string());
    let commit = case.snapshot(&[(MANIFEST_PATH, MANIFEST)]);
    let (status, said) = ran_along_shim(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    let start = said
        .iter()
        .position(|line| line.starts_with("gate: remote could not start the dotnet tool restore: "));
    let after = [
        "gate: remote tool restore failed (status 1)".to_owned(),
        refused_line(NONCE, Refusal::Tools),
        tools_line(KEY),
    ];
    assert!(
        start.is_some_and(|at| said[at + 1..] == after),
        "the could-not-start line, the failed line, then the tools tag and line, last: {said:?}"
    );
    assert!(!case.tools_record().exists(), "no tools record");
}

#[test]
fn a_stop_during_the_restore_ends_its_group() {
    let case = Case::new("tools-stop");
    let (status, said) = stopped_restore(&case);
    assert_eq!(status, 1, "{said:?}");
    assert!(said.iter().any(|line| line == "gate: remote tool restore failed (signal 15)"), "{said:?}");
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the spawn lock is the Windows gate's; this re-runs this test's own binary"
)]
fn a_restore_under_a_box_that_ignores_sigterm_still_ends_on_the_first_signal() {
    if std::env::var_os(IGNORED_TERM).is_none() {
        let exe = std::env::current_exe().expect("the test binary's path is readable");
        let run = Command::new(exe)
            .args([
                "--exact",
                "run::tests::restore::a_restore_under_a_box_that_ignores_sigterm_still_ends_on_the_first_signal",
            ])
            .env(IGNORED_TERM, "1")
            .output()
            .expect("the test's own binary runs");
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(
            run.status.success() && stdout.contains("1 passed"),
            "the child case did not run once and pass: {stdout}{}",
            String::from_utf8_lossy(&run.stderr)
        );
        return;
    }
    let case = Case::new("tools-stop-ignored");
    // An ssh session can start the box with SIGTERM ignored, which a child keeps across its exec unless reset.
    // SAFETY: setting a disposition touches no memory; this process runs only this case, its parent having re-run
    // the binary for it.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_IGN);
    }
    let (status, said) = stopped_restore(&case);
    assert_eq!(status, 1, "{said:?}");
    assert!(
        said.iter().any(|line| line == "gate: remote tool restore failed (signal 15)"),
        "the restore ends on the stop's SIGTERM, not its SIGKILL: {said:?}"
    );
}

/// Readies a run of `case` whose tool restore waits, stops it with `box stop` once the restore has started, and
/// checks it as [`stopped_restore_of`] does; the run's status and lines.
fn stopped_restore(case: &Case) -> (u8, Vec<String>) {
    stopped_restore_of(case, &[(MANIFEST_PATH, MANIFEST)], &json!({}))
}

#[test]
fn a_stop_during_the_pre_restore_ends_its_group_and_runs_no_command() {
    let case = Case::new("pre-restore-stop");
    let (status, said) = stopped_restore_of(&case, &[("p.csproj", "<Project />\n")], &json!({ "PreRestore": PRE_RESTORE }));
    assert_eq!(status, 1, "a stop during the pre-restore ends the run before its command: {said:?}");
    assert!(
        said.iter()
            .any(|line| line == "gate: remote restore for the framework override failed (signal 15)"),
        "{said:?}"
    );
}

#[test]
fn a_pre_restore_without_dotnet_refuses_the_run_75_with_the_tools_tag_and_the_framework_override_line() {
    let case = Case::new("pre-restore-missing");
    let empty = case.base.with_file_name("no-dotnet");
    fs::create_dir_all(&empty).expect("the empty folder is made");
    // The git steps run the real git by its path; the login PATH holds no dotnet.
    test_program::set(&real_git());
    SHIM_PATH.with(|cell| *cell.borrow_mut() = empty.display().to_string());
    let commit = case.snapshot(&[("p.csproj", "<Project />\n")]);
    let (status, said) = ran_along_shim(&case.json(&commit, &json!({ "PreRestore": PRE_RESTORE })));
    // Refused before it is ready, so its command never runs.
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    let start = said
        .iter()
        .position(|line| line.starts_with("gate: remote could not start the restore for the framework override: "));
    let after = [refused_line(NONCE, Refusal::Tools), pre_restore_line(KEY)];
    assert!(
        start.is_some_and(|at| said[at + 1..] == after),
        "the could-not-start line, then the tools tag and the framework override line, last: {said:?}"
    );
}

/// Readies a run of `case` with `extra` keys, its snapshot holding `files`, whose restore waits, stops it with
/// `box stop` once the restore has started, and checks that its group record is removed, no tools record written
/// and the restore ran once; the run's status and lines.
fn stopped_restore_of(case: &Case, files: &[(&str, &str)], extra: &Value) -> (u8, Vec<String>) {
    let started = case.base.with_file_name("restore-started");
    let log = case.dotnet_shim(&format!(": > '{}'\nsleep 600", started.display()));
    let commit = case.snapshot(files);
    let json = case.json(&commit, extra);
    let (path, run_json) = (shim_login().expect("the shim's PATH is set").path, json.clone());
    let (sent, got) = mpsc::channel();
    thread::spawn(move || {
        SHIM_PATH.with(|cell| *cell.borrow_mut() = path);
        let _ = sent.send(ran_along_shim(&run_json));
    });
    let guard = Instant::now() + HANG_GUARD;
    while !started.exists() {
        let ended = got.try_recv();
        assert!(ended.is_err(), "the run ended before its restore started: {ended:?}");
        assert!(Instant::now() < guard, "the restore never started");
        thread::sleep(Duration::from_millis(50));
    }
    let record = format!("{}.tools.pgid", case.work());
    // The run adds the restore's leader's start to the record once it started; only then may a stop signal it.
    let names_a_start = || {
        fs::read(&record)
            .ok()
            .and_then(|bytes| recorded_group(&bytes))
            .is_some_and(|recorded| recorded.started.is_some())
    };
    while !names_a_start() {
        assert!(Instant::now() < guard, "the restore's group and its leader's start are never recorded");
        thread::sleep(Duration::from_millis(50));
    }
    let mut console = Console::captured();
    assert_eq!(stop(&decoded(&json), &mut console), 0, "the stop ends the restore's group");
    let ended = got.recv_timeout(HANG_GUARD).expect("the run ends once its restore is stopped");
    assert!(!Path::new(&record).exists(), "the restore's group record is removed");
    assert!(!case.tools_record().exists(), "no tools record");
    assert_eq!(restores(&log).len(), 1);
    ended
}

/// The restore's group record of the case's work folder.
fn tools_group_of(case: &Case) -> String {
    format!("{}.tools.pgid", case.work())
}

#[test]
fn a_live_restore_group_left_by_an_earlier_run_refuses_the_next_run_busy() {
    let case = Case::new("tools-earlier-live");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let mut child = sleeping_group();
    let record = tools_group_of(&case);
    fs::write(&record, live_record_text(&format!("gate-remote-{KEY}-ffffffffffff-tools"), child.id())).expect("the record is written");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    let alive = child.try_wait().expect("the sleep is looked at").is_none();
    // Best effort: the sleep is this case's own.
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, [refused_line(NONCE, Refusal::Busy), busy_line(KEY)]);
    assert!(alive, "the earlier restore's group is never signalled");
    assert!(Path::new(&record).exists(), "its record stands");
}

#[test]
fn a_restore_group_record_naming_no_process_is_removed_and_the_run_goes_on() {
    let case = Case::new("tools-earlier-dead");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let mut child = sleeping_group();
    let group = i32::try_from(child.id()).expect("a pid is a pid_t");
    child.kill().expect("the sleep is killed");
    child.wait().expect("the sleep is reaped");
    // SAFETY: signal 0 only asks whether the group exists; it touches no memory.
    assert!(unsafe { libc::killpg(group, 0) } != 0, "the group is gone");
    let record = tools_group_of(&case);
    fs::create_dir_all(Path::new(&record).parent().expect("the record has a folder")).expect("the folder is made");
    let text = job_record_text(&format!("gate-remote-{KEY}-ffffffffffff-tools"), group, own_session(), (1, 0));
    fs::write(&record, text).expect("the record is written");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), commit);
    assert!(!Path::new(&record).exists(), "the stale record is removed");
}

#[test]
fn a_live_packages_group_left_by_an_earlier_run_refuses_the_next_run_busy() {
    let case = Case::new("packages-earlier-live");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let mut child = sleeping_group();
    let record = format!("{}.packages.pgid", case.work());
    fs::write(&record, live_record_text(&format!("gate-remote-{KEY}-ffffffffffff-packages"), child.id())).expect("the record is written");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    let alive = child.try_wait().expect("the sleep is looked at").is_none();
    // Best effort: the sleep is this case's own.
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, [refused_line(NONCE, Refusal::Busy), busy_line(KEY)]);
    assert!(alive, "the earlier install's group is never signalled");
    assert!(Path::new(&record).exists(), "its record stands");
}

#[test]
fn a_packages_group_record_naming_no_process_is_removed_and_the_run_goes_on() {
    let case = Case::new("packages-earlier-dead");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let mut child = sleeping_group();
    let group = i32::try_from(child.id()).expect("a pid is a pid_t");
    child.kill().expect("the sleep is killed");
    child.wait().expect("the sleep is reaped");
    // SAFETY: signal 0 only asks whether the group exists; it touches no memory.
    assert!(unsafe { libc::killpg(group, 0) } != 0, "the group is gone");
    let record = format!("{}.packages.pgid", case.work());
    fs::create_dir_all(Path::new(&record).parent().expect("the record has a folder")).expect("the folder is made");
    let text = job_record_text(&format!("gate-remote-{KEY}-ffffffffffff-packages"), group, own_session(), (1, 0));
    fs::write(&record, text).expect("the record is written");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), commit);
    assert!(!Path::new(&record).exists(), "the stale record is removed");
}

#[test]
fn a_restore_whose_record_cannot_be_written_refuses_the_run_75() {
    let case = Case::new("tools-record-unwritable");
    let log = case.dotnet_shim("exit 0");
    let commit = case.snapshot(&[(MANIFEST_PATH, MANIFEST)]);
    // A folder at every temp name the restore's group record can be staged under in this process, which the
    // staging cannot remove: the record is never readied, so the restore never starts.
    let record = tools_group_of(&case);
    for number in 0..1000 {
        let temp = format!("{record}.gate-new-{}-{number}", std::process::id());
        fs::create_dir_all(Path::new(&temp).join("kept")).expect("a folder takes the temp name");
    }
    let (status, said) = ran_along_shim(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    let start = said
        .iter()
        .position(|line| line.starts_with("gate: remote could not start the dotnet tool restore: "));
    let after = [
        "gate: remote tool restore failed (status 1)".to_owned(),
        refused_line(NONCE, Refusal::Tools),
        tools_line(KEY),
    ];
    assert!(
        start.is_some_and(|at| said[at + 1..] == after),
        "the could-not-start line, the failed line, then the tools tag and line, last: {said:?}"
    );
    assert!(restores(&log).is_empty(), "the restore never ran");
    assert!(!case.tools_record().exists(), "no tools record");
}
