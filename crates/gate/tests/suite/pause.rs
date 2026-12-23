//! The pause markers: the file a gate waits behind while it waits for a slot under a parent gate whose slot does not
//! cover it, rewritten on every pass of that wait and gone once the wait ends.

use std::fs::{self, File};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use std::{process, thread};

use gate_state::v1::{self, Ticket, TicketKind};

use crate::routing::{remote_claim, routed_case, routed_words, stub};
use crate::support::{
    Case, FAKE_TOOL, GATE, Outcome, Running, critical_words, heavy_words, log_texts, none_words, run_words, shown, wait_until, write_counts,
};

/// The seam that keeps a wait's passes and its still-waiting lines close together.
const POLL: [&str; 2] = ["--test-poll-ms", "20"];
/// As [`POLL`], with an hour's stall window, so a gate holding a slot through a case never stalls however long the case
/// lasts on a loaded machine.
const HOLDER: [&str; 4] = ["--test-poll-ms", "20", "--stall", "3600"];
/// How often a case rewrites a pause marker it stands in for a waiting gate with, well inside the 30 s after which a
/// watchdog reads a marker as stale.
const MARKER_REWRITE: Duration = Duration::from_secs(1);
/// As [`POLL`], with a still-waiting line every 200 ms, so a case can count several passes without a clock of its own.
const HEARTBEATS: [&str; 4] = ["--test-poll-ms", "20", "--test-heartbeat-ms", "200"];
/// The status Windows reports for a process Ctrl+C ended, `STATUS_CONTROL_C_EXIT`, as a signed exit code.
const CONTROL_C_EXIT: i32 = 0xC000_013A_u32.cast_signed();
/// The prefix of a heavy gate's still-waiting line.
const STILL_WAITING: &str = "gate: still waiting for a heavy slot";
/// The prefix of the line a gate says when its pause marker cannot be written.
const CANNOT_WRITE: &str = "gate: could not write the pause marker";
/// The prefix of a critical gate's holds line.
const HOLDS: &str = "gate: holds the machine (critical) at ";
/// The seams of the gate whose watchdog watches it while a heavy gate under it waits: a 5 s stall window, whose CPU
/// floor of 1% of a core (50 ms) takes several of Windows's 15.6 ms CPU ticks to reach, with a sample every 100 ms.
const PARENT_WATCH: [&str; 6] = ["--test-poll-ms", "20", "--test-stall-ms", "5000", "--test-sample-ms", "100"];
/// The seams of the waiting child gate: a still-waiting line every 6 s, longer than the parent's stall window, so that
/// line can never hold the window off by itself, and a slow poll, so its waiting costs almost no CPU.
const CHILD_WAIT: [&str; 4] = ["--test-poll-ms", "200", "--test-heartbeat-ms", "6000"];
/// The seams of a parent gate whose every sample fails, so its watchdog goes by wall time alone, sampled every 100 ms.
const SAMPLER_FAILS: [&str; 5] = ["--test-poll-ms", "20", "--test-sampler-fail", "--test-sample-ms", "100"];
/// The seams of a parent gate sampled every 100 ms.
const SAMPLED: [&str; 4] = ["--test-poll-ms", "20", "--test-sample-ms", "100"];
/// The prefix of the line a gate says when its watchdog cannot list the pause folder.
const CANNOT_READ: &str = "gate: could not read the pause markers in ";
/// The seams of a gate whose hung command its watchdog stalls within one case: a 1.5 s stall window, sampled every
/// 100 ms.
const HUNG_WATCH: [&str; 6] = ["--test-poll-ms", "20", "--test-stall-ms", "1500", "--test-sample-ms", "100"];
/// The seams of a nested gate whose own watchdog stalls its hung command within one case: a 15 s stall window, three
/// of the [`PARENT_WATCH`] windows of the gate above it, with the default 5 s sampling and a slow poll, so its own
/// watching costs too little CPU to hold the parent's window open by itself.
const NESTED_HUNG: [&str; 4] = ["--test-poll-ms", "200", "--test-stall-ms", "15000"];
/// How long a case keeps a nested gate quiet under its parent: over two of the [`PARENT_WATCH`] stall windows.
const QUIET: Duration = Duration::from_secs(12);

