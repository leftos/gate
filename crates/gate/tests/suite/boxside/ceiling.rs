//! A box run's load-adjusted ceiling, and the lines that say how its command ended.

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use gate_wire::stamp::{Tag, is_process_line, unstamped};
use gate_wire::{CpuUsed, cpu_prefix, cpu_used};
use regex::Regex;
use serde_json::{Value, json};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use super::calls::{FLOOD_LINES, Unread, box_call, ended_while_unread, first_flooded, flood, payload, unflooded};
use super::fixtures::{
    ENDLESS, HALF_WRITTEN, adjusted_seconds, after_checkout, back_none_said, backdated, field, has_ref, killed_mid_write, lines_starting,
    peak_commit_said, peak_left_out, ran_next, run_box, run_box_with_seams, snapshot, started_line, status_said,
};
use crate::support::{Case, FAKE_TOOL, HANG_GUARD, Outcome, box_payload, shown, wait_until_closed};

/// The place of the one line of `outcome`'s stderr that starts with `prefix`.
fn place_of(outcome: &Outcome, prefix: &str) -> usize {
    assert_eq!(lines_starting(outcome, prefix).len(), 1, "one {prefix} line: {outcome:?}");
    outcome.stderr.lines().position(|line| line.starts_with(prefix)).expect("counted above")
}

/// The place and the figure of the one `gate-remote-cpu:` line in `outcome`'s stderr, which names the nonce of
/// `payload`.
fn cpu_said(outcome: &Outcome, payload: &Value) -> (usize, CpuUsed) {
    let at = place_of(outcome, "gate-remote-cpu:");
    let line = outcome.stderr.lines().nth(at).expect("it was just found");
    let used = line.strip_prefix(&cpu_prefix(field(payload, "Nonce"))).and_then(cpu_used);
    (at, used.expect("this run's CPU line carries a figure"))
}

/// The texts of the process lines in `outcome`'s stderr, in order.
fn process_texts(outcome: &Outcome) -> Vec<&str> {
    outcome
        .stderr
        .lines()
        .map(unstamped)
        .filter(|line| line.tag == Some(Tag::Gat) && is_process_line(line.text))
        .map(|line| line.text)
        .collect()
}

/// `gate box run` of `wanted`, whose command's `tools` processes of fake-tool all wait for the file `go`, to its end, its
/// lines as they came: stamped, the process lines among them. `go` is made only once each of them has its spawn line, so
/// none ends before the box could open it, which would leave it a `missed` line that names no program.
fn let_go_once_named(case: &Case, wanted: &Value, tools: usize, go: &Path) -> Outcome {
    let running = box_call(case, &["box", "run"], &payload(wanted)).start();
    running.wait_for_stderr_where("the spawn line of each process of the command", |said| {
        let named = |line: &&str| line.contains(" gat spawn pid=") && line.to_lowercase().ends_with(" fake-tool.exe");
        said.lines().filter(named).count() == tools
    });
    fs::write(go, "").expect("the go file can be written");
    running.finish()
}

/// How many processes the process lines of `outcome` say joined the job, one they missed the name of included, but for the
/// box's donor: the command's own, and the console host the system starts for their console.
fn own_processes(outcome: &Outcome) -> u32 {
    let texts = process_texts(outcome);
    let spawns = texts.iter().filter(|text| text.starts_with("spawn pid=")).count();
    u32::try_from(spawns).expect("a run starts few processes").saturating_sub(1)
}

