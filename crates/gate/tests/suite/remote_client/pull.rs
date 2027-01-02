//! The outputs pull: its lines, the fetch cap, and test reports of a failing run.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use regex::Regex;
use std::fs;

use super::client::{BIN, Tuned, client_gate, client_gate_tuned, key_of, outputs_case, pending_marker};
use super::faults::{CONTROL_C_EXIT, STALLED_LINE, VOLUME_STEP_VARIABLE, WATCHED_MS, never, work_folder};
use super::outputs_fixtures::{
    CAPPED_LINE, FETCH_STOPPED_LINE, ONE_INSTALLED, PAST_THE_CAP, WRITE_BUILT, assert_expected, cap_record_text, fetch_stopped_at, fetched_archives,
    low_budget_run, low_budget_run_with, outputs_leftovers, plant_cap_hit, worktree_text,
};
use super::repo::write;
use super::runs::RAN;
use crate::durations::{seed, seed_warm};
use crate::support::{Case, Go, Outcome, Running, calls, events, finish, log_texts, shown, ssh_steps, start};

/// The size the box's own size line in `stderr` names, in bytes.
fn box_outputs_size(stderr: &str) -> u64 {
    let line = Regex::new(r"(?m)^gate-remote-outputs-size: (\d+)\r?$").expect("the line's pattern");
    let found = line.captures(stderr);
    assert!(found.is_some(), "the box says the archive's size on a line of its own: {stderr}");
    found.expect("the box's line")[1].parse().expect("whole bytes")
}

/// The bytes a stand-in sends on a pull that does not end whole: one write, well inside the call's 1 MiB pipe, said as
/// `0.3 MB` by the pull's lines.
const PULL_BYTES: u64 = 300_000;

/// [`PULL_BYTES`] as the pull's lines say a size, in megabytes of 1048576 bytes to one decimal.
const SENT_MEGABYTES: f64 = 0.3;

/// The line of a pull that ended other than whole, its figure any.
const PULL_ENDED_ANY: &str = r"(?m)^gate: pulling outputs ended after \d+\.\d s with (\d+\.\d) MB received\r?$";

/// The megabytes the line of a pull that ended other than whole in `stderr` says it received.
fn ended_megabytes(stderr: &str) -> f64 {
    let found = Regex::new(PULL_ENDED_ANY).expect("the line's pattern").captures(stderr);
    assert!(found.is_some(), "the pull's early end: {stderr}");
    found.expect("the early end")[1].parse().expect("a figure")
}

/// The line of a pull that ended other than whole having received `received`, as the pull's lines say a size.
fn pull_ended(received: &str) -> Regex {
    let pattern = format!(
        r"(?m)^gate: pulling outputs ended after \d+\.\d s with {} received\r?$",
        regex::escape(received)
    );
    Regex::new(&pattern).expect("the line's pattern")
}

#[test]
fn a_pull_stopped_by_ctrl_c_says_how_much_it_received() {
    let case = outputs_case("client-outputs-pull-ctrl-c", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("bytes-hold {PULL_BYTES} {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "outputs"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &WRITE_BUILT));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    // The interrupt is raised at the call's first mark, which the raw copy makes only once the chunk it read is written
    // into the archive and counted, and the stand-in says nothing on standard error first: the figure is at least that
    // first chunk's, by order, however late the interrupt lands. `received > 0.0` also rests on that chunk being the raw
    // copy's first read, 64 KiB of the stand-in's one 300 000-byte write, past the 52 429 bytes below which the
    // one-decimal figure says 0.0. The call's drain can end before the stand-in's bytes are all read, so it is at most
    // what was sent.
    let ended = Regex::new(PULL_ENDED_ANY).expect("the line's pattern");
    assert_eq!(ended.find_iter(&outcome.stderr).count(), 1, "{outcome:?}");
    let received = ended_megabytes(&outcome.stderr);
    assert!(
        received > 0.0 && received <= SENT_MEGABYTES,
        "{received} MB of {PULL_BYTES} bytes sent: {outcome:?}"
    );
    let started = outcome.stderr.find("gate: pulling outputs from builder: 1 file(s)");
    assert!(
        started.is_some() && started < ended.find(&outcome.stderr).map(|found| found.start()),
        "{outcome:?}"
    );
}

#[test]
fn a_failed_pull_says_how_much_it_received() {
    let case = outputs_case("client-outputs-pull-failed", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("bytes-exit {PULL_BYTES} 3")]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &WRITE_BUILT));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let ended = pull_ended("0.3 MB");
    let at = ended.find(&outcome.stderr).map(|found| found.start());
    let failed = outcome
        .stderr
        .find("gate: remote outputs not brought back: the outputs call failed (status 3)");
    assert!(at.is_some() && at < failed, "the early end, then the existing line: {outcome:?}");
}

