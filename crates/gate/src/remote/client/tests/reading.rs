//! A call's clocks, and what is read from the builder's lines and statuses.

use super::*;

#[test]
fn a_reader_s_problem_fails_a_call_that_ended_on_its_own() {
    let mut heard = Heard::default();
    heard.failed("cannot say a line: the pipe is closed".to_owned());
    let failed = called_of(CallEnd::Exited(0), Raised::default(), heard);
    assert!(
        matches!(&failed, Err(Unfinished::Failed(why)) if why == "cannot say a line: the pipe is closed"),
        "{:?}",
        failed.err()
    );
    let cut = called_of(
        CallEnd::Exited(0),
        Raised {
            too_long: true,
            ..Raised::default()
        },
        Heard::default(),
    )
    .expect("a cut call");
    assert_eq!(
        (cut.status, cut.cut),
        (124, Some(Cut::TooLong)),
        "a line past the cap seen after the exit"
    );
}

#[test]
fn a_fetch_ends_at_the_stall_window_or_its_transfer_ceiling_from_its_own_start_never_at_the_command_s() {
    let second = Duration::from_secs(1);
    let started = Instant::now();
    let limits = Limits {
        started,
        stall: 10 * second,
        command: 60 * second,
        backstop: 360 * second,
        transfer: 90 * second,
        bound: 30 * second,
        transfer_from: None,
    };
    let begun = started + 40 * second;
    let fetch = Watch::Fetch(limits, None);
    assert_eq!(
        fetch.cut(started + 60 * second, begun, 9 * second, Raised::default(), None),
        None,
        "the command's ceiling, counted from the run's start, does not cut a fetch"
    );
    assert_eq!(
        fetch.cut(begun + 89 * second, begun, 9 * second, Raised::default(), None),
        None,
        "neither yet"
    );
    assert_eq!(
        fetch.cut(started + 50 * second, begun, 10 * second, Raised::default(), None),
        Some(Cut::Silent(10 * second)),
        "silent for the stall window"
    );
    assert_eq!(
        fetch.cut(begun + 90 * second, begun, second, Raised::default(), None),
        Some(Cut::Ceiling(90 * second)),
        "a live fetch at its transfer ceiling, counted from its own start"
    );
    assert_eq!(
        fetch.cut(
            started + 41 * second,
            begun,
            Duration::ZERO,
            Raised {
                too_long: true,
                ..Raised::default()
            },
            None
        ),
        Some(Cut::TooLong)
    );
    assert_eq!(
        Watch::Run(limits).cut(begun + 60 * second, begun, second, Raised::default(), None),
        None,
        "the box counts the command's ceiling, so the run call is not cut at it"
    );
    assert_eq!(
        Watch::Run(limits).cut(started + 360 * second, begun, second, Raised::default(), None),
        None,
        "the backstop does not count the time before the run call"
    );
    assert_eq!(
        Watch::Run(limits).cut(begun + 360 * second, begun, second, Raised::default(), None),
        Some(Cut::Watchdog(Kill::Backstop)),
        "the run call at its backstop, counted from its own start"
    );
    assert_eq!(
        Watch::Setup(limits).cut(started + 60 * second, begun, second, Raised::default(), None),
        None,
        "a setup call is not cut at the command's ceiling"
    );
    assert_eq!(
        Watch::Setup(limits).cut(started + 90 * second, begun, second, Raised::default(), None),
        Some(Cut::Ceiling(90 * second)),
        "a setup call at the transfer ceiling, counted from the attempt's start"
    );
    assert_eq!(
        Watch::Setup(limits).cut(started + second, begun, 10 * second, Raised::default(), None),
        Some(Cut::Watchdog(Kill::Stalled)),
        "a silent setup call stalls"
    );
    assert_eq!(
        Watch::Deadline(5 * second).cut(begun + 5 * second, begun, Duration::ZERO, Raised::default(), None),
        Some(Cut::Late(5 * second)),
        "a deadline counts from the call's own start"
    );
    assert_eq!(
        Watch::Deadline(5 * second).cut(begun + 4 * second, begun, Duration::ZERO, Raised::default(), None),
        None
    );
}

