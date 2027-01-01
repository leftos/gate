//! A run that asks for the builder's desktop, on the box: the console's session refused before the checkout, the
//! builder's desktop lock waited for after it, each refusal's `desktop` tag and exit 75 with no back commits line, the
//! payloads refused with exit 2, and the command handed to the seam's stand-in helper and run in the run's job.

mod ended_but_listed;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gate_win32::{OpenedJob, StoppableProcess};
use gate_wire::stamp::unstamped;
use proc_table::{ProcessTable, Win32ProcessTable};
use regex::Regex;
use serde_json::{Value, json};

use super::ReadBack;
use super::calls::ran_ahead;
use super::slots::{T, claim, counted, critical, preflight_passes, root_of, set_admitted, timed_out_tag};
use super::{
    BoxCall, ENGINE_ENV_NAME, GIT_BIN_STAND_IN, IN_BOX_LINE, QUIET_CLIENT_GONE_GUARD, STALE_ENGINE_ENV, adjusted_seconds, assert_took_no_slot,
    bare_box_call, box_call, ended_within, engine_env, fake_godot, fake_unreal, field, gate_box, godot_root, inner_gate, let_go, lines_starting,
    owned, pair_payload, pair_snapshot, path_for_run, path_godot, payload as request_line, peak_commit_said, refused_line, run_box, snapshot,
    started_line, status_said, stopped_line_for, unreal_root,
};
use crate::support::{
    Case, FAKE_TOOL, HeldDesktop, KeptDesktop, Outcome, UNTIL_KILLED, assert_in_order, box_payload, build_version, copy_tool, desktop_payload,
    desktop_seams, desktop_unique, junction, shown, start_with_stdin, wait_until, wait_until_closed,
};

/// The box's prefix of every line refusing a run the builder's desktop cannot take.
const NO_DESKTOP: &str = "gate: not routed: the builder has no desktop session: ";

/// A snapshot no refusal before the checkout ever fetches.
const UNFETCHED: &str = "0123456789abcdef0123456789abcdef01234567";

/// The command of every desktop case that gives none of its own: it says `ran` once it runs.
const COMMAND: &[&str] = &[FAKE_TOOL, "out", "ran"];

/// The box's desktop limits, and its turn of the wait for the builder's desktop, of a case that ends before the
/// hand-off, in milliseconds.
const DESKTOP_MS: &str = "50";

/// The box's connect, message and end limits of a case whose run hands its command to the stand-in helper, in
/// milliseconds, and half the stand-in's own: a hang guard a passing run never reaches, however long a freshly built
/// helper takes to start on a busy machine. The box's message and end waits, chained after the command is sent, stay
/// together under the suite's 600 s hang guard.
const HAND_OFF_MS: &str = "240000";

/// The box's message limit of the case whose stand-in helper hangs, in milliseconds: the limit that case sees fire,
/// the box's built one, far under the stand-in's own wait.
const HANG_MESSAGE_MS: &str = "5000";

/// `NORMAL_PRIORITY_CLASS`, which the helper gives the command although it runs below normal itself.
const NORMAL_PRIORITY: &str = "priority 0x20";

/// The line the box says when another run held the builder's desktop for the whole of a one-second wait.
const BUSY_FOR_1_S: &str = "gate: not routed: the builder's desktop stayed busy for 1 s";

/// The line the box says once when another run holds the builder's desktop as it starts waiting.
const BUSY_WAIT: &str = "gate: remote waiting for the builder's desktop: another run holds it";

/// The start of every line the box says once when another run holds the builder's desktop as it starts waiting.
const BUSY_WAIT_PREFIX: &str = "gate: remote waiting for the builder's desktop: ";

/// The start of the busy-wait line naming a holder of the repo `yaat`, before the seconds it has held the desktop.
const HELD_BY_YAAT: &str = "gate: remote waiting for the builder's desktop: held by yaat for ";

/// The line the box says when it takes the builder's desktop from a run that ended holding it.
const ABANDONED: &str = "gate: remote took the builder's desktop from a run that ended without releasing it";

/// The stand-in helper's seam that names the input desktop in place of the one it reads.
const INPUT_DESKTOP_VARIABLE: &str = "GATE_DESKTOP_TEST_INPUT_DESKTOP";

/// The input desktop the helper must be on for the box to hand it the command.
const DEFAULT_DESKTOP: &str = "Default";

/// `gate box` with `args` after `box` and the request line `request`, not yet started, the box's environment naming
/// [`DEFAULT_DESKTOP`] as the stand-in helper's input desktop ([`INPUT_DESKTOP_VARIABLE`]): so its `Hello` names
/// `Default` in whatever session the suite runs, a builder's session 0 among them, while the helper still judges the name.
fn desktop_box_call(case: &Case, args: &[&str], request: &str) -> BoxCall {
    let mut call = box_call(case, args, request);
    call.env(INPUT_DESKTOP_VARIABLE, DEFAULT_DESKTOP);
    call
}

/// `gate box run` of `payload` with the desktop seams of `case`: the fault `mode`, the console session `session` and the
/// desktop limits `ms`.
fn run_desktop(case: &Case, payload: &Value, mode: &str, session: &str, ms: &str) -> Outcome {
    let seams = desktop_seams(case, mode, session, ms);
    let mut args = vec!["box"];
    args.extend(seams.iter().map(String::as_str));
    args.push("run");
    desktop_box_call(case, &args, &request_line(payload)).finish_read()
}

/// `gate box run` of `payload` handed to the stand-in helper with the fault `mode`, at an active console.
fn handed_off(case: &Case, payload: &Value, mode: &str) -> Outcome {
    desktop_call(case, payload, mode, &[]).finish_read()
}

/// `gate box run` of `payload` with the desktop seams of a hand-off with the fault `mode` at an active console, and the
/// box's `extra` seams, its limits [`HAND_OFF_MS`], not yet started.
fn desktop_call(case: &Case, payload: &Value, mode: &str, extra: &[&str]) -> BoxCall {
    let seams = desktop_seams(case, mode, "active", HAND_OFF_MS);
    let mut args = vec!["box"];
    args.extend(seams.iter().map(String::as_str));
    args.extend_from_slice(extra);
    args.push("run");
    desktop_box_call(case, &args, &request_line(payload))
}

/// The desktop payload of `case`'s work folder `k` running `command`, its snapshot made.
fn ready_payload(case: &Case, command: &[&str]) -> Value {
    let mut payload = desktop_payload(case, "k", command, 600);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    payload
}

/// Checks `outcome` ran its command: no refusal tag, no back commits line, and the start marker said once.
fn ran_its_command(outcome: &Outcome, payload: &Value) {
    assert!(lines_starting(outcome, "gate-remote-refused:").is_empty(), "no refusal: {outcome:?}");
    assert!(
        lines_starting(outcome, "gate: remote back commits: failed").is_empty(),
        "no back commits failure: {outcome:?}"
    );
    let marker = started_line(payload);
    assert_eq!(lines_starting(outcome, &marker), [marker.as_str()], "the marker, once: {outcome:?}");
}

/// The desktop payload of `case`'s work folder `k` with a snapshot no refusal before the checkout fetches, and the
/// folder its work folder's lock is taken in made, as a preflight leaves it.
fn unfetched_payload(case: &Case) -> Value {
    let mut payload = desktop_payload(case, "k", COMMAND, 30);
    payload["Snapshot"] = json!(UNFETCHED);
    let lock_folder = Path::new(field(&payload, "Lock")).parent().expect("the lock is in a folder").to_owned();
    fs::create_dir_all(lock_folder).expect("the work folders' folder can be made");
    payload
}

/// Checks `outcome` is the box's desktop refusal of `payload` saying `line`: exit 75, the `desktop` tag once and
/// `line` right after it, no start marker and no back commits line.
fn refused_with(outcome: &Outcome, payload: &Value, line: &str) {
    refused_tagged(outcome, payload, "desktop", line);
}

/// Checks `outcome` is the box's refusal of `payload` with the tag `word` saying `line`: exit 75, the tag once and
/// `line` right after it, no start marker and no back commits line.
fn refused_tagged(outcome: &Outcome, payload: &Value, word: &str, line: &str) {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let tag = refused_line(payload, word);
    assert_eq!(
        lines_starting(outcome, "gate-remote-refused:"),
        [tag.as_str()],
        "one {word} tag: {outcome:?}"
    );
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let at = lines.iter().position(|said| *said == tag).expect("the tag is said");
    assert_eq!(lines.get(at + 1).copied(), Some(line), "the refusal follows its tag: {outcome:?}");
    assert!(lines_starting(outcome, &started_line(payload)).is_empty(), "no start marker: {outcome:?}");
    assert!(
        lines_starting(outcome, "gate: remote back commits:").is_empty(),
        "no back commits line: {outcome:?}"
    );
}

/// Checks the console session `session` refuses a desktop run before the checkout with `why`.
fn console_refuses(name: &str, session: &str, why: &str) {
    let case = Case::new(name);
    let payload = unfetched_payload(&case);

    let outcome = run_desktop(&case, &payload, "ok", session, DESKTOP_MS);

    refused_with(&outcome, &payload, &format!("{NO_DESKTOP}{why}"));
}

