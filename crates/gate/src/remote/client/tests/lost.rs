//! A lost connection, boot times, the push's size, the stop call and a pair's pushes.

use super::*;

#[test]
fn the_boot_time_is_the_preflight_s_last_boot_line() {
    let preflight = lines(&["gate: remote version 0.1.0", "gate: remote boot 2026-10-10T08:00:00.0000000Z"]);
    assert_eq!(boot_time(&preflight), Some("2026-10-10T08:00:00.0000000Z"));
    assert_eq!(boot_time(&lines(&["gate: remote version 0.1.0"])), None, "no boot line");
    assert_eq!(
        boot_time(&lines(&["gate: remote could not read the boot time: access denied"])),
        None,
        "the box could not read it"
    );
    assert_eq!(boot_time(&lines(&["gate: remote boot "])), None, "a boot line with no time");
    assert_eq!(boot_time(&lines(&["gate: remote boot  \t"])), None, "a boot line with only spaces");
    assert_eq!(
        boot_time(&lines(&["gate: remote boot last tuesday"])),
        Some("last tuesday"),
        "a time that is no timestamp is kept, to be compared as text"
    );
}

#[test]
fn only_a_boot_more_than_30_s_later_is_a_restart() {
    let first = Some(BOOTED);
    let later = "2026-10-10T08:00:31.0000000Z";
    assert_eq!(after_loss(first, Some(later)), Loss::Restarted(later), "31 s later is another boot");
    assert_eq!(after_loss(first, Some(BOOTED)), Loss::Lost, "the same time");
    assert_eq!(
        after_loss(first, Some("2026-10-10T08:00:30.0000000Z")),
        Loss::Lost,
        "exactly 30 s later is the same boot"
    );
    assert_eq!(
        after_loss(first, Some("2026-10-10T07:59:00.0000000Z")),
        Loss::Lost,
        "a minute earlier is a clock stepped back, not a restart"
    );
}

#[test]
fn a_boot_time_that_is_no_timestamp_or_none_is_no_answer() {
    assert_eq!(after_loss(Some(BOOTED), None), Loss::Unreachable, "no boot time now");
    assert_eq!(
        after_loss(Some("last tuesday"), Some("last tuesday")),
        Loss::Unreachable,
        "neither a timestamp"
    );
    assert_eq!(
        after_loss(Some(BOOTED), Some("2026-10-10T09:00:00.0000000")),
        Loss::Unreachable,
        "now is no timestamp"
    );
    assert_eq!(
        after_loss(Some("last tuesday"), Some(BOOTED)),
        Loss::Unreachable,
        "before is no timestamp"
    );
}

#[test]
fn with_no_boot_time_at_the_preflight_only_the_connection_was_lost() {
    assert_eq!(after_loss(None, None), Loss::Lost);
    assert_eq!(after_loss(None, Some(BOOTED)), Loss::Lost);
}

#[test]
fn a_ctrl_c_by_the_end_of_a_lost_connection_s_stop_is_an_interrupt() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.connection_lost(&location(), None, 0..0);

    assert!(matches!(ended, End::Interrupted), "{ended:?}");
    assert!(stopped(&attempt), "the stop is made first: {:?}", attempt.lines);
    assert!(
        attempt.lines.iter().any(|line| line == "gate: lost the connection to builder"),
        "{:?}",
        attempt.lines
    );
}

#[test]
fn a_ctrl_c_by_the_end_of_a_lost_connection_s_stop_makes_no_boot_call() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.connection_lost(&location(), Some(BOOTED), 0..0);

    assert!(matches!(ended, End::Interrupted), "an interrupt, not a fallback: {ended:?}");
    assert!(stopped(&attempt), "the stop is made first: {:?}", attempt.lines);
    assert!(
        !attempt.lines.iter().any(|line| line.contains("for its boot time")),
        "no boot call: {:?}",
        attempt.lines
    );
    assert_eq!(attempt.lines.last().map(String::as_str), Some("gate: lost the connection to builder"));
}

#[test]
fn a_lost_connection_says_the_run_may_have_run_there_only_after_the_start_marker() {
    let log = unwritten_log();
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    for started in [false, true] {
        let mut attempt = attempt(&call, &transport);
        attempt.marker_seen = started;

        let ended = attempt.connection_lost(&location(), Some(BOOTED), 0..0);

        assert!(matches!(ended, End::Refused(FallbackReason::Unreachable)), "{ended:?}");
        assert_eq!(attempt.lost_mid_run, started, "lost after the start marker: {started}");
    }
}