#[test]
fn a_run_call_s_clocks_wait_for_the_seam_s_line_and_then_count_from_it() {
    let second = Duration::from_secs(1);
    let begun = Instant::now();
    let limits = Limits {
        started: begun,
        stall: 10 * second,
        command: 60 * second,
        backstop: 360 * second,
        transfer: 90 * second,
        bound: 30 * second,
        transfer_from: None,
    };
    let cut = |opens: Opens, now: Instant, silent: Duration, raised: Raised| {
        let (from, idle) = opens.clocks(now, begun, silent);
        Watch::Run(limits).cut(now, from, idle, raised, None)
    };
    let none = Raised::default();
    let too_long = Raised {
        too_long: true,
        ..Raised::default()
    };
    for seconds in [0, 10, 360, 100_000] {
        let silent = seconds * second;
        assert_eq!(
            cut(Opens::NotYet, begun + silent, silent, none),
            None,
            "no clock cuts before the line: {seconds} s"
        );
    }
    assert_eq!(
        cut(Opens::NotYet, begun + second, second, too_long),
        Some(Cut::TooLong),
        "a raised cut waits for no line"
    );
    let line = begun + 1000 * second;
    assert_eq!(
        cut(Opens::At(line), line + 9 * second, 9 * second, none),
        None,
        "not yet silent for the window"
    );
    assert_eq!(
        cut(Opens::At(line), line + 10 * second, 10 * second, none),
        Some(Cut::Watchdog(Kill::Stalled)),
        "silent for the stall window after the line"
    );
    assert_eq!(
        cut(Opens::At(line), line + 359 * second, second, none),
        None,
        "the backstop does not count the time before the line"
    );
    assert_eq!(
        cut(Opens::At(line), line + 360 * second, second, none),
        Some(Cut::Watchdog(Kill::Backstop)),
        "the backstop counts from the line"
    );
    assert_eq!(
        cut(Opens::AtStart, begun + 360 * second, second, none),
        Some(Cut::Watchdog(Kill::Backstop)),
        "without the seam the backstop counts from the call's start"
    );
}

#[test]
fn a_capped_fetch_is_cut_once_it_wrote_more_than_its_cap_and_an_uncapped_one_never_for_its_bytes() {
    let second = Duration::from_secs(1);
    let started = Instant::now();
    let limits = Limits {
        started,
        stall: 10 * second,
        command: 60 * second,
        backstop: 360 * second,
        transfer: 60 * second,
        bound: 30 * second,
        transfer_from: None,
    };
    let (now, cap) = (started + second, 262_144);
    let capped = Watch::Fetch(limits, Some(cap));
    assert_eq!(
        capped.cut(now, started, Duration::ZERO, Raised::default(), Some(cap - 1)),
        None,
        "under the cap"
    );
    assert_eq!(
        capped.cut(now, started, Duration::ZERO, Raised::default(), Some(cap)),
        None,
        "at the cap is not over it"
    );
    assert_eq!(
        capped.cut(now, started, Duration::ZERO, Raised::default(), Some(cap + 1)),
        Some(Cut::TooBig(cap)),
        "over the cap"
    );
    assert_eq!(
        capped.cut(now, started, Duration::ZERO, Raised::default(), None),
        None,
        "a count that could not be read cuts nothing"
    );
    assert_eq!(
        capped.cut(now, started, 10 * second, Raised::default(), Some(cap + 1)),
        Some(Cut::TooBig(cap)),
        "its size before its silence"
    );
    assert_eq!(
        capped.cut(
            now,
            started,
            Duration::ZERO,
            Raised {
                too_long: true,
                ..Raised::default()
            },
            Some(cap + 1)
        ),
        Some(Cut::TooLong),
        "a line past the cap first"
    );
    assert_eq!(
        Watch::Fetch(limits, None).cut(now, started, Duration::ZERO, Raised::default(), Some(u64::MAX)),
        None,
        "a fetch with no cap"
    );
    assert_eq!(
        Watch::Run(limits).cut(now, started, Duration::ZERO, Raised::default(), Some(u64::MAX)),
        None,
        "a call that is no fetch"
    );
}

#[test]
fn a_fetch_found_over_its_cap_after_its_exit_is_cut_for_it_unless_a_line_was_too_long() {
    let cap = 262_144;
    let over = called_of(CallEnd::ExitedOver(Cut::TooBig(cap)), Raised::default(), Heard::default()).expect("a cut call");
    assert_eq!((over.status, over.cut), (124, Some(Cut::TooBig(cap))), "the look after the exit");
    let both = called_of(
        CallEnd::ExitedOver(Cut::TooBig(cap)),
        Raised {
            too_long: true,
            ..Raised::default()
        },
        Heard::default(),
    )
    .expect("a cut call");
    assert_eq!((both.status, both.cut), (124, Some(Cut::TooLong)), "a line past the cap wins");
}

/// What a stream of `input` gives a reader of standard error that keeps the lines and caps them when `capped`, its
/// pieces written to the file at `log` when one is given.
fn read_through(input: &[u8], capped: bool, log: Option<&Path>) -> Shared {
    let shared = Shared::new();
    let file = log.map(|path| std::fs::File::create(path).expect("the log can be made"));
    let reading = Reading {
        echo: Echo::LogOnly,
        capped,
        lines: None,
        log_cap: LOG_CAP,
    };
    relay(input, Reader::new(true, reading, file), &shared);
    shared
}

/// `line` as the box stamps and tags its checkout lines.
fn box_stamped(line: &str) -> String {
    stamp::stamped(&stamp::now(), Tag::Gat, line)
}