/// The hang hint as any phase says it, against a p90 seeded to 1 s, its run in seconds or, for a hint a starved watch
/// says 90 s or more into the run, in minutes.
const ANY_HINT: &str = r"gate: still running after \d+ (?:s|min), \d+x its usual p90 of 1 s; [^\n]+\n";

/// The seams of a run whose outputs call the stand-in holds: a stall window on that call alone that no case reaches, and
/// a progress line every 200 ms.
const PULL_HELD: [&str; 6] = [
    "--test-remote-watch-call",
    "outputs",
    "--test-stall-ms",
    "600000",
    "--test-outputs-progress-ms",
    "200",
];

/// [`PULL_HELD`] with `--test-remote-hint-from-pull`: the hang hint is due only during the pull, counted from its
/// start, so a case reads a hint said during the pull however long the run call and the sync-back take.
const PULL_HINTED: [&str; 7] = [
    PULL_HELD[0],
    PULL_HELD[1],
    PULL_HELD[2],
    PULL_HELD[3],
    PULL_HELD[4],
    PULL_HELD[5],
    "--test-remote-hint-from-pull",
];

/// Starts `command` routed under `seams` ([`PULL_HELD`] or [`PULL_HINTED`]), logging to `log`, its calls taking the
/// steps of a file named for `log`, its outputs call held by the stand-in until the file `release` names is made.
fn start_held_pull(case: &Case, log: &str, release: &Go, command: &[&str], seams: &[&str]) -> Running {
    let steps = ssh_steps(case, log, &["ok", "ok", &format!("bytes-hold 100 {}", shown(release.path()))]);
    let tuned = Tuned {
        extra: seams,
        ..Tuned::default()
    };
    start(client_gate_tuned(case, log, &steps, &tuned, command))
}

/// The command waits for `go` in the folder it runs in, then writes an output: the history run's snapshot sends `go`,
/// so it passes at once. The first held run keeps `go` and, under `--test-remote-hint-from-pull`, can be hinted only
/// during its held pull; the second has none, so it is hinted during its run call, which it holds until the hint, and,
/// let go, says no second hint during its pull, which outlasts 3x the p90 too.
#[test]
fn a_routed_run_hinted_during_its_pull_names_the_pull_once() {
    let case = outputs_case("client-outputs-pull-hint", &BIN);
    let command = [r".\tool.exe", "wait", "go", "write", r"bin\new.txt", "hinted"];
    let history = ssh_steps(&case, "history", &["ok"; 15]);
    write(&case, "go", "");
    // The one routed run is cold and warms the builder's work folder, and `seed_warm` makes the five warm samples from
    // its cold sample.
    let outcome = finish(client_gate(&case, "history.log", &history, &command));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let hint = Regex::new(ANY_HINT).expect("the pattern is valid");
    // Each span in seconds or, for a hint a starved watch says 90 s or more into its phase, in minutes.
    let pulling = Regex::new(r"gate: still running after \d+ (?:s|min), \d+x its usual p90 of 1 s; pulling outputs from builder for \d+ (?:s|min)\n")
        .expect("the pattern is valid");
    let running_on = Regex::new(r"gate: still running after \d+ (?:s|min), \d+x its usual p90 of 1 s; running on builder for \d+ (?:s|min)\n")
        .expect("the pattern is valid");
    // The PC must lack the output, or the box packs nothing and no pull is made.
    let take_output = |case: &Case| {
        let built = case.folder().join("bin").join("new.txt");
        if built.exists() {
            fs::remove_file(&built).expect("the output can be removed");
        }
    };

    seed_warm(&case, " hinted", 1.0, None);
    take_output(&case);
    let release = Go(case.folder().join("release-pull"));
    let mut running = start_held_pull(&case, "pull.log", &release, &command, &PULL_HINTED);
    let taken = running.wait_for_stderr_while_running("the run's push", |stderr| stderr.contains("gate: pushed snapshot"));
    assert_expected(&taken);
    running.wait_for_stderr_while_running("the pull's hint", |stderr| pulling.is_match(stderr));
    fs::write(release.path(), "").expect("the release file can be made");
    let during_pull = running.finish();
    assert_eq!(hint.find_iter(&during_pull.stderr).count(), 1, "one hint: {during_pull:?}");
    assert!(pulling.is_match(&during_pull.stderr), "it names the pull: {during_pull:?}");

    seed(&case, " hinted", 1.0, None);
    take_output(&case);
    fs::remove_file(case.folder().join("go")).expect("the go file can be removed");
    let go = Go(case.folder().join("builder").join("work").join(key_of(&events(&case))).join("go"));
    let release = Go(case.folder().join("release-run"));
    let progress = Regex::new(r"(?m)^gate: pulling outputs: ").expect("the pattern is valid");
    let mut running = start_held_pull(&case, "run.log", &release, &command, &PULL_HELD);
    let taken = running.wait_for_stderr_while_running("the run's push", |stderr| stderr.contains("gate: pushed snapshot"));
    assert_expected(&taken);
    running.wait_for_stderr_while_running("the run call's hint", |stderr| running_on.is_match(stderr));
    fs::write(go.path(), "").expect("the go file can be made");
    // Two progress lines: the pull has run past 3x the p90 as its run counts, the hint already said.
    running.wait_for_stderr_while_running("the pull's progress", |stderr| progress.find_iter(stderr).count() >= 2);
    fs::write(release.path(), "").expect("the release file can be made");
    let both = running.finish();

    assert_eq!(hint.find_iter(&both.stderr).count(), 1, "one hint across both phases: {both:?}");
    assert!(running_on.is_match(&both.stderr), "it names the run call: {both:?}");
}

