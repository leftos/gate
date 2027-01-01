//! Warm and cold runs, the hang hint, a lost run's fetch, and the key's lock.

use super::*;

/// The warm-up file hash the warm cases send, and another.
const WARM_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_HASH: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

#[test]
fn the_warm_line_is_taken_only_right_after_the_version_line() {
    let version = "gate: remote version 0.1.0";
    let boot = "gate: remote boot 2026-10-10T08:00:00.0000000Z";
    let hash = format!("gate: remote warm {WARM_HASH}");
    let upper = format!("gate: remote warm {}", WARM_HASH.to_uppercase());
    let short = format!("gate: remote warm {}", &WARM_HASH[..63]);
    let long = format!("{hash}0");
    let padded = format!("{hash} ");
    let cr = format!("{hash}\r");
    let warm = || Warm::Hash(WARM_HASH.to_owned());
    let cases: [(&str, Vec<String>, Warm); 15] = [
        ("none", lines(&[version, "gate: remote warm none"]), Warm::NoHash),
        (
            "hash",
            lines(&["gate: remote created D:\\gate-remote\\app.git", version, &hash, boot]),
            warm(),
        ),
        ("upper-case", lines(&[version, &upper]), Warm::Unseen),
        ("63-digits", lines(&[version, &short]), Warm::Unseen),
        ("65-digits", lines(&[version, &long]), Warm::Unseen),
        ("trailing-space", lines(&[version, &padded]), Warm::Unseen),
        ("a-carriage-return-left-in-the-line", lines(&[version, &cr]), Warm::Unseen),
        ("after-boot", lines(&[version, boot, &hash]), Warm::Unseen),
        ("before-the-version", lines(&[&hash, version]), Warm::Unseen),
        (
            "two-versions-the-last-counts",
            lines(&[version, "gate: remote warm none", version, &hash]),
            warm(),
        ),
        ("two-versions-none-after-the-last", lines(&[version, &hash, version]), Warm::Unseen),
        ("no-version", lines(&[&hash]), Warm::Unseen),
        (
            "a-warm-up-line",
            lines(&[version, "gate: remote warm-up stopped after its first command"]),
            Warm::Unseen,
        ),
        ("empty-after-the-prefix", lines(&[version, "gate: remote warm "]), Warm::Unseen),
        ("none-padded", lines(&[version, "gate: remote warm none "]), Warm::Unseen),
    ];
    for (name, preflight, expected) in cases {
        assert_eq!(warm_of(&preflight), expected, "{name}");
    }
}

#[test]
fn the_new_work_tree_line_marks_the_run_cold() {
    let version = "gate: remote version 0.1.0";
    let boot = "gate: remote boot 2026-10-10T08:00:00.0000000Z";
    let new_tree = "gate: remote new work tree";
    let hash = format!("gate: remote warm {WARM_HASH}");
    let cases: [(&str, Vec<String>); 4] = [
        ("after-warm-none", lines(&[version, "gate: remote warm none", new_tree, boot])),
        (
            "after-a-created-line",
            lines(&[
                "gate: remote created D:\\gate-remote\\app.git",
                version,
                "gate: remote warm none",
                new_tree,
            ]),
        ),
        ("after-a-warm-hash", lines(&[version, &hash, new_tree])),
        (
            "two-versions-the-last-counts",
            lines(&[version, "gate: remote warm none", version, "gate: remote warm none", new_tree]),
        ),
    ];
    for (name, preflight) in cases {
        assert!(new_work_tree(&preflight), "{name}");
    }
}

#[test]
fn no_new_work_tree_line_is_not_cold() {
    let version = "gate: remote version 0.1.0";
    let warm = "gate: remote warm none";
    let new_tree = "gate: remote new work tree";
    let cases: [(&str, Vec<String>); 7] = [
        (
            "an-older-box-that-never-says-it",
            lines(&[version, warm, "gate: remote boot 2026-10-10T08:00:00.0000000Z"]),
        ),
        ("no-version", lines(&[warm, new_tree])),
        ("no-warm-line-before-it", lines(&[version, new_tree])),
        ("before-the-version", lines(&[new_tree, version, warm])),
        ("after-the-boot-line", lines(&[version, warm, "gate: remote boot x", new_tree])),
        ("two-versions-none-after-the-last", lines(&[version, warm, new_tree, version, warm])),
        ("padded", lines(&[version, warm, "gate: remote new work tree "])),
    ];
    for (name, preflight) in cases {
        assert!(!new_work_tree(&preflight), "{name}");
    }
}

