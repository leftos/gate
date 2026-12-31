//! How a box run starts its command, on which token and console, and how `gate box stop` ends it.

use std::fs;
use std::path::{Path, PathBuf};

use gate_win32::{OpenedJob, StoppableProcess};
use proc_table::Win32ProcessTable;
use serde_json::{Value, json};

use super::calls::{ReadBack, StallingClient, box_call, gate_box, path_for_run, payload, ran_ahead};
use super::fixtures::{
    after_checkout, back_none_said, command_record, field, let_go, marks, peak_left_out, renamed, restricted_dacl_line, run_box, run_box_with_env,
    run_box_with_path, snapshot, spawned_pid, start_box, started_line, status_said, stopped_line_for, wait_until_gone,
};
use super::stubs::{IN_BOX_LINE, assert_took_no_slot, box_run_of_a_gate};
use crate::support::{
    Case, Escapee, FAKE_TOOL, Outcome, allow_breakaway, assert_in_order, box_payload, copy_tool, shown, wait_until, wait_until_closed,
};

#[test]
fn box_run_refuses_a_batch_word_cmd_would_expand() {
    let case = Case::new("box_run_batch_refusal");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd", "%PATH%"]);
    snapshot(&case, &mut payload, &[("write.cmd", "@echo x>new.txt\r\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        "gate: a .cmd or .bat command cannot take a word holding a line break or a %NAME% cmd.exe would expand: %PATH%\n"
    );
    assert!(!Path::new(field(&payload, "Work")).join("new.txt").exists(), "the command did not run");
}

#[test]
fn box_run_an_unknown_program_exits_127() {
    let case = Case::new("box_run_unknown_program");
    let mut payload = box_payload(&case, "k", &["gate-suite-no-such-program"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        format!("gate: could not start gate-suite-no-such-program: {}\n", gate_win32::win32_message(2))
    );
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "a command that never started did not leave the tree unchanged: {outcome:?}"
    );
}

/// A bare name holding a dot that is not a `PATHEXT` extension, the shape a versioned Godot exe's derived name has, is
/// found on the box's `PATH` as `<name>.exe`.
#[test]
fn box_run_finds_a_dotted_bare_name_with_exe_appended() {
    let case = Case::new("box_run_dotted_bare_name");
    copy_tool(&case, "fake.tool.v1.exe");
    let mut payload = box_payload(&case, "k", &["fake.tool.v1", "out", "ran", "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[case.folder()])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
}

/// Whether `line` is the box's line for a command it could not give a UTF-8 console, whatever the reason.
fn is_console_fallback(line: &str) -> bool {
    line.strip_prefix("gate: remote could not give the command a UTF-8 console (")
        .and_then(|rest| rest.strip_suffix("); running it on the box's default code page"))
        .is_some_and(|reason| !reason.is_empty())
}

#[test]
fn box_run_gives_the_command_a_utf8_console() {
    let case = Case::new("box_run_utf8_console");
    let mut payload = box_payload(&case, "k", &["cmd", "/d", "/c", "chcp"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "Active code page: 65001\n", "{outcome:?}");
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&payload), status_said(&payload, 0), back_none_said(&payload)),
        "the marker, no fallback, its status, and the command changed nothing: {outcome:?}"
    );

    let mut bytes = renamed(&payload, 1);
    bytes["Command"] = json!([FAKE_TOOL, "bytes", "c3a9e282ac0a"]);
    let outcome = run_box(&case, &bytes);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.raw_stdout, "é€\n".as_bytes(), "non-ASCII bytes arrive intact: {outcome:?}");
    assert_eq!(
        peak_left_out(&bytes, after_checkout(&bytes, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&bytes), status_said(&bytes, 0), back_none_said(&bytes)),
        "{outcome:?}"
    );
}

/// The lines `fake-tool token` prints when `gate box run` starts it, in a case of its own named `name`: the run passes
/// and the box says nothing but its start marker, so the command was given the restricted token rather than the box's.
fn the_commands_token(name: &str) -> Vec<String> {
    let case = Case::new(name);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "token"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&payload), status_said(&payload, 0), back_none_said(&payload)),
        "the marker, no line saying the command keeps the box's token, its status, and nothing changed: {outcome:?}"
    );
    outcome.stdout.lines().map(str::to_owned).collect()
}

#[test]
fn box_run_starts_the_command_non_elevated_owning_its_objects() {
    let lines = the_commands_token("box_run_token");

    assert!(lines.iter().any(|line| line == "not-elevated"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "owner user"), "{lines:?}");
    let dacl = restricted_dacl_line();
    assert!(lines.contains(&dacl), "the restricted token's default DACL, {dacl:?}: {lines:?}");
}