#[test]
fn a_fallback_after_a_lost_connection_leaves_the_run_call_s_lines_out() {
    let log = unwritten_log();
    // No Ctrl+C: one by the end of the stop would end the run there, with no fallback.
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.lines = lines(&[
        "gate: pushed snapshot 0123abcd in 0.1 s (up to date)",
        "error CS1002: ; expected",
        "the command's line",
    ]);

    let ended = attempt.connection_lost(&location(), Some(BOOTED), 1..3);

    assert!(matches!(ended, End::Refused(FallbackReason::Unreachable)), "{ended:?}");
    assert_eq!(
        attempt.lines.first().map(String::as_str),
        Some("gate: pushed snapshot 0123abcd in 0.1 s (up to date)")
    );
    assert!(
        !attempt.lines.iter().any(|line| line.contains("CS1002") || line == "the command's line"),
        "{:?}",
        attempt.lines
    );
    assert_eq!(
        attempt.lines.last().map(String::as_str),
        Some("gate: builder unreachable after the connection was lost; the run did not finish there")
    );
}

#[test]
fn a_heartbeat_is_its_prefix_and_digits_only() {
    assert!(is_heartbeat("gate-remote-heartbeat: 1250"));
    assert!(!is_heartbeat("gate-remote-heartbeat: "), "no digits");
    assert!(!is_heartbeat("gate-remote-heartbeat: 12x"), "not only digits");
    assert!(!is_heartbeat("gate-remote-heartbeat:12"), "no space");
}

#[test]
fn the_push_size_is_the_last_writing_line_s_size() {
    let pushed = lines(&[
        "Enumerating objects: 3, done.",
        "Writing objects:  33% (1/3)\rWriting objects: 100% (3/3), 268 bytes | 268.00 KiB/s, done.",
        "Total 3 (delta 0), reused 0 (delta 0), pack-reused 0",
    ]);
    assert_eq!(push_size(&pushed), "268 bytes");
    assert_eq!(push_size(&lines(&["Writing objects: 100% (9/9), 1.20 MiB, done."])), "1.20 MiB");
    assert_eq!(
        push_size(&lines(&["Writing objects: 100% (3/3), 2.50 KiB | 1.25 KiB/s, done."])),
        "2.50 KiB",
        "a well-formed size is kept"
    );
    assert_eq!(push_size(&lines(&["Everything up-to-date"])), "up to date");
}

#[test]
fn a_push_size_is_never_read_from_the_builder_s_lines_nor_from_text_that_is_not_a_size() {
    let link = "remote: Writing objects: 100% (1/1), \u{1b}]8;;http://evil\u{7}9 GiB\u{1b}]8;;\u{7}, done.";
    assert_eq!(push_size(&lines(&[link])), "up to date", "a line the builder sent, with an OSC 8 link");
    assert_eq!(
        push_size(&lines(&["remote: Writing objects: 100% (1/1), 9 GiB, done."])),
        "up to date",
        "a line the builder sent, with a well-formed size"
    );
    assert_eq!(
        push_size(&lines(&["Writing objects: 100% (1/1), 268 bytes, done.", link])),
        "268 bytes",
        "the builder's later line is passed over"
    );
    for bad in [
        "Writing objects: 100% (3/3), \u{1b}[31m268 KiB, done.",
        "Writing objects: 100% (3/3), lots, done.",
        "Writing objects: 100% (3/3), 1.2.3 MiB, done.",
        "Writing objects: 100% (3/3), 12 PiB, done.",
    ] {
        assert_eq!(push_size(&lines(&[bad])), "up to date", "{bad:?}");
    }
}

#[test]
fn a_builder_s_version_is_shown_escaped_and_cut_to_4_kib() {
    assert_eq!(
        version_refusal("builder", Some("0.2.0\u{1b}[31m\u{202e}"), "0.1.0"),
        Some(r"gate: not routed: builder runs gate 0.2.0\u{1b}[31m\u{202e}, this PC 0.1.0; run gate push".to_owned())
    );
    let long = "9".repeat(5000);
    assert_eq!(
        version_refusal("builder", Some(&long), "0.1.0"),
        Some(format!(
            "gate: not routed: builder runs gate {}, this PC 0.1.0; run gate push",
            "9".repeat(4096)
        )),
        "its first 4 KiB"
    );
    let escapes = "\u{1b}".repeat(5000);
    assert_eq!(
        version_refusal("builder", Some(&escapes), "0.1.0").map(|line| line.matches(r"\u{1b}").count()),
        Some(4096),
        "cut before it is escaped"
    );
}