#[test]
fn a_checkout_line_after_the_start_marker_or_of_another_nonce_is_an_ordinary_line() {
    let start = box_stamped(&checkout_start_line(NONCE));
    let done = box_stamped(&checkout_done_line(NONCE, 1.234));
    let marker = started_line(NONCE);

    let (read, said) = run_call_said("", &format!("{start}\n{done}\n{marker}\n"), "checkout-read");
    let pc_lines = [
        format!("gate: checking out on {CHECKOUT_BUILDER}"),
        format!("gate: checked out on {CHECKOUT_BUILDER} in 1.2 s"),
    ];
    assert_eq!(
        said,
        format!("{}\n", pc_lines.join("\n")),
        "before the marker, the box's lines are hidden and the PC's said in their place"
    );
    let kept: Vec<_> = read.lines.iter().map(|line| stamp::unstamped(line)).collect();
    assert!(kept.iter().all(|line| line.tag == Some(Tag::Gat)), "{:?}", read.lines);
    assert_eq!(
        kept.iter().map(|line| line.text).collect::<Vec<_>>(),
        pc_lines,
        "and the PC's kept as the run's lines, so a run here after a fallback says them"
    );

    let prefix = checkout_prefix(NONCE);
    let ordinary = [
        ("checkout-after-marker", start.clone(), true),
        ("checkout-done-after-marker", done.clone(), true),
        (
            "checkout-other-nonce",
            box_stamped(&checkout_start_line("fedcba9876543210fedcba9876543210")),
            false,
        ),
        ("checkout-done-no-seconds", box_stamped(&format!("{prefix}done")), false),
        ("checkout-done-negative", box_stamped(&format!("{prefix}done -1.000")), false),
        ("checkout-done-not-a-number", box_stamped(&format!("{prefix}done NaN")), false),
        ("checkout-done-extra-word", box_stamped(&format!("{prefix}done 1.000 more")), false),
        ("checkout-start-extra-word", box_stamped(&format!("{prefix}start now")), false),
        ("checkout-other-word", box_stamped(&format!("{prefix}begin")), false),
    ];
    for (name, line, after_marker) in ordinary {
        let stderr = if after_marker {
            format!("{marker}\n{line}\n")
        } else {
            format!("{line}\n")
        };
        let (read, said) = run_call_said("", &stderr, name);
        let text = stamp::unstamped(&line).text.to_owned();
        assert_eq!(said, format!("{text}\n"), "{name}: passed on as it came, and no PC line said");
        assert_eq!(read.lines, std::slice::from_ref(&text), "{name}: kept as any line");
    }
}

#[test]
fn a_refusal_is_read_from_this_run_s_tag_on_standard_error_alone() {
    let busy = busy_line("app-1a2b3c4d");
    let tools = "gate: remote work folder app-1a2b3c4d could not restore its dotnet tools";
    let busy_tag = refused_line(NONCE, Refusal::Busy);
    let tools_tag = refused_line(NONCE, Refusal::Tools);
    let marker = started_line(NONCE);
    let other = refused_line("fedcba9876543210fedcba9876543210", Refusal::Busy);
    let full_tag = refused_line(NONCE, Refusal::Full);
    let full = gate_wire::slots::full_line(2, 2);
    let tagged = |refusal, line: &str| format!("{}\n{line}\n", refused_line(NONCE, refusal));
    let going = tagged(Refusal::Going, &gate_wire::slots::going_line(&["repo".to_owned()]));
    let uncounted = tagged(Refusal::Uncounted, gate_wire::slots::UNCOUNTED_LINE);
    let measuring = tagged(Refusal::Critical, "gate: remote builder is held for a measuring run of repo since now");
    let cases: [(&str, String, String, Option<FallbackReason>); 14] = [
        ("critical", String::new(), measuring, Some(FallbackReason::Critical)),
        ("going", String::new(), going, Some(FallbackReason::Going)),
        ("uncounted", String::new(), uncounted, Some(FallbackReason::Uncounted)),
        ("busy", String::new(), format!("{busy_tag}\n{busy}\n"), Some(FallbackReason::Busy)),
        ("full", String::new(), format!("{full_tag}\n{full}\n"), Some(FallbackReason::Full)),
        (
            "busy-crlf",
            String::new(),
            format!("{busy_tag}\r\n{busy}\r\n"),
            Some(FallbackReason::Busy),
        ),
        ("after-marker-crlf", String::new(), format!("{marker}\r\n{busy_tag}\r\n{busy}\r\n"), None),
        ("tools", String::new(), format!("{tools_tag}\n{tools}\n"), Some(FallbackReason::Tools)),
        ("untagged-busy", String::new(), format!("{busy}\n"), None),
        ("untagged-tools", String::new(), format!("{tools}\n"), None),
        ("stdout", format!("{busy_tag}\n"), format!("{busy}\n"), None),
        ("other-nonce", String::new(), format!("{other}\n{busy}\n"), None),
        ("after-marker", String::new(), format!("{marker}\n{busy_tag}\n{busy}\n"), None),
        ("padded", String::new(), format!("{busy_tag} \n{busy}\n"), None),
    ];
    for (name, stdout, stderr, refused) in cases {
        let (called, _) = run_call_said(&stdout, &stderr, name);
        assert_eq!(called.refusal(), refused, "{name}");
    }
}