#[test]
fn nobody_logged_on_refuses_desktop_before_the_checkout() {
    console_refuses("desktop_nobody", "none", "nobody is logged on at the console");
}

#[test]
fn a_locked_console_refuses_desktop() {
    console_refuses("desktop_locked", "locked", "the console session is locked");
}

#[test]
fn another_user_at_the_console_refuses_desktop() {
    console_refuses("desktop_other_user", "other-user", "another user is logged on at the console");
}

#[test]
fn a_disconnected_console_refuses_desktop() {
    console_refuses("desktop_disconnected", "disconnected", "the console session is disconnected");
}

#[test]
fn a_desktop_refusal_carries_the_tag_and_exit_75_and_no_back_commits_line_on_a_pair() {
    let case = Case::new("desktop_pair_refused");
    let mut payload = pair_payload(&case, &["lib"], COMMAND);
    payload["Desktop"] = json!(true);
    payload["DesktopWait"] = json!(1);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);

    let before = run_desktop(&case, &payload, "ok", "none", DESKTOP_MS);
    refused_with(&before, &payload, &format!("{NO_DESKTOP}nobody is logged on at the console"));

    let held = HeldDesktop::hold(&case);
    let after = run_desktop(&case, &payload, "ok", "active", DESKTOP_MS);
    drop(held);
    refused_with(&after, &payload, BUSY_FOR_1_S);
}

#[test]
fn a_desktop_run_refused_before_its_command_leaves_no_command_record() {
    let case = Case::new("desktop_refused_no_record");
    let mut payload = desktop_payload(&case, "k", COMMAND, 1);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let held = HeldDesktop::hold(&case);
    let outcome = run_desktop(&case, &payload, "ok", "active", DESKTOP_MS);
    drop(held);

    refused_with(&outcome, &payload, BUSY_FOR_1_S);
    let record = format!("{}.command", field(&payload, "Work"));
    assert!(!Path::new(&record).exists(), "a command that never started leaves no record: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_desktop_run_releases_the_builders_desktop_when_it_ends() {
    let case = Case::new("desktop_released");
    let payload = ready_payload(&case, COMMAND);
    // Open across both runs, so a lock the first box left taken would be found abandoned by the second.
    let _kept = KeptDesktop::open(&case);

    for run in ["first", "second"] {
        let outcome = handed_off(&case, &payload, "ok");

        assert_eq!(outcome.code, Some(0), "the {run} run ran its command: {outcome:?}");
        assert_eq!(outcome.stdout, "ran\n", "the {run} run's command output: {outcome:?}");
        assert!(
            lines_starting(&outcome, BUSY_WAIT).is_empty(),
            "the {run} run found the lock free: {outcome:?}"
        );
        assert!(
            lines_starting(&outcome, ABANDONED).is_empty(),
            "the {run} run found the lock released, not abandoned: {outcome:?}"
        );
    }
}

#[test]
fn a_desktop_run_prints_the_marker_after_the_command_is_adopted_and_before_its_output() {
    let case = Case::new("desktop_marker");
    let payload = ready_payload(&case, &[FAKE_TOOL, "err", "first", "out", "x"]);

    let outcome = handed_off(&case, &payload, "ok");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    ran_its_command(&outcome, &payload);
    let marker = started_line(&payload);
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let at = |wanted: &str| lines.iter().position(|line| *line == wanted);
    assert!(
        at(&marker).zip(at("first")).is_some_and(|(marker, first)| marker < first),
        "the marker comes before the command's first line: {outcome:?}"
    );
}

#[test]
fn a_desktop_run_passes_the_commands_status_and_output() {
    let case = Case::new("desktop_status");
    // Past a byte, so the status line carries what ssh would cut to 0.
    let payload = ready_payload(&case, &[FAKE_TOOL, "out", "ran", "err", "e", "exit", "256"]);

    let outcome = handed_off(&case, &payload, "ok");

    assert_eq!(outcome.code, Some(256), "the command's own status: {outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == "e"), "the command's stderr: {outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate-remote-status:"),
        [status_said(&payload, 256)],
        "one status line, the command's whole status: {outcome:?}"
    );
    let (_, peak) = peak_commit_said(&outcome, &payload);
    assert!(peak > 0, "the desktop command's job held its process: {outcome:?}");
    ran_its_command(&outcome, &payload);
}

/// A gate the desktop helper's command starts runs inside the run's job as an in-box gate does in a plain run: it
/// takes no slot, says so, and never tries to route. It skips in session 0, as a builder's ssh logon runs the suite:
/// there the helper's command cannot open `WinSta0\Default`, and a gate, which loads user32, fails to start.
#[test]
#[expect(clippy::print_stderr, reason = "a case this machine cannot test says so in its output")]
fn a_gate_started_inside_a_desktop_run_takes_no_slot() {
    if gate_win32::own_session().is_ok_and(|session| session == 0) {
        eprintln!("skipped: the suite runs in session 0, where the helper's command cannot load user32");
        return;
    }
    let case = Case::new("desktop_inner_gate");
    let words = inner_gate(&case, "inner", "heavy", "120", &owned(&[FAKE_TOOL, "out", "inner ran"]));
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let payload = ready_payload(&case, &words);

    let outcome = handed_off(&case, &payload, "ok");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    ran_its_command(&outcome, &payload);
    let said = format!("{}{}", outcome.stdout, outcome.stderr);
    assert!(
        said.lines().any(|line| line == "inner ran"),
        "the inner gate ran its command: {outcome:?}"
    );
    assert!(said.lines().any(|line| line == IN_BOX_LINE), "{outcome:?}");
    assert!(
        !said.lines().any(|line| line.starts_with("gate: not routed")),
        "the inner gate stays here silently: {outcome:?}"
    );
    assert_took_no_slot(&case, "inner");
}

/// Whether the input desktop, as the suite reads it in its own process, is `Default`: an unreadable one is not, as the
/// helper reads it.
fn on_default_desktop() -> bool {
    gate_win32::input_desktop_name().is_ok_and(|name| name == DEFAULT_DESKTOP)
}

/// The one hand-off whose stand-in helper reads the input desktop itself, no name given in its place: on the `Default`
/// input desktop, as the suite reads it in its own process, the run is handed off and runs its command; on any other,
/// a builder's session 0 among them, the box refuses it as a helper not on the desktop. When the suite's readings
/// before and after the run differ, as a lock screen or a UAC prompt between them makes them, the helper may have read
/// either, so either outcome passes, each with its full checks.
#[test]
fn the_real_helper_checks_the_input_desktop() {
    let case = Case::new("desktop_real_check");
    let payload = ready_payload(&case, COMMAND);
    let before = on_default_desktop();
    let mut call = desktop_call(&case, &payload, "ok", &[]);
    call.env_remove(INPUT_DESKTOP_VARIABLE);

    let outcome = call.finish_read();

    let after = on_default_desktop();
    let on_default = if before == after { before } else { outcome.code == Some(0) };
    if on_default {
        assert_eq!(outcome.code, Some(0), "handed off on the Default desktop: {outcome:?}");
        assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
        ran_its_command(&outcome, &payload);
    } else {
        refused_with(
            &outcome,
            &payload,
            &format!("{NO_DESKTOP}the desktop helper is not on the console's Default desktop"),
        );
    }
}

#[test]
fn a_desktop_command_is_in_the_runs_job_at_normal_priority() {
    let case = Case::new("desktop_job");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let payload = ready_payload(&case, &[FAKE_TOOL, "priority", "pid", "wait", &go_word]);

    let running = desktop_call(&case, &payload, "ok", &[]).start();
    running.wait_for_stdout("pid ");
    let members = OpenedJob::open_to_list(field(&payload, "Job"))
        .expect("the job can be opened")
        .expect("the job exists while its command waits")
        .process_ids()
        .expect("the job's processes are listed");
    // Named while the command still waits, so no pid of the job has been reused yet.
    let names: Vec<String> = Win32ProcessTable
        .snapshot_without_command_lines()
        .into_iter()
        .filter(|process| members.contains(&process.pid))
        .map(|process| process.name)
        .collect();
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let pid: u32 = outcome
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix("pid "))
        .and_then(|pid| pid.trim().parse().ok())
        .expect("the command printed its pid");
    assert!(members.contains(&pid), "the run's job holds the command: {members:?} {outcome:?}");
    let commands = names.iter().filter(|name| name.eq_ignore_ascii_case("fake-tool.exe")).count();
    assert_eq!(commands, 1, "the command, once: {names:?}");
    assert!(
        names
            .iter()
            .all(|name| name.eq_ignore_ascii_case("fake-tool.exe") || name.eq_ignore_ascii_case("conhost.exe")),
        "beside the command, the job holds only its console host, no console donor: {names:?} {outcome:?}"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == NORMAL_PRIORITY),
        "normal priority, though the stand-in helper runs below normal: {outcome:?}"
    );
}