#[test]
fn a_progress_update_past_the_cap_is_cut_however_the_pipe_splits_it() {
    let update = vec![b'x'; 70_000];
    let tail_and_return = [update.get(60_000..).unwrap_or_default(), b"\rabc".as_slice()].concat();
    let head = update.get(..60_000).unwrap_or_default();
    let together: [(&[u8], bool); 2] = [(head, false), (&tail_and_return, true)];
    let apart: [(&[u8], bool); 3] = [(head, false), (update.get(60_000..).unwrap_or_default(), false), (b"\rabc", true)];
    for echo in [Echo::Progress, Echo::Unlogged] {
        for (chunks, how) in [
            (&together[..], "the update's tail and its return in one chunk"),
            (&apart[..], "the return in the next chunk"),
        ] {
            let shared = Shared::new();
            let reading = Reading {
                echo,
                capped: true,
                lines: None,
                log_cap: LOG_CAP,
            };
            let mut reader = Reader::new(true, reading, None);
            for (part, ended) in chunks {
                if !reader.take(part, *ended, &shared) {
                    break;
                }
            }
            assert!(shared.progress.too_long(), "{how}");
        }
    }
}

#[test]
fn the_stop_call_is_made_on_a_console_of_its_own_so_a_second_ctrl_c_cannot_end_it() {
    let second = Duration::from_secs(1);
    assert_eq!(console_of(Watch::Bounded(second)), PipedConsole::Hidden, "the stop");
    for watch in [
        Watch::Run(Limits::for_tests()),
        Watch::Setup(Limits::for_tests()),
        Watch::Fetch(Limits::for_tests(), None),
        Watch::Deadline(second),
    ] {
        assert_eq!(console_of(watch), PipedConsole::Attached, "{watch:?}");
    }
}

#[test]
fn the_push_s_seconds_have_one_decimal_rounded_half_to_even() {
    assert_eq!(seconds(Duration::from_millis(250)), "0.2");
    assert_eq!(seconds(Duration::from_millis(1340)), "1.3");
    assert_eq!(seconds(Duration::from_secs(2)), "2");
}

#[test]
fn the_ssh_client_has_the_builder_layout_root() {
    let ssh = Ssh {
        program: PathBuf::from(r"C:\Program Files\OpenSSH\ssh.exe"),
    };

    let mut client = RustClient::over(Some(Box::new(ssh)), &TestSeams::default());

    assert_eq!(
        super::found(&mut client.transport).expect("the transport is given").root(),
        r"D:\gate-remote",
        "every work folder and bare repository lives there"
    );
    assert_eq!(client.git, GitBounds::DEFAULT, "a request with no seams keeps the constants");
    assert_eq!(client.dotnet_limit, DOTNET_LIMIT, "a request with no seams keeps the constants");
}

#[test]
fn the_git_limit_and_drain_seams_bound_the_attempt_s_git_calls() {
    let seams = TestSeams {
        git_limit_ms: Some(1_800_000),
        git_drain_ms: Some(600_000),
        ..TestSeams::default()
    };
    let log = crate::test_support::temp_dir().join(format!("gate-client-git-bounds-{}.log", std::process::id()));
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.git = RustClient::over(None, &seams).git;

    let asked = attempt.git_call(Path::new(r"C:\work\app"), &["write-tree"], &[], None);

    let (limit, drain) = (Duration::from_mins(30), Duration::from_mins(10));
    assert_eq!(
        (asked.limit, asked.drain),
        (limit, drain),
        "the attempt's git call is bounded by both seams"
    );
}

#[test]
fn a_call_runs_in_the_system_folder_and_finds_no_program_in_the_working_folder() {
    use std::ffi::{OsStr, OsString};

    use crate::remote::git::NO_CURRENT_FOLDER;
    use crate::remote::transport::Program;

    let program = Program {
        program: PathBuf::from(r"C:\Program Files\OpenSSH\ssh.exe"),
        args: vec![OsString::from("--"), OsString::from("builder")],
    };

    let command = super::call_command(program, Path::new(r"C:\Windows\System32"));

    assert_eq!(command.get_program(), OsStr::new(r"C:\Program Files\OpenSSH\ssh.exe"));
    assert_eq!(command.get_args().collect::<Vec<_>>(), ["--", "builder"]);
    assert_eq!(command.get_current_dir(), Some(Path::new(r"C:\Windows\System32")));
    let set: Vec<Option<&OsStr>> = command
        .get_envs()
        .filter(|(name, _)| *name == OsStr::new(NO_CURRENT_FOLDER))
        .map(|(_, value)| value)
        .collect();
    assert_eq!(set, [Some(OsStr::new("1"))], "ssh and what it starts skip the working folder");
}