#[test]
fn the_start_marker_and_the_refusal_tags_are_kept_out_of_the_log_and_the_lines() {
    let busy = busy_line("app-1a2b3c4d");
    let busy_tag = refused_line(NONCE, Refusal::Busy);
    let marker = started_line(NONCE);

    let (refused, said) = run_call_said("", &format!("{busy_tag}\n{busy}\n"), "hidden-tag");
    assert_eq!(said, format!("{busy}\n"), "the tag is not passed on");
    assert_eq!(refused.lines, std::slice::from_ref(&busy), "nor kept");

    let (started, said) = run_call_said("out\n", &format!("{marker}\nerr\n"), "hidden-marker");
    assert!(started.started, "the marker is heard");
    assert_eq!(said.lines().collect::<Vec<_>>().len(), 2, "{said:?}");
    assert!(!said.contains("gate-remote-started"), "the marker is not passed on: {said:?}");
    assert!(!started.lines.contains(&marker), "nor kept: {:?}", started.lines);

    let (crlf, said) = run_call_said("", &format!("{marker}\r\n"), "hidden-marker-crlf");
    assert!(crlf.started, "a marker ended CR LF is heard");
    assert_eq!(said, "", "and not passed on");

    let other = started_line("fedcba9876543210fedcba9876543210");
    let (another, said) = run_call_said("", &format!("{other}\n"), "another-marker");
    assert!(!another.started, "another run's marker is a line like any other");
    assert_eq!(said, format!("{other}\n"), "and is passed on");
}

/// The box's `drain` refusal of the call whose nonce is [`NONCE`], as `boxside::drain::admission_said` says it: the
/// tag, then the place and barrier lines of `boxside::drain::refused_lines`.
fn drain_refusal(place: &str, barrier: &str) -> String {
    format!(
        "{}\ngate: drain place {place}\ngate: drain barrier {barrier}\n",
        refused_line(NONCE, Refusal::Drain)
    )
}

#[test]
fn a_drain_tag_is_never_a_fallback_reason() {
    let (called, _) = run_call_said("", &drain_refusal("2", "100 1900"), "drain-tag");
    assert_eq!(called.refusal(), None, "the drain names no fallback reason");
    let drain = Drain {
        place: Some(2),
        raised: 100,
        lapses: 1900,
    };
    assert!(
        matches!(status_end(&called, 0..0), End::Draining(read) if read == drain),
        "a 75 with the tag drains"
    );

    let log = unwritten_log();
    let call = call(&log);
    let transport = Local::new(r"local:C:\builder", None).expect("a local transport");
    let outcome = attempt(&call, &transport).outcome(End::Draining(drain));
    assert_eq!((outcome.status, outcome.reason), (75, None), "{outcome:?}");
    assert_eq!(outcome.fallback(), None, "a drain is no fallback");
    assert_eq!(outcome.draining, Some(drain));
    assert!(!log.exists(), "nothing is said");

    let (unplaced, _) = run_call_said("", &drain_refusal("none", "none"), "drain-none");
    assert!(
        matches!(
            status_end(&unplaced, 0..0),
            End::Draining(Drain {
                place: None,
                raised: 0,
                lapses: 0
            })
        ),
        "no place and no barrier"
    );
    let marker = started_line(NONCE);
    let (started, _) = run_call_said("", &format!("{marker}\n{}", drain_refusal("2", "100 1900")), "drain-after-marker");
    assert!(
        matches!(status_end(&started, 0..0), End::Status(75)),
        "a tag after the marker is the command's own line"
    );
}

#[test]
fn the_drain_tag_is_read_before_the_version_refusal() {
    let other = format!("{VERSION_PREFIX}9.9.9\n");
    let (drained, _) = run_call_said(&other, &drain_refusal("1", "100 1900"), "drain-before-version");
    assert!(
        matches!(preflight_ended("builder", r"C:\builder", &drained), Err((None, End::Draining(_)))),
        "a drained builder of another version waits, saying nothing"
    );

    let (passed, _) = run_call_ended(&other, "", 0, "version-without-drain");
    assert!(
        matches!(
            preflight_ended("builder", r"C:\builder", &passed),
            Err((Some(_), End::OtherBuild(Some(ref theirs)))) if theirs == "9.9.9"
        ),
        "without the tag the version is refused"
    );
}

#[test]
fn preflight_ended_carries_the_builder_s_version_when_this_pc_refuses_it() {
    let other = format!("{VERSION_PREFIX}0.0.0-other\n");
    let (passed, _) = run_call_ended(&other, "", 0, "version-carried");
    let ended = preflight_ended("builder", r"C:\builder", &passed);
    assert!(
        matches!(&ended, Err((Some(line), End::OtherBuild(Some(theirs))))
            if theirs == "0.0.0-other" && line.starts_with("gate: not routed: builder runs gate 0.0.0-other, this PC ")),
        "this PC's own compare carries the builder's version: {ended:?}"
    );

    let (no_box, _) = run_call_ended("", "", super::USAGE, "version-no-box");
    let ended = preflight_ended("builder", r"C:\builder", &no_box);
    assert!(
        matches!(&ended, Err((Some(_), End::Refused(FallbackReason::Version)))),
        "a builder with no gate box is refused for its version, carrying none: {ended:?}"
    );
}

