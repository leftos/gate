//! Failure outputs of a run the PC cuts: a stall, the backstop or a lost connection.

use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use std::fs;
use std::thread;

use super::client::{BIN, BOOTED, LOST_LINE, Tuned, client_gate_tuned, fallbacks, pending_marker};
use super::faults::{
    BOX_SEAMS_VARIABLE, HANG_GUARD_BOUND, REBOOTED, STALLED_LINE, VOLUME_STEP_VARIABLE, WATCHED_MS, builder_stuck_line, builder_stuck_lines,
    finished_on_a_wedged_volume, interrupted_on_a_wedged_volume, made_but_maybe, never, out_log, verdict, work_folder, work_folder_if_queued,
};
use super::outputs_fixtures::{FAILING_WITH_A_DUMP, box_killed_after_its_dump, failure_case, says_a_line_starting, worktree_text};
use crate::support::{Case, HANG_GUARD, Outcome, calls, events, finish, shown, ssh_steps};

/// The stall window, in milliseconds, of a run call the PC cuts once its command is quiet after its dump: it opens only
/// once the PC has logged the dump line ([`DUMPED`]), so no run has to come under it.
const CUT_STALL_MS: &str = "2000";

/// How long the command of a [`Held::SleepingLate`] run is quiet before its dump, in milliseconds: three windows of
/// [`CUT_STALL_MS`], so a window open before the dump line cuts it on any machine.
const LATE_DUMP_MS: &str = "6000";

/// The line the command of a run the PC cuts says on stderr right after its dump. The PC's stall window and backstop on
/// the run call open once it has logged this line (`--test-remote-cut-from-line`), so its cut always comes after it.
const DUMPED: &str = "dumped";

/// The box seams of a run the PC cuts: a heartbeat period longer than any case, so the run call says nothing once its
/// command is quiet, the box does not find its client gone, and the waiting outputs call says nothing either.
const SILENT_BOX: &str = "--test-heartbeat-ms 600000";

/// [`SILENT_BOX`] with a window of the work volume's check that no healthy write reaches on a busy machine.
const SILENT_ANSWERING_BOX: &str = "--test-heartbeat-ms 600000 --test-volume-window-ms 40000";

/// How the command of a run the PC cuts goes on after its dump, and whether it is quiet before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    /// It sleeps until the PC's stop, which reaches the real box, ends it; the outputs call follows.
    Sleeping,
    /// As [`Held::Sleeping`], but the command is quiet for [`LATE_DUMP_MS`] before it writes anything.
    SleepingLate,
    /// As [`Held::Sleeping`], but the first outputs call, whose box sends the whole archive and then removes it,
    /// ends as a connection dropped before the banner, so its retry finds nothing packed.
    SleepingRefetched,
    /// The PC's stop fails, its one retry too, and the command waits until the case creates [`let_go_path`], so the
    /// box's run is still going when the outputs call, which then waits for it, comes.
    Waiting,
}

/// The path the command of a [`Held::Waiting`] run, or the box of a lost-connection run ([`lost_and_booted`]), waits
/// for, created once the client has ended.
fn let_go_path(case: &Case) -> PathBuf {
    case.folder().join("ssh").join("let-go")
}

/// Creates the let-go path of its case ([`let_go_path`]) when dropped, so the command of a [`Held::Waiting`] run, and
/// the box's run with it, or a box parked at that path, ends whether what came before the drop passed or panicked.
struct LetGo<'c>(&'c Case);

impl Drop for LetGo<'_> {
    #[expect(clippy::print_stderr, reason = "a let-go path that cannot be written says so in the case's output")]
    fn drop(&mut self) {
        // The case's path, which a box park seam names as written, and its twin in the builder's work folder, where the
        // routed command's word resolves: the rewrite made it relative to the worktree, the case folder. A path that
        // cannot be written leaves the command to its own wait limit, said so the case's output shows it.
        let mut paths = vec![let_go_path(self.0)];
        if let Some(work) = work_folder_if_queued(self.0) {
            paths.push(work.join("ssh").join("let-go"));
        }
        for path in paths {
            let made = path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::write(&path, ""));
            if let Err(error) = made {
                eprintln!("cannot write the let-go path {}: {error}", path.display());
            }
        }
    }
}

