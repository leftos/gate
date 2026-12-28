//! `gate run` in the subcommand CLI.

use std::ffi::OsString;
use std::path::PathBuf;

use gate_args::{Ceiling, DEFAULT_STALL_SECONDS, DEFAULT_TAIL_LINES, RunRequest, Slot, Spelling, TestSeams, USAGE};

use crate::support::{RUN, os, problems, problems_of, refs, run_of, run_request, unreadable_word, unreadable_word_after, with};

fn run_with(extra: &[&str]) -> RunRequest {
    run_request(&refs(&with(&RUN, extra)))
}

fn problems_with(extra: &[&str]) -> Vec<String> {
    problems(&refs(&with(&RUN, extra)))
}

#[test]
fn run_reads_every_option_and_the_defaults() {
    assert_eq!(
        run_with(&["--", "cmd", "/c", "echo hi"]),
        RunRequest {
            slot: Slot::Heavy,
            timeout: Ceiling::Given(5),
            log: PathBuf::from("out.log"),
            stall: DEFAULT_STALL_SECONDS,
            tail: DEFAULT_TAIL_LINES,
            no_markers: false,
            local: false,
            alone: false,
            builder: None,
            os: None,
            desktop_hidden: false,
            godot: None,
            reason: None,
            bring_tracked: Vec::new(),
            lock: None,
            env: Vec::new(),
            state_dir: None,
            cd: None,
            command: os(&["cmd", "/c", "echo hi"]),
            test_seams: TestSeams::default(),
            print_request: false,
            spelling: Spelling::Cli,
        }
    );
    let request = run_with(&[
        "--stall",
        "30",
        "--tail",
        "7",
        "--no-markers",
        "--local",
        "--reason",
        "why",
        "--state-dir",
        "root",
        "--",
        "cmd",
    ]);
    assert_eq!(
        (
            request.stall,
            request.tail,
            request.no_markers,
            request.local,
            request.state_dir,
            request.reason.as_deref(),
        ),
        (30, 7, true, true, Some(PathBuf::from("root")), Some("why"))
    );
}

#[test]
fn new_cli_refuses_slot_auto_and_timeout_auto() {
    assert_eq!(
        problems(&["run", "--slot", "auto", "--timeout", "5", "--log", "out.log", "--", "cmd"]),
        ["gate: --slot must be heavy, light, critical or none, got 'auto'"]
    );
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout", "auto", "--log", "out.log", "--", "cmd"]),
        ["gate: --timeout auto needs a floor in seconds: auto:<n>"]
    );
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout=AUTO", "--log", "out.log", "--", "cmd"]),
        ["gate: --timeout auto needs a floor in seconds: auto:<n>"],
        "a bare auto in any case"
    );
}

#[test]
fn new_cli_takes_timeout_auto_with_a_floor() {
    for value in ["auto:900", "AUTO:900", "Auto:900"] {
        assert_eq!(
            run_request(&["run", "--slot", "heavy", "--timeout", value, "--log", "out.log", "--", "cmd"]).timeout,
            Ceiling::Auto(900),
            "--timeout {value}"
        );
    }
    assert_eq!(
        run_request(&["run", "--slot", "heavy", "--timeout=auto:900", "--log", "out.log", "--", "cmd"]).timeout,
        Ceiling::Auto(900)
    );
    assert_eq!(
        run_request(&["run", "--slot", "heavy", "--timeout", "900", "--log", "out.log", "--", "cmd"]).timeout,
        Ceiling::Given(900)
    );
}

#[test]
fn new_cli_refuses_a_bad_auto_floor() {
    for value in ["auto:0", "auto:x", "auto:", "auto:-5", "auto: 5", "auto:auto:5"] {
        assert_eq!(
            problems(&["run", "--slot", "heavy", "--timeout", value, "--log", "out.log", "--", "cmd"]),
            [format!("gate: --timeout must be a whole number above 0, got '{value}'")],
            "--timeout {value}"
        );
    }
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout", "auto:2147483648", "--log", "out.log", "--", "cmd"]),
        ["gate: --timeout must be at most 2147483647, got 'auto:2147483648'"]
    );
    assert_eq!(
        problems(&[
            "run",
            "--slot",
            "heavy",
            "--timeout",
            "auto:5",
            "--timeout",
            "auto:6",
            "--log",
            "out.log",
            "--",
            "cmd"
        ]),
        ["gate: --timeout is given twice"]
    );
}

#[test]
fn run_reports_every_missing_input_on_its_own_line() {
    assert_eq!(
        problems(&["run"]),
        [
            "gate: missing --slot heavy|light|critical|none",
            "gate: missing --timeout <seconds>",
            "gate: missing --log <path>",
            "gate: missing the command after --"
        ]
    );
    assert_eq!(
        problems(&["-Local"]),
        [
            "gate: -Local needs -Reason \"<why>\"",
            "gate: missing -Slot heavy|light|critical|none",
            "gate: missing -TimeoutSeconds <seconds>",
            "gate: missing -Log <path>",
            "gate: missing the command after --"
        ]
    );
}

#[test]
fn run_rejects_bad_timeout() {
    for value in ["abc", "0", "-1", "1.5", "+5", " 5"] {
        assert_eq!(
            problems(&["run", "--slot", "heavy", "--timeout", value, "--log", "out.log", "--", "cmd"]),
            [format!("gate: --timeout must be a whole number above 0, got '{value}'")],
            "--timeout {value}"
        );
    }
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout=0", "--log", "out.log", "--", "cmd"]),
        ["gate: --timeout must be a whole number above 0, got '0'"]
    );
    assert_eq!(
        problems_with(&["--stall", "0", "--", "cmd"]),
        ["gate: --stall must be a whole number above 0, got '0'"]
    );
}

