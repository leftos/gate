//! How a run ends: its outputs, the box's kill, the watchdog's cut and a Ctrl+C.

use super::*;

/// A folder stands at the record's name: it reads as no record and cannot be written over.
#[test]
fn an_outputs_cap_record_that_cannot_be_written_is_said_and_the_count_read_decides() {
    let state = fresh_state("unwritable-cap");
    let record = capped_record(&state);
    fs::create_dir_all(&record).expect("a folder can stand at the record's name");

    let (end, lines) = cap_hit(&state);

    assert!(matches!(end, End::Status(0)), "the first hit read keeps the pass: {end:?}");
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0], CAPPED_LINE);
    let cannot = format!("gate: cannot write the outputs cap record {}: ", record.display());
    assert!(lines[1].starts_with(&cannot), "{lines:?}");
}

#[test]
fn clearing_the_outputs_cap_record_removes_it_and_says_one_it_cannot_remove() {
    let state = fresh_state("clear-cap");
    let record = capped_record(&state);
    let log = unwritten_log();
    let mut call = call(&log);
    call.interrupt = None;
    call.state_dir = &state;
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let (hit, _) = cap_hit(&state);

    outputs::uncapped(&mut attempt);
    let removed = !record.exists();
    outputs::uncapped(&mut attempt);
    let quiet = attempt.lines.is_empty();
    fs::create_dir_all(record.join("held")).expect("a folder can stand at the record's name");
    outputs::uncapped(&mut attempt);

    assert!(matches!(hit, End::Status(0)), "{hit:?}");
    assert!(removed, "the record is removed");
    assert!(quiet, "a record already gone is removed silently");
    let cannot = format!("gate: cannot remove the outputs cap record {}: ", record.display());
    assert_eq!(attempt.lines.len(), 1, "{:?}", attempt.lines);
    assert!(attempt.lines[0].starts_with(&cannot), "{:?}", attempt.lines);
}

