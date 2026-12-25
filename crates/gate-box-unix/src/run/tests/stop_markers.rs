//! The cases of a stop's marker: the steps of a run it refuses, and what a run stopped between two steps says.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;

use gate_wire::{Payload, Refusal, checkout_prefix, refused_line, started_line};
use serde_json::{Value, json};

use crate::console::Console;
use crate::console::{LineSink, Output, RecordingSink, Stream};
use crate::git::test_program::{self, real_git};
use crate::lines::CommandEnd;
use crate::run::readying::prepare;
use crate::run::{REFUSED_STATUS, run_reading};
use crate::stop::stop;

use super::{
    Case, HANG_GUARD, KEY, MANIFEST, MANIFEST_PATH, NO_FILES, NONCE, PRE_RESTORE, decoded, dumps_case, failure_json, fed, free_watches, identity,
    members_of, outputs_case, own_path, quiet_periods, ran, restores, run_fed, shim_after_add, shim_login, stderr_of, tmp_cleared, whole_run,
};

#[test]
fn an_index_source_that_is_a_fifo_fails_the_sync_back_without_hanging() {
    let case = Case::new("back-index-fifo");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let json = case.commanded(&commit, &["/bin/sh", "-c", "echo x > x.txt; rm -f .git/index; mkfifo .git/index"]);
    let (sent, got) = mpsc::channel();
    thread::spawn(move || {
        let _ = sent.send(whole_run(&json));
    });
    let (status, said) = got.recv_timeout(HANG_GUARD).expect("the run ends without waiting on the FIFO");
    assert_eq!(status, 1, "{said:?}");
    let work = case.work();
    let failed = format!("gate: remote sync-back failed: cannot copy {work}/.git/index to {work}.index: ");
    assert!(
        said.last()
            .is_some_and(|(stream, line)| *stream == Stream::Err && line.starts_with(&failed)),
        "{said:?}"
    );
    assert!(!case.has_back_ref(), "no back commit");
}

/// The job of the case's runs.
fn own_job() -> String {
    format!("gate-remote-{KEY}-0123456789ab")
}

/// The line of a command, a restore or a cross build a stop of `job` came before.
fn stopped_before(job: &str) -> String {
    format!("gate: the gate failed while running the command: the job {job} was stopped before the command started")
}

/// The stop marker of the case's work folder.
fn marker_of(case: &Case) -> PathBuf {
    PathBuf::from(format!("{}.stop", case.work()))
}

/// Whether a line of `said` starts with `start`.
fn says(said: &[String], start: &str) -> bool {
    said.iter().any(|line| line.starts_with(start))
}

/// A sink that keeps every line and stops the job of `payload` with `box stop` once it is given a line starting with
/// `from`, before the run goes on.
struct StopFrom {
    from: String,
    payload: Payload,
    stopped: AtomicBool,
    lines: Mutex<Vec<String>>,
}

impl LineSink for StopFrom {
    fn write_line(&self, _stream: Stream, line: &str) -> std::io::Result<()> {
        let text = gate_wire::stamp::unstamped(line).text;
        self.lines.lock().unwrap_or_else(PoisonError::into_inner).push(text.to_owned());
        if text.starts_with(&self.from) && !self.stopped.swap(true, Ordering::SeqCst) {
            let mut console = Console::captured();
            if stop(&self.payload, &mut console) != 0 {
                return Err(std::io::Error::other(format!("the stop failed: {:?}", console.err)));
            }
        }
        Ok(())
    }
}

/// Runs the whole run of `json` along `login`'s `PATH`, stopped with `box stop` as it says its first line starting
/// with `from`; the status and the lines said.
fn run_stopped_at(json: &Value, from: &str, login: super::LoginShell) -> (u8, Vec<String>) {
    let payload = decoded(json);
    let output = Arc::new(Output::new(StopFrom {
        from: from.to_owned(),
        payload: decoded(json),
        stopped: AtomicBool::new(false),
        lines: Mutex::default(),
    }));
    let status = run_reading(&payload, &output, &free_watches(), login, &mut fed(NO_FILES));
    let said = output.sink().lines.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(
        output.sink().stopped.load(Ordering::SeqCst),
        "the run said the line the stop waits for: {said:?}"
    );
    (status, said)
}

#[test]
fn an_earlier_jobs_marker_is_removed_by_the_next_run() {
    let case = Case::new("marker-earlier");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    fs::write(marker_of(&case), format!("gate-remote-{KEY}-ffffffffffff\n")).expect("the marker is written");
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), commit);
    let left: Vec<String> = fs::read_dir(format!("{}/work", case.root()))
        .expect("the folder is read")
        .map(|entry| entry.expect("an entry is read").file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".stop"))
        .collect();
    assert!(left.is_empty(), "the marker goes, and nothing of it is left: {left:?}");

    fs::create_dir(marker_of(&case)).expect("a folder takes the marker's name");
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said[0], refused_line(NONCE, Refusal::Layout));
}