/// Lets the held command of `case` go ([`LetGo`]) and waits until the builder's work folder lock is free, which the box
/// holds, shared with no one, until its run ends: the case leaves no box and no command of its own running. Its bound,
/// [`HANG_GUARD`], is reached only when the command never sees the path.
fn let_go_and_see_the_box_end(case: &Case) {
    drop(LetGo(case));
    let work = work_folder(case);
    let lock = work.with_file_name(format!(
        "{}.lock",
        work.file_name().expect("the work folder has a name").to_string_lossy()
    ));
    let free = || match fs::OpenOptions::new().read(true).share_mode(0).open(&lock) {
        Ok(_) => true,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    let deadline = Instant::now() + HANG_GUARD;
    while !free() {
        assert!(
            Instant::now() < deadline,
            "{} s after the let-go, the box's run still holds {}: its command never saw the let-go",
            HANG_GUARD.as_secs(),
            lock.display()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// A [`failure_case`] routed run with the failure output globs `failure`, whose command builds `bin\built.txt`, writes
/// the dump `dumps\a.dmp` on the real box and goes on as `held` says until the PC cuts its run call as `tuned` says. The
/// box runs outside the stand-in's job (`away`), with no seams until the caller gives it [`SILENT_BOX`], and the check of
/// its work volume takes the step `ok`. The PC's stall window and backstop open only once
/// it has logged the dump line ([`DUMPED`], `--test-remote-cut-from-line`), so no load cuts the run before it, and its
/// stop is bound by [`HANG_GUARD_BOUND`] alone. Its case, steps file and gate, not started.
fn pc_cut_gate(name: &str, failure: &[&str], tuned: &Tuned<'_>, held: Held) -> (Case, PathBuf, Command) {
    let case = failure_case(name, &BIN, failure);
    let sleeping = ["sleep".to_owned(), "600000".to_owned()];
    let (after, hold) = match held {
        Held::Sleeping | Held::SleepingLate => (&["ok", "ok"][..], sleeping),
        Held::SleepingRefetched => (&["ok", "truncate 10", "ok"][..], sleeping),
        Held::Waiting => (&["drop", "drop", "ok"][..], ["wait".to_owned(), shown(&let_go_path(&case))]),
    };
    let mut all = vec!["ok", "away"];
    all.extend_from_slice(after);
    let steps = ssh_steps(&case, "ssh", &all);
    let mut command = vec![r".\tool.exe"];
    if held == Held::SleepingLate {
        command.extend(["sleep", LATE_DUMP_MS]);
    }
    command.extend(["write", r"bin\built.txt", "box", "write", r"dumps\a.dmp", "dump", "err", DUMPED]);
    command.extend(hold.iter().map(String::as_str));
    let mut extra = tuned.extra.to_vec();
    extra.extend(["--test-remote-cut-from-line", DUMPED]);
    extra.extend(HANG_GUARD_BOUND);
    let tuned = Tuned { extra: &extra, ..*tuned };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &command);
    gate.env(VOLUME_STEP_VARIABLE, "ok");
    (case, steps, gate)
}

/// The run of [`pc_cut_gate`] on a builder whose work volume answers, under [`SILENT_ANSWERING_BOX`]: its case, steps
/// file and outcome, the dump line asserted to be in the log; a command held until let go is let go when it is not.
fn pc_cut_after_its_dump(name: &str, failure: &[&str], tuned: &Tuned<'_>, held: Held) -> (Case, PathBuf, Outcome) {
    let (case, steps, mut gate) = pc_cut_gate(name, failure, tuned, held);
    gate.env(BOX_SEAMS_VARIABLE, SILENT_ANSWERING_BOX);
    let outcome = finish(gate);
    let dumped = out_log(&case).lines().any(|line| line.trim_end() == DUMPED);
    {
        // The callers let a held command go only once they have the case, which a failed assert here never gives them.
        let _let_go = (!dumped && held == Held::Waiting).then(|| LetGo(&case));
        assert!(dumped, "the PC logged the dump line before its cut: {outcome:?}");
    }
    (case, steps, outcome)
}

/// The stall window opens at the command's dump line, not before: a command quiet for three windows before its dump is
/// not cut in them, and once it is, its dump line is in the log and its dump comes back.
#[test]
fn a_pc_cut_window_opens_only_at_the_command_s_dump_line() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", CUT_STALL_MS],
        ..Tuned::default()
    };
    let (case, _steps, outcome) = pc_cut_after_its_dump("client-pc-stalled-late-dump", &["dumps/*.dmp"], &tuned, Held::SleepingLate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
}

/// The PC's watchdog cuts the silent run call of a command that wrote its dump: the PC stops the command, then fetches
/// the killed run's narrowed set by name with no count, installs the dump and the run stays stalled, the marker kept.
#[test]
fn a_run_the_pc_stalls_brings_its_failure_set_back_and_stays_stalled() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", CUT_STALL_MS],
        ..Tuned::default()
    };
    let (case, steps, outcome) = pc_cut_after_its_dump("client-pc-stalled-dump", &["dumps/*.dmp"], &tuned, Held::Sleeping);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    let made = calls(&steps);
    assert!(
        made.ends_with(&["stop", "volume", "outputs"].map(str::to_owned)),
        "a stop, the volume check, then the fetch: {made:?}"
    );
    assert_eq!(builder_stuck_lines(&outcome), 0, "the work volume answers: {outcome:?}");
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
    assert!(
        !case.folder().join("bin").join("built.txt").exists(),
        "nothing under bin is installed: {outcome:?}"
    );
    let pulling = "gate: pulling the killed run's outputs from ";
    let line = outcome
        .stderr
        .lines()
        .find(|line| line.starts_with(pulling))
        .expect("the pull line is said");
    assert!(!line.contains("file(s)"), "the pull names no count: {line}");
    assert!(pending_marker(&case).exists(), "a cut run leaves the marker: {outcome:?}");
}

