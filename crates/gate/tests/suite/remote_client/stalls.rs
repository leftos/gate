//! The stall window, the backstop, the box's ceiling kill, a wedged builder volume and Ctrl+C.

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use gate_win32::NamedEvent;
use regex::Regex;
use std::fs;
use std::thread;

use super::client::{Tuned, UNREACHABLE_LINE, client_case, client_gate, client_gate_through, client_gate_tuned, fallbacks, stuck_event_name};
use super::faults::{
    BOX_SEAMS_VARIABLE, CONTROL_C_EXIT, MARKED_BEFORE_THE_KILL_GUARD, STALLED_LINE, VOLUME_STEP_VARIABLE, WATCHED_MS, calls_without,
    interrupted_on_a_wedged_volume, made_but_maybe, never, out_log, started_with_a_parked_volume, verdict, work_folder, work_folder_if_queued,
};
use super::repo::HOST;
use super::runs::{LOG_CAP, cuts, routed_release};
use crate::support::{Case, Go, Outcome, Running, calls, events, finish, log_texts, shown, ssh_steps, start, wait_until};

/// Through `local-ssh`, so a sync-back would show as a call of the stand-in.
#[test]
fn a_stalled_run_call_is_killed_and_the_command_stopped() {
    let case = client_case("client-stalled");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("hold {}", never(&case)), "ok"]);
    let tuned = Tuned {
        kind: "local-ssh",
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]);
    gate.env(VOLUME_STEP_VARIABLE, "ok");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(outcome.stderr.contains(STALLED_LINE), "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.contains(STALLED_LINE), "the kill line is in the log: {log}");
    assert!(!log.contains(STOPPING), "a stall's stop says only its kill line: {log}");
    assert!(!outcome.stderr.contains(STOPPING), "{outcome:?}");
    assert_eq!(verdict(&case), "stalled");
    let made = calls(&steps);
    assert!(
        made_but_maybe(&made, &["preflight", "git-receive-pack", "run", "stop", "volume"], "run"),
        "a stop, the volume check, and no sync-back: {made:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_run_call_past_its_backstop_is_killed_with_the_backstop_line() {
    let case = client_case("client-backstop");
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", never(&case)), "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-backstop-ms", WATCHED_MS],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    // The run's work folder is new, so its 3600 s ceiling is raised to 5400 s, which the line names.
    let backstop = Regex::new(
        r"(?m)^gate: BACKSTOP on \S+: no end after 1 s of wall time \(5 x the 5400 s ceiling \+ 60 s\); killed the run call and stopped the command$",
    )
    .expect("the pattern compiles");
    assert!(backstop.is_match(&outcome.stderr), "{outcome:?}");
    assert!(
        !outcome.stderr.contains(STOPPING),
        "a backstop's stop says only its kill line: {outcome:?}"
    );
    assert!(!out_log(&case).contains(STOPPING), "{outcome:?}");
    assert_eq!(verdict(&case), "backstop");
    let made = calls(&steps);
    assert!(made_but_maybe(&made, &["preflight", "run", "stop"], "run"), "{made:?}");
}

/// A routed run whose command marks `made-on-box.txt` on the builder, then sleeps past its 1 s ceiling, the box's `run`
/// given `box_seams` when some: its case, steps file and outcome, from the first run whose command marked the file
/// before the box killed it. A command starved past its ceiling before it marked leaves nothing to sync back, which
/// proves nothing of the skip, so such a run is followed by a fresh one, up to the hang guard. A run that did not end
/// 124, or whose journal never reached its queue line, is returned at once, so the caller's asserts fail with its own
/// output.
fn box_killed_after_its_mark(name: &str, box_seams: Option<&str>) -> (Case, PathBuf, Outcome) {
    let guard = Instant::now() + MARKED_BEFORE_THE_KILL_GUARD;
    let mut attempts = 0;
    loop {
        attempts += 1;
        let case = client_case(name);
        let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok"]);
        let tuned = Tuned {
            timeout: "1",
            ..Tuned::default()
        };
        let mut gate = client_gate_tuned(
            &case,
            "out.log",
            &steps,
            &tuned,
            &[r".\tool.exe", "mark", "made-on-box.txt", "sleep", "600000"],
        );
        if let Some(seams) = box_seams {
            gate.env(BOX_SEAMS_VARIABLE, seams);
        }
        let outcome = finish(gate);
        let queued = work_folder_if_queued(&case);
        let marked = queued.as_ref().is_some_and(|work| work.join("made-on-box.txt").exists());
        if outcome.code != Some(124) || queued.is_none() || marked {
            return (case, steps, outcome);
        }
        assert!(
            Instant::now() < guard,
            "every one of {attempts} commands was killed before made-on-box.txt was in its work folder, until the hang guard: \
             starved each time, or the box no longer leaves the killed command's file; last outcome: {outcome:?}"
        );
    }
}

/// The real box, given a ceiling of 1 s, kills a command that would run for ten minutes: by its backstop of 5 s of wall
/// time at the latest, or at its ceiling first when its machine is free enough. The client ends the run as killed on
/// the box's kill tag, with no stop and no sync-back.
#[test]
fn a_command_the_box_kills_at_its_ceiling_ends_the_run_killed_with_no_stop_or_sync_back() {
    let (case, steps, outcome) = box_killed_after_its_mark("client-box-killed", None);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let verdict = verdict(&case);
    assert!(verdict == "timed-out" || verdict == "backstop", "{verdict}: {outcome:?}");
    let log = out_log(&case);
    let kill = Regex::new(r"(?m)^gate: (TIMED OUT|BACKSTOP) on \S+").expect("the pattern compiles");
    assert!(kill.is_match(&log), "the box's kill line is in the log: {log}");
    assert!(!log.contains("gate-remote-killed:") && !log.contains("gate-remote-adjusted:"), "{log}");
    assert!(!log.contains("gate-remote-peak-commit:"), "{log}");
    let released = routed_release(&case);
    assert!(
        released["peakCommitMiB"].is_u64(),
        "a killed command's peak is journalled too: {released}"
    );
    assert_eq!(calls(&steps), ["preflight", "run"], "no stop");
    assert!(
        work_folder(&case).join("made-on-box.txt").exists(),
        "the killed command wrote its file on the builder: {outcome:?}"
    );
    assert!(
        !case.folder().join("made-on-box.txt").exists(),
        "the file the killed command wrote is not synced back: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("gate: synced back"), "{outcome:?}");
}

/// The box seams a box-kill case gives the box's `run` through the stand-in: a sample every 20 ms of a machine all
/// free, so the box's clock runs with wall time however loaded the machine running the case is.
const FREE_BOX: &str = "--test-box-sample-ms 20 --test-box-free-percent 100";

/// A box kill whose job the box could not end of every process is still a kill: the box says its note, then its kill
/// line and tag, so the client journals the kill's verdict and syncs nothing back of what the command wrote.
#[test]
fn a_box_kill_that_leaves_a_process_is_still_timed_out_with_no_sync_back() {
    let (case, steps, outcome) = box_killed_after_its_mark("client-box-kill-leaves", Some(&format!("{FREE_BOX} --test-box-kill-leaves 1")));

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "timed-out", "{outcome:?}");
    let log = out_log(&case);
    let note = Regex::new(r"(?m)^gate: note: the box's ceiling kill left 1 process\(es\) running in job \S+\r?$").expect("the pattern compiles");
    assert!(note.is_match(&log), "the box's note is in the log: {log}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no stop");
    assert!(
        work_folder(&case).join("made-on-box.txt").exists(),
        "the killed command wrote its file on the builder: {outcome:?}"
    );
    assert!(
        !case.folder().join("made-on-box.txt").exists(),
        "the file the killed command wrote is not synced back: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("gate: synced back"), "{outcome:?}");
}

/// How long the builder may take to stop the quiet command of a gate killed under it and free the work folder: a hang
/// guard, since the box finds its client gone within the 200 ms heartbeat period the case gives it.
const KILLED_GATE_GUARD: Duration = Duration::from_secs(60);

/// The routed command of a case that killed its gate, held open so its pid names it alone, and ended on drop while it
/// still runs: a failing case leaves no command running, so its box, which runs the suite's `gate.exe`, ends too.
struct EndedOnDrop(gate_win32::StoppableProcess);

impl EndedOnDrop {
    /// Whether the command has ended.
    fn ended(&self) -> bool {
        matches!(self.0.wait(Duration::ZERO), Ok(true))
    }
}

impl Drop for EndedOnDrop {
    fn drop(&mut self) {
        if !self.ended() {
            // The case has already failed on its own assertion; this is its clean-up, best effort.
            let _ = self.0.terminate(1);
        }
    }
}

/// A gate killed outright, as a task runner's hard stop ends it, makes no stop call; ssh goes with the gate's job, and
/// the box, which outlives it as a builder's does, has its streams closed under it. Its command writes nothing, yet the
/// box's heartbeat finds stderr closed within a period, stops the command's job and lets go of the work folder's lock.
#[test]
fn a_killed_gate_s_quiet_routed_command_frees_the_builder_s_work_folder() {
    let case = client_case("client-killed-quiet");
    let steps = ssh_steps(&case, "ssh", &["ok", "away"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "pid-to", "tool-pid.log", "sleep", "120000"]);
    gate.env(BOX_SEAMS_VARIABLE, "--test-heartbeat-ms 200");
    let running = start(gate);
    running.wait_until("the run call", || calls(&steps).len() >= 2);
    let work = work_folder(&case);
    let pid_file = work.join("tool-pid.log");
    let read_pid = || fs::read_to_string(&pid_file).ok().and_then(|text| text.trim().parse::<u32>().ok());
    running.wait_until("the routed command's pid file", || read_pid().is_some());
    let pid = read_pid().expect("the pid file holds a pid");
    let tool = EndedOnDrop(
        gate_win32::StoppableProcess::open(pid)
            .expect("the routed command can be opened")
            .expect("the routed command runs"),
    );
    let lock = work.with_file_name(format!(
        "{}.lock",
        work.file_name().expect("the work folder has a name").to_string_lossy()
    ));

    drop(running.kill());

    let deadline = Instant::now() + KILLED_GATE_GUARD;
    let tool_gone = || tool.ended();
    let lock_free = || fs::OpenOptions::new().read(true).share_mode(0).open(&lock).is_ok();
    while !(tool_gone() && lock_free()) {
        assert!(
            Instant::now() < deadline,
            "{} s after the gate was killed, the command {pid} runs: {}, the work folder's lock is held: {}",
            KILLED_GATE_GUARD.as_secs(),
            !tool_gone(),
            !lock_free()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// The run call's output floods the log past its cap before the box kills the command, so the box's kill line is not
/// in the log: the verdict comes from the box's kill tag all the same.
#[test]
fn a_box_kill_whose_kill_line_passed_the_log_cap_is_still_timed_out() {
    let case = client_case("client-box-kill-capped");
    let steps = ssh_steps(&case, "ssh", &["ok", "lines 200 1000", "ok", "ok"]);
    let tuned = Tuned {
        timeout: "1",
        extra: &["--test-remote-log-cap-bytes", LOG_CAP],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "sleep", "600000"]);
    gate.env(BOX_SEAMS_VARIABLE, FREE_BOX);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let log = out_log(&case);
    assert_eq!(cuts(&log), 1, "the run call's output passed the cap: {log}");
    assert!(!log.contains("TIMED OUT"), "the box's kill line is past the cap: {log}");
    assert_eq!(verdict(&case), "timed-out", "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no stop");
}

/// The real box runs a command that writes a file, says a kill line of its own and exits 124 with no kill tag: an
/// ordinary status, so the run is no kill and its file is synced back.
#[test]
fn a_124_of_the_command_s_own_with_no_kill_tag_is_no_kill() {
    let case = client_case("client-own-124");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok"]);
    let command = [
        r".\tool.exe",
        "mark",
        "made-on-box.txt",
        "err",
        "gate: TIMED OUT on builder after 1 s of load-adjusted time",
        "exit",
        "124",
    ];

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &Tuned::default(), &command));

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "failed");
    assert_eq!(calls(&steps), ["preflight", "run"], "nothing stopped");
    assert!(
        case.folder().join("made-on-box.txt").exists(),
        "the file the command wrote is synced back: {outcome:?}"
    );
    assert!(outcome.stderr.contains("gate: synced back 1 file(s): made-on-box.txt"), "{outcome:?}");
}

/// The `--timeout` of a case whose push is held past it, in seconds: the command's ceiling, which the push must not
/// count against.
const SHORT_CEILING: &str = "2";

/// Starts `gate`, whose push the stand-in holds on `go` as the second call of `steps`, and lets the push go once it has
/// been held past [`SHORT_CEILING`]: the push takes at least that long, however the machine runs. A gate that ended
/// before its push reached the stand-in is not waited for. The running gate, and when it was started.
fn held_past_the_ceiling(gate: Command, steps: &Path, go: &Go) -> (Running, Instant) {
    let begun = Instant::now();
    let mut running = start(gate);
    wait_until("the push, or the gate's end", || calls(steps).len() >= 2 || !running.is_running());
    let ceiling: u64 = SHORT_CEILING.parse().expect("the ceiling is a number");
    thread::sleep(Duration::from_secs(ceiling) + Duration::from_millis(500));
    fs::write(go.path(), "").expect("the go file can be made");
    (running, begun)
}

/// The run call is given a backstop of its own far past any wait, so only the push could pass [`SHORT_CEILING`].
#[test]
fn a_push_slower_than_the_command_s_ceiling_is_not_cut_by_it() {
    let case = client_case("client-slow-push");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok", "ok", "ok"]);
    let tuned = Tuned {
        kind: "local-ssh",
        timeout: SHORT_CEILING,
        extra: &["--test-remote-backstop-ms", "600000"],
        ..Tuned::default()
    };
    let gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]);

    let (running, _) = held_past_the_ceiling(gate, &steps, &go);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: pushed snapshot "), "the push finished: {outcome:?}");
    assert!(!outcome.stderr.contains("unreachable"), "no fallback: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
    assert_eq!(&calls(&steps)[..3], ["preflight", "git-receive-pack", "run"]);
}

