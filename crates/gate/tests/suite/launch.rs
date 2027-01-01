//! A real run: the command started with its environment, its output and errors and the gate's own lines in the
//! log, each stamped, the marker scan, the tail and the verdict line, a start failure, a refused batch word, a log another run's
//! command holds and a log inside the state root, and words reaching the command exactly, through a program and
//! through a `.cmd` file.

use std::fs;
use std::path::{Path, PathBuf};

use gate_state::{KernelObject, StateRoot};
use gate_win32::{NamedEvent, StoppableProcess};

use crate::harness::pin_to_one_core_at_normal;
use crate::support::{
    Case, Escapee, FAKE_TOOL, GATE, Go, assert_in_order, copy_tool, events, exit_of, finish, log_texts, none_words, process_lines, run_words,
    said_pid, shown, spawn_of, start, wait_for_file, wait_until, wait_until_closed, write_counts,
};

/// The exit code a process the gate ends at its run's end is given.
const STOPPED: u32 = 124;

/// The options of a run that stays here and runs its command on a hidden desktop.
pub(crate) const LOCAL_HIDDEN: [&str; 5] = ["--local", "--reason", "the suite's hidden run", "--desktop", "hidden"];
/// The start of the line a run says its command's hidden desktop with, the desktop's name after it.
pub(crate) const HIDDEN_LINE: &str = "gate: running here on the hidden desktop ";

/// A light pool of one slot.
const ONE_LIGHT: &str = r#"{"v":1,"light":1}"#;
/// A light pool of two slots.
const TWO_LIGHT: &str = r#"{"v":1,"light":2}"#;

/// cmd.exe's `%VAR%` forms, with `VAR` set in the gate's environment.
const PERCENT_WORDS: [&str; 4] = ["%CD%", "%VAR:~0,3%", "%VAR:a=b%", "%RANDOM%"];

/// Words the C runtime and cmd.exe would split, unquote or misread unless each is quoted for its reader.
const QUOTED_WORDS: [&str; 11] = [
    "a b",
    "",
    r#"x"y"#,
    r"c:\dir with space\",
    r#"back\\"quote"#,
    "h\u{e9}llo w\u{f6}rld",
    "\u{65e5}\u{672c}\u{8a9e}",
    "\u{1f600}",
    "-p:Name=Value",
    "a&b",
    "(x)",
];

fn log_path(case: &Case) -> PathBuf {
    case.folder().join("out.log")
}

/// The log's texts, unstamped, without the process lines ([`log_texts`]).
fn log_text(case: &Case) -> String {
    log_texts(&log_path(case))
}

/// A `.cmd` file in the case root that hands its words to `fake-tool argv`, by the fake tool's absolute path.
fn write_shim(case: &Case) -> String {
    let shim = case.folder().join("shim.cmd");
    fs::write(&shim, format!("@\"{FAKE_TOOL}\" argv %*\r\n")).expect("the shim can be written");
    shown(&shim)
}

/// The line the gate refuses a batch target's `word` with.
fn refusal(word: &str) -> String {
    format!("gate: a .cmd or .bat command cannot take a word holding a line break or a %NAME% cmd.exe would expand: {word}\n")
}

/// What `fake-tool argv` writes for `words`: each on its own line.
fn argv_output(words: &[&str]) -> Vec<u8> {
    words.iter().flat_map(|word| format!("{word}\n").into_bytes()).collect()
}

/// Whether `text` opens with the lines `hello` and `oops`, in either order, then the passed verdict: the two come
/// from separate pipes read by separate readers, so their order is a race.
fn starts_with_hello_and_oops_then_passed(text: &str) -> bool {
    let mut parts = text.splitn(3, '\n');
    let mut first_two = [parts.next().unwrap_or_default(), parts.next().unwrap_or_default()];
    first_two.sort_unstable();
    first_two == ["hello", "oops"] && parts.next().is_some_and(|rest| rest.starts_with("gate: passed in "))
}

#[test]
fn a_run_launches_its_command_and_passes_its_status() {
    let case = Case::new("a_run_launches_its_command_and_passes_its_status");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "hello", "err", "oops", "exit", "0"]));

    let log = shown(&log_path(&case));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(
        starts_with_hello_and_oops_then_passed(&outcome.stdout),
        "the tail, then the verdict: {outcome:?}"
    );
    let passed = format!(
        r"\ngate: passed in \d+ s \(load-adjusted \d+ s, ceiling 3600 s\)\. Full output: {}\n\z",
        regex::escape(&log)
    );
    assert!(
        regex::Regex::new(&passed).expect("the pattern is valid").is_match(&outcome.stdout),
        "{outcome:?}"
    );
    let text = log_text(&case);
    assert!(
        starts_with_hello_and_oops_then_passed(&text),
        "output and errors, then the gate's lines: {text}"
    );
    assert!(!case.folder().join("out.log.err").exists(), "no .err file is written");
}

#[test]
fn exit_3_is_passed_through_with_the_failed_line() {
    let case = Case::new("exit_3_is_passed_through_with_the_failed_line");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "hi", "exit", "3"]));

    let failed = format!("gate: FAILED (status 3). Full output: {}\n", shown(&log_path(&case)));
    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    assert_eq!(outcome.stdout, "hi\n");
    assert_eq!(outcome.stderr, failed);
    assert_eq!(log_text(&case), format!("hi\n{failed}"));
}

#[test]
fn a_marker_with_exit_0_is_status_1() {
    let case = Case::new("a_marker_with_exit_0_is_status_1");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "Build FAILED.", "exit", "0"]));

    let log = shown(&log_path(&case));
    let number = line_number(&raw_lines(&case), "Build FAILED.");
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{number}:Build FAILED.\nBuild FAILED.\n"),
        "the marker lines, then the tail"
    );
    assert_eq!(
        outcome.stderr,
        format!("gate: command exited 0 but its log reports a failure -> {log}\ngate: FAILED (status 1). Full output: {log}\n")
    );
}

#[test]
fn a_no_test_projects_line_with_exit_0_is_status_1() {
    let case = Case::new("a_no_test_projects_line_with_exit_0_is_status_1");

    let outcome = case.run(&run_words(
        "out.log",
        &[],
        &[FAKE_TOOL, "out", "No test projects were found.", "exit", "0"],
    ));

    let log = shown(&log_path(&case));
    let number = line_number(&raw_lines(&case), "No test projects were found.");
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{number}:No test projects were found.\nNo test projects were found.\n"),
        "the marker lines, then the tail"
    );
    assert_eq!(
        outcome.stderr,
        format!("gate: command exited 0 but its log reports a failure -> {log}\ngate: FAILED (status 1). Full output: {log}\n")
    );
}