/// Starts `case`'s critical gate holding the machine on the case's `go` file, and returns the file and the gate.
fn holding_critical(case: &Case) -> (PathBuf, Running) {
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let critical = case.start(&critical_words("critical.log", &HOLDER, &[FAKE_TOOL, "wait", &go_word, "exit", "0"]));
    critical.wait_for_stderr(HOLDS);
    (go, critical)
}

/// Lets the holder of the `go` file go.
fn let_go(go: &Path) {
    fs::write(go, "").expect("the go file can be made");
}

fn assert_passed(outcome: &Outcome) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
}

/// The names in `case`'s pause folder, sorted; empty when the folder is not there.
fn markers(case: &Case) -> Vec<String> {
    let Ok(entries) = fs::read_dir(v1::paused_dir(&case.root())) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.expect("a pause marker lists").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The start of the process `pid` in Unix epoch milliseconds, or `None` when it does not run.
fn started(pid: u32) -> Option<u64> {
    gate_win32::process_start_of(pid)
        .ok()
        .flatten()
        .map(|start| start.as_millisecond().unsigned_abs())
}

/// The pause marker in `case`'s root of a child of the gate `parent` started at `parent_start`, or `None` when the
/// folder holds none for it.
fn marker_of(case: &Case, parent: u32, parent_start: u64) -> Option<v1::PauseMarker> {
    let names = markers(case);
    assert!(names.len() <= 1, "the pause folder holds at most one marker: {names:?}");
    names
        .first()
        .and_then(|name| v1::parse_pause_name(name))
        .filter(|marker| marker.parent_pid == parent && marker.parent_start_ms == parent_start)
}

/// Creates the file at `path`, or empties it, and sets its last write to now, as a waiting gate writes its pause marker.
fn touch(path: &Path) {
    File::create(path)
        .expect("the marker can be written")
        .set_modified(SystemTime::now())
        .expect("the marker's last write can be set");
}

/// When the file at `path` was last written; `None` when it is gone.
fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// What the command of the parent gate logging to `log` has said: a gate writes its command's stderr lines to its
/// log as they are read, so the log's texts are read.
fn child_stderr(case: &Case, log: &str) -> String {
    log_texts(&case.folder().join(log))
}

/// Returns once the child gate of the parent logging to `log` has said `needle` on its stderr, waiting on the parent as
/// [`wait_showing_child`] does, so a parent that ended first fails the case at once, with what the child said beside it.
fn wait_for_child_stderr(parent: &Running, case: &Case, log: &str, needle: &str) {
    wait_showing_child(parent, case, log, &format!("{needle:?} on the child's stderr"), || {
        child_stderr(case, log).contains(needle)
    });
}

/// Waits on the parent gate's own `wait_until`, and on a failed wait says what the child under it said by then, so a red
/// run shows how far the child got.
fn wait_showing_child(parent: &Running, case: &Case, log: &str, what: &str, check: impl FnMut() -> bool) {
    let said = || format!("what the child said by then:\n{}", child_stderr(case, log));
    wait_showing(parent, what, said, check);
}

/// Waits on `gate`'s own `wait_until`, and on a failed wait says `evidence`, read then, beside its message.
#[expect(clippy::panic, reason = "a wait that failed fails the case again, with the evidence beside it")]
fn wait_showing(gate: &Running, what: &str, evidence: impl Fn() -> String, check: impl FnMut() -> bool) {
    let Err(payload) = catch_unwind(AssertUnwindSafe(|| gate.wait_until(what, check))) else {
        return;
    };
    let message = payload.downcast_ref::<String>().map_or("the wait failed", String::as_str);
    panic!("{message}\n{}", evidence());
}

/// `seams` with the sample trace of the gate they are given to written to `trace`.
fn traced<'a>(seams: &[&'a str], trace: &'a str) -> Vec<&'a str> {
    let mut words = seams.to_vec();
    words.extend(["--test-sample-trace", trace]);
    words
}

