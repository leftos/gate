//! A running command's output and job: the heartbeats, what a command leaves behind, and an output pipe that closes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use gate_win32::StoppableProcess;
use regex::Regex;
use serde_json::json;

use super::calls::{ReadBack, bare_box_call, box_call, ended_within, gate_box, git, payload};
use super::fixtures::{QUIET_CLIENT_GONE_GUARD, field, has_ref, let_go, run_box, snapshot, spawned_pid};
use crate::support::{Case, Escapee, FAKE_TOOL, Outcome, box_payload, copy_tool, shown, wait_until, wait_until_closed};

#[test]
fn box_run_beats_while_a_busy_command_runs() {
    let case = Case::new("box_run_beats");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "started", "burn", &go_word, "exit", "7"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let running = bare_box_call(&case, &["box", "--test-heartbeat-ms", "30", "run"], &self::payload(&payload)).start();
    // Beats come before the command too, and one may slip in between its first line and the watch; of two after that
    // line, the second came a period after the watch began, while the command burned.
    let beats_after_started = |stderr: &str| {
        stderr.split_once("started\n").map_or(0, |(_, after)| {
            after.lines().filter(|line| line.starts_with("gate-remote-heartbeat: ")).count()
        })
    };
    running.wait_for_stderr_where("two heartbeats after the command's first line", |stderr| beats_after_started(stderr) >= 2);
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(7), "the command's own status: {outcome:?}");
    assert_eq!(outcome.stdout, "burning\n", "no heartbeat on stdout: {outcome:?}");
    let beat = Regex::new(r"^gate-remote-heartbeat: \d+$").expect("the pattern compiles");
    let beats: Vec<&str> = outcome.stderr.lines().filter(|line| line.contains("gate-remote-heartbeat")).collect();
    assert!(!beats.is_empty(), "{outcome:?}");
    for line in beats {
        assert!(beat.is_match(line), "a heartbeat is a whole line of its own: {line:?} in {outcome:?}");
    }
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A fake-tool `burn` running outside any job the case owns, which has no time limit of its own: when dropped it
/// writes the go file, then kills the burner and waits for it, so a case that fails cannot leave it burning a core or
/// holding its image in the case folder. A case declares it after its [`Case`], so it drops before the folder goes.
struct Burner {
    child: Child,
    go: PathBuf,
}