#[test]
fn a_desktop_command_gets_the_boxs_environment_and_working_folder() {
    let case = Case::new("desktop_environment");
    let mut payload = ready_payload(
        &case,
        &[
            FAKE_TOOL,
            "env",
            "Logging__EventLog__LogLevel__Default",
            "env",
            "GIT_CONFIG_COUNT",
            "env",
            "NuGetAudit",
            "cwd",
        ],
    );
    payload["Env"] = json!({ "NuGetAudit": "false" });
    // The box inherits no config entries, whatever the environment this suite runs in holds.
    let mut command = desktop_call(&case, &payload, "ok", &[]);
    command.env_remove("GIT_CONFIG_COUNT");

    let outcome = command.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(
        lines.get(..3),
        Some(["None", "1", "false"].as_slice()),
        "the Event Log provider off, git's safe.directory entry, the caller's pair: {outcome:?}"
    );
    let cwd = lines.get(3).and_then(|line| line.strip_prefix("cwd ")).expect("the cwd line");
    assert!(
        cwd.eq_ignore_ascii_case(field(&payload, "Work")),
        "the command runs in the work folder: {outcome:?}"
    );
}

/// A desktop run with a `GodotVersion` resolves a Godot console word as any run does: to the root's install of that
/// version, never the `PATH`'s, with `GODOT_PATH` naming that install.
#[test]
fn a_desktop_run_runs_the_godot_install_of_the_chosen_version() {
    let case = Case::new("desktop_godot_chosen");
    let root = godot_root(&case);
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    let mut payload = ready_payload(&case, &["godot_CONSOLE.exe", "--version", "env", "GODOT_PATH"]);
    payload["GodotVersion"] = json!("4.7.2");
    let mut command = desktop_call(&case, &payload, "ok", &[]);
    command.env("GATE_GODOT_ROOT", &root);
    command.env("PATH", path_for_run(&[path_godot(&case)]));
    command.env_remove("GODOT_PATH");

    let outcome = command.finish_read();

    let install = root.join("4.7.2").join("Godot_console.exe");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("4.7.2.stable.mono.official.x\n{}\n", install.display()),
        "{outcome:?}"
    );
    ran_its_command(&outcome, &payload);
    assert!(!root.join("4.3.0").join("ran").exists(), "the other install ran");
}

/// A desktop run with an `UnrealVersion` gives its command `UE_ROOT` naming the root's engine of that version, over
/// the one the box inherited, as any run does.
#[test]
fn a_desktop_run_sets_ue_root_for_the_chosen_unreal() {
    let case = Case::new("desktop_unreal_chosen");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.7.3"), "5.7.3");
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let mut payload = ready_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"]);
    payload["UnrealVersion"] = json!("5.8.0");
    let mut command = desktop_call(&case, &payload, "ok", &[]);
    command.env("GATE_UNREAL_ROOT", &root);
    command.env("UE_ROOT", r"C:\stale\UE_5.0");

    let outcome = command.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", root.join("5.8.0").display()), "{outcome:?}");
    ran_its_command(&outcome, &payload);
}

/// A desktop run with an `EngineEnv` gives its command the variable it names naming the chosen engine, over the value
/// the box inherited, as any run does.
#[test]
fn a_desktop_run_sets_its_engine_env_names_for_the_chosen_unreal() {
    let case = Case::new("desktop_engine_env");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let mut payload = ready_payload(&case, &[FAKE_TOOL, "env", ENGINE_ENV_NAME]);
    payload["UnrealVersion"] = json!("5.8.0");
    payload["EngineEnv"] = engine_env();
    let mut command = desktop_call(&case, &payload, "ok", &[]);
    command.env("GATE_UNREAL_ROOT", &root);
    command.env(ENGINE_ENV_NAME, STALE_ENGINE_ENV);

    let outcome = command.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", root.join("5.8.0").display()), "{outcome:?}");
    ran_its_command(&outcome, &payload);
}

/// A desktop run's command gets Git's `bin` at the front of its `PATH`, as any other run's does.
#[test]
fn a_desktop_run_puts_git_s_bin_first_on_its_command_s_path() {
    let case = Case::new("desktop_git_bin");
    let bin = case.folder().join("fake-git").join("bin");
    fs::create_dir_all(&bin).expect("the fake bin can be made");
    let payload = ready_payload(&case, &[FAKE_TOOL, "env", "PATH"]);
    let mut command = desktop_call(&case, &payload, "ok", &[]);
    command.env(GIT_BIN_STAND_IN, &bin);

    let outcome = command.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    ran_its_command(&outcome, &payload);
    let printed = outcome.stdout.lines().next().expect("the command prints its PATH");
    assert_eq!(printed.split(';').next(), bin.to_str(), "Git's bin is first: {outcome:?}");
}

#[test]
fn a_desktop_run_has_no_donor_and_ignores_the_console_and_token_seams() {
    let case = Case::new("desktop_no_donor");
    let payload = ready_payload(&case, COMMAND);
    let extra = ["--test-box-console", "fail-before", "--test-box-token", "refused"];

    let outcome = desktop_call(&case, &payload, "ok", &extra).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    ran_its_command(&outcome, &payload);
    assert!(
        lines_starting(&outcome, "gate: remote could not give the command a UTF-8 console").is_empty(),
        "no console donor, so no fallback from one: {outcome:?}"
    );
    assert!(
        !outcome.stderr.contains("own token"),
        "no restricted token, so no start with the box's own: {outcome:?}"
    );
}

#[test]
fn a_refused_child_report_leaves_nothing_running() {
    let case = Case::new("desktop_lie_handle");
    let mark = case.folder().join("marked");
    let mark_word = shown(&mark);
    let payload = ready_payload(&case, &[FAKE_TOOL, "mark", &mark_word, "out", "ran"]);
    // The stand-in records its child and runs in no job of the box's, so only the box's own ending ends the child.
    let mut call = desktop_call(&case, &payload, "lie-handle", &[]);
    let record = recorded(&case, &mut call, "box");

    let outcome = call.finish_read();

    let left = left_by(&record);
    assert!(!left.recorded.is_empty(), "the stand-in created a child: {outcome:?}");
    assert!(
        left.children.is_empty(),
        "no child of the stand-in outlives the run: {:?} {outcome:?}",
        left.children
    );
    assert!(
        !left.stand_in_running,
        "the stand-in itself does not outlive the run: {} created {} {outcome:?}",
        left.stand_in, left.stand_in_created
    );
    refused_with(
        &outcome,
        &payload,
        &format!("{NO_DESKTOP}the desktop helper failed: the command it started is not the process it reported: {INVALID_HANDLE}"),
    );
    assert!(!mark.exists(), "the command never ran: {outcome:?}");
}

/// The stand-in helper's seam naming the file it records its own pid and each child's to, and which keeps it in no job
/// of the box's.
const RECORD_VARIABLE: &str = "GATE_DESKTOP_TEST_RECORD";

/// Sets the record of the box `call` of `case`, its own file named for the box's `name`, and returns its path: each box
/// of a case gets its own record, so two boxes of one case never share one.
fn recorded(case: &Case, call: &mut BoxCall, name: &str) -> PathBuf {
    let record = case.folder().join(format!("children-{name}"));
    call.env(RECORD_VARIABLE, &record);
    record
}

/// The system's error for a handle value the helper's table does not hold, as the box says it.
const INVALID_HANDLE: &str = "The handle is invalid. (os error 6)";

/// Whether the process `pid` created at `created` still runs, judged by its handle with no wait: the process list names
/// a process for a while after it has ended.
fn still_runs(pid: u32, created: jiff::Timestamp) -> bool {
    StoppableProcess::open(pid).expect("the process can be opened").is_some_and(|process| {
        process.created().expect("its creation time is read") == created && !process.wait(Duration::ZERO).expect("the process can be looked at")
    })
}

/// What a run whose stand-in helper recorded to a record left running.
struct Left {
    /// The pids of the children the stand-in recorded.
    recorded: Vec<u32>,
    /// The recorded children still running.
    children: Vec<u32>,
    /// The stand-in's own pid, as the box recorded it.
    stand_in: u32,
    /// The stand-in's creation time, as the box recorded it.
    stand_in_created: jiff::Timestamp,
    /// Whether the stand-in itself still runs: the process at its pid with its creation time, its handle not signalled.
    stand_in_running: bool,
}