/// The paused time each whole line of the sample trace `samples` says the watch had booked by then, in milliseconds.
fn booked_pauses(samples: &str) -> Vec<u64> {
    samples
        .split_inclusive('\n')
        .filter_map(|line| line.strip_suffix('\n')?.rsplit_once(" paused_ms=")?.1.parse().ok())
        .collect()
}

/// Returns once the gate logging to `log`, whose sample trace is at `trace`, has taken three passes from now on that each
/// booked more paused time than the pass before, and its child has said `lines` still-waiting lines. `parent`, that gate
/// or the one above it, ending first fails the case at once, with the trace's last lines and what the child said beside
/// it.
fn wait_for_booked_pause(parent: &Running, case: &Case, (log, trace): (&str, &Path), lines: usize) {
    let samples = || fs::read_to_string(trace).unwrap_or_default();
    let evidence = || {
        let samples = samples();
        let all: Vec<&str> = samples.lines().collect();
        let last = all[all.len().saturating_sub(5)..].join("\n");
        let said = child_stderr(case, log);
        format!("the last of its {} samples:\n{last}\nwhat the child said by then:\n{said}", all.len())
    };
    let seen = booked_pauses(&samples()).len();
    let what = format!("three passes of the gate logging to {log} booking paused time and {lines} still-waiting lines of its child");
    wait_showing(parent, &what, evidence, || {
        let booked = booked_pauses(&samples());
        let grown = booked.windows(2).skip(seen.saturating_sub(1)).filter(|pair| pair[1] > pair[0]).count();
        grown >= 3 && child_stderr(case, log).matches(STILL_WAITING).count() >= lines
    });
}

/// Sets the ceiling in a gate's `words` to `seconds`: the value after the first `--timeout`, which is the outer gate's,
/// since a gate's command and its words come after its own.
fn set_timeout<'a>(words: &mut [&'a str], seconds: &'a str) {
    let flag = words.iter().position(|word| *word == "--timeout").expect("the words name a ceiling");
    words[flag + 1] = seconds;
}

/// The heavy child gate logging to `log`, as an outer gate's command words.
fn child_gate(log: &'static str, seams: &[&'static str]) -> Vec<&'static str> {
    let mut child = vec![GATE];
    child.extend(heavy_words(log, seams, &[FAKE_TOOL, "exit", "0"]));
    child
}

/// The words of a light parent gate logging to `log`, running `command` with the case's own seams.
fn parent_words(log: &'static str, command: &[&'static str]) -> Vec<&'static str> {
    run_words(log, &POLL, command)
}

#[test]
fn a_child_waiting_behind_a_holding_critical_gate_keeps_a_pause_marker_until_it_takes_a_slot() {
    let case = Case::new("a_child_waiting_behind_a_holding_critical_gate_keeps_a_pause_marker_until_it_takes_a_slot");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();

    // The critical gate holds the machine, so the parent lends its heavy child nothing on its light slot, and the child
    // waits behind the critical request and keeps the marker.
    let parent = case.start(&parent_words("parent.log", &child_gate("child.log", &POLL)));
    let parent_pid = parent.id();
    let barrier = format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}");
    wait_for_child_stderr(&parent, &case, "parent.log", &barrier);
    let parent_start = started(parent_pid).expect("the parent gate runs");

    parent.wait_until("the pause marker of the waiting child, naming a child that runs", || {
        marker_of(&case, parent_pid, parent_start).is_some_and(|marker| started(marker.pid) == Some(marker.start_ms))
    });
    let marker = marker_of(&case, parent_pid, parent_start).expect("the marker is there, and names its child");
    assert_eq!(
        marker.parent_pid, parent_pid,
        "the marker names the parent whose slot the child runs under"
    );
    assert_eq!(marker.parent_start_ms, parent_start);

    let_go(&go);
    parent.wait_until("the pause marker going as the child takes its slot", || {
        marker_of(&case, parent_pid, parent_start).is_none()
    });
    assert_passed(&parent.finish());
    assert_passed(&critical.finish());
}

