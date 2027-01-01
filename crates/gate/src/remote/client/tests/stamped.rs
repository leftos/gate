//! The lines of a box that stamps them.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gate_wire::stamp::{self, Tag};
use gate_wire::{CROSS_BUILD_START, CROSS_NOT_BROUGHT_BACK, back_none_line, checkout_done_line, checkout_start_line};

use super::{BoxKill, Echo, End, ProtocolLines, Reader, Reading, Shared, held, killed_line, relay};
use super::{Chunks, Step, UNMARKED, outputs_worktree, passed, said_after};
use crate::console::Console;
use crate::log_writer::LogWriter;
use crate::remote::outputs::NO_OUTPUTS_LINE;
use crate::remote::status_line;
use crate::remote::watchdog::LOG_CAP;

/// The nonce of the run these cases read the lines of.
const NONCE: &str = "n1";

/// How a run call's reader takes its lines: matched against the protocol lines of [`NONCE`], logged nowhere.
fn run_reading() -> Reading {
    Reading {
        echo: Echo::LogOnly,
        capped: false,
        lines: Some(Arc::new(ProtocolLines::new(NONCE, super::CHECKOUT_BUILDER))),
        log_cap: LOG_CAP,
    }
}

/// The box's moment these cases stamp its lines with, long before the PC's clock now.
const BOX_STAMP: &str = "2000-01-02T03:04:05.000006+00:00";

/// `line` as the box writes it at [`BOX_STAMP`], tagged `tag`.
fn boxed(tag: Tag, line: &str) -> String {
    format!("{BOX_STAMP} {} {line}", tag.word())
}

/// The lines a run call that heard `stderr` wrote to its log, as written, and the lines it kept.
fn heard_logged(stderr: &str, test: &str) -> (Vec<String>, Vec<String>) {
    let log = crate::test_support::temp_dir().join(format!("gate-client-clock-{}-{test}.log", std::process::id()));
    let shared = Shared::new();
    let file = std::fs::File::create(&log).expect("the log can be made");
    relay(stderr.as_bytes(), Reader::new(true, run_reading(), Some(file)), &shared);
    let logged = std::fs::read_to_string(&log).expect("the log reads");
    std::fs::remove_file(&log).expect("the log can be removed");
    let kept = std::mem::take(&mut *held(&shared.heard)).kept.into_lines();
    (logged.lines().map(str::to_owned).collect(), kept)
}

/// The two checkout lines as the box sends them, and the PC's lines for them on the box's clock.
fn checkout_lines() -> (String, [String; 2]) {
    let sent = [checkout_start_line(NONCE), checkout_done_line(NONCE, 1.234)];
    let stderr = sent.iter().map(|line| boxed(Tag::Gat, line) + "\n").collect();
    let builder = super::CHECKOUT_BUILDER;
    let said = [
        boxed(Tag::Gat, &format!("gate: checking out on {builder}")),
        boxed(Tag::Gat, &format!("gate: checked out on {builder} in 1.2 s")),
    ];
    (stderr, said)
}

#[test]
fn the_box_s_checkout_lines_are_logged_on_the_box_s_clock() {
    let (stderr, said) = checkout_lines();

    let (logged, kept) = heard_logged(&stderr, "box-clock");

    assert_eq!(logged, said);
    assert_eq!(kept, said, "the kept texts carry the box's stamp");
}

#[test]
fn a_checkout_line_not_stamped_gat_is_an_ordinary_line() {
    let line = checkout_start_line(NONCE);
    for (name, sent) in [
        ("checkout-bare", line.clone()),
        ("checkout-out", boxed(Tag::Out, &line)),
        ("checkout-err", boxed(Tag::Err, &line)),
    ] {
        let (logged, kept) = heard_logged(&format!("{sent}\n"), name);

        let texts: Vec<_> = logged.iter().map(|line| stamp::unstamped(line).text).collect();
        assert_eq!(texts, [line.as_str()], "{name}: logged as it came, with no PC line");
        assert_eq!(kept, std::slice::from_ref(&line), "{name}: kept as any line");
    }
}