#[test]
fn box_run_falls_back_to_its_own_token_when_the_restricted_start_is_refused() {
    let case = Case::new("box_run_token_refused");
    let count = case.folder().join("count");
    let count_word = shown(&count);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &count_word, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = box_call(&case, &["box", "--test-box-token", "refused", "run"], &self::payload(&payload)).finish_read();

    assert_eq!(outcome.code, Some(0), "the refusal never fails the run: {outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    let fallback = format!(
        "gate: the command runs with the builder session's own token: {}",
        gate_win32::win32_message(5)
    );
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!(
            "{}\n{fallback}\n{}\n{}\n",
            started_line(&payload),
            status_said(&payload, 0),
            back_none_said(&payload)
        ),
        "the marker, then the line saying the command keeps the box's token, its status, then nothing changed: {outcome:?}"
    );
    assert_eq!(marks(&count), "run\n", "the command ran once");
}

#[test]
#[ignore = "needs an elevated session: run on a builder"]
fn box_run_starts_an_elevated_session_s_command_non_elevated() {
    let lines = the_commands_token("box_run_token_elevated");

    assert!(lines.iter().any(|line| line == "not-elevated"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "owner user"), "{lines:?}");
    let integrity = lines
        .iter()
        .find_map(|line| line.strip_prefix("integrity 0x"))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok());
    assert!(integrity.is_some_and(|rid| rid <= 0x2000), "medium integrity or lower: {lines:?}");
    let dacl = restricted_dacl_line();
    assert!(lines.contains(&dacl), "the restricted token's default DACL, {dacl:?}: {lines:?}");
    assert!(
        lines.iter().any(|line| line == "network absent" || line == "network deny-only"),
        "NETWORK absent or deny-only, never enabled: {lines:?}"
    );
}

#[test]
#[ignore = "needs an elevated session on a builder: run by hand over ssh"]
fn box_run_lets_an_elevated_session_s_inner_gate_judge_the_box_job() {
    let case = Case::new("box_inner_gate_elevated");

    let outcome = box_run_of_a_gate(&case, "120", &[FAKE_TOOL, "out", "inner ran"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let stderr: Vec<&str> = outcome.stderr.lines().collect();
    assert!(
        stderr.contains(&IN_BOX_LINE),
        "the unelevated command may open the job to list it: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("ignored GATE_BOX_JOB"), "{outcome:?}");
    assert_took_no_slot(&case, "inner");
}

#[test]
fn box_run_gives_the_command_safe_directory_for_git() {
    let case = Case::new("box_run_safe_directory");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "env",
            "GIT_CONFIG_COUNT",
            "env",
            "GIT_CONFIG_KEY_0",
            "env",
            "GIT_CONFIG_VALUE_0",
        ],
    );
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    // The box inherits no config entries, whatever the environment this suite runs in holds.
    let mut command = box_call(&case, &["box", "run"], &self::payload(&payload));
    command.env_remove("GIT_CONFIG_COUNT");

    let outcome = command.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "1\nsafe.directory\n*\n", "{outcome:?}");
}

#[test]
fn box_run_appends_safe_directory_after_the_callers_git_config_entries() {
    let case = Case::new("box_run_safe_directory_appended");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "env",
            "GIT_CONFIG_COUNT",
            "env",
            "GIT_CONFIG_KEY_2",
            "env",
            "GIT_CONFIG_VALUE_2",
        ],
    );
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_env(&case, &payload, "GIT_CONFIG_COUNT", "2");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "3\nsafe.directory\n*\n", "the entry takes the next index: {outcome:?}");
}

/// The console's donor sits in the command's job until the wait for the command is over, while a gate the run's end
/// spares may still use its console: the run's end leaves the donor running, and the box ends it once the wait is
/// over, with status 0, where the run's end would have given it 124.
#[test]
fn box_run_end_spares_the_console_donor() {
    let case = Case::new("box_run_spares_donor");
    let proceed = case.folder().join("proceed");
    let proceed_word = shown(&proceed);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ready", "wait", &proceed_word, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stdout("ready\n");
    let donor = donor_of(field(&payload, "Job"));

    let_go(&proceed);
    let outcome = running.finish_read();
    let ended = Escapee::exit_code_once_ended(&donor);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(ended, Some(0), "the box ended its donor itself, the run's end did not: {outcome:?}");
}

/// The console's donor of the box whose command runs in the job `job`, opened: the one `cmd.exe` in that job.
fn donor_of(job: &str) -> StoppableProcess {
    let members = OpenedJob::open_to_list(job)
        .expect("the job can be opened")
        .expect("the job exists while its command waits")
        .process_ids()
        .expect("the job's processes are listed");
    let donors: Vec<u32> = Win32ProcessTable
        .snapshot_without_command_lines()
        .into_iter()
        .filter(|process| members.contains(&process.pid) && process.name.eq_ignore_ascii_case("cmd.exe"))
        .map(|process| process.pid)
        .collect();
    assert_eq!(donors.len(), 1, "one donor in the job {members:?}: {donors:?}");
    StoppableProcess::open(*donors.first().expect("checked above"))
        .expect("the donor is looked for")
        .expect("the donor runs while the command waits")
}