#[test]
fn an_outputs_archive_past_the_fetch_cap_is_removed_when_its_cut_is_judged() {
    let state = fresh_state("cap-removes-archive");
    let log = unwritten_log();
    let mut call = call(&log);
    call.interrupt = None;
    call.state_dir = &state;
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let folder = crate::test_support::temp_dir().join(format!("gate-client-archive-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).expect("the folder can be made");
    let path = folder.join(".tmp").join("app.tar.zst");
    let mut archive = outputs::Archive::new(&folder, path.clone());
    let mut sink = archive.create(NonZeroU64::MAX).expect("the archive is made");
    sink.file.write_all(b"partial").expect("the file can be written");
    drop(sink);
    let mut cut = ended_with(0, "");
    cut.cut = Some(Cut::ArchiveTooBig(262_144));

    let end = outputs::judged(&mut attempt, (&archive, outputs::Bringing::Outputs), (&cut, false), End::Status(0), false);

    assert!(matches!(end, End::Status(0)), "the run keeps its status: {end:?}");
    assert!(!path.exists(), "the partial archive a cut fetch wrote is removed");
    assert_eq!(attempt.lines, ["gate: remote outputs not brought back: the archive passed 256.0 KiB"]);
}

/// The outputs call failed, but the console interrupt was raised by its end: the interrupt is the run's end, and
/// nothing is said, as after a run call.
#[test]
fn a_ctrl_c_by_the_end_of_a_failed_outputs_call_is_an_interrupt() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let archive = outputs::Archive::new(
        Path::new(r"C:\gate-client-tests-no-such-folder"),
        PathBuf::from(r"C:\gate-client-tests-no-such-folder\app.tar.zst"),
    );
    let failed = ended_with(SSH_FAILED, "Connection reset by peer");

    let end = outputs::judged(
        &mut attempt,
        (&archive, outputs::Bringing::Outputs),
        (&failed, false),
        End::Status(0),
        true,
    );

    assert!(matches!(end, End::Interrupted), "{end:?}");
    assert_eq!(attempt.lines, Vec::<String>::new());
}

/// Whether an attempt's outputs are brought back once its outputs step ended as `step` says ([`ended_after`]).
fn brought_back_after(name: &str, step: &Step<'_>) -> Option<bool> {
    ended_after(name, step).1
}

/// The end of an attempt's outputs step that ended as `step` says, and whether its outputs are brought back
/// ([`said_after`]).
fn ended_after(name: &str, step: &Step<'_>) -> (End, Option<bool>) {
    let (end, brought, _) = said_after(name, step);
    (end, brought)
}

#[test]
fn a_passing_run_whose_cross_build_brought_nothing_back_keeps_its_status_and_brings_nothing_back() {
    let held = outputs_worktree("cross-not-back", true);
    let crossed = Step {
        cross_not_brought_back: true,
        crossed: true,
        ..passed(&held, None, false)
    };
    let (end, brought) = ended_after("cross-not-back", &crossed);
    assert!(matches!(end, End::Status(0)), "the command's own status: {end:?}");
    assert_eq!(brought, Some(false), "the outputs stay not brought back");
    let (end, _) = ended_after("cross-not-back-other", &passed(&held, None, false));
    assert!(matches!(end, End::Status(1)), "any other missing outputs line ends 1: {end:?}");
}

#[test]
fn ended_sets_brought_back_for_each_outputs_end() {
    let held = outputs_worktree("held", true);
    let empty = outputs_worktree("empty", false);
    let unbuilt = Path::new(r"C:\gate-client-tests-no-such-folder");
    let archive = || {
        Some(outputs::Brought::Archive {
            count: 1,
            name: "app-1a2b3c4d-0123456789ab.tar.zst".to_owned(),
            size: None,
        })
    };
    let nothing = || Some(outputs::Brought::Nothing);
    let rows = [
        (
            "no output globs",
            Step {
                globs: false,
                ..passed(&held, None, false)
            },
            Some(false),
        ),
        (
            "a failed run",
            Step {
                status: 3,
                synced: 3,
                ..passed(&held, None, false)
            },
            Some(false),
        ),
        (
            "a worktree changed during the run",
            Step {
                synced: 1,
                ..passed(&held, nothing(), false)
            },
            Some(false),
        ),
        ("no manifest", passed(unbuilt, nothing(), false), Some(false)),
        ("no outputs line", passed(&held, None, false), Some(false)),
        ("nothing packed for a PC holding outputs", passed(&held, nothing(), false), Some(true)),
        (
            "nothing packed for a PC holding outputs, its bin globs withheld",
            Step {
                bins_withheld: true,
                ..passed(&held, nothing(), false)
            },
            Some(false),
        ),
        ("nothing packed for a PC holding none", passed(&empty, nothing(), false), Some(false)),
        ("nothing packed, names skipped", passed(&held, nothing(), true), Some(false)),
        ("an archive whose fetch failed", passed(&held, archive(), false), Some(false)),
    ];
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();

    let unreached = Attempt::for_tests(&call, &transport).brought_back;
    let ended: Vec<(&str, Option<bool>, Option<bool>)> = rows
        .into_iter()
        .enumerate()
        .map(|(index, (end, step, want))| (end, brought_back_after(&format!("brought-back-{index}"), &step), want))
        .collect();

    assert_eq!(unreached, None, "an attempt that never reached the outputs step cannot tell");
    for (end, got, want) in ended {
        assert_eq!(got, want, "{end}");
    }
}

#[test]
fn a_ctrl_c_after_a_run_call_that_failed_before_the_banner_stops_nothing() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| {
        Ok(ended_with(SSH_FAILED, "Connection timed out during banner exchange"))
    });

    assert!(matches!(ended, Err(End::Interrupted)), "{ended:?}");
    assert!(!stopped(&attempt), "the command never started: {:?}", attempt.lines);
}