#[test]
fn a_preflight_at_usage_names_the_box_s_reason_when_the_box_refused_the_request() {
    let not_taken = |why: &str| format!("gate: not routed: builder's gate box did not take this run (preflight status 2): {why}");
    let no_box = "gate: not routed: builder has no gate box that takes this run (preflight status 2)";
    let failed = r"gate: preparing C:\builder on builder failed (status 1)";
    // Cut at its end, so the reason at its start stays.
    let long = format!("gate: box payload Key is not a work-folder key: {}", "a".repeat(5000));
    let cases = [
        (
            "gate: the box request is missing on standard input",
            2,
            not_taken("the box request is missing on standard input"),
        ),
        (
            "gate: box payload Critical is not true or false",
            2,
            not_taken("box payload Critical is not true or false"),
        ),
        (
            "2026-10-22T09:31:38.120001-07:00 gat gate: box payload Critical is not true or false",
            2,
            not_taken("box payload Critical is not true or false"),
        ),
        (
            "gate: box payload Key is not a work-folder key: a\u{1b}b",
            2,
            not_taken(r"box payload Key is not a work-folder key: a\u{1b}b"),
        ),
        (
            &long,
            2,
            not_taken(&format!("box payload Key is not a work-folder key: {}", "a".repeat(4096 - 42))),
        ),
        ("usage: gate box preflight ...", 2, no_box.to_owned()),
        ("gate: something else", 2, no_box.to_owned()),
        ("", 2, no_box.to_owned()),
        ("gate: box payload lacks Key", 1, failed.to_owned()),
    ];
    for (row, (said, status, expected)) in cases.into_iter().enumerate() {
        let (called, _) = run_call_ended("", &format!("{said}\n"), status, &format!("version-usage-{row}"));
        let (line, end) = preflight_ended("builder", r"C:\builder", &called).expect_err(said);
        assert_eq!(line.as_deref(), Some(expected.as_str()), "{said:?}");
        let fits = match status {
            super::USAGE => matches!(end, End::Refused(FallbackReason::Version)),
            _ => matches!(end, End::Status(1)),
        };
        assert!(fits, "{said:?}: {end:?}");
    }
}

#[test]
fn a_preflight_refused_full_ends_refused_full_so_the_run_goes_to_the_next_builder() {
    let version = format!("{VERSION_PREFIX}{}\n", gate_wire::build_version());
    let full = format!("{}\n{}\n", refused_line(NONCE, Refusal::Full), gate_wire::slots::full_line(1, 1));
    let (refused, _) = run_call_ended(&version, &full, 75, "preflight-full");
    assert!(
        matches!(
            preflight_ended("builder", r"C:\builder", &refused),
            Err((None, End::Refused(FallbackReason::Full)))
        ),
        "a full builder's preflight is refused for its slots"
    );

    let (failed, _) = run_call_ended(&version, &full, 1, "preflight-full-status-1");
    assert!(
        matches!(preflight_ended("builder", r"C:\builder", &failed), Err((Some(_), End::Status(1)))),
        "the tag counts only with the refusal's status"
    );
}

/// A call cut at its deadline keeping `lines`, as a volume check that ran to [`VOLUME_BOUND`] keeps what it read
/// before the cut.
fn volume_call_cut_by_deadline(lines: &[&str]) -> Called {
    let mut called = Called::exited_for_tests(124);
    called.cut = Some(Cut::Late(VOLUME_BOUND));
    called.lines = lines.iter().map(|line| (*line).to_owned()).collect();
    called
}

#[test]
fn the_volume_verdict_is_read_from_a_cut_call_s_lines() {
    assert_eq!(volume_said(&volume_call_cut_by_deadline(&[VOLUME_STUCK])), Volume::Stuck);
    assert_eq!(volume_said(&volume_call_cut_by_deadline(&[VOLUME_ANSWERS])), Volume::Answers);
    let error = io::Error::from_raw_os_error(3);
    let answered = format!("{VOLUME_ANSWERS} ({error})");
    assert_eq!(volume_said(&volume_call_cut_by_deadline(&[&answered])), Volume::Answers);
    assert_eq!(volume_said(&volume_call_cut_by_deadline(&[])), Volume::Unknown);
}

#[test]
fn a_preflight_at_75_with_an_unreadable_refusal_tag_goes_by_its_version() {
    let tag = format!("gate-remote-refused: {NONCE} newtag\n");
    let other = format!("{VERSION_PREFIX}9.9.9\n");
    let (newer, _) = run_call_ended(&other, &tag, 75, "preflight-newer-tag");
    let ended = preflight_ended("builder", r"C:\builder", &newer);
    assert!(
        matches!(&ended, Err((Some(line), End::OtherBuild(Some(theirs))))
            if theirs == "9.9.9" && line.starts_with("gate: not routed: builder runs gate 9.9.9, this PC ")),
        "another build's unreadable refusal is a version refusal: {ended:?}"
    );

    let same = format!("{VERSION_PREFIX}{}\n", gate_wire::build_version());
    let (mine, _) = run_call_ended(&same, &tag, 75, "preflight-same-tag");
    let ended = preflight_ended("builder", r"C:\builder", &mine);
    assert!(
        matches!(&ended, Err((Some(line), End::Status(75)))
            if line == r"gate: preparing C:\builder on builder failed (status 75)"),
        "this build's unreadable refusal is its failed status: {ended:?}"
    );

    let (none, _) = run_call_ended("", &tag, 75, "preflight-no-version-tag");
    let ended = preflight_ended("builder", r"C:\builder", &none);
    assert!(
        matches!(&ended, Err((Some(line), End::Status(75)))
            if line == r"gate: preparing C:\builder on builder failed (status 75)"),
        "a refusal with no version line stays a failed status: {ended:?}"
    );
}