#[test]
fn box_run_falls_back_before_the_start_and_runs_the_command() {
    let case = Case::new("box_run_console_fails_before");
    let count = case.folder().join("count");
    let count_word = shown(&count);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &count_word, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = box_call(&case, &["box", "--test-box-console", "fail-before", "run"], &self::payload(&payload)).finish_read();

    assert_eq!(outcome.code, Some(0), "the fallback never fails the run: {outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    let said = peak_left_out(&payload, after_checkout(&payload, &outcome.stderr));
    let said: Vec<&str> = said.lines().collect();
    let marker = started_line(&payload);
    let status = status_said(&payload, 0);
    let back_none = back_none_said(&payload);
    assert!(
        matches!(
            said[..],
            [first, line, ended, none]
                if first == marker && is_console_fallback(line) && ended == status && none == back_none.as_str()
        ),
        "the marker, then one fallback line, its status, then nothing changed: {outcome:?}"
    );
    assert_eq!(marks(&count), "run\n", "the command ran once");
}

#[test]
fn box_run_of_a_command_that_leaves_the_console_runs_once() {
    let case = Case::new("box_run_leaves_console");
    let count = case.folder().join("count");
    let count_word = shown(&count);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "free-console", "mark", &count_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(marks(&count), "run\n", "the command ran once");
    assert!(!outcome.stderr.lines().any(is_console_fallback), "no fallback: {outcome:?}");
}

#[test]
fn box_stop_before_the_launch_stops_the_job() {
    // The box parks with the console's donor already in the job.
    stop_before_the_launch("box_stop_before_launch", &[]);
}

#[test]
fn box_stop_before_the_launch_without_a_donor_stops_the_job() {
    stop_before_the_launch("box_stop_before_launch_no_donor", &["--test-box-console", "fail-before"]);
}

/// A run given `seams` and parked just before its launch, stopped meanwhile, then let go: it fails with the stop line
/// and no console fallback line, its command never ran, and its job holds no process.
fn stop_before_the_launch(name: &str, seams: &[&str]) {
    let case = Case::new(name);
    let park = case.folder().join("park");
    let parked = case.folder().join("park.parked");
    let count = case.folder().join("count");
    let (park_word, count_word) = (shown(&park), shown(&count));
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &count_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let job = field(&payload, "Job");
    let payload_word = self::payload(&payload);
    let mut args = vec!["box"];
    args.extend_from_slice(seams);
    args.extend_from_slice(&["--test-box-park-launch", &park_word, "run"]);
    let running = box_call(&case, &args, &payload_word).start();
    wait_until("the box parked before the launch", || parked.exists());

    let stopped = gate_box(&case, "stop", &payload_word, None);
    let_go(&park);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop before the launch fails the run: {outcome:?}");
    let said = stopped_line_for(job);
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(
        !outcome.stderr.lines().any(is_console_fallback),
        "no fallback line before the stop line: {outcome:?}"
    );
    if let Some(opened) = OpenedJob::open(job).expect("the job can be looked for") {
        let left = opened.process_ids().expect("the job's processes can be listed");
        assert!(left.is_empty(), "no process of the job remains: {left:?}");
    }
    assert!(!count.exists(), "the command never ran");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// How many bytes past the start marker's line fit in a stalled client's pipe: fewer than any line that follows.
const PAST_THE_MARKER: usize = 8;

/// A run whose client stopped reading after the start marker, so its box blocks in the first line of its launch.
struct StalledLaunch {
    client: StallingClient,
    payload: Value,
    /// The file the run's command writes its pid to first.
    pid_file: PathBuf,
}

/// Starts the run of `case` whose client stalls there, both lines of the launch forced by seams.
fn stalled_launch(case: &Case) -> StalledLaunch {
    let park = case.folder().join("park");
    let parked = case.folder().join("park.parked");
    let pid_file = case.folder().join("pid");
    let (park_word, pid_word) = (shown(&park), shown(&pid_file));
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "pid-to", &pid_word, "err", "the command ran"]);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    let seams = ["--test-box-console", "fail-before", "--test-box-token", "refused"];
    let args = [&["box"], &seams[..], &["--test-box-park-launch", &park_word, "run"]].concat();
    let mut client = box_call(case, &args, &self::payload(&payload)).start_with_stalling_client();
    client.read_until("the box parked before the launch", |_| parked.exists());
    client.stall_after(started_line(&payload).len() + PAST_THE_MARKER);
    let_go(&park);
    StalledLaunch { client, payload, pid_file }
}