#[test]
fn run_caps_whole_numbers_at_i32_max() {
    let request = run_request(&[
        "run",
        "--slot",
        "heavy",
        "--timeout",
        "2147483647",
        "--log",
        "out.log",
        "--stall",
        "2147483647",
        "--tail",
        "2147483647",
        "--",
        "cmd",
    ]);
    assert_eq!(
        (request.timeout, request.stall, request.tail),
        (Ceiling::Given(2_147_483_647), 2_147_483_647, 2_147_483_647)
    );

    for value in ["2147483648", "4294967296", "99999999999999999999"] {
        assert_eq!(
            problems(&["run", "--slot", "heavy", "--timeout", value, "--log", "out.log", "--", "cmd"]),
            [format!("gate: --timeout must be at most 2147483647, got '{value}'")],
            "--timeout {value}"
        );
        assert_eq!(
            problems_with(&["--stall", value, "--tail", value, "--", "cmd"]),
            [
                format!("gate: --stall must be at most 2147483647, got '{value}'"),
                format!("gate: --tail must be at most 2147483647, got '{value}'"),
            ],
            "--stall and --tail {value}"
        );
    }
    assert_eq!(
        problems(&["-Log", "x", "-TimeoutSeconds", "2147483648", "-Slot", "heavy", "--", "cmd"]),
        ["gate: -TimeoutSeconds must be at most 2147483647, got '2147483648'"]
    );
}

#[test]
fn run_rejects_bad_slot() {
    assert_eq!(
        problems(&["run", "--slot", "medium", "--timeout", "5", "--log", "out.log", "--", "cmd"]),
        ["gate: --slot must be heavy, light, critical or none, got 'medium'"]
    );
    for (value, slot) in [
        ("Light", Slot::Light),
        ("CRITICAL", Slot::Critical),
        ("heavy", Slot::Heavy),
        ("none", Slot::None),
        ("None", Slot::None),
    ] {
        let request = run_request(&[
            "run",
            "--slot",
            value,
            "--timeout",
            "5",
            "--log",
            "out.log",
            "--reason",
            "why",
            "--",
            "cmd",
        ]);
        assert_eq!(request.slot, slot, "--slot {value}");
    }
}

#[test]
fn run_rejects_bad_tail() {
    assert_eq!(
        problems_with(&["--tail", "-1", "--", "cmd"]),
        ["gate: --tail must be a whole number 0 or above, got '-1'"]
    );
    assert_eq!(run_with(&["--tail", "0", "--", "cmd"]).tail, 0);
}

#[test]
fn run_flag_missing_value() {
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout", "5", "--log"]),
        ["gate: --log needs a value", "gate: missing the command after --"]
    );
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout", "5", "--log", "--", "cmd"]),
        ["gate: --log needs a value"]
    );
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout", "5", "--log=", "--", "cmd"]),
        ["gate: --log needs a value"]
    );
}

#[test]
fn run_unknown_flag() {
    assert_eq!(problems_with(&["--bogus", "--", "cmd"]), ["gate: unknown option --bogus"]);
    assert_eq!(problems_with(&["-x", "--", "cmd"]), ["gate: unknown option -x"]);
    assert_eq!(
        problems_with(&["--no-markers=true", "--", "cmd"]),
        ["gate: unknown option --no-markers=true"]
    );
    assert_eq!(
        problems_with(&["-Log", "x", "--", "cmd"]),
        ["gate: unknown option -Log", "gate: unexpected argument x"]
    );
}

#[test]
fn run_repeated_option_is_usage_error() {
    assert_eq!(problems_with(&["--slot", "light", "--", "cmd"]), ["gate: --slot is given twice"]);
    assert_eq!(
        problems_with(&["--local", "--local", "--", "cmd"]),
        ["gate: --local is given twice", "gate: --local needs --reason \"<why>\""]
    );
    assert_eq!(problems_with(&["--cd", "a", "--cd=b", "--", "cmd"]), ["gate: --cd is given twice"]);
    assert_eq!(
        problems(&["-Log", "a", "-log", "b", "-TimeoutSeconds", "5", "-Slot", "heavy", "--", "cmd"]),
        ["gate: -log is given twice"]
    );
}

#[test]
fn run_reads_cd_as_given() {
    assert_eq!(
        run_with(&["--cd", r"X:\dev\repo.wt\other", "--", "cmd"]).cd,
        Some(PathBuf::from(r"X:\dev\repo.wt\other"))
    );
    assert_eq!(
        run_with(&["--cd=..\\sibling", "--", "cmd"]).cd,
        Some(PathBuf::from(r"..\sibling")),
        "the inline form"
    );
    assert_eq!(run_with(&["--", "cmd"]).cd, None, "none by default");
}

#[test]
fn run_cd_needs_a_value() {
    assert_eq!(problems_with(&["--cd", "--", "cmd"]), ["gate: --cd needs a value"]);
    assert_eq!(problems_with(&["--cd=", "--", "cmd"]), ["gate: --cd needs a value"]);
}

#[test]
fn the_usage_lists_cd_among_the_run_options() {
    assert!(
        USAGE
            .lines()
            .any(|line| line == "  --cd <folder>        run the command in <folder> and route from it"),
        "the usage lists --cd:\n{USAGE}"
    );
}