#[test]
fn the_drain_place_and_barrier_lines_are_kept_out_of_the_log_and_the_lines() {
    let (drained, said) = run_call_said("", &format!("{}after\n", drain_refusal("3", "100 1900")), "drain-hidden");
    assert_eq!(said, "after\n", "neither the tag nor its lines are passed on");
    assert_eq!(drained.lines, ["after"], "nor kept");

    let place = "gate: drain place 3\n";
    let (untagged, said) = run_call_said("", place, "drain-untagged");
    assert_eq!(said, place, "a place line with no tag before it is a line like any other");
    assert_eq!(untagged.lines, ["gate: drain place 3"]);
}

#[test]
fn a_crash_status_the_box_said_whole_outlives_ssh_s_eight_bit_exit() {
    let marker = started_line(NONCE);
    let (called, _) = run_call_ended("", &format!("{marker}\ngate-remote-status: {NONCE} 3221225477\n"), 5, "whole-status");
    let end = status_end(&called, 0..0);
    assert!(matches!(end, End::Status(-1_073_741_819)), "{end:?}");
}

#[test]
fn a_whole_status_of_256_is_a_failure_though_ssh_exited_0() {
    let marker = started_line(NONCE);
    let (called, _) = run_call_ended("", &format!("{marker}\n{}\n", status_line(NONCE, 256)), 0, "whole-256");
    let end = status_end(&called, 0..0);
    assert!(matches!(end, End::Status(256)), "{end:?}");
}

#[test]
fn a_box_that_said_no_whole_status_leaves_ssh_s_code() {
    let marker = started_line(NONCE);
    let (called, _) = run_call_ended("", &format!("{marker}\n"), 5, "whole-none");
    let end = status_end(&called, 0..0);
    assert!(matches!(end, End::Status(5)), "{end:?}");
}

#[test]
fn a_whole_status_whose_low_byte_is_not_ssh_s_code_is_ignored() {
    let marker = started_line(NONCE);
    let (called, _) = run_call_ended("", &format!("{marker}\n{}\n", status_line(NONCE, 3_221_225_477)), 1, "whole-disagrees");
    let end = status_end(&called, 0..0);
    assert!(matches!(end, End::Status(1)), "{end:?}");
}

#[test]
fn a_call_the_pc_cut_keeps_ssh_s_code_whatever_whole_status_was_heard() {
    let marker = started_line(NONCE);
    // 380's low byte is 124, the status a cut call ends with.
    let (mut called, _) = run_call_ended("", &format!("{marker}\n{}\n", status_line(NONCE, 380)), KILLED, "whole-cut");
    called.cut = Some(Cut::TooLong);
    let end = status_end(&called, 0..0);
    assert!(matches!(end, End::Status(124)), "{end:?}");
}

#[test]
fn a_whole_status_with_ssh_s_255_is_still_a_lost_connection() {
    let marker = started_line(NONCE);
    let (called, _) = run_call_ended("", &format!("{marker}\n{}\n", status_line(NONCE, 255)), SSH_FAILED, "whole-255");
    let end = status_end(&called, 0..0);
    assert!(matches!(end, End::Lost(_)), "{end:?}");
}

#[test]
fn a_whole_status_with_ssh_s_75_and_this_run_s_refusal_tag_is_still_that_refusal() {
    let tag = refused_line(NONCE, Refusal::Busy);
    let (called, _) = run_call_ended("", &format!("{tag}\n{}\n", status_line(NONCE, 75)), 75, "whole-75");
    let end = status_end(&called, 0..0);
    assert!(matches!(end, End::Refused(FallbackReason::Busy)), "{end:?}");
}