#[test]
fn box_run_past_its_load_adjusted_ceiling_is_killed_with_the_ruled_line_and_124() {
    let case = Case::new("box_run_ceiling_kill");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", "new.txt", "err", "started", "sleep", "600000"]);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    // The whole machine free, so the clock runs with wall time however loaded the machine running the case is.
    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let kill = Regex::new(
        r"^gate: TIMED OUT on builder after 1 s of load-adjusted time \(wall \d+ s, machine free 100% on average\); killed .+ and its children$",
    )
    .expect("the pattern compiles");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let at = said.iter().position(|line| kill.is_match(line));
    assert!(at.is_some(), "the kill line: {outcome:?}");
    let at = at.expect("it is there");
    assert_eq!(
        said.get(at + 1).copied(),
        Some(format!("gate-remote-killed: {} timed-out", field(&payload, "Nonce")).as_str()),
        "the kill tag right after the kill line: {outcome:?}"
    );
    assert!(adjusted_seconds(&outcome, &payload) >= 1.0, "the clock reached the ceiling: {outcome:?}");
    assert!(
        lines_starting(&outcome, "gate-remote-status:").is_empty(),
        "a killed command says no status line: {outcome:?}"
    );
    assert!(
        Path::new(field(&payload, "Work")).join("new.txt").exists(),
        "the killed command changed the tree"
    );
    assert!(
        !has_ref(&payload, "refs/gate-back/k"),
        "a killed command's tree gets no back commit: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_after_a_ceiling_kill_removes_what_the_killed_command_wrote_and_keeps_older_outputs() {
    let case = Case::new("box_run_after_kill_outputs");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\Release\old.dll", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    // The first run is an earlier build that finished; the second is killed by the box's ceiling mid-build.
    let work = killed_mid_write(&case, &payload);
    // Older than the clear's slack, as an output of a build that finished minutes before the killed one.
    backdated(&work.join(r"bin\Release\old.dll"), Duration::from_mins(5));

    let third = run_box(&case, &ran_next(&payload));

    assert_eq!(third.code, Some(0), "{third:?}");
    assert!(
        !work.join(HALF_WRITTEN).exists(),
        "the next run removes what the killed command wrote before its own command: {third:?}"
    );
    assert!(
        work.join(r"bin\Release\old.dll").exists(),
        "an output written before the killed command started is kept, so the folder stays warm: {third:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_box_kill_of_a_payload_with_no_host_names_no_builder() {
    let case = Case::new("box_run_ceiling_no_host");
    let mut payload = box_payload(&case, "k", ENDLESS);
    payload["Timeout"] = json!(1);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let kill =
        Regex::new(r"^gate: TIMED OUT after 1 s of load-adjusted time \(wall \d+ s, machine free 100% on average\); killed .+ and its children$")
            .expect("the pattern compiles");
    assert!(
        outcome.stderr.lines().any(|line| kill.is_match(line)),
        "the kill line without a host: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("TIMED OUT on"), "{outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_loaded_box_lets_a_command_run_past_its_wall_ceiling_while_under_its_adjusted_one() {
    let case = Case::new("box_run_ceiling_loaded");
    // 3.5 s of wall time past a 3 s ceiling; at 5% free the clock counts a twentieth of it.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "sleep", "3500", "out", "done", "exit", "0"]);
    payload["Timeout"] = json!(3);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "5"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "done\n", "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-killed:").is_empty(), "{outcome:?}");
    assert!(adjusted_seconds(&outcome, &payload) < 3.0, "under the ceiling: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_box_whose_sampler_fails_kills_only_at_the_backstop_and_says_no_adjusted_time() {
    let case = Case::new("box_run_ceiling_sampler_failed");
    let mut payload = box_payload(&case, "k", ENDLESS);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-sampler-fail", "true"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate: sampler failed:"),
        ["gate: sampler failed: --test-box-sampler-fail makes every sample fail (test seam only); watching by wall time only"],
        "said once: {outcome:?}"
    );
    assert!(
        lines_starting(&outcome, "gate: TIMED OUT").is_empty(),
        "no wall-time ceiling: {outcome:?}"
    );
    let backstop = Regex::new(concat!(
        r"^gate: BACKSTOP on builder: (\d+) s of wall time \(5 x 1 s ceiling, machine load unknown: the sampler failed\); ",
        r"killed .+ and its children$",
    ))
    .expect("the pattern compiles");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let at = said.iter().position(|line| backstop.is_match(line));
    assert!(at.is_some(), "the backstop line: {outcome:?}");
    let at = at.expect("it is there");
    let wall: u64 = backstop.captures(said[at]).expect("it matched")[1].parse().expect("whole seconds");
    assert!(wall >= 5, "five ceilings of wall time: {outcome:?}");
    assert_eq!(
        said.get(at + 1).copied(),
        Some(format!("gate-remote-killed: {} backstop", field(&payload, "Nonce")).as_str()),
        "{outcome:?}"
    );
    assert!(lines_starting(&outcome, "gate-remote-adjusted:").is_empty(), "{outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_payload_with_no_timeout_gives_the_command_no_ceiling_on_the_box() {
    let case = Case::new("box_run_ceiling_none");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "sleep", "1500", "out", "done", "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&payload), status_said(&payload, 0), back_none_said(&payload)),
        "no kill, no adjusted line, its status, and the command changed nothing: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_box_run_that_ends_by_itself_says_its_load_adjusted_seconds() {
    let case = Case::new("box_run_ceiling_adjusted");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "e1", "exit", "3"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(adjusted_seconds(&outcome, &payload) < 600.0, "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-killed:").is_empty(), "{outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let output = said.iter().position(|line| *line == "e1");
    let adjusted = said.iter().position(|line| line.starts_with("gate-remote-adjusted:"));
    assert!(
        output.is_some() && output < adjusted,
        "the adjusted line comes after the command's drained output: {outcome:?}"
    );
}

#[test]
fn a_box_run_says_its_command_s_whole_status_after_its_output_and_exits_with_it() {
    let case = Case::new("box_run_status_whole");
    // 0xC0000005, an access violation, which fake-tool takes as a signed 32-bit status.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "e1", "exit", "-1073741819"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(-1_073_741_819), "the command's whole status: {outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate-remote-status:"),
        [status_said(&payload, 3_221_225_477)],
        "one status line, unsigned: {outcome:?}"
    );
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let output = said.iter().position(|line| *line == "e1");
    let status = said.iter().position(|line| line.starts_with("gate-remote-status:"));
    assert!(
        output.is_some() && output < status,
        "the status line comes after the command's drained output: {outcome:?}"
    );
}

#[test]
fn a_box_run_whose_command_passes_says_status_0() {
    let case = Case::new("box_run_status_zero");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "done", "exit", "0"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines_starting(&outcome, "gate-remote-status:"), [status_said(&payload, 0)], "{outcome:?}");
}

#[test]
fn a_box_run_with_no_timeout_says_its_status_with_no_adjusted_line() {
    let case = Case::new("box_run_status_no_ceiling");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "256"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(256), "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-adjusted:").is_empty(), "no ceiling: {outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate-remote-status:"),
        [status_said(&payload, 256)],
        "{outcome:?}"
    );
}