#[test]
fn a_pause_marker_is_rewritten_every_pass_while_the_child_waits() {
    let case = Case::new("a_pause_marker_is_rewritten_every_pass_while_the_child_waits");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();

    let parent = case.start(&parent_words("parent.log", &child_gate("child.log", &POLL)));
    let parent_pid = parent.id();
    wait_for_child_stderr(
        &parent,
        &case,
        "parent.log",
        &format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}"),
    );
    let parent_start = started(parent_pid).expect("the parent gate runs");

    parent.wait_until("the pause marker of the waiting child", || {
        marker_of(&case, parent_pid, parent_start).is_some()
    });
    let marker = marker_of(&case, parent_pid, parent_start).expect("the marker is there");
    let path = v1::paused_dir(&case.root()).join(v1::pause_name(marker.parent_pid, marker.parent_start_ms, marker.pid, marker.start_ms));
    let first = modified(&path).expect("the marker has a last write");

    parent.wait_until("the marker written again on a later pass", || modified(&path) != Some(first));

    let_go(&go);
    assert_passed(&parent.finish());
    assert_passed(&critical.finish());
}

#[test]
fn a_pause_marker_that_cannot_be_written_is_said_once() {
    let case = Case::new("a_pause_marker_that_cannot_be_written_is_said_once");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();
    // The pause folder is a regular file, so no marker can be written under it.
    fs::write(v1::paused_dir(&case.root()), "").expect("the pause folder can be made a file");

    let parent = case.start(&parent_words("parent.log", &child_gate("child.log", &HEARTBEATS)));
    wait_for_child_stderr(
        &parent,
        &case,
        "parent.log",
        &format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}"),
    );
    parent.wait_until("several passes of the child's wait", || {
        child_stderr(&case, "parent.log").matches(STILL_WAITING).count() >= 3
    });
    let text = child_stderr(&case, "parent.log");

    assert_eq!(text.matches(CANNOT_WRITE).count(), 1, "the failing write is said once a wait:\n{text}");

    let_go(&go);
    assert_passed(&parent.finish());
    assert_passed(&critical.finish());
}

#[test]
fn a_pause_marker_is_deleted_when_the_wait_is_interrupted() {
    let case = Case::new("a_pause_marker_is_deleted_when_the_wait_is_interrupted");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();

    // The child queues behind the critical request, writes its pause marker, and is interrupted as it says it waits.
    let mut seams = POLL.to_vec();
    seams.push("--test-interrupt-queued");
    let parent = case.start(&parent_words("parent.log", &child_gate("child.log", &seams)));
    let outcome = parent.finish();

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    let barrier = format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}");
    assert!(
        child_stderr(&case, "parent.log").contains(&barrier),
        "the child queued behind the critical request"
    );
    assert!(markers(&case).is_empty(), "the interrupted child's pause marker is gone");

    let_go(&go);
    assert_passed(&critical.finish());
}