#[test]
fn the_status_line_is_read_from_this_run_s_line_on_standard_error_alone_with_a_whole_u32() {
    let line = |code: &str| format!("gate-remote-status: {NONCE} {code}\n");
    let cases: [(&str, String, String, Option<u32>); 13] = [
        (
            "whole-read",
            String::new(),
            format!("{}\n", status_line(NONCE, 3_221_225_477)),
            Some(3_221_225_477),
        ),
        ("whole-zero", String::new(), line("0"), Some(0)),
        (
            "whole-last-wins",
            String::new(),
            format!("{}\n{}\n", status_line(NONCE, 1), status_line(NONCE, 256)),
            Some(256),
        ),
        ("whole-stdout", line("5"), String::new(), None),
        (
            "whole-other-nonce",
            String::new(),
            format!("{}\n", status_line("fedcba9876543210fedcba9876543210", 5)),
            None,
        ),
        ("whole-no-nonce", String::new(), "gate-remote-status: 5\n".to_owned(), None),
        ("whole-hex", String::new(), line("0x10"), None),
        ("whole-negative", String::new(), line("-1"), None),
        ("whole-plus", String::new(), line("+5"), None),
        ("whole-overflow", String::new(), line("4294967296"), None),
        ("whole-leading-zero", String::new(), line("007"), None),
        ("whole-empty", String::new(), line(""), None),
        ("whole-padded", String::new(), format!("{} \n", status_line(NONCE, 5)), None),
    ];
    for (name, stdout, stderr, whole) in cases {
        let (called, said) = run_call_said(&stdout, &stderr, name);
        assert_eq!(called.whole, whole, "{name}");
        if whole.is_some() {
            assert_eq!(said, "", "this run's status line is not passed on: {name}");
            assert!(called.lines.is_empty(), "nor kept: {name}");
        } else {
            assert_eq!(said, format!("{stdout}{stderr}"), "any other line is passed on: {name}");
            assert!(!called.lines.is_empty(), "and kept: {name}");
        }
    }
}

#[test]
fn the_adjusted_line_is_read_from_this_run_s_line_on_standard_error_alone_with_finite_seconds() {
    let huge = format!("{}.000", "9".repeat(400));
    let cases: [(&str, String, String, Option<f64>); 9] = [
        ("adjusted", String::new(), format!("{}\n", adjusted_line(NONCE, 72.25)), Some(72.25)),
        (
            "the-last-wins",
            String::new(),
            format!("{}\n{}\n", adjusted_line(NONCE, 1.0), adjusted_line(NONCE, 2.5)),
            Some(2.5),
        ),
        ("stdout", format!("{}\n", adjusted_line(NONCE, 1.0)), String::new(), None),
        (
            "other-nonce",
            String::new(),
            format!("{}\n", adjusted_line("fedcba9876543210fedcba9876543210", 1.0)),
            None,
        ),
        ("no-nonce", String::new(), "gate-remote-adjusted: 1.000\n".to_owned(), None),
        ("two-decimals", String::new(), format!("gate-remote-adjusted: {NONCE} 1.00\n"), None),
        ("negative", String::new(), format!("gate-remote-adjusted: {NONCE} -1.000\n"), None),
        ("infinite", String::new(), format!("gate-remote-adjusted: {NONCE} {huge}\n"), None),
        ("padded", String::new(), format!("{} \n", adjusted_line(NONCE, 1.0)), None),
    ];
    for (name, stdout, stderr, adjusted) in cases {
        let (called, said) = run_call_said(&stdout, &stderr, name);
        assert_eq!(called.adjusted, adjusted, "{name}");
        if adjusted.is_some() {
            assert_eq!(said, "", "this run's adjusted line is not passed on: {name}");
            assert!(called.lines.is_empty(), "nor kept: {name}");
        } else {
            assert_eq!(said, format!("{stdout}{stderr}"), "any other line is passed on: {name}");
        }
    }
}

#[test]
fn the_peak_commit_line_is_read_from_this_run_s_line_on_standard_error_alone_and_the_largest_kept() {
    let line = |bytes: &str| format!("gate-remote-peak-commit: {NONCE} {bytes}\n");
    let cases: [(&str, String, String, Option<u64>); 13] = [
        (
            "peak-read",
            String::new(),
            format!("{}\n", peak_commit_line(NONCE, 268_435_456)),
            Some(268_435_456),
        ),
        ("peak-zero", String::new(), line("0"), Some(0)),
        ("peak-most", String::new(), line("18446744073709551615"), Some(u64::MAX)),
        ("peak-larger-first", String::new(), format!("{}{}", line("900"), line("1000")), Some(1000)),
        ("peak-larger-last", String::new(), format!("{}{}", line("1000"), line("900")), Some(1000)),
        ("peak-stdout", line("5"), String::new(), None),
        (
            "peak-other-nonce",
            String::new(),
            format!("{}\n", peak_commit_line("fedcba9876543210fedcba9876543210", 5)),
            None,
        ),
        ("peak-no-nonce", String::new(), "gate-remote-peak-commit: 5\n".to_owned(), None),
        ("peak-no-digits", String::new(), line(""), None),
        ("peak-negative", String::new(), line("-1"), None),
        ("peak-plus", String::new(), line("+5"), None),
        ("peak-too-large", String::new(), line("18446744073709551616"), None),
        ("peak-padded", String::new(), line("5 "), None),
    ];
    for (name, stdout, stderr, peak) in cases {
        let (called, said) = run_call_said(&stdout, &stderr, name);
        assert_eq!(called.peak_commit, peak, "{name}");
        if peak.is_some() {
            assert_eq!(said, "", "this run's peak commit line is not passed on: {name}");
            assert!(called.lines.is_empty(), "nor kept: {name}");
        } else {
            assert_eq!(said, format!("{stdout}{stderr}"), "any other line is passed on: {name}");
            assert!(!called.lines.is_empty(), "and kept: {name}");
        }
    }
}