#[test]
fn a_box_run_says_its_command_s_peak_commit_right_before_its_status() {
    // What the command commits, and far more than it, its console and its donor add to that, in bytes.
    const COMMITTED: u64 = 256 * 1024 * 1024;
    const FAR_OVER: u64 = 4 * COMMITTED;
    let case = Case::new("box_run_peak_commit");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "commit-mib", "256", "err", "e1", "exit", "3"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    let (at, bytes) = peak_commit_said(&outcome, &payload);
    assert!((COMMITTED..FAR_OVER).contains(&bytes), "the command held 256 MiB: {outcome:?}");
    assert_eq!(
        place_of(&outcome, "gate-remote-status:"),
        at + 1,
        "right before the status line: {outcome:?}"
    );
    assert!(place_of(&outcome, "e1") < at, "after the command's drained output: {outcome:?}");
}

#[test]
fn a_box_run_says_its_command_s_cpu_and_own_processes_before_its_status() {
    let case = Case::new("box_run_cpu");
    let go = case.folder().join("go");
    let go_text = shown(&go);
    // The command starts a second process, which runs to its own end.
    let mut wanted = box_payload(&case, "k", &[FAKE_TOOL, "err", "e1", "spawn-wait", &go_text, "wait", &go_text]);
    snapshot(&case, &mut wanted, &[("a.txt", "a\n")]);

    let outcome = let_go_once_named(&case, &wanted, 2, &go);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let (at, used) = cpu_said(&outcome, &wanted);
    assert!(at < place_of(&outcome, "gate-remote-status:"), "before the status line: {outcome:?}");
    let output = outcome.stderr.lines().position(|line| unstamped(line).text == "e1");
    assert!(
        output.is_some_and(|output| output < at),
        "after the command's drained output: {outcome:?}"
    );
    assert!(!used.at_least, "the job counts every process: {outcome:?}");
    assert_eq!(used.processes, own_processes(&outcome), "the box's donor left out: {outcome:?}");
}