#[test]
fn a_pause_marker_is_deleted_when_the_child_is_lent_its_parents_slot() {
    let case = Case::new("a_pause_marker_is_deleted_when_the_child_is_lent_its_parents_slot");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    // A critical request of this test process that holds the machine: a parent lends nothing while one holds it, so
    // the child waits behind it and keeps its marker.
    let start = gate_win32::process_start_of(process::id())
        .expect("this process's start can be read")
        .expect("this process runs");
    let start_ms = start.as_millisecond().unsigned_abs();
    let mut request = Ticket {
        kind: TicketKind::Critical,
        arrived: 0,
        pid: process::id(),
        start_ms,
        holds: true,
        lends_closed: false,
        heavies_held: false,
        alone: false,
        remote: None,
        pool: None,
        also_pools: Vec::new(),
        pinned: None,
        reason: None,
        expected: None,
    };
    let ticket = v1::ticket_path(&case.root(), process::id(), start_ms);
    v1::write_ticket(&ticket, &request).expect("the critical ticket can be written");

    let parent = case.start(&parent_words("parent.log", &child_gate("child.log", &POLL)));
    let parent_pid = parent.id();
    let parent_start = started(parent_pid).expect("the parent gate runs");
    parent.wait_until("the pause marker of the waiting child", || {
        marker_of(&case, parent_pid, parent_start).is_some()
    });

    // The request still drains once it no longer holds the machine, and the parent lends its slot, whichever index it
    // is, while it does.
    request.holds = false;
    v1::write_ticket(&ticket, &request).expect("the critical ticket can be rewritten");
    parent.wait_until("the pause marker gone as the child is lent its parent's slot", || {
        marker_of(&case, parent_pid, parent_start).is_none()
    });
    assert_passed(&parent.finish());
    let lent = format!("gate: running under the light slot of gate {parent_pid} while a critical request drains; taking no slot");
    assert!(
        child_stderr(&case, "parent.log").contains(&lent),
        "the child left the queue for its parent's slot"
    );
    fs::remove_file(&ticket).expect("the critical ticket can be deleted");
}

#[test]
fn a_parent_whose_child_waits_behind_a_critical_request_is_not_stalled() {
    let case = Case::new("a_parent_whose_child_waits_behind_a_critical_request_is_not_stalled");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();

    // The critical gate holds the machine, so the parent lends its heavy child nothing on its light slot, and the child
    // waits behind the critical request and keeps its pause marker. That marker is not the only stall progress the
    // parent's watchdog sees: any live nested gate in its job is progress too, though the child's still-waiting line
    // comes every 6 s, longer than the parent's 5 s window.
    let child = child_gate("child.log", &CHILD_WAIT);
    let trace = case.folder().join("trace.txt");
    let trace_word = shown(&trace);
    let parent = case.start(&run_words("parent.log", &traced(&PARENT_WATCH, &trace_word), &child));
    let parent_pid = parent.id();
    wait_for_child_stderr(
        &parent,
        &case,
        "parent.log",
        &format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}"),
    );
    let parent_start = started(parent_pid).expect("the parent gate runs");
    parent.wait_until("the pause marker of the waiting child, naming a child that runs", || {
        marker_of(&case, parent_pid, parent_start).is_some_and(|marker| started(marker.pid) == Some(marker.start_ms))
    });

    // The child's first still-waiting line is 6 s into its wait, past the parent's stall window, and the second is one
    // more than that window needs. Any live nested gate holds the stall off, so the paused time its trace says it
    // booked is what shows that the parent's watch counts the pause itself.
    wait_for_booked_pause(&parent, &case, ("parent.log", &trace), 2);

    let_go(&go);
    let outcome = parent.finish();
    assert_passed(&outcome);
    assert!(
        !outcome.stderr.contains("STALLED"),
        "a parent whose child waits behind a critical request is not stalled: {outcome:?}"
    );
    assert_passed(&critical.finish());
}