#[test]
fn no_markers_keeps_status_0() {
    let case = Case::new("no_markers_keeps_status_0");

    let outcome = case.run(&run_words(
        "out.log",
        &["--no-markers"],
        &[FAKE_TOOL, "out", "Build FAILED.", "exit", "0"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(outcome.stdout.starts_with("Build FAILED.\ngate: passed in "), "{outcome:?}");
}

#[test]
fn a_missing_program_exits_127_and_releases_the_slot() {
    let case = Case::new("a_missing_program_exits_127_and_releases_the_slot");
    write_counts(&case.root(), ONE_LIGHT);

    let outcome = case.run(&run_words("out.log", &[], &["gate-no-such-program", "x"]));

    let start = format!("gate: could not start gate-no-such-program: {}", gate_win32::win32_message(2));
    let failed = format!("gate: FAILED (status 127). Full output: {}", shown(&log_path(&case)));
    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{start}\n{failed}\n"));
    assert_eq!(outcome.stdout, format!("{start}\n"), "the log's tail holds the gate's line");
    assert_eq!(log_text(&case), format!("{start}\n{failed}\n"));
    let journalled = events(&case);
    let names: Vec<&str> = journalled.iter().filter_map(|event| event["event"].as_str()).collect();
    assert_eq!(names, ["queue", "take", "release"]);
    assert_eq!(journalled[2]["status"], 127);

    let next = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "exit", "0"]));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert_eq!(next.stderr, "", "the slot was released, not left held: {next:?}");
}

/// The suite's own `PATH` with `folders` in front, for a case whose bare word must be found in one of them.
fn path_with(folders: &[PathBuf]) -> std::ffi::OsString {
    let own = std::env::var_os("PATH").expect("PATH is set");
    std::env::join_paths(folders.iter().cloned().chain(std::env::split_paths(&own))).expect("the folders join into a PATH")
}

/// A bare name holding a dot that is not a `PATHEXT` extension, the shape a versioned Godot exe's derived name has, is
/// found on `PATH` as `<name>.exe`.
#[test]
fn a_dotted_bare_name_is_found_with_exe_appended() {
    let case = Case::new("a_dotted_bare_name_is_found_with_exe_appended");
    copy_tool(&case, "fake.tool.v1.exe");
    let mut command = case.gate(&run_words("out.log", &[], &["fake.tool.v1", "out", "ran", "exit", "0"]));
    command.env("PATH", path_with(&[case.folder()]));

    let outcome = finish(command);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.starts_with("ran\n"), "{outcome:?}");
}

#[test]
fn a_refused_batch_word_exits_2_before_queueing() {
    let case = Case::new("a_refused_batch_word_exits_2_before_queueing");
    let shim = write_shim(&case);

    let outcome = case.run(&run_words("out.log", &[], &[&shim, "%PATH%"]));

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, refusal("%PATH%"));
    assert!(!case.root().join("events.jsonl").exists(), "nothing was queued");
    assert!(!log_path(&case).exists(), "no log was readied");
}

#[test]
fn the_build_server_environment_reaches_the_command() {
    let case = Case::new("the_build_server_environment_reaches_the_command");
    let command = [
        FAKE_TOOL,
        "env",
        "SharedCompilationId",
        "env",
        "MSBUILDNODEHANDSHAKESALT",
        "env",
        "MSBUILDUSESERVER",
        "env",
        "DOTNET_CLI_USE_MSBUILD_SERVER",
        "env",
        "MSBUILDDISABLENODEREUSE",
        "env",
        "GATE_SLOT_HELD",
        "env",
        "GATE_STATE_DIR",
        "env",
        "_MSPDBSRV_ENDPOINT_",
    ];
    let mut gate = case.gate(&run_words("out.log", &[], &command));
    // An inherited MSBuild server switch is overridden; node reuse is turned off by the gate itself, not inherited from a
    // gate above the suite's own run. An inherited PDB server endpoint is replaced with the run's own.
    gate.env("MSBUILDUSESERVER", "1")
        .env("_mspdbsrv_endpoint_", "inherited")
        .env_remove("MSBUILDDISABLENODEREUSE");
    let running = start(gate);
    let pid = running.id();

    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let text = log_text(&case);
    let lines: Vec<&str> = text.lines().collect();
    let marker: Vec<&str> = lines[5].split(':').collect();
    let root = StateRoot::new(&shown(&case.root()), None);
    let hash = root.hash().expect("a case root is not the default root");
    assert_eq!(marker.len(), 4, "{text}");
    assert_eq!((marker[0], marker[1], marker[3]), ("light", pid.to_string().as_str(), hash), "{text}");
    assert!(marker[2].parse::<u64>().is_ok(), "the gate's start in epoch ms: {text}");
    let run_id = format!("gate-{pid}-{}-{hash}", marker[2]);
    assert_eq!(
        lines[..2],
        [run_id.as_str(), run_id.as_str()],
        "the compiler server and the nodes are the run's: {text}"
    );
    assert_eq!(lines[2..5], ["0", "0", "1"], "the MSBuild server and node reuse are off: {text}");
    assert_eq!(lines[6], shown(&case.root()), "{text}");
    assert_eq!(lines[7], run_id.as_str(), "the PDB server endpoint is the run's: {text}");
}

/// The gate turns shared compilation off for every command it starts, an inherited `true` included: a command that waits
/// for every process in its job never ends while the run's own Roslyn compiler server idles in it (GATE-383; Godot's
/// console wrapper waits for its whole job).
#[test]
fn the_command_gets_shared_compilation_off_over_an_inherited_on() {
    let case = Case::new("the_command_gets_shared_compilation_off_over_an_inherited_on");
    let mut gate = case.gate(&run_words("out.log", &[], &[FAKE_TOOL, "env", "UseSharedCompilation"]));
    gate.env("UseSharedCompilation", "true");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        log_text(&case).lines().next(),
        Some("false"),
        "the command sees the gate's value, not the inherited one"
    );
}

