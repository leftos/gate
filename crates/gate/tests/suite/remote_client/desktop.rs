//! Desktop runs: they never run here, their queue on this PC and a replaced desktop.

use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gate_router::repo_name;
use gate_state::{KernelObject, StateRoot};
use gate_win32::{NamedMutex, OwnedMutexGuard};
use serde_json::{Value, json};
use std::fs;

use super::client::{BUSY_LINE, Tuned, client_case, client_case_of, client_gate_tuned, fallbacks, finish_with_pid, own};
use super::repo::{HOST, REMOTE_WAITING};
use super::runs::{FIRST_BUILDER, base_key, logged_lines};
use crate::routing::routed_words;
use crate::support::{
    Case, Go, Outcome, Running, assert_in_order, calls, events, hold_folder_mutex, log_texts, shown, ssh_steps, start, write_remote_json,
};

/// The `.gate/desktop.toml` pattern a desktop case declares and its routing file allows.
const DESKTOP_PATTERN: &str = "*tool* mark*";
/// What a desktop run says after its builder's fallback head when no builder ran it.
const DESKTOP_NOT_HERE: &str = "; a desktop run never runs here";

/// A routed case of the scripted client (`crate::routing::routed_case`) declaring [`DESKTOP_PATTERN`] in its
/// `.gate/desktop.toml`, with a routing file sending its `*tool*` commands to `host` and allowing the pattern on the
/// desktop; with `second`, the `builders` entry `builder-a`, a Windows builder, matches them too.
fn desktop_case(name: &str, second: bool) -> Case {
    let case = crate::routing::routed_case(name);
    let folder = case.folder();
    fs::create_dir_all(folder.join(".gate")).expect("the .gate folder can be made");
    fs::write(folder.join(".gate").join("desktop.toml"), format!("patterns = ['{DESKTOP_PATTERN}']\n")).expect("the declaration can be written");
    let repo = crate::routing::repo(&case);
    let mut routing = json!({ "host": HOST, "repos": { &repo: ["*tool*"] }, "desktop": { &repo: [DESKTOP_PATTERN] } });
    if second {
        routing["builders"] = json!([{ "host": FIRST_BUILDER, "os": "windows", "repos": { &repo: ["*tool*"] } }]);
    }
    write_remote_json(&case, &routing.to_string());
    case
}

/// Runs `.\tool.exe mark <marker> out ran here`, a desktop command of a [`desktop_case`], as a routed heavy gate whose
/// scripted client takes `steps`: the gate's pid, its outcome and the marker file, which exists only once the command
/// ran here.
fn run_marking(case: &Case, steps: &[&str]) -> (u32, Outcome, PathBuf) {
    let marker = case.folder().join("marker.txt");
    let stub = shown(&crate::routing::stub(case, steps));
    let marked = shown(&marker);
    let words = crate::routing::routed_words("out.log", &stub, &[], &[r".\tool.exe", "mark", &marked, "out", "ran here"]);
    let running = case.start(&words);
    let pid = running.id();
    (pid, running.finish(), marker)
}

/// Asserts the gate `pid` of `case` ended its desktop run, its `outcome`, without running it here: exit 1, a line
/// starting `head` and ending [`DESKTOP_NOT_HERE`], no running-here line, the `marker` absent, `hops` the reasons of the
/// fallback lines journaled for the builders the walk went on from, which the release's `fellBack` names alone, and no
/// `fellBack` at all for a run that never hopped.
fn assert_desktop_ended(case: &Case, (pid, outcome, marker): (u32, &Outcome, &Path), head: &str, hops: &[&str]) {
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with(head) && line.ends_with(DESKTOP_NOT_HERE)),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains("; running here"), "{outcome:?}");
    assert!(!marker.exists(), "the command never ran here: {outcome:?}");
    let own = own(case, pid);
    assert_eq!(fallbacks(&own), hops, "{own:#?}");
    let release = own
        .iter()
        .find(|event| event["event"] == "release")
        .expect("the run journals its release");
    // A hop is a fallback the release names, as on a walk a later builder ends; the end itself adds none.
    match release.get("fellBack") {
        Some(fell_back) => assert_eq!(fell_back, &json!(hops), "{own:#?}"),
        None => assert!(hops.is_empty(), "{own:#?}"),
    }
}