#[test]
fn a_covered_gate_whose_grandchild_waits_behind_a_critical_request_is_not_stalled() {
    let case = Case::new("a_covered_gate_whose_grandchild_waits_behind_a_critical_request_is_not_stalled");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();

    // The light parent's slot covers the light gate it runs, which hands its own command the parent's marker: the heavy
    // grandchild waits under the parent's light slot, and names its pause marker after the parent, not after the
    // covered gate whose watchdog this case is about.
    let trace = case.folder().join("trace.txt");
    let trace_word = shown(&trace);
    let grandchild = child_gate("grandchild.log", &CHILD_WAIT);
    let mut covered = vec![GATE];
    covered.extend(run_words("covered.log", &traced(&PARENT_WATCH, &trace_word), &grandchild));
    let parent = case.start(&run_words("parent.log", &POLL, &covered));
    let parent_pid = parent.id();
    wait_for_child_stderr(
        &parent,
        &case,
        "covered.log",
        &format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}"),
    );
    let parent_start = started(parent_pid).expect("the parent gate runs");
    parent.wait_until("the pause marker of the waiting grandchild, named after the parent", || {
        marker_of(&case, parent_pid, parent_start).is_some_and(|marker| started(marker.pid) == Some(marker.start_ms))
    });

    // As in the case above, the grandchild's second still-waiting line is one more than the covered gate's stall window
    // needs, and the paused time in the covered gate's own trace shows that its watch counts the pause.
    wait_for_booked_pause(&parent, &case, ("covered.log", &trace), 2);

    let_go(&go);
    let outcome = parent.finish();
    let covered_log = log_texts(&case.folder().join("covered.log"));
    assert_passed(&outcome);
    assert!(
        !covered_log.contains("STALLED"),
        "a covered gate whose grandchild waits behind a critical request is not stalled: {covered_log}"
    );
    assert_passed(&critical.finish());
}

#[test]
fn a_parent_whose_sampler_failed_books_its_child_s_wait_as_paused() {
    let case = Case::new("a_parent_whose_sampler_failed_books_its_child_s_wait_as_paused");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();

    // With its sampler failed the parent goes by wall time alone, and each pass that sees the child's marker books its
    // stretch as paused. What that paused time is left out of, the backstop and the release's `wallSeconds`, unit tests
    // pin. The ceiling stays far past the hang guard, so no kill races the child's start-up, which counts as wall time
    // until its first pass writes the marker.
    let child = child_gate("child.log", &CHILD_WAIT);
    let trace = case.folder().join("trace.txt");
    let trace_word = shown(&trace);
    let parent = case.start(&run_words("parent.log", &traced(&SAMPLER_FAILS, &trace_word), &child));
    let parent_pid = parent.id();
    let barrier = format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}");
    wait_showing_child(&parent, &case, "parent.log", &format!("{barrier:?} on the child's stderr"), || {
        child_stderr(&case, "parent.log").contains(&barrier)
    });
    let parent_start = started(parent_pid).expect("the parent gate runs");
    wait_showing_child(
        &parent,
        &case,
        "parent.log",
        "the pause marker of the waiting child, naming a child that runs",
        || marker_of(&case, parent_pid, parent_start).is_some_and(|marker| started(marker.pid) == Some(marker.start_ms)),
    );

    // The case is about the booking alone, not the stall, so it waits for no still-waiting line.
    wait_for_booked_pause(&parent, &case, ("parent.log", &trace), 0);

    let_go(&go);
    let outcome = parent.finish();
    assert_passed(&outcome);
    assert!(
        outcome.stderr.contains("gate: sampler failed: "),
        "the parent's sampler failed: {outcome:?}"
    );
    assert_passed(&critical.finish());
}

