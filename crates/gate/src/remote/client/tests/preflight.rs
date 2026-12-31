//! The preflight, the retries, and the refusals of a version, an install or a work root.

use super::*;

/// A box slots line of a builder with two slots, slot 0 held by a hold.
fn box_slots_line() -> String {
    BoxSlots {
        now: "2026-10-28T12:00:04Z".to_owned(),
        count: Some(2),
        count_problem: None,
        unreadable: 0,
        more: 0,
        holders: vec![Holder {
            slot: 0,
            claim: Claim::Hold(HoldClaim {
                holder: "github-actions app ci/test run 7".to_owned(),
                ceiling: 600,
                pid: 42,
                started: "2026-10-28T11:00:00Z".to_owned(),
            }),
        }],
    }
    .line()
}

/// A preflight's lines holding [`box_slots_line`] among others.
fn lines_with_box_slots() -> Vec<String> {
    vec![
        format!("{VERSION_PREFIX}{}", build_version()),
        "gate: remote boot 2026-10-28T08:00:00Z".to_owned(),
        box_slots_line(),
    ]
}

/// The box slots cache of `host` in a fresh state root of the test `name`, none there yet.
fn box_slots_cache(name: &str) -> PathBuf {
    let state = crate::test_support::temp_dir().join(format!("gate-client-box-slots-{name}-{}", std::process::id()));
    if state.exists() {
        fs::remove_dir_all(&state).expect("an earlier run's folder is removed");
    }
    v1::box_slots_path(&state, None)
}

/// What [`box_slots_kept`] returns with no problem to say.
const NOTHING_SAID: Vec<String> = Vec::new();

/// The record a cache holds.
fn cached(path: &Path) -> v1::BoxSlotsRecord {
    v1::box_slots(&fs::read(path).expect("the cache was written")).expect("the cache reads")
}

#[test]
fn a_passing_preflight_that_says_its_box_slots_caches_them_with_the_time_it_read_them() {
    let path = box_slots_cache("passed");
    let at: Timestamp = "2026-10-28T12:00:05Z".parse().expect("a time");

    assert_eq!(box_slots_kept(&lines_with_box_slots(), &Ok(()), &path, at), NOTHING_SAID);

    let record = cached(&path);
    assert_eq!(record.at, at);
    assert_eq!(record.now, "2026-10-28T12:00:04Z");
    assert_eq!(record.count, Some(2));
    assert_eq!(
        record.holders,
        [v1::BoxSlotHolder::Hold {
            slot: 0,
            holder: "github-actions app ci/test run 7".to_owned(),
            ceiling: 600,
            builder_pid: 42,
            started: "2026-10-28T11:00:00Z".to_owned(),
        }]
    );
}

#[test]
fn a_full_refusal_that_says_its_box_slots_caches_them() {
    let path = box_slots_cache("full");
    let at: Timestamp = "2026-10-28T12:00:05Z".parse().expect("a time");
    let full = Err((None, End::Refused(FallbackReason::Full)));

    assert_eq!(box_slots_kept(&lines_with_box_slots(), &full, &path, at), NOTHING_SAID);

    assert_eq!(cached(&path).holders.len(), 1);
}

#[test]
fn a_version_refusal_leaves_the_cache_as_it_was() {
    let path = box_slots_cache("version");
    let version = Err((Some("gate: not routed".to_owned()), End::Refused(FallbackReason::Version)));

    assert_eq!(
        box_slots_kept(&lines_with_box_slots(), &version, &path, Timestamp::UNIX_EPOCH),
        NOTHING_SAID
    );
    assert!(!path.exists(), "a version refusal caches nothing");
    stale_cache(&path);
    let without = vec![format!("{VERSION_PREFIX}{}", build_version())];
    let root = Err((Some("gate: not routed: root".to_owned()), End::Refused(FallbackReason::Root)));
    assert_eq!(box_slots_kept(&without, &root, &path, Timestamp::UNIX_EPOCH), NOTHING_SAID);
    assert!(path.exists(), "a refusal other than full, by a box of this build, removes nothing");
}

#[test]
fn a_full_refusal_from_a_box_of_another_build_caches_nothing() {
    let path = box_slots_cache("other-build");
    let lines = vec![format!("{VERSION_PREFIX}0.0.0-another-build"), box_slots_line()];
    let full = Err((None, End::Refused(FallbackReason::Full)));

    assert_eq!(box_slots_kept(&lines, &full, &path, Timestamp::UNIX_EPOCH), NOTHING_SAID);

    assert!(!path.exists(), "a box of another build caches nothing");
}

