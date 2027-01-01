//! The journal writer: its lines, the append under the journal lock, the rollover and the torn-line fix.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::Duration;

use flate2::read::GzDecoder;
use gate_router::balance::{Balanced, BalancedEntry};
use gate_state::{
    DurationStore, FallbackReason, FellBackMissing, HeavyLight, Held, JOURNAL_CAP_BYTES, JournalEvent, JournalIdentity, JournalLock, JournalNote,
    LockError, MachineSnapshot, MissingNeed, OtherClaim, RemoteTag, RoutingFacts, RunFacts, RunTrace, StageFacts, StageOutcome, TracedChild, Verdict,
    append_line, journal_line, store_folder, write_store,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

use crate::support::{keys, ts};

/// The moment every append archives at.
pub const NOW: &str = "2026-10-03T12:00:00Z";
/// Only guards against a stuck test; nothing asserts how long an append took.
const HANG_GUARD: Duration = Duration::from_secs(600);
/// The name the test locks answer with, the shape the binary's journal mutex name has.
pub const LOCK_NAME: &str = r"Local\gate-test-journal";

/// A journal lock that answers at once.
pub enum FakeLock {
    Free,
    Abandoned,
    Busy,
}

impl JournalLock for FakeLock {
    type Guard<'a> = ();

    fn name(&self) -> &str {
        LOCK_NAME
    }

    fn acquire(&self, _timeout: Duration) -> Result<Held<()>, LockError> {
        match self {
            FakeLock::Free => Ok(Held { guard: (), abandoned: false }),
            FakeLock::Abandoned => Ok(Held { guard: (), abandoned: true }),
            FakeLock::Busy => Err(LockError(format!("{LOCK_NAME} was not free within 2 s"))),
        }
    }
}

/// A journal lock shared by threads of one process, waiting as long as it takes.
#[derive(Default)]
struct ThreadLock(Mutex<()>);

impl JournalLock for ThreadLock {
    type Guard<'a> = MutexGuard<'a, ()>;

    fn name(&self) -> &str {
        LOCK_NAME
    }

    fn acquire(&self, _timeout: Duration) -> Result<Held<MutexGuard<'_, ()>>, LockError> {
        let guard = self.0.lock().map_err(|error| LockError(error.to_string()))?;
        Ok(Held { guard, abandoned: false })
    }
}

/// A fresh, empty folder for a test's state root.
pub fn fresh_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("gate-state-writer").join(test);
    if dir.exists() {
        fs::remove_dir_all(&dir).expect("the test's old folder can be removed");
    }
    fs::create_dir_all(&dir).expect("the test's folder can be made");
    dir
}

/// JSON lines of `total` bytes in all, each ending in a line feed, every third a `release`.
pub fn seed_lines(total: u64) -> Vec<String> {
    const LINE: usize = 1000;
    let mut left = usize::try_from(total).expect("a seed size fits in memory");
    let mut lines = Vec::new();
    while left > 0 {
        let size = if left >= 2 * LINE { LINE } else { left };
        lines.push(padded_line(lines.len(), size));
        left -= size;
    }
    lines
}