#[test]
fn an_env_pair_reaches_the_command_and_cannot_undo_the_gate_s_own() {
    let case = Case::new("an_env_pair_reaches_the_command_and_cannot_undo_the_gate_s_own");
    let command = [
        FAKE_TOOL,
        "env",
        "ZZ_GATE_ENV_GIVEN",
        "env",
        "ZZ_GATE_ENV_OTHER",
        "env",
        "MSBUILDUSESERVER",
    ];
    let extra = ["--env", "zz_gate_env_given=from --env", "--env", "ZZ_GATE_ENV_OTHER=a=b"];
    let mut gate = case.gate(&run_words("out.log", &extra, &command));
    gate.env("ZZ_GATE_ENV_GIVEN", "inherited").env("MSBUILDUSESERVER", "1");

    let outcome = start(gate).finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let text = log_text(&case);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[..3],
        ["from --env", "a=b", "0"],
        "the pair replaces an inherited value under another letter case, and the gate's own setting stays: {text}"
    );

    let refused = case.run(&run_words("refused.log", &["--env", "MSBUILDUSESERVER=1"], &[FAKE_TOOL, "exit", "0"]));

    assert_eq!(refused.code, Some(2), "{refused:?}");
    assert!(
        refused
            .stderr
            .starts_with("gate: --env sets MSBUILDUSESERVER, which the gate sets itself\nusage: gate run"),
        "{refused:?}"
    );
    assert!(!case.folder().join("refused.log").exists(), "a refused run readies no log");
}

#[test]
fn a_forwarded_env_name_reaches_the_command_and_the_gate_does_not_say_its_value() {
    let case = Case::new("a_forwarded_env_name_reaches_the_command_and_the_gate_does_not_say_its_value");
    let command = [FAKE_TOOL, "env", "ZZ_GATE_FORWARDED"];
    let mut gate = case.gate(&run_words("out.log", &["--env", "ZZ_GATE_FORWARDED"], &command));
    gate.env("ZZ_GATE_FORWARDED", "from the caller's environment");

    let outcome = start(gate).finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let text = log_text(&case);
    assert!(
        text.lines().any(|line| line == "from the caller's environment"),
        "the command sees the forwarded value: {text}"
    );
    assert!(
        !outcome
            .stdout
            .lines()
            .chain(outcome.stderr.lines())
            .any(|line| line.starts_with("gate: ") && line.contains("from the caller's environment")),
        "no line of the gate's says the value: {outcome:?}"
    );
    assert!(
        !text
            .lines()
            .any(|line| line.starts_with("gate: ") && line.contains("from the caller's environment")),
        "no line of the gate's says the value: {text}"
    );
}

#[test]
fn a_written_and_a_forwarded_value_may_hold_a_line_end() {
    let case = Case::new("a_written_and_a_forwarded_value_may_hold_a_line_end");
    let command = [FAKE_TOOL, "env", "ZZ_GATE_WRITTEN_LINES", "env", "ZZ_GATE_FORWARDED_LINES"];
    let extra = ["--env", "ZZ_GATE_WRITTEN_LINES=one\ntwo", "--env", "ZZ_GATE_FORWARDED_LINES"];
    let mut gate = case.gate(&run_words("out.log", &extra, &command));
    gate.env("ZZ_GATE_FORWARDED_LINES", "one\r\ntwo");

    let outcome = start(gate).finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    // The log holds lines, and a CR LF ends one as a LF does: each value reaches the command whole, its two lines
    // logged in order.
    let text = log_text(&case);
    assert!(
        text.starts_with("one\ntwo\none\ntwo\n"),
        "both values reach the command as they are: {text:?}"
    );
}

#[test]
fn two_runs_give_their_commands_different_compiler_server_ids() {
    let case = Case::new("two_runs_give_their_commands_different_compiler_server_ids");
    let first = case.run(&run_words("first.log", &[], &[FAKE_TOOL, "env", "SharedCompilationId"]));
    let second = case.run(&run_words("second.log", &[], &[FAKE_TOOL, "env", "SharedCompilationId"]));

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?} {second:?}");
    let id = |log: &str| log_texts(&case.folder().join(log)).lines().next().unwrap_or_default().to_owned();
    let (first_id, second_id) = (id("first.log"), id("second.log"));
    assert!(first_id.starts_with("gate-"), "{first_id}");
    assert!(second_id.starts_with("gate-"), "{second_id}");
    assert_ne!(first_id, second_id, "each run has its own id");
}

#[test]
fn percent_forms_reach_a_program_untouched_and_a_batch_file_refuses_them() {
    let case = Case::new("percent_forms_reach_a_program_untouched_and_a_batch_file_refuses_them");
    let shim = write_shim(&case);
    let mut command = vec![FAKE_TOOL, "argv"];
    command.extend(PERCENT_WORDS);
    let mut gate = case.gate(&run_words("out.log", &[], &command));
    gate.env("VAR", "abcdef");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        log_text(&case).as_bytes().starts_with(&argv_output(&PERCENT_WORDS)),
        "{}",
        log_text(&case)
    );
    for word in PERCENT_WORDS {
        let mut gate = case.gate(&run_words("out.log", &[], &[&shim, word]));
        gate.env("VAR", "abcdef");

        let refused = finish(gate);

        assert_eq!(refused.code, Some(2), "{word}: {refused:?}");
        assert_eq!(refused.stderr, refusal(word), "{word}");
    }
}

#[test]
fn quoted_spaced_and_non_ascii_words_reach_the_command_byte_for_byte() {
    let case = Case::new("quoted_spaced_and_non_ascii_words_reach_the_command_byte_for_byte");
    let shim = write_shim(&case);
    let expected = argv_output(&QUOTED_WORDS);
    let mut direct = vec![FAKE_TOOL, "argv"];
    direct.extend(QUOTED_WORDS);
    let mut through_cmd = vec![shim.as_str()];
    through_cmd.extend(QUOTED_WORDS);

    for command in [direct, through_cmd] {
        let outcome = case.run(&run_words("out.log", &[], &command));

        assert_eq!(outcome.code, Some(0), "{}: {outcome:?}", command[0]);
        let bytes = log_text(&case).into_bytes();
        assert!(bytes.starts_with(&expected), "{}: {}", command[0], log_text(&case));
        assert!(
            bytes[expected.len()..].starts_with(b"gate: passed in "),
            "{}: {}",
            command[0],
            log_text(&case)
        );
    }
}