#[test]
fn a_desktop_run_the_builder_refuses_desktop_busy_fails_and_never_runs_here() {
    let case = desktop_case("client-desktop-busy", false);

    let (pid, outcome, marker) = run_marking(
        &case,
        &["err gate: not routed: the builder's desktop stayed busy for 1 s", "refuse desktop"],
    );

    assert!(
        outcome.stderr.contains("gate: not routed: the builder's desktop stayed busy for 1 s\n"),
        "{outcome:?}"
    );
    let line = format!("gate: remote {HOST} desktop{DESKTOP_NOT_HERE}");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_desktop_ended(&case, (pid, &outcome, &marker), &format!("gate: remote {HOST} desktop"), &[]);
}

#[test]
fn a_desktop_run_whose_builder_is_unreachable_fails_and_never_runs_here() {
    let case = desktop_case("client-desktop-unreachable", false);

    let (pid, outcome, marker) = run_marking(&case, &["refuse unreachable"]);

    assert_desktop_ended(&case, (pid, &outcome, &marker), &format!("gate: remote {HOST} unreachable"), &[]);
}

#[test]
fn a_desktop_run_hops_to_the_next_builder_before_it_fails() {
    let case = desktop_case("client-desktop-hops", true);

    let (pid, outcome, marker) = run_marking(&case, &["refuse busy"]);

    assert!(
        outcome.stderr.contains(" busy; trying "),
        "the first builder hands the run on: {outcome:?}"
    );
    assert_desktop_ended(&case, (pid, &outcome, &marker), "gate: remote ", &["busy"]);
    assert!(
        outcome.stderr.lines().any(|line| line.ends_with(&format!(" busy{DESKTOP_NOT_HERE}"))),
        "the second builder's refusal ends the run: {outcome:?}"
    );
}

/// The first line of a locked desktop run waiting in this PC's desktop queue.
const DESKTOP_QUEUED: &str = "gate: waiting in this PC's desktop queue behind another locked desktop run";
/// The start of the line a locked desktop run says each heartbeat while it still waits in the desktop queue.
const DESKTOP_STILL_QUEUED: &str = "gate: still waiting in this PC's desktop queue behind another locked desktop run (";
/// The line a locked desktop run says when a Ctrl+C ends its wait in the desktop queue.
const DESKTOP_QUEUE_INTERRUPTED: &str = "gate: interrupted while waiting in this PC's desktop queue behind another locked desktop run";
/// The seam that bounds a run's wait in the desktop queue at 100 ms: a run that should never queue but does ends
/// `desktop` at once rather than waiting its ceiling.
const SHORT_QUEUE_BOUND: [&str; 2] = ["--test-key-wait-ms", "100"];
/// The `.gate/desktop.toml` session pattern a session case declares and its routing file allows.
const SESSION_PATTERN: &str = "*tool* session*";

/// Takes the desktop queue of the case's state root, as a locked desktop run of another worktree of this PC holds it
/// while its builder runs it; dropping the guard lets it go.
fn hold_desktop_queue(case: &Case) -> OwnedMutexGuard {
    let name = StateRoot::new(&shown(&case.root()), None).object_name(KernelObject::DesktopQueue);
    NamedMutex::open(&name)
        .expect("the desktop queue opens")
        .acquire_owned(Duration::from_secs(5))
        .expect("the desktop queue is free")
}

