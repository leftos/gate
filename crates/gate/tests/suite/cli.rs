//! The first word, the usage and a valid run.

use std::fs;

use crate::install::checked_in;
use crate::store_files::STORE_FOLDER;
use crate::support::{Case, FAKE_TOOL, Outcome, USAGE, assert_in_order, shown};

#[test]
fn version_exits_0() {
    let outcome = Case::new("version_exits_0").run(&["--version"]);

    assert_eq!(outcome.code, Some(0));
    assert!(outcome.stdout.starts_with("gate "), "{outcome:?}");
    assert_eq!(outcome.stderr, "");
}

#[test]
fn version_names_the_package_version_and_the_build() {
    let outcome = Case::new("version_names_the_package_version_and_the_build").run(&["--version"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    // A test build carries no `GATE_BUILD_ID`, so this is the package version and the `+dev` build, and it has the
    // `test-seams` feature, so it ends `+seams`: never a literal id.
    assert!(
        outcome.stdout.starts_with(&format!("gate {}+", env!("CARGO_PKG_VERSION"))),
        "the version is the package version and the build: {outcome:?}"
    );
}

/// The suite's gate is built with the `test-seams` feature, which it says in its version, so it can never pass the exact
/// version match a clean build's push, routing or preflight compares against.
#[test]
fn version_names_the_test_seams_the_suite_is_built_with() {
    let outcome = Case::new("version_names_the_test_seams_the_suite_is_built_with").run(&["--version"]);

    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.ends_with("+seams\n"),
        "the suite's build says it has the seams: {outcome:?}"
    );
}

#[test]
fn help_and_help_subcommand_print_usage_on_stdout_exit_0() {
    let case = Case::new("help_and_help_subcommand");
    for words in [&["--help"][..], &["help"][..], &["-h"][..], &["run", "--help"][..], &["run", "-h"][..]] {
        let outcome = case.run(words);

        assert_eq!(outcome.code, Some(0), "{words:?}");
        assert_eq!(outcome.stdout, USAGE, "{words:?}");
        assert_eq!(outcome.stderr, "", "{words:?}");
    }
}

#[test]
fn help_agents_prints_the_caller_guide_and_exits_0() {
    let guide = fs::read_to_string(checked_in("../docs/agents.md")).expect("the checked-in caller guide can be read");

    let outcome = Case::new("help_agents_prints_the_caller_guide").run(&["help", "agents"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(outcome.stdout, guide);
}

#[test]
fn no_arguments_print_usage_and_exit_2() {
    let outcome = Case::new("no_arguments").run(&[]);

    assert_eq!(outcome.code, Some(2));
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, USAGE);
}

#[test]
fn unknown_subcommand_exits_2_with_usage() {
    let outcome = Case::new("unknown_subcommand").run(&["build"]);

    assert_eq!(outcome.code, Some(2));
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, format!("gate: unknown subcommand build\n{USAGE}"));
}

#[test]
fn remote_cutover_is_an_unknown_subcommand() {
    let outcome = Case::new("remote_cutover_unknown").run(&["remote-cutover"]);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, format!("gate: unknown subcommand remote-cutover\n{USAGE}"));
}

#[test]
fn run_reports_missing_inputs_then_usage_exit_2() {
    let case = Case::new("run_reports_missing_inputs");
    let outcome = case.run(&["run"]);

    assert_eq!(outcome.code, Some(2));
    assert_eq!(outcome.stdout, "");
    assert_in_order(
        &outcome.stderr,
        &[
            "gate: missing --slot heavy|light|critical|none\n",
            "gate: missing --timeout <seconds>\n",
            "gate: missing --log <path>\n",
            "gate: missing the command after --\n",
            "usage: gate run",
        ],
    );
    assert_eq!(outcome.stderr.lines().filter(|line| line.starts_with("gate: ")).count(), 4);
    assert!(outcome.stderr.ends_with(USAGE), "the usage comes last");
    assert_eq!(case.root_entries(), Vec::<String>::new(), "a refused run writes nothing");
    assert_eq!(case.folder_entries(), Vec::<String>::new(), "a refused run writes nothing");
}

/// Asserts that `outcome` refused the run with `line` and the usage, and wrote nothing.
fn assert_reason_refused(case: &Case, outcome: &Outcome, line: &str) {
    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{line}\n{USAGE}"), "{outcome:?}");
    assert_eq!(case.root_entries(), Vec::<String>::new(), "a refused run writes nothing");
    assert!(!case.root().join("waiting").exists(), "no ticket was queued");
    assert!(!case.root().join("slots").exists(), "no claim was written");
    assert_eq!(case.folder_entries(), Vec::<String>::new(), "no log was written");
}