#[test]
fn a_marker_naming_this_run_s_job_is_kept_and_refuses_its_first_step() {
    let case = Case::new("marker-own");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let json = case.json(&commit, &json!({}));
    assert_eq!(stop(&decoded(&json), &mut Console::captured()), 0, "a stop before the run's lock");
    let (status, said) = ran(&json);
    assert_eq!(status, 1, "{said:?}");
    assert_eq!(said.len(), 1, "the first step's failure alone: {said:?}");
    assert!(!Path::new(&format!("{}/.git/HEAD", case.work())).exists(), "git never ran");
    assert_eq!(
        fs::read_to_string(marker_of(&case)).ok(),
        Some(format!("{}\n", own_job())),
        "the marker is kept"
    );
}

#[test]
fn a_stop_between_readiness_and_the_command_starts_nothing() {
    let case = Case::new("stopped-ready");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let payload = decoded(&case.commanded(&commit, &["/bin/sh", "-c", "echo x > x.txt"]));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let mut ready = prepare(&payload, &output, quiet_periods(), own_path).expect("the run is ready");
    assert_eq!(stop(&payload, &mut Console::captured()), 0);

    let (end, status) = super::commanded(&ready, &output, &free_watches());

    tmp_cleared(&mut ready);
    let said = stderr_of(&output);
    assert_eq!((end, status), (CommandEnd::Failed, 1), "{said:?}");
    assert_eq!(said.last(), Some(&stopped_before(&own_job())), "{said:?}");
    assert!(!said.contains(&started_line(NONCE)), "no start marker: {said:?}");
    assert!(!Path::new(&format!("{}.command", case.work())).exists(), "no command record");
    assert!(!Path::new(&case.work()).join("x.txt").exists(), "the command never ran");
    assert!(!case.has_back_ref(), "no back commit");
}

/// Runs a run of `case` whose snapshot holds `files`, with `extra` keys, stopped right after its checkout, and checks
/// that its restore, along the dotnet shim, is refused.
fn restore_refused(case: &Case, files: &[(&str, &str)], extra: &Value) {
    let log = case.dotnet_shim("exit 0");
    let commit = case.snapshot(files);
    let done = format!("{}done ", checkout_prefix(NONCE));
    let (status, said) = run_stopped_at(&case.json(&commit, extra), &done, shim_login);
    assert_eq!(status, 1, "{said:?}");
    assert_eq!(said.last(), Some(&stopped_before(&format!("{}-tools", own_job()))), "{said:?}");
    assert!(!said.contains(&refused_line(NONCE, Refusal::Tools)), "no tools tag: {said:?}");
    assert!(!said.contains(&started_line(NONCE)), "no start marker: {said:?}");
    assert!(restores(&log).is_empty(), "the restore never ran");
    assert!(!case.tools_record().exists(), "no tools record");
}

#[test]
fn a_tool_restore_under_the_marker_says_so_with_status_1_and_no_tag() {
    restore_refused(&Case::new("tools-marked"), &[(MANIFEST_PATH, MANIFEST)], &json!({}));
}

#[test]
fn a_pre_restore_under_the_marker_says_so_with_status_1_and_no_tag() {
    restore_refused(
        &Case::new("pre-restore-marked"),
        &[("p.csproj", "<Project />\n")],
        &json!({ "PreRestore": PRE_RESTORE }),
    );
}

/// Runs a passing command with a cross build, stopped as the run says its first line starting with `from`, and checks
/// that the cross build never runs and the run ends 1 on its lines; the lines said.
fn cross_refused(name: &str, from: &str) -> Vec<String> {
    let (case, commit) = outputs_case(name);
    let marker = case.base.with_file_name("cross-ran");
    let json = case.json(
        &commit,
        &json!({
            "Command": ["/bin/sh", "-c", "mkdir -p bin && echo k > bin/kept.txt"],
            "Identity": identity(),
            "Outputs": ["bin/**"],
            "CrossBuild": { "Rid": "win-x64", "Words": ["/bin/sh", "-c", format!(": > '{}'", marker.display())] },
        }),
    );
    let (status, said) = run_stopped_at(&json, from, own_path);
    assert_eq!(status, 1, "{said:?}");
    let lines = [
        stopped_before(&own_job()),
        crate::cross::failed_line("win-x64", 1),
        crate::outputs::not_brought_back(crate::cross::FAILED_REASON),
    ];
    assert!(said.ends_with(&lines), "{said:?}");
    assert!(!marker.exists(), "the cross build never ran");
    assert!(!case.archive().exists(), "nothing is packed");
    said
}

#[test]
fn a_cross_build_under_the_marker_is_refused_at_its_spawn() {
    cross_refused("cross-marked", gate_wire::CROSS_STEP_START);
}

#[test]
fn a_stop_between_the_back_commit_and_the_cross_build_starts_none() {
    let none = gate_wire::back_none_line(NONCE);
    let said = cross_refused("cross-unstarted", &none);
    assert!(!says(&said, gate_wire::CROSS_STEP_START), "no cross build is started: {said:?}");
}