/// Starts `command` in a [`desktop_case`] as a routed heavy gate logging to `log` whose scripted client takes `steps`,
/// with `extra` before the command and the ceiling `timeout`.
fn start_desktop(case: &Case, log: &str, steps: &[&str], (extra, timeout): (&[&str], &str), command: &[&str]) -> Running {
    let stub = shown(&crate::routing::stub(case, steps));
    let mut words = crate::routing::routed_words(log, &stub, extra, command);
    assert_eq!(words[3], "--timeout", "the ceiling's value follows it");
    words[4] = timeout;
    case.start(&words)
}

/// Starts `.\tool.exe mark <marker> out ran here`, the locked desktop command of a [`desktop_case`], as
/// [`start_desktop`] does: the running gate and its marker file, which exists only once the command ran here.
fn start_marking(case: &Case, log: &str, steps: &[&str], extra: &[&str], timeout: &str) -> (Running, PathBuf) {
    let marker = case.folder().join(format!("{log}.marker"));
    let marked = shown(&marker);
    let running = start_desktop(case, log, steps, (extra, timeout), &[r".\tool.exe", "mark", &marked, "out", "ran here"]);
    (running, marker)
}

/// The events named `name` among `events`.
fn named<'e>(events: &'e [Value], name: &str) -> Vec<&'e Value> {
    events.iter().filter(|event| event["event"] == name).collect()
}

/// Whether a claim under the case's `slots` folder names the gate `pid`.
fn holds_a_claim(case: &Case, pid: u32) -> bool {
    let Ok(entries) = fs::read_dir(case.root().join("slots")) else {
        return false;
    };
    let mut claims = entries
        .map(|entry| entry.expect("a claim entry can be read").path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "json"));
    claims.any(|path| {
        let text = fs::read_to_string(&path).expect("a claim can be read");
        let claim: Value = serde_json::from_str(&text).expect("a claim is JSON");
        claim["pid"] == pid
    })
}

#[test]
fn a_second_locked_desktop_run_waits_on_this_pc_and_takes_no_remote_slot() {
    // The first locked run holds this PC's desktop queue while its builder runs it. The scripted client takes no
    // work-folder key, so the queue alone holds the second out: the worktree is the same, the second could be any other.
    let case = desktop_case("client-desktop-queue", false);
    let go = case.folder().join("go");
    let (first, first_marker) = start_marking(&case, "first.log", &[&format!("wait {}", shown(&go)), "status 0"], &[], "3600");
    first.wait_for_journal_event("take");
    assert!(holds_a_claim(&case, first.id()), "the first run's claim is read as its own");
    let (second, second_marker) = start_marking(&case, "second.log", &["status 0"], &[], "3600");
    let pid = second.id();

    let said = second.wait_for_stderr_where("the second run waits", |said| {
        said.contains(DESKTOP_QUEUED) || said.contains("gate: waiting for a remote slot")
    });

    assert!(said.contains(DESKTOP_QUEUED), "{said}");
    second.wait_until("the queue's line in the log", || logged_lines(&case, "second.log", DESKTOP_QUEUED) == 1);
    let queued = own(&case, pid);
    assert!(named(&queued, "take").is_empty(), "a queued run takes no remote slot: {queued:#?}");
    assert!(!holds_a_claim(&case, pid), "a queued run holds no claim");
    fs::write(&go, "").expect("the go file can be made");
    let first = first.finish();
    let second = second.finish();
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(second.code, Some(0), "{second:?}");
    let ran = own(&case, pid);
    assert!(
        named(&ran, "take").iter().any(|take| take["remote"] == true),
        "once the first ends, the second takes a remote slot: {ran:#?}"
    );
    assert!(!first_marker.exists() && !second_marker.exists(), "neither ran here");
}

/// A [`client_case`] declaring [`DESKTOP_PATTERN`] in its `.gate/desktop.toml`, with a routing file allowing it on the
/// desktop: its desktop runs go through the Rust client, which takes the work folder's key.
fn client_desktop_case(name: &str) -> Case {
    let case = client_case(name);
    let folder = case.folder();
    fs::create_dir_all(folder.join(".gate")).expect("the .gate folder can be made");
    fs::write(folder.join(".gate").join("desktop.toml"), format!("patterns = ['{DESKTOP_PATTERN}']\n")).expect("the declaration can be written");
    let repo = repo_name(&folder.file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST, "slots": 2, "repos": { &repo: ["*tool*"] }, "outputs": { &repo: [] }, "desktop": { &repo: [DESKTOP_PATTERN] }
    });
    write_remote_json(&case, &routing.to_string());
    case
}