/// Writes a cache at `path`, as an earlier preflight left it.
fn stale_cache(path: &Path) {
    let slots = BoxSlots::of_line(&box_slots_line()).expect("the line reads");
    v1::write_box_slots(path, &v1::BoxSlotsRecord::read_at(Timestamp::UNIX_EPOCH, &slots)).expect("the cache can be written");
}

#[test]
fn a_passing_preflight_with_no_box_slots_line_removes_the_cache() {
    let path = box_slots_cache("no-line");
    stale_cache(&path);
    let without = vec![format!("{VERSION_PREFIX}{}", build_version())];

    assert_eq!(box_slots_kept(&without, &Ok(()), &path, Timestamp::UNIX_EPOCH), NOTHING_SAID);

    assert!(!path.exists(), "the stale cache is removed");
    assert_eq!(
        box_slots_kept(&without, &Ok(()), &path, Timestamp::UNIX_EPOCH),
        NOTHING_SAID,
        "none there is no problem"
    );
}

#[test]
fn a_malformed_box_slots_line_removes_the_cache_and_is_said() {
    let path = box_slots_cache("malformed");
    stale_cache(&path);
    let lines = vec![
        format!("{VERSION_PREFIX}{}", build_version()),
        r#"gate: remote box slots {"v":2,"now":"t","count":1,"holders":[]}"#.to_owned(),
    ];

    let said = box_slots_kept(&lines, &Ok(()), &path, Timestamp::UNIX_EPOCH);

    assert_eq!(said, ["ignored a malformed box slots line: its v is not 1"]);
    assert!(!path.exists(), "the stale cache is removed");
}

#[test]
fn a_box_slots_cache_that_cannot_be_written_is_said() {
    let path = box_slots_cache("unwritable");
    let remote = path.parent().expect("the cache has a folder");
    fs::create_dir_all(remote).expect("the remote folder can be made");
    fs::create_dir(&path).expect("a folder stands at the cache's name");

    let said = box_slots_kept(&lines_with_box_slots(), &Ok(()), &path, Timestamp::UNIX_EPOCH);

    let cannot = format!("cannot write the box slots cache {}: ", escaped(&path.display().to_string()));
    assert!(matches!(said.as_slice(), [line] if line.starts_with(&cannot)), "{said:?}");
    assert!(path.is_dir(), "what stood there is left");
}

#[test]
fn a_ctrl_c_ends_the_retry_pause_at_once() {
    assert!(matches!(paused(LONG, Some(raised())), Err(End::Interrupted)));
    assert!(paused(Duration::from_millis(1), None).is_ok(), "no interrupt: the pause runs out");
}

#[test]
fn a_ctrl_c_after_a_banner_drop_makes_no_retry() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = Local::new(r"local:C:\builder", None).expect("a local transport");
    let mut attempt = attempt(&call, &transport);
    let mut made = 0;

    let ended = attempt.with_retry(SSH_FAILED, |_| {
        made += 1;
        Ok(ended_with(SSH_FAILED, "Connection timed out during banner exchange"))
    });

    assert!(matches!(ended, Err(End::Interrupted)));
    assert_eq!(made, 1, "the call is not made again");
    assert!(!log.exists(), "no retry line is said");
}

#[test]
fn a_ctrl_c_before_the_preflight_the_push_or_the_run_call_ends_the_attempt_as_an_interrupt() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = Local::new(r"local:C:\builder", None).expect("a local transport");
    let mut attempt = attempt(&call, &transport);
    let snapshot = Snapshot {
        commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        bridge: None,
        objects: PathBuf::from(r"C:\app\.git\objects"),
        head: None,
        base: None,
    };
    let location = Location::under(
        &Profile::new("builder", BuilderOs::Windows, r"C:\builder"),
        "app",
        "app-1a2b3c4d",
        "0123456789ab",
    );

    assert!(matches!(attempt.preflight(&location, &[], &[]), Err(End::Interrupted)), "the preflight");
    let repos = attempt.repos();
    let push = Push {
        at: 0,
        repo: &repos[0],
        snapshot: &snapshot,
        created: false,
    };
    let watch = Watch::Setup(attempt.limits_for("push"));
    assert!(matches!(attempt.push(&push, watch), Err(End::Interrupted)), "the push");
    assert!(
        matches!(attempt.run_call(&location, &payload::input("e30=", None), NONCE), Err(End::Interrupted)),
        "the run call"
    );
    let outcome = attempt.outcome(End::Interrupted);
    assert_eq!(outcome.status, i64::from(CONTROL_C_EXIT.cast_signed()), "{outcome:?}");
    assert!(outcome.lines.is_empty(), "an interrupt says no failure line: {outcome:?}");
    assert_eq!(outcome.fallback(), None, "an interrupt is no fallback");
    assert!(!log.exists(), "nothing is said");
}