#[test]
fn a_cross_build_that_traps_a_stop_s_signal_and_exits_3_ends_1() {
    let (case, commit) = outputs_case("cross-traps-stop");
    let json = case.json(
        &commit,
        &json!({
            "Command": ["/bin/sh", "-c", "mkdir -p bin && echo k > bin/kept.txt"],
            "Identity": identity(),
            "Outputs": ["bin/**"],
            "CrossBuild": {
                "Rid": "win-x64",
                "Words": ["/bin/sh", "-c", "trap 'exit 3' TERM; echo cross-here; sleep 600"],
            },
        }),
    );
    let (status, said) = run_stopped_at(&json, "cross-here", own_path);
    assert_eq!(status, 1, "{said:?}");
}

#[test]
fn a_stop_during_the_back_commit_says_no_sync_back_line_and_packs_the_failed_set() {
    let (case, commit) = dumps_case("back-stopped");
    shim_after_add(&case, &format!("echo {} > '{}'", own_job(), marker_of(&case).display()));
    let script = "mkdir -p dumps && echo dmp > dumps/a.dmp; echo x > x.txt";
    let json = failure_json(&case, &commit, script, (&["bin/**"], &["dumps/*.dmp"]));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 1, "a command that exited 0 under a stop: {said:?}");
    let texts: Vec<String> = said.iter().map(|(_, line)| line.clone()).collect();
    assert!(!says(&texts, "gate: remote sync-back failed"), "{said:?}");
    assert!(!case.has_back_ref(), "no back commit");
    assert_eq!(members_of(&case.archive()), ["dumps/a.dmp"], "the failed run's set is packed: {said:?}");
}

/// Runs every git step of this thread through a shim that runs `after` once git's step whose words hold `when` has
/// run; every other step is the real git's.
fn shim_after(case: &Case, when: &str, after: &str) {
    let shim = case.base.with_file_name("git-shim");
    let script = format!(
        "#!/bin/sh\n'{git}' \"$@\"\nstatus=$?\ncase \" $* \" in\n*\" {when} \"*) {after};;\nesac\nexit $status\n",
        git = real_git().display()
    );
    fs::write(&shim, script).expect("the shim is written");
    fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the shim is made runnable");
    test_program::set(&shim);
}

#[test]
fn a_run_stopped_between_commit_tree_and_the_push_makes_no_back_commit_and_ends_1() {
    let case = Case::new("stop-before-push");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    shim_after(&case, "commit-tree", &format!("echo {} > '{}'", own_job(), marker_of(&case).display()));
    let json = case.commanded(&commit, &["/bin/sh", "-c", "echo x > x.txt"]);
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 1, "{said:?}");
    let texts: Vec<String> = said.iter().map(|(_, line)| line.clone()).collect();
    assert!(!says(&texts, "gate: remote sync-back failed"), "{said:?}");
    assert!(!case.has_back_ref(), "no back ref is pushed: {said:?}");
}

#[test]
fn a_run_stopped_after_its_back_commit_ends_1_with_no_outputs_asked_for() {
    let case = Case::new("stop-after-push");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    shim_after(&case, "push", &format!("echo {} > '{}'", own_job(), marker_of(&case).display()));
    let json = case.commanded(&commit, &["/bin/sh", "-c", "echo x > x.txt"]);
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 1, "a run stopped after its back commit: {said:?}");
    assert!(case.has_back_ref(), "the back commit was pushed before the stop: {said:?}");
}

#[test]
fn a_run_stopped_after_its_back_commit_packs_its_failed_set_and_ends_1() {
    let (case, commit) = dumps_case("stop-after-push-outputs");
    shim_after(&case, "push", &format!("echo {} > '{}'", own_job(), marker_of(&case).display()));
    let script = "mkdir -p dumps && echo dmp > dumps/a.dmp; echo x > a.txt";
    let json = failure_json(&case, &commit, script, (&["bin/**"], &["dumps/*.dmp"]));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 1, "a run stopped after its back commit: {said:?}");
    assert!(case.has_back_ref(), "the back commit was pushed before the stop: {said:?}");
    let texts: Vec<String> = said.iter().map(|(_, line)| line.clone()).collect();
    assert!(!says(&texts, "gate: remote outputs not brought back"), "{said:?}");
    assert_eq!(members_of(&case.archive()), ["dumps/a.dmp"], "the failed run's set is packed: {said:?}");
}

#[test]
fn a_stopped_add_says_no_lfs_check_line() {
    let case = Case::new("stop-add-no-lfs");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    shim_after(&case, "commit-tree", &format!("echo {} > '{}'", own_job(), marker_of(&case).display()));
    let extra = json!({"Command": ["/bin/sh", "-c", "echo c > c.txt; echo d > ../lib/d.txt"], "Identity": identity()});
    let (status, said) = whole_run(&case.pair_json(&main, &lib, &extra));
    let texts: Vec<String> = said.iter().map(|(_, line)| line.clone()).collect();
    assert_eq!(status, 1, "{said:?}");
    assert!(
        !texts.iter().any(|line| line.starts_with("gate: remote leftover-LFS check could not run")),
        "no leftover-LFS check is said for a stopped add: {said:?}"
    );
}