/// The push is held past the ceiling, then the run call is held until the client's backstop kills it: the backstop
/// counts from the run call's start, so the run ends no sooner than the held push and the whole backstop after it.
#[test]
fn a_run_call_past_its_backstop_is_cut_only_after_the_whole_backstop_from_its_own_start() {
    let case = client_case("client-command-ceiling");
    let go = Go(case.folder().join("ssh").join("go"));
    let held = format!("hold {}", shown(go.path()));
    let steps = ssh_steps(&case, "ssh", &["ok", &held, &format!("hold {}", never(&case)), "ok"]);
    let tuned = Tuned {
        kind: "local-ssh",
        timeout: SHORT_CEILING,
        extra: &["--test-remote-backstop-ms", "2000"],
        ..Tuned::default()
    };
    let gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]);

    let (running, begun) = held_past_the_ceiling(gate, &steps, &go);
    let outcome = running.finish();
    let took = begun.elapsed();

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    // The run's work folder is new, so its 2 s ceiling is raised to 4 s, which the line names.
    assert!(
        outcome
            .stderr
            .contains("no end after 2 s of wall time (5 x the 4 s ceiling + 60 s); killed the run call and stopped the command"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains("unreachable"), "the push was not cut: {outcome:?}");
    assert_eq!(verdict(&case), "backstop");
    assert!(took >= Duration::from_millis(4500), "the held push, then the whole backstop: {took:?}");
    let made = calls(&steps);
    assert!(
        made_but_maybe(&made, &["preflight", "git-receive-pack", "run", "stop"], "run"),
        "{made:?}"
    );
}