#[test]
fn run_collects_every_bring_tracked_glob_in_order() {
    let request = run_with(&[
        "--bring-tracked",
        "bin/**",
        "--bring-tracked=obj/*.dll",
        "--bring-tracked",
        "bin/**",
        "--",
        "cmd",
    ]);
    assert_eq!(request.bring_tracked, ["bin/**", "obj/*.dll", "bin/**"]);
    assert_eq!(run_with(&["--", "cmd"]).bring_tracked, Vec::<String>::new(), "none by default");
}

#[test]
fn run_bring_tracked_needs_a_value_each_time() {
    assert_eq!(problems_with(&["--bring-tracked", "--", "cmd"]), ["gate: --bring-tracked needs a value"]);
    assert_eq!(
        problems_with(&["--bring-tracked", "bin/**", "--bring-tracked=", "--", "cmd"]),
        ["gate: --bring-tracked needs a value"]
    );
}

#[test]
fn a_repeated_bring_tracked_leaves_other_options_given_once() {
    assert_eq!(
        problems_with(&["--bring-tracked", "a", "--bring-tracked", "b", "--timeout", "9", "--", "cmd"]),
        ["gate: --timeout is given twice"]
    );
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect()
}

#[test]
fn run_collects_every_env_pair_in_order() {
    let request = run_with(&[
        "--env",
        "NuGetAudit=false",
        "--env=RUSTFLAGS=-D warnings",
        "--env",
        "EMPTY=",
        "--env",
        "HOLDS=a=b",
        "--",
        "cmd",
    ]);
    assert_eq!(
        request.env,
        pairs(&[("NuGetAudit", "false"), ("RUSTFLAGS", "-D warnings"), ("EMPTY", ""), ("HOLDS", "a=b")]),
        "split at the first '=', an empty value kept"
    );
    assert_eq!(run_with(&["--", "cmd"]).env, Vec::<(String, String)>::new(), "none by default");
    assert_eq!(
        problems_with(&["--env", "A=1", "--env", "B=2", "--timeout", "9", "--", "cmd"]),
        ["gate: --timeout is given twice"],
        "a repeated --env leaves other options given once"
    );
}

#[test]
fn run_env_needs_a_value() {
    assert_eq!(problems_with(&["--env", "--", "cmd"]), ["gate: --env needs a value"]);
    assert_eq!(problems_with(&["--env=", "--", "cmd"]), ["gate: --env needs a value"]);
}

#[test]
fn run_env_refuses_a_name_to_forward_that_is_not_set() {
    assert_eq!(
        problems_with(&["--env", "ZZ_GATE_TEST_FORWARD_UNSET", "--", "cmd"]),
        ["gate: --env word 1 names a variable to forward, and it is not set"]
    );
}

#[test]
fn run_env_refuses_each_name_the_gate_keeps_with_its_own_line() {
    for (word, line) in [
        ("=b", "gate: --env word 1 has a malformed name"),
        ("A B=v", "gate: --env word 1 has a malformed name"),
        ("A\nPATH=v", "gate: --env word 1 has a malformed name"),
        ("\u{17f}ystemRoot=v", "gate: --env word 1 has a malformed name"),
        ("A\u{200b}=v", "gate: --env word 1 has a malformed name"),
        ("A=b\0c", "gate: --env gives A a value holding NUL"),
        ("msbuilduseserver=1", "gate: --env sets msbuilduseserver, which the gate sets itself"),
        (
            "GIT_CONFIG=x",
            "gate: --env sets GIT_CONFIG, which git would read over the gate's own git settings",
        ),
        ("GATE_ANY=1", "gate: --env sets GATE_ANY: GATE_ names are the gate's"),
        ("Path=C:\\bin", "gate: --env sets Path, a machine path the gate keeps for the command"),
    ] {
        assert_eq!(problems_with(&["--env", word, "--", "cmd"]), [line], "{word:?}");
    }
}

/// `GODOT_PATH` is the Godot install a routed run resolves, so a caller's value for it is refused as a machine path.
#[test]
fn run_env_refuses_godot_path_as_a_machine_path() {
    assert_eq!(
        problems_with(&["--env", "GODOT_PATH=x", "--", "cmd"]),
        ["gate: --env sets GODOT_PATH, a machine path the gate keeps for the command"]
    );
}

/// `UE_ROOT` is the Unreal Engine a routed run resolves, so a caller's value for it is refused as a machine path.
#[test]
fn run_env_refuses_ue_root_as_a_machine_path() {
    assert_eq!(
        problems_with(&["--env", "UE_ROOT=C:\\UE_5.8", "--", "cmd"]),
        ["gate: --env sets UE_ROOT, a machine path the gate keeps for the command"]
    );
}

/// `APPDATA` may name a folder of the run's own, given as a value; forwarding the gate's own is a machine path.
#[test]
fn run_env_takes_appdata_with_a_folder_and_refuses_it_forwarded() {
    assert_eq!(run_with(&["--env", r"APPDATA=X:\a", "--", "cmd"]).env, pairs(&[("APPDATA", r"X:\a")]));
    assert_eq!(
        problems_with(&["--env", "APPDATA", "--", "cmd"]),
        ["gate: --env sets APPDATA, a machine path the gate keeps for the command"]
    );
}

/// `UseSharedCompilation` is one of the gate's own settings: it is off for every command the gate starts, local or
/// routed, so a caller's `--env` value for it is refused (GATE-383).
#[test]
fn run_env_refuses_the_shared_compilation_setting_as_the_gate_s_own() {
    assert_eq!(
        problems_with(&["--env", "UseSharedCompilation=true", "--", "cmd"]),
        ["gate: --env sets UseSharedCompilation, which the gate sets itself"]
    );
}