/// The pause before the retried outputs call of [`a_pull_retried_names_its_phase_time_from_the_pull_s_start`], in
/// milliseconds and in whole seconds.
const PULL_RETRY_PAUSE: (&str, u64) = ("2000", 2);

/// The pull's first outputs call fails before the banner and the retry waits [`PULL_RETRY_PAUSE`]. Under
/// `--test-remote-hint-from-pull` the hint is due only during the pull, 3 s after its start against a p90 of 1 s; the
/// retried call is held until the hint is said, by either call's watch, so the case asks no order of the retry and the
/// hint. Due 3 s into the pull, the hint names a phase of at least the pause either way; that the phase counts from the
/// pull's start, never the call's, is the client's unit test of the hint's times.
#[test]
fn a_pull_retried_names_its_phase_time_from_the_pull_s_start() {
    let case = outputs_case("client-outputs-pull-retried", &BIN);
    let command = [r".\tool.exe", "write", r"bin\new.txt", "retried"];
    let history = ssh_steps(&case, "history", &["ok"; 15]);
    // The one routed run is cold and warms the builder's work folder, and `seed_warm` makes the five warm samples from
    // its cold sample.
    let outcome = finish(client_gate(&case, "history.log", &history, &command));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    seed_warm(&case, " retried", 1.0, None);
    // The PC must lack the output, or the box packs nothing and no pull is made.
    fs::remove_file(case.folder().join("bin").join("new.txt")).expect("the output can be removed");
    let release = Go(case.folder().join("release"));
    let steps = ssh_steps(
        &case,
        "ssh",
        &["ok", "ok", "fail-banner", &format!("bytes-hold 100 {}", shown(release.path()))],
    );
    let tuned = Tuned {
        extra: &PULL_HINTED,
        pause: PULL_RETRY_PAUSE.0,
        ..Tuned::default()
    };
    // In seconds or, for a hint a starved watch says 90 s or more into the pull, in minutes.
    let pulling =
        Regex::new(r"gate: still running after \d+ (?:s|min), \d+x its usual p90 of 1 s; pulling outputs from builder for (\d+) (s|min)\r?\n")
            .expect("the pattern is valid");

    let mut running = start(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));
    let taken = running.wait_for_stderr_while_running("the run's push", |stderr| stderr.contains("gate: pushed snapshot"));
    assert_expected(&taken);
    running.wait_for_stderr_while_running("the pull's hint", |stderr| pulling.is_match(stderr));
    fs::write(release.path(), "").expect("the release file can be made");
    // The stand-in's 100 bytes are no archive, so the install fails: the case reads the hint alone.
    let outcome = running.finish();

    assert!(
        outcome
            .stderr
            .contains("gate: builder did not answer the ssh banner; trying again (1 of "),
        "the first outputs call was made again: {outcome:?}"
    );
    let found = pulling.captures(&outcome.stderr).expect("the pull's hint");
    let figure: u64 = found[1].parse().expect("a whole number");
    let phase = if &found[2] == "min" { figure * 60 } else { figure };
    assert!(
        phase >= PULL_RETRY_PAUSE.1,
        "the pull's phase is at least the pause, due 3 s into the pull: {phase} s: {outcome:?}"
    );
}