/// Asserts that `outcome` of `case` is a stalled run's on a wedged builder: 124 and the `stalled` verdict, the builder's
/// line said once, after the STALLED line, nothing pulled and no fallback.
fn assert_stalled_on_a_wedged_builder(case: &Case, outcome: &Outcome) {
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(case), "stalled", "{outcome:?}");
    assert_eq!(builder_stuck_lines(outcome), 1, "{outcome:?}");
    let stalled = outcome.stderr.find("gate: STALLED: ");
    let stuck = outcome.stderr.find(&builder_stuck_line());
    assert!(stalled.is_some() && stalled < stuck, "the STALLED line, then the builder's: {outcome:?}");
    assert!(
        !says_a_line_starting(outcome, "gate: pulling the killed run's"),
        "nothing is pulled: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(case)), Vec::<&str>::new(), "{outcome:?}");
}

/// The PC stalls a run whose command wrote its dump, and the builder's work volume does not answer the check after the
/// stop: the builder is named after the STALLED line, and the fetch, which could not answer, is not made.
#[test]
fn a_run_the_pc_stalls_on_a_wedged_volume_names_the_builder_and_fetches_nothing() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", CUT_STALL_MS],
        ..Tuned::default()
    };
    let (case, steps, gate) = pc_cut_gate("client-pc-stalled-wedged", &["dumps/*.dmp"], &tuned, Held::Sleeping);

    let outcome = finished_on_a_wedged_volume(&case, gate, SILENT_BOX);

    assert_stalled_on_a_wedged_builder(&case, &outcome);
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "volume"], "no fetch");
    let_go_and_see_the_box_end(&case);
}