#[test]
fn an_ordinary_run_of_a_queued_desktop_run_s_worktree_is_not_refused_busy() {
    // The case holds the desktop queue as another worktree's locked run would. This worktree's locked run waits in the
    // queue holding no key, so an ordinary run of the worktree takes the key at once and runs on the builder.
    let case = client_desktop_case("client-desktop-queue-key");
    let held = hold_desktop_queue(&case);
    let go = Go(case.folder().join("ssh").join("go"));
    let locked_steps = ssh_steps(&case, "locked", &[&format!("hold {}", shown(go.path())), "exit 255"]);
    let marker = case.folder().join("marker.txt");
    let marked = shown(&marker);
    let beating = Tuned {
        extra: &["--test-heartbeat-ms", "1"],
        ..Tuned::default()
    };
    let locked = start(client_gate_tuned(
        &case,
        "locked.log",
        &locked_steps,
        &beating,
        &[r".\tool.exe", "mark", &marked, "out", "ran here"],
    ));
    locked.wait_for_stderr(DESKTOP_QUEUED);
    locked.wait_for_stderr(DESKTOP_STILL_QUEUED);
    assert!(calls(&locked_steps).is_empty(), "a queued run calls no builder");
    let ordinary_steps = ssh_steps(&case, "ordinary", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100"],
        ..Tuned::default()
    };

    let (pid, ordinary) = finish_with_pid(client_gate_tuned(
        &case,
        "ordinary.log",
        &ordinary_steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there"],
    ));

    assert_eq!(ordinary.code, Some(0), "{ordinary:?}");
    assert!(!ordinary.stderr.contains(BUSY_LINE), "the key was free: {ordinary:?}");
    assert!(ordinary.stdout.contains("ran there"), "{ordinary:?}");
    assert_eq!(calls(&ordinary_steps), ["preflight", "run"]);
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new());
    drop(held);
    fs::write(go.path(), "").expect("the go file can be made");
    let locked = locked.finish();
    assert!(locked.stderr.contains(DESKTOP_QUEUED), "{locked:?}");
    assert!(!marker.exists(), "a desktop run never runs here: {locked:?}");
}

#[test]
fn a_ctrl_c_in_the_desktop_queue_abandons_with_no_key_and_no_slot() {
    let case = desktop_case("client-desktop-queue-ctrl-c", false);
    let held = hold_desktop_queue(&case);
    let (running, marker) = start_marking(&case, "out.log", &["status 0"], &["--test-interrupt-queued"], "3600");
    let pid = running.id();

    let outcome = running.finish();

    drop(held);
    assert_eq!(outcome.code, Some(crate::routing::CONTROL_C_EXIT), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[DESKTOP_QUEUED, DESKTOP_QUEUE_INTERRUPTED]);
    let events = own(&case, pid);
    assert_eq!(named(&events, "abandon").len(), 1, "{events:#?}");
    assert!(named(&events, "take").is_empty(), "no slot was taken: {events:#?}");
    assert!(!holds_a_claim(&case, pid), "no claim is left");
    assert!(!marker.exists(), "{outcome:?}");
}