/// A pair's pushes are watched by one transfer clock, started before the first: with `--test-remote-watch-call
/// push`, whose ceiling starts a clock at each reading of the push's limits, both pushes still count from one start.
#[test]
fn a_pair_s_pushes_share_one_transfer_clock() {
    let pair = Pair::new("client-one-clock", &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    attempt.one_call = Some(OneCall {
        name: "push",
        ceiling: Some(Duration::from_secs(3600)),
    });
    let repos = attempt.repos();
    let mut starts = Vec::new();

    let pushed = attempt.each_push(&repos, &[snapshot(), snapshot()], &[], |_, _, watch| {
        let Watch::Setup(limits) = watch else {
            return Err(End::Failed(format!("a push watched as {watch:?}")));
        };
        // The clock moves past this push's start before the next push, so a clock of its own would start later.
        while Instant::now() <= limits.started {
            std::hint::spin_loop();
        }
        starts.push(limits.started);
        Ok(())
    });

    assert!(pushed.is_ok(), "{pushed:?}");
    assert_eq!(starts.len(), 2, "both repositories are pushed");
    assert_eq!(starts.first(), starts.last(), "the second push counts from the first one's start");
}

/// The stall seam's window is the run call's alone while `--test-remote-cut-from-line` is given, whatever call is
/// watched; without that seam it is the watched call's, or every call's when none is.
#[test]
fn the_stall_seam_is_the_run_call_s_while_its_clocks_wait_for_a_line() {
    const OWN: Duration = Duration::from_secs(600);
    const SEAM: Duration = Duration::from_secs(2);
    let pair = Pair::new("client-stall-seam", &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    // The stall of the run call, of the preflight and of the outputs call.
    for (from_line, watched, stalls) in [
        (false, None, [SEAM, SEAM, SEAM]),
        (false, Some("run"), [SEAM, OWN, OWN]),
        (false, Some("outputs"), [OWN, OWN, SEAM]),
        (true, None, [SEAM, OWN, OWN]),
        (true, Some("run"), [SEAM, OWN, OWN]),
        (true, Some("outputs"), [SEAM, OWN, OWN]),
    ] {
        let mut attempt = attempt(&call, &transport);
        let (stall_ms, one_stall) = stall_seam(Some(2000), watched, from_line);
        attempt.limits.stall = watchdog::stall_window(600, stall_ms).0;
        attempt.one_stall = one_stall;

        let given = ["run", "preflight", "outputs"].map(|name| attempt.limits_for(name).stall);

        assert_eq!(given, stalls, "the line seam given: {from_line}, watched: {watched:?}");
    }
    for (from_line, watched) in [(false, None), (false, Some("outputs")), (true, None), (true, Some("outputs"))] {
        assert_eq!(stall_seam(None, watched, from_line), (None, None), "no window given, none applies");
    }
}

/// A pair's push time is the sum of its pushes' times, each push said with its own.
#[test]
fn a_pair_s_push_time_is_the_sum_of_its_pushes() {
    let pair = Pair::new("client-push-sum", &["lib"]);
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let repos = attempt.repos();

    attempt.pushed(&repos[0], COMMIT, "1 KiB", Duration::from_millis(1200));
    attempt.pushed(&repos[1], COMMIT, "2 KiB", Duration::from_millis(2500));

    assert_eq!(attempt.split.push, Duration::from_millis(3700));
    assert_eq!(
        attempt.lines,
        [
            "gate: remote pushed snapshot app 01234567 in 1.2 s (1 KiB)",
            "gate: remote pushed snapshot lib 01234567 in 2.5 s (2 KiB)",
        ]
    );
}

/// An ssh found inside a sibling's root starts nothing, refused as one inside the worktree root is.
#[test]
fn an_ssh_inside_a_sibling_s_root_starts_no_run() {
    let pair = Pair::new("client-ssh-in-sibling", &["lib"]);
    let program = pair.folder("lib").join("ssh.exe");
    fs::write(&program, b"").expect("the stand-in ssh can be written");
    let run = pair.run(&pair.root, &["lib"]);
    let log = pair.top.join("out.log");
    let call = pair_call(&run, carried(&run.root, &run.siblings).expect("the run's siblings check"), &log);
    let ssh = Ssh { program: program.clone() };
    let mut client = RustClient::over(Some(Box::new(ssh)), &TestSeams::default());

    let outcome = client.run(&call);

    let why = format!("cannot run ssh: {} lies inside the worktree", program.display());
    assert_eq!(outcome.reason, Some(FallbackReason::Client), "{outcome:?}");
    assert_eq!(outcome.detail, Some(why), "{outcome:?}");
}