/// A Ctrl+C during that check ends the run as one at that point always does: nothing is fetched, the builder is not
/// named, and the run stays stalled.
#[test]
fn a_ctrl_c_during_a_stalled_run_s_volume_check_fetches_nothing_and_stays_stalled() {
    let tuned = Tuned {
        extra: &[
            "--test-remote-watch-call",
            "run",
            "--test-stall-ms",
            CUT_STALL_MS,
            "--test-remote-interrupt-at",
            "volume",
        ],
        ..Tuned::default()
    };
    let (case, steps, gate) = pc_cut_gate("client-pc-stalled-volume-ctrl-c", &["dumps/*.dmp"], &tuned, Held::Sleeping);

    let outcome = interrupted_on_a_wedged_volume(&case, gate, SILENT_BOX);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    assert_eq!(builder_stuck_lines(&outcome), 0, "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "volume"], "no fetch");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "{outcome:?}");
    let_go_and_see_the_box_end(&case);
}

/// A run call cut before it said the start marker on a wedged builder names the builder too; it
/// fetches nothing whatever the check finds.
#[test]
fn a_run_the_pc_stalls_before_the_command_starts_on_a_wedged_volume_names_the_builder() {
    let case = failure_case("client-pc-stalled-unstarted-wedged", &BIN, &["dumps/*.dmp"]);
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", never(&case)), "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &FAILING_WITH_A_DUMP);

    let outcome = finished_on_a_wedged_volume(&case, gate, "");

    assert_stalled_on_a_wedged_builder(&case, &outcome);
    let made = calls(&steps);
    assert!(
        made_but_maybe(&made, &["preflight", "run", "stop", "volume"], "run"),
        "no fetch: {made:?}"
    );
}

/// A check of the work volume that fails is no evidence: the fetch is made and the builder is not named.
#[test]
fn a_run_the_pc_stalls_whose_volume_check_gives_no_evidence_still_fetches() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", CUT_STALL_MS],
        ..Tuned::default()
    };
    let (case, steps, mut gate) = pc_cut_gate("client-pc-stalled-no-evidence", &["dumps/*.dmp"], &tuned, Held::Sleeping);
    gate.env(BOX_SEAMS_VARIABLE, SILENT_BOX).env(VOLUME_STEP_VARIABLE, "exit 2");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    assert_eq!(builder_stuck_lines(&outcome), 0, "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "volume", "outputs"]);
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
}

/// The PC's backstop cuts the run call of a command that wrote its dump: the killed run's narrowed set comes back and
/// the run stays backstop.
#[test]
fn a_run_past_the_pc_backstop_brings_its_failure_set_back_and_stays_backstop() {
    let tuned = Tuned {
        extra: &["--test-remote-backstop-ms", "4000"],
        ..Tuned::default()
    };
    let (case, steps, outcome) = pc_cut_after_its_dump("client-pc-backstop-dump", &["dumps/*.dmp"], &tuned, Held::Sleeping);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "backstop", "{outcome:?}");
    let made = calls(&steps);
    assert!(
        made.ends_with(&["stop".to_owned(), "outputs".to_owned()]),
        "a stop, then the fetch: {made:?}"
    );
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
    let pulling = "gate: pulling the killed run's outputs from ";
    let line = outcome
        .stderr
        .lines()
        .find(|line| line.starts_with(pulling))
        .expect("the pull line is said");
    assert!(!line.contains("file(s)"), "the pull names no count: {line}");
    assert!(pending_marker(&case).exists(), "a cut run leaves the marker: {outcome:?}");
}

/// The PC stalls a run whose failure output glob matches nothing the command wrote: the box packs nothing, which the
/// log alone says once, and the run stays stalled.
#[test]
fn a_pc_cut_run_whose_box_packed_nothing_says_one_log_note() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", CUT_STALL_MS],
        ..Tuned::default()
    };
    let (case, _steps, outcome) = pc_cut_after_its_dump("client-pc-stalled-none", &["dumps/*.none"], &tuned, Held::Sleeping);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    let note = "gate: the builder packed none of the killed run's outputs";
    let log = out_log(&case);
    assert_eq!(log.matches(note).count(), 1, "said once in the log: {log}");
    assert!(!outcome.stderr.contains(note), "not on the console: {outcome:?}");
}