#[test]
fn invalid_utf8_keeps_its_bytes_in_the_log_and_prints_as_replacement_characters() {
    let case = Case::new("invalid_utf8_keeps_its_bytes_in_the_log_and_prints_as_replacement_characters");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "bytes", "6f6b20fffe206261640a"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(log_text(&case).starts_with("ok \u{fffd}\u{fffd} bad\n"), "{:?}", log_text(&case));
    assert!(
        outcome.raw_stdout.starts_with("ok \u{fffd}\u{fffd} bad\n".as_bytes()),
        "{:?}",
        outcome.raw_stdout
    );
}

#[test]
fn a_takeover_line_comes_before_the_command_output_in_the_log() {
    let case = Case::new("a_takeover_line_comes_before_the_command_output_in_the_log");
    write_counts(&case.root(), ONE_LIGHT);
    let name = StateRoot::new(&shown(&case.root()), None).object_name(KernelObject::LightSlot(0));
    let go = shown(&case.folder().join("go"));
    let held_log = case.folder().join("held.log");
    let holder = case.start(&run_words("held.log", &[], &[FAKE_TOOL, "out", "holding", "wait", &go]));
    holder.wait_for_journal_event("take");
    wait_until("the holder's command writing its log", || {
        log_texts(&held_log).lines().any(|text| text == "holding")
    });
    let _orphans = holder.kill_for_orphans();

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "the command's output", "exit", "0"]));
    // The killed gate's command is let go, and every handle on the gate's log seen closed, before any assertion.
    fs::write(&go, "").expect("the go file can be written");
    wait_until_closed(&held_log);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    // The take is said before the command starts, and the log holds the gate's lines as they are said.
    let line = format!("gate: took {name}, which a killed gate had left held\n");
    assert_in_order(&log_text(&case), &[&line, "the command's output\n", "gate: passed in "]);
}

#[test]
fn an_exit_code_above_255_and_a_negative_one_are_passed_through_whole() {
    let case = Case::new("an_exit_code_above_255_and_a_negative_one_are_passed_through_whole");

    for (status, code) in [("300", 300), ("-1", -1)] {
        let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "exit", status]));

        assert_eq!(outcome.code, Some(code), "{outcome:?}");
        let failed = format!("gate: FAILED (status {code}). Full output: {}\n", shown(&log_path(&case)));
        assert!(outcome.stderr.ends_with(&failed), "{outcome:?}");
    }
}

#[test]
fn a_marker_after_a_lone_carriage_return_is_a_line_of_its_own() {
    let case = Case::new("a_marker_after_a_lone_carriage_return_is_a_line_of_its_own");

    let outcome = case.run(&run_words(
        "out.log",
        &[],
        &[FAKE_TOOL, "bytes", "3530250d4275696c64204641494c45442e0a", "exit", "0"],
    ));

    let number = line_number(&raw_lines(&case), "Build FAILED.");
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome.stdout.starts_with(&format!("{number}:Build FAILED.\n50%\nBuild FAILED.\n")),
        "{outcome:?}"
    );
}

#[test]
fn a_batch_file_named_through_a_dot_dot_is_still_a_batch_target() {
    let case = Case::new("a_batch_file_named_through_a_dot_dot_is_still_a_batch_target");
    let named = format!(r"{}\x\..", write_shim(&case));

    let outcome = case.run(&run_words("out.log", &[], &[&named, "%CD%"]));

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stderr, refusal("%CD%"));
}

#[test]
fn a_second_gate_on_the_log_of_a_running_gate_is_refused_at_once_and_leaves_that_log_whole() {
    let case = Case::new("a_second_gate_on_the_log_of_a_running_gate_is_refused_at_once_and_leaves_that_log_whole");
    write_counts(&case.root(), TWO_LIGHT);
    let log = case.folder().join("same.log");
    let go = shown(&case.folder().join("go"));
    // Its go file ends it, so its ceiling sits past the suite's hang guard: a short one could end it before the second gate looks.
    let held = [
        "run",
        "--slot",
        "light",
        "--timeout",
        "900",
        "--log",
        "same.log",
        "--",
        FAKE_TOOL,
        "out",
        "started",
        "wait",
        &go,
    ];
    let first = case.start(&held);
    // The first gate holds its log open while its command runs; the command itself holds no handle on it.
    wait_until("the first command writing its log", || {
        log_texts(&log).lines().any(|text| text == "started")
    });

    let second = case.run(&[
        "run",
        "--slot",
        "light",
        "--timeout",
        "5",
        "--log",
        "same.log",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);
    // The first command is let go before any assertion, so a failing one leaves no command waiting for ever.
    fs::write(&go, "").expect("the go file can be written");
    let outcome = first.finish();

    assert_eq!(second.code, Some(1), "{second:?}");
    assert_eq!(second.stdout, "", "{second:?}");
    assert_eq!(second.stderr, format!("gate: the log {} is in use by another gate\n", shown(&log)));
    let queued = events(&case).iter().filter(|event| event["event"] == "queue").count();
    assert_eq!(queued, 1, "only the first gate queued");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let text = log_texts(&log);
    assert!(text.starts_with("started\ngate: passed in "), "its own output, then its verdict: {text}");
}

#[test]
fn a_log_held_by_a_leftover_process_does_not_block_the_next_run() {
    let case = Case::new("a_log_held_by_a_leftover_process_does_not_block_the_next_run");
    let go = shown(&case.folder().join("go"));

    let first = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "first", "spawn-wait", &go]));
    let second = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "second"]));
    // The leftover is let go, and seen to end, before any assertion and before the case folder goes, so no helper is
    // left waiting.
    fs::write(&go, "").expect("the go file can be written");
    let leftover: Option<u32> = first.stdout.lines().find_map(|line| line.strip_prefix("spawned ")?.parse().ok());
    if let Some(pid) = leftover {
        wait_until("the leftover helper ending", || {
            gate_win32::process_start_of(pid).is_ok_and(|start| start.is_none())
        });
    }

    assert!(leftover.is_some(), "the first run's tail names the leftover: {first:?}");
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(second.code, Some(0), "the leftover's handles do not keep the log: {second:?}");
    let text = log_text(&case);
    assert!(
        text.starts_with("second\ngate: passed in "),
        "the second run's own output and verdict: {text}"
    );
}