#[test]
fn a_session_and_a_hidden_desktop_run_never_wait_in_the_desktop_queue() {
    let case = desktop_case("client-desktop-queue-session", false);
    let folder = case.folder();
    let declared = format!("patterns = ['{DESKTOP_PATTERN}']\nsession = ['{SESSION_PATTERN}']\n");
    fs::write(folder.join(".gate").join("desktop.toml"), declared).expect("the declaration can be written");
    let repo = crate::routing::repo(&case);
    let routing = json!({
        "host": HOST, "repos": { &repo: ["*tool*"] }, "desktop": { &repo: [DESKTOP_PATTERN] }, "desktopSession": { &repo: [SESSION_PATTERN] }
    });
    write_remote_json(&case, &routing.to_string());
    let held = hold_desktop_queue(&case);

    let session = start_desktop(
        &case,
        "session.log",
        &["status 0"],
        (&SHORT_QUEUE_BOUND, "3600"),
        &[r".\tool.exe", "session", "out", "ran here"],
    )
    .finish();
    let hidden_extra = ["--desktop", "hidden", SHORT_QUEUE_BOUND[0], SHORT_QUEUE_BOUND[1]];
    let (hidden, marker) = start_marking(&case, "hidden.log", &["status 0"], &hidden_extra, "3600");
    let hidden = hidden.finish();

    drop(held);
    for outcome in [&session, &hidden] {
        assert_eq!(outcome.code, Some(0), "{outcome:?}");
        assert!(!outcome.stderr.contains(DESKTOP_QUEUED), "{outcome:?}");
    }
    let takes = events(&case)
        .into_iter()
        .filter(|event| event["event"] == "take" && event["remote"] == true)
        .count();
    assert_eq!(takes, 2, "each took a remote slot beside the held queue");
    assert!(!marker.exists(), "{hidden:?}");
}

#[test]
fn a_desktop_queue_wait_past_the_ceiling_ends_the_run_and_never_runs_here() {
    // A hang guard's shape: the bound is the run's own one-second ceiling, which the queue the case holds outlasts.
    let case = desktop_case("client-desktop-queue-bound", false);
    let held = hold_desktop_queue(&case);
    let (running, marker) = start_marking(&case, "out.log", &["status 0"], &[], "1");
    let pid = running.id();

    let outcome = running.finish();

    drop(held);
    let bound = "gate: another locked desktop run held this PC's desktop queue for this run's whole ceiling (1 s); not running here";
    assert_in_order(&outcome.stderr, &[DESKTOP_QUEUED, bound]);
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = format!("gate: remote {HOST} desktop{DESKTOP_NOT_HERE}");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(!outcome.stderr.contains("; running here"), "{outcome:?}");
    assert!(!marker.exists(), "the command never ran here: {outcome:?}");
    let events = own(&case, pid);
    assert!(named(&events, "take").iter().all(|take| take["remote"] != true), "{events:#?}");
}

/// Holds the hold-wait marker of `host`'s builder in the case's state root, as a run waiting for a measuring run does, until
/// the file is dropped.
fn hold_waited(case: &Case) -> fs::File {
    let folder = case.root().join("remote").join("critical-waiting").join("host");
    fs::create_dir_all(&folder).expect("the marker folder can be made");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true).share_mode(0);
    options
        .open(folder.join("1-0123456789abcdef0123456789abcdef"))
        .expect("the marker can be held")
}

/// A run that never runs here has one budget for its waits on this PC and for a remote slot. The time beside a hold spends
/// none of it: past a wait longer than the whole budget the run still waits for a slot, which one with nothing left would not.
#[test]
fn a_locked_desktop_run_has_its_whole_budget_left_after_a_hold_in_the_desktop_queue() {
    let case = desktop_case("client-desktop-queue-held", false);
    let go = case.folder().join("go");
    let steps = shown(&crate::routing::stub(&case, &[&format!("wait {}", shown(&go))]));
    let holder = case.start(&routed_words("holder.log", &steps, &[], &[r".\tool.exe", "out", "hi"]));
    holder.wait_for_journal_event("take");
    let (queue, hold) = (hold_desktop_queue(&case), hold_waited(&case));
    let extra = [
        "--test-key-wait-ms",
        "100",
        "--test-remote-wait-ms",
        "100",
        "--test-heartbeat-ms",
        "200",
        "--test-poll-ms",
        "20",
    ];
    let (running, marker) = start_marking(&case, "out.log", &["out ran there", "status 0"], &extra, "3600");
    running.wait_for_stderr(DESKTOP_STILL_QUEUED);
    drop(queue);
    running.wait_for_stderr(REMOTE_WAITING);
    let_file_go(&go);
    assert_eq!(holder.finish().code, Some(0));
    let outcome = running.finish();
    drop(hold);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there") && !marker.exists(), "{outcome:?}");
    let line = "gate: still waiting in this PC's desktop queue: a measuring run holds a builder, so this time does not count";
    assert_eq!(outcome.stderr.lines().filter(|said| *said == line).count(), 1, "{outcome:?}");
}