/// The PC stalls a run whose stop then fails, and the fetch after the cut waits on the box's run, still going, until the
/// watchdog stops it at its transfer ceiling: the fetch's own TRANSFER TIMED OUT is the log's last kill line, yet the
/// run stays stalled.
#[test]
fn a_pc_cut_fetch_the_watchdog_stops_keeps_the_stall_verdict() {
    let tuned = Tuned {
        extra: &[
            "--test-remote-watch-call",
            "outputs",
            "--test-remote-timeout-ms",
            "1000",
            "--test-stall-ms",
            CUT_STALL_MS,
        ],
        ..Tuned::default()
    };
    let (case, steps, outcome) = pc_cut_after_its_dump("client-pc-stalled-fetch-stopped", &["dumps/*.dmp"], &tuned, Held::Waiting);
    let _let_go = LetGo(&case);

    let made = calls(&steps);
    // The stand-in drops the first fetch, whose retry shares its ceiling: a busy machine may reach that before either
    // fetch is logged, or between the two.
    assert!(
        made == ["preflight", "run", "stop", "volume", "outputs", "outputs"]
            || made_but_maybe(&made, &["preflight", "run", "stop", "volume", "outputs"], "outputs"),
        "one stop and the stalled run's one volume check, then nothing but the fetch and its retry: {made:?}"
    );
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    let log = out_log(&case);
    let kills: Vec<&str> = log
        .lines()
        .filter(|line| {
            ["gate: STALLED", "gate: BACKSTOP", "gate: TIMED OUT", "gate: TRANSFER TIMED OUT"]
                .iter()
                .any(|kill| line.starts_with(kill))
        })
        .collect();
    assert!(
        kills.first().is_some_and(|line| line.starts_with("gate: STALLED")),
        "the run call's stall first: {log}"
    );
    assert!(
        kills
            .last()
            .is_some_and(|line| line.starts_with("gate: TRANSFER TIMED OUT after 1 s fetching the killed run's outputs")),
        "the fetch's own kill line last, which proves the fetch was made: {log}"
    );
    let_go_and_see_the_box_end(&case);
}

/// The PC stalls a run whose stop then fails, and the box's run outlasts the short wait the fetch asks for: the box
/// says the archive is not finished, which the TRANSFER FAILED line naming the PC's stop says, and the run stays
/// stalled.
#[test]
fn a_pc_cut_run_whose_pack_outlasts_the_cut_wait_says_transfer_failed_and_stays_stalled() {
    let tuned = Tuned {
        extra: &[
            "--test-remote-watch-call",
            "run",
            "--test-stall-ms",
            CUT_STALL_MS,
            "--test-remote-cut-wait-ms",
            "500",
        ],
        ..Tuned::default()
    };
    let (case, _steps, outcome) = pc_cut_after_its_dump("client-pc-stalled-unfinished", &["dumps/*.dmp"], &tuned, Held::Waiting);
    let _let_go = LetGo(&case);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let start = "gate: TRANSFER FAILED: the PC stopped the command on ";
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with(start) && line.contains("the killed run's outputs not brought back: ")),
        "the line names the PC's stop and the killed run's outputs: {outcome:?}"
    );
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    assert!(!case.folder().join("dumps").join("a.dmp").exists(), "nothing is installed: {outcome:?}");
    let_go_and_see_the_box_end(&case);
}

/// The PC stalls a run, and the first fetch after the cut gets the whole archive, which the box then removes, but ends
/// as a connection dropped before the banner: the retry finds nothing packed, which is the TRANSFER FAILED line naming
/// the PC's stop, never a quiet note, and the run stays stalled.
#[test]
fn a_pc_cut_fetch_whose_retry_finds_nothing_says_transfer_failed_and_stays_stalled() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", CUT_STALL_MS],
        ..Tuned::default()
    };
    let (case, steps, outcome) = pc_cut_after_its_dump("client-pc-stalled-refetched", &["dumps/*.dmp"], &tuned, Held::SleepingRefetched);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let made = calls(&steps);
    assert!(
        made.ends_with(&["stop", "volume", "outputs", "outputs"].map(str::to_owned)),
        "a stop, the volume check, then the fetch and its retry: {made:?}"
    );
    let start = "gate: TRANSFER FAILED: the PC stopped the command on ";
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with(start) && line.contains("the killed run's outputs not brought back: ")),
        "the line names the PC's stop and the killed run's outputs: {outcome:?}"
    );
    let log = out_log(&case);
    assert!(!log.contains("gate: the builder packed none of"), "no quiet note: {log}");
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
    assert!(!case.folder().join("dumps").join("a.dmp").exists(), "nothing is installed: {outcome:?}");
}