/// Reads what the run recorded at `record`, the stand-in's pid and creation time and each child's pid, and finds which
/// of them still run: a child by its pid, the stand-in as its parent and a creation time no earlier than the stand-in's,
/// the stand-in by its pid and creation time, none of it read from a command line, which a snapshot may not hold. The
/// process list only finds them: each one's handle is the verdict on whether it still runs ([`still_runs`]). Every one
/// found running is ended before this returns, so a case that fails leaves nothing behind.
fn left_by(record: &Path) -> Left {
    let lines = fs::read_to_string(record).expect("the box recorded the stand-in");
    let (stand_in, stand_in_created) = lines
        .lines()
        .find_map(|line| line.strip_prefix("stand-in "))
        .and_then(|line| line.split_once(' '))
        .expect("the box recorded the stand-in's pid and creation time");
    let stand_in: u32 = stand_in.parse().expect("the stand-in's pid");
    let stand_in_created: jiff::Timestamp = stand_in_created.parse().expect("the stand-in's creation time");
    let recorded: Vec<u32> = lines
        .lines()
        .filter(|line| !line.starts_with("stand-in "))
        .map(|line| line.parse().expect("a recorded pid"))
        .collect();
    let snapshot = Win32ProcessTable
        .try_snapshot_without_command_lines()
        .expect("the process table can be listed");
    // The parent and the creation-time bound with the pid, so another process at a reused pid is never taken for a child.
    let children: Vec<u32> = snapshot
        .iter()
        .filter(|process| recorded.contains(&process.pid))
        .filter(|process| process.parent_pid == stand_in && process.created.is_some_and(|created| created >= stand_in_created))
        .filter(|process| process.created.is_some_and(|created| still_runs(process.pid, created)))
        .map(|process| process.pid)
        .collect();
    // The pid and the creation time together, so another case's stand-in at a reused pid is never taken for this one.
    let stand_in_left = snapshot
        .iter()
        .any(|process| process.pid == stand_in && process.created == Some(stand_in_created))
        && still_runs(stand_in, stand_in_created);
    for pid in &children {
        if let Ok(Some(process)) = StoppableProcess::open(*pid) {
            let _ = process.terminate(1);
        }
    }
    if stand_in_left
        && let Ok(Some(process)) = StoppableProcess::open(stand_in)
        && process.created().ok() == Some(stand_in_created)
    {
        let _ = process.terminate(1);
    }
    Left {
        recorded,
        children,
        stand_in,
        stand_in_created,
        stand_in_running: stand_in_left,
    }
}

#[test]
fn a_helper_that_exits_before_hello_refuses_desktop_with_its_exit_why() {
    let case = Case::new("desktop_exit_before_hello");
    let payload = ready_payload(&case, COMMAND);

    let outcome = handed_off(&case, &payload, "exit-before-hello");

    refused_with(
        &outcome,
        &payload,
        &format!("{NO_DESKTOP}the desktop helper failed: the box closed the control pipe"),
    );
}

#[test]
fn a_helper_of_another_build_refuses_desktop_naming_both_versions() {
    let case = Case::new("desktop_wrong_version");
    let payload = ready_payload(&case, COMMAND);

    let outcome = handed_off(&case, &payload, "wrong-version");

    let ours = build_version(&case);
    refused_tagged(
        &outcome,
        &payload,
        "replaced",
        &format!("{NO_DESKTOP}the desktop helper runs gate 0.0.0+fault, the box {ours}"),
    );
}

/// A helper of another build refuses the first box's run once, as one a push replaced while the box waited does, and
/// the box marks the case's file; the next box's run, the PC's retry, finds the file and runs the command.
#[test]
fn a_helper_replaced_while_the_box_waited_runs_on_the_retry() {
    let case = Case::new("desktop_wrong_version_once");
    let payload = ready_payload(&case, COMMAND);
    let once = case.folder().join("replaced-once");
    let mode = format!("wrong-version-once {}", shown(&once));

    let first = handed_off(&case, &payload, &mode);

    let ours = build_version(&case);
    refused_tagged(
        &first,
        &payload,
        "replaced",
        &format!("{NO_DESKTOP}the desktop helper runs gate 0.0.0+fault, the box {ours}"),
    );
    assert!(once.exists(), "the first run marks the case's file: {first:?}");

    let second = handed_off(&case, &payload, &mode);

    assert_eq!(second.code, Some(0), "{second:?}");
    ran_its_command(&second, &payload);
    assert_eq!(second.stdout, "ran\n", "the retry ran the command: {second:?}");
}

#[test]
fn a_helper_that_dies_after_creating_the_child_leaves_no_suspended_process() {
    let case = Case::new("desktop_exit_after_create");
    let mark = case.folder().join("marked");
    let mark_word = shown(&mark);
    let payload = ready_payload(&case, &[FAKE_TOOL, "mark", &mark_word, "out", "ran"]);
    // The stand-in records its child and runs in no job of the box's, so only the box's sweep ends the child it left.
    let mut call = desktop_call(&case, &payload, "exit-after-create", &[]);
    let record = recorded(&case, &mut call, "box");

    let outcome = call.finish_read();

    let left = left_by(&record);
    assert!(!left.recorded.is_empty(), "the stand-in created a child: {outcome:?}");
    assert!(
        left.children.is_empty(),
        "no suspended child of the stand-in outlives the run: {:?} {outcome:?}",
        left.children
    );
    assert!(
        !left.stand_in_running,
        "the stand-in itself does not outlive the run: {} created {} {outcome:?}",
        left.stand_in, left.stand_in_created
    );
    refused_with(
        &outcome,
        &payload,
        &format!("{NO_DESKTOP}the desktop helper failed: a system call failed in the helper"),
    );
    assert!(!mark.exists(), "the command never ran: {outcome:?}");
}

/// Checks a run whose helper task the seam answers as `mode` is refused with `line`.
fn task_refuses(name: &str, mode: &str, line: &str) {
    let case = Case::new(name);
    let payload = ready_payload(&case, COMMAND);

    let outcome = handed_off(&case, &payload, mode);

    refused_with(&outcome, &payload, &format!("{NO_DESKTOP}{line}"));
}

#[test]
fn a_helper_task_that_is_not_registered_refuses_desktop() {
    task_refuses(
        "desktop_task_not_registered",
        "task-not-registered",
        "the desktop helper task is not registered (gate push registers it)",
    );
}

#[test]
fn a_helper_task_set_up_wrong_refuses_desktop_naming_what_differs() {
    task_refuses(
        "desktop_task_set_up_wrong",
        "task-set-up-wrong",
        "the desktop helper task is set up wrong: the desktop seam's definition",
    );
}

#[test]
fn a_helper_task_whose_start_failed_refuses_desktop() {
    task_refuses(
        "desktop_task_failed",
        "task-failed",
        "the desktop helper did not start: the desktop seam's start failed",
    );
}

#[test]
fn a_helper_task_that_gave_no_pid_refuses_desktop() {
    task_refuses(
        "desktop_task_no_pid",
        "task-no-pid",
        "the desktop helper did not start: the Task Scheduler gave no process id",
    );
}

#[test]
fn a_helper_that_hangs_refuses_desktop_after_the_message_limit() {
    let case = Case::new("desktop_hang");
    let payload = ready_payload(&case, COMMAND);

    let outcome = desktop_call(&case, &payload, "hang", &["--test-box-desktop-message-ms", HANG_MESSAGE_MS]).finish_read();

    refused_with(
        &outcome,
        &payload,
        &format!("{NO_DESKTOP}the desktop helper did not start: it did not answer in time"),
    );
}