#[test]
fn run_env_accepts_the_names_a_caller_may_give() {
    for (word, pair) in [
        ("ProgramFiles(x86)=C:\\x", ("ProgramFiles(x86)", "C:\\x")),
        ("Logging:LogLevel:Default=Warning", ("Logging:LogLevel:Default", "Warning")),
        ("a.b-c_1=1", ("a.b-c_1", "1")),
        (
            "npm_config_//registry.npmjs.org/:_authToken=x",
            ("npm_config_//registry.npmjs.org/:_authToken", "x"),
        ),
        ("a@b=1", ("a@b", "1")),
    ] {
        assert_eq!(run_with(&["--env", word, "--", "cmd"]).env, pairs(&[pair]), "{word:?}");
    }
}

#[test]
fn run_env_refuses_a_word_that_is_not_unicode_by_its_position() {
    let mut words = os(&RUN);
    words.extend([OsString::from("--env"), unreadable_word(), OsString::from("--"), OsString::from("cmd")]);

    assert_eq!(problems_of(words), ["gate: --env word 1 is not valid Unicode"]);
}

#[test]
#[cfg(windows)]
fn run_env_refuses_an_inline_word_that_is_not_unicode_by_its_position() {
    let mut words = os(&RUN);
    words.extend([unreadable_word_after("--env="), OsString::from("--"), OsString::from("cmd")]);
    assert_eq!(problems_of(words), ["gate: --env word 1 is not valid Unicode"]);

    let mut words = os(&RUN);
    words.extend([
        unreadable_word_after("--env="),
        OsString::from("--env"),
        OsString::from("ZZ_GATE_TEST_FORWARD_UNSET"),
        OsString::from("--"),
        OsString::from("cmd"),
    ]);
    assert_eq!(
        problems_of(words),
        [
            "gate: --env word 1 is not valid Unicode",
            "gate: --env word 2 names a variable to forward, and it is not set",
        ],
        "an inline word counts as an --env word"
    );
}

#[test]
fn run_env_refuses_a_name_given_twice_in_any_ascii_case() {
    assert_eq!(
        problems_with(&["--env", "NuGetAudit=a", "--env", "NUGETAUDIT=b", "--", "cmd"]),
        ["gate: --env names NUGETAUDIT twice"]
    );
}

#[test]
fn run_env_refuses_more_than_its_cap() {
    let names: Vec<String> = (0..=64).map(|index| format!("--env=N{index}=v")).collect();
    let mut extra: Vec<&str> = names.iter().map(String::as_str).collect();
    extra.extend(["--", "cmd"]);
    assert_eq!(problems_with(&extra), ["gate: --env is over its cap of 64 names or 32 KiB"]);
    assert_eq!(run_with(&extra[1..]).env.len(), 64, "64 names are allowed");
    let long = format!("--env=BIG={}", "x".repeat(32 * 1024));
    assert_eq!(
        problems_with(&[&long, "--", "cmd"]),
        ["gate: --env is over its cap of 64 names or 32 KiB"]
    );
}

#[test]
fn run_usage_lists_env() {
    assert!(
        USAGE.lines().any(|line| line
            == "  --env NAME[=value]   set NAME for the command, local or routed; without =value, forward NAME's value from here, the form for secrets; repeatable"),
        "the usage lists --env:\n{USAGE}"
    );
}

#[test]
fn run_accepts_equals_form() {
    let request = run_request(&[
        "run",
        "--slot=heavy",
        "--timeout=5",
        "--log=out.log",
        "--stall=30",
        "--tail=0",
        "--state-dir=root",
        "--",
        "cmd",
    ]);
    assert_eq!(
        request,
        RunRequest {
            stall: 30,
            tail: 0,
            state_dir: Some(PathBuf::from("root")),
            ..run_with(&["--", "cmd"])
        }
    );
    assert_eq!(
        run_request(&["run", "--slot", "heavy", "--timeout", "5", "--log=a=b", "--", "cmd"]).log,
        PathBuf::from("a=b")
    );
}

#[test]
fn run_double_dash_ends_options() {
    assert_eq!(run_with(&["--", "--log", "x"]).command, os(&["--log", "x"]));
    assert_eq!(run_with(&["--", "--", "x"]).command, os(&["--", "x"]));
}

#[test]
fn run_command_words_pass_through_unchanged() {
    assert_eq!(
        run_with(&["--", "dotnet", "-p:Name=Value", "a b", ""]).command,
        os(&["dotnet", "-p:Name=Value", "a b", ""])
    );

    let mut words = os(&refs(&with(&RUN, &["--", "tool"])));
    words.push(unreadable_word());
    assert_eq!(run_of(words).command, vec![OsString::from("tool"), unreadable_word()]);

    let mut words = os(&["run", "--log"]);
    words.push(unreadable_word());
    words.extend(os(&["--slot", "heavy", "--timeout", "5", "--", "cmd"]));
    assert_eq!(problems_of(words), ["gate: cannot read the argument a\u{FFFD}"]);
}

#[test]
fn run_reads_a_reason_in_both_forms() {
    assert_eq!(run_with(&["--reason", "why", "--", "cmd"]).reason.as_deref(), Some("why"));
    assert_eq!(run_with(&["--reason=why", "--", "cmd"]).reason.as_deref(), Some("why"));
    assert_eq!(
        run_with(&["--reason=  why  ", "--", "cmd"]).reason.as_deref(),
        Some("  why  "),
        "the text is kept as given"
    );
    assert_eq!(run_with(&["--", "cmd"]).reason, None, "none by default");
}