#[test]
fn a_box_run_s_cpu_by_program_line_is_its_last_process_line() {
    let case = Case::new("box_run_cpu_by_program");
    let go = case.folder().join("go");
    let mut wanted = box_payload(&case, "k", &[FAKE_TOOL, "wait", &shown(&go), "exit", "3"]);
    snapshot(&case, &mut wanted, &[("a.txt", "a\n")]);

    let outcome = let_go_once_named(&case, &wanted, 1, &go);

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    let texts = process_texts(&outcome);
    let last = texts.last().expect("the run has process lines");
    let programs = Regex::new(r"^gate: cpu by program: .*\bfake-tool\.exe \d+\.\d s in 1(?:,|$)").expect("the pattern is valid");
    assert!(programs.is_match(last), "after the last exit line: {texts:#?}");
    assert_eq!(
        texts.iter().filter(|text| text.starts_with("gate: cpu ")).count(),
        1,
        "said once, and no total from the box: {texts:#?}"
    );
}

#[test]
fn a_command_the_box_s_ceiling_kills_has_its_cpu_said_before_the_kill_tag() {
    let case = Case::new("box_run_cpu_killed");
    let mut wanted = box_payload(&case, "k", ENDLESS);
    wanted["Timeout"] = json!(1);
    wanted["Host"] = json!("builder");
    snapshot(&case, &mut wanted, &[("a.txt", "a\n")]);

    let seams = ["box", "--test-box-sample-ms", "20", "--test-box-free-percent", "100", "run"];
    let outcome = box_call(&case, &seams, &payload(&wanted)).start().finish();

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let (at, used) = cpu_said(&outcome, &wanted);
    assert!(at < place_of(&outcome, "gate-remote-killed:"), "before the kill tag: {outcome:?}");
    assert!(!used.at_least, "the job counts every process: {outcome:?}");
    assert_eq!(used.processes, own_processes(&outcome), "the box's donor left out: {outcome:?}");
    wait_until_closed(Path::new(field(&wanted, "Lock")));
}

#[test]
fn a_box_run_with_no_timeout_says_its_command_s_peak_commit_too() {
    let case = Case::new("box_run_peak_commit_no_ceiling");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "commit-mib", "256"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-adjusted:").is_empty(), "no ceiling: {outcome:?}");
    let (at, bytes) = peak_commit_said(&outcome, &payload);
    assert!(bytes >= 256 * 1024 * 1024, "the command held 256 MiB: {outcome:?}");
    assert_eq!(
        place_of(&outcome, "gate-remote-status:"),
        at + 1,
        "right before the status line: {outcome:?}"
    );
}