impl Drop for Burner {
    fn drop(&mut self) {
        // Best effort on the way out, a failing case's panic included: each step is ended by the next, and a burner
        // that already ended on the go file makes the kill fail harmlessly.
        let _ = fs::write(&self.go, "");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn box_run_beats_while_the_wsl_vm_works_for_a_quiet_wsl_command() {
    let case = Case::new("box_run_beats_wsl_vm");
    let go = case.folder().join("go");
    let stand_ins = case.folder().join("stand-ins");
    fs::create_dir_all(&stand_ins).expect("the stand-ins' folder can be made");
    let vm = stand_ins.join("vmmemWSL");
    fs::copy(FAKE_TOOL, &vm).expect("fake-tool can stand for the WSL VM");
    let wsl = stand_ins.join("wsl.exe");
    fs::copy(FAKE_TOOL, &wsl).expect("fake-tool can stand for wsl.exe");
    let mut burning = Burner {
        child: Command::new(&vm)
            .args(["burn", &shown(&go)])
            .stdout(Stdio::null())
            .spawn()
            .expect("the VM stand-in starts"),
        go: go.clone(),
    };
    wait_until("the VM stand-in listed as the WSL VM", || {
        gate_win32::wsl_vm_cpu().is_ok_and(|cpu| cpu.is_some())
    });
    let mut payload = box_payload(&case, "k", &[&shown(&wsl), "err", "started", "sleep", "600000"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let running = bare_box_call(&case, &["box", "--test-heartbeat-ms", "30", "run"], &self::payload(&payload)).start();
    let beats_after_started = |stderr: &str| {
        stderr.split_once("started\n").map_or(0, |(_, after)| {
            after.lines().filter(|line| line.starts_with("gate-remote-heartbeat: ")).count()
        })
    };
    // A beat or two may slip in before the watch or come of start-up CPU; twenty need the VM's CPU.
    running.wait_for_stderr_where("twenty heartbeats while the quiet wsl command's VM works", |s| {
        beats_after_started(s) >= 20
    });
    drop(running); // its stop-tree ends the box and the sleeping command
    let_go(&go);
    burning.child.wait().expect("the VM stand-in ends once let go");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// How many files the warning case's command writes, each of which makes the back commit's `add -A` warn once.
const WARNED_FILES: usize = 200;

#[test]
fn a_git_warning_is_never_split_by_a_heartbeat() {
    let case = Case::new("box_run_git_warning_whole");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd"]);
    let write = format!("@for /L %%i in (1,1,{WARNED_FILES}) do @echo line>w%%i.txt\r\n");
    snapshot(&case, &mut payload, &[(".gitattributes", "*.txt text eol=lf\n"), ("write.cmd", &write)]);

    let outcome = bare_box_call(&case, &["box", "--test-heartbeat-ms", "1", "run"], &self::payload(&payload)).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let beat = Regex::new(r"^gate-remote-heartbeat: \d+$").expect("the pattern compiles");
    for line in outcome.stderr.lines().filter(|line| line.contains("gate-remote-heartbeat")) {
        assert!(beat.is_match(line), "a heartbeat is a whole line of its own: {line:?} in {outcome:?}");
    }
    let warning = Regex::new(r"^warning: in the working copy of 'w\d+\.txt', CRLF will be replaced by LF the next time Git touches it$")
        .expect("the pattern compiles");
    let warned = outcome.stderr.lines().filter(|line| warning.is_match(line)).count();
    assert_eq!(warned, WARNED_FILES, "each of git's warnings arrives whole: {outcome:?}");
}

/// A live nested gate in the command's job, which the run's end spares, still holds the command's output once the
/// command exits: the box stops reading after the drain and says so, and the run still ends. The spared gate is
/// fake-tool copied as `gate.exe`, whose `spawn-wait` child runs from the same image, since the run's end judges a gate
/// by its image name.
#[test]
fn box_run_stops_reading_output_a_leftover_process_holds_open() {
    let case = Case::new("box_run_drain");
    copy_tool(&case, "gate.exe");
    let gate = shown(&case.folder().join("gate.exe"));
    let never = case.folder().join("never");
    let never_word = shown(&never);
    let mut payload = box_payload(&case, "k", &[&gate, "spawn-wait", &never_word, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);
    // The spared child still waits for a go file no one has written, so its pid is still its own when it is opened.
    let child = StoppableProcess::open(spawned_pid(&outcome.stdout))
        .expect("the spared child is looked for")
        .expect("the spared child still runs");
    let_go(&never);
    // It may be ending on its go file already, which refuses the terminate; the wait below sees it end either way.
    let _ = child.terminate(1);
    let ended = Escapee::exit_code_once_ended(&child);

    assert_eq!(outcome.code, Some(0), "the run still ends: {outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: remote command's output is still held open by a leftover process; stopped reading"),
        "{outcome:?}"
    );
    assert!(ended.is_some(), "the spared child is cleaned up: {outcome:?}");
}

/// Runs `gate box run` of a command that starts a child in its job, a `fake-tool wait` on a go file no one writes until
/// the case ends, holding the command's output open, then exits 0 once the case lets it; `with` is set in the box's
/// environment when given. The box's outcome and the child's exit code once it has ended, `None` while it still runs.
/// The child is opened while the command still runs, so its pid is pinned.
fn run_box_leaving_a_child(case: &Case, with: Option<(&str, &str)>) -> (Outcome, Option<u32>) {
    let (go, proceed) = (case.folder().join("go"), case.folder().join("proceed"));
    let (go_word, proceed_word) = (shown(&go), shown(&proceed));
    let command = [FAKE_TOOL, "spawn-wait", &go_word, "wait", &proceed_word, "exit", "0"];
    let mut payload = box_payload(case, "k", &command);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    let mut box_run = box_call(case, &["box", "run"], &self::payload(&payload));
    if let Some((name, value)) = with {
        box_run.env(name, value);
    }
    let running = box_run.start();
    let pid = spawned_pid(&running.wait_for_stdout("\n"));
    let child = StoppableProcess::open(pid)
        .expect("the child is opened")
        .expect("the child runs: it waits for a go file no one has written");

    let_go(&proceed);
    let outcome = running.finish_read();
    let ended = Escapee::exit_code_once_ended(&child);
    // The child is let go before any assertion, so a failing case leaves no helper waiting.
    let_go(&go);
    (outcome, ended)
}

#[test]
fn box_run_ends_what_the_command_left_in_its_job() {
    let case = Case::new("box_run_ends_leftovers");

    let (outcome, ended) = run_box_leaving_a_child(&case, None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(ended, Some(124), "the box ended the child at the run's end: {outcome:?}");
    assert!(!outcome.stderr.contains("cannot end the run's job"), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("still held open by a leftover process"),
        "the child is ended before the output drains, so it holds nothing open: {outcome:?}"
    );
}

#[test]
fn box_run_that_cannot_resolve_its_state_root_ends_the_whole_job() {
    let case = Case::new("box_run_unresolved_root");

    let (outcome, ended) = run_box_leaving_a_child(&case, Some(("LOCALAPPDATA", "")));

    assert_eq!(outcome.code, Some(0), "the command's status stands: {outcome:?}");
    assert_eq!(ended, Some(124), "the whole job was terminated: {outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: cannot end the run's job: the box's state root cannot be resolved; ending the whole job"),
        "{outcome:?}"
    );
}

#[test]
fn box_run_a_closed_stdout_pipe_stops_the_job_and_exits_255() {
    let case = Case::new("box_run_closed_stdout");
    let go = case.folder().join("go");
    let never = case.folder().join("never");
    let go_word = shown(&go);
    let never_word = shown(&never);
    let script = format!("@echo x>new.txt\r\n@\"{FAKE_TOOL}\" err started wait \"{go_word}\" out x wait \"{never_word}\"\r\n");
    let mut payload = box_payload(&case, "k", &[r".\run.cmd"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), ("run.cmd", &script)]);

    let running = box_call(&case, &["box", "run"], &self::payload(&payload)).start_with_closed_stdout();
    running.wait_for_stderr("started");
    let_go(&go);

    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote the client closed the connection; stopped job "),
        "{outcome:?}"
    );
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "the command's job is gone: {stopped:?}");
    assert_eq!(stopped.stdout, "", "nothing is left to stop: {stopped:?}");
    assert!(
        Path::new(field(&payload, "Work")).join("new.txt").exists(),
        "the command changed the tree"
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "a lost client gets no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_closed_stderr_pipe_stops_the_job_and_exits_255() {
    let case = Case::new("box_run_closed_stderr");
    let go = case.folder().join("go");
    let never = case.folder().join("never");
    let go_word = shown(&go);
    let never_word = shown(&never);
    let script = format!("@echo x>new.txt\r\n@\"{FAKE_TOOL}\" out started wait \"{go_word}\" err x wait \"{never_word}\"\r\n");
    let mut payload = box_payload(&case, "k", &[r".\run.cmd"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), ("run.cmd", &script)]);

    // Closed once the command runs: every git wait before it probes stderr, so a pipe closed from the start ends the
    // run at its first git step.
    let (running, stderr) = box_call(&case, &["box", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stdout("started");
    stderr.close();
    let_go(&go);

    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "the command's job is gone: {stopped:?}");
    assert_eq!(stopped.stdout, "", "nothing is left to stop: {stopped:?}");
    assert!(
        Path::new(field(&payload, "Work")).join("new.txt").exists(),
        "the command changed the tree"
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "a lost client gets no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A command that writes nothing more after its first line never finds the closed stderr itself: stderr is closed only
/// once the command runs and is watched, so the heartbeat, which writes no line for a command using no CPU, finds it
/// with its idle probe within a period, and the box stops the command as a forwarded line's failed write would have.
#[test]
fn box_run_a_closed_stderr_pipe_stops_a_quiet_command_and_exits_255() {
    let case = Case::new("box_run_closed_stderr_quiet");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "started", "sleep", "1200000"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let (running, stderr) =
        bare_box_call(&case, &["box", "--test-heartbeat-ms", "200", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stdout("started");
    stderr.close();
    let outcome = ended_within(running, QUIET_CLIENT_GONE_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(outcome.stdout.contains("started"), "the command ran: {outcome:?}");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "the command's job is gone: {stopped:?}");
    assert_eq!(stopped.stdout, "", "nothing is left to stop: {stopped:?}");
    assert!(!has_ref(&payload, "refs/gate-back/k"), "a lost client gets no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A warm-up whose client goes while its command runs ends 255 as any run does, and packs nothing: a warm-up asks for
/// no outputs, and its command's gone end is no pack's.
#[test]
fn box_warm_up_whose_client_goes_packs_nothing() {
    let case = Case::new("box_warm_up_gone");
    let mut payload = box_payload(&case, "k", &[]);
    payload.as_object_mut().expect("the payload is an object").remove("Command");
    payload["WarmCommands"] = json!([[FAKE_TOOL, "write", r"dumps\a.dmp", "dmp", "out", "started", "sleep", "1200000"]]);
    payload["WarmHash"] = json!("5f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0");
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[(".gitignore", "dumps/\n")]);

    let (running, stderr) =
        bare_box_call(&case, &["box", "--test-heartbeat-ms", "200", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stdout("started");
    stderr.close();
    let outcome = ended_within(running, QUIET_CLIENT_GONE_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    let archive = Path::new(field(&payload, "OutputFolder")).join(format!("k-{}.tar.zst", field(&payload, "Nonce")));
    assert!(!archive.exists(), "a warm-up packs nothing: {outcome:?}");
    assert!(
        !Path::new(&format!("{}.warm", field(&payload, "Work"))).exists(),
        "no warm record: {outcome:?}"
    );
}

#[test]
fn box_run_a_cmd_target_runs_through_cmd_and_what_it_wrote_is_committed_back() {
    let case = Case::new("box_run_back_commit");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd"]);
    let commit = snapshot(&case, &mut payload, &[("write.cmd", "@echo from-cmd\r\n@echo x>new.txt\r\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "from-cmd\n");
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_eq!(
        git(&[&bare, "rev-parse", "refs/gate-back/k^"]),
        commit,
        "the back commit's parent is the snapshot"
    );
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:new.txt"]), "x");
}