#[test]
fn run_needs_a_reason_for_local_and_critical_runs() {
    assert_eq!(
        problems(&["run", "--slot", "heavy", "--timeout", "5", "--log", "out.log", "--local", "--", "cmd"]),
        ["gate: --local needs --reason \"<why>\""]
    );
    assert_eq!(
        problems(&["run", "--slot", "critical", "--timeout", "5", "--log", "out.log", "--", "cmd"]),
        ["gate: --slot critical needs --reason \"<why>\""]
    );
    assert_eq!(
        problems(&["run", "--slot", "critical", "--timeout", "5", "--log", "out.log", "--local", "--", "cmd"]),
        ["gate: --local and --slot critical need --reason \"<why>\""]
    );
}

#[test]
fn run_refuses_a_blank_reason() {
    assert_eq!(problems_with(&["--reason", "   ", "--", "cmd"]), ["gate: --reason must not be empty"]);
    assert_eq!(problems_with(&["--reason=\t", "--", "cmd"]), ["gate: --reason must not be empty"]);
    assert_eq!(
        problems(&[
            "run",
            "--slot",
            "heavy",
            "--timeout",
            "5",
            "--log",
            "out.log",
            "--local",
            "--reason",
            " ",
            "--",
            "cmd",
        ]),
        ["gate: --reason must not be empty"],
        "a blank reason is reported once, not as missing too"
    );
}

#[test]
fn run_reason_needs_a_value() {
    assert_eq!(problems_with(&["--reason", "--", "cmd"]), ["gate: --reason needs a value"]);
    assert_eq!(problems_with(&["--reason=", "--", "cmd"]), ["gate: --reason needs a value"]);
}

#[test]
fn run_reason_is_given_once() {
    assert_eq!(
        problems_with(&["--reason", "a", "--reason", "b", "--", "cmd"]),
        ["gate: --reason is given twice"]
    );
}

#[test]
fn run_records_a_reason_on_a_heavy_and_a_none_run() {
    assert_eq!(run_with(&["--reason", "released", "--", "cmd"]).reason.as_deref(), Some("released"));
    let none = run_request(&[
        "run",
        "--slot",
        "none",
        "--timeout",
        "5",
        "--log",
        "out.log",
        "--reason",
        "a deploy",
        "--",
        "cmd",
    ]);
    assert_eq!(none.reason.as_deref(), Some("a deploy"));
}

#[test]
fn run_takes_a_builder() {
    assert_eq!(run_with(&["--builder", "mac-1", "--", "cmd"]).builder.as_deref(), Some("mac-1"));
    assert_eq!(
        run_with(&["--builder=mac-2", "--", "cmd"]).builder.as_deref(),
        Some("mac-2"),
        "the inline form"
    );
    assert_eq!(run_with(&["--", "cmd"]).builder, None, "none by default");
    assert_eq!(problems_with(&["--builder", "--", "cmd"]), ["gate: --builder needs a value"]);
    assert_eq!(problems_with(&["--builder=", "--", "cmd"]), ["gate: --builder needs a value"]);
    assert!(
        USAGE.lines().any(|line| line.starts_with("  --builder <host> ")),
        "the usage lists --builder:\n{USAGE}"
    );
}

#[test]
fn run_takes_an_os_in_any_ascii_case() {
    assert_eq!(run_with(&["--os", "macos", "--", "cmd"]).os, Some("macos"));
    assert_eq!(
        run_with(&["--os=Windows", "--", "cmd"]).os,
        Some("windows"),
        "the inline form, in any ASCII case"
    );
    assert_eq!(run_with(&["--os", "MACOS", "--", "cmd"]).os, Some("macos"));
    assert_eq!(run_with(&["--", "cmd"]).os, None, "none by default");
    let line = "  --os windows|macos   route this run to a builder of that OS, never another OS and never here";
    let lines: Vec<&str> = USAGE.lines().collect();
    let at = lines.iter().position(|found| *found == line).expect("the usage lists --os");
    assert_eq!(
        lines[at - 1],
        "  --builder <host>     route this run to the builder <host> alone, never another and never here; \
         heavy and light runs, and critical with --alone",
        "directly under --builder"
    );
}

#[test]
fn an_os_value_other_than_windows_or_macos_is_refused() {
    assert_eq!(
        problems_with(&["--os", "linux", "--", "cmd"]),
        ["gate: --os takes windows or macos, got 'linux'"]
    );
    assert_eq!(problems_with(&["--os", "--", "cmd"]), ["gate: --os needs a value"]);
    assert_eq!(problems_with(&["--os=", "--", "cmd"]), ["gate: --os needs a value"]);
    assert_eq!(
        problems_with(&["--os", "macos", "--os", "windows", "--", "cmd"]),
        ["gate: --os is given twice"]
    );
}

#[test]
fn an_os_beside_a_builder_is_refused() {
    assert_eq!(
        problems_with(&["--os", "macos", "--builder", "mac-1", "--", "cmd"]),
        ["gate: --os cannot be given with --builder"]
    );
    assert_eq!(
        problems_with(&["--builder", "mac-1", "--os", "macos", "--", "cmd"]),
        ["gate: --os cannot be given with --builder"],
        "in either order"
    );
}