#[test]
fn a_ctrl_c_that_ends_a_running_run_call_stops_the_command() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| Err(End::Interrupted));

    assert!(matches!(ended, Err(End::Interrupted)), "{ended:?}");
    assert!(stopped(&attempt), "the stop is made: {:?}", attempt.lines);
}

#[test]
fn a_ctrl_c_raised_by_the_time_the_run_call_returned_its_status_stops_the_command() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| Ok(ended_with(0, "the command's line")));

    assert!(matches!(ended, Err(End::Interrupted)), "an interrupt, not the status: {ended:?}");
    assert!(stopped(&attempt), "the stop is made: {:?}", attempt.lines);
}

/// A run call that said the start marker and the box's kill tag for `kill`, then ended with `status`.
fn box_killed_with(status: i32, kill: BoxKill) -> Called {
    Called {
        started: true,
        output_seen: true,
        box_killed: Some(kill),
        ..ended_with(status, "the command's line")
    }
}

/// What `attempt`'s run call came to, `ended`, once the box's kill tag was heard: whether it ended killed, the box's
/// kill it kept, whether the killed run's set is pulled, and whether the command was stopped.
fn box_kill_ended(attempt: &Attempt<'_, '_>, ended: &Result<End, End>) -> (bool, Option<BoxKill>, bool, bool) {
    (
        matches!(ended, Ok(End::Killed)),
        attempt.box_killed,
        attempt.box_kill_pulls,
        stopped(attempt),
    )
}

#[test]
fn a_run_call_that_exits_124_after_the_box_kill_tag_ends_killed_and_pulls_with_no_stop() {
    let log = unwritten_log();
    let call = RemoteCall {
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| Ok(box_killed_with(KILLED, BoxKill::TimedOut)));

    let lines = &attempt.lines;
    assert_eq!(
        box_kill_ended(&attempt, &ended),
        (true, Some(BoxKill::TimedOut), true, false),
        "{ended:?}: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| line == "the command's line"),
        "the call's lines are kept: {lines:?}"
    );
}

#[test]
fn a_run_call_lost_after_the_box_kill_tag_ends_killed_with_no_stop_or_pull() {
    let log = unwritten_log();
    let call = RemoteCall {
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| Ok(box_killed_with(SSH_FAILED, BoxKill::TimedOut)));

    let lines = &attempt.lines;
    assert_eq!(
        box_kill_ended(&attempt, &ended),
        (true, Some(BoxKill::TimedOut), false, false),
        "{ended:?}: {lines:?}"
    );
}

#[test]
fn a_ctrl_c_that_cuts_a_run_call_after_the_box_kill_tag_ends_killed_with_no_stop_or_pull() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |attempt| {
        attempt.run_kill_heard = Some(BoxKill::TimedOut);
        Err(End::Interrupted)
    });

    let lines = &attempt.lines;
    assert_eq!(
        box_kill_ended(&attempt, &ended),
        (true, Some(BoxKill::TimedOut), false, false),
        "{ended:?}: {lines:?}"
    );
}

#[test]
fn a_watchdog_cut_after_the_box_kill_tag_ends_killed_as_the_box_s_kill_with_no_kill_line_stop_or_pull() {
    for kill in [Kill::Stalled, Kill::Backstop] {
        let log = unwritten_log();
        let call = RemoteCall {
            interrupt: None,
            ..call(&log)
        };
        let transport = nowhere();
        let mut attempt = attempt(&call, &transport);
        let limits = Limits::for_tests();
        let kill_line = watchdog::kill_line(kill, limits.stall, limits.backstop, limits.command.as_secs(), call.host());

        let ended = attempt.run_call_made(&location(), limits, |_| {
            Ok(Called {
                cut: Some(Cut::Watchdog(kill)),
                ..box_killed_with(KILLED, BoxKill::Backstop)
            })
        });

        let lines = &attempt.lines;
        assert_eq!(
            box_kill_ended(&attempt, &ended),
            (true, Some(BoxKill::Backstop), false, false),
            "{kill:?}: {ended:?}: {lines:?}"
        );
        assert!(!lines.contains(&kill_line), "no kill line of the PC's: {lines:?}");
    }
}