#[test]
fn the_cold_note_names_gate_warm_only_for_a_repo_with_a_warm_up() {
    assert_eq!(
        cold_line(60, 120, true),
        "gate: remote cold: this worktree's work folder on the builder is new or was cleared; \
         the ceiling is raised from 60 s to 120 s; \
         prewarm the next new worktree with gate warm"
    );
    assert_eq!(
        cold_line(3600, 5400, false),
        "gate: remote cold: this worktree's work folder on the builder is new or was cleared; \
         the ceiling is raised from 3600 s to 5400 s; \
         a .gate/warmup.toml lets gate warm prewarm the next new worktree"
    );
}

#[test]
fn a_cold_run_call_watches_for_no_hang_hint() {
    let log = Path::new(r"C:\no-such-log.log");
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        usual: Some(crate::durations::Usual { p90: 30.0, family: false }),
        ..call(log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    assert!(attempt.run_hang(true).is_some(), "a warm run call compares with its usual p90");
    assert!(attempt.run_hang(false).is_none(), "no other call says the hint");
    attempt.raised = Some(120);
    assert!(attempt.run_hang(true).is_none(), "a cold run call compares with none");
}

/// The pull's hang hint counts the run from the box's start marker, as the run call's does; only
/// `--test-remote-hint-from-pull` moves it to the pull's start, and leaves the run call none.
#[test]
fn the_pull_s_hang_hint_counts_from_the_start_marker_unless_the_seam_says_the_pull_s_start() {
    let log = Path::new(r"C:\no-such-log.log");
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        usual: Some(crate::durations::Usual { p90: 30.0, family: false }),
        ..call(log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let marker = Instant::now().checked_sub(Duration::from_secs(10)).expect("the clock is past 10 s");
    let pull_started = Instant::now();
    attempt.command_started = Some(marker);
    attempt.pulling = Some(super::Pull {
        cut_wait: None,
        bringing: outputs::Bringing::Outputs,
        total: None,
        started: pull_started,
    });
    let counted = |attempt: &Attempt<'_, '_>| match attempt.run_hang(false).map(|hang| hang.phase) {
        Some(super::HangPhase::Pulling { counted_from, .. }) => Some(counted_from),
        _ => None,
    };

    assert_eq!(counted(&attempt), Some(marker), "without the seam: from the start marker");
    assert!(attempt.run_hang(true).is_some(), "without the seam the run call watches for it");
    attempt.hint_from_pull = true;
    assert_eq!(counted(&attempt), Some(pull_started), "with the seam: from the pull's start");
    assert!(attempt.run_hang(true).is_none(), "with the seam the run call watches for none");
}

/// The pull's hang hint names its phase's time from the pull's start, a retry's pause in it, never from the start of
/// the call watched, which a retry makes anew: with the pull begun 8 s before a call that starts now, the phase is
/// at least 8 s and longer than the call has run.
#[test]
fn the_pull_s_hang_hint_counts_its_phase_from_the_pull_s_start_not_the_call_s() {
    let log = Path::new(r"C:\no-such-log.log");
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        usual: Some(crate::durations::Usual { p90: 30.0, family: false }),
        ..call(log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let paused = Duration::from_secs(8);
    let pull_started = Instant::now()
        .checked_sub(paused)
        .expect("this PC's clock reads at least 8 s, so the pull can start 8 s back");
    attempt.command_started = Some(pull_started);
    attempt.pulling = Some(super::Pull {
        cut_wait: None,
        bringing: outputs::Bringing::Outputs,
        total: None,
        started: pull_started,
    });
    let phase = attempt.run_hang(false).expect("the pull watches for the hint").phase;
    let call_started = super::Progress::new();

    // Read before the phase's time, so the call's own time can only be the shorter however the two reads are spaced.
    let call_ran = call_started.begun.elapsed();
    let (_, named, during) = phase.times(&call_started).expect("the pull's phase has its times");

    assert_eq!(named, "pulling outputs from");
    assert!(during >= paused, "the phase counts from the pull's start, the pause in it: {during:?}");
    assert!(
        call_ran < during,
        "not from the call's start: the call ran {call_ran:?}, the phase {during:?}"
    );
}

/// The hang hint of a failed run's pull of its test reports names them where a passing run's names its outputs.
#[test]
fn the_hang_hint_of_a_reports_pull_names_the_failed_run_s_test_reports() {
    let log = Path::new(r"C:\no-such-log.log");
    let call = RemoteCall {
        commit_stage: false,
        critical: false,
        usual: Some(crate::durations::Usual { p90: 30.0, family: false }),
        ..call(log)
    };
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let started = Instant::now();
    attempt.command_started = Some(started);
    attempt.pulling = Some(super::Pull {
        cut_wait: None,
        bringing: outputs::Bringing::Reports(outputs::Narrowed::TestReports, outputs::Cause::Failed),
        total: None,
        started,
    });
    let phase = attempt.run_hang(false).expect("the pull watches for the hint").phase;

    let (_, named, _) = phase.times(&super::Progress::new()).expect("the pull's phase has its times");

    assert_eq!(named, "pulling the failed run's test reports from");
}

/// How the warm-up of [`WARM_HASH`] ended whose run call said `stdout` and `stderr` and exited `status`, as the run
/// call ends one that neither a kill nor an interrupt ended.
fn warm_said(stdout: &str, stderr: &str, status: i32, test: &str) -> WarmEnd {
    let (called, _) = run_call_ended(stdout, stderr, status, test);
    warm_end(WARM_HASH, called.started, &status_end(&called, 0..0), called.last_error.as_deref())
}

const UNCONFIRMED: &str = "the box did not confirm the warm hash";

#[test]
fn a_warm_run_is_warm_only_on_exit_0_the_marker_and_the_exact_last_line() {
    let marker = started_line(NONCE);
    let line = format!("gate: remote warm {WARM_HASH}");
    let other = format!("gate: remote warm {OTHER_HASH}");
    let adjusted = adjusted_line(NONCE, 3.5);
    let unconfirmed = failed(WarmFailure::Commands, UNCONFIRMED);
    let not_begun = failed(WarmFailure::Refused, "the builder ended the warm-up before its commands with status 0");
    let cases: [(&str, String, String, WarmEnd); 10] = [
        ("warm", String::new(), format!("{marker}\nbuilt\n{line}\n"), WarmEnd::Warm),
        ("warm-crlf", String::new(), format!("{marker}\r\n{line}\r\n"), WarmEnd::Warm),
        (
            "a-later-heartbeat",
            String::new(),
            format!("{marker}\n{line}\ngate-remote-heartbeat: 12\n"),
            WarmEnd::Warm,
        ),
        (
            "a-later-adjusted-line",
            String::new(),
            format!("{marker}\n{line}\n{adjusted}\n"),
            WarmEnd::Warm,
        ),
        ("no-marker", String::new(), format!("{line}\n"), not_begun),
        ("wrong-hash", String::new(), format!("{marker}\n{other}\n"), unconfirmed.clone()),
        ("not-last", String::new(), format!("{marker}\n{line}\nlater\n"), unconfirmed.clone()),
        ("on-stdout", format!("{line}\n"), format!("{marker}\n"), unconfirmed.clone()),
        ("padded", String::new(), format!("{marker}\n{line} \n"), unconfirmed.clone()),
        ("no-line", String::new(), format!("{marker}\n"), unconfirmed),
    ];
    for (name, stdout, stderr, expected) in cases {
        assert_eq!(warm_said(&stdout, &stderr, 0, &format!("warm-{name}")), expected, "{name}");
    }
}

#[test]
fn a_warm_run_s_refusals_and_failures_are_classed_by_the_marker() {
    let marker = started_line(NONCE);
    let tag = refused_line(NONCE, Refusal::Busy);
    let busy = busy_line("app-1a2b3c4d");
    let refused = |reason: &str| failed(WarmFailure::Refused, reason);
    let commands = |reason: &str| failed(WarmFailure::Commands, reason);
    assert_eq!(
        warm_said("", &format!("{tag}\n{busy}\n"), 75, "warm-refused"),
        refused("the builder refused: busy"),
        "a tag and 75 before the marker"
    );
    for status in [124, 2, 127, 75] {
        assert_eq!(
            warm_said("", &format!("{marker}\n{tag}\n{busy}\n"), status, &format!("warm-status-{status}")),
            commands(&format!("command stopped with status {status}")),
            "status {status} after the marker"
        );
    }
    let lost = "the connection to the builder was lost";
    assert_eq!(warm_said("", &format!("{marker}\n"), 255, "warm-lost-after"), commands(lost));
    assert_eq!(warm_said("", "", 255, "warm-lost-before"), refused(lost));
    let killed = "the warm-up was killed: it ran out of its budget or went silent";
    assert_eq!(warm_end(WARM_HASH, true, &End::Killed, None), commands(killed));
    assert_eq!(warm_end(WARM_HASH, false, &End::Killed, None), refused(killed));
    for started in [false, true] {
        assert_eq!(warm_end(WARM_HASH, started, &End::Interrupted, None), WarmEnd::Deleted, "{started}");
    }
    assert_eq!(
        warm_end(WARM_HASH, false, &End::NotRouted("gate: not routed: sibling lib x".to_owned()), None),
        refused("the client could not send the warm-up")
    );

    let log = unwritten_log();
    let warm_up = [vec!["./tool.exe".to_owned()]];
    let warm_call = RemoteCall {
        commit_stage: false,
        critical: false,
        spare_folders: &[],
        warmth: Warmth::WarmUp {
            commands: &warm_up,
            hash: WARM_HASH,
        },
        ..call(&log)
    };
    let transport = nowhere();
    let mut confirmed_none = attempt(&warm_call, &transport);
    assert!(confirmed_none.warm_ran(&ran(End::Status(0), true, None)), "a warm-up's end is kept");
    let outcome = confirmed_none.outcome(End::Status(0));
    assert_eq!(
        (outcome.status, outcome.warm),
        (1, Some(commands(UNCONFIRMED))),
        "a 0 the box did not confirm is no pass"
    );
    let refused_early = attempt(&warm_call, &transport).outcome(End::Refused(FallbackReason::Version));
    assert_eq!(
        refused_early.warm,
        Some(refused("the builder refused: version")),
        "a refusal before the run call"
    );
    let interrupted = attempt(&warm_call, &transport).outcome(End::Interrupted);
    assert_eq!(interrupted.warm, Some(WarmEnd::Deleted));
    let plain = call(&log);
    assert_eq!(attempt(&plain, &transport).outcome(End::Status(0)).warm, None, "a run is no warm-up");
}

/// A lost run call that heard the command's start and none of the box's own end fetches.
#[test]
fn a_lost_run_with_its_start_and_no_box_end_heard_fetches() {
    assert!(lost_fetches(&ran(End::Lost(0..0), true, None)));
}

/// A lost run call that never heard the command's start fetches nothing.
#[test]
fn a_lost_run_with_no_start_heard_fetches_nothing() {
    assert!(!lost_fetches(&ran(End::Lost(0..0), false, None)));
}

/// A lost run call that heard the box's back commit lines fetches nothing.
#[test]
fn a_lost_run_after_its_back_commit_lines_fetches_nothing() {
    let back_commits = RunEnd {
        back_commits: Some("gate-remote-back-commits: abc".to_owned()),
        ..ran(End::Lost(0..0), true, None)
    };
    assert!(!lost_fetches(&back_commits));
}

/// A lost run call that heard the box's "no back commit" line fetches nothing.
#[test]
fn a_lost_run_after_its_no_back_commit_line_fetches_nothing() {
    let none = RunEnd {
        back_commit_none: true,
        ..ran(End::Lost(0..0), true, None)
    };
    assert!(!lost_fetches(&none));
}

/// A lost run call that heard the box's outputs line fetches nothing.
#[test]
fn a_lost_run_after_its_outputs_line_fetches_nothing() {
    let outputs = RunEnd {
        outputs: Some(outputs::OutputsLines {
            line: "gate-remote-outputs: 1".to_owned(),
            size: None,
        }),
        ..ran(End::Lost(0..0), true, None)
    };
    assert!(!lost_fetches(&outputs));
}

#[test]
fn a_warm_run_syncs_nothing_back() {
    let log = unwritten_log();
    let warm_up = [vec!["./tool.exe".to_owned()]];
    let warm_call = RemoteCall {
        commit_stage: false,
        critical: false,
        spare_folders: &[],
        warmth: Warmth::WarmUp {
            commands: &warm_up,
            hash: WARM_HASH,
        },
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt_of_warm_up = attempt(&warm_call, &transport);
    let warm = ran(End::Status(0), true, Some(format!("gate: remote warm {WARM_HASH}")));

    assert!(attempt_of_warm_up.warm_ran(&warm), "a warm-up's end is kept");
    let ended = attempt_of_warm_up.warm_ended(warm, &location(), None);

    assert!(matches!(ended, End::Status(0)), "{ended:?}");
    assert_eq!(attempt_of_warm_up.warm, Some(WarmEnd::Warm));
    assert_eq!(attempt_of_warm_up.brought_back, None, "no outputs step");
    assert_eq!(
        (attempt_of_warm_up.split.sync_back, attempt_of_warm_up.split.outputs),
        (None, None),
        "no sync-back and no outputs fetch"
    );
    let plain = RemoteCall {
        commit_stage: false,
        critical: false,
        interrupt: None,
        ..call(&log)
    };
    let mut run = attempt(&plain, &transport);
    assert!(!run.warm_ran(&ran(End::Status(0), true, None)), "a run's end goes on to the sync-back");
    assert_eq!(run.warm, None);
}

/// A call of the work-folder key under `state`, logging to `log`, whose interrupt is `interrupt`, which only the
/// test raises: [`call`] raises its own.
fn key_call<'a>(log: &'a Path, state: &'a StateRoot, interrupt: Option<Interrupt>) -> RemoteCall<'a> {
    RemoteCall {
        commit_stage: false,
        critical: false,
        cross_build: None,
        builder: &crate::test_support::HOST,
        key: "app-1a2b3c4d",
        lane: None,
        session: "0123456789abcdef0123456789abcdef",
        root: r"C:\no-such-worktree",
        root_id: gate_router::FolderId { volume: 0, file: [0; 16] },
        leaf: "app",
        siblings: Vec::new(),
        repo: "app",
        subfolder: "",
        words: &[],
        outputs: &[],
        outputs_list: None,
        outputs_withheld: false,
        bins_withheld: false,
        given: &[],
        declared_no_outputs: false,
        pre_restore: None,
        failure_outputs: &[],
        dropped_no_build: false,
        send: None,
        desktop: None,
        inputs: &[],
        user_tools: &[],
        log,
        timeout: 60,
        usual: None,
        stall: 60,
        tail: 0,
        no_markers: false,
        bring_tracked: &[],
        lock: None,
        godot: None,
        env: &[],
        interrupt,
        state,
        state_dir: Path::new(r"C:\gate-client-tests-state"),
        spare_folders: &[],
        warmth: Warmth::Unasked,
    }
}

/// How a wait for the key ended, as a word the assertions compare; the line of one that failed.
fn hold_of(hold: Result<KeyHold, String>) -> String {
    match hold {
        Ok(KeyHold::Held(_)) => "held".to_owned(),
        Ok(KeyHold::Busy) => "busy".to_owned(),
        Ok(KeyHold::Interrupted) => "interrupted".to_owned(),
        Err(line) => line,
    }
}

#[test]
fn a_second_holder_of_the_key_waits_and_takes_it_only_once_the_first_lets_go() {
    let state = StateRoot::new(&format!(r"C:\gate-client-tests-key-wait-{}", std::process::id()), None);
    let log = unwritten_log();
    let quiet = key_call(&log, &state, None);
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let interruptible = key_call(&log, &state, Some(interrupt));
    let first = hold_key(&quiet).expect("the key is free");
    thread::scope(|scope| {
        let second = scope.spawn(|| hold_of(hold_key_waiting(&quiet, Duration::from_millis(250))));
        assert_eq!(second.join().expect("the second holder ends"), "busy", "it waits out its wait, not held");
        // The wait is far longer than any test: it ends on the interrupt, raised while it waits.
        let stopped = scope.spawn(|| hold_of(hold_key_waiting(&interruptible, LONG)));
        interrupt.raise();
        assert_eq!(stopped.join().expect("the interrupted holder ends"), "interrupted");
        let waiter = scope.spawn(|| hold_of(hold_key_waiting(&quiet, LONG)));
        drop(first);
        assert_eq!(waiter.join().expect("the waiter ends"), "held", "it takes the key once the first lets go");
    });
}

#[test]
fn a_warm_up_touches_no_outputs_state() {
    let state_dir = crate::test_support::temp_dir().join(format!("gate-client-warm-outputs-{}", std::process::id()));
    if state_dir.exists() {
        fs::remove_dir_all(&state_dir).expect("an earlier run's folder is removed");
    }
    fs::create_dir_all(&state_dir).expect("the state folder can be made");
    let log = state_dir.join("out.log");
    let globs = ["**/bin/**".to_owned()];
    let warm_up = [vec!["./tool.exe".to_owned()]];
    let warm_call = RemoteCall {
        commit_stage: false,
        critical: false,
        outputs: &globs,
        outputs_withheld: true,
        bins_withheld: false,
        declared_no_outputs: false,
        pre_restore: None,
        failure_outputs: &[],
        dropped_no_build: false,
        send: None,
        desktop: None,
        spare_folders: &[],
        warmth: Warmth::WarmUp {
            commands: &warm_up,
            hash: WARM_HASH,
        },
        interrupt: None,
        state_dir: &state_dir,
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt_of_warm_up = attempt(&warm_call, &transport);

    let sent = super::outputs_sent(&mut attempt_of_warm_up).expect("a warm-up's outputs need nothing");
    let marked = outputs::marked(&sent);

    let left: Vec<String> = fs::read_dir(&state_dir)
        .expect("the state folder can be read")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    drop(attempt_of_warm_up);
    fs::remove_dir_all(&state_dir).expect("the state folder can be removed");
    assert!(sent.globs.is_empty() && !sent.full, "no globs, no full send");
    assert!(sent.manifest.is_none(), "no manifest line on the run input");
    assert!(marked.is_ok(), "nothing to mark");
    assert!(left.is_empty(), "no hash cache and no pending marker: {left:?}");
}

#[test]
fn a_warm_up_whose_client_failed_after_the_marker_failed_its_commands() {
    let log = unwritten_log();
    let warm_up = [vec!["./tool.exe".to_owned()]];
    let warm_call = RemoteCall {
        commit_stage: false,
        critical: false,
        spare_folders: &[],
        warmth: Warmth::WarmUp {
            commands: &warm_up,
            hash: WARM_HASH,
        },
        interrupt: None,
        ..call(&log)
    };
    let transport = nowhere();
    let failed_after = |marker_seen: bool| {
        let mut attempt_of_warm_up = attempt(&warm_call, &transport);
        attempt_of_warm_up.marker_seen = marker_seen;
        attempt_of_warm_up.outcome(End::Failed("a reader failed".to_owned())).warm
    };

    assert_eq!(
        failed_after(true),
        Some(failed(WarmFailure::Commands, "the client failed")),
        "commands may have run"
    );
    assert_eq!(
        failed_after(false),
        Some(failed(WarmFailure::Refused, "the client failed")),
        "no command ran"
    );
}

#[test]
fn a_warm_up_whose_lost_connection_ends_on_an_interrupt_is_deleted() {
    let log = unwritten_log();
    let warm_up = [vec!["./tool.exe".to_owned()]];
    // The call's interrupt is raised, so the connection's loss ends on it.
    let warm_call = RemoteCall {
        commit_stage: false,
        critical: false,
        spare_folders: &[],
        warmth: Warmth::WarmUp {
            commands: &warm_up,
            hash: WARM_HASH,
        },
        ..call(&log)
    };
    let transport = nowhere();
    let mut attempt_of_warm_up = attempt(&warm_call, &transport);
    let lost = ran(End::Lost(0..0), true, None);
    assert!(attempt_of_warm_up.warm_ran(&lost), "a warm-up's end is kept");

    let ended = attempt_of_warm_up.warm_ended(lost, &location(), Some(BOOTED));

    assert!(matches!(ended, End::Interrupted), "{ended:?}");
    assert_eq!(attempt_of_warm_up.warm, Some(WarmEnd::Deleted), "an interrupt leaves no record");
}

#[test]
fn the_builder_s_sdks_are_its_preflight_s_last_sdks_line() {
    let preflight = lines(&[
        "gate: remote version 0.1.0",
        "gate: remote sdks 8.0.100",
        "gate: remote sdks 8.0.425, 10.0.100",
        "gate: remote boot 2026-10-10T08:00:00.0000000Z",
    ]);
    assert_eq!(sdks_of(&preflight), Some(vec!["8.0.425".to_owned(), "10.0.100".to_owned()]));
    assert_eq!(
        sdks_of(&lines(&["gate: remote sdks 9.0.300,10.0.100"])),
        Some(vec!["9.0.300".to_owned(), "10.0.100".to_owned()])
    );
    assert_eq!(
        sdks_of(&lines(&["gate: remote sdks none"])),
        Some(Vec::new()),
        "a builder with no dotnet lists none"
    );
    assert_eq!(sdks_of(&lines(&["gate: remote version 0.1.0"])), None, "no SDK line skips the check");
    assert_eq!(
        sdks_of(&lines(&["gate: remote could not read the SDK list: access denied"])),
        None,
        "the box could not read it"
    );
    assert_eq!(sdks_of(&lines(&["gate: remote sdks  "])), None, "an SDK line with no list");
}