#[test]
fn an_os_with_local_or_on_no_slot_or_critical_not_alone_is_refused_and_on_light_is_not() {
    assert_eq!(
        problems_with(&["--os", "macos", "--local", "--reason", "trial", "--", "cmd"]),
        ["gate: --os macos cannot route this run: --local keeps it here"]
    );
    assert_eq!(
        problems_with(&["--lock", "a", "--os", "macos", "--local", "--reason", "trial", "--", "cmd"]),
        [
            "gate: --os macos cannot route this run: --local keeps it here",
            "gate: --lock cannot go with --local: a --lock run runs only on a builder",
        ],
        "the --os refusal comes first"
    );
    let on = |slot: &str| {
        os(&[
            "run",
            "--slot",
            slot,
            "--timeout",
            "5",
            "--log",
            "out.log",
            "--os",
            "Windows",
            "--reason",
            "r",
            "--",
            "cmd",
        ])
    };
    assert_eq!(
        problems_of(on("none")),
        ["gate: --os windows cannot route this run: only a heavy or light run routes, and this one is --slot none"]
    );
    assert_eq!(problems_of(on("critical")), [CRITICAL_NEEDS_ALONE]);
    assert_eq!(run_of(on("light")).os, Some("windows"), "a light run may name an OS");
}

#[test]
fn run_takes_desktop_hidden() {
    assert!(run_with(&["--desktop", "hidden", "--", "cmd"]).desktop_hidden);
    assert!(
        run_with(&["--desktop=Hidden", "--", "cmd"]).desktop_hidden,
        "the inline form, in any ASCII case"
    );
    assert!(!run_with(&["--", "cmd"]).desktop_hidden, "off by default");
    assert!(
        USAGE.lines().any(|line| line.starts_with("  --desktop hidden ")),
        "the usage lists --desktop hidden:\n{USAGE}"
    );
}

#[test]
fn a_desktop_value_other_than_hidden_is_refused() {
    assert_eq!(
        problems_with(&["--desktop", "visible", "--", "cmd"]),
        ["gate: --desktop takes hidden, got 'visible'"]
    );
    assert_eq!(problems_with(&["--desktop", "--", "cmd"]), ["gate: --desktop needs a value"]);
    assert_eq!(
        problems_with(&["--desktop", "hidden", "--desktop", "hidden", "--", "cmd"]),
        ["gate: --desktop is given twice"]
    );
}

#[test]
fn a_local_desktop_hidden_run_is_taken_on_every_slot() {
    let on = |slot: &str, extra: &[&str]| {
        let mut words = vec!["run", "--slot", slot, "--timeout", "5", "--log", "out.log"];
        words.extend(["--desktop", "hidden", "--local", "--reason", "trial"]);
        words.extend(extra);
        words.extend(["--", "cmd"]);
        let request = run_request(&words);
        (request.local, request.desktop_hidden, request.alone)
    };
    for slot in ["heavy", "light", "critical", "none"] {
        assert_eq!(on(slot, &[]), (true, true, false), "--slot {slot}");
    }
    assert_eq!(on("critical", &["--alone"]), (true, true, true), "--alone");
}

#[test]
fn a_local_desktop_hidden_run_given_a_builder_is_refused_for_the_builder_alone() {
    assert_eq!(
        problems_with(&["--desktop", "hidden", "--local", "--reason", "trial", "--builder", "win-2", "--", "cmd"]),
        ["gate: --builder win-2 cannot route this run: --local keeps it here"]
    );
}

#[test]
fn a_desktop_hidden_run_is_taken_on_every_slot() {
    assert!(
        run_with(&["--desktop", "hidden", "--local", "--reason", "trial", "--", "cmd"]).desktop_hidden,
        "--local runs it here"
    );
    for slot in ["heavy", "light", "critical", "none"] {
        let request = run_request(&[
            "run",
            "--slot",
            slot,
            "--timeout",
            "5",
            "--log",
            "out.log",
            "--desktop",
            "hidden",
            "--reason",
            "r",
            "--",
            "cmd",
        ]);
        assert!(request.desktop_hidden, "--slot {slot}");
    }
    assert!(
        run_with(&["--desktop", "hidden", "--builder", "win-1", "--", "cmd"]).desktop_hidden,
        "a pinned run may run hidden"
    );
}

#[test]
fn a_builder_given_twice_is_refused() {
    assert_eq!(
        problems_with(&["--builder", "mac-1", "--builder", "mac-2", "--", "cmd"]),
        ["gate: --builder is given twice"]
    );
}

#[test]
fn a_builder_with_local_is_refused() {
    assert_eq!(
        problems_with(&["--builder", "mac-1", "--local", "--reason", "trial", "--", "cmd"]),
        ["gate: --builder mac-1 cannot route this run: --local keeps it here"]
    );
}

#[test]
fn a_builder_refusal_shows_its_host_escaped() {
    assert_eq!(
        problems_with(&["--builder", "mac \"1\"\tx", "--local", "--reason", "trial", "--", "cmd"]),
        [r#"gate: --builder mac "1"\tx cannot route this run: --local keeps it here"#],
        "a space and a quote shown as given, a control character escaped as the router's line escapes it"
    );
}

#[test]
fn a_builder_on_no_slot_or_critical_not_alone_is_refused_and_on_light_is_not() {
    let on = |slot: &str| {
        problems(&[
            "run",
            "--slot",
            slot,
            "--timeout",
            "5",
            "--log",
            "out.log",
            "--builder",
            "mac-1",
            "--reason",
            "r",
            "--",
            "cmd",
        ])
    };
    assert_eq!(
        on("none"),
        ["gate: --builder mac-1 cannot route this run: only a heavy or light run routes, and this one is --slot none"]
    );
    assert_eq!(on("critical"), [CRITICAL_NEEDS_ALONE]);
    assert_eq!(
        run_with(&["--builder", "mac-1", "--", "cmd"]).slot,
        Slot::Heavy,
        "a heavy run may be pinned"
    );
    let light = run_request(&[
        "run",
        "--slot",
        "light",
        "--timeout",
        "5",
        "--log",
        "out.log",
        "--builder",
        "mac-1",
        "--",
        "cmd",
    ]);
    assert_eq!(
        (light.slot, light.builder.as_deref()),
        (Slot::Light, Some("mac-1")),
        "a light run may be pinned"
    );
}

/// The line of a critical run given a builder or an OS that does not hold it alone.
const CRITICAL_NEEDS_ALONE: &str = "gate: --slot critical on a builder needs --alone";
/// The line of a critical run given a builder or an OS whose ceiling is past the most it may hold one.
const CRITICAL_TOO_LONG: &str = "gate: a critical run holds a builder for at most 600 s; give --timeout 600 or less";

/// The words of a critical run under `timeout` with `extra` before its command.
fn critical_on<'a>(timeout: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut words = vec!["run", "--slot", "critical", "--timeout", timeout, "--log", "out.log", "--reason", "r"];
    words.extend(extra);
    words.extend(["--", "cmd"]);
    words
}