/// Makes the file `go` a scripted client waits for.
fn let_file_go(go: &Path) {
    fs::write(go, "").expect("the go file can be made");
}

/// As for the desktop queue, for the work folder of a run given an option only a builder can do.
#[test]
fn a_run_only_a_builder_can_do_has_its_whole_budget_left_after_a_hold_in_its_key_wait() {
    for (name, option, value) in [
        ("client-key-held-lock", "--lock", "mac-signing"),
        ("client-key-held-godot", "--godot", "4.8.0"),
    ] {
        let case = client_case_of(name, 1);
        let go = case.folder().join("go.log");
        let steps = shown(&crate::routing::stub(&case, &[&format!("wait {}", shown(&go))]));
        let holder = case.start(&routed_words("holder.log", &steps, &[], &[r".\tool.exe", "out", "hi"]));
        holder.wait_for_journal_event("take");
        let (key, hold) = (hold_folder_mutex(&case, &base_key(&case)), hold_waited(&case));
        let steps = ssh_steps(&case, "second", &["ok", "ok"]);
        let extra = [
            "--test-key-wait-ms",
            "100",
            "--test-remote-wait-ms",
            "100",
            "--test-heartbeat-ms",
            "200",
            option,
            value,
        ];
        let tuned = Tuned {
            extra: &extra,
            ..Tuned::default()
        };
        let running = start(client_gate_tuned(
            &case,
            "second.log",
            &steps,
            &tuned,
            &[r".\tool.exe", "out", "ran there"],
        ));
        running.wait_for_stderr("gate: still waiting for this worktree's work folder");
        drop(key);
        running.wait_for_stderr(REMOTE_WAITING);
        running.kill();
        let_file_go(&go);
        assert_eq!(holder.finish().code, Some(0));
        drop(hold);
    }
}

/// The line a desktop run says when its builder's helper was replaced, before it tries that builder once more.
fn trying_again() -> String {
    format!("gate: remote {HOST} replaced; trying {HOST} again")
}