#[test]
fn a_desktop_run_parks_after_the_command_is_adopted_and_before_it_runs() {
    let case = Case::new("desktop_park");
    let park = case.folder().join("park");
    let parked = case.folder().join("park.parked");
    let mark = case.folder().join("marked");
    let (park_word, mark_word) = (shown(&park), shown(&mark));
    let payload = ready_payload(&case, &[FAKE_TOOL, "mark", &mark_word, "out", "ran"]);
    let running = desktop_call(&case, &payload, "ok", &["--test-box-park-launch", &park_word]).start();
    running.wait_until("the box parked before the command's marker", || parked.exists());

    let members = OpenedJob::open_to_list(field(&payload, "Job"))
        .expect("the job can be opened")
        .expect("the job exists while the box is parked")
        .process_ids()
        .expect("the job's processes are listed");
    let ran_before = mark.exists();
    let_go(&park);
    let outcome = running.finish_read();

    assert!(
        !members.is_empty(),
        "the command was adopted into the run's job before the park: {outcome:?}"
    );
    assert!(!ran_before, "the parked command had not run: {outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    ran_its_command(&outcome, &payload);
}

/// How many bytes past the start marker's line fit in a stalled client's pipe: fewer than any line that follows.
const PAST_THE_MARKER: usize = 8;

/// A ran record that cannot be written is said before the command starts, so a client that stops reading there holds up
/// a command that has not started, rather than one that runs with no watch.
#[test]
fn a_desktop_command_whose_ran_record_fails_unread_does_not_start() {
    let case = Case::new("desktop_ran_record_unread");
    let park = case.folder().join("park");
    let parked = case.folder().join("park.parked");
    let pid_file = case.folder().join("pid");
    let (park_word, pid_word) = (shown(&park), shown(&pid_file));
    let payload = ready_payload(&case, &[FAKE_TOOL, "pid-to", &pid_word, "err", "the command ran"]);
    let marker = started_line(&payload);
    let mut client = desktop_call(&case, &payload, "ok", &["--test-box-park-launch", &park_word]).start_with_stalling_client();
    // The command's process line comes from a thread of its own, so it is waited for too: it would take the room left.
    client.read_until("the box parked, the command's process line said", |said| {
        parked.exists() && said.contains("spawn pid=")
    });
    fs::create_dir(format!("{}.ran", field(&payload, "Work"))).expect("a folder is made at the ran record's name");
    client.stall_after(marker.len() + PAST_THE_MARKER);

    let_go(&park);
    wait_until("the start marker said", || client.said_more());
    let ran_ahead = ran_ahead(&pid_file);
    let outcome = client.finish_read();

    assert!(!ran_ahead, "the command waits for the record's line to be read: {outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[&marker, "gate: remote could not write ", "the command ran"]);
}

#[test]
fn a_desktop_command_the_helper_cannot_create_is_a_start_failure_after_the_marker() {
    let case = Case::new("desktop_not_created");
    let mut payload = desktop_payload(&case, "k", &[r".\bad.exe"], 30);
    snapshot(&case, &mut payload, &[("bad.exe", "not a program\r\n")]);

    let outcome = handed_off(&case, &payload, "ok");

    assert_eq!(outcome.code, Some(127), "a command that could not be created: {outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-refused:").is_empty(), "no refusal: {outcome:?}");
    let marker = started_line(&payload);
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let at_marker = lines.iter().position(|line| *line == marker);
    let at_failure = lines.iter().position(|line| line.starts_with("gate: could not start"));
    assert!(
        at_marker.zip(at_failure).is_some_and(|(marker, failure)| marker < failure),
        "the marker, then the start failure: {outcome:?}"
    );
}

#[test]
fn a_desktop_command_reached_through_a_junction_runs() {
    let case = Case::new("desktop_junction");
    let real = case.folder().join("real");
    fs::create_dir_all(&real).expect("the program's folder is made");
    copy_tool(&case, r"real\fake-tool.exe");
    let current = case.folder().join("current");
    junction(&current, &real);
    let program = shown(&current.join("fake-tool.exe"));
    let payload = ready_payload(&case, &[&program, "out", "ran"]);

    let outcome = handed_off(&case, &payload, "ok");

    assert_eq!(
        outcome.code,
        Some(0),
        "the program the junction reaches is the one the box sent: {outcome:?}"
    );
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    ran_its_command(&outcome, &payload);
}

#[test]
fn a_desktop_wait_says_the_busy_line_once_and_an_abandoned_lock_is_said() {
    let case = Case::new("desktop_wait_lines");
    let mut payload = desktop_payload(&case, "k", COMMAND, 1);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let held = HeldDesktop::hold(&case);
    let busy = run_desktop(&case, &payload, "ok", "active", DESKTOP_MS);
    drop(held);
    refused_with(&busy, &payload, BUSY_FOR_1_S);
    assert_eq!(lines_starting(&busy, BUSY_WAIT), [BUSY_WAIT], "the busy line, once: {busy:?}");

    HeldDesktop::abandon(&case);
    let abandoned = handed_off(&case, &payload, "ok");
    assert_eq!(
        lines_starting(&abandoned, ABANDONED),
        [ABANDONED],
        "the abandoned lock, said once: {abandoned:?}"
    );
    assert_eq!(abandoned.code, Some(0), "the run took the lock and ran: {abandoned:?}");
    ran_its_command(&abandoned, &payload);
}

#[test]
fn a_stop_during_the_desktop_wait_on_a_pair_says_back_commits_failed() {
    let case = Case::new("desktop_stop_in_wait");
    let mut payload = pair_payload(&case, &["lib"], COMMAND);
    payload["Desktop"] = json!(true);
    payload["DesktopWait"] = json!(600);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let held = HeldDesktop::hold(&case);
    let seams = desktop_seams(&case, "ok", "active", DESKTOP_MS);
    let mut args = vec!["box"];
    args.extend(seams.iter().map(String::as_str));
    args.push("run");

    let running = desktop_box_call(&case, &args, &request_line(&payload)).start();
    running.wait_for_stderr(BUSY_WAIT);
    let stopped = gate_box(&case, "stop", &request_line(&payload), None);
    let outcome = running.finish_read();
    drop(held);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the wait fails the run: {outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    assert!(said.contains(&stopped_line_for(field(&payload, "Job")).as_str()), "{outcome:?}");
    assert!(said.contains(&"gate: remote back commits: failed"), "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-refused:").is_empty(), "no desktop tag: {outcome:?}");
    assert!(
        lines_starting(&outcome, &started_line(&payload)).is_empty(),
        "no start marker: {outcome:?}"
    );
}

#[test]
fn a_second_desktop_run_waits_for_the_first_and_then_runs() {
    let case = Case::new("desktop_waits_then_runs");
    let payload = ready_payload(&case, COMMAND);
    let held = HeldDesktop::hold(&case);

    let running = desktop_call(&case, &payload, "ok", &[]).start();
    running.wait_for_stderr(BUSY_WAIT);
    drop(held);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "the run took the desktop once it was free: {outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    assert_eq!(lines_starting(&outcome, BUSY_WAIT), [BUSY_WAIT], "the busy line, once: {outcome:?}");
    let marker = started_line(&payload);
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let at = |wanted: &str| lines.iter().position(|line| *line == wanted);
    assert!(
        at(BUSY_WAIT).zip(at(&marker)).is_some_and(|(busy, marker)| busy < marker),
        "the marker comes after the busy line: {outcome:?}"
    );
}

/// The box's record of the run holding the builder's desktop, in the folder of `payload`'s work folder.
fn holder_record(payload: &Value) -> PathBuf {
    Path::new(field(payload, "Work"))
        .parent()
        .expect("the work folder is in a folder")
        .join("desktop-holder.json")
}

#[test]
fn a_run_waiting_for_the_desktop_names_the_run_that_holds_it() {
    let case = Case::new("desktop_wait_names_holder");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut holding = desktop_payload(&case, "a", &[FAKE_TOOL, "out", "holding", "wait", &go_word], 600);
    holding["Repo"] = json!("yaat");
    snapshot(&case, &mut holding, &[("a.txt", "a\n")]);
    let mut waiting = desktop_payload(&case, "b", COMMAND, 600);
    snapshot(&case, &mut waiting, &[("a.txt", "a\n")]);

    let holder = desktop_call(&case, &holding, "ok", &[]).start();
    holder.wait_for_stdout("holding");
    let waiter = desktop_call(&case, &waiting, "ok", &[]).start();
    waiter.wait_for_stderr(HELD_BY_YAAT);
    let_go(&go);
    let held = holder.finish_read();
    let waited = waiter.finish_read();

    assert_eq!(held.code, Some(0), "the holder ran: {held:?}");
    assert_eq!(waited.code, Some(0), "the waiter took the desktop once it was free: {waited:?}");
    let named = Regex::new(r"^gate: remote waiting for the builder's desktop: held by yaat for \d+ s$").expect("the pattern compiles");
    let said = lines_starting(&waited, BUSY_WAIT_PREFIX);
    assert!(
        said.len() == 1 && named.is_match(said[0]),
        "the busy line names the holder, once: {waited:?}"
    );
    ran_its_command(&waited, &waiting);
}

#[test]
fn a_locked_desktop_run_waits_for_a_desktop_hold_naming_its_holder() {
    let case = Case::new("desktop_waits_for_hold");
    let payload = ready_payload(&case, COMMAND);
    // The folder of the run's work folder, where the run looks for the holder record.
    let root = holder_record(&payload).parent().expect("the record is in a folder").to_path_buf();
    fs::create_dir_all(&root).expect("the work root can be made");
    let (unique, root_word) = (desktop_unique(&case), shown(&root));
    let hold = case.gate_without_state_dir(&[
        "box",
        "--test-box-desktop-mutex",
        &unique,
        "desktop-hold",
        "--root",
        &root_word,
        "--holder",
        "builder-desktop MCP",
        "--ceiling",
        "600",
    ]);

    let (holding, input) = start_with_stdin(hold);
    holding.wait_for_stdout("gate: holding the builder's desktop as builder-desktop MCP");
    let waiter = desktop_call(&case, &payload, "ok", &[]).start();
    waiter.wait_for_stderr("gate: remote waiting for the builder's desktop: held by builder-desktop MCP for ");
    drop(input);
    let released = holding.finish_read();
    let waited = waiter.finish_read();

    assert_eq!(released.code, Some(0), "the hold let the desktop go once its input closed: {released:?}");
    assert_eq!(waited.code, Some(0), "the run took the desktop once the hold let it go: {waited:?}");
    assert_eq!(waited.stdout, "ran\n", "{waited:?}");
    let named = Regex::new(r"^gate: remote waiting for the builder's desktop: held by builder-desktop MCP for \d+ s$").expect("the pattern compiles");
    let said = lines_starting(&waited, BUSY_WAIT_PREFIX);
    assert!(
        said.len() == 1 && named.is_match(said[0]),
        "the busy line names the hold's holder, once: {waited:?}"
    );
    ran_its_command(&waited, &payload);
}

#[test]
fn a_desktop_run_that_lets_the_lock_go_leaves_no_holder_record() {
    let case = Case::new("desktop_holder_record_removed");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let payload = ready_payload(&case, &[FAKE_TOOL, "out", "holding", "wait", &go_word]);
    let record = holder_record(&payload);

    let running = desktop_call(&case, &payload, "ok", &[]).start();
    running.wait_for_stdout("holding");
    assert!(record.is_file(), "the run holding the desktop keeps its holder record");
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!record.exists(), "the run that let the desktop go removed its holder record: {outcome:?}");
}