#[test]
fn a_run_call_that_exits_another_status_after_the_box_kill_tag_ends_killed_with_no_stop_or_pull() {
    for status in [0, 1, 75] {
        let log = unwritten_log();
        let call = RemoteCall {
            interrupt: None,
            ..call(&log)
        };
        let transport = nowhere();
        let mut attempt = attempt(&call, &transport);

        let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| Ok(box_killed_with(status, BoxKill::TimedOut)));

        let lines = &attempt.lines;
        assert_eq!(
            box_kill_ended(&attempt, &ended),
            (true, Some(BoxKill::TimedOut), false, false),
            "{status}: {ended:?}: {lines:?}"
        );
    }
}

#[test]
fn a_ctrl_c_raised_by_the_time_a_run_call_exited_124_after_the_box_kill_tag_ends_killed_with_no_stop_or_pull() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| Ok(box_killed_with(KILLED, BoxKill::TimedOut)));

    let lines = &attempt.lines;
    assert_eq!(
        box_kill_ended(&attempt, &ended),
        (true, Some(BoxKill::TimedOut), false, false),
        "{ended:?}: {lines:?}"
    );
}

#[test]
fn a_failed_call_after_the_box_kill_tag_still_ends_killed_with_no_stop() {
    let log = unwritten_log();
    let call = RemoteCall {
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |attempt| {
        attempt.run_kill_heard = Some(BoxKill::Backstop);
        Err(End::Failed("cannot wait for ssh.exe: access denied".to_owned()))
    });

    let lines = &attempt.lines;
    assert_eq!(
        box_kill_ended(&attempt, &ended),
        (true, Some(BoxKill::Backstop), false, false),
        "{ended:?}: {lines:?}"
    );
    assert_eq!(
        *lines,
        ["gate: cannot wait for ssh.exe: access denied"],
        "the failure's reason, said once as a killed call's problem"
    );
}

#[test]
fn the_outputs_line_survives_a_stdout_flood_after_it() {
    let mut heard = Heard::default();
    let line = "gate-remote-outputs: 2 app-1a2b3c4d-0123456789abcdef0123456789abcdef.tar.zst";
    heard.record("gate-remote-outputs: 0", false, None);
    heard.record(line, true, None);
    for number in 0..1500 {
        heard.record(&format!("build output {number}"), false, None);
    }
    heard.record("gate-remote-outputs: 0", false, None);
    heard.record("gate: remote said something else", true, None);

    let called = called_of(CallEnd::Exited(0), Raised::default(), heard).expect("a call that ended");

    assert!(!called.lines.iter().any(|kept| kept == line), "the window no longer holds the line");
    assert_eq!(
        called.outputs.as_ref().map(|heard| heard.line.as_str()),
        Some(line),
        "the last standard error outputs line is kept"
    );
}

#[test]
fn the_last_standard_error_back_commits_line_alone_is_kept() {
    let mut heard = Heard::default();
    let said = |sha: char| format!("gate: remote back commits: app {}, lib none", sha.to_string().repeat(40));
    heard.record(&said('a'), true, None);
    heard.record(&said('b'), true, None);
    heard.record(&said('c'), false, None);
    heard.record("gate: remote said something else", true, None);

    let called = called_of(CallEnd::Exited(0), Raised::default(), heard).expect("a call that ended");

    assert_eq!(
        called.back_commits.as_deref(),
        Some(said('b').as_str()),
        "the last standard error back commits line is kept, and a standard output one is not"
    );
}