#[test]
fn a_local_run_without_a_reason_is_a_usage_error() {
    let cli = Case::new("a_local_run_without_a_reason_is_a_usage_error");
    let outcome = cli.run(&[
        "run",
        "--slot",
        "heavy",
        "--timeout",
        "600",
        "--log",
        "out.log",
        "--local",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);
    assert_reason_refused(&cli, &outcome, "gate: --local needs --reason \"<why>\"");

    let compat = Case::new("a_local_run_without_a_reason_is_a_usage_error_compat");
    let outcome = compat.run(&[
        "-Log",
        "out.log",
        "-TimeoutSeconds",
        "600",
        "-Slot",
        "heavy",
        "-Local",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);
    assert_reason_refused(&compat, &outcome, "gate: -Local needs -Reason \"<why>\"");
}

#[test]
fn a_critical_run_without_a_reason_is_a_usage_error() {
    let case = Case::new("a_critical_run_without_a_reason_is_a_usage_error");
    let outcome = case.run(&[
        "run",
        "--slot",
        "critical",
        "--timeout",
        "600",
        "--log",
        "out.log",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);

    assert_reason_refused(&case, &outcome, "gate: --slot critical needs --reason \"<why>\"");
}

#[test]
fn an_alone_run_without_a_reason_is_a_usage_error() {
    let case = Case::new("an_alone_run_without_a_reason_is_a_usage_error");
    let outcome = case.run(&[
        "run",
        "--slot",
        "critical",
        "--alone",
        "--timeout",
        "600",
        "--log",
        "out.log",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);

    assert_reason_refused(&case, &outcome, "gate: --slot critical needs --reason \"<why>\"");
}

#[test]
fn a_blank_reason_is_a_usage_error() {
    let case = Case::new("a_blank_reason_is_a_usage_error");
    let outcome = case.run(&[
        "run",
        "--slot",
        "heavy",
        "--timeout",
        "600",
        "--log",
        "out.log",
        "--reason",
        "  ",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);

    assert_reason_refused(&case, &outcome, "gate: --reason must not be empty");
}

#[test]
fn an_env_name_given_twice_in_any_case_is_refused() {
    let case = Case::new("an_env_name_given_twice_in_any_case_is_refused");
    let env = ["--env", "ZZ_A_X=a", "--env", "zz_a_x=b"];
    let mut run = vec!["run", "--slot", "heavy", "--timeout", "600", "--log", "out.log"];
    run.extend(env);
    let mut printed = run.clone();
    printed.push("--test-print-request");
    for words in [run, printed] {
        let mut words = words;
        words.extend(["--", FAKE_TOOL, "exit", "0"]);

        let outcome = case.run(&words);

        assert_eq!(outcome.code, Some(2), "{outcome:?}");
        assert_eq!(outcome.stdout, "", "{outcome:?}");
        assert!(
            outcome.stderr.starts_with("gate: --env names zz_a_x twice\nusage: gate run"),
            "the later spelling: {outcome:?}"
        );
        assert!(outcome.stderr.ends_with(USAGE), "the usage comes last");
        assert_eq!(case.folder_entries(), Vec::<String>::new(), "a refused run writes nothing");
    }
}

#[test]
fn an_env_name_outside_ascii_is_refused() {
    let case = Case::new("an_env_name_outside_ascii_is_refused");
    let mut words = vec![
        "run",
        "--slot",
        "heavy",
        "--timeout",
        "600",
        "--log",
        "out.log",
        "--env",
        "ZZ_\u{c4}_X=a",
        "--",
    ];
    words.extend([FAKE_TOOL, "exit", "0"]);

    let outcome = case.run(&words);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert!(
        outcome.stderr.starts_with("gate: --env word 1 has a malformed name\nusage: gate run"),
        "{outcome:?}"
    );
    assert!(outcome.stderr.ends_with(USAGE), "the usage comes last");
    assert_eq!(case.folder_entries(), Vec::<String>::new(), "a refused run writes nothing");
}

#[test]
fn valid_run_runs_its_command_and_exits_with_its_status() {
    let case = Case::new("valid_run_runs_its_command");
    let outcome = case.run(&[
        "run",
        "--slot",
        "heavy",
        "--timeout",
        "600",
        "--log",
        "out.log",
        "--",
        FAKE_TOOL,
        "exit",
        "0",
    ]);

    let log = shown(&case.folder().join("out.log"));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(outcome.stdout.starts_with("gate: passed in "), "{outcome:?}");
    let passed = format!(
        r"\Agate: passed in \d+ s \(load-adjusted \d+ s, ceiling 600 s\)\. Full output: {}\n\z",
        regex::escape(&log)
    );
    assert!(
        regex::Regex::new(&passed).expect("the pattern is valid").is_match(&outcome.stdout),
        "{outcome:?}"
    );
    assert!(case.folder().join("out.log").is_file(), "the log is in the working folder");
    let entries = case.root_entries();
    assert!(entries.iter().any(|entry| entry == "events.jsonl"), "events.jsonl in {entries:?}");
    assert!(entries.iter().any(|entry| entry == STORE_FOLDER), "{STORE_FOLDER} in {entries:?}");
}