#[test]
fn a_replaced_desktop_refusal_is_retried_once_on_the_same_builder_and_runs() {
    let case = desktop_case("client-desktop-replaced-once", false);

    let (pid, outcome, _) = run_marking(&case, &["refuse-at 1 replaced", "out ran there", "status 0"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "the retry ran the command: {outcome:?}");
    assert_eq!(outcome.stderr.matches(&trying_again()).count(), 1, "{outcome:?}");
    assert!(!outcome.stderr.contains(DESKTOP_NOT_HERE), "{outcome:?}");
    let own = own(&case, pid);
    let names: Vec<&str> = own.iter().map(|event| event["event"].as_str().expect("an event's name")).collect();
    assert_eq!(names, ["queue", "take", "fallback", "take", "release"], "{own:#?}");
    assert_eq!((&own[2]["reason"], &own[2]["host"]), (&json!("replaced"), &json!(HOST)), "{own:#?}");
    assert_eq!(own[3]["host"], HOST, "{own:#?}");
}

#[test]
fn a_second_replaced_desktop_refusal_ends_the_run_as_a_desktop_refusal_does() {
    let case = desktop_case("client-desktop-replaced-twice", false);

    let ran = run_marking(&case, &["refuse replaced"]);

    let outcome = &ran.1;
    assert_eq!(outcome.stderr.matches(&trying_again()).count(), 1, "{outcome:?}");
    let ended = format!("gate: remote {HOST} replaced{DESKTOP_NOT_HERE}");
    assert!(outcome.stderr.lines().any(|said| said == ended), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[&trying_again(), &ended]);
    assert_desktop_ended(&case, (ran.0, outcome, &ran.2), &format!("gate: remote {HOST} replaced"), &["replaced"]);
    let own = own(&case, ran.0);
    let names: Vec<&str> = own.iter().map(|event| event["event"].as_str().expect("an event's name")).collect();
    assert_eq!(names, ["queue", "take", "fallback", "take", "release"], "{own:#?}");
    assert_eq!((&own[2]["reason"], &own[2]["host"]), (&json!("replaced"), &json!(HOST)), "{own:#?}");
}

/// The names and hosts of the journal lines `own`.
fn names_and_hosts(own: &[Value]) -> Vec<(&str, Option<&str>)> {
    own.iter()
        .map(|event| (event["event"].as_str().expect("an event's name"), event["host"].as_str()))
        .collect()
}

#[test]
fn a_replaced_desktop_refusal_never_moves_to_the_next_builder() {
    let case = desktop_case("client-desktop-replaced-stays", true);
    let (called_a, called_host) = (case.folder().join("a.json"), case.folder().join("host.json"));
    let (record_a, record_host) = (format!("record {}", shown(&called_a)), format!("record {}", shown(&called_host)));
    let (on_a, on_host) = (format!("on {FIRST_BUILDER}"), format!("on {HOST}"));
    // Call 1 goes to whichever builder the route tries first, so each refuses its first call and runs its second.
    let steps = [
        on_a.as_str(),
        "refuse-at 1 replaced",
        record_a.as_str(),
        "out ran there",
        "status 0",
        on_host.as_str(),
        "refuse-at 1 replaced",
        record_host.as_str(),
        "out ran there",
        "status 0",
    ];

    let (pid, outcome, _) = run_marking(&case, &steps);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let own = own(&case, pid);
    let first = own[1]["host"].as_str().expect("the take names its builder").to_owned();
    let (ran, other) = if first == HOST {
        (&called_host, &called_a)
    } else {
        (&called_a, &called_host)
    };
    assert!(ran.exists() && !other.exists(), "only the first builder is called: {outcome:?}");
    let again = format!("gate: remote {first} replaced; trying {first} again");
    assert_eq!(outcome.stderr.matches(&again).count(), 1, "{outcome:?}");
    assert_eq!(outcome.stderr.matches("; trying ").count(), 1, "{outcome:?}");
    let host = Some(first.as_str());
    assert_eq!(
        names_and_hosts(&own),
        [("queue", host), ("take", host), ("fallback", host), ("take", host), ("release", host)],
        "{own:#?}"
    );
    assert_eq!(own[2]["reason"], "replaced", "{own:#?}");
    let second = if first == HOST { FIRST_BUILDER } else { HOST };
    refused_twice_stays(&case, &first, second);
}

/// Checks a desktop run of the two-builder `case` whose builder `first`, the one the route tries first, refuses every
/// call `replaced` ends on `first` after its one retry, never calling the builder `second`.
fn refused_twice_stays(case: &Case, first: &str, second: &str) {
    let called = case.folder().join("second.json");
    let record = format!("record {}", shown(&called));
    let (on_first, on_second) = (format!("on {first}"), format!("on {second}"));
    let steps = [on_first.as_str(), "refuse replaced", on_second.as_str(), record.as_str(), "status 0"];

    let ran = run_marking(case, &steps);

    let outcome = &ran.1;
    assert!(!called.exists(), "the second builder is never called: {outcome:?}");
    let again = format!("gate: remote {first} replaced; trying {first} again");
    assert_eq!(outcome.stderr.matches(&again).count(), 1, "{outcome:?}");
    assert_eq!(outcome.stderr.matches("; trying ").count(), 1, "{outcome:?}");
    let ended = format!("gate: remote {first} replaced{DESKTOP_NOT_HERE}");
    assert!(outcome.stderr.lines().any(|said| said == ended), "{outcome:?}");
    assert_desktop_ended(case, (ran.0, outcome, &ran.2), &ended, &["replaced"]);
    let own = own(case, ran.0);
    let host = Some(first);
    assert_eq!(
        names_and_hosts(&own),
        [("queue", host), ("take", host), ("fallback", host), ("take", host), ("release", host)],
        "{own:#?}"
    );
}

#[test]
fn a_pinned_desktop_run_refused_replaced_is_retried_once_on_its_builder() {
    let case = desktop_case("client-desktop-replaced-pinned", false);
    let marker = case.folder().join("marker.txt");
    let stub = shown(&crate::routing::stub(&case, &["refuse-at 1 replaced", "out ran there", "status 0"]));
    let marked = shown(&marker);
    let words = crate::routing::routed_words(
        "out.log",
        &stub,
        &["--builder", HOST],
        &[r".\tool.exe", "mark", &marked, "out", "ran here"],
    );
    let running = case.start(&words);
    let pid = running.id();
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "the retry ran the command: {outcome:?}");
    assert!(!marker.exists(), "the command never ran here: {outcome:?}");
    assert_eq!(outcome.stderr.matches(&trying_again()).count(), 1, "{outcome:?}");
    let own = own(&case, pid);
    let host = Some(HOST);
    assert_eq!(
        names_and_hosts(&own),
        [("queue", host), ("take", host), ("fallback", host), ("take", host), ("release", host)],
        "{own:#?}"
    );
    assert_eq!(own[2]["reason"], "replaced", "{own:#?}");
}