#[test]
fn a_call_dropped_before_the_banner_through_a_builder_stall_is_made_again_until_it_is_answered() {
    let log = unwritten_log();
    let mut given = call(&log);
    given.interrupt = None;
    let transport = Local::new(r"local:C:\builder", None).expect("a local transport");
    let mut attempt = attempt(&given, &transport);
    attempt.pause = Duration::ZERO;
    let mut made = 0;

    let retried = attempt.with_retry(SSH_FAILED, |_| {
        made += 1;
        Ok(if made < 3 {
            ended_with(SSH_FAILED, "Connection timed out during banner exchange")
        } else {
            ended_with(0, "the command's line")
        })
    });

    let (called, again) = retried.expect("a call that ends without an interrupt");
    assert_eq!(made, 3, "the builder's ssh answered the third call");
    assert_eq!(called.status, 0, "the answered call is the one returned");
    assert_eq!(called.first_error.as_deref(), Some("the command's line"));
    assert!(!again, "the call that counts did not fail before the banner");
}

#[test]
fn a_call_that_never_passes_the_banner_is_made_four_times_and_flagged() {
    let log = crate::test_support::temp_dir().join(format!("gate-client-banner-never-{}.log", std::process::id()));
    let mut given = call(&log);
    given.interrupt = None;
    let transport = Local::new(r"local:C:\builder", None).expect("a local transport");
    let mut attempt = attempt(&given, &transport);
    attempt.pause = Duration::ZERO;
    let mut made = 0;

    let retried = attempt.with_retry(SSH_FAILED, |_| {
        made += 1;
        Ok(ended_with(SSH_FAILED, "Connection timed out during banner exchange"))
    });

    let (called, again) = retried.expect("a call that ends without an interrupt");
    assert_eq!(made, 1 + PRE_BANNER_RETRIES, "the call and its retries");
    assert!(again, "the last call failed before the banner too");
    assert_eq!(called.status, SSH_FAILED);
    let said = crate::remote::log_texts(&log);
    let want = [
        "gate: builder did not answer the ssh banner; trying again (1 of 3)",
        "gate: builder did not answer the ssh banner; trying again (2 of 3)",
        "gate: builder did not answer the ssh banner; trying again (3 of 3)",
    ];
    assert_eq!(said.lines().collect::<Vec<_>>(), want, "{said}");
    std::fs::remove_file(&log).expect("the log can be removed");
}

#[test]
fn a_sync_back_git_call_dropped_before_the_banner_is_made_again_until_its_retries_run_out() {
    // The local transport runs git against a bare repository path, never through the ssh stand-in, so the only way
    // to reach the sync-back's retry is the decision itself, as a call that failed before the banner.
    let log = crate::test_support::temp_dir().join(format!("gate-client-sync-back-retry-{}.log", std::process::id()));
    let mut given = call(&log);
    given.interrupt = None;
    let transport = Local::new(r"local:C:\builder", None).expect("a local transport");
    let mut attempt = attempt(&given, &transport);
    attempt.pause = Duration::ZERO;
    let mut made = 0;

    let retried = attempt.with_retry(GIT_SSH_FAILED, |_| {
        made += 1;
        Ok(ended_with(
            GIT_SSH_FAILED,
            "kex_exchange_identification: Connection closed by remote host",
        ))
    });

    let (called, again) = retried.expect("a call that ends without an interrupt");
    assert_eq!(made, 1 + PRE_BANNER_RETRIES, "the git call and its retries");
    assert!(again, "the last call failed before the banner too");
    assert_eq!(called.status, GIT_SSH_FAILED);
    let said = std::fs::read_to_string(&log).expect("the retry lines were written");
    let retries = said.matches("gate: builder did not answer the ssh banner; trying again (").count();
    assert_eq!(retries, PRE_BANNER_RETRIES, "{said}");
    assert!(said.contains("(3 of 3)"), "the last retry is said: {said}");
    std::fs::remove_file(&log).expect("the log can be removed");
}