#[test]
fn a_command_the_box_s_ceiling_kills_has_its_peak_commit_said_before_the_kill_tag() {
    let case = Case::new("box_run_peak_commit_killed");
    let mut payload = box_payload(&case, "k", ENDLESS);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    // The kill may come before a starved command has run at all, so only its job's having held something is certain.
    let (at, bytes) = peak_commit_said(&outcome, &payload);
    assert!(bytes > 0, "the job held a process: {outcome:?}");
    assert!(at < place_of(&outcome, "gate-remote-killed:"), "before the kill tag: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// One `box run` under a ceiling of `timeout` seconds, `seams` before its verb, whose stream `unread` its command floods
/// while no one reads it ([`ended_while_unread`]), what `hold` makes of the payload held until the command has ended: its
/// payload and outcome, `None` when the ceiling killed the command before the stream was about full.
fn killed_while_unread<H>(name: &str, unread: Unread, timeout: u64, seams: &[&str], hold: impl FnOnce(&Value) -> H) -> Option<(Value, Outcome)> {
    let case = Case::new(name);
    let pid_file = case.folder().join("command.pid");
    let (pid_word, flood) = (shown(&pid_file), flood());
    let command = [FAKE_TOOL, "pid-to", &pid_word, unread.flooding_step(), FLOOD_LINES, &flood];
    let mut payload = box_payload(&case, "k", &command);
    payload["Timeout"] = json!(timeout);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let mut words = vec!["box", "--test-box-sample-ms", "20", "--test-box-free-percent", "100"];
    words.extend_from_slice(seams);
    words.push("run");
    let call = box_call(&case, &words, &self::payload(&payload));
    let outcome = ended_while_unread(&case, call, (unread, &pid_file), || hold(&payload))?;
    Some((payload, outcome))
}

/// Asserts that `outcome` is the ceiling kill of the run of `payload`, its peak commit said before the kill tag.
fn assert_killed_with_its_peak(outcome: &Outcome, payload: &Value) {
    let said = unflooded(outcome);
    assert_eq!(outcome.code, Some(124), "{said}");
    let (at, bytes) = peak_commit_said(outcome, payload);
    assert!(bytes > 0, "the job held a process: {said}");
    assert!(at < place_of(outcome, "gate-remote-killed:"), "before the kill tag: {said}");
}

/// The end of a killed command waits on no write to the client: a connection that takes no more output keeps neither the
/// ceiling's kill nor the end of the job, and what the box says of the kill comes once the output moves again.
#[test]
fn a_ceiling_kill_ends_the_command_while_the_box_s_output_is_unread() {
    let (payload, outcome) = first_flooded(|| killed_while_unread("box_run_ceiling_kill_unread", Unread::Stdout, 1, &[], |_| ()));

    assert_killed_with_its_peak(&outcome, &payload);
}

/// A kill whose first ending failed ends the job once more at once, not after the drain and its line: with the box's
/// stderr unread, the drain gives up on its readers and that line waits for the client.
#[test]
fn a_ceiling_kill_s_second_end_waits_on_no_write_while_the_box_s_stderr_is_unread() {
    let seams = ["--test-box-kill-misses", "true"];
    let (payload, outcome) = first_flooded(|| killed_while_unread("box_run_ceiling_kill_misses", Unread::Stderr, 1, &seams, |_| ()));

    assert_killed_with_its_peak(&outcome, &payload);
    assert!(
        lines_starting(&outcome, "gate: note:").is_empty(),
        "the second ending left nothing: {}",
        unflooded(&outcome)
    );
}

/// The ceiling reading file of the work folder of `payload`, opened so that nothing can replace it while it is held.
fn held_reading(payload: &Value) -> fs::File {
    let path = format!("{}.ceiling", field(payload, "Work"));
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        // An open that meets the box's own rewrite is refused for a moment.
        match fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path) {
            Ok(held) => return held,
            Err(error) => assert!(Instant::now() < deadline, "the ceiling reading {path} cannot be held: {error}"),
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// A ceiling reading that cannot be rewritten is said with the kill's lines: said as it failed, its line would wait for a
/// client that takes no more output, and the kill behind it. A run killed before a failed rewrite was collected proves
/// nothing: it says no such line, or, for its last rewrite, one collected as the reading ends, after the kill's lines.
#[test]
fn a_ceiling_reading_that_cannot_be_rewritten_delays_no_kill_while_the_box_s_stderr_is_unread() {
    const FAILED: &str = "gate: cannot write the ceiling reading ";
    let proves = |outcome: &Outcome| {
        let place = |start: &str| outcome.stderr.lines().position(|line| line.starts_with(start));
        // A run that says no peak commit line was not the kill, so it is kept for the asserts to fail on.
        place(FAILED).is_some_and(|failed| place("gate-remote-peak-commit:").is_none_or(|peak| failed < peak))
    };
    let (payload, outcome) = first_flooded(|| {
        killed_while_unread("box_run_ceiling_reading_unread", Unread::Stderr, 10, &[], held_reading).filter(|(_, outcome)| proves(outcome))
    });

    assert_killed_with_its_peak(&outcome, &payload);
    assert_eq!(lines_starting(&outcome, FAILED).len(), 1, "said once: {}", unflooded(&outcome));
}

/// How long the case below goes on with fresh runs while the box's 1 s ceiling kills each command before it wrote its
/// output: a hang guard a passing run never reaches.
const WRITTEN_BEFORE_THE_KILL_GUARD: Duration = Duration::from_secs(300);

/// A box run whose command writes `drained` on stderr, then marks a file, then sleeps past its 1 s ceiling, the kill
/// said to leave a process: its payload and outcome, from the first run whose command marked the file, so the output
/// was in the pipe before the kill. A command starved past its ceiling before it wrote is killed with nothing to drain,
/// which proves nothing of the drain, so such a run is followed by a fresh one, up to the hang guard. A run that was
/// not the ceiling kill this case expects is returned at once, so the caller's asserts fail with its own output.
fn killed_after_its_output() -> (Value, Outcome) {
    let guard = Instant::now() + WRITTEN_BEFORE_THE_KILL_GUARD;
    let kill = Regex::new(r"^gate: TIMED OUT on builder after 1 s of load-adjusted time ").expect("the pattern compiles");
    loop {
        let case = Case::new("box_run_ceiling_kill_leaves");
        let written = case.folder().join("written");
        let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "drained", "mark", &shown(&written), "sleep", "600000"]);
        payload["Timeout"] = json!(1);
        payload["Host"] = json!("builder");
        snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
        let seams = [
            "--test-box-sample-ms",
            "20",
            "--test-box-free-percent",
            "100",
            "--test-box-kill-leaves",
            "1",
        ];
        let outcome = run_box_with_seams(&case, &payload, &seams);
        wait_until_closed(Path::new(field(&payload, "Lock")));
        let was_the_kill = outcome.code == Some(124) && outcome.stderr.lines().any(|line| kill.is_match(line));
        if !was_the_kill || written.exists() {
            return (payload, outcome);
        }
        assert!(
            Instant::now() < guard,
            "every command was killed before it wrote its output, until the hang guard: {outcome:?}"
        );
    }
}

#[test]
fn a_box_kill_that_leaves_a_process_says_a_note_then_still_the_kill_line_and_tag_and_124() {
    let (payload, outcome) = killed_after_its_output();

    assert_eq!(outcome.code, Some(124), "a kill whatever its ending left: {outcome:?}");
    let note = Regex::new(r"^gate: note: the box's ceiling kill left 1 process\(es\) running in job \S+$").expect("the pattern compiles");
    let kill = Regex::new(r"^gate: TIMED OUT on builder after 1 s of load-adjusted time ").expect("the pattern compiles");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let drained = said.iter().position(|line| *line == "drained");
    let noted = said.iter().position(|line| note.is_match(line));
    let killed = said.iter().position(|line| kill.is_match(line));
    assert!(
        drained.is_some() && noted.is_some() && killed.is_some(),
        "the output, the note and the kill line: {outcome:?}"
    );
    assert!(
        drained < noted && noted < killed,
        "the drained output, then the note, then the kill line: {outcome:?}"
    );
    let at = killed.expect("it is there");
    assert_eq!(
        said.get(at + 1).copied(),
        Some(format!("gate-remote-killed: {} timed-out", field(&payload, "Nonce")).as_str()),
        "the kill tag right after the kill line: {outcome:?}"
    );
}