/// The routing file is spoiled while the run waits in this PC's desktop queue, its decision made and no next builder's
/// run built yet.
#[test]
fn a_desktop_run_whose_next_builder_cannot_be_built_fails_and_never_runs_here() {
    let case = desktop_case("client-desktop-next-unbuilt", true);
    let routing = case.local_app_data().join("gate").join("remote.json");
    let held = hold_desktop_queue(&case);
    let (running, marker) = start_marking(&case, "out.log", &["refuse busy"], &["--test-key-wait-ms", "600000"], "3600");
    let pid = running.id();
    running.wait_for_stderr(DESKTOP_QUEUED);
    fs::write(&routing, "no JSON").expect("the routing file can be spoiled");
    drop(held);
    let outcome = running.finish();

    assert!(!outcome.stderr.contains("; trying "), "no other builder is tried: {outcome:?}");
    assert_desktop_ended(&case, (pid, &outcome, &marker), "gate: remote ", &[]);
    assert!(log_texts(&case.folder().join("out.log")).contains("gate: not trying "), "{outcome:?}");
}

/// A connection lost once the command started on the builder: the command may have run there once already.
#[test]
fn a_desktop_run_lost_after_its_start_never_hops_and_says_it_may_have_run_there() {
    let case = desktop_case("client-desktop-lost-after-start", true);

    let (pid, outcome, marker) = run_marking(&case, &["lost-after-start", "refuse unreachable"]);

    assert!(!outcome.stderr.contains("; trying "), "no other builder is tried: {outcome:?}");
    let ending = format!(" unreachable after the command started; it may have run there{DESKTOP_NOT_HERE}");
    assert!(outcome.stderr.lines().any(|line| line.ends_with(&ending)), "{outcome:?}");
    assert_desktop_ended(&case, (pid, &outcome, &marker), "gate: remote ", &[]);
}

#[test]
fn a_non_desktop_run_refused_still_runs_here() {
    let case = crate::routing::routed_case("client-not-desktop-refused");

    let (pid, outcome, marker) = run_marking(&case, &["refuse busy"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == format!("gate: remote {HOST} busy; running here")),
        "{outcome:?}"
    );
    assert!(marker.exists(), "the command ran here: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
}