/// A fetch that failed as if before the banner but whose job wrote more than 1 MiB is not made again, so a builder
/// cannot buy a second fetch of a fresh count: ssh's own failure writes one line.
#[test]
fn a_call_whose_job_wrote_more_than_1_mib_is_not_made_again_after_a_failure_before_the_banner() {
    const MIB: u64 = 1 << 20;
    let log = crate::test_support::temp_dir().join(format!("gate-client-retry-written-{}.log", std::process::id()));
    let mut given = call(&log);
    given.interrupt = None;
    let transport = Local::new(r"local:C:\builder", None).expect("a local transport");
    let mut attempt = attempt(&given, &transport);
    attempt.pause = Duration::ZERO;
    for (written, times) in [(Some(MIB + 1), 1), (Some(MIB), 1 + PRE_BANNER_RETRIES), (None, 1 + PRE_BANNER_RETRIES)] {
        let mut made = 0;
        let retried = attempt.with_retry(GIT_SSH_FAILED, |_| {
            made += 1;
            Ok(Called {
                written,
                ..ended_with(GIT_SSH_FAILED, "kex_exchange_identification: Connection closed by remote host")
            })
        });
        let (called, _) = retried.expect("a call that ends without an interrupt");
        assert_eq!(made, times, "{written:?}");
        assert_eq!(called.status, GIT_SSH_FAILED);
    }
    std::fs::remove_file(&log).expect("the log can be removed");
}

#[test]
fn the_box_s_protocol_lines_name_the_run_s_nonce() {
    assert_eq!(busy_line("app-1a2b3c4d"), "gate: remote work folder app-1a2b3c4d is busy");
    assert_eq!(started_line(NONCE), format!("gate-remote-started: {NONCE}"));
    assert_eq!(refused_line(NONCE, Refusal::Busy), format!("gate-remote-refused: {NONCE} busy"));
    assert_eq!(refused_line(NONCE, Refusal::Tools), format!("gate-remote-refused: {NONCE} tools"));
}

#[test]
fn refused_line_names_desktop() {
    assert_eq!(refused_line(NONCE, Refusal::Desktop), format!("gate-remote-refused: {NONCE} desktop"));
}

#[test]
fn a_desktop_refusal_ends_the_run_refused_for_the_desktop() {
    let tag = refused_line(NONCE, Refusal::Desktop);
    let (called, said) = run_call_said("", &format!("{tag}\n"), "desktop-refusal");

    assert_eq!(called.refusal(), Some(FallbackReason::Desktop), "{said:?}");
    assert!(matches!(status_end(&called, 0..0), End::Refused(FallbackReason::Desktop)), "{said:?}");
}

#[test]
fn a_lock_refusal_ends_the_call_refused_for_the_lock() {
    let tag = refused_line(NONCE, Refusal::Lock);
    let (called, said) = run_call_said("", &format!("{tag}\n"), "lock-refusal");

    assert_eq!(called.refusal(), Some(FallbackReason::Lock), "{said:?}");
    assert!(matches!(status_end(&called, 0..0), End::Refused(FallbackReason::Lock)), "{said:?}");
}

#[test]
fn a_progress_line_is_what_its_last_update_shows() {
    assert_eq!(
        last_update("Writing objects:  50% (1/2)\rWriting objects: 100% (2/2), 1 KiB | 1 KiB/s, done."),
        "Writing objects: 100% (2/2), 1 KiB | 1 KiB/s, done."
    );
    assert_eq!(last_update("To C:\\builder\\app.git"), "To C:\\builder\\app.git", "a line with no update");
}

#[test]
fn a_builder_of_another_version_or_none_is_refused() {
    let preflight = lines(&[
        "gate: remote created D:\\gate-remote\\app.git",
        "gate: remote version 0.1.0",
        "gate: remote boot 2026-10-10T08:00:00.0000000Z",
    ]);
    assert_eq!(their_version(&preflight), Some("0.1.0"));
    assert_eq!(version_refusal("builder", Some("0.1.0"), "0.1.0"), None, "the same version");
    assert_eq!(
        version_refusal("builder", Some("0.2.0"), "0.1.0"),
        Some("gate: not routed: builder runs gate 0.2.0, this PC 0.1.0; run gate push".to_owned())
    );
    assert_eq!(their_version(&lines(&["gate: remote boot x"])), None);
    assert_eq!(
        version_refusal("builder", None, "0.1.0"),
        Some("gate: not routed: builder runs gate unknown, this PC 0.1.0; run gate push".to_owned())
    );
}