#[test]
fn a_critical_alone_run_takes_a_builder_or_an_os_and_holds_it() {
    for option in [["--builder", "mac-1"], ["--os", "macos"]] {
        let request = run_request(&critical_on("600", &["--alone", option[0], option[1]]));
        assert_eq!((request.slot, request.alone), (Slot::Critical, true), "{option:?}");
        assert!(request.holds_builder(), "{option:?}");
    }
    assert!(
        !run_request(&critical_on("3600", &["--alone"])).holds_builder(),
        "with neither it holds this PC, for as long as it asks"
    );
    assert!(!run_with(&["--builder", "mac-1", "--", "cmd"]).holds_builder(), "a heavy run holds none");
    assert_eq!(
        problems(&critical_on("60", &["--alone", "--builder", "mac-1", "--os", "macos"])),
        ["gate: --os cannot be given with --builder"]
    );
}

#[test]
fn a_critical_run_on_a_builder_asks_for_at_most_600_s() {
    for option in [["--builder", "mac-1"], ["--os", "macos"]] {
        for timeout in ["601", "auto:601"] {
            assert_eq!(
                problems(&critical_on(timeout, &["--alone", option[0], option[1]])),
                [CRITICAL_TOO_LONG],
                "{timeout} {option:?}"
            );
        }
        assert!(run_request(&critical_on("auto:600", &["--alone", option[0], option[1]])).holds_builder());
    }
    assert_eq!(
        problems(&critical_on("601", &["--builder", "mac-1"])),
        [CRITICAL_NEEDS_ALONE, CRITICAL_TOO_LONG]
    );
}

#[test]
fn a_critical_run_on_a_builder_is_still_refused_local_lock_and_godot() {
    let pinned = |extra: &[&str]| {
        let mut words = vec!["--alone", "--builder", "mac-1"];
        words.extend(extra);
        problems(&critical_on("60", &words))
    };
    assert_eq!(
        pinned(&["--local"]),
        ["gate: --builder mac-1 cannot route this run: --local keeps it here"]
    );
    let lock = pinned(&["--lock", "a"]);
    assert_eq!(lock.len(), 1, "{lock:?}");
    assert!(lock[0].starts_with("gate: --lock cannot go with --slot critical"), "{lock:?}");
    let godot = pinned(&["--godot", "4.5.1"]);
    assert_eq!(godot.len(), 1, "{godot:?}");
    assert!(godot[0].starts_with("gate: --godot"), "{godot:?}");
}

#[test]
fn run_usage_says_a_critical_run_may_hold_a_builder() {
    for line in [
        "  --builder <host>     route this run to the builder <host> alone, never another and never here; \
         heavy and light runs, and critical with --alone",
        "  --alone              with --slot critical: hold the machine alone, every light slot included; \
         with --builder or --os, that builder, at most 600 s",
    ] {
        assert!(USAGE.lines().any(|said| said == line), "{line}\n{USAGE}");
    }
}

#[test]
fn run_usage_lists_reason() {
    assert!(
        USAGE
            .lines()
            .any(|line| line
                == "  --reason \"<why>\"     why this run is local, critical or alone; required with --local, --slot critical and --alone"),
        "the usage lists --reason:\n{USAGE}"
    );
}

/// The `--lock` refusal of a name outside the lock name rule, naming the value as given.
fn bad_lock_line(value: &str) -> String {
    format!(
        "gate: --lock takes a name of lower-case letters, digits and hyphens that starts with a letter or digit, at most 63 characters, not '{value}'"
    )
}

#[test]
fn a_lock_name_outside_the_rule_is_a_usage_error() {
    let too_long = "a".repeat(64);
    for value in [
        "",
        "-x",
        "Mac",
        "mac_signing",
        "mac.signing",
        "../x",
        "a/b",
        "mac signing",
        "ä",
        too_long.as_str(),
    ] {
        let given = format!("--lock={value}");
        assert_eq!(problems_with(&[&given, "--", "cmd"]), [bad_lock_line(value)], "{value:?}");
    }
    assert_eq!(problems_with(&["--lock", "Mac", "--", "cmd"]), [bad_lock_line("Mac")], "the spaced form");
    assert_eq!(
        problems_with(&["--lock", "-x", "--", "cmd"]),
        [bad_lock_line("-x")],
        "a value starting with a hyphen"
    );
}