/// Runs a command that starts a child in its job, a `fake-tool wait` on a go file no one writes until the case ends,
/// then exits with `status` once the case lets it; the gate's outcome and the child's exit code once it has ended,
/// `None` while it still runs. The child is opened while the command still runs, so its pid is pinned.
fn run_leaving_a_child(case: &Case, status: &str) -> (crate::support::Outcome, Option<u32>) {
    let (go, proceed) = (case.folder().join("go"), case.folder().join("proceed"));
    let (go_text, proceed_text) = (shown(&go), shown(&proceed));
    let command = [FAKE_TOOL, "spawn-wait", &go_text, "wait", &proceed_text, "exit", status];
    let running = case.start(&run_words("out.log", &[], &command));
    wait_until("the child's pid in the log", || {
        fs::read_to_string(log_path(case)).is_ok_and(|text| text.contains("spawned "))
    });
    let pid = said_pid(&log_text(case), "spawned ");
    let child = StoppableProcess::open(pid)
        .expect("the child is opened")
        .expect("the child runs: it waits for a go file no one has written");

    fs::write(&proceed, "").expect("the proceed file can be written");
    let outcome = running.finish();
    let ended = Escapee::exit_code_once_ended(&child);
    // The child is let go before any assertion, so a failing case leaves no helper waiting.
    fs::write(&go, "").expect("the go file can be written");
    (outcome, ended)
}

#[test]
fn a_process_left_in_the_job_ends_with_the_run() {
    let case = Case::new("a_process_left_in_the_job_ends_with_the_run");

    let (outcome, child) = run_leaving_a_child(&case, "0");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(child, Some(STOPPED), "the gate ended the child at the run's end: {outcome:?}");
    assert!(!outcome.stderr.contains("cannot end the run's job"), "{outcome:?}");
}

/// The command's own exit is no process left in the run's job, even when the gate wakes on the exit before the job's
/// list lets the process go.
#[test]
fn a_command_s_exit_is_no_process_left_in_its_job_on_one_core() {
    let case = Case::new("a_command_s_exit_is_no_process_left_in_its_job_on_one_core");
    // The gate and its command on one core, the gate at normal and its light command below it: the gate's wake on the
    // command's exit preempts the command's last thread before the job's list lets it go, as a busy machine does.
    pin_to_one_core_at_normal();

    let outcome = finish(case.gate(&run_words("out.log", &[], &[FAKE_TOOL, "exit", "0"])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("cannot end the run's job"), "{outcome:?}");
}

/// The name of the job the gate `gate` runs its command in under the case's root.
fn job_name(case: &Case, gate: u32) -> String {
    StateRoot::new(&shown(&case.root()), None).object_name(KernelObject::Job { gate_pid: gate })
}

/// The run's end looks at what its command left before the verdict is reached, so all it says comes before the verdict
/// line. A gate in the job is spared, and one whose job cannot be listed, as when an event holds the name its job would
/// have, is said on a `cannot end` line, on stderr and in the log, where this case reads it before the verdict line. The
/// gate is fake-tool copied as `gate.exe`, since the run's end judges a gate by its image name.
#[test]
fn a_spared_gate_whose_job_cannot_be_listed_is_said_before_the_verdict() {
    let case = Case::new("a_spared_gate_whose_job_cannot_be_listed_is_said_before_the_verdict");
    copy_tool(&case, "gate.exe");
    let gate = shown(&case.folder().join("gate.exe"));
    let (go, release) = (Go(case.folder().join("go")), case.folder().join("release"));
    let (go_text, release_text, pid_text) = (shown(go.path()), shown(&release), shown(&case.folder().join("pid")));
    let command = [FAKE_TOOL, "spawn-pid", &pid_text, &release_text, &gate, "wait", &go_text];
    let running = case.start(&run_words("out.log", &[], &command));
    wait_until("the spared gate's pid in the log", || {
        fs::read_to_string(log_path(&case)).is_ok_and(|text| text.contains("spawned "))
    });
    let pid = said_pid(&log_text(&case), "spawned ");
    let spared = StoppableProcess::open(pid)
        .expect("the spared gate is looked for")
        .expect("it runs: it waits for a go file no one has written");
    let _squatter = NamedEvent::create(&job_name(&case, pid)).expect("the event holding its job's name is created");

    fs::write(&release, "").expect("the release file can be written");
    let outcome = running.finish();
    // The spared gate is let go before any assertion, so a failing case leaves no helper waiting.
    drop(go);
    let ended = Escapee::exit_code_once_ended(&spared);

    let cannot = format!("gate: cannot end the run's job: listing the job of gate {pid} failed");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains(&cannot), "{outcome:?}");
    assert_in_order(&log_text(&case), &[&cannot, "gate: passed in "]);
    assert_eq!(ended, Some(0), "the spared gate was left running, then ended on its go file: {outcome:?}");
}

/// The verdict's scan of the log sees what a leftover wrote there before its command exited: a leftover's `error CS1`
/// line fails a command that exits 0, and the run's end still ends the leftover. The line is written before the command
/// exits, so this shows the scan reads a leftover's output, not the order of the run's end and the scan.
#[test]
fn a_leftover_s_failure_output_fails_a_passing_command() {
    let case = Case::new("a_leftover_s_failure_output_fails_a_passing_command");
    let (go, release) = (Go(case.folder().join("go")), case.folder().join("release"));
    let (go_text, release_text, pid_text) = (shown(go.path()), shown(&release), shown(&case.folder().join("pid")));
    let command = [
        FAKE_TOOL,
        "spawn-pid",
        &pid_text,
        &release_text,
        FAKE_TOOL,
        "out",
        "error CS1",
        "wait",
        &go_text,
    ];
    let running = case.start(&run_words("out.log", &[], &command));
    wait_until("the leftover's pid and its failure line in the log", || {
        fs::read_to_string(log_path(&case)).is_ok_and(|text| text.contains("spawned ") && text.contains("error CS1"))
    });
    let pid = said_pid(&log_text(&case), "spawned ");
    let leftover = StoppableProcess::open(pid)
        .expect("the leftover is looked for")
        .expect("it runs: it waits for a go file no one has written");

    fs::write(&release, "").expect("the release file can be written");
    let outcome = running.finish();
    // The leftover is let go before any assertion, so a failing case leaves no helper waiting.
    drop(go);
    let ended = Escapee::exit_code_once_ended(&leftover);

    assert_eq!(outcome.code, Some(1), "the leftover's failure line fails the run: {outcome:?}");
    assert!(
        outcome.stderr.contains("gate: command exited 0 but its log reports a failure"),
        "{outcome:?}"
    );
    assert_eq!(ended, Some(STOPPED), "the run's end ended the leftover: {outcome:?}");
}