/// The payload of a session run of `case`'s work folder `key` running `command`, its snapshot made. Its wait, which a
/// session run never spends, is a second, so a run taken for a locked one beside a held lock ends refused at once.
fn session_payload(case: &Case, key: &str, command: &[&str]) -> Value {
    let mut payload = desktop_payload(case, key, command, 1);
    payload["DesktopSession"] = json!(true);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    payload
}

#[test]
fn two_session_runs_run_beside_a_held_desktop_lock() {
    let case = Case::new("desktop_session_beside_held");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let first = session_payload(&case, "a", &[FAKE_TOOL, "out", "holding", "wait", &go_word]);
    let second = session_payload(&case, "b", COMMAND);
    let held = HeldDesktop::hold(&case);

    let mut first_call = desktop_call(&case, &first, "ok", &[]);
    let first_record = recorded(&case, &mut first_call, "first");
    let running = first_call.start();
    running.wait_for_stdout("holding");
    let mut second_call = desktop_call(&case, &second, "ok", &[]);
    let second_record = recorded(&case, &mut second_call, "second");
    let beside = second_call.finish_read();
    let record_while_running = holder_record(&first).exists();
    let_go(&go);
    let outcome = running.finish_read();
    drop(held);

    let runs = [("first", &outcome, &first, &first_record), ("second", &beside, &second, &second_record)];
    for (run, said, payload, record) in runs {
        assert_eq!(said.code, Some(0), "the {run} session run ran beside the held lock: {said:?}");
        ran_its_command(said, payload);
        assert!(lines_starting(said, BUSY_WAIT_PREFIX).is_empty(), "the {run} run never waited: {said:?}");
        let left = left_by(record);
        assert!(
            left.children.is_empty() && !left.stand_in_running,
            "the {run} run left nothing running: {said:?}"
        );
    }
    assert_eq!(beside.stdout, "ran\n", "the second ran while the first still ran: {beside:?}");
    assert!(!record_while_running, "no session run writes a holder record: {outcome:?}");
    assert!(!holder_record(&first).exists(), "no holder record is left: {outcome:?}");
}

/// The payload of a hidden run of `case`'s work folder `key` running `command`: a session run with `DesktopHidden`.
fn hidden_payload(case: &Case, key: &str, command: &[&str]) -> Value {
    let mut payload = session_payload(case, key, command);
    payload["DesktopHidden"] = json!(true);
    payload
}

/// The desktop name `fake-tool desktop-name-to` wrote at `path`.
fn desktop_named(path: &Path) -> String {
    fs::read_to_string(path).expect("the command wrote its desktop's name")
}

/// Asserts `name` is a hidden desktop's, as the helper names one: `gate-` and 32 random hex digits, never `Default`.
fn is_hidden_desktop(name: &str, outcome: &Outcome) {
    let random = name.strip_prefix("gate-").unwrap_or_default();
    assert!(
        random.len() == 32 && random.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "the command ran on a desktop of its own, gate- and 32 random hex digits, not {name:?}: {outcome:?}"
    );
}

/// The one hand-off line of `outcome`: the desktop helper's start of the command, naming the desktop it ran on.
fn hand_off_line(outcome: &Outcome) -> String {
    let lines = lines_starting(outcome, "gate: the desktop helper pid=");
    assert_eq!(lines.len(), 1, "one hand-off line: {outcome:?}");
    lines[0].to_string()
}

#[test]
fn a_hidden_desktop_run_runs_its_command_on_a_desktop_of_its_own() {
    let case = Case::new("desktop_hidden_own");
    let named = case.folder().join("desktop-name");
    let payload = hidden_payload(&case, "k", &[FAKE_TOOL, "desktop-name-to", &shown(&named), "out", "ran"]);

    let outcome = handed_off(&case, &payload, "ok");

    assert_eq!(
        outcome.code,
        Some(0),
        "the hidden run passed, its command alive after the helper left: {outcome:?}"
    );
    ran_its_command(&outcome, &payload);
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    let name = desktop_named(&named);
    is_hidden_desktop(&name, &outcome);
    assert!(
        hand_off_line(&outcome).ends_with(&format!(" on the hidden desktop {name}")),
        "the log names the hidden desktop the command ran on: {outcome:?}"
    );
    // The stand-in helper made it in the suite's own window station, where the case can look for it.
    let left = gate_win32::desktop_exists(&name).expect("the desktop is looked for");
    assert!(!left, "the hidden desktop is gone once the run has ended: {outcome:?}");
}

#[test]
fn a_hidden_run_whose_desktop_cannot_be_made_is_refused_with_the_helper_s_error() {
    let case = Case::new("desktop_hidden_no_desktop");
    let mark = case.folder().join("marked");
    let payload = hidden_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&mark), "out", "ran"]);

    let outcome = handed_off(&case, &payload, "no-desktop");

    let line = format!("{NO_DESKTOP}the desktop helper failed: the command's start could not be set up: the no-desktop fault refused the desktop");
    refused_with(&outcome, &payload, &line);
    assert_eq!(lines_starting(&outcome, NO_DESKTOP), [line.as_str()], "one refusal line: {outcome:?}");
    assert!(!mark.exists(), "the command never ran: {outcome:?}");
}

#[test]
fn a_hidden_desktop_run_takes_no_desktop_lock() {
    let case = Case::new("desktop_hidden_no_lock");
    let named = case.folder().join("desktop-name");
    let payload = hidden_payload(&case, "k", &[FAKE_TOOL, "desktop-name-to", &shown(&named), "out", "ran"]);
    let held = HeldDesktop::hold(&case);

    let outcome = handed_off(&case, &payload, "ok");
    drop(held);

    assert_eq!(outcome.code, Some(0), "the hidden run ran beside the held lock: {outcome:?}");
    ran_its_command(&outcome, &payload);
    assert!(lines_starting(&outcome, BUSY_WAIT_PREFIX).is_empty(), "it never waited: {outcome:?}");
    assert!(!holder_record(&payload).exists(), "no hidden run writes a holder record: {outcome:?}");
    is_hidden_desktop(&desktop_named(&named), &outcome);
}

#[test]
fn two_hidden_desktop_runs_get_different_desktops() {
    let case = Case::new("desktop_hidden_two");
    let go = case.folder().join("go");
    let (first_named, second_named) = (case.folder().join("first-name"), case.folder().join("second-name"));
    let first = hidden_payload(
        &case,
        "a",
        &[FAKE_TOOL, "desktop-name-to", &shown(&first_named), "out", "holding", "wait", &shown(&go)],
    );
    let second = hidden_payload(&case, "b", &[FAKE_TOOL, "desktop-name-to", &shown(&second_named), "out", "ran"]);

    let running = desktop_call(&case, &first, "ok", &[]).start();
    running.wait_for_stdout("holding");
    let beside = handed_off(&case, &second, "ok");
    let_go(&go);
    let outcome = running.finish_read();

    for (run, said, payload) in [("first", &outcome, &first), ("second", &beside, &second)] {
        assert_eq!(said.code, Some(0), "the {run} hidden run passed: {said:?}");
        ran_its_command(said, payload);
    }
    let (one, other) = (desktop_named(&first_named), desktop_named(&second_named));
    is_hidden_desktop(&one, &outcome);
    is_hidden_desktop(&other, &beside);
    assert_ne!(one, other, "two runs at once, each on its own desktop: {outcome:?} {beside:?}");
}

#[test]
fn a_session_run_writes_no_holder_record() {
    let case = Case::new("desktop_session_no_record");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let payload = session_payload(&case, "k", &[FAKE_TOOL, "out", "holding", "wait", &go_word]);
    let record = holder_record(&payload);

    let running = desktop_call(&case, &payload, "ok", &[]).start();
    running.wait_for_stdout("holding");
    let kept = record.exists();
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    ran_its_command(&outcome, &payload);
    assert!(!kept, "a session run keeps no holder record while its command runs: {outcome:?}");
    assert!(!record.exists(), "a session run leaves no holder record: {outcome:?}");
    assert!(
        hand_off_line(&outcome).ends_with(" on the visible desktop"),
        "a session run's log names the visible desktop: {outcome:?}"
    );
}

#[test]
fn a_locked_run_still_waits_behind_a_held_lock() {
    let case = Case::new("desktop_locked_waits");
    let mut payload = ready_payload(&case, COMMAND);
    payload["DesktopSession"] = json!(false);
    let held = HeldDesktop::hold(&case);

    let running = desktop_call(&case, &payload, "ok", &[]).start();
    running.wait_for_stderr(BUSY_WAIT);
    drop(held);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "the locked run took the desktop once it was free: {outcome:?}");
    assert_eq!(lines_starting(&outcome, BUSY_WAIT), [BUSY_WAIT], "the busy line, once: {outcome:?}");
    ran_its_command(&outcome, &payload);
    assert!(
        hand_off_line(&outcome).ends_with(" on the visible desktop"),
        "a locked run's log names the visible desktop: {outcome:?}"
    );
}