/// Seed line `index`, padded so that with its line feed it is `size` bytes.
fn padded_line(index: usize, size: usize) -> String {
    let event = if index.is_multiple_of(3) { "release" } else { "queue" };
    let base = format!(r#"{{"v":1,"event":"{event}","seed":{index},"pad":""}}"#);
    let pad = "x".repeat(size - 1 - base.len());
    format!(r#"{{"v":1,"event":"{event}","seed":{index},"pad":"{pad}"}}"#)
}

/// The lines, each ending in a line feed.
pub fn text(lines: &[String]) -> String {
    lines.iter().flat_map(|line| [line.as_str(), "\n"]).collect()
}

/// The lines of a file, without their line feeds.
pub fn lines_of(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .expect("the file can be read")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A `append_line` builder that ignores the lock and returns `line`, for the raw-string tests.
pub fn fixed(line: &str) -> impl FnOnce(Option<&str>) -> String + '_ {
    move |_| line.to_owned()
}

/// The names in the root's `archive` folder, sorted.
pub fn archive_names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("archive"))
        .expect("the archive folder can be listed")
        .map(|entry| entry.expect("an archive entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The text of a gzip archive.
pub fn gunzip(path: &Path) -> String {
    let mut text = String::new();
    GzDecoder::new(File::open(path).expect("the archive can be opened"))
        .read_to_string(&mut text)
        .expect("the archive is gzip text");
    text
}

/// The lines of `lines` whose `event` is `release`.
pub fn release_lines(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter(|line| serde_json::from_str::<Value>(line).is_ok_and(|value| value["event"] == "release"))
        .cloned()
        .collect()
}

fn identity() -> JournalIdentity {
    JournalIdentity {
        pid: 40268,
        process_start: ts("2026-10-03T05:04:38.7424554Z"),
        kind: "light".to_owned(),
        cwd: r"C:\work\repo".to_owned(),
        command: "cmd /c exit 0".to_owned(),
        commit: false,
    }
}

fn release(facts: Option<RunFacts>) -> JournalEvent {
    JournalEvent::Release {
        slots: vec![r"Local\gate-light-slot-0".to_owned()],
        held_seconds: 0.105,
        status: Some(0),
        facts,
        trace: Box::new(RunTrace::default()),
        cold: false,
        path: None,
        routing: None,
    }
}

fn parsed(line: &str) -> Value {
    serde_json::from_str(line).expect("a journal line is JSON")
}

const COMMON: [&str; 8] = ["v", "time", "event", "pid", "processStart", "kind", "cwd", "command"];

fn with_common(own: &[&'static str]) -> Vec<&'static str> {
    COMMON.iter().chain(own).copied().collect()
}

/// The PowerShell gate's journal of routed runs: refused, fallen back and local.
const REMOTE_FIXTURE: &str = include_str!("fixtures/remote-journal.jsonl");
const REMOTE_HOST: &str = "builder@build-box";
const REMOTE_KEY: &str = "repo-ba4a1013";
const REMOTE_SLOT: &str = r"Local\ops253-gate-remote-slot-0";
const REMOTE_KEYS: [&str; 3] = ["remote", "host", "key"];
/// The `release` fields the Rust gate writes and the PowerShell lines of the fixture do not.
const RUN_FACT_KEYS: [&str; 3] = ["wallSeconds", "adjustedSeconds", "verdict"];

fn tag() -> RemoteTag {
    RemoteTag {
        host: REMOTE_HOST.to_owned(),
        key: REMOTE_KEY.to_owned(),
        critical_pid: None,
    }
}

/// The tag of a light run a critical request's barrier sent to the builder.
fn rerouted_tag() -> RemoteTag {
    RemoteTag {
        critical_pid: Some(52000),
        ..tag()
    }
}

/// The fixture's line `number`, counted from 1 as an editor counts.
fn remote_fixture(number: usize) -> &'static str {
    REMOTE_FIXTURE.lines().nth(number - 1).expect("the fixture has the line")
}

/// A journal line's fields after the identity's last, `command`, in the order the line has them.
fn own_fields(line: &str) -> Vec<(String, Value)> {
    parsed(line)
        .as_object()
        .expect("a journal line is an object")
        .iter()
        .skip_while(|(key, _)| *key != "command")
        .skip(1)
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn own_keys(line: &str) -> Vec<String> {
    own_fields(line).into_iter().map(|(key, _)| key).collect()
}

#[test]
fn a_routed_queue_line_ends_with_the_remote_fields_as_the_fixture_does() {
    let queue = JournalEvent::Queue {
        log: r"C:\work\repo\.tmp\remote-ok.log".to_owned(),
        not_routed: None,
        reason: None,
        pinned: false,
        sent_words: None,
        desktop_hidden: false,
    };
    let line = journal_line(&identity(), ts(NOW), &queue, Some(&tag()), None);

    assert_eq!(own_keys(&line), ["log", "remote", "host", "key"]);
    assert_eq!(own_fields(&line), own_fields(remote_fixture(1)));
}

#[test]
fn a_queue_kept_local_writes_not_routed_after_the_log() {
    let queue = JournalEvent::Queue {
        log: r"C:\work\repo\.tmp\local.log".to_owned(),
        not_routed: Some("--local".to_owned()),
        reason: None,
        pinned: false,
        sent_words: None,
        desktop_hidden: false,
    };
    let line = journal_line(&identity(), ts(NOW), &queue, None, None);

    assert_eq!(own_keys(&line), ["log", "notRouted"]);
    assert_eq!(parsed(&line)["notRouted"], "--local");
    let mut fields = own_fields(&line);
    fields.retain(|(key, _)| key != "notRouted");
    assert_eq!(fields, own_fields(remote_fixture(37)), "otherwise the fixture's local queue line");
}

#[test]
fn a_queue_with_a_reason_writes_it_after_not_routed() {
    let queue = JournalEvent::Queue {
        log: "x".to_owned(),
        not_routed: Some("--local".to_owned()),
        reason: Some("checking routing".to_owned()),
        pinned: false,
        sent_words: None,
        desktop_hidden: false,
    };
    let line = journal_line(&identity(), ts(NOW), &queue, None, None);

    assert_eq!(own_keys(&line), ["log", "notRouted", "reason"]);
    assert_eq!(parsed(&line)["reason"], "checking routing");

    let without = JournalEvent::Queue {
        log: "x".to_owned(),
        not_routed: None,
        reason: Some("checking routing".to_owned()),
        pinned: false,
        sent_words: None,
        desktop_hidden: false,
    };
    assert_eq!(own_keys(&journal_line(&identity(), ts(NOW), &without, None, None)), ["log", "reason"]);
}

#[test]
fn a_pinned_run_s_queue_line_says_pinned() {
    let queue = |pinned: bool| JournalEvent::Queue {
        log: "x".to_owned(),
        not_routed: None,
        reason: Some("trial".to_owned()),
        pinned,
        sent_words: None,
        desktop_hidden: false,
    };
    let line = journal_line(&identity(), ts(NOW), &queue(true), None, None);
    assert_eq!(own_keys(&line), ["log", "reason", "pinned"]);
    assert_eq!(parsed(&line)["pinned"], true);
    assert_eq!(
        own_keys(&journal_line(&identity(), ts(NOW), &queue(false), None, None)),
        ["log", "reason"],
        "an unpinned run writes no pinned field"
    );
}

#[test]
fn a_routed_take_line_puts_the_remote_fields_after_waited_seconds_and_before_abandoned() {
    let take = |abandoned: Vec<String>| {
        let event = JournalEvent::Take {
            slots: vec![REMOTE_SLOT.to_owned()],
            waited_seconds: 0.135,
            abandoned,
            machine: None,
            parent_pid: None,
        };
        journal_line(&identity(), ts(NOW), &event, Some(&tag()), None)
    };

    let line = take(Vec::new());
    assert_eq!(own_keys(&line), ["slots", "waitedSeconds", "remote", "host", "key"]);
    assert_eq!(own_fields(&line), own_fields(remote_fixture(2)));
    assert_eq!(
        own_keys(&take(vec![REMOTE_SLOT.to_owned()])),
        ["slots", "waitedSeconds", "remote", "host", "key", "abandoned"]
    );
}

#[test]
fn a_rerouted_light_run_s_remote_fields_name_the_critical_request() {
    let take = || JournalEvent::Take {
        slots: vec![REMOTE_SLOT.to_owned()],
        waited_seconds: 0.135,
        abandoned: Vec::new(),
        machine: None,
        parent_pid: None,
    };

    let line = journal_line(&identity(), ts(NOW), &take(), Some(&rerouted_tag()), None);
    assert_eq!(
        own_keys(&line),
        ["slots", "waitedSeconds", "remote", "host", "key", "routedFor", "criticalPid"]
    );
    assert_eq!(parsed(&line)["routedFor"], "critical");
    assert_eq!(parsed(&line)["criticalPid"], 52000);

    let fallback = JournalEvent::Fallback {
        reason: FallbackReason::Full,
        missing: Vec::new(),
    };
    let fallback_line = journal_line(&identity(), ts(NOW), &fallback, Some(&rerouted_tag()), None);
    assert_eq!(own_keys(&fallback_line), ["reason", "remote", "host", "key", "routedFor", "criticalPid"]);
    assert_eq!(parsed(&fallback_line)["routedFor"], "critical");
    assert_eq!(parsed(&fallback_line)["criticalPid"], 52000);

    let local = journal_line(&identity(), ts(NOW), &take(), Some(&tag()), None);
    assert_eq!(
        own_keys(&local),
        ["slots", "waitedSeconds", "remote", "host", "key"],
        "a run no critical request sent writes neither field"
    );
}

#[test]
fn a_critical_take_line_puts_its_snapshot_after_waited_seconds_and_before_abandoned() {
    let snapshot = |other_claims: Result<Vec<OtherClaim>, String>| MachineSnapshot {
        counts: HeavyLight { heavy: 2, light: 3 },
        other_held: HeavyLight { heavy: 0, light: 1 },
        other_claims,
    };
    let take = |machine: MachineSnapshot, abandoned: Vec<String>| {
        let event = JournalEvent::Take {
            slots: vec![r"Local\gate-slot-0".to_owned(), r"Local\gate-slot-1".to_owned()],
            waited_seconds: 1.5,
            abandoned,
            machine: Some(machine),
            parent_pid: None,
        };
        journal_line(&identity(), ts(NOW), &event, None, None)
    };
    let claim = OtherClaim {
        pid: 7,
        kind: "light".to_owned(),
        index: 2,
        command: "cargo test".to_owned(),
        file: "gate-light-slot-2.json".to_owned(),
    };

    let line = take(snapshot(Ok(vec![claim])), Vec::new());
    assert_eq!(own_keys(&line), ["slots", "waitedSeconds", "counts", "otherHeld", "otherClaims"]);
    assert!(
        line.ends_with(concat!(
            r#""waitedSeconds":1.5,"counts":{"heavy":2,"light":3},"otherHeld":{"heavy":0,"light":1},"#,
            r#""otherClaims":[{"pid":7,"kind":"light","index":2,"command":"cargo test","file":"gate-light-slot-2.json"}]}"#
        )),
        "{line}"
    );
    assert_eq!(parsed(&take(snapshot(Ok(Vec::new())), Vec::new()))["otherClaims"], json!([]));

    let failed = take(
        snapshot(Err("cannot read the claims".to_owned())),
        vec![r"Local\gate-critical".to_owned()],
    );
    assert_eq!(
        own_keys(&failed),
        ["slots", "waitedSeconds", "counts", "otherHeld", "snapshotError", "abandoned"]
    );
    assert_eq!(parsed(&failed)["snapshotError"], "cannot read the claims");
}

/// A routed release line's Tailscale path is written after `cold`, before the remote tag's fields, and a release whose
/// path is unknown has no `path` key.
#[test]
fn a_routed_release_line_puts_the_tailscale_path_after_cold() {
    let release = |path: Option<&str>| JournalEvent::Release {
        slots: vec![REMOTE_SLOT.to_owned()],
        held_seconds: 12.558,
        status: Some(0),
        facts: None,
        trace: Box::new(RunTrace::default()),
        cold: true,
        path: path.map(str::to_owned),
        routing: None,
    };
    let relayed = journal_line(&identity(), ts(NOW), &release(Some("derp:fra")), Some(&tag()), None);
    let unknown = journal_line(&identity(), ts(NOW), &release(None), Some(&tag()), None);

    assert_eq!(
        own_keys(&relayed),
        [
            "slots",
            "heldSeconds",
            "status",
            "wallSeconds",
            "adjustedSeconds",
            "verdict",
            "cold",
            "path",
            "remote",
            "host",
            "key"
        ]
    );
    assert_eq!(parsed(&relayed)["path"], "derp:fra");
    assert_eq!(
        own_keys(&unknown),
        [
            "slots",
            "heldSeconds",
            "status",
            "wallSeconds",
            "adjustedSeconds",
            "verdict",
            "cold",
            "remote",
            "host",
            "key"
        ],
        "an unknown path writes no key"
    );
}

#[test]
fn a_routed_release_line_puts_the_remote_fields_after_the_verdict() {
    let release = |cold: bool| JournalEvent::Release {
        slots: vec![REMOTE_SLOT.to_owned()],
        held_seconds: 12.558,
        status: Some(0),
        facts: Some(RunFacts {
            wall_seconds: 12.4,
            adjusted_seconds: None,
            avg_cores: None,
            peak_cores: None,
            free_cores: None,
            verdict: Verdict::Passed,
        }),
        trace: Box::new(RunTrace::default()),
        cold,
        path: None,
        routing: None,
    };
    let line = journal_line(&identity(), ts(NOW), &release(false), Some(&tag()), None);
    let cold = journal_line(&identity(), ts(NOW), &release(true), Some(&tag()), None);

    assert_eq!(
        own_keys(&cold),
        [
            "slots",
            "heldSeconds",
            "status",
            "wallSeconds",
            "adjustedSeconds",
            "verdict",
            "cold",
            "remote",
            "host",
            "key"
        ],
        "a cold run's field is the last of the release's own"
    );
    assert_eq!(parsed(&cold)["cold"], true);
    assert_eq!(
        own_keys(&line),
        [
            "slots",
            "heldSeconds",
            "status",
            "wallSeconds",
            "adjustedSeconds",
            "verdict",
            "remote",
            "host",
            "key"
        ]
    );
    let mut fields = own_fields(&line);
    fields.retain(|(key, _)| !RUN_FACT_KEYS.contains(&key.as_str()));
    assert_eq!(
        fields,
        own_fields(remote_fixture(7)),
        "the fixture's line has no run facts; the rest is the same"
    );
}

#[test]
fn a_routed_abandon_line_puts_the_remote_fields_after_waited_seconds() {
    let line = journal_line(&identity(), ts(NOW), &JournalEvent::Abandon { waited_seconds: 1.7 }, Some(&tag()), None);

    assert_eq!(own_keys(&line), ["waitedSeconds", "remote", "host", "key"]);
    let value = parsed(&line);
    assert_eq!(
        (&value["waitedSeconds"], &value["remote"], &value["host"], &value["key"]),
        (&json!(1.7), &json!(true), &json!(REMOTE_HOST), &json!(REMOTE_KEY))
    );
}

#[test]
fn a_fallback_line_is_the_one_the_fixture_holds() {
    let fallback = JournalEvent::Fallback {
        reason: FallbackReason::Full,
        missing: Vec::new(),
    };
    let line = journal_line(&identity(), ts(NOW), &fallback, Some(&tag()), None);

    assert_eq!(parsed(&line)["event"], "fallback");
    assert_eq!(
        own_keys(&line),
        ["reason", "remote", "host", "key"],
        "an empty missing list writes no key"
    );
    assert_eq!(own_fields(&line), own_fields(remote_fixture(4)));
    let under_abandoned_lock = journal_line(&identity(), ts(NOW), &fallback, Some(&tag()), Some(LOCK_NAME));
    assert_eq!(own_keys(&under_abandoned_lock), ["reason", "remote", "host", "key", "abandoned"]);
}

/// The `missing` entries of a pair's refusal: the main repository's tool, then the sibling's SDK.
fn two_missing() -> Vec<MissingNeed> {
    vec![
        MissingNeed {
            need: "node 22.0.0 or later".to_owned(),
            has: "none".to_owned(),
            repo: None,
        },
        MissingNeed {
            need: ".NET SDK 999.0.0 (rollForward patch)".to_owned(),
            has: "8.0.404, 10.0.405".to_owned(),
            repo: Some("lib".to_owned()),
        },
    ]
}

/// The text [`two_missing`] is written as.
const TWO_MISSING: &str = concat!(
    r#"[{"need":"node 22.0.0 or later","has":"none"},"#,
    r#"{"need":".NET SDK 999.0.0 (rollForward patch)","has":"8.0.404, 10.0.405","repo":"lib"}]"#
);

#[test]
fn a_fallback_line_names_what_the_builder_lacked() {
    let fallback = JournalEvent::Fallback {
        reason: FallbackReason::Parity,
        missing: two_missing(),
    };
    let line = journal_line(&identity(), ts(NOW), &fallback, Some(&tag()), None);

    let (_, after) = line.split_once(r#""reason":"parity","#).expect("the line has its reason");
    assert_eq!(
        after,
        format!(r#""missing":{TWO_MISSING},"remote":true,"host":"{REMOTE_HOST}","key":"{REMOTE_KEY}"}}"#)
    );
}

#[test]
fn a_fallback_line_names_each_reason_by_its_word() {
    let reasons = [
        (FallbackReason::Full, "full"),
        (FallbackReason::Critical, "critical"),
        (FallbackReason::Going, "going"),
        (FallbackReason::Uncounted, "uncounted"),
        (FallbackReason::Busy, "busy"),
        (FallbackReason::Unreachable, "unreachable"),
        (FallbackReason::Parity, "parity"),
        (FallbackReason::Rebooted, "rebooted"),
        (FallbackReason::Tools, "tools"),
        (FallbackReason::Layout, "layout"),
        (FallbackReason::Version, "version"),
        (FallbackReason::Client, "client"),
        (FallbackReason::Inputs, "inputs"),
        (FallbackReason::Cold, "cold"),
        (FallbackReason::Desktop, "desktop"),
        (FallbackReason::Replaced, "replaced"),
        (FallbackReason::Install, "install"),
        (FallbackReason::Lfs, "lfs"),
        (FallbackReason::Root, "root"),
        (FallbackReason::Push, "push"),
        (FallbackReason::Lock, "lock"),
        (FallbackReason::Wedged, "wedged"),
    ];
    for (reason, word) in reasons {
        let line = journal_line(
            &identity(),
            ts(NOW),
            &JournalEvent::Fallback { reason, missing: Vec::new() },
            Some(&tag()),
            None,
        );
        assert_eq!(parsed(&line)["reason"], word, "{line}");
    }
}

#[test]
fn a_parent_line_is_the_one_the_fixture_holds() {
    let line = journal_line(&identity(), ts(NOW), &JournalEvent::Parent { parent_pid: 70000 }, None, None);

    assert_eq!(parsed(&line)["event"], "parent");
    assert_eq!(keys(&parsed(&line)), with_common(&["parentPid"]));
    assert_eq!(own_fields(&line), own_fields(remote_fixture(36)));
}

#[test]
fn a_covered_line_carries_the_parent_pid_after_the_identity() {
    let covered = JournalEvent::Covered {
        parent_pid: 70000,
        routable: None,
    };
    let line = journal_line(&identity(), ts(NOW), &covered, None, None);

    assert_eq!(parsed(&line)["event"], "covered");
    assert_eq!(keys(&parsed(&line)), with_common(&["parentPid"]));
    assert_eq!(parsed(&line)["parentPid"], json!(70000));
    let under_abandoned_lock = journal_line(&identity(), ts(NOW), &covered, None, Some(LOCK_NAME));
    assert_eq!(own_keys(&under_abandoned_lock), ["parentPid", "abandoned"]);
}

#[test]
fn a_covered_line_names_the_routing_pattern_it_matches_after_the_parent_pid() {
    let covered = JournalEvent::Covered {
        parent_pid: 70000,
        routable: Some("dotnet format *".into()),
    };
    let line = journal_line(&identity(), ts(NOW), &covered, None, None);

    assert_eq!(keys(&parsed(&line)), with_common(&["parentPid", "routable"]));
    assert!(line.contains(r#""parentPid":70000,"routable":"dotnet format *""#), "{line}");
    let under_abandoned_lock = journal_line(&identity(), ts(NOW), &covered, None, Some(LOCK_NAME));
    assert_eq!(own_keys(&under_abandoned_lock), ["parentPid", "routable", "abandoned"]);
}

#[test]
fn a_refused_line_carries_its_option_token_why_and_words_after_the_identity() {
    let refused = JournalEvent::Refused {
        option: Some("--os macos".into()),
        not_routed: Some("no pattern".into()),
        why: "--os macos cannot route this run: no macOS builder's patterns match it".into(),
        sent_words: Some("dotnet build a.slnx".into()),
    };
    // A commit run's: only a line of its slot carries the flag.
    let identity = JournalIdentity { commit: true, ..identity() };
    let line = journal_line(&identity, ts(NOW), &refused, None, None);

    assert_eq!((&parsed(&line)["event"], &parsed(&line)["v"]), (&json!("refused"), &json!(1)));
    assert_eq!(keys(&parsed(&line)), with_common(&["option", "notRouted", "why", "sentWords"]));
    assert_eq!(
        own_fields(&line),
        own_fields(
            &json!({
                "command": "the fields after it are the event's own",
                "option": "--os macos",
                "notRouted": "no pattern",
                "why": "--os macos cannot route this run: no macOS builder's patterns match it",
                "sentWords": "dotnet build a.slnx",
            })
            .to_string()
        )
    );
    let under_abandoned_lock = journal_line(&identity, ts(NOW), &refused, None, Some(LOCK_NAME));
    assert_eq!(own_keys(&under_abandoned_lock), ["option", "notRouted", "why", "sentWords", "abandoned"]);
}

#[test]
fn a_refused_line_with_only_a_why_has_no_other_field() {
    let refused = JournalEvent::Refused {
        option: None,
        not_routed: None,
        why: "not routed: a desktop run never runs here".into(),
        sent_words: None,
    };
    let line = journal_line(&identity(), ts(NOW), &refused, None, None);

    assert_eq!(keys(&parsed(&line)), with_common(&["why"]));
    assert_eq!(parsed(&line)["why"], "not routed: a desktop run never runs here");
}

#[test]
fn a_line_without_a_remote_tag_has_no_remote_field() {
    let events = [
        JournalEvent::Queue {
            log: "x".to_owned(),
            not_routed: None,
            reason: None,
            pinned: false,
            sent_words: None,
            desktop_hidden: false,
        },
        JournalEvent::Take {
            slots: Vec::new(),
            waited_seconds: 0.5,
            abandoned: Vec::new(),
            machine: None,
            parent_pid: None,
        },
        release(None),
        JournalEvent::Abandon { waited_seconds: 1.7 },
        JournalEvent::Fallback {
            reason: FallbackReason::Busy,
            missing: Vec::new(),
        },
    ];
    for event in &events {
        let line = journal_line(&identity(), ts(NOW), event, None, None);
        assert!(own_keys(&line).iter().all(|key| !REMOTE_KEYS.contains(&key.as_str())), "{line}");
    }

    let local_take = JournalEvent::Take {
        slots: vec![r"Local\ops253-gate-slot-0".to_owned()],
        waited_seconds: 3.875,
        abandoned: Vec::new(),
        machine: None,
        parent_pid: None,
    };
    let line = journal_line(&identity(), ts(NOW), &local_take, None, None);
    assert_eq!(own_fields(&line), own_fields(remote_fixture(5)), "the local take after a fallback");
}

#[test]
fn line_starts_with_v_then_the_common_keys_in_order() {
    let time = ts("2026-10-03T05:04:39.1209178Z");
    let queue = journal_line(
        &identity(),
        time,
        &JournalEvent::Queue {
            log: r"C:\work\repo\.tmp\f1.log".to_owned(),
            not_routed: None,
            reason: None,
            pinned: false,
            sent_words: None,
            desktop_hidden: false,
        },
        None,
        None,
    );
    let take = journal_line(
        &identity(),
        time,
        &JournalEvent::Take {
            slots: Vec::new(),
            waited_seconds: 0.0,
            abandoned: Vec::new(),
            machine: None,
            parent_pid: None,
        },
        None,
        None,
    );
    let facts = RunFacts {
        wall_seconds: 0.1,
        adjusted_seconds: Some(0.2),
        avg_cores: None,
        peak_cores: None,
        free_cores: None,
        verdict: Verdict::Passed,
    };
    let released = journal_line(&identity(), time, &release(Some(facts)), None, None);

    assert!(queue.starts_with(r#"{"v":1,"time":"#), "{queue}");
    assert_eq!(keys(&parsed(&queue)), with_common(&["log"]));
    assert_eq!(keys(&parsed(&take)), with_common(&["slots", "waitedSeconds"]));
    assert_eq!(
        keys(&parsed(&released)),
        with_common(&["slots", "heldSeconds", "status", "wallSeconds", "adjustedSeconds", "verdict"])
    );
    let value = parsed(&released);
    assert_eq!(
        (&value["pid"], &value["kind"], &value["cwd"], &value["command"], &value["verdict"]),
        (
            &json!(40268),
            &json!("light"),
            &json!(r"C:\work\repo"),
            &json!("cmd /c exit 0"),
            &json!("passed")
        )
    );
    assert!(take.contains(r#""slots":[],"waitedSeconds":0.0"#), "{take}");
}

#[test]
fn abandon_line_is_the_one_the_reader_fixture_holds() {
    let gate = JournalIdentity {
        pid: 58200,
        process_start: ts("2026-10-03T05:04:43.9Z"),
        kind: "light".to_owned(),
        cwd: r"C:\work\repo".to_owned(),
        command: "cmd /c exit 0".to_owned(),
        commit: false,
    };
    let line = journal_line(
        &gate,
        ts("2026-10-03T05:04:46Z"),
        &JournalEvent::Abandon { waited_seconds: 1.7 },
        None,
        None,
    );

    assert_eq!(keys(&parsed(&line)), with_common(&["waitedSeconds"]));
    assert_eq!(
        line,
        concat!(
            r#"{"v":1,"time":"2026-10-03T05:04:46.0000000Z","event":"abandon","pid":58200,"#,
            r#""processStart":"2026-10-03T05:04:43.9000000Z","kind":"light","cwd":"C:\\work\\repo","#,
            r#""command":"cmd /c exit 0","waitedSeconds":1.7}"#
        ),
        "the abandon line of fixtures/journal.jsonl, which the reader takes as an abandoned run"
    );
}

#[test]
fn time_has_seven_fractional_digits_and_z() {
    let mut gate = identity();
    gate.process_start = ts("2026-10-03T05:04:38Z");
    let line = journal_line(
        &gate,
        ts("2026-10-03T05:04:39.12Z"),
        &JournalEvent::Queue {
            log: "x".to_owned(),
            not_routed: None,
            reason: None,
            pinned: false,
            sent_words: None,
            desktop_hidden: false,
        },
        None,
        None,
    );
    let value = parsed(&line);

    assert_eq!(value["time"], "2026-10-03T05:04:39.1200000Z");
    assert_eq!(value["processStart"], "2026-10-03T05:04:38.0000000Z");

    let exact = journal_line(
        &identity(),
        ts("2026-10-03T05:04:39.1209178Z"),
        &JournalEvent::Queue {
            log: "x".to_owned(),
            not_routed: None,
            reason: None,
            pinned: false,
            sent_words: None,
            desktop_hidden: false,
        },
        None,
        None,
    );
    assert_eq!(parsed(&exact)["time"], "2026-10-03T05:04:39.1209178Z");
    assert_eq!(parsed(&exact)["processStart"], "2026-10-03T05:04:38.7424554Z");
}

/// The scored builders of a balanced run, its scores including a duration when `has_duration`: `mac-1` picked at
/// 40.4 s with a free slot, then `host` at 125 s, full and cold.
fn two_balanced(has_duration: bool) -> Balanced {
    Balanced {
        entries: vec![
            BalancedEntry {
                alias: "mac-1".to_owned(),
                tenths: 404,
                free: 1,
                cold: false,
                spared: false,
                trial: false,
            },
            BalancedEntry {
                alias: "host".to_owned(),
                tenths: 1250,
                free: 0,
                cold: true,
                spared: false,
                trial: false,
            },
        ],
        has_duration,
    }
}

/// A release line of `routing` facts.
fn release_routed(routing: RoutingFacts) -> JournalEvent {
    JournalEvent::Release {
        slots: vec![r"Local\gate-light-slot-0".to_owned()],
        held_seconds: 0.105,
        status: Some(0),
        facts: None,
        trace: Box::new(RunTrace::default()),
        cold: false,
        path: None,
        routing: Some(Box::new(routing)),
    }
}

/// A release line carries the run's routing facts after `path`, each field only when the run has one.
#[test]
fn a_release_line_carries_not_routed_reason_fell_back_balanced_and_parent_pid_when_given() {
    let event = release_routed(RoutingFacts {
        not_routed: Some("--local".to_owned()),
        reason: Some("built here".to_owned()),
        fell_back: vec![FallbackReason::Full, FallbackReason::Busy],
        fell_back_missing: Vec::new(),
        balanced: Some(two_balanced(true)),
        parent_pid: Some(40267),
        sent_words: None,
        stage: None,
        low_disk: None,
    });
    let line = journal_line(&identity(), ts(NOW), &event, None, None);

    assert_eq!(
        own_keys(&line),
        [
            "slots",
            "heldSeconds",
            "status",
            "wallSeconds",
            "adjustedSeconds",
            "verdict",
            "notRouted",
            "reason",
            "fellBack",
            "balanced",
            "parentPid"
        ]
    );
    assert!(
        line.ends_with(concat!(
            r#""notRouted":"--local","reason":"built here","fellBack":["full","busy"],"#,
            r#""balanced":[{"builder":"mac-1","expectedSeconds":40.4,"free":1,"cold":false},"#,
            r#"{"builder":"host","expectedSeconds":125.0,"free":0,"cold":true}],"parentPid":40267}"#
        )),
        "{line}"
    );
}

/// A release line names what each attempt found missing right after `fellBack`, each by the attempt's index there.
#[test]
fn a_release_line_names_what_each_attempt_found_missing() {
    let event = release_routed(RoutingFacts {
        fell_back: vec![FallbackReason::Full, FallbackReason::Parity],
        fell_back_missing: vec![FellBackMissing {
            attempt: 1,
            missing: two_missing(),
        }],
        parent_pid: Some(40267),
        ..RoutingFacts::default()
    });
    let line = journal_line(&identity(), ts(NOW), &event, None, None);

    assert!(
        line.ends_with(&format!(
            r#""fellBack":["full","parity"],"fellBackMissing":[{{"attempt":1,"missing":{TWO_MISSING}}}],"parentPid":40267}}"#
        )),
        "{line}"
    );
}

/// A release line's `balanced` entry writes `"spared": true` for a spared builder and no `spared` key for any other.
#[test]
fn a_release_line_writes_spared_only_for_a_spared_builder() {
    let mut balanced = two_balanced(true);
    balanced.entries[1].spared = true;
    let event = release_routed(RoutingFacts {
        not_routed: None,
        reason: None,
        fell_back: Vec::new(),
        fell_back_missing: Vec::new(),
        balanced: Some(balanced),
        parent_pid: None,
        sent_words: None,
        stage: None,
        low_disk: None,
    });
    let line = journal_line(&identity(), ts(NOW), &event, None, None);
    let entries = &parsed(&line)["balanced"];

    assert_eq!(entries[1]["spared"], true, "{line}");
    assert!(entries[0].get("spared").is_none(), "{line}");
    assert!(
        line.contains(r#"{"builder":"host","expectedSeconds":125.0,"free":0,"cold":true,"spared":true}"#),
        "spared follows cold: {line}"
    );
}

/// A release line's `balanced` entry writes `"trial": true` for a trial builder and no `trial` key for any other.
#[test]
fn a_release_line_writes_trial_only_for_a_trial_builder() {
    let mut balanced = two_balanced(true);
    balanced.entries[0].trial = true;
    let event = release_routed(RoutingFacts {
        balanced: Some(balanced),
        ..RoutingFacts::default()
    });
    let line = journal_line(&identity(), ts(NOW), &event, None, None);

    assert!(
        line.contains(r#"{"builder":"mac-1","expectedSeconds":40.4,"free":1,"cold":false,"trial":true}"#),
        "trial follows cold: {line}"
    );
    assert!(parsed(&line)["balanced"][1].get("trial").is_none(), "{line}");
}

/// A queue line writes the sent words after `pinned`, and writes no field for none.
#[test]
fn a_queue_writes_its_sent_words_after_pinned() {
    let queue = |sent_words: Option<&str>| JournalEvent::Queue {
        log: "x".to_owned(),
        not_routed: Some("no pattern".to_owned()),
        reason: None,
        pinned: true,
        sent_words: sent_words.map(str::to_owned),
        desktop_hidden: false,
    };
    let line = journal_line(&identity(), ts(NOW), &queue(Some("cargo test a.txt")), None, None);
    assert_eq!(own_keys(&line), ["log", "notRouted", "pinned", "sentWords"]);
    assert_eq!(parsed(&line)["sentWords"], "cargo test a.txt");
    assert_eq!(
        own_keys(&journal_line(&identity(), ts(NOW), &queue(None), None, None)),
        ["log", "notRouted", "pinned"]
    );
}

/// A queue line writes the hidden desktop after `sentWords`, and writes no field when its command runs on the screen.
#[test]
fn a_queue_writes_its_hidden_desktop_after_its_sent_words() {
    let queue = |desktop_hidden: bool| JournalEvent::Queue {
        log: "x".to_owned(),
        not_routed: Some("no pattern".to_owned()),
        reason: None,
        pinned: true,
        sent_words: Some("cargo test a.txt".to_owned()),
        desktop_hidden,
    };
    let line = journal_line(&identity(), ts(NOW), &queue(true), None, None);
    assert_eq!(own_keys(&line), ["log", "notRouted", "pinned", "sentWords", "desktop"]);
    assert_eq!(parsed(&line)["desktop"], "hidden");
    assert_eq!(
        own_keys(&journal_line(&identity(), ts(NOW), &queue(false), None, None)),
        ["log", "notRouted", "pinned", "sentWords"],
        "a run on the screen writes no desktop field"
    );
}

/// A release line writes the sent words after `parentPid` and before `stage`, and writes no field for none; the words
/// alone make the routing facts worth a key.
#[test]
fn a_release_writes_its_sent_words_after_parent_pid() {
    let event = release_routed(RoutingFacts {
        parent_pid: Some(7),
        sent_words: Some("cargo test".to_owned()),
        stage: Some(StageFacts {
            host: "host".to_owned(),
            key: "key".to_owned(),
            status: Some(0),
            outcome: StageOutcome::Clean,
            seconds: 1.0,
        }),
        ..RoutingFacts::default()
    });
    let line = journal_line(&identity(), ts(NOW), &event, None, None);
    let keys = own_keys(&line);
    assert_eq!(keys[keys.len() - 3..], ["parentPid", "sentWords", "stage"], "{line}");
    assert_eq!(parsed(&line)["sentWords"], "cargo test");

    let only = RoutingFacts {
        sent_words: Some("cargo test".to_owned()),
        ..RoutingFacts::default()
    };
    assert!(!only.is_empty(), "the sent words are a fact of the run");
    assert!(RoutingFacts::default().is_empty());
}

/// A commit's release line carries its stage as one `stage` object, last, which reads back as the facts it was written
/// from; a stage with no status writes `null`.
#[test]
fn a_release_line_carries_a_commit_stage_that_reads_back_as_it_was() {
    for (status, outcome) in [
        (Some(0), StageOutcome::Applied),
        (None, StageOutcome::FellBack),
        (Some(3), StageOutcome::HooksFailed),
    ] {
        let stage = StageFacts {
            host: "builder".to_owned(),
            key: "app-1a2b3c4d".to_owned(),
            status,
            outcome,
            seconds: 1.25,
        };
        let routing = RoutingFacts {
            stage: Some(stage.clone()),
            ..RoutingFacts::default()
        };
        assert!(!routing.is_empty(), "the stage is a routing fact");
        let line = journal_line(&identity(), ts(NOW), &release_routed(routing), None, None);

        assert_eq!(own_keys(&line).last().map(String::as_str), Some("stage"), "{line}");
        let value: Value = serde_json::from_str(&line).expect("the line is JSON");
        let read: StageFacts = serde_json::from_value(value["stage"].clone()).expect("the stage reads back");
        assert_eq!(read, stage, "{line}");
    }
    let line = journal_line(
        &identity(),
        ts(NOW),
        &release_routed(RoutingFacts {
            stage: Some(StageFacts {
                host: "builder".to_owned(),
                key: "app-1a2b3c4d".to_owned(),
                status: None,
                outcome: StageOutcome::HooksFailed,
                seconds: 0.5,
            }),
            ..RoutingFacts::default()
        }),
        None,
        None,
    );
    assert!(
        line.ends_with(r#""stage":{"host":"builder","key":"app-1a2b3c4d","status":null,"outcome":"hooksFailed","seconds":0.5}}"#),
        "{line}"
    );
}

/// A run whose only routing fact is its balanced pick still journals it, each expected time `null` when the scores
/// include no duration.
#[test]
fn a_release_line_with_only_balanced_routing_facts_carries_them() {
    let routing = RoutingFacts {
        balanced: Some(two_balanced(false)),
        ..RoutingFacts::default()
    };
    assert!(!routing.is_empty(), "the balanced builders are a routing fact");
    let line = journal_line(&identity(), ts(NOW), &release_routed(routing), None, None);

    assert_eq!(
        own_keys(&line),
        ["slots", "heldSeconds", "status", "wallSeconds", "adjustedSeconds", "verdict", "balanced"]
    );
    assert!(
        line.ends_with(concat!(
            r#""balanced":[{"builder":"mac-1","expectedSeconds":null,"free":1,"cold":false},"#,
            r#"{"builder":"host","expectedSeconds":null,"free":0,"cold":true}]}"#
        )),
        "{line}"
    );
}

/// A release line of a run with no routing facts has none of their keys.
#[test]
fn a_release_line_without_routing_facts_has_none_of_their_keys() {
    let line = journal_line(&identity(), ts(NOW), &release(None), None, None);

    assert_eq!(
        own_keys(&line),
        ["slots", "heldSeconds", "status", "wallSeconds", "adjustedSeconds", "verdict"]
    );
}

#[test]
fn release_without_run_facts_writes_nulls_and_unknown() {
    let mut event = release(None);
    if let JournalEvent::Release { status, .. } = &mut event {
        *status = None;
    }
    let line = journal_line(&identity(), ts(NOW), &event, None, None);

    assert!(
        line.ends_with(r#""heldSeconds":0.105,"status":null,"wallSeconds":null,"adjustedSeconds":null,"verdict":"unknown"}"#),
        "{line}"
    );
}

#[test]
fn seconds_round_to_three_decimals() {
    let take = journal_line(
        &identity(),
        ts(NOW),
        &JournalEvent::Take {
            slots: Vec::new(),
            waited_seconds: 1.234_56,
            abandoned: Vec::new(),
            machine: None,
            parent_pid: None,
        },
        None,
        None,
    );
    let released = journal_line(
        &identity(),
        ts(NOW),
        &JournalEvent::Release {
            slots: Vec::new(),
            held_seconds: 0.000_4,
            status: Some(3),
            facts: Some(RunFacts {
                wall_seconds: 10.308_49,
                adjusted_seconds: Some(2.999_9),
                avg_cores: None,
                peak_cores: None,
                free_cores: None,
                verdict: Verdict::Failed,
            }),
            trace: Box::new(RunTrace::default()),
            cold: false,
            path: None,
            routing: None,
        },
        None,
        None,
    );

    assert!(take.ends_with(r#""waitedSeconds":1.235}"#), "{take}");
    assert!(
        released.ends_with(r#""heldSeconds":0.0,"status":3,"wallSeconds":10.308,"adjustedSeconds":3.0,"verdict":"failed"}"#),
        "{released}"
    );
}

#[test]
fn a_take_under_a_parent_names_it_after_waited_seconds() {
    let take = |parent_pid: Option<u32>| {
        let event = JournalEvent::Take {
            slots: vec![r"Local\gate-slot-0".to_owned()],
            waited_seconds: 0.25,
            abandoned: Vec::new(),
            machine: None,
            parent_pid,
        };
        journal_line(&identity(), ts(NOW), &event, None, None)
    };

    let under = take(Some(4242));
    assert_eq!(own_keys(&under), ["slots", "waitedSeconds", "parentPid"]);
    assert_eq!(parsed(&under)["parentPid"], 4242);
    assert_eq!(own_keys(&take(None)), ["slots", "waitedSeconds"], "a gate under no parent names none");
}

#[test]
fn release_with_cores_writes_them_after_adjusted_seconds_to_one_decimal() {
    let facts = RunFacts {
        wall_seconds: 12.0,
        adjusted_seconds: Some(11.0),
        avg_cores: Some(7.44),
        peak_cores: Some(14.56),
        free_cores: Some(0.25),
        verdict: Verdict::Passed,
    };
    let released = journal_line(&identity(), ts(NOW), &release(Some(facts)), None, None);

    assert_eq!(
        own_keys(&released),
        [
            "slots",
            "heldSeconds",
            "status",
            "wallSeconds",
            "adjustedSeconds",
            "avgCores",
            "peakCores",
            "freeCores",
            "verdict"
        ]
    );
    assert!(
        released.ends_with(r#""adjustedSeconds":11.0,"avgCores":7.4,"peakCores":14.6,"freeCores":0.2,"verdict":"passed"}"#),
        "{released}"
    );
}

#[test]
fn release_without_cores_omits_them() {
    let facts = RunFacts {
        wall_seconds: 12.0,
        adjusted_seconds: Some(11.0),
        avg_cores: None,
        peak_cores: None,
        free_cores: None,
        verdict: Verdict::Passed,
    };
    let measured = journal_line(&identity(), ts(NOW), &release(Some(facts)), None, None);
    let unknown = journal_line(&identity(), ts(NOW), &release(None), None, None);

    for line in [measured, unknown] {
        assert!(
            ["avgCores", "peakCores", "freeCores"].iter().all(|key| parsed(&line).get(key).is_none()),
            "{line}"
        );
    }
}

/// A trace with every field set, as a routed run's would not be: the writer writes whatever it is given.
pub fn full_trace() -> RunTrace {
    RunTrace {
        cpu_seconds: Some(41.26),
        cpu_user_seconds: Some(38.02),
        cpu_system_seconds: Some(3.24),
        processes: Some(37),
        peak_processes: Some(9),
        // 1536 MiB and a little over a half of one.
        peak_commit_bytes: Some(1_611_212_736),
        priority: Some("belowNormal"),
        load_free_share: Some(0.734),
        children: vec![
            TracedChild {
                cmd: "dotnet build".to_owned(),
                image: Some(r"C:\Program Files\dotnet\dotnet.exe".to_owned()),
                start: 1.04,
                end: Some(30.66),
                cpu: 28.04,
            },
            TracedChild {
                cmd: "node.exe".to_owned(),
                image: None,
                start: 2.0,
                end: None,
                cpu: 1.0,
            },
        ],
        phases: vec![("command", 12.0004), ("push", 1.5)],
    }
}

#[test]
fn a_release_s_trace_is_written_after_the_verdict_and_before_cold() {
    let facts = RunFacts {
        wall_seconds: 12.0,
        adjusted_seconds: Some(11.0),
        avg_cores: None,
        peak_cores: None,
        free_cores: None,
        verdict: Verdict::Passed,
    };
    let event = JournalEvent::Release {
        slots: vec![r"Local\gate-light-slot-0".to_owned()],
        held_seconds: 0.105,
        status: Some(0),
        facts: Some(facts),
        trace: Box::new(full_trace()),
        cold: true,
        path: None,
        routing: None,
    };
    let released = journal_line(&identity(), ts(NOW), &event, None, None);

    assert_eq!(
        own_keys(&released),
        [
            "slots",
            "heldSeconds",
            "status",
            "wallSeconds",
            "adjustedSeconds",
            "verdict",
            "cpuSeconds",
            "cpuUserSeconds",
            "cpuSystemSeconds",
            "processes",
            "peakProcesses",
            "peakCommitMiB",
            "priority",
            "loadFreeShare",
            "children",
            "phases",
            "cold"
        ]
    );
    let line = parsed(&released);
    assert_eq!(
        (
            &line["cpuSeconds"],
            &line["cpuUserSeconds"],
            &line["cpuSystemSeconds"],
            &line["processes"],
            &line["peakProcesses"],
            &line["peakCommitMiB"],
            &line["priority"],
            &line["loadFreeShare"]
        ),
        (
            &json!(41.3),
            &json!(38.0),
            &json!(3.2),
            &json!(37),
            &json!(9),
            &json!(1537),
            &json!("belowNormal"),
            &json!(0.73)
        )
    );
    assert_eq!(
        line["children"],
        json!([
            {"cmd": "dotnet build", "image": r"C:\Program Files\dotnet\dotnet.exe", "start": 1.0, "end": 30.7, "cpu": 28.0},
            {"cmd": "node.exe", "start": 2.0, "end": null, "cpu": 1.0}
        ])
    );
    assert!(
        released.contains(r#"{"cmd":"dotnet build","image":"C:\\Program Files\\dotnet\\dotnet.exe","start":1.0,"end":30.7,"cpu":28.0}"#),
        "a child's fields are cmd, image, start, end and cpu, in that order: {released}"
    );
    assert!(
        released.contains(r#"{"cmd":"node.exe","start":2.0,"#),
        "an unread image is left out: {released}"
    );
    assert_eq!(line["phases"], json!({"command": 12.0, "push": 1.5}));
}

#[test]
fn a_release_s_trace_gives_its_peak_commit_in_the_nearest_whole_mib() {
    // 1536 MiB and a little under a half of one, exactly a half of one, and nothing committed.
    for (bytes, mib) in [(1_611_012_736, 1536), (524_288, 1), (524_287, 0), (0, 0)] {
        let mut event = release(None);
        if let JournalEvent::Release { trace, .. } = &mut event {
            trace.peak_commit_bytes = Some(bytes);
        }
        let released = journal_line(&identity(), ts(NOW), &event, None, None);
        assert_eq!(parsed(&released)["peakCommitMiB"], json!(mib), "{bytes} bytes: {released}");
    }
}

#[test]
fn an_empty_trace_writes_none_of_its_fields() {
    let released = journal_line(&identity(), ts(NOW), &release(None), None, None);

    let trace_keys = [
        "cpuSeconds",
        "cpuUserSeconds",
        "cpuSystemSeconds",
        "processes",
        "peakProcesses",
        "peakCommitMiB",
        "priority",
        "loadFreeShare",
        "children",
        "phases",
    ];
    assert!(trace_keys.iter().all(|key| parsed(&released).get(key).is_none()), "{released}");
}

#[test]
fn seconds_round_a_midpoint_to_even_as_dotnet_does() {
    let waited = |seconds: f64| {
        let line = journal_line(
            &identity(),
            ts(NOW),
            &JournalEvent::Take {
                slots: Vec::new(),
                waited_seconds: seconds,
                abandoned: Vec::new(),
                machine: None,
                parent_pid: None,
            },
            None,
            None,
        );
        parsed(&line)["waitedSeconds"].clone()
    };

    assert_eq!(waited(0.0625), json!(0.062), "a midpoint goes down to the even digit");
    assert_eq!(waited(0.0635), json!(0.064), "a midpoint goes up to the even digit");
    assert_eq!(waited(4.567_89), json!(4.568));
}

#[test]
fn append_ends_every_line_with_lf_and_writes_no_bom() {
    let root = fresh_dir("append_ends_every_line_with_lf_and_writes_no_bom");

    for line in [r#"{"v":1,"event":"queue","note":"é"}"#, r#"{"v":1,"event":"take"}"#] {
        let appended = append_line(&root, &FakeLock::Free, fixed(line), ts(NOW));
        assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
    }

    let bytes = fs::read(root.join("events.jsonl")).expect("the journal was written");
    assert_eq!(
        String::from_utf8(bytes).expect("the journal is UTF-8"),
        "{\"v\":1,\"event\":\"queue\",\"note\":\"é\"}\n{\"v\":1,\"event\":\"take\"}\n",
        "no byte order mark, one LF after each line"
    );
}

#[test]
fn torn_last_line_gets_a_line_feed_first() {
    let root = fresh_dir("torn_last_line_gets_a_line_feed_first");
    fs::write(root.join("events.jsonl"), "{\"event\":\"queue\"}\n{\"event\":\"ta").expect("the journal can be seeded");

    let appended = append_line(&root, &FakeLock::Free, fixed(r#"{"event":"release"}"#), ts(NOW));

    assert!(appended.written, "{appended:?}");
    assert_eq!(
        fs::read_to_string(root.join("events.jsonl")).expect("the journal can be read"),
        "{\"event\":\"queue\"}\n{\"event\":\"ta\n{\"event\":\"release\"}\n"
    );
}

#[test]
fn journal_below_the_cap_does_not_roll() {
    let root = fresh_dir("journal_below_the_cap_does_not_roll");
    let seed = seed_lines(JOURNAL_CAP_BYTES - 1);
    fs::write(root.join("events.jsonl"), text(&seed)).expect("the journal can be seeded");

    let appended = append_line(&root, &FakeLock::Free, fixed(r#"{"event":"take"}"#), ts(NOW));

    assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
    assert!(!root.join("events.1.jsonl").exists(), "a journal under the cap stays where it is");
    assert!(!root.join("archive").exists(), "nothing rolled, so nothing is archived");
    assert_eq!(lines_of(&root.join("events.jsonl")).len(), seed.len() + 1);
}

#[test]
fn journal_at_the_cap_rolls_before_the_append() {
    let root = fresh_dir("journal_at_the_cap_rolls_before_the_append");
    let seed = text(&seed_lines(JOURNAL_CAP_BYTES));
    fs::write(root.join("events.jsonl"), &seed).expect("the journal can be seeded");

    let appended = append_line(&root, &FakeLock::Free, fixed(r#"{"event":"take"}"#), ts(NOW));

    assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
    assert_eq!(fs::read_to_string(root.join("events.1.jsonl")).expect("the journal was rolled"), seed);
    assert_eq!(
        fs::read_to_string(root.join("events.jsonl")).expect("a new journal was begun"),
        "{\"event\":\"take\"}\n"
    );
}

#[test]
fn roll_replaces_an_existing_events_1() {
    let root = fresh_dir("roll_replaces_an_existing_events_1");
    let seed = text(&seed_lines(JOURNAL_CAP_BYTES));
    fs::write(root.join("events.jsonl"), &seed).expect("the journal can be seeded");
    fs::write(root.join("events.1.jsonl"), "{\"event\":\"older\"}\n").expect("an older roll can be seeded");

    let appended = append_line(&root, &FakeLock::Free, fixed(r#"{"event":"take"}"#), ts(NOW));

    assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
    assert_eq!(fs::read_to_string(root.join("events.1.jsonl")).expect("the journal was rolled"), seed);
}

/// Makes the entries of `root` that older and newer builds' durations stores and stages leave there, each a file or a folder
/// holding one; the names of those a sweep removes, then of those it never does.
fn seed_other_stores(root: &Path) -> ([&'static str; 7], [&'static str; 4]) {
    let old = [
        "durations.json",
        "durations.json.12.0.tmp",
        "durations-1",
        "durations-1.12.tmp",
        "durations-2",
        "durations-2.12.tmp",
        "durations-3.12.tmp",
    ];
    let kept = ["durations-4", "durations-4.12.tmp", "durations-old", "durations.rebuilding"];
    for name in old.iter().chain(&kept) {
        let path = root.join(name);
        if name.starts_with("durations.") {
            fs::write(path, "{}").expect("a file can be seeded");
        } else {
            fs::create_dir_all(&path).expect("a folder can be made");
            fs::write(path.join("00.json"), "{}").expect("a folder can hold a file");
        }
    }
    (old, kept)
}

/// Rolls the journal of `root` over with an append at `now`, asserting it has nothing to say.
fn roll_at(root: &Path, now: Timestamp) {
    fs::write(root.join("events.jsonl"), text(&seed_lines(JOURNAL_CAP_BYTES))).expect("the journal can be seeded");
    let appended = append_line(root, &FakeLock::Free, fixed(r#"{"event":"take"}"#), now);
    assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
}

/// Those of `names` that stand under `root`.
fn standing<'a>(root: &Path, names: &[&'a str]) -> Vec<&'a str> {
    names.iter().copied().filter(|name| root.join(name).exists()).collect()
}

#[test]
fn a_rollover_removes_the_old_durations_stores_left_alone_for_a_day() {
    let root = fresh_dir("a_rollover_removes_the_old_durations_stores");
    let (old, kept) = seed_other_stores(&root);
    let two_days_on = Timestamp::now() + SignedDuration::from_hours(48);

    roll_at(&root, two_days_on);
    assert_eq!(standing(&root, &old), old, "nothing is removed before this build has a store");

    write_store(&root, &DurationStore::new()).expect("this build's store can be written");
    roll_at(&root, Timestamp::now());
    assert_eq!(standing(&root, &old), old, "an older gate still running keeps the store it just wrote");

    roll_at(&root, two_days_on + SignedDuration::from_hours(1));

    assert_eq!(standing(&root, &old), Vec::<&str>::new());
    assert_eq!(standing(&root, &kept), kept, "a newer build's store, and what is none, are left");
    assert!(store_folder(&root).is_dir(), "this build's store is never swept, however old");
    let left: Vec<String> = fs::read_dir(&root)
        .expect("the root can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("durations-1") || name.starts_with("durations-2") || name.starts_with("durations-3."))
        .collect();
    assert_eq!(left, Vec::<String>::new(), "no folder is left half removed");
}

#[test]
fn failed_roll_appends_in_place_and_says_so() {
    let root = fresh_dir("failed_roll_appends_in_place_and_says_so");
    let seed = text(&seed_lines(JOURNAL_CAP_BYTES));
    let journal = root.join("events.jsonl");
    let rolled = root.join("events.1.jsonl");
    fs::write(&journal, &seed).expect("the journal can be seeded");
    // A folder where the rolled journal goes: no rename replaces it on either platform.
    fs::create_dir_all(&rolled).expect("the blocking folder can be made");
    fs::write(rolled.join("keep"), "x").expect("the blocking folder can hold a file");

    let appended = append_line(&root, &FakeLock::Free, fixed(r#"{"event":"take"}"#), ts(NOW));

    assert!(appended.written, "{appended:?}");
    assert_eq!(
        fs::read_to_string(&journal).expect("the journal can be read"),
        format!("{seed}{{\"event\":\"take\"}}\n"),
        "the line is appended to the journal as it is"
    );
    assert_eq!(appended.notes.len(), 1, "{appended:?}");
    assert!(matches!(appended.notes[0], JournalNote::RollFailed { .. }), "{appended:?}");
    let said = appended.notes[0].to_string();
    let prefix = format!("could not move {} over {}: ", journal.display(), rolled.display());
    assert!(said.starts_with(&prefix), "{said}");
    assert!(said.ends_with("; appended to it as it is"), "{said}");
    assert!(!root.join("archive").exists(), "nothing rolled, so nothing is archived");
}

#[test]
fn lock_timeout_skips_the_line_and_reports_it() {
    let root = fresh_dir("lock_timeout_skips_the_line_and_reports_it").join("root");

    let appended = append_line(&root, &FakeLock::Busy, fixed(r#"{"event":"take"}"#), ts(NOW));

    assert!(!appended.written && !appended.abandoned, "{appended:?}");
    assert!(!root.exists(), "nothing is touched without the lock");
    let said: Vec<String> = appended.notes.iter().map(ToString::to_string).collect();
    assert_eq!(
        said,
        [format!(
            r"could not write the journal {} (Local\gate-test-journal was not free within 2 s)",
            root.join("events.jsonl").display()
        )]
    );
}

#[test]
fn abandoned_lock_still_writes() {
    let root = fresh_dir("abandoned_lock_still_writes");

    let appended = append_line(&root, &FakeLock::Abandoned, fixed(r#"{"event":"take"}"#), ts(NOW));

    assert!(appended.written && appended.abandoned && appended.notes.is_empty(), "{appended:?}");
    assert_eq!(lines_of(&root.join("events.jsonl")), [r#"{"event":"take"}"#]);
}

#[test]
fn a_take_with_abandoned_slots_lists_them_after_waited_seconds() {
    let take = journal_line(
        &identity(),
        ts(NOW),
        &JournalEvent::Take {
            slots: vec![r"Local\gate-1a2b3c4d-slot-0".to_owned()],
            waited_seconds: 0.5,
            abandoned: vec![r"Local\gate-1a2b3c4d-slot-0".to_owned()],
            machine: None,
            parent_pid: None,
        },
        None,
        None,
    );

    assert!(
        take.ends_with(r#""waitedSeconds":0.5,"abandoned":["Local\\gate-1a2b3c4d-slot-0"]}"#),
        "{take}"
    );
}

#[test]
fn a_take_with_no_abandoned_slots_has_no_abandoned_key() {
    let take = journal_line(
        &identity(),
        ts(NOW),
        &JournalEvent::Take {
            slots: Vec::new(),
            waited_seconds: 0.5,
            abandoned: Vec::new(),
            machine: None,
            parent_pid: None,
        },
        None,
        None,
    );

    assert!(
        !parsed(&take).as_object().expect("a line is an object").contains_key("abandoned"),
        "{take}"
    );
    assert!(take.ends_with(r#""waitedSeconds":0.5}"#), "{take}");
}

#[test]
fn journal_line_lists_the_lock_on_a_queue_line() {
    let line = journal_line(
        &identity(),
        ts(NOW),
        &JournalEvent::Queue {
            log: "x".to_owned(),
            not_routed: None,
            reason: None,
            pinned: false,
            sent_words: None,
            desktop_hidden: false,
        },
        None,
        Some(r"Local\gate-test-journal"),
    );

    assert!(line.ends_with(r#""log":"x","abandoned":["Local\\gate-test-journal"]}"#), "{line}");
}

#[test]
fn journal_line_puts_the_lock_after_the_slots_on_a_take() {
    let line = journal_line(
        &identity(),
        ts(NOW),
        &JournalEvent::Take {
            slots: vec![r"Local\gate-1a2b3c4d-slot-0".to_owned()],
            waited_seconds: 0.5,
            abandoned: vec![r"Local\gate-1a2b3c4d-slot-0".to_owned()],
            machine: None,
            parent_pid: None,
        },
        None,
        Some(r"Local\gate-test-journal"),
    );

    assert!(
        line.ends_with(r#""waitedSeconds":0.5,"abandoned":["Local\\gate-1a2b3c4d-slot-0","Local\\gate-test-journal"]}"#),
        "{line}"
    );
}

#[test]
fn a_line_appended_under_an_abandoned_journal_lock_lists_the_lock() {
    let root = fresh_dir("a_line_appended_under_an_abandoned_journal_lock_lists_the_lock");

    let appended = append_line(
        &root,
        &FakeLock::Abandoned,
        |abandoned| {
            journal_line(
                &identity(),
                ts(NOW),
                &JournalEvent::Queue {
                    log: "x".to_owned(),
                    not_routed: None,
                    reason: None,
                    pinned: false,
                    sent_words: None,
                    desktop_hidden: false,
                },
                None,
                abandoned,
            )
        },
        ts(NOW),
    );

    assert!(appended.written && appended.abandoned && appended.notes.is_empty(), "{appended:?}");
    let written = &lines_of(&root.join("events.jsonl"))[0];
    assert!(written.ends_with(r#""abandoned":["Local\\gate-test-journal"]}"#), "{written}");
}

#[test]
fn an_abandoned_lock_on_a_take_with_abandoned_slots_extends_its_list() {
    let root = fresh_dir("an_abandoned_lock_on_a_take_with_abandoned_slots_extends_its_list");
    let take = |abandoned: Option<&str>| {
        journal_line(
            &identity(),
            ts(NOW),
            &JournalEvent::Take {
                slots: vec![r"Local\gate-1a2b3c4d-slot-0".to_owned()],
                waited_seconds: 0.5,
                abandoned: vec![r"Local\gate-1a2b3c4d-slot-0".to_owned()],
                machine: None,
                parent_pid: None,
            },
            None,
            abandoned,
        )
    };

    let appended = append_line(&root, &FakeLock::Abandoned, take, ts(NOW));

    assert!(appended.written && appended.abandoned, "{appended:?}");
    let written = &lines_of(&root.join("events.jsonl"))[0];
    assert!(
        written.ends_with(r#""abandoned":["Local\\gate-1a2b3c4d-slot-0","Local\\gate-test-journal"]}"#),
        "{written}"
    );
}

#[test]
fn missing_root_is_created() {
    let root = fresh_dir("missing_root_is_created").join("not").join("yet");

    let appended = append_line(&root, &FakeLock::Free, fixed(r#"{"event":"queue"}"#), ts(NOW));

    assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
    assert_eq!(lines_of(&root.join("events.jsonl")), [r#"{"event":"queue"}"#]);
}

#[test]
fn rollover_while_others_append_loses_no_line() {
    const THREADS: usize = 8;
    const LINES: usize = 40;
    let root = fresh_dir("rollover_while_others_append_loses_no_line");
    let seed = seed_lines(JOURNAL_CAP_BYTES - 1);
    fs::write(root.join("events.jsonl"), text(&seed)).expect("the journal can be seeded");
    let lock = Arc::new(ThreadLock::default());
    let (done, finished) = mpsc::channel();
    let threads: Vec<_> = (0..THREADS)
        .map(|thread| {
            let (lock, root, done) = (Arc::clone(&lock), root.clone(), done.clone());
            thread::spawn(move || {
                for number in 0..LINES {
                    let event = if number.is_multiple_of(2) { "release" } else { "queue" };
                    let line = json!({"v": 1, "event": event, "thread": thread, "number": number}).to_string();
                    let appended = append_line(&root, &*lock, fixed(&line), ts(NOW));
                    assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
                }
                done.send(()).expect("the test waits for every thread");
            })
        })
        .collect();
    drop(done);
    for _ in 0..THREADS {
        finished.recv_timeout(HANG_GUARD).expect("every appending thread ends");
    }
    for thread in threads {
        thread.join().expect("no appending thread panicked");
    }

    let rolled = lines_of(&root.join("events.1.jsonl"));
    let current = lines_of(&root.join("events.jsonl"));
    assert_eq!(rolled[..seed.len()], seed[..], "the seed was rolled whole");
    let mut seen: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for line in rolled.iter().chain(&current) {
        let value = parsed(line);
        if let (Some(thread), Some(number)) = (value["thread"].as_u64(), value["number"].as_u64()) {
            seen.entry(thread).or_default().push(number);
        } else {
            assert!(value["seed"].is_u64(), "a line is a seed line or an appended one: {line}");
        }
    }
    assert!(current.iter().all(|line| parsed(line)["seed"].is_null()), "exactly one roll");
    let expected: Vec<u64> = (0..LINES as u64).collect();
    assert_eq!(seen.len(), THREADS);
    for (thread, numbers) in &seen {
        assert_eq!(numbers, &expected, "thread {thread}'s lines, each once and in order");
    }
    let archives = archive_names(&root);
    assert_eq!(archives.len(), 1, "{archives:?}");
    assert_eq!(
        gunzip(&root.join("archive").join(&archives[0])),
        text(&release_lines(&rolled)),
        "the archive holds the rolled file's release lines"
    );
}