#[test]
fn the_cpu_line_is_read_from_this_run_s_line_on_standard_error_alone_and_the_last_kept() {
    let line = |figure: &str| format!("gate-remote-cpu: {NONCE} {figure}\n");
    let used = CpuUsed {
        user: 38_020_000,
        system: 3_260_000,
        processes: 37,
        at_least: false,
    };
    let less = CpuUsed {
        user: 1,
        system: 2,
        processes: 3,
        at_least: true,
    };
    let other = cpu_line("fedcba9876543210fedcba9876543210", &used);
    let cases: [(&str, String, String, Option<CpuUsed>); 10] = [
        ("cpu-read", String::new(), format!("{}\n", cpu_line(NONCE, &used)), Some(used)),
        ("cpu-floor", String::new(), line("1 2 3 least"), Some(less)),
        (
            "cpu-last",
            String::new(),
            format!("{}{}", line("38020000 3260000 37 exact"), line("1 2 3 least")),
            Some(less),
        ),
        ("cpu-stdout", line("1 2 3 exact"), String::new(), None),
        ("cpu-other-nonce", String::new(), format!("{other}\n"), None),
        ("cpu-no-nonce", String::new(), "gate-remote-cpu: 1 2 3 exact\n".to_owned(), None),
        ("cpu-no-word", String::new(), line("1 2 3"), None),
        ("cpu-other-word", String::new(), line("1 2 3 about"), None),
        ("cpu-negative", String::new(), line("-1 2 3 exact"), None),
        ("cpu-padded", String::new(), line("1 2 3 exact "), None),
    ];
    for (name, stdout, stderr, cpu) in cases {
        let (called, said) = run_call_said(&stdout, &stderr, name);
        assert_eq!(called.cpu, cpu, "{name}");
        if cpu.is_some() {
            assert_eq!(said, "", "this run's CPU line is not passed on: {name}");
            assert!(called.lines.is_empty(), "nor kept: {name}");
        } else {
            assert_eq!(said, format!("{stdout}{stderr}"), "any other line is passed on: {name}");
            assert!(!called.lines.is_empty(), "and kept: {name}");
        }
    }
}

#[test]
fn a_run_call_whose_box_said_the_start_marker_never_failed_before_the_banner() {
    let marker = started_line(NONCE);
    let (mut called, _) = run_call_said("", &format!("Connection timed out during banner exchange\n{marker}\n"), "banner-words");
    called.status = SSH_FAILED;
    assert!(!called.before_the_banner(SSH_FAILED), "the command's own banner words, after the marker");

    let (mut unmarked, _) = run_call_said("", "Connection timed out during banner exchange\n", "banner-unmarked");
    unmarked.status = SSH_FAILED;
    assert!(unmarked.before_the_banner(SSH_FAILED), "ssh's own words, with no marker");
}

#[test]
fn a_capped_reading_stops_at_a_line_past_64_kib_and_keeps_none_of_it() {
    let input = [vec![b'x'; LINE_CAP + 1].as_slice(), b"\nafter\n"].concat();
    let shared = read_through(&input, true, None);
    assert!(shared.progress.too_long(), "the line is past the cap");
    let heard = std::mem::take(&mut *held(&shared.heard));
    assert!(heard.kept.into_lines().is_empty(), "nothing of it, nor after it, is kept");
    assert_eq!(heard.first_error, None);

    let at_cap = [vec![b'x'; LINE_CAP].as_slice(), b"\r\n"].concat();
    let shared = read_through(&at_cap, true, None);
    assert!(!shared.progress.too_long(), "exactly the cap, and a line end");
    let lines = std::mem::take(&mut *held(&shared.heard)).kept.into_lines();
    assert_eq!(lines.iter().map(String::len).collect::<Vec<_>>(), [LINE_CAP]);
}

#[test]
fn an_uncapped_reading_passes_a_line_past_64_kib_on_whole_and_keeps_its_first_64_kib() {
    // 9 reads of 8 KiB end inside the two-byte character, whose second byte comes with the next read.
    let line = format!("{}\u{e9}{}", "x".repeat(9 * 8192 - 1), "y".repeat(10));
    let input = format!("{line}\nnext\n");
    let log = crate::test_support::temp_dir().join(format!("gate-client-long-line-{}.log", std::process::id()));

    let shared = read_through(input.as_bytes(), false, Some(&log));

    let written = crate::remote::log_texts(&log);
    std::fs::remove_file(&log).expect("the log can be removed");
    assert!(written == input, "the log holds every byte, the character whole");
    assert!(!shared.progress.too_long(), "an uncapped reading is never cut");
    let heard = std::mem::take(&mut *held(&shared.heard));
    assert_eq!(heard.first_error.as_deref().map(str::len), Some(LINE_CAP), "the first line's head");
    assert_eq!(heard.last_error.as_deref(), Some("next"));
    let lines = heard.kept.into_lines();
    assert_eq!(lines.iter().map(String::len).collect::<Vec<_>>(), [LINE_CAP, 4]);
}
