//! What a routed run counts and times: its git processes, release phases, cold ceiling and wedged-volume fallback.

use std::path::Path;

use gate_win32::NamedEvent;
use gate_wire::stamp::unstamped;
use regex::Regex;
use std::fs;

use super::client::{
    BIN, BOOTED, Tuned, client_case, client_gate, client_gate_tuned, fallbacks, finish_with_pid, outputs_case, own, stuck_event_name,
};
use super::faults::HANG_GUARD_BOUND;
use super::repo::HOST;
use super::runs::{COLD_NOTE, git_starts, last_request, pair_case, routed_release, sibling_repository};
use crate::support::{Outcome, calls, events, finish, log_texts, shown, ssh_steps};

/// The most git processes the simple pass below starts, on the PC and the box together, children of git counted. Among
/// them are the PC's `rev-parse --verify -q HEAD` that every routed run asks for its `SourceRevisionId`, and the box's
/// `git grep` of the snapshot's `.gitattributes` files for the LFS filter, before the checkout.
const SIMPLE_PASS_GIT_STARTS: usize = 32;

/// The simple pass of a single repository with no outputs, its git processes counted through `GIT_TRACE2_EVENT`, which
/// the stand-in passes on to the box's gate and every git it starts: a merged call that comes apart shows here.
#[test]
fn a_simple_routed_run_starts_at_most_its_counted_git_processes() {
    let case = client_case("client-git-starts");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let traces = case.folder().join(".tmp").join("git-trace2");
    fs::create_dir_all(&traces).expect("the trace folder can be made");
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there", "exit", "3"]);
    gate.env("GIT_TRACE2_EVENT", &traces);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    let starts = git_starts(&traces);
    let listed = starts.join("\n");
    assert!(
        starts.iter().any(|argv| argv.contains(r#""push","--no-verify""#)),
        "the PC's push is counted:\n{listed}"
    );
    assert!(
        starts
            .iter()
            .any(|argv| argv.contains(r#""init","-q""#) || argv.contains(r#""cat-file","-e""#)),
        "the box's git is counted:\n{listed}"
    );
    assert!(
        starts.len() <= SIMPLE_PASS_GIT_STARTS,
        "{} git processes, more than {SIMPLE_PASS_GIT_STARTS}:\n{listed}",
        starts.len()
    );
}

/// The git subcommand of a traced process's `argv`: its first word after git's own that is no option of git itself, nor
/// the value of one that takes its value as a word of its own; empty when it has none.
fn git_verb(argv: &str) -> String {
    let words: Vec<String> = serde_json::from_str(argv).expect("a traced argv is a list of words");
    let mut words = words.into_iter().skip(1);
    while let Some(word) = words.next() {
        if ["-c", "-C", "--git-dir", "--work-tree"].contains(&word.as_str()) {
            words.next();
        } else if !word.starts_with('-') {
            return word;
        }
    }
    String::new()
}

/// The most git processes a run with a sync-back starts, on the PC and the box together, children of git counted: in
/// all, and for each verb the sync-back's own calls use.
struct SyncBackStarts {
    total: usize,
    verbs: [(&'static str, usize); 6],
}

/// Those of a pair whose two repositories each changed one file.
const PAIR_SYNC_BACK_STARTS: SyncBackStarts = SyncBackStarts {
    total: 121,
    verbs: [
        ("rev-parse", 15),
        ("add", 6),
        ("write-tree", 6),
        ("diff-tree", 4),
        ("rev-list", 10),
        ("apply", 4),
    ],
};

/// Those of a single repository that changed one file.
const SINGLE_SYNC_BACK_STARTS: SyncBackStarts = SyncBackStarts {
    total: 58,
    verbs: [
        ("rev-parse", 7),
        ("add", 3),
        ("write-tree", 3),
        ("diff-tree", 2),
        ("rev-list", 5),
        ("apply", 1),
    ],
};

/// Fails when the git processes traced into `traces` are more than `most` in all or for one of its verbs, naming every
/// count and every process.
fn assert_git_starts_within(traces: &Path, most: &SyncBackStarts) {
    let starts = git_starts(traces);
    let counted: Vec<(&str, usize)> = most
        .verbs
        .iter()
        .map(|(verb, _)| (*verb, starts.iter().filter(|argv| git_verb(argv) == *verb).count()))
        .collect();
    let within = counted.iter().zip(&most.verbs).all(|((_, count), (_, ceiling))| count <= ceiling);
    assert!(
        starts.len() <= most.total && within,
        "{} git processes of at most {}, {counted:?} of at most {:?}:\n{}",
        starts.len(),
        most.total,
        most.verbs,
        starts.join("\n")
    );
}

/// A single repository's run whose one changed file comes back, its git processes counted as the simple pass's are: a
/// sync-back that asks git twice for one answer shows here.
#[test]
fn a_sync_back_starts_at_most_its_counted_git_processes() {
    let case = client_case("client-git-back");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let traces = case.folder().join(".tmp").join("git-trace2");
    fs::create_dir_all(&traces).expect("the trace folder can be made");
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]);
    gate.env("GIT_TRACE2_EVENT", &traces);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(case.folder().join("made-on-box.txt").exists(), "the change came back: {outcome:?}");
    assert_git_starts_within(&traces, &SINGLE_SYNC_BACK_STARTS);
}

/// A pair's run whose two repositories each bring one changed file back, its git processes counted the same way.
#[test]
fn a_pair_sync_back_starts_at_most_its_counted_git_processes() {
    let (case, _, name, sibling) = pair_case("cl-git-pair-back", &[], sibling_repository);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let traces = case.folder().join(".tmp").join("git-trace2");
    fs::create_dir_all(&traces).expect("the trace folder can be made");
    let on_sibling = format!(r"..\{name}\made-on-sibling.txt");
    let command = [r".\tool.exe", "mark", "made-on-box.txt", "mark", &on_sibling];
    let mut gate = client_gate(&case, "out.log", &steps, &command);
    gate.env("GIT_TRACE2_EVENT", &traces);

    let outcome = finish(gate);
    let synced = sibling.join("made-on-sibling.txt").exists();
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        case.folder().join("made-on-box.txt").exists(),
        "the main repository's change came back: {outcome:?}"
    );
    assert!(synced, "the sibling's change came back: {outcome:?}");
    assert_git_starts_within(&traces, &PAIR_SYNC_BACK_STARTS);
}

/// The command makes a file the sync-back brings and one the outputs fetch brings, so each transfer is named.
#[test]
fn a_routed_pass_splits_its_time() {
    let case = outputs_case("client-pass-split", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\new.txt", "built", "mark", "made-on-box.txt"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
    let line = Regex::new(concat!(
        r"(?m)^gate: passed in \d+ s on builder ",
        // The case's first run meets a new work folder: its 3600 s ceiling is raised to 5400 s.
        r"\(load-adjusted \d+ s, ceiling 5400 s; command \d+ s, push \d+ s",
        r"(?:, snapshot \d+ s)?(?:, preflight \d+ s)?(?:, back check \d+ s)?, sync-back \d+ s, outputs \d+ s",
        r"(?:, install \d+ s)?\)\. Full output: .*out\.log\r?$",
    ))
    .expect("the pattern is valid");
    assert!(line.is_match(&outcome.stdout), "{outcome:?}");
    assert!(!outcome.stdout.contains("wall clock"), "{outcome:?}");
}

/// A routed run that installs an output names every part of its time in its release's `phases`: the snapshot, the
/// preflight and the install beside the parts the passed line always gives.
#[test]
fn a_routed_release_names_the_snapshot_preflight_and_install_phases() {
    let case = outputs_case("client-phases-named", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let events = events(&case);
    let released = events.iter().find(|event| event["event"] == "release").expect("the run is released");
    let phases = released["phases"].as_object().expect("a routed release has phases");
    let missing: Vec<&str> = ["snapshot", "preflight", "command", "push", "outputs", "install"]
        .into_iter()
        .filter(|name| !phases.contains_key(*name))
        .collect();
    assert_eq!(missing, Vec::<&str>::new(), "{phases:?}");
}

#[test]
fn a_routed_release_says_the_peak_commit_the_box_said_and_the_line_is_hidden() {
    let case = client_case("client-peak-commit");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "commit-mib", "256"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let released = routed_release(&case);
    assert!(
        released["peakCommitMiB"].as_u64().is_some_and(|peak| (256..1024).contains(&peak)),
        "the command held 256 MiB on the builder: {released}"
    );
    let log = log_texts(&case.folder().join("out.log"));
    assert!(!log.contains("gate-remote-peak-commit:"), "not in the log: {log}");
    assert!(!outcome.stderr.contains("gate-remote-peak-commit:"), "nor on the console: {outcome:?}");
}

#[test]
fn a_routed_release_whose_box_said_no_peak_commit_has_no_key_for_it() {
    let case = client_case("client-no-peak-commit");
    // The run call answers 0 with nothing said.
    let steps = ssh_steps(&case, "ssh", &["ok", "exit 0"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let released = routed_release(&case);
    assert!(released.get("peakCommitMiB").is_none(), "{released}");
}

#[test]
fn a_routed_run_s_log_and_release_say_the_box_s_cpu() {
    let case = client_case("client-cpu");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = fs::read_to_string(case.folder().join("out.log")).expect("the log was written");
    let texts: Vec<&str> = log.lines().map(|line| unstamped(line).text).collect();
    let verdict = texts.iter().position(|text| text.starts_with("gate: passed in "));
    let verdict = verdict.expect("the log has the verdict line");
    let total = Regex::new(r"^gate: cpu (\d+\.\d) s \(user (\d+\.\d) s, system (\d+\.\d) s\), (\d+) process(?:es)?$")
        .expect("the pattern is valid")
        .captures(texts[verdict - 1]);
    let total = total.expect("the total stands right before the verdict, its count exact");
    let released = routed_release(&case);
    for (at, field) in [(1, "cpuSeconds"), (2, "cpuUserSeconds"), (3, "cpuSystemSeconds"), (4, "processes")] {
        let logged: f64 = total[at].parse().expect("the line's figures are numbers");
        assert_eq!(released[field].as_f64(), Some(logged), "{field} as the log says it: {released}");
    }
    assert!(released["processes"].as_u64() >= Some(1), "the command's own process: {released}");
    assert!(!log.contains("gate-remote-cpu:"), "the box's line is not in the log: {log}");
    for said in [&outcome.stdout, &outcome.stderr] {
        assert!(!said.contains("gate: cpu"), "the console shows neither line: {outcome:?}");
        assert!(!said.contains("gate-remote-cpu:"), "nor the box's: {outcome:?}");
    }
}

/// The first routed run of a worktree meets a work folder the preflight lays out now: the box is sent twice the
/// ceiling, and the run says so once, naming the warm-up file it lacks. The second run of the worktree is sent its own.
#[test]
fn a_routed_run_in_a_new_work_folder_is_given_a_raised_ceiling_and_told_to_prewarm() {
    let case = client_case("client-cold-ceiling");
    // Each run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(&case, "ssh", &["ok", &fed, "ok", &fed]);
    let tuned = Tuned {
        timeout: "60",
        ..Tuned::default()
    };
    let notes = |outcome: &Outcome| outcome.stderr.lines().filter(|line| *line == COLD_NOTE).count();

    let (first_pid, first) = finish_with_pid(client_gate_tuned(
        &case,
        "first.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there"],
    ));
    let first_request = last_request(&steps);
    let (second_pid, second) = finish_with_pid(client_gate_tuned(
        &case,
        "second.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there"],
    ));
    let release_of = |pid: u32| {
        own(&case, pid)
            .into_iter()
            .find(|event| event["event"] == "release")
            .expect("the run journalled its release")
    };

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "preflight", "run"]);
    assert_eq!(notes(&first), 1, "said once: {first:?}");
    let log = log_texts(&case.folder().join("first.log"));
    assert!(log.lines().any(|line| line == COLD_NOTE), "{log}");
    assert_eq!(first_request["Timeout"], 120, "the box is sent the raised ceiling: {first_request}");
    assert_eq!(notes(&second), 0, "the work folder is there now: {second:?}");
    assert_eq!(last_request(&steps)["Timeout"], 60, "the second run is sent its own ceiling");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
    assert!(
        first.stdout.contains(", ceiling 120 s; command "),
        "the passed line names the raised ceiling: {first:?}"
    );
    assert!(second.stdout.contains(", ceiling 60 s; command "), "{second:?}");
    let (cold, warm) = (release_of(first_pid), release_of(second_pid));
    assert_eq!(cold["cold"], true, "{cold}");
    assert!(warm.get("cold").is_none(), "{warm}");
}

/// The run in a new work folder is given the raised ceiling, then its connection is lost and the builder is
/// unreachable, so it falls back here: the cold note is said once on stderr, and the log of the run here, which keeps
/// its own ceiling, does not say it.
#[test]
fn a_run_that_falls_back_after_the_cold_raise_logs_no_cold_note_in_its_local_log() {
    let case = client_case("client-cold-then-unreachable");
    let steps = ssh_steps(&case, "ssh", &[&format!("boot {BOOTED}"), "out-then-drop", "ok", "fail-other"]);
    let tuned = Tuned {
        timeout: "60",
        extra: &HANG_GUARD_BOUND,
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["unreachable"], "{outcome:?}");
    assert_eq!(
        outcome.stderr.lines().filter(|line| *line == COLD_NOTE).count(),
        1,
        "said once on stderr: {outcome:?}"
    );
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|line| line == "ran here"), "the log is the run here's: {log}");
    assert!(!log.lines().any(|line| line.starts_with("gate: remote cold:")), "{log}");
}

/// A builder's gate of another build is refused at the preflight, before any ceiling is raised: the log of the run
/// here keeps the attempt's refusal line before the fallback line, and holds no cold note.
#[test]
fn a_run_refused_before_the_cold_raise_logs_its_refusal_lines_in_its_local_log() {
    let case = client_case("client-version-before-cold");
    let step = format!("version {}", env!("CARGO_PKG_VERSION"));
    let steps = ssh_steps(&case, "ssh", &[step.as_str()]);
    let tuned = Tuned {
        timeout: "60",
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["version"], "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    let lines: Vec<&str> = log.lines().collect();
    let refused = lines.iter().position(|line| line.starts_with("gate: not routed: builder runs gate "));
    let fell_back = lines.iter().position(|line| *line == "gate: remote builder version; running here");
    assert!(
        matches!((refused, fell_back), (Some(refused), Some(fell_back)) if refused < fell_back),
        "the refusal line, then the fallback line: {log}"
    );
    assert!(!log.lines().any(|line| line.starts_with("gate: remote cold:")), "{log}");
    assert!(!outcome.stderr.contains("gate: remote cold:"), "{outcome:?}");
}

/// A builder whose work volume is wedged refuses the preflight `wedged`, before any call of the run, so the run falls
/// back here; once the event is dropped, the next run's preflight passes and its run stays on the builder.
#[test]
fn a_routed_run_beside_a_wedged_volume_falls_back_wedged_and_a_later_run_runs_on_the_builder() {
    let case = client_case("client-wedged-volume");
    let builder = case.folder().join("builder");
    let event = NamedEvent::create(&stuck_event_name(&builder)).expect("the stuck event can be made");
    let steps = ssh_steps(&case, "ssh", &["ok"]);

    let fell = finish(client_gate(&case, "first.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(fell.code, Some(0), "{fell:?}");
    assert!(fell.stdout.contains("ran here"), "the command ran here: {fell:?}");
    let line = format!("gate: remote {HOST} wedged; running here");
    assert!(fell.stderr.lines().any(|said| said == line), "{fell:?}");
    assert_eq!(calls(&steps), ["preflight"], "the only call made is the preflight: {fell:?}");
    assert_eq!(fallbacks(&events(&case)), ["wedged"], "{fell:?}");

    drop(event);
    let steps = ssh_steps(&case, "ssh-next", &["ok", "ok"]);
    let (pid, ran) = finish_with_pid(client_gate(&case, "second.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.stdout.contains("ran there"), "the command ran on the builder: {ran:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "the second run stayed on the builder");
}

/// A run after one whose command was ended mid-run meets a work folder holding the interrupted-command record, which
/// the box clears what that command wrote from: the run is given the raised ceiling, as in a new work folder.
#[test]
fn a_routed_run_after_an_interrupted_one_gets_the_cold_ceiling() {
    let case = client_case("client-interrupted-cold");
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(&case, "ssh", &["ok", &fed, "ok", &fed]);
    let tuned = Tuned {
        timeout: "60",
        ..Tuned::default()
    };
    let notes = |outcome: &Outcome| outcome.stderr.lines().filter(|line| *line == COLD_NOTE).count();
    let first = finish(client_gate_tuned(
        &case,
        "first.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there"],
    ));
    assert_eq!(first.code, Some(0), "{first:?}");
    let first_request = last_request(&steps);
    let work = first_request["Work"].as_str().expect("the request names its work folder");
    let job = first_request["Job"].as_str().expect("the request names its job");
    // As a command the box's ceiling killed leaves it: written just before the command, of the run's job.
    fs::write(format!("{work}.command"), format!("{} {job}", jiff::Timestamp::now())).expect("the record can be written");

    let second = finish(client_gate_tuned(
        &case,
        "second.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there"],
    ));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "preflight", "run"]);
    assert_eq!(notes(&second), 1, "said once: {second:?}");
    assert_eq!(last_request(&steps)["Timeout"], 120, "the box is sent the raised ceiling");
    assert!(second.stdout.contains(", ceiling 120 s; command "), "{second:?}");
    assert!(
        !Path::new(&format!("{work}.command")).exists(),
        "the run cleared the folder and ended clean"
    );
}