/// A command that changes the tree, so its box makes a back commit and says nothing of it before its pack, writes the
/// dump `dumps\a.dmp` and fails with 3.
const CHANGING_WITH_A_DUMP: [&str; 9] = [r".\tool.exe", "write", "new.txt", "x", "write", r"dumps\a.dmp", "dump", "exit", "3"];

/// How the box of a run whose connection is lost goes on once it parked before its pack.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parked {
    /// It finds its client gone, which lets it go, and packs the failed run's set.
    UntilGone,
    /// It stays parked until [`lost_and_booted`] lets it go once the client has ended, so the outputs call after the
    /// loss finds its run going.
    UntilLetGo,
}

/// A [`failure_case`] routed run with the failure output globs `failure`, whose `command` runs on the real box, outside
/// the stand-in's job, until the box parks before its pack (`--test-box-park-outputs` at [`let_go_path`]); the run
/// call's connection is then lost (`away-then-drop`), the box running on as `parked` says. The preflight and the boot
/// query after the loss say the same boot time, so the loss is a lost connection, not a restart; the stand-in passes
/// the stop and the calls after it. The client is also given the words `extra`. Once the client has ended, the box is
/// let go and seen to end ([`let_go_and_see_the_box_end`]). Its case, steps file and outcome.
fn lost_after_its_start(name: &str, failure: &[&str], command: &[&str], parked: Parked, extra: &[&str]) -> (Case, PathBuf, Outcome) {
    lost_and_booted(name, (failure, command), parked, extra, BOOTED)
}

/// As [`lost_after_its_start`], but the boot query after the loss says the boot time `after`: [`REBOOTED`] for a
/// builder that restarted.
fn lost_and_booted(name: &str, (failure, command): (&[&str], &[&str]), parked: Parked, extra: &[&str], after: &str) -> (Case, PathBuf, Outcome) {
    let case = failure_case(name, &BIN, failure);
    let booted_after = format!("boot {after}");
    let park = shown(&let_go_path(&case));
    let booted = format!("boot {BOOTED}");
    let dropped = format!("away-then-drop {park}.parked");
    let steps = ssh_steps(&case, "ssh", &[&booted, &dropped, "ok", &booted_after, "ok", "ok", "ok"]);
    let mut words = HANG_GUARD_BOUND.to_vec();
    words.extend_from_slice(extra);
    let tuned = Tuned {
        extra: &words,
        ..Tuned::default()
    };
    let seams = match parked {
        Parked::UntilGone => format!("--test-heartbeat-ms 200 --test-box-gone-reached {park} --test-box-park-outputs {park}"),
        Parked::UntilLetGo => format!("--test-heartbeat-ms 200 --test-box-park-outputs {park}"),
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, command);
    gate.env(BOX_SEAMS_VARIABLE, seams);
    let outcome = {
        let _let_go = LetGo(&case);
        finish(gate)
    };
    let_go_and_see_the_box_end(&case);
    (case, steps, outcome)
}