#[test]
fn a_covered_gate_is_not_paused_by_a_sibling_waiting_under_its_parent() {
    let case = Case::new("a_covered_gate_is_not_paused_by_a_sibling_waiting_under_its_parent");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);

    // The covered gate's command chatters until the case has written the sibling's marker, so its stall clock cannot
    // run before the marker is there to be read; then it hangs without output or CPU for longer than any case, so only
    // the stall ends it.
    let chatter = case.folder().join("chatter");
    let chatter_word = shown(&chatter);
    let mut covered = vec![GATE];
    covered.extend(run_words(
        "covered.log",
        &HUNG_WATCH,
        &[FAKE_TOOL, "chatter", &chatter_word, "sleep", "590000"],
    ));
    let parent = case.start(&run_words("parent.log", &POLL, &covered));
    let parent_pid = parent.id();
    wait_for_child_stderr(
        &parent,
        &case,
        "parent.log",
        &format!("gate: running under the light slot of gate {parent_pid}"),
    );
    let parent_start = started(parent_pid).expect("the parent gate runs");

    // A sibling the parent started beside the covered gate waits behind the critical request under the parent's slot:
    // this test process stands in for it, with a waiting ticket and a pause marker named after the parent.
    let sibling = (process::id(), started(process::id()).expect("this process runs"));
    let arrived = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("the clock is past the epoch");
    let ticket = Ticket {
        kind: TicketKind::Heavy,
        arrived: u64::try_from(arrived.as_millis()).expect("the arrival fits in milliseconds"),
        pid: sibling.0,
        start_ms: sibling.1,
        holds: false,
        lends_closed: false,
        heavies_held: false,
        alone: false,
        remote: None,
        pool: None,
        also_pools: Vec::new(),
        pinned: None,
        reason: None,
        expected: None,
    };
    v1::write_ticket(&v1::ticket_path(&case.root(), sibling.0, sibling.1), &ticket).expect("the ticket can be written");
    let paused = v1::paused_dir(&case.root());
    fs::create_dir_all(&paused).expect("the pause folder can be made");
    let marker = paused.join(v1::pause_name(parent_pid, parent_start, sibling.0, sibling.1));
    touch(&marker);

    // The sibling keeps its marker fresh, as a waiting gate rewrites its own on every pass, until the parent ends: a
    // covered gate that counted it would stay paused and never stall.
    let finished = AtomicBool::new(false);
    let outcome = thread::scope(|scope| {
        scope.spawn(|| {
            while !finished.load(Ordering::Relaxed) {
                touch(&marker);
                thread::sleep(MARKER_REWRITE);
            }
        });
        fs::write(&chatter, "").expect("the chatter file can be written");
        let outcome = parent.finish();
        finished.store(true, Ordering::Relaxed);
        outcome
    });
    let_go(&go);
    let covered_log = log_texts(&case.folder().join("covered.log"));
    assert_eq!(outcome.code, Some(124), "the covered gate's hung command fails its parent: {outcome:?}");
    assert!(
        covered_log.contains("gate: STALLED: "),
        "a sibling's wait under the parent is not the covered gate's progress: {covered_log}"
    );
    assert_passed(&critical.finish());
}

#[test]
fn a_pause_folder_the_watchdog_cannot_read_is_said_once() {
    let case = Case::new("a_pause_folder_the_watchdog_cannot_read_is_said_once");
    write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":1}"#);
    let (go, critical) = holding_critical(&case);
    let critical_pid = critical.id();
    // The pause folder is a regular file, so no read of it can list the markers.
    fs::write(v1::paused_dir(&case.root()), "").expect("the pause folder can be made a file");

    // The parent samples every 100 ms and its child says it still waits every 200 ms, so several of the parent's reads
    // fail before the child's fifth still-waiting line.
    let parent = case.start(&run_words("parent.log", &SAMPLED, &child_gate("child.log", &HEARTBEATS)));
    wait_for_child_stderr(
        &parent,
        &case,
        "parent.log",
        &format!("gate: waiting for a heavy slot behind the critical request of gate {critical_pid}"),
    );
    parent.wait_until("several passes of the child's wait", || {
        child_stderr(&case, "parent.log").matches(STILL_WAITING).count() >= 5
    });

    let_go(&go);
    let outcome = parent.finish();
    assert_passed(&outcome);
    let said: Vec<&str> = outcome.stderr.lines().filter(|line| line.starts_with(CANNOT_READ)).collect();
    assert_eq!(said.len(), 1, "the failing read is said once a watch: {outcome:?}");
    assert!(
        said.iter().all(|line| line.ends_with("; a gate under this one pauses nothing")),
        "{said:?}"
    );
    assert_passed(&critical.finish());
}