#[test]
fn a_desktop_wait_is_capped_at_the_runs_timeout() {
    let case = Case::new("desktop_wait_capped");
    let mut payload = desktop_payload(&case, "k", COMMAND, 600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    // The run's ceiling, which the box reads as `Timeout`, caps its wait for the desktop below the wait it asked for.
    payload["Timeout"] = json!(1);
    let held = HeldDesktop::hold(&case);

    let outcome = run_desktop(&case, &payload, "ok", "active", DESKTOP_MS);
    drop(held);

    refused_with(&outcome, &payload, BUSY_FOR_1_S);
    assert_eq!(lines_starting(&outcome, BUSY_WAIT), [BUSY_WAIT], "the busy line, once: {outcome:?}");
}

#[test]
fn box_stop_during_the_desktop_wait_is_stopped_before_the_command_started() {
    let case = Case::new("desktop_stop_in_wait_one_repo");
    let mut payload = desktop_payload(&case, "k", COMMAND, 600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let held = HeldDesktop::hold(&case);
    let running = desktop_call(&case, &payload, "ok", &[]).start();
    running.wait_for_stderr(BUSY_WAIT);

    let stopped = gate_box(&case, "stop", &request_line(&payload), None);
    let outcome = running.finish_read();
    drop(held);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the wait fails the run: {outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    assert!(said.contains(&stopped_line_for(field(&payload, "Job")).as_str()), "{outcome:?}");
    assert!(
        !said.iter().any(|line| line.starts_with("gate: remote back commits:")),
        "a single repository has no back commits line: {outcome:?}"
    );
    assert!(lines_starting(&outcome, "gate-remote-refused:").is_empty(), "no desktop tag: {outcome:?}");
    assert!(
        lines_starting(&outcome, &started_line(&payload)).is_empty(),
        "no start marker: {outcome:?}"
    );
}

/// A client gone while the run waits for the builder's desktop ends the wait: the heartbeat, which writes a line every
/// period while no command is watched, finds the closed stderr, and the box ends with 255 before it starts anything.
#[test]
fn a_closed_stderr_pipe_during_the_desktop_wait_ends_it_with_255_and_starts_nothing() {
    let case = Case::new("desktop_gone_in_wait");
    let payload = ready_payload(&case, COMMAND);
    let held = HeldDesktop::hold(&case);
    let seams = desktop_seams(&case, "ok", "active", HAND_OFF_MS);
    let mut args = vec!["box", "--test-heartbeat-ms", "200"];
    args.extend(seams.iter().map(String::as_str));
    args.push("run");
    let mut call = bare_box_call(&case, &args, &request_line(&payload));
    call.env(INPUT_DESKTOP_VARIABLE, DEFAULT_DESKTOP);
    let (running, stderr) = call.start_with_closable_stderr();
    running.wait_for_stderr(BUSY_WAIT);

    stderr.close();
    let outcome = ended_within(running, QUIET_CLIENT_GONE_GUARD);
    drop(held);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert_eq!(outcome.stdout, "", "stdout is empty, so the command never ran: {outcome:?}");
    assert!(
        lines_starting(&outcome, &started_line(&payload)).is_empty(),
        "no start marker before stderr closed: {outcome:?}"
    );
    let stopped = gate_box(&case, "stop", &request_line(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(stopped.stdout, "", "no job was left to stop: {stopped:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_stop_during_a_desktop_run_ends_it() {
    let case = Case::new("desktop_stop_in_run");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    // `pid` first, so the case can name the command's process; then it waits for a go this case never writes.
    let payload = ready_payload(&case, &[FAKE_TOOL, "pid", "wait", &go_word]);
    let running = desktop_call(&case, &payload, "ok", &[]).start();
    let printed = running.wait_for_stdout("pid ");
    let pid: u32 = printed
        .lines()
        .find_map(|line| unstamped(line).text.strip_prefix("pid "))
        .and_then(|pid| pid.trim().parse().ok())
        .expect("the command printed its pid");
    // The pid and the creation time together, so another case's process at a reused pid is never taken for this one.
    let created = Win32ProcessTable
        .snapshot()
        .into_iter()
        .find(|process| process.pid == pid)
        .and_then(|process| process.created);
    assert!(created.is_some(), "the command's creation time can be read: {pid}");

    let stopped = gate_box(&case, "stop", &request_line(&payload), None);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(
        stopped.stdout,
        format!("gate: remote stopped job {}\n", field(&payload, "Job")),
        "{stopped:?}"
    );
    assert_eq!(stopped.stderr, "", "{stopped:?}");
    wait_until("the stopped desktop command ending", || {
        !Win32ProcessTable
            .snapshot()
            .iter()
            .any(|process| process.pid == pid && process.created == created)
    });
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(124), "the stopped command's status: {outcome:?}");
    ran_its_command(&outcome, &payload);
}

#[test]
fn a_stop_while_the_desktop_command_is_parked_says_it_was_stopped_before_start() {
    let case = Case::new("desktop_stop_parked");
    let park = case.folder().join("park");
    let parked = case.folder().join("park.parked");
    let mark = case.folder().join("marked");
    let (park_word, mark_word) = (shown(&park), shown(&mark));
    let payload = ready_payload(&case, &[FAKE_TOOL, "mark", &mark_word, "out", "ran"]);
    let running = desktop_call(&case, &payload, "ok", &["--test-box-park-launch", &park_word]).start();
    running.wait_until("the box parked before the command's marker", || parked.exists());

    let stopped = gate_box(&case, "stop", &request_line(&payload), None);
    let_go(&park);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop while the command is parked fails the run: {outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    assert!(said.contains(&stopped_line_for(field(&payload, "Job")).as_str()), "{outcome:?}");
    let marker = started_line(&payload);
    assert_eq!(
        lines_starting(&outcome, &marker),
        [marker.as_str()],
        "the marker was said before the stop look: {outcome:?}"
    );
    assert!(!mark.exists(), "the command never ran: {outcome:?}");
}

#[test]
fn a_desktop_command_that_cannot_start_never_waits_for_the_desktop() {
    let case = Case::new("desktop_cannot_start");
    let _held = HeldDesktop::hold(&case);

    let mut missing = desktop_payload(&case, "k", &["gate-no-such-program-anywhere"], 1);
    snapshot(&case, &mut missing, &[("write.cmd", "@echo x>new.txt\r\n")]);
    let not_found = run_desktop(&case, &missing, "ok", "active", DESKTOP_MS);
    assert_eq!(not_found.code, Some(127), "{not_found:?}");
    assert_eq!(
        lines_starting(&not_found, "gate: could not start gate-no-such-program-anywhere").len(),
        1,
        "{not_found:?}"
    );

    let mut batch = desktop_payload(&case, "k", &[r".\write.cmd", "%PATH%"], 1);
    batch["Snapshot"] = missing["Snapshot"].clone();
    let refused = run_desktop(&case, &batch, "ok", "active", DESKTOP_MS);
    assert_eq!(refused.code, Some(2), "{refused:?}");
    assert_eq!(
        lines_starting(&refused, "gate: a .cmd or .bat command cannot take a word"),
        ["gate: a .cmd or .bat command cannot take a word holding a line break or a %NAME% cmd.exe would expand: %PATH%"],
        "{refused:?}"
    );

    for outcome in [&not_found, &refused] {
        assert!(lines_starting(outcome, BUSY_WAIT).is_empty(), "never waited for the desktop: {outcome:?}");
        assert!(lines_starting(outcome, "gate-remote-refused:").is_empty(), "no desktop tag: {outcome:?}");
    }
    assert!(
        !Path::new(field(&batch, "Work")).join("new.txt").exists(),
        "the batch command did not run"
    );
}

#[test]
fn desktop_true_without_a_wait_exits_2() {
    let case = Case::new("desktop_no_wait");
    let mut payload = box_payload(&case, "k", COMMAND);
    payload["Snapshot"] = json!(UNFETCHED);
    payload["Desktop"] = json!(true);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate: box payload "),
        ["gate: box payload lacks DesktopWait"],
        "{outcome:?}"
    );
}

#[test]
fn a_warm_up_that_asks_for_the_desktop_exits_2() {
    let case = Case::new("desktop_warm_up");
    let mut payload = unfetched_payload(&case);
    payload.as_object_mut().expect("the payload is an object").remove("Command");
    payload["WarmCommands"] = json!([COMMAND]);
    payload["WarmHash"] = json!("5f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0");
    payload["Timeout"] = json!(600);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate: box payload "),
        ["gate: box payload asks a warm-up for the desktop"],
        "{outcome:?}"
    );
}

#[test]
fn a_killed_box_ends_its_desktop_command_and_the_next_run_takes_the_abandoned_lock() {
    let case = Case::new("desktop_killed_box");
    // A sleep longer than the suite's hang guard, so nothing but the run's job can end the command inside the case.
    let payload = ready_payload(&case, &[FAKE_TOOL, "pid", "sleep", "620000"]);
    // Open across both runs, so the lock the killed box held is still there for the second run to find abandoned.
    let _kept = KeptDesktop::open(&case);
    // The record seam keeps the stand-in helper in no job of the box's, so the command is only ever in the run's own
    // job, and only that job's kill-on-close can end it once the box is gone.
    let mut call = desktop_call(&case, &payload, "ok", &[]);
    let record = recorded(&case, &mut call, "killed");
    let running = call.start();
    let pid = printed_pid(&running.wait_for_stdout("pid "));
    let created = started_at(pid);
    assert!(created.is_some(), "the command's creation time can be read: {pid}");

    // As a lost connection's cut kills the box while it holds the builder's desktop and the run's job.
    let killed = running.kill();

    // The run's job went with the box's last handle on it, so the next run can take the same name.
    wait_until("the killed box's desktop job ending", || {
        OpenedJob::open_to_list(field(&payload, "Job")).expect("the job can be opened").is_none()
    });
    wait_until_all_ended(&[(pid, created)], "the killed box's desktop command ending");
    let left = left_by(&record);
    assert!(!left.recorded.is_empty(), "the stand-in started the command: {killed:?}");
    assert!(
        left.children.is_empty(),
        "no child of the stand-in outlives the box: {:?} {killed:?}",
        left.children
    );
    assert!(
        !left.stand_in_running,
        "the stand-in itself does not outlive the box: {} created {} {killed:?}",
        left.stand_in, left.stand_in_created
    );

    let mut next = payload.clone();
    next["Command"] = json!(COMMAND);
    let outcome = handed_off(&case, &next, "ok");

    assert_eq!(outcome.code, Some(0), "the next run took the lock and ran: {killed:?} {outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    assert_eq!(
        lines_starting(&outcome, ABANDONED),
        [ABANDONED],
        "the abandoned lock, said once: {outcome:?}"
    );
    assert!(
        lines_starting(&outcome, BUSY_WAIT).is_empty(),
        "the next run found the lock abandoned, not held: {outcome:?}"
    );
}

#[test]
fn the_ceiling_kills_a_desktop_command() {
    let case = Case::new("desktop_ceiling_kill");
    let mut payload = desktop_payload(&case, "k", &[FAKE_TOOL, "sleep", "10000"], 30);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    let outcome = desktop_call(&case, &payload, "ok", &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]).finish_read();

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
}

/// A desktop command that never ends by itself, its snapshot made and its root counted, held by the critical session
/// `c1`.
fn endless_desktop(case: &Case) -> Value {
    critical_desktop(case, &[FAKE_TOOL, "sleep", UNTIL_KILLED])
}

/// A desktop run of `command`, its snapshot made and its root counted, held by the critical session `c1`.
fn critical_desktop(case: &Case, command: &[&str]) -> Value {
    let mut base = desktop_payload(case, "k", command, 30);
    snapshot(case, &mut base, &[("a.txt", "a\n")]);
    counted(&root_of(case), 1);
    let measured = critical(&base, "c1");
    preflight_passes(case, &measured, T);
    measured
}

/// `gate box run` of `payload` handed to the stand-in helper, the box's clock standing at [`T`], with the box's
/// `extra` seams.
fn measured_call(case: &Case, payload: &Value, extra: &[&str]) -> Outcome {
    let now = T.to_string();
    let mut seams = vec!["--test-box-now", &now, "--test-box-drain-readable-only", "true"];
    seams.extend_from_slice(extra);
    desktop_call(case, payload, "ok", &seams).finish_read()
}

#[test]
fn a_critical_desktop_run_with_no_timeout_is_ended_at_the_hold_s_limit_and_lets_the_builder_go() {
    let case = Case::new("desktop_critical_limit_kill");
    let measured = endless_desktop(&case);

    let ended = measured_call(&case, &measured, &["--test-box-critical-limit-ms", "300"]);

    assert_eq!(ended.code, Some(124), "{ended:?}");
    assert_in_order(
        &ended.stderr,
        &[
            &started_line(&measured),
            "gate: a critical run may hold a builder for 600 s; ended\n",
            "gate: TIMED OUT ",
            &timed_out_tag(&measured),
        ],
    );
    assert_eq!(claim(&root_of(&case), 64), None, "the claim goes as the box run ends");
}

#[test]
fn a_critical_desktop_run_whose_limit_passed_before_the_hand_off_starts_nothing_and_fails() {
    let case = Case::new("desktop_critical_limit_passed");
    let measured = endless_desktop(&case);
    set_admitted(&root_of(&case), T - 600);

    let failed = measured_call(&case, &measured, &[]);

    assert_eq!(failed.code, Some(1), "{failed:?}");
    assert!(
        failed
            .stderr
            .contains("gate: a critical run may hold a builder for 600 s; they passed before the command started\n"),
        "{failed:?}"
    );
    assert!(!failed.stderr.contains(&started_line(&measured)), "no marker says it started: {failed:?}");
    assert_eq!(claim(&root_of(&case), 64), None, "the builder is let go");
}

#[test]
fn a_critical_desktop_run_ended_at_the_hold_s_limit_says_its_load_around_the_command_and_after_its_kill() {
    let case = Case::new("desktop_critical_load_limit");
    let measured = endless_desktop(&case);

    let ended = measured_call(
        &case,
        &measured,
        &["--test-box-load-window-ms", "100", "--test-box-critical-limit-ms", "2000"],
    );

    assert_eq!(ended.code, Some(124), "{ended:?}");
    assert_in_order(
        &ended.stderr,
        &[
            "gate: load at start over ",
            &started_line(&measured),
            &timed_out_tag(&measured),
            "gate: load at end over ",
        ],
    );
}

#[test]
fn a_critical_desktop_run_says_its_load_before_the_start_marker_and_after_its_command() {
    let case = Case::new("desktop_critical_load_passed");
    let measured = critical_desktop(&case, &[FAKE_TOOL, "err", "the last words"]);

    let ran = measured_call(&case, &measured, &["--test-box-load-window-ms", "100"]);

    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_in_order(
        &ran.stderr,
        &[
            "gate: load at start over ",
            &started_line(&measured),
            "the last words",
            "gate: load at end over ",
        ],
    );
}

#[test]
fn a_closed_stdout_pipe_stops_a_desktop_job_and_exits_255() {
    let case = Case::new("desktop_closed_stdout");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let payload = ready_payload(&case, &[FAKE_TOOL, "err", "started", "wait", &go_word, "out", "x", "sleep", "10000"]);
    let running = desktop_call(&case, &payload, "ok", &[]).start_with_closed_stdout();
    running.wait_for_stderr("started");
    let_go(&go);

    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote the client closed the connection; stopped job "),
        "{outcome:?}"
    );
}

/// The client's stderr closes while the desktop command runs: the command's next line on stderr, or the heartbeat's
/// probe, finds it gone, and the box stops the job and exits 255. Stderr closes only once the command has started: closed
/// from the box's start, the box's probe during the checkout's git finds it first and the run ends before any command.
/// The command then waits for a file the case never writes, so only the stop ends it.
#[test]
fn a_closed_stderr_pipe_stops_a_desktop_job_and_exits_255() {
    let case = Case::new("desktop_closed_stderr");
    let go = case.folder().join("go");
    let never = case.folder().join("never");
    let go_word = shown(&go);
    let never_word = shown(&never);
    let payload = ready_payload(&case, &[FAKE_TOOL, "out", "started", "wait", &go_word, "err", "x", "wait", &never_word]);
    let (running, stderr) = desktop_call(&case, &payload, "ok", &[]).start_with_closable_stderr();
    running.wait_for_stdout("started");
    stderr.close();
    let_go(&go);

    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
}

/// The pid of the command that printed its `pid <n>` line to `stdout`.
fn printed_pid(stdout: &str) -> u32 {
    stdout
        .lines()
        .find_map(|line| unstamped(line).text.strip_prefix("pid "))
        .and_then(|pid| pid.trim().parse().ok())
        .expect("the command printed its pid")
}

/// The creation time of the process `pid`, read now, so a process at a reused pid is never taken for it.
fn started_at(pid: u32) -> Option<jiff::Timestamp> {
    Win32ProcessTable
        .try_snapshot_without_command_lines()
        .expect("the process table can be listed")
        .into_iter()
        .find(|process| process.pid == pid)
        .and_then(|process| process.created)
}

/// Waits until no process of `ended`, each a pid and the creation time read while it ran, still runs: another process
/// at a reused pid is never taken for one of them.
fn wait_until_all_ended(ended: &[(u32, Option<jiff::Timestamp>)], what: &str) {
    wait_until(what, || {
        let snapshot = Win32ProcessTable
            .try_snapshot_without_command_lines()
            .expect("the process table can be listed");
        ended
            .iter()
            .all(|(pid, created)| !snapshot.iter().any(|process| process.pid == *pid && process.created == *created))
    });
}