/// A real gate the command starts through `cmd /c` is spared at the run's end with its launcher, the processes above
/// it in the run's job: the launcher is left to end when the nested gate does, with its status, rather than ended
/// with the run's end's own.
#[test]
fn a_nested_gate_s_launcher_is_not_ended_by_the_run_end() {
    let case = Case::new("a_nested_gate_s_launcher_is_not_ended_by_the_run_end");
    let (started, go) = (case.folder().join("started"), Go(case.folder().join("go")));
    let (release, pid_file) = (case.folder().join("release"), case.folder().join("launcher.pid"));
    let texts = [&started, go.path(), &release, &pid_file].map(shown);
    let mut command = vec![FAKE_TOOL, "spawn-pid", &texts[3], &texts[2], "cmd.exe", "/c", GATE];
    command.extend(none_words("inner.log", &[], &[FAKE_TOOL, "mark", &texts[0], "wait", &texts[1]]));
    let running = case.start(&run_words("out.log", &[], &command));
    wait_for_file(&started);
    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("the launcher's pid is written before the nested gate starts")
        .trim()
        .parse()
        .expect("the pid file holds a pid");
    let launcher = StoppableProcess::open(pid)
        .expect("the launcher is looked for")
        .expect("it runs: its nested gate's command waits for a go file no one has written");

    fs::write(&release, "").expect("the release file can be written");
    let outcome = running.finish();
    // The nested gate is let go, and seen to close its log as it ends, before any assertion, so a failing case leaves no
    // helper waiting.
    drop(go);
    let ended = Escapee::exit_code_once_ended(&launcher);
    wait_until_closed(&case.folder().join("inner.log"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("cannot end the run's job"), "{outcome:?}");
    assert_eq!(
        ended,
        Some(0),
        "the launcher was left running, then ended with its nested gate's status: {outcome:?}"
    );
}

#[test]
fn a_failed_run_ends_what_it_left_in_its_job_and_keeps_the_command_s_status() {
    let case = Case::new("a_failed_run_ends_what_it_left_in_its_job_and_keeps_the_command_s_status");

    let (outcome, child) = run_leaving_a_child(&case, "3");

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert_eq!(child, Some(STOPPED), "the gate ended the child at the run's end: {outcome:?}");
}

#[test]
fn a_log_inside_the_state_root_is_refused_before_queueing() {
    let case = Case::new("a_log_inside_the_state_root_is_refused_before_queueing");
    let inside = shown(&case.root().join("x.log"));
    let upper = shown(&case.folder().join("STATE").join("x.log"));

    for (given, shown_log) in [(inside.as_str(), inside.as_str()), (r"STATE\sub\..\x.log", upper.as_str())] {
        let outcome = case.run(&["run", "--slot", "light", "--timeout", "5", "--log", given, "--", FAKE_TOOL, "exit", "0"]);

        assert_eq!(outcome.code, Some(2), "{given}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{given}");
        assert_eq!(
            outcome.stderr,
            format!("gate: the log {shown_log} is inside the gate's state folder {}\n", shown(&case.root())),
            "{given}"
        );
        assert_eq!(case.root_entries(), Vec::<String>::new(), "{given}: nothing was journalled or logged");
    }

    // It runs a command that must pass, so its ceiling sits past the suite's hang guard: a short one could end it on a busy PC.
    let beside = case.run(&[
        "run",
        "--slot",
        "light",
        "--timeout",
        "900",
        "--log",
        "stateful.log",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);

    assert_eq!(
        beside.code,
        Some(0),
        "a name that only starts like the state folder is outside it: {beside:?}"
    );
}

#[test]
fn tail_3_prints_the_last_3_lines_before_the_verdict() {
    let case = Case::new("tail_3_prints_the_last_3_lines_before_the_verdict");

    let outcome = case.run(&run_words("out.log", &["--tail", "3"], &[FAKE_TOOL, "lines", "10", "line", "exit", "0"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{outcome:?}");
    assert_eq!(lines[..3], ["line8", "line9", "line10"], "{outcome:?}");
    assert!(lines[3].starts_with("gate: passed in "), "{outcome:?}");
}

#[test]
fn a_failed_run_prints_only_the_first_40_marker_lines() {
    let case = Case::new("a_failed_run_prints_only_the_first_40_marker_lines");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "lines", "45", "error CS", "exit", "3"]));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    let lines = raw_lines(&case);
    let mut expected: Vec<String> = (1..=40)
        .map(|index| format!("{}:error CS{index}", line_number(&lines, &format!("error CS{index}"))))
        .collect();
    expected.extend((26..=45).map(|number| format!("error CS{number}")));
    assert_eq!(
        outcome.stdout,
        format!("{}\n", expected.join("\n")),
        "the first 40 marker lines, then the default 20-line tail"
    );
}

/// The log's lines as written, stamps and tags included.
fn raw_lines(case: &Case) -> Vec<String> {
    let text = fs::read_to_string(log_path(case)).expect("the log was written");
    text.lines().map(str::to_owned).collect()
}

/// The desktop name `fake-tool desktop-name-to` wrote at `path`, checked to be a hidden desktop's of its own: `gate-` and
/// 32 hex digits, never the `Default` of the screen.
pub(crate) fn hidden_desktop_named(path: &Path) -> String {
    let name = fs::read_to_string(path).expect("the command wrote its desktop's name");
    let random = name.strip_prefix("gate-").unwrap_or_default();
    assert!(
        random.len() == 32 && random.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "the command ran on a hidden desktop of its own, not {name:?}"
    );
    name
}

/// Returns once no desktop `name` is left: a console host of the command may hold it a moment longer than the run.
fn wait_until_desktop_gone(name: &str) {
    wait_until(&format!("the desktop {name} going"), || {
        !gate_win32::desktop_exists(name).expect("the desktop is looked for")
    });
}

#[test]
fn a_local_hidden_run_runs_its_command_on_a_desktop_of_its_own_and_names_it() {
    let case = Case::new("a_local_hidden_run_runs_its_command_on_a_desktop_of_its_own_and_names_it");
    let named = case.folder().join("desktop-name");

    let outcome = case.run(&run_words(
        "out.log",
        &LOCAL_HIDDEN,
        &[FAKE_TOOL, "desktop-name-to", &shown(&named), "out", "ran"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let name = hidden_desktop_named(&named);
    let line = format!("{HIDDEN_LINE}{name}\n");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_in_order(&log_text(&case), &[&line, "ran\n"]);
    let journalled = events(&case);
    let queue = journalled.iter().find(|event| event["event"] == "queue").expect("the run queued");
    assert_eq!(queue["desktop"], "hidden", "{queue}");
    let release = journalled
        .iter()
        .find(|event| event["event"] == "release")
        .expect("the run released its slot");
    assert!(release.get("desktop").is_none(), "the release line repeats no desktop: {release}");
    wait_until_desktop_gone(&name);
}

#[test]
fn a_plain_local_run_names_no_hidden_desktop() {
    let case = Case::new("a_plain_local_run_names_no_hidden_desktop");

    let outcome = case.run(&run_words("out.log", &LOCAL_HIDDEN[..3], &[FAKE_TOOL, "out", "ran"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains(HIDDEN_LINE), "{outcome:?}");
    assert!(!log_text(&case).contains(HIDDEN_LINE), "{outcome:?}");
    let journalled = events(&case);
    let queue = journalled.iter().find(|event| event["event"] == "queue").expect("the run queued");
    assert!(queue.get("desktop").is_none(), "a plain run names no hidden desktop: {queue}");
}

#[test]
fn a_hidden_desktop_that_cannot_be_made_fails_the_run_without_starting_its_command() {
    let case = Case::new("a_hidden_desktop_that_cannot_be_made_fails_the_run_without_starting_its_command");
    let ran = case.folder().join("ran");
    let mut extra = LOCAL_HIDDEN.to_vec();
    extra.push("--test-hidden-desktop-fails");

    let outcome = case.run(&run_words("out.log", &extra, &[FAKE_TOOL, "mark", &shown(&ran)]));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = "gate: the gate failed while running the command: cannot create the hidden desktop: ";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(log_text(&case).contains(line), "the log says it too: {outcome:?}");
    assert!(!outcome.stderr.contains(HIDDEN_LINE), "{outcome:?}");
    assert!(!ran.exists(), "the command never started: {outcome:?}");
    assert!(
        events(&case).iter().any(|event| event["event"] == "release"),
        "the slot is let go: {outcome:?}"
    );
}

/// Nothing in a hidden run's job may outlive its gate, one killed hard included, which ends none of its job itself.
#[test]
fn a_killed_gate_leaves_nothing_of_its_hidden_run() {
    let case = Case::new("a_killed_gate_leaves_nothing_of_its_hidden_run");
    let go = Go(case.folder().join("go"));
    let (pid_file, named) = (case.folder().join("command.pid"), case.folder().join("desktop-name"));
    let texts = [&pid_file, &named, go.path()].map(shown);
    let command = [FAKE_TOOL, "pid-to", &texts[0], "desktop-name-to", &texts[1], "wait", &texts[2]];
    let running = case.start(&run_words("out.log", &LOCAL_HIDDEN, &command));
    running.wait_until("the command naming its desktop", || named.exists());
    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("the command's pid is written before its desktop's name")
        .trim()
        .parse()
        .expect("the pid file holds a pid");
    let process = StoppableProcess::open(pid)
        .expect("the command is looked for")
        .expect("it runs: it waits for a go file no one has written");

    let outcome = running.kill();
    let ended = Escapee::exit_code_once_ended(&process);
    // The command is let go before any assertion, so a failing case leaves no helper waiting.
    drop(go);

    assert!(ended.is_some(), "the command ended with its gate: {outcome:?}");
    wait_until_desktop_gone(&hidden_desktop_named(&named));
    wait_until_closed(&log_path(&case));
}

/// The number, counted from 1 over every line of the log the gate's own included, of the first of `lines` whose text
/// is `text`: the number a marker line is said with.
fn line_number(lines: &[String], text: &str) -> usize {
    let index = lines.iter().position(|line| gate_wire::stamp::unstamped(line).text == text);
    assert!(index.is_some(), "no line {text:?} in the log: {lines:#?}");
    index.expect("checked above") + 1
}

#[test]
fn every_line_of_a_local_runs_log_is_stamped_and_the_first_gate_line_is_the_gates_own() {
    let case = Case::new("every_line_of_a_local_runs_log_is_stamped_and_the_first_gate_line_is_the_gates_own");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "hello", "err", "oops", "exit", "0"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let lines = raw_lines(&case);
    let parts: Vec<_> = lines.iter().map(|line| gate_wire::stamp::unstamped(line)).collect();
    assert!(parts.iter().all(|part| part.stamp.is_some()), "{lines:#?}");
    let first_gate = parts
        .iter()
        .find(|part| part.tag == Some(gate_wire::stamp::Tag::Gat))
        .expect("the log has a gate line");
    let root = regex::Regex::new(r"^gate pid=\d+ ppid=\d+$").expect("the pattern is valid");
    assert!(root.is_match(first_gate.text), "{lines:#?}");
    for line in outcome.stdout.lines() {
        assert!(gate_wire::stamp::unstamped(line).stamp.is_none(), "the console shows no stamp: {line}");
        assert!(!gate_wire::stamp::is_process_line(line), "the console shows no process line: {line}");
    }
}

#[test]
fn each_streams_lines_keep_their_order_and_the_stamps_of_the_non_process_lines_never_decrease() {
    let case = Case::new("each_streams_lines_keep_their_order_and_the_stamps_of_the_non_process_lines_never_decrease");

    let outcome = case.run(&run_words(
        "out.log",
        &[],
        &[FAKE_TOOL, "out", "a", "err", "b", "out", "c", "err", "d", "exit", "0"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let lines = raw_lines(&case);
    let parts: Vec<_> = lines.iter().map(|line| gate_wire::stamp::unstamped(line)).collect();
    // The order across the two pipes is a race between their readers; within one pipe it is the order written.
    let of = |tag: gate_wire::stamp::Tag| -> Vec<&str> { parts.iter().filter(|part| part.tag == Some(tag)).map(|part| part.text).collect() };
    assert_eq!(of(gate_wire::stamp::Tag::Out), ["a", "c"], "{lines:#?}");
    assert_eq!(of(gate_wire::stamp::Tag::Err), ["b", "d"], "{lines:#?}");
    // The process lines carry the kernel's times, so only the others are stamped in the order they are written.
    let stamps: Vec<_> = parts
        .iter()
        .filter(|part| !gate_wire::stamp::is_process_line(part.text))
        .filter_map(|part| part.stamp)
        .collect();
    assert!(stamps.windows(2).all(|pair| pair[0] <= pair[1]), "{lines:#?}");
}

#[test]
fn a_progress_line_and_a_last_line_with_no_end_are_each_a_stamped_line() {
    let case = Case::new("a_progress_line_and_a_last_line_with_no_end_are_each_a_stamped_line");

    // `50%`, a lone CR, then `done` with no line end.
    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "bytes", "3530250d646f6e65"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(log_text(&case).starts_with("50%\ndone\ngate: passed in "), "{}", log_text(&case));
    let lines = raw_lines(&case);
    assert!(
        lines.iter().any(|line| line.ends_with(" out 50%")) && lines.iter().any(|line| line.ends_with(" out done")),
        "{lines:#?}"
    );
}

#[test]
fn a_stamped_build_failed_line_fails_a_run_that_exited_0_and_is_named() {
    let case = Case::new("a_stamped_build_failed_line_fails_a_run_that_exited_0_and_is_named");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "Build FAILED.", "exit", "0"]));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(outcome.stderr.contains("but its log reports a failure"), "{outcome:?}");
    let marker = regex::Regex::new(r"(?m)^\d+:Build FAILED\.$").expect("the pattern is valid");
    assert!(marker.is_match(&outcome.stdout), "the marker line is shown as its text: {outcome:?}");
}

/// The pattern of the log line with a run's CPU total, its process count captured.
const CPU_TOTAL: &str = r"^gate: cpu \d+\.\d s \(user \d+\.\d s, system \d+\.\d s\), (\d+) process(?:es)?$";

#[test]
fn a_log_ends_with_the_run_s_cpu_by_program_and_total_before_its_verdict() {
    let case = Case::new("a_log_ends_with_the_run_s_cpu_by_program_and_total_before_its_verdict");
    let (go, proceed) = (case.folder().join("go"), case.folder().join("proceed"));
    let (go_text, proceed_text) = (shown(&go), shown(&proceed));
    let command = [FAKE_TOOL, "spawn-wait", &go_text, "wait", &proceed_text, "exit", "0"];

    let running = case.start(&run_words("out.log", &[], &command));
    // Both processes are let go only once the gate has seen the child start, so each has an exit line with its CPU.
    running.wait_until("the gate's spawn line of the child", || {
        let child: Option<u32> = log_text(&case)
            .lines()
            .find_map(|line| line.strip_prefix("spawned "))
            .and_then(|pid| pid.parse().ok());
        child.is_some_and(|child| spawn_of(&process_lines(&log_path(&case)), child).is_some())
    });
    fs::write(&go, "").expect("the go file can be written");
    fs::write(&proceed, "").expect("the proceed file can be written");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let lines = raw_lines(&case);
    let texts: Vec<&str> = lines.iter().map(|line| gate_wire::stamp::unstamped(line).text).collect();
    let verdict = texts.iter().position(|text| text.starts_with("gate: passed in "));
    let verdict = verdict.expect("the log has the verdict line");
    let programs = regex::Regex::new(r"^gate: cpu by program: .*\bfake-tool\.exe \d+\.\d s in 2(?:,|$)").expect("the pattern is valid");
    assert!(programs.is_match(texts[verdict - 2]), "the command and its child by name: {texts:#?}");
    let total = regex::Regex::new(CPU_TOTAL).expect("the pattern is valid").captures(texts[verdict - 1]);
    let total = total.expect("the total stands right before the verdict");
    let processes: u32 = total[1].parse().expect("the count is a number");
    assert!(processes >= 2, "the command and its child: {texts:#?}");
    for said in [&outcome.stdout, &outcome.stderr] {
        assert!(!said.contains("gate: cpu"), "the console shows neither line: {outcome:?}");
    }
}

#[test]
fn a_failed_run_s_tail_passes_over_its_cpu_lines() {
    let case = Case::new("a_failed_run_s_tail_passes_over_its_cpu_lines");

    let outcome = case.run(&run_words("out.log", &[], &[FAKE_TOOL, "out", "first", "out", "last", "exit", "1"]));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(
        outcome.stdout.lines().last(),
        Some("last"),
        "the command's last line ends the tail: {outcome:?}"
    );
    let total = regex::Regex::new(CPU_TOTAL).expect("the pattern is valid");
    let lines = raw_lines(&case);
    assert!(
        lines.iter().any(|line| total.is_match(gate_wire::stamp::unstamped(line).text)),
        "the log has the total: {lines:#?}"
    );
}

#[test]
fn a_spawned_child_has_spawn_and_exit_lines_naming_its_parent() {
    let case = Case::new("a_spawned_child_has_spawn_and_exit_lines_naming_its_parent");
    let (go, proceed) = (case.folder().join("go"), case.folder().join("proceed"));
    let (go_text, proceed_text) = (shown(&go), shown(&proceed));
    let command = [FAKE_TOOL, "pid", "spawn-wait", &go_text, "wait", &proceed_text, "exit", "0"];

    let running = case.start(&run_words("out.log", &[], &command));
    let gate = running.id();
    running.wait_until("the gate's spawn line of the child", || {
        // Read without asserting: a `spawned ` line still being written has no pid yet.
        let child: Option<u32> = log_text(&case)
            .lines()
            .find_map(|line| line.strip_prefix("spawned "))
            .and_then(|pid| pid.parse().ok());
        child.is_some_and(|child| spawn_of(&process_lines(&log_path(&case)), child).is_some())
    });
    // The go file ends the child, and the proceed file the command, so each exits on its own.
    fs::write(&go, "").expect("the go file can be written");
    fs::write(&proceed, "").expect("the proceed file can be written");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let text = log_text(&case);
    let (command_pid, child_pid) = (said_pid(&text, "pid "), said_pid(&text, "spawned "));
    let lines = process_lines(&log_path(&case));
    let (command_spawn, child_spawn) = (spawn_of(&lines, command_pid), spawn_of(&lines, child_pid));
    assert!(command_spawn.is_some() && child_spawn.is_some(), "a spawn line of each: {lines:#?}");
    let (command_at, command_parent) = command_spawn.expect("checked above");
    let (child_at, child_parent) = child_spawn.expect("checked above");
    assert_eq!(command_parent, gate.to_string(), "the command's parent is the gate: {lines:#?}");
    assert_eq!(child_parent, command_pid.to_string(), "the child's parent is the command: {lines:#?}");
    for (pid, spawned) in [(command_pid, command_at), (child_pid, child_at)] {
        assert!(
            exit_of(&lines, pid).is_some_and(|exited| exited > spawned),
            "an exit line of {pid} follows its spawn: {lines:#?}"
        );
    }
}