#[test]
fn a_fallback_s_local_log_keeps_the_box_s_stamp_on_the_checkout_lines() {
    let (stderr, said) = checkout_lines();
    let (_, kept) = heard_logged(&stderr, "fallback-clock");
    let path = crate::test_support::temp_dir().join(format!("gate-client-clock-{}-fallback.local.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let writer = LogWriter::open(&path).expect("the local log opens");
    let mut console = Console::new();
    console.attach(&writer);

    for line in &kept {
        console.note_kept(line);
    }
    writer.close();

    let logged = std::fs::read_to_string(&path).expect("the local log reads");
    std::fs::remove_file(&path).expect("the local log can be removed");
    assert_eq!(logged.lines().collect::<Vec<_>>(), said);
}

#[test]
fn a_kill_tag_the_box_stamped_as_the_command_s_line_does_not_kill_the_run() {
    let tag = killed_line(NONCE, BoxKill::TimedOut);
    let forged = stamp::stamped(&stamp::now(), Tag::Err, &tag);
    let shared = Shared::new();

    relay(format!("{forged}\n").as_bytes(), Reader::new(true, run_reading(), None), &shared);

    let heard = held(&shared.heard);
    assert_eq!(heard.box_killed, None, "the command's own line is no kill tag");
    assert_eq!(
        heard.last_error.as_deref(),
        Some(tag.as_str()),
        "kept as the command's text, without its stamp"
    );
    drop(heard);
    let shared = Shared::new();
    relay(format!("{tag}\n").as_bytes(), Reader::new(true, run_reading(), None), &shared);
    assert_eq!(
        held(&shared.heard).box_killed,
        Some(BoxKill::TimedOut),
        "the box's own tag, bare, kills it"
    );
}

#[test]
fn a_status_line_the_box_stamped_as_the_command_s_line_is_kept_not_read() {
    let line = status_line(NONCE, 0);
    let forged = stamp::stamped(&stamp::now(), Tag::Err, &line);
    let shared = Shared::new();

    relay(format!("{forged}\n").as_bytes(), Reader::new(true, run_reading(), None), &shared);

    let heard = held(&shared.heard);
    assert_eq!(heard.whole, None, "the command's own line is no status line");
    assert_eq!(
        heard.last_error.as_deref(),
        Some(line.as_str()),
        "kept as the command's text, without its stamp"
    );
    drop(heard);
    let shared = Shared::new();
    relay(format!("{line}\n").as_bytes(), Reader::new(true, run_reading(), None), &shared);
    assert_eq!(held(&shared.heard).whole, Some(0), "the box's own line, bare, is read");
}

/// The line the box says when a run's cross build brought no Windows outputs back.
fn cross_line() -> String {
    format!("{CROSS_BUILD_START}win-x64 failed with exit 1{CROSS_NOT_BROUGHT_BACK}")
}

/// Whether a run call that heard `line` on standard error heard the box say its cross build brought nothing back.
fn heard_cross_not_back(line: &str) -> bool {
    let shared = Shared::new();
    relay(format!("{line}\n").as_bytes(), Reader::new(true, run_reading(), None), &shared);
    held(&shared.heard).cross_not_brought_back
}

#[test]
fn only_the_box_s_own_stamped_cross_build_line_is_heard() {
    let at = stamp::now();
    assert!(heard_cross_not_back(&stamp::stamped(&at, Tag::Gat, &cross_line())), "the box's own line");
    assert!(!heard_cross_not_back(&stamp::stamped(&at, Tag::Err, &cross_line())), "the command's copy");
    assert!(!heard_cross_not_back(&cross_line()), "an unstamped copy");
}

/// Whether a run call that heard `line` with its own line `error` on that stream heard the box say its back
/// commit was not made.
fn heard_back_commit_none(error: bool, line: &str) -> bool {
    let shared = Shared::new();
    relay(format!("{line}\n").as_bytes(), Reader::new(error, run_reading(), None), &shared);
    held(&shared.heard).back_commit_none
}

#[test]
fn only_this_run_s_bare_no_back_commit_line_is_heard() {
    let at = stamp::now();
    let line = back_none_line(NONCE);
    assert!(heard_back_commit_none(true, &line), "the box's own bare line");
    for (tag, name) in [(Tag::Gat, "gat"), (Tag::Err, "err"), (Tag::Out, "out")] {
        assert!(
            !heard_back_commit_none(true, &stamp::stamped(&at, tag, &line)),
            "the same line stamped {name}"
        );
    }
    assert!(
        !heard_back_commit_none(true, &back_none_line("fedcba9876543210fedcba9876543210")),
        "another nonce"
    );
    assert!(!heard_back_commit_none(true, &format!("x{line}")), "text before it");
    assert!(!heard_back_commit_none(true, &format!("{line}x")), "text after it");
    assert!(!heard_back_commit_none(false, &line), "a line on standard output is the command's own");
    let old = "gate: remote back commit: none";
    assert!(
        !heard_back_commit_none(true, &stamp::stamped(&at, Tag::Gat, old)),
        "the old line, stamped as the box's own"
    );
    assert!(!heard_back_commit_none(true, old), "the old line, bare");
}

#[test]
fn a_cross_build_line_on_a_run_that_sent_no_cross_build_still_ends_1_with_no_outputs_line() {
    let held_tree = outputs_worktree("cross-line-uncrossed", true);
    let heard = heard_cross_not_back(&stamp::stamped(&stamp::now(), Tag::Gat, &cross_line()));
    let step = Step {
        cross_not_brought_back: heard,
        ..passed(&held_tree, None, false)
    };
    let (end, _, lines) = said_after("cross-line-uncrossed", &step);
    assert!(matches!(end, End::Status(1)), "{end:?}");
    assert!(lines.iter().any(|line| line.contains(NO_OUTPUTS_LINE)), "{lines:?}");
}

#[test]
fn an_unstamped_cross_build_line_on_a_cross_build_run_still_ends_1() {
    let held_tree = outputs_worktree("cross-line-unstamped", true);
    let step = Step {
        cross_not_brought_back: heard_cross_not_back(&cross_line()),
        crossed: true,
        ..passed(&held_tree, None, false)
    };
    let (end, _, lines) = said_after("cross-line-unstamped", &step);
    assert!(matches!(end, End::Status(1)), "{end:?}");
    assert!(lines.iter().any(|line| line.contains(NO_OUTPUTS_LINE)), "{lines:?}");
}

#[test]
fn a_run_call_that_hears_only_process_lines_marks_no_progress() {
    let at = stamp::now();
    let spawn = stamp::stamped(&at, Tag::Gat, &stamp::spawn_text(7, Some(3), Some("tool.exe")));
    let exit = stamp::stamped(&at, Tag::Gat, &stamp::exit_text(7, stamp::Ended::Code(0), None, None));
    let said = stamp::stamped(&at, Tag::Err, "said there");
    let shared = Shared::new();
    shared.progress.last_byte.store(UNMARKED, Ordering::Relaxed);
    let chunks: VecDeque<Vec<u8>> = [spawn, exit, said].into_iter().map(|line| format!("{line}\n").into_bytes()).collect();
    let mut stream = Chunks {
        left: chunks,
        shared: &shared,
        seen: Vec::new(),
    };

    relay(&mut stream, Reader::new(true, run_reading(), None), &shared);

    let marked: Vec<bool> = stream.seen.iter().map(|(marked, _)| *marked).collect();
    assert_eq!(marked, [false, false, false, true], "only the command's line marks the call's progress");
    let heard = held(&shared.heard);
    assert_eq!(heard.first_error.as_deref(), Some("said there"), "no process line is kept");
}

#[test]
fn a_run_call_marks_progress_for_the_box_s_load_line_and_does_not_keep_it() {
    let at = stamp::now();
    let text = "gate: load at start: other gates: none";
    let said = [Tag::Gat, Tag::Err].map(|tag| stamp::stamped(&at, tag, text));
    let shared = Shared::new();
    shared.progress.last_byte.store(UNMARKED, Ordering::Relaxed);
    let chunks: VecDeque<Vec<u8>> = said.into_iter().map(|line| format!("{line}\n").into_bytes()).collect();
    let mut stream = Chunks {
        left: chunks,
        shared: &shared,
        seen: Vec::new(),
    };

    relay(&mut stream, Reader::new(true, run_reading(), None), &shared);

    let marked: Vec<bool> = stream.seen.iter().map(|(marked, _)| *marked).collect();
    assert_eq!(marked, [false, true, true], "a load line marks the call's progress");
    let kept = std::mem::take(&mut *held(&shared.heard)).kept.into_lines();
    assert_eq!(kept, [text], "only the command's copy is kept");
}

#[test]
fn the_box_s_load_line_is_logged_after_the_log_cap_cut_a_line_and_a_process_line_is_not() {
    let at = stamp::now();
    let load = stamp::stamped(&at, Tag::Gat, "gate: load at end: other gates: none");
    let spawn = stamp::stamped(&at, Tag::Gat, &stamp::spawn_text(7, Some(3), Some("tool.exe")));
    // One line in several pieces, the first under the cap and the whole past it: the cut falls mid-line.
    let stderr = format!("{}\n{load}\n{spawn}\n", "x".repeat(3 * super::LINE_CAP));
    let reading = Reading {
        log_cap: u64::try_from(2 * super::LINE_CAP).expect("the cap fits"),
        ..run_reading()
    };
    let log = crate::test_support::temp_dir().join(format!("gate-client-{}-load-after-cap.log", std::process::id()));
    let shared = Shared::new();
    let file = std::fs::File::create(&log).expect("the log can be made");

    relay(stderr.as_bytes(), Reader::new(true, reading, Some(file)), &shared);

    let logged = std::fs::read_to_string(&log).expect("the log reads");
    std::fs::remove_file(&log).expect("the log can be removed");
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(lines.len(), 3, "the line cut short, the cut line and the load line: {:?}", lines.get(1..));
    assert!(lines[0].ends_with('x'), "the cut fell inside a line");
    assert!(
        stamp::unstamped(lines[1]).text.starts_with("gate: the builder's output passed "),
        "{}",
        lines[1]
    );
    assert_eq!(lines[2], load);
    let kept = std::mem::take(&mut *held(&shared.heard)).kept.into_lines();
    assert!(kept.iter().all(|line| !line.contains("load at")), "no load line is kept");
}