#[test]
fn a_stalled_preflight_falls_back_unreachable_and_runs_here() {
    let case = client_case("client-stalled-preflight");
    let steps = ssh_steps(&case, "ssh", &[&format!("hold {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "preflight", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]);
    gate.env(VOLUME_STEP_VARIABLE, "ok");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote builder unreachable: the preflight stalled"),
        "{outcome:?}"
    );
    assert!(outcome.stderr.contains(UNREACHABLE_LINE), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    let made = calls_without(&steps, "preflight");
    assert_eq!(
        made,
        ["volume"],
        "one volume call and nothing after it: no stop, the command never started"
    );
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

/// A run whose preflight is cut for a stall, with `extra` added before the command: the case, the steps and the gate, not
/// started.
fn stalled_preflight_gate(name: &str, extra: &[&str]) -> (Case, PathBuf, Command) {
    let case = client_case(name);
    let steps = ssh_steps(&case, "ssh", &[&format!("hold {}", never(&case))]);
    let mut watch = vec!["--test-remote-watch-call", "preflight", "--test-stall-ms", WATCHED_MS];
    watch.extend_from_slice(extra);
    let tuned = Tuned {
        extra: &watch,
        ..Tuned::default()
    };
    let gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]);
    (case, steps, gate)
}

/// The run of [`stalled_preflight_gate`] started as [`started_with_a_parked_volume`] says: the case, the steps, the
/// running gate and the go file.
fn stalled_preflight_parked(name: &str, extra: &[&str]) -> (Case, PathBuf, Running, Go) {
    let (case, steps, gate) = stalled_preflight_gate(name, extra);
    let (running, go) = started_with_a_parked_volume(&case, gate, "");
    (case, steps, running, go)
}

#[test]
fn a_stalled_preflight_on_a_wedged_volume_falls_back_wedged_and_runs_here() {
    let (case, steps, running, go) = stalled_preflight_parked("client-stalled-preflight-wedged", &[]);
    fs::write(go.path(), "").expect("the parked write can be let go");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: remote {HOST} wedged: the preflight stalled and a write to its work volume has not returned");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    let fallback = format!("gate: remote {HOST} wedged; running here");
    assert!(outcome.stderr.lines().any(|said| said == fallback), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls_without(&steps, "preflight"), ["volume"]);
    assert_eq!(fallbacks(&events(&case)), ["wedged"]);
}

#[test]
fn a_ctrl_c_during_a_stalled_preflight_s_volume_check_ends_the_run_with_no_fallback() {
    let interrupted = ["--test-remote-interrupt-at", "volume"];
    let (case, steps, gate) = stalled_preflight_gate("client-stalled-preflight-volume-ctrl-c", &interrupted);

    let outcome = interrupted_on_a_wedged_volume(&case, gate, "");

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "nothing runs here: {outcome:?}");
    assert_eq!(calls_without(&steps, "preflight"), ["volume"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "{outcome:?}");
}

#[test]
fn a_stalled_preflight_on_an_answering_work_volume_says_so_and_falls_back_unreachable() {
    let case = client_case("client-stalled-preflight-answers");
    fs::create_dir_all(case.folder().join("builder")).expect("the builder root can be made");
    let steps = ssh_steps(&case, "ssh", &[&format!("hold {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "preflight", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]);
    gate.env(VOLUME_STEP_VARIABLE, "ok")
        .env(BOX_SEAMS_VARIABLE, "--test-volume-window-ms 40000");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: remote {HOST} unreachable: the preflight stalled; its work volume answers");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(outcome.stderr.contains(UNREACHABLE_LINE), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls_without(&steps, "preflight"), ["volume"]);
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

#[test]
fn a_stalled_preflight_whose_volume_check_gives_no_evidence_keeps_today_s_line() {
    for (name, step) in [("exit-2", "exit 2"), ("drop", "drop")] {
        let case = client_case(&format!("client-stalled-preflight-no-evidence-{name}"));
        let steps = ssh_steps(&case, "ssh", &[&format!("hold {}", never(&case))]);
        let tuned = Tuned {
            extra: &["--test-remote-watch-call", "preflight", "--test-stall-ms", WATCHED_MS],
            ..Tuned::default()
        };
        let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]);
        gate.env(VOLUME_STEP_VARIABLE, step);

        let outcome = finish(gate);

        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        let line = format!("gate: remote {HOST} unreachable: the preflight stalled");
        let said = outcome.stderr.lines().filter(|said| *said == line).count();
        assert_eq!(said, 1, "{name}: today's line once, byte for byte: {outcome:?}");
        assert!(outcome.stdout.contains("ran here"), "{name}: {outcome:?}");
        assert_eq!(
            calls_without(&steps, "preflight"),
            ["volume"],
            "{name}: one volume call and nothing after it"
        );
        assert_eq!(fallbacks(&events(&case)), ["unreachable"], "{name}");
    }
}

#[test]
fn a_stalled_push_on_a_wedged_volume_falls_back_wedged_and_runs_here() {
    let case = client_case("client-stalled-push-wedged");
    let event = stuck_event_name(&case.folder().join("builder"));
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", never(&case))]);
    let tuned = Tuned {
        kind: "local-ssh",
        extra: &["--test-remote-watch-call", "push", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]);
    gate.env(VOLUME_STEP_VARIABLE, "ok").env(
        BOX_SEAMS_VARIABLE,
        format!("--test-volume-park {} --test-volume-window-ms 200", shown(go.path())),
    );
    let running = start(gate);
    running.wait_until("the volume check's stuck event", || {
        NamedEvent::open_existing(&event).expect("the event can be looked for").is_some()
    });
    fs::write(go.path(), "").expect("the parked write can be let go");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: remote {HOST} wedged: the push stalled and a write to its work volume has not returned");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls_without(&steps, "git-receive-pack"), ["preflight", "volume"]);
    assert_eq!(fallbacks(&events(&case)), ["wedged"]);
}

#[test]
fn a_stalled_preflight_on_a_wedged_volume_pinned_to_the_builder_ends_without_running_here() {
    let (case, steps, running, go) = stalled_preflight_parked("client-stalled-preflight-wedged-pinned", &["--builder", HOST]);
    fs::write(go.path(), "").expect("the parked write can be let go");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = format!("gate: remote {HOST} wedged; --builder given, so not running here");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "the command did not run: {outcome:?}");
    assert_eq!(calls_without(&steps, "preflight"), ["volume"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "a pinned run journals no fallback");
}

/// Through `local-ssh`, the stand-in is git's ssh for the push, whose standard error git passes on as its own.
#[test]
fn a_push_whose_progress_updates_pass_64_kib_together_is_not_cut() {
    let case = client_case("client-push-progress");
    let steps = ssh_steps(&case, "ssh", &["ok", "progress-ok 70000", "ok", "ok"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "out", "ran there"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("longer than 64 KiB"), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "routed, not fallen back");
    let made = calls(&steps);
    assert_eq!(
        made.get(..3),
        Some(&["preflight".to_owned(), "git-receive-pack".to_owned(), "run".to_owned()][..]),
        "{made:?}"
    );
}

#[test]
fn a_preflight_line_longer_than_64_kib_falls_back_unreachable_and_runs_here() {
    let case = client_case("client-preflight-flood");
    let steps = ssh_steps(&case, "ssh", &["flood 70000"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains("gate: remote builder unreachable: the preflight sent a line longer than 64 KiB"),
        "{outcome:?}"
    );
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "no stop: the command never started");
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

#[test]
fn a_stall_window_under_15_s_is_raised_to_15() {
    let case = client_case("client-stall-floor");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    // The raised window is the run call's; the preflight gets a hang guard of its own, so only the call under the floor
    // can be cut.
    let tuned = Tuned {
        stall: "3",
        extra: &["--test-remote-watch-call", "preflight", "--test-stall-ms", "600000"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let raised = "gate: --stall 3 raised to 15 for a remote run (heartbeats come every 5 s)";
    assert_eq!(outcome.stderr.matches(raised).count(), 1, "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

#[test]
fn a_stop_that_does_not_finish_is_given_up() {
    let case = client_case("client-stop-hangs");
    let hold = format!("hold {}", never(&case));
    let steps = ssh_steps(&case, "ssh", &["ok", &hold, &hold]);
    let tuned = Tuned {
        extra: &[
            "--test-remote-watch-call",
            "run",
            "--test-stall-ms",
            WATCHED_MS,
            "--test-remote-bound-ms",
            "200",
        ],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]);
    gate.env(VOLUME_STEP_VARIABLE, "ok");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: stopping the command on builder did not finish in 1 s"),
        "{outcome:?}"
    );
    // The run call and the stop are each killed 300 or 200 ms after they start, either maybe before the stand-in logs it.
    let made = calls(&steps);
    let logged: Vec<&str> = ["preflight", "run", "stop", "volume"]
        .into_iter()
        .filter(|verb| made.iter().any(|call| call == verb))
        .collect();
    assert!(
        made.first().is_some_and(|call| call == "preflight") && made == logged.as_slice(),
        "{made:?}"
    );
}

#[test]
fn a_ctrl_c_during_the_run_call_stops_the_command() {
    let case = client_case("client-ctrl-c-run");
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("say-hold started {}", never(&case)), "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "run"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    // The interrupt comes once the run call wrote its first byte, by when the stand-in has logged its call.
    assert_eq!(calls(&steps), ["preflight", "run", "stop"], "the command is stopped");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_ctrl_c_during_the_preflight_stops_nothing() {
    let case = client_case("client-ctrl-c-preflight");
    let steps = ssh_steps(&case, "ssh", &[&format!("say-hold started {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "preflight"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    // The interrupt comes once the preflight wrote its first byte, by when the stand-in has logged its call.
    assert_eq!(calls(&steps), ["preflight"], "no stop: the command never started");
    assert!(!outcome.stdout.contains("ran here"), "nothing ran here: {outcome:?}");
}

/// The line a Ctrl+C that stops the command says before the stop call, with that call's bound, 30 s unless a seam
/// sets it.
const STOPPING_LINE: &str = "gate: stopping the command on builder (up to 30 s)";
/// What that line starts with, whatever its bound.
const STOPPING: &str = "gate: stopping the command on builder (up to ";

#[test]
fn a_ctrl_c_says_once_what_the_stop_waits_for() {
    let case = client_case("client-ctrl-c-says-stop");
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("say-hold running-there {}", never(&case)), "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "run"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop"], "the command is stopped");
    assert_eq!(outcome.stderr.matches(STOPPING).count(), 1, "said once: {outcome:?}");
    let said = outcome.stderr.find(STOPPING_LINE).expect("the stop's line is said on stderr");
    let ended = outcome.stderr.find("gate: FAILED (status").expect("the run's end is said");
    assert!(said < ended, "said before the run ends: {outcome:?}");
    let log = out_log(&case);
    assert_eq!(log.matches(STOPPING).count(), 1, "logged once: {log}");
    // The interrupt comes after the run call's first line, which the log keeps before anything said after it.
    let interrupted = log.find("running-there").expect("the run call's first line is logged");
    let logged = log.find(STOPPING_LINE).expect("the stop's line is logged");
    assert!(interrupted < logged, "said after the Ctrl+C: {log}");
}

#[test]
fn a_second_ctrl_c_during_the_stop_adds_nothing() {
    let case = client_case("client-ctrl-c-twice");
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("say-hold running-there {}", never(&case)), "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "stop"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "the run still ends: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop"], "the command is stopped once");
    assert_eq!(outcome.stderr.matches(STOPPING).count(), 1, "said once: {outcome:?}");
    assert!(outcome.stderr.contains(STOPPING_LINE), "{outcome:?}");
    let log = out_log(&case);
    assert_eq!(log.matches(STOPPING).count(), 1, "logged once: {log}");
}