#[test]
fn a_bare_holding_a_bidi_mark_reads_as_created_from_its_escaped_line() {
    let bare = "D:\\gate-remote\\a\u{202e}b.git";
    let said = lines(&[&created_line(bare), "gate: remote version 0.1.0"]);
    let created: Vec<String> = created_of(&said).map(str::to_owned).collect();
    assert!(said_created(&created, bare), "the box's escaped line names the bare: {created:?}");
    assert!(
        said_created(&lines(&[r"D:\gate-remote\app.git"]), r"D:\gate-remote\app.git"),
        "a plain bare"
    );
    assert!(
        !said_created(&lines(&[r"D:\gate-remote\lib.git"]), r"D:\gate-remote\app.git"),
        "another bare"
    );
}

#[test]
fn a_box_that_refuses_its_own_install_is_not_routed_with_its_why() {
    let not_routed = |why: &str| {
        format!("gate: not routed: builder's gate is not installed where only administrators can change it ({why}); run gate check --builder")
    };
    let why = r"C:\gate\gate.exe is owned by S-1-5-21-1, not SYSTEM";
    let refusal = format!("{INSTALL_UNTRUSTED}{why}");
    let said = [r"gate: remote created D:\gate-remote\app.git", refusal.as_str()];

    assert_eq!(install_refusal("builder", 1, said), Some(not_routed(why)));
    assert_eq!(install_refusal("builder", 2, said), None, "only status 1 is the refusal");
    assert_eq!(
        install_refusal("builder", 1, ["gate: remote failed"]),
        None,
        "another failure keeps its line"
    );
    let control = format!("{INSTALL_UNTRUSTED}a\u{1b}b");
    assert_eq!(
        install_refusal("builder", 1, [control.as_str()]),
        Some(not_routed(r"a\u{1b}b")),
        "the box's why is escaped"
    );
}

#[test]
fn an_install_refusal_counts_only_before_the_start_marker() {
    let refusal = install_untrusted_line("the helper is owned by S-1-5-21-1");
    let (before, _) = run_call_ended("", &format!("{refusal}\n"), 1, "install-before");
    let (after, _) = run_call_ended("", &format!("{}\n{refusal}\n", started_line(NONCE)), 1, "install-after");

    assert!(install_refused("builder", &before).is_some(), "a refusal before the start falls back");
    assert_eq!(
        install_refused("builder", &after),
        None,
        "a command's own line after the start is its output"
    );
}

/// A preflight whose box refused its work root, unsafe or busy, at status 1 and before any start marker is not
/// routed, saying the box's why escaped; any other status, or a line after the marker, is no root refusal.
#[test]
fn a_box_that_refuses_its_work_root_is_not_routed_with_its_why() {
    let unsafe_line = root_unsafe_line(r"D:\gate-remote lets S-1-5-11 add files to it", WORK_ROOT_STEP);
    let busy_line = root_busy_line(r"D:\gate-remote is open in another process; retry when it is closed");
    let (unsafe_root, _) = run_call_ended("", &format!("{unsafe_line}\n"), 1, "root-unsafe");
    let (busy_root, _) = run_call_ended("", &format!("{busy_line}\n"), 1, "root-busy");
    let (other_status, _) = run_call_ended("", &format!("{unsafe_line}\n"), 2, "root-other-status");
    let (after, _) = run_call_ended("", &format!("{}\n{unsafe_line}\n", started_line(NONCE)), 1, "root-after");
    let (control, _) = run_call_ended("", &format!("{ROOT_UNSAFE}a\u{1b}b\n"), 1, "root-control");

    assert_eq!(
        root_refused("builder", &unsafe_root),
        Some(
            "gate: not routed: builder's work root is not locked down: D:\\gate-remote lets S-1-5-11 add files to it; \
             run the installer's \"Gate work root\" step (install-toolchains.ps1 -Only \"Gate work root\")"
                .to_owned()
        )
    );
    assert_eq!(
        root_refused("builder", &busy_root),
        Some(r"gate: not routed: builder's work root is busy: D:\gate-remote is open in another process; retry when it is closed".to_owned())
    );
    assert_eq!(root_refused("builder", &other_status), None, "only status 1 is the refusal");
    assert_eq!(
        root_refused("builder", &after),
        None,
        "a command's own line after the start is its output"
    );
    assert_eq!(
        root_refused("builder", &control),
        Some(r"gate: not routed: builder's work root is not locked down: a\u{1b}b".to_owned()),
        "the box's why is escaped"
    );
}