#[test]
fn a_none_gate_whose_routed_child_is_quiet_for_longer_than_its_stall_window_is_not_stalled() {
    let case = routed_case("a_none_gate_whose_routed_child_is_quiet_for_longer_than_its_stall_window_is_not_stalled");
    let go = case.folder().join("go");
    let steps = shown(&stub(&case, &[&format!("wait {}", shown(&go)), "status 0"]));

    // The heavy child routes beside its no-slot parent, takes the remote slot and waits on the go file: no output, next
    // to no CPU and no new process, as a hook's routed build is under a commit's gate.
    let mut child = vec![GATE];
    child.extend(routed_words("child.log", &steps, &[], &[r".\tool.exe", "out", "hi"]));
    let mut parent = case.start(&none_words("parent.log", &PARENT_WATCH, &child));
    wait_until("the routed child holding the remote slot, or the parent ending", || {
        remote_claim(&case).exists() || !parent.is_running()
    });
    assert!(
        remote_claim(&case).exists(),
        "the child routed and holds the remote slot: {}",
        child_stderr(&case, "parent.log")
    );

    // A parent that ended before two of its stall windows passed is the failure this case is about.
    let held = Instant::now();
    wait_until("two of the parent's stall windows passing, or the parent ending", || {
        held.elapsed() >= QUIET || !parent.is_running()
    });
    let waited_out = parent.is_running();

    let_go(&go);
    let outcome = parent.finish();
    assert!(waited_out, "the parent gate was killed while its routed child ran: {outcome:?}");
    assert_passed(&outcome);
    assert!(
        !outcome.stderr.contains("STALLED"),
        "a no-slot gate whose routed child is quiet is not stalled: {outcome:?}"
    );
}

#[test]
fn a_none_gate_whose_nested_gate_hangs_is_still_ended_by_the_nested_gate_s_own_stall() {
    let case = Case::new("a_none_gate_whose_nested_gate_hangs_is_still_ended_by_the_nested_gate_s_own_stall");

    // The nested gate's command hangs without output or CPU for longer than any case, so only a stall ends it; the
    // parent's window is a third of the nested gate's, so a parent that did not count the nested gate would stall first.
    let mut child = vec![GATE];
    child.extend(run_words("child.log", &NESTED_HUNG, &[FAKE_TOOL, "sleep", "590000"]));
    let outcome = case.start(&none_words("parent.log", &PARENT_WATCH, &child)).finish();

    assert!(
        !outcome.stderr.contains("STALLED"),
        "the parent itself is not stalled while its nested gate lives: {outcome:?}"
    );
    assert_eq!(outcome.code, Some(124), "the parent ends with its command's status: {outcome:?}");
    let child_log = log_texts(&case.folder().join("child.log"));
    assert!(
        child_log.contains("gate: STALLED: "),
        "the nested gate's own watchdog ends its hung command: {child_log}"
    );
}

#[test]
fn a_none_gate_whose_nested_gate_keeps_running_is_still_ended_by_its_own_ceiling() {
    let case = Case::new("a_none_gate_whose_nested_gate_keeps_running_is_still_ended_by_its_own_ceiling");
    let go = case.folder().join("go");
    let go_word = shown(&go);

    // The nested gate never stalls and its command waits on a go file the case writes only after the parent ended: only
    // the parent's 3 s ceiling, or its backstop on a starved machine, can end the parent, whose 1.5 s stall window the
    // nested gate holds off.
    let mut child = vec![GATE];
    child.extend(run_words("child.log", &HOLDER, &[FAKE_TOOL, "wait", &go_word, "exit", "0"]));
    let mut words = none_words("parent.log", &HUNG_WATCH, &child);
    set_timeout(&mut words, "3");
    let outcome = case.start(&words).finish();
    let_go(&go);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with("gate: TIMED OUT after ") || line.starts_with("gate: BACKSTOP: ")),
        "the parent's own ceiling ends it: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("STALLED"), "{outcome:?}");
}