#[test]
fn a_routed_pull_says_its_start_with_the_box_s_size() {
    let case = outputs_case("client-outputs-pull-start", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &WRITE_BUILT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let size = box_outputs_size(&outcome.stderr);
    assert!(size > 0 && size < 50_000, "a one-file archive is said as 0.0 MB: {size} bytes");
    let start = "gate: pulling outputs from builder: 1 file(s), 0.0 MB";
    let said = outcome.stderr.lines().position(|line| line == start);
    let installed = outcome.stderr.lines().position(|line| line.starts_with("gate: outputs: 1 file(s)"));
    assert!(said.is_some() && said < installed, "the start line, then the end line: {outcome:?}");
    assert_eq!(outcome.stderr.matches(start).count(), 1, "said once: {outcome:?}");
    assert!(log_texts(&case.folder().join("out.log")).contains(start), "the log has it too");
}

#[test]
fn a_long_pull_says_its_progress_every_period() {
    let case = outputs_case("client-outputs-pull-progress", &BIN);
    let release = Go(case.folder().join("release"));
    // The box's size line names a size, so a progress line with bytes in says how much of it and how long is left.
    let progress =
        Regex::new(r"(?m)^gate: pulling outputs: \d+\.\d MB of \d+\.\d MB, \d+\.\d MB/s, about \d+ (s|min) left\r?$").expect("the line's pattern");

    let mut running = start_held_pull(&case, "out.log", &release, &WRITE_BUILT, &PULL_HELD);
    running.wait_for_stderr_while_running("two progress lines", |stderr| progress.find_iter(stderr).count() >= 2);
    fs::write(release.path(), "").expect("the release file can be made");
    let outcome = running.finish();

    assert!(progress.find_iter(&outcome.stderr).count() >= 2, "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(progress.find_iter(&log).count() >= 2, "the log has them too: {log}");
}

#[test]
fn a_passing_pull_s_end_line_says_the_fetch_alone() {
    let case = outputs_case("client-outputs-pull-end", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &WRITE_BUILT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = Regex::new(ONE_INSTALLED).expect("the line's pattern");
    let found = line.captures(&outcome.stderr);
    assert!(found.is_some(), "{outcome:?}");
    let found = found.expect("the end line");
    let whole: f64 = found[1].parse().expect("the step's seconds");
    let pulled: f64 = found[2].parse().expect("the fetch's seconds");
    assert!(pulled <= whole, "the fetch alone is within the whole step: {outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: pulling outputs ended"),
        "a passing pull says no early end: {outcome:?}"
    );
    let installing = outcome.stderr.find("gate: installing outputs: 1 file(s)");
    let installed = line.find(&outcome.stderr).map(|found| found.start());
    assert!(
        matches!((installing, installed), (Some(start), Some(end)) if start < end),
        "the install says its start before its end line: {outcome:?}"
    );
}

#[test]
fn a_stopped_pull_says_how_much_it_received() {
    let case = outputs_case("client-outputs-pull-stopped", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("bytes-hold {PULL_BYTES} {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "outputs", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };

    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &WRITE_BUILT);
    gate.env(VOLUME_STEP_VARIABLE, "ok");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    // The cut can come before the stand-in's write or between any two of the raw copy's 64 KiB reads: whatever the bytes
    // by then, the early end says the count the watchdog's line says, both read at the cut.
    let stopped = Regex::new(&format!(
        r"(?m)^{} after (\d+(?:\.\d)?) (B|KiB|MiB) in \d+ s ",
        regex::escape(FETCH_STOPPED_LINE)
    ))
    .expect("the line's pattern");
    let found = stopped.captures(&outcome.stderr);
    assert!(found.is_some(), "the watchdog's line: {outcome:?}");
    let found = found.expect("the watchdog's line");
    let unit = match &found[2] {
        "B" => 1.0,
        "KiB" => 1024.0,
        _ => 1_048_576.0,
    };
    let watchdog_bytes: f64 = found[1].parse::<f64>().expect("a figure") * unit;
    let ended = Regex::new(PULL_ENDED_ANY).expect("the line's pattern");
    let at = ended.find(&outcome.stderr).map(|found| found.start());
    let received = ended_megabytes(&outcome.stderr);
    // Each line rounds to its own tenth; one 64 KiB read more or fewer (0.0625 MB) is past what the two roundings allow.
    assert!(
        (received - watchdog_bytes / 1_048_576.0).abs() <= 0.051,
        "the early end's {received} MB and the watchdog's {watchdog_bytes} bytes are one count: {outcome:?}"
    );
    let stalled = outcome.stderr.find(STALLED_LINE);
    assert!(at.is_some() && at < stalled, "the early end, then the existing lines: {outcome:?}");
}

#[test]
fn a_passing_run_installs_its_fetched_outputs() {
    let case = outputs_case("client-outputs-fetch", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
    let installed = fs::read_to_string(case.folder().join("bin").join("new.txt")).expect("the built file is installed");
    assert_eq!(installed, "built", "the box's content");
    let line = regex::Regex::new(ONE_INSTALLED).expect("the line's pattern");
    assert!(line.is_match(&outcome.stderr), "{outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(!pending_marker(&case).exists(), "the outputs step completed: {outcome:?}");
    assert!(!outcome.stderr.contains("not brought back"), "{outcome:?}");
}

/// The installed output's last write is the time the run's snapshot was taken: not before the gate started, not after
/// it ended, and before the box's command marked [`RAN`]. The command writes the output a second after that mark, so
/// the box's own last write, which the archive carries in whole seconds, falls after it.
#[test]
fn a_routed_build_s_installed_outputs_carry_the_snapshot_time() {
    let case = outputs_case("client-outputs-snapshot-time", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "mark", RAN, "sleep", "1000", "write", r"bin\new.txt", "built"];
    let before = SystemTime::now();

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    let after = SystemTime::now();
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let last_write = |path: &Path| fs::metadata(path).and_then(|metadata| metadata.modified()).expect("a last write");
    let installed = last_write(&case.folder().join("bin").join("new.txt"));
    let marked = last_write(&work_folder(&case).join(RAN));
    assert!(installed >= before, "not before the gate started: {installed:?}, {before:?}");
    assert!(installed <= after, "not after the gate ended: {installed:?}, {after:?}");
    assert!(installed < marked, "taken before the box's command ran: {installed:?}, {marked:?}");
}

/// The builder streams more than the fetch cap the lowered outputs budget gives (`--test-remote-outputs-budget-bytes
/// 1 MiB`, so 1 MiB + 1 MiB/64 + 1 MiB of slack, said as `2.0 MiB`): a cut, but the run keeps its passing status, the
/// partial archive is removed and nothing is installed.
#[test]
fn an_outputs_call_past_the_fetch_cap_keeps_the_pass_and_brings_nothing_back() {
    let case = outputs_case("client-outputs-fetch-cap", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "garbage 3000000"]);
    let tuned = Tuned {
        extra: &["--test-remote-outputs-budget-bytes", "1048576"],
        ..Tuned::default()
    };
    let command = [r".\tool.exe", "write", r"bin\new.txt", "built"];

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    let line = "gate: remote outputs not brought back: the archive passed 2.0 MiB";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "{outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and no stage are left");
    assert!(!case.folder().join("bin").join("new.txt").exists(), "nothing is installed");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
    assert_eq!(cap_record_text(&case).as_deref(), Some(r#"{"v":1,"hits":1}"#), "the hit is counted");
}

/// The line of the `hits`-th fetch in a row past the cap, which fails its run.
fn capped_again(hits: u64) -> String {
    format!("gate: the builder's outputs passed the cap again, {hits} runs in a row; this run fails")
}

/// A run between two fetches past the cap: its calls take `steps`, under the seams `more`, for `command`.
struct Between<'b> {
    steps: &'b [&'b str],
    more: &'b [&'b str],
    command: &'b [&'b str],
}

/// The outputs cap record one hit in is planted (a first hit keeps its pass and writes exactly that record, as
/// `an_outputs_call_past_the_fetch_cap_keeps_the_pass_and_brings_nothing_back` proves), then the run `between` once
/// `prepare` has readied the case: the run between, the case's outputs cap record after it, and the planted record's
/// path. The run takes its steps from a file of its own: a call the watchdog kills before the stand-in has logged it
/// leaves its step untaken, which a shared file would hand to a later run's first call.
fn between_two_hits(case: &Case, prepare: impl FnOnce(&Case), between: &Between<'_>) -> (Outcome, Option<String>, PathBuf) {
    let planted = plant_cap_hit(case, 1);
    prepare(case);
    let steps = ssh_steps(case, "between", between.steps);
    let middle = low_budget_run_with(case, &steps, "second.log", between.more, between.command);
    let after = cap_record_text(case);
    (middle, after, planted)
}

/// The box's work folder is fresh, so the run between packs nothing.
#[test]
fn a_box_that_packs_nothing_between_two_fetches_past_the_cap_clears_the_count() {
    let case = outputs_case("client-outputs-cap-then-nothing", &BIN);
    let between = Between {
        steps: &["ok", "ok"],
        more: &[],
        command: &[r".\tool.exe", "out", "ran there"],
    };

    let (middle, after, planted) = between_two_hits(&case, |_| {}, &between);

    assert_eq!(middle.code, Some(0), "{middle:?}");
    assert!(middle.stderr.contains("gate-remote-outputs: 0"), "the box packed nothing: {middle:?}");
    assert_eq!(after, None, "a box that packed nothing clears the count: {middle:?}");
    assert!(!planted.exists(), "the planted record is gone: {middle:?}");
}

#[test]
fn a_ctrl_c_during_a_fetch_between_two_fetches_past_the_cap_leaves_the_count() {
    let case = outputs_case("client-outputs-cap-then-ctrl-c", &BIN);
    let hold = format!("bytes-hold 100 {}", never(&case));
    let between = Between {
        steps: &["ok", "ok", &hold],
        more: &["--test-remote-interrupt-at", "outputs"],
        command: &WRITE_BUILT,
    };

    let (middle, after, _) = between_two_hits(&case, |_| {}, &between);

    assert_eq!(middle.code, Some(CONTROL_C_EXIT), "{middle:?}");
    assert_eq!(
        after.as_deref(),
        Some(r#"{"v":1,"hits":1}"#),
        "a Ctrl+C during the fetch leaves the count: {middle:?}"
    );
}

#[test]
fn a_fetch_the_watchdog_stops_between_two_fetches_past_the_cap_clears_the_count() {
    let case = outputs_case("client-outputs-cap-then-stalled", &BIN);
    let hold = format!("bytes-hold 100 {}", never(&case));
    let between = Between {
        steps: &["ok", "ok", &hold],
        more: &["--test-remote-watch-call", "outputs", "--test-stall-ms", WATCHED_MS],
        command: &WRITE_BUILT,
    };

    let (middle, after, planted) = between_two_hits(&case, |_| {}, &between);

    assert_eq!(middle.code, Some(124), "{middle:?}");
    fetch_stopped_at(&middle.stderr, 100);
    assert_eq!(after, None, "a fetch the watchdog stopped clears the count: {middle:?}");
    assert!(!planted.exists(), "the planted record is gone: {middle:?}");
}

/// The fetch between ends whole, under the cap; the Ctrl+C comes during its install.
#[test]
fn a_ctrl_c_during_an_install_between_two_fetches_past_the_cap_clears_the_count() {
    let case = outputs_case("client-outputs-cap-then-install-ctrl-c", &BIN);
    let between = Between {
        steps: &["ok", "ok", "ok"],
        more: &["--test-remote-interrupt-at", "install"],
        command: &[r".\tool.exe", "write", r"bin\a.txt", "a", "write", r"bin\b.txt", "b"],
    };

    let (middle, after, planted) = between_two_hits(&case, |_| {}, &between);

    assert_eq!(middle.code, Some(CONTROL_C_EXIT), "{middle:?}");
    assert!(middle.stderr.contains("files were installed before the interrupt"), "{middle:?}");
    assert_eq!(after, None, "a fetch that ended whole clears the count: {middle:?}");
    assert!(!planted.exists(), "the planted record is gone: {middle:?}");
}

/// The second fetch in a row past the cap fails the run, saying so after the cut's own line, and the record is kept, so
/// the third fails too. The record one hit in is planted.
#[test]
fn a_second_outputs_call_past_the_fetch_cap_in_a_row_fails_the_run_and_so_does_a_third() {
    let case = outputs_case("client-outputs-cap-twice", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", PAST_THE_CAP, "ok", "ok", PAST_THE_CAP]);
    plant_cap_hit(&case, 1);

    let second = low_budget_run(&case, &steps, "second.log", &WRITE_BUILT);
    let after_second = cap_record_text(&case);
    let third = low_budget_run(&case, &steps, "third.log", &WRITE_BUILT);

    assert_eq!(second.code, Some(1), "{second:?}");
    let cut = second.stderr.find(CAPPED_LINE).expect("the cut's line");
    let again = second.stderr.find(&capped_again(2)).expect("the line saying the cap was passed again");
    assert!(cut < again, "the cut's line comes first: {second:?}");
    assert_eq!(after_second.as_deref(), Some(r#"{"v":1,"hits":2}"#), "{second:?}");
    assert_eq!(third.code, Some(1), "{third:?}");
    assert!(third.stderr.contains(&capped_again(3)), "{third:?}");
    assert_eq!(
        outputs_leftovers(&case),
        Vec::<PathBuf>::new(),
        "the archive and no stage are left: {third:?}"
    );
    assert!(!case.folder().join("bin").join("new.txt").exists(), "nothing is installed: {third:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {third:?}");
    assert_eq!(cap_record_text(&case).as_deref(), Some(r#"{"v":1,"hits":3}"#), "{third:?}");
}

/// The outputs brought back between two fetches past the cap clear the count: the record one hit in is planted, and the
/// fetch that brings them back clears it.
#[test]
fn outputs_brought_back_between_two_fetches_past_the_cap_clear_the_count() {
    let case = outputs_case("client-outputs-cap-then-back", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let planted = plant_cap_hit(&case, 1);

    let back = low_budget_run(&case, &steps, "second.log", &WRITE_BUILT);
    let after_back = cap_record_text(&case);

    assert_eq!(back.code, Some(0), "{back:?}");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "the outputs came back");
    assert_eq!(after_back, None, "outputs brought back clear the count");
    assert!(!planted.exists(), "the planted record is gone: {back:?}");
}

/// The record one hit in is planted, and the fetch between, failing another way, clears the count.
#[test]
fn a_fetch_failing_another_way_between_two_fetches_past_the_cap_clears_the_count() {
    let case = outputs_case("client-outputs-cap-then-failed-fetch", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "exit 3"]);
    let planted = plant_cap_hit(&case, 1);

    let failed = low_budget_run(&case, &steps, "second.log", &WRITE_BUILT);
    let after_failed = cap_record_text(&case);

    assert_eq!(failed.code, Some(1), "{failed:?}");
    assert!(
        failed
            .stderr
            .contains("gate: remote outputs not brought back: the outputs call failed (status 3)"),
        "{failed:?}"
    );
    assert_eq!(after_failed, None, "a fetch that failed another way clears the count");
    assert!(!planted.exists(), "the planted record is gone: {failed:?}");
}

/// A failing run makes no outputs call, so it leaves the count: the record one hit in is planted, and the failing run
/// leaves it.
#[test]
fn a_failing_run_between_two_fetches_past_the_cap_leaves_the_count() {
    let case = outputs_case("client-outputs-cap-then-failing-run", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let failing = [r".\tool.exe", "write", r"bin\new.txt", "built", "exit", "3"];
    plant_cap_hit(&case, 1);

    let failed = low_budget_run(&case, &steps, "second.log", &failing);
    let after_failed = cap_record_text(&case);

    assert_eq!(failed.code, Some(3), "{failed:?}");
    assert_eq!(after_failed.as_deref(), Some(r#"{"v":1,"hits":1}"#), "the failing run leaves the count");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

#[test]
fn a_failing_run_with_no_test_results_glob_makes_no_outputs_call() {
    let case = outputs_case("client-outputs-failing", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\built.txt", "box", "exit", "3"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new());
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}