/// Checks `outcome`, of the run of `payload`, said the start marker, the two lines of the launch, then `last`.
fn said_its_launch_lines(outcome: &Outcome, payload: &Value, last: &str) {
    assert_in_order(
        &outcome.stderr,
        &[
            &started_line(payload),
            "gate: remote could not give the command a UTF-8 console",
            "gate: the command runs with the builder session's own token: ",
            last,
        ],
    );
}

/// Waits until the interrupted-command record of the run of `payload` names its job.
fn wait_until_recorded(payload: &Value) {
    let record = command_record(payload);
    // Unreadable while the box still writes it.
    wait_until("the interrupted-command record naming the run's job", || {
        fs::read_to_string(&record).is_ok_and(|text| text.ends_with(&format!(" {}", field(payload, "Job"))))
    });
}

/// A client that stops reading after the start marker holds up the launch's lines, and with them a command that has not
/// started, rather than one that runs with no watch.
#[test]
fn a_command_whose_launch_lines_are_unread_does_not_start() {
    let case = Case::new("box_launch_lines_unread");
    let StalledLaunch { client, payload, pid_file } = stalled_launch(&case);

    wait_until("the command created in the run's job", || {
        pid_file.exists() || holds_a_process(field(&payload, "Job"))
    });
    let ran_ahead = ran_ahead(&pid_file);
    let outcome = client.finish_read();

    assert!(!ran_ahead, "the command waits for its launch lines to be read: {outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    said_its_launch_lines(&outcome, &payload, "the command ran");
}

/// A box killed while its launch lines block leaves the suspended command behind, so the record that names its job is
/// written before them.
#[test]
fn a_box_waiting_to_say_its_launch_lines_has_recorded_its_command() {
    let case = Case::new("box_launch_lines_recorded");
    let StalledLaunch { client, payload, pid_file } = stalled_launch(&case);

    wait_until("the command created in the run's job", || holds_a_process(field(&payload, "Job")));
    wait_until_recorded(&payload);
    let outcome = client.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    said_its_launch_lines(&outcome, &payload, "the command ran");
    assert!(pid_file.exists(), "the command ran once its lines were read: {outcome:?}");
    assert!(!command_record(&payload).exists(), "the ended command's record is gone: {outcome:?}");
}

#[test]
fn a_stop_while_the_launch_lines_are_unread_starts_nothing_and_leaves_no_record() {
    let case = Case::new("box_launch_lines_stopped");
    let StalledLaunch { client, payload, pid_file } = stalled_launch(&case);
    // Written after the first look at the stop signal, so the stop is for the look after the lines to find.
    wait_until_recorded(&payload);

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = client.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop before the command starts fails the run: {outcome:?}");
    said_its_launch_lines(&outcome, &payload, &stopped_line_for(field(&payload, "Job")));
    assert!(!command_record(&payload).exists(), "no interrupted-command record: {outcome:?}");
    assert!(
        !Path::new(&format!("{}.ran", field(&payload, "Work"))).exists(),
        "no ran record: {outcome:?}"
    );
    assert!(!pid_file.exists(), "the command never ran: {outcome:?}");
}

/// Whether the job `job` exists and holds a process.
fn holds_a_process(job: &str) -> bool {
    OpenedJob::open_to_list(job)
        .expect("the job can be looked for")
        .is_some_and(|job| !job.process_ids().expect("the job's processes are listed").is_empty())
}

#[test]
fn box_stop_ends_a_held_run_and_says_so() {
    let case = Case::new("box_stop_held_run");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "spawn-wait", &go_word, "wait", &go_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(stopped.stdout, format!("gate: remote stopped job {}\n", field(&payload, "Job")));
    assert_eq!(stopped.stderr, "");
    // A terminated process leaves the job's count, which the stop waits for, before its object is signalled.
    wait_until_gone(helper);
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
}

#[test]
fn box_stop_of_an_unknown_job_says_nothing() {
    let case = Case::new("box_stop_unknown_job");
    allow_breakaway();

    let outcome = gate_box(&case, "stop", &payload(&box_payload(&case, "k", &[])), None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, "");
}

#[test]
fn box_stop_with_an_earlier_runs_job_spares_the_next_run() {
    let case = Case::new("box_stop_spares_next_run");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut earlier = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut earlier, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &earlier).code, Some(0));
    let mut next = renamed(&earlier, 1);
    next["Command"] = json!([FAKE_TOOL, "err", "started", "wait", &go_word]);
    let mut running = start_box(&case, &next);
    running.wait_for_stderr("started");

    let stopped = gate_box(&case, "stop", &payload(&earlier), None);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(stopped.stdout, "", "the earlier run's job is gone");
    assert!(running.is_running(), "the next run goes on");
    let_go(&go);
    assert_eq!(running.finish_read().code, Some(0));
}