/// A preflight whose box said both its install refusal and a root refusal falls back for its install, read first.
#[test]
fn the_install_refusal_is_read_before_the_root_refusal() {
    let install = install_untrusted_line("the helper is owned by S-1-5-21-1");
    let root = root_unsafe_line(r"D:\gate-remote is a reparse point", WORK_ROOT_STEP);
    let (both, _) = run_call_ended("", &format!("{root}\n{install}\n"), 1, "root-and-install");
    let (root_alone, _) = run_call_ended("", &format!("{root}\n"), 1, "root-alone");

    assert_eq!(
        preflight_refusal("builder", &both).map(|(_, reason)| reason),
        Some(FallbackReason::Install)
    );
    assert_eq!(
        preflight_refusal("builder", &root_alone).map(|(_, reason)| reason),
        Some(FallbackReason::Root)
    );
}

/// On the run call, the plain line counts only as the call's one line: the box says it so when it refuses before
/// reading the request, and relayed checkout, restore or hook output before the marker cannot forge it.
#[test]
fn relayed_output_before_the_run_s_marker_is_not_an_install_refusal() {
    let refusal = install_untrusted_line("the helper is owned by S-1-5-21-1");
    let (alone, _) = run_call_ended("", &format!("{refusal}\n"), 1, "install-alone");
    let (relayed, _) = run_call_ended("Restored app.csproj\n", &format!("{refusal}\n"), 1, "install-relayed");
    let (relayed_last, _) = run_call_ended("", &format!("{refusal}\ngate: remote checkout failed\n"), 1, "install-relayed-last");

    assert!(run_install_refused("builder", &alone).is_some(), "the tripwire's one line falls back");
    assert_eq!(run_install_refused("builder", &relayed), None, "a line with other output is relayed");
    assert_eq!(run_install_refused("builder", &relayed_last), None, "a line the box followed is relayed");
    assert!(
        install_refused("builder", &relayed).is_some(),
        "a preflight or inputs call reads any of its lines"
    );
}

/// The box's refusal tag for its install, bound to the run's nonce, is the run's `install` refusal at its 75, and
/// the client points at `gate check --builder` just as it does for the plain refusal.
#[test]
fn the_run_s_install_tag_is_an_install_refusal() {
    let tag = refused_line(NONCE, Refusal::Install);
    assert_eq!(tag, format!("gate-remote-refused: {NONCE} install"));
    let why = "the helper is owned by S-1-5-21-1";
    let line = install_untrusted_line(why);
    let (called, _) = run_call_said("", &format!("{tag}\n{line}\n"), "install-tag");

    assert_eq!(called.refusal(), Some(FallbackReason::Install));
    assert!(matches!(status_end(&called, 0..0), End::Refused(FallbackReason::Install)));
    assert_eq!(
        install_tag_refusal("builder", called.lines.iter().chain(&called.last_error).map(String::as_str)),
        Some(format!(
            "gate: not routed: builder's gate is not installed where only administrators can change it ({why}); run gate check --builder"
        ))
    );
}

#[test]
fn a_builder_s_why_is_cut_to_the_failure_bytes() {
    let long = format!("{INSTALL_UNTRUSTED}{}", "x".repeat(git::FAILURE_BYTES + 10));
    assert_eq!(install_why(1, [long.as_str()]).map(str::len), Some(git::FAILURE_BYTES));
}

#[test]
fn a_ctrl_c_by_the_time_the_run_call_refused_its_install_ends_the_run_interrupted() {
    let log = unwritten_log();
    let call = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let line = install_untrusted_line("the helper is owned by S-1-5-21-1");

    let ended = attempt.run_call_made(&location(), Limits::for_tests(), |_| Ok(ended_with(1, &line)));

    assert!(
        matches!(ended, Err(End::Interrupted)),
        "an interrupt, not the install fallback: {ended:?}"
    );
    assert!(
        !stopped(&attempt),
        "a refused install started nothing, so nothing is stopped: {:?}",
        attempt.lines
    );
}

#[test]
fn a_routed_run_on_a_macos_builder_with_a_user_tool_says_it_gets_none() {
    assert_eq!(
        super::missing_copy_line("mac-1", "~/.claude/tools/t", BuilderOs::Macos),
        "gate: not routed: mac-1 is a macOS builder, which gets no user tools from gate push"
    );
    assert_eq!(
        super::missing_copy_line("win-1", "~/.claude/tools/t", BuilderOs::Windows),
        "gate: not routed: win-1 has no copy of ~/.claude/tools/t; run gate push"
    );
}