#[test]
fn only_a_standard_error_line_counts_as_a_names_skip() {
    let line = "gate: remote outputs: skipped 1 file(s) with names this PC cannot take: bin/m~10.txt";
    let mut printed = Heard::default();
    printed.record(line, false, None);
    let mut said = Heard::default();
    said.record(line, true, None);

    let printed = called_of(CallEnd::Exited(0), Raised::default(), printed).expect("a call that ended");
    let said = called_of(CallEnd::Exited(0), Raised::default(), said).expect("a call that ended");

    assert!(!printed.names_skipped, "a standard output line is the command's own");
    assert!(said.names_skipped, "the box says it on standard error");
}

#[test]
fn a_watchdog_cut_stays_a_kill_whatever_else_went_wrong() {
    let mut heard = Heard::default();
    heard.failed("cannot write to the log: the disk is full".to_owned());
    let cut = Cut::Watchdog(Kill::Stalled);

    let called = called_of(
        CallEnd::Cut(cut, Some("cannot end ssh.exe: access denied".to_owned())),
        Raised::default(),
        heard,
    )
    .expect("a kill, not the run's failure");

    assert_eq!((called.status, called.cut), (124, Some(cut)));
    assert_eq!(
        called.problem.as_deref(),
        Some("cannot write to the log: the disk is full; cannot end ssh.exe: access denied"),
        "both problems are kept as the kill's note"
    );
}

#[test]
fn a_ctrl_c_whose_kill_failed_stays_an_interrupt_with_a_note() {
    let mut heard = Heard::default();
    heard.failed("cannot say a line: the pipe is closed".to_owned());
    let ending = Some("ssh.exe did not end within 30 s of its kill".to_owned());

    let ended = called_of(CallEnd::Interrupted(ending), Raised::default(), heard);

    assert!(
        matches!(
            &ended,
            Err(Unfinished::Interrupted(Some(note)))
                if note == "cannot say a line: the pipe is closed; ssh.exe did not end within 30 s of its kill"
        ),
        "an interrupt, so the caller stops the command: {:?}",
        ended.err()
    );
}

#[test]
fn a_git_call_s_progress_updates_count_against_the_cap_one_at_a_time() {
    let updates = (0..5000).fold(String::new(), |text, step| {
        text + "Receiving objects: " + &(step % 100).to_string() + "%\r"
    });
    assert!(updates.len() > LINE_CAP, "the updates together pass the cap");
    let input = format!("{updates}Receiving objects: 100%, done.\r\n");
    for echo in [Echo::Progress, Echo::Unlogged] {
        let shared = Shared::new();
        let reading = Reading {
            echo,
            capped: true,
            lines: None,
            log_cap: LOG_CAP,
        };

        relay(input.as_bytes(), Reader::new(true, reading, None), &shared);

        assert!(!shared.progress.too_long(), "no one update passes the cap");
        let lines = std::mem::take(&mut *held(&shared.heard)).kept.into_lines();
        assert_eq!(lines, ["Receiving objects: 100%, done."], "the last update is kept");
    }
}

/// The install judges its run's build by the list its outputs came back under, as the run's end does
/// ([`crate::no_build::nothing_back_step`]).
#[test]
fn an_install_writes_the_nothing_back_record_of_a_build_whose_own_list_leaves_the_bins() {
    let state = fresh_state("bins-left");
    let record = v1::nothing_back_path(&state, "app-1a2b3c4d");
    let words = ["dotnet", "build", "-c", "Release"].map(str::to_owned);
    let (bins, data) = (["**/bin/**".to_owned()], ["out/**".to_owned()]);
    let log = unwritten_log();
    let transport = nowhere();
    for (name, outputs, outputs_list, written) in [
        ("the PC's list of data", &data, None, false),
        ("its own list of bins", &bins, Some("aa"), false),
        ("its own list of data", &data, Some("aa"), true),
    ] {
        let call = RemoteCall {
            words: &words,
            outputs,
            outputs_list,
            state_dir: &state,
            ..call(&log)
        };

        let left = attempt(&call, &transport).leave_nothing_back_held(true);

        assert_eq!((left, record.exists()), ((written, Vec::new()), written), "{name}");
    }
}