/// The run call's connection is lost after the command started and failed, before the box said its own end: the run
/// stays lost, and the PC, after the stop and the boot query, fetches the disconnected run's narrowed set by name, which
/// the box packed once it found its client gone, and installs the dump, the marker kept.
#[test]
fn a_run_whose_connection_is_lost_after_its_start_brings_its_failure_set_back_and_stays_lost() {
    let (case, steps, outcome) = lost_after_its_start("client-lost-dump", &["dumps/*.dmp"], &CHANGING_WITH_A_DUMP, Parked::UntilGone, &[]);

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "run", "stop", "boot", "outputs"],
        "a stop, a boot query, then the fetch: {outcome:?}"
    );
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
    assert!(!case.folder().join("new.txt").exists(), "nothing is synced back: {outcome:?}");
    let pulling = "gate: pulling the disconnected run's outputs from ";
    let line = outcome
        .stderr
        .lines()
        .find(|line| line.starts_with(pulling))
        .expect("the pull line is said");
    assert!(!line.contains("file(s)"), "the pull names no count: {line}");
    assert!(pending_marker(&case).exists(), "a lost run leaves the marker: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// A lost run whose failure output glob matches nothing the command wrote: the box packs nothing, which the log alone
/// says once, and the run stays lost.
#[test]
fn a_lost_run_whose_box_packed_nothing_says_one_log_note() {
    let (case, steps, outcome) = lost_after_its_start("client-lost-none", &["dumps/*.none"], &CHANGING_WITH_A_DUMP, Parked::UntilGone, &[]);

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot", "outputs"], "{outcome:?}");
    let note = "gate: the builder packed none of the disconnected run's outputs";
    let log = out_log(&case);
    assert_eq!(log.matches(note).count(), 1, "said once in the log: {log}");
    assert!(!outcome.stderr.contains(note), "not on the console: {outcome:?}");
    assert!(!case.folder().join("dumps").join("a.dmp").exists(), "nothing is installed: {outcome:?}");
}

/// A lost run whose box's run outlasts the short wait the fetch asks for: the box says the archive is not finished,
/// which the TRANSFER FAILED line naming the lost connection says, and the run stays lost.
#[test]
fn a_lost_run_whose_pack_outlasts_the_cut_wait_says_transfer_failed_and_stays_lost() {
    let (case, _steps, outcome) = lost_after_its_start(
        "client-lost-unfinished",
        &["dumps/*.dmp"],
        &CHANGING_WITH_A_DUMP,
        Parked::UntilLetGo,
        &["--test-remote-cut-wait-ms", "500"],
    );

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    let start = "gate: TRANSFER FAILED: the connection was lost on builder; ";
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with(start) && line.contains("the disconnected run's outputs not brought back: ")),
        "the line names the lost connection and the disconnected run's outputs: {outcome:?}"
    );
    assert!(!case.folder().join("dumps").join("a.dmp").exists(), "nothing is installed: {outcome:?}");
}

/// A run whose connection is lost after the box said its back commit line, its own end with the client still there:
/// the box's pack is one against a back commit the PC never applied, so nothing is fetched, as before.
#[test]
fn a_run_lost_after_the_box_said_its_back_commit_fetches_nothing() {
    let command = [r".\tool.exe", "write", r"dumps\a.dmp", "dump", "exit", "3"];
    let (case, steps, outcome) = lost_after_its_start("client-lost-after-end", &["dumps/*.dmp"], &command, Parked::UntilGone, &[]);

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"], "no fetch: {outcome:?}");
    assert!(!case.folder().join("dumps").join("a.dmp").exists(), "nothing is installed: {outcome:?}");
}

/// A Ctrl+C raised once the run call whose connection was lost has returned, before the stop and the fetch, ends the
/// run as an interrupt: nothing is fetched.
#[test]
fn a_ctrl_c_after_a_lost_connection_fetches_nothing() {
    let (case, steps, outcome) = lost_after_its_start(
        "client-lost-ctrl-c",
        &["dumps/*.dmp"],
        &CHANGING_WITH_A_DUMP,
        Parked::UntilGone,
        &["--test-remote-interrupt-at", "after-run"],
    );

    assert_ne!(outcome.code, Some(0), "{outcome:?}");
    let made = calls(&steps);
    assert!(!made.contains(&"outputs".to_owned()), "no fetch: {made:?} {outcome:?}");
    assert!(!case.folder().join("dumps").join("a.dmp").exists(), "nothing is installed: {outcome:?}");
}

/// A failed run whose connection is lost after its start on a builder that then restarted falls back, and fetches
/// nothing from the builder.
#[test]
fn a_lost_run_whose_builder_restarted_fetches_nothing() {
    let (_case, steps, outcome) = lost_and_booted(
        "client-lost-rebooted",
        (&["dumps/*.dmp"], &CHANGING_WITH_A_DUMP),
        Parked::UntilGone,
        &[],
        REBOOTED,
    );

    let made = calls(&steps);
    let before: Vec<String> = ["preflight", "run", "stop", "boot"].map(str::to_owned).to_vec();
    assert!(made.starts_with(&before), "a stop and a boot query: {made:?} {outcome:?}");
    assert!(!made.contains(&"outputs".to_owned()), "no fetch: {made:?} {outcome:?}");
    assert!(!outcome.stderr.contains(LOST_LINE), "a restart, not a lost connection: {outcome:?}");
}