#[test]
fn a_lock_name_inside_the_rule_parses() {
    let longest = "a".repeat(63);
    for value in ["mac-signing", "a", "0", "x9-y", longest.as_str()] {
        assert_eq!(run_with(&["--lock", value, "--", "cmd"]).lock.as_deref(), Some(value), "{value:?}");
    }
    assert_eq!(
        run_with(&["--lock=mac-signing", "--", "cmd"]).lock.as_deref(),
        Some("mac-signing"),
        "the inline form"
    );
    assert_eq!(run_with(&["--", "cmd"]).lock, None, "no lock by default");
    assert!(
        USAGE.lines().any(|line| line
            == "  --lock <name>        hold the builder-wide lock <name> while the command runs on its builder; a --lock run never runs here"),
        "the usage lists --lock:\n{USAGE}"
    );
}

#[test]
fn a_second_lock_is_a_usage_error() {
    assert_eq!(
        problems_with(&["--lock", "mac-signing", "--lock", "other", "--", "cmd"]),
        ["gate: --lock is given once"]
    );
    assert_eq!(
        problems_with(&["--lock", "mac-signing", "--lock", "mac-signing", "--", "cmd"]),
        ["gate: --lock is given once"],
        "the same name twice too"
    );
}

#[test]
fn lock_cannot_go_with_local_or_a_critical_or_none_slot() {
    assert_eq!(
        problems_with(&["--lock", "mac-signing", "--local", "--reason", "trial", "--", "cmd"]),
        ["gate: --lock cannot go with --local: a --lock run runs only on a builder"]
    );
    for slot in ["critical", "none"] {
        let problems = problems(&[
            "run",
            "--slot",
            slot,
            "--timeout",
            "5",
            "--log",
            "out.log",
            "--lock",
            "mac-signing",
            "--reason",
            "r",
            "--",
            "cmd",
        ]);
        assert_eq!(
            problems,
            [format!("gate: --lock cannot go with --slot {slot}: a --lock run runs only on a builder")],
            "{slot}"
        );
    }
    let light = run_request(&[
        "run",
        "--slot",
        "light",
        "--timeout",
        "5",
        "--log",
        "out.log",
        "--lock",
        "mac-signing",
        "--",
        "cmd",
    ]);
    assert_eq!(light.lock.as_deref(), Some("mac-signing"), "a light run may hold a lock");
}

#[test]
fn run_takes_a_godot_option() {
    assert_eq!(run_with(&["--godot", "4.8.0", "--", "cmd"]).godot.as_deref(), Some("4.8.0"));
    assert_eq!(
        run_with(&["--godot=4.8.0", "--", "cmd"]).godot.as_deref(),
        Some("4.8.0"),
        "the inline form"
    );
    assert_eq!(run_with(&["--", "cmd"]).godot, None, "none by default");
    assert!(
        USAGE.lines().any(|line| line
            == "  --godot <x.y.z>      run on a builder with its Godot <x.y.z> in place of the repo's pins; a --godot run never runs here"),
        "the usage lists --godot:\n{USAGE}"
    );
}

#[test]
fn a_godot_option_that_is_no_exact_version_is_refused() {
    for value in ["4.8", "4.8.0.1", "v4.8.0", "04.8.0", "4.8.00", "4.8.x", "4..0", "4.8.12345678901"] {
        let line = format!("gate: --godot takes a version like 4.8.0, not '{value}'");
        assert_eq!(problems_with(&["--godot", value, "--", "cmd"]), [line.as_str()], "{value:?}");
        let given = format!("--godot={value}");
        assert_eq!(problems_with(&[&given, "--", "cmd"]), [line.as_str()], "{value:?}, the inline form");
    }
    assert_eq!(problems_with(&["--godot=", "--", "cmd"]), ["gate: --godot needs a value"]);
    assert_eq!(problems_with(&["--godot", "", "--", "cmd"]), ["gate: --godot needs a value"]);
}

#[test]
fn a_godot_option_given_twice_is_refused() {
    assert_eq!(
        problems_with(&["--godot", "4.7.2", "--godot", "4.8.0", "--", "cmd"]),
        ["gate: --godot is given twice"]
    );
}

#[test]
fn a_godot_option_cannot_go_with_local_or_a_critical_or_none_slot() {
    assert_eq!(
        problems_with(&["--godot", "4.8.0", "--local", "--reason", "trial", "--", "cmd"]),
        ["gate: --godot cannot go with --local: a --godot run runs only on a builder"]
    );
    let on = |slot: &str, extra: &[&str]| {
        let mut words = vec!["run", "--slot", slot, "--timeout", "5", "--log", "out.log", "--godot", "4.8.0"];
        words.extend(extra);
        words.extend(["--", "cmd"]);
        words.into_iter().map(str::to_owned).collect::<Vec<String>>()
    };
    for slot in ["critical", "none"] {
        assert_eq!(
            problems(&refs(&on(slot, &["--reason", "r"]))),
            [format!(
                "gate: --godot cannot go with --slot {slot}: a --godot run runs only on a builder"
            )],
            "{slot}"
        );
    }
    assert_eq!(
        run_request(&refs(&on("light", &[]))).godot.as_deref(),
        Some("4.8.0"),
        "a light run may name its Godot"
    );
}

#[test]
fn a_lock_and_a_godot_option_are_both_refused_the_lock_first() {
    assert_eq!(
        problems_with(&["--godot", "4.8.0", "--lock", "mac-signing", "--local", "--reason", "trial", "--", "cmd"]),
        [
            "gate: --lock cannot go with --local: a --lock run runs only on a builder",
            "gate: --godot cannot go with --local: a --godot run runs only on a builder",
        ]
    );
}