/// The PC stalls a run call that never said the box's start marker, a call cut during the box's setup: the command never
/// started, so nothing is fetched and nothing is said of the killed run's set, and the run stays stalled.
#[test]
fn a_pc_cut_before_the_command_starts_pulls_nothing() {
    let case = failure_case("client-pc-stalled-unstarted", &BIN, &["dumps/*.dmp"]);
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", never(&case)), "ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &FAILING_WITH_A_DUMP);
    gate.env(VOLUME_STEP_VARIABLE, "ok");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(outcome.stderr.contains(STALLED_LINE), "the run call was cut: {outcome:?}");
    let made = calls(&steps);
    assert!(
        made_but_maybe(&made, &["preflight", "run", "stop", "volume"], "run"),
        "a stop, the volume check, and no fetch: {made:?}"
    );
    assert!(
        !says_a_line_starting(&outcome, "gate: pulling the killed run's"),
        "nothing is pulled: {outcome:?}"
    );
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
}

/// The PC stalls a run whose command wrote its dump, and a Ctrl+C comes once the run call, its stop included, has
/// returned: nothing is fetched, and the run stays stalled.
#[test]
fn a_ctrl_c_after_a_pc_cut_pulls_nothing() {
    let tuned = Tuned {
        extra: &[
            "--test-remote-watch-call",
            "run",
            "--test-stall-ms",
            CUT_STALL_MS,
            "--test-remote-interrupt-at",
            "after-run",
        ],
        ..Tuned::default()
    };
    let (case, steps, outcome) = pc_cut_after_its_dump("client-pc-stalled-ctrl-c", &["dumps/*.dmp"], &tuned, Held::Sleeping);

    assert!(outcome.stderr.contains("gate: STALLED: "), "the run call was cut: {outcome:?}");
    let made = calls(&steps);
    assert!(made.ends_with(&["stop".to_owned()]), "a stop, and no fetch: {made:?}");
    assert!(
        !says_a_line_starting(&outcome, "gate: pulling the killed run's"),
        "nothing is pulled: {outcome:?}"
    );
    assert_eq!(verdict(&case), "stalled", "{outcome:?}");
}

/// The box kills a command at its 1 s ceiling after it wrote its dump, and a Ctrl+C comes once the run call has
/// returned: the client pulls nothing of the killed run's set, stops nothing, and the run stays timed out.
#[test]
fn a_ctrl_c_raised_after_a_box_killed_run_call_pulls_nothing() {
    let extra = ["--test-remote-interrupt-at", "after-run"];
    let (case, steps, outcome) = box_killed_after_its_dump("client-box-killed-dump-ctrl-c", &["ok", "ok"], &extra);

    assert!(
        !says_a_line_starting(&outcome, "gate: pulling the killed run's"),
        "nothing is pulled: {outcome:?}"
    );
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "timed-out", "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no pull and no stop: {outcome:?}");
}

/// The box kills a command at its 1 s ceiling after it wrote its dump, and a Ctrl+C comes as the client hears the box's
/// kill tag, while the box packs the killed run's set: the box's kill stays the run's end, timed out, with no stop
/// and nothing pulled.
#[test]
fn a_ctrl_c_during_the_box_s_pack_after_its_kill_ends_timed_out_with_no_stop() {
    let extra = ["--test-remote-interrupt-at", "kill-tag"];
    let (case, steps, outcome) = box_killed_after_its_dump("client-box-killed-dump-kill-tag", &["ok", "ok"], &extra);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "timed-out", "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no stop and no pull: {outcome:?}");
    assert!(
        !says_a_line_starting(&outcome, "gate: pulling the killed run's"),
        "nothing is pulled: {outcome:?}"
    );
    assert!(
        !says_a_line_starting(&outcome, "gate: stopping the command on"),
        "nothing is stopped: {outcome:?}"
    );
}
