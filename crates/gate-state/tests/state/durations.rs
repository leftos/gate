//! The durations key and its normalised command, the estimate, the store, its rebuild from the journal
//! and the archive with its marker and swap, and the append that runs a caller's step inside the journal hold.

use std::cell::{Cell, RefCell};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use flate2::Compression;
use flate2::write::GzEncoder;
use gate_state::{
    Beside, DurationKey, DurationStore, Held, JournalEvent, JournalIdentity, JournalLock, KEY_VERSION, KeyInputs, KeyPlace, LockError, RebuildOwner,
    RebuildReads, RebuildReason, Recorded, RemoteTag, RunFacts, RunMarks, RunTrace, StoreError, StoreRead, StoreReadError, SwapBy, Swapped, Verdict,
    append_line_then, archive_rolled_journal, begin_rebuild, duration_key, journal_line, place_by_shape, read_all_shards, read_store, rebuild_store,
    rebuilding_path, record_run, shard_path, store_folder, swap_rebuilt, write_store,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::journal_write::{FakeLock, LOCK_NAME, fixed, fresh_dir};
use crate::support::ts;

/// The worktree root every in-git key of these tests strips.
pub const ROOT: &str = "X:/work/repo.wt/slug";
/// The system temp root the tests pass.
pub const TEMP: &str = "X:/scratch/Temp";
/// The moment every estimate is made at.
pub const NOW: &str = "2026-10-03T12:00:00Z";
/// The build box of a routed run.
const HOST: &str = "builder@build-box";

fn in_repo(sub: &str) -> KeyPlace {
    KeyPlace::InGit {
        repo: "repo".to_owned(),
        sub: sub.to_owned(),
        worktree_root: ROOT.to_owned(),
    }
}

/// The key of `command` run locally, in no critical class, from `folder`.
fn key_in(folder: &KeyPlace, command: &str) -> DurationKey {
    duration_key(&KeyInputs {
        folder,
        remote_host: None,
        critical: false,
        temp_root: Some(TEMP),
        command,
    })
}

/// The key of `command` run locally, in no critical class, at the worktree root.
fn local_key(command: &str) -> DurationKey {
    key_in(&in_repo(""), command)
}

pub fn passed(wall: f64) -> RunFacts {
    RunFacts {
        wall_seconds: wall,
        adjusted_seconds: Some(wall * 2.0),
        avg_cores: Some(1.5),
        peak_cores: Some(3.0),
        free_cores: None,
        verdict: Verdict::Passed,
    }
}

pub fn failed(wall: f64) -> RunFacts {
    RunFacts {
        verdict: Verdict::Failed,
        ..passed(wall)
    }
}

fn minutes_before_now(minutes: usize) -> Timestamp {
    ts(NOW) - SignedDuration::from_mins(i64::try_from(minutes).expect("a test's minutes fit"))
}

fn days_before_now(days: i64) -> Timestamp {
    ts(NOW) - SignedDuration::from_hours(days * 24)
}

/// Records passing runs of `walls` under `key`, oldest first, one minute apart, the last a minute before [`NOW`].
fn record_walls(store: &mut DurationStore, key: &DurationKey, walls: &[f64]) {
    for (index, wall) in walls.iter().enumerate() {
        store.record(key, minutes_before_now(walls.len() - index), &passed(*wall), false);
    }
}

/// The store under `root` when it reads as current.
fn current(root: &Path) -> Option<DurationStore> {
    match read_all_shards(root) {
        StoreRead::Current(store) => Some(store),
        StoreRead::NeedsRebuild(_) | StoreRead::Unavailable(_) | StoreRead::Newer => None,
    }
}

/// Why the store under `root` does not read, when it does not.
fn invalid(root: &Path) -> Option<StoreReadError> {
    match read_all_shards(root) {
        StoreRead::NeedsRebuild(RebuildReason::Invalid(error)) => Some(error),
        _ => None,
    }
}

/// The wall seconds of the samples `store` holds for `key`, oldest first.
fn walls_of(store: &DurationStore, key: &str) -> Vec<f64> {
    store
        .history(key)
        .map_or_default(|history| history.samples.iter().map(|sample| sample.wall).collect())
}

/// Commands in the shapes the gate's journal holds, each with the command part of its exact and family keys.
const COMMANDS: &[(&str, &str, &str)] = &[
    (
        r#"cargo nextest run --workspace --cargo-profile test-release -E "package(gate-state) or test(/^journal::/)""#,
        r#"cargo nextest run --workspace --cargo-profile test-release -E "package(gate-state) or test(/^journal::/)""#,
        "cargo nextest run --workspace --cargo-profile test-release <filter>",
    ),
    (
        "cargo clippy --workspace --all-targets --all-features -- -D warnings",
        "cargo clippy --workspace --all-targets --all-features -- -D warnings",
        "cargo clippy --workspace --all-targets --all-features -- -D warnings",
    ),
    (
        "dotnet build X:/work/repo.wt/slug/src/App/App.csproj -c Release",
        "dotnet build src/App/App.csproj -c Release",
        "dotnet build src/App/App.csproj -c Release",
    ),
    (
        r"dotnet test X:\work\repo.wt\slug\tests\App.Tests -c Release --no-build --filter FullyQualifiedName~Parser",
        "dotnet test tests/App.Tests -c Release --no-build --filter FullyQualifiedName~Parser",
        "dotnet test tests/App.Tests -c Release --no-build <filter>",
    ),
    (
        "pwsh -NoProfile -File tools/x.ps1 -Filter Pipeline",
        "pwsh -NoProfile -File tools/x.ps1 -Filter Pipeline",
        "pwsh -NoProfile -File tools/x.ps1 <filter>",
    ),
    ("git commit -F .tmp/msg-x.txt", "git commit -F \u{2026}", "git commit -F \u{2026}"),
    ("X:/tools/bin/cargo.exe build --release", "cargo build --release", "cargo build --release"),
    ("X:/work/repo.wt/slug/tools/gate.CMD -Log x", "gate -Log x", "gate -Log x"),
    (
        r#""X:/work/my tools/run.bat" "X:/work/repo.wt/slug/a b/c.txt""#,
        r#"run "a b/c.txt""#,
        r#"run "a b/c.txt""#,
    ),
    ("git show 22abea9", "git show <sha>", "git show <sha>"),
    (
        "git diff 5f524de0c1a2b3d4e5f60718293a4b5c6d7e8f90 HEAD",
        "git diff <sha> HEAD",
        "git diff <sha> HEAD",
    ),
    (
        "tool deadbeef 1234567 abc123 5f524de0c1a2b3d4e5f60718293a4b5c6d7e8f901",
        "tool deadbeef 1234567 abc123 5f524de0c1a2b3d4e5f60718293a4b5c6d7e8f901",
        "tool deadbeef 1234567 abc123 5f524de0c1a2b3d4e5f60718293a4b5c6d7e8f901",
    ),
    (
        "prek run --files a.rs b.rs c.rs --verbose",
        "prek run --files <files> --verbose",
        "prek run --files <files> --verbose",
    ),
    (
        "dotnet csharpier format --include src/A.cs src/B.cs",
        "dotnet csharpier format --include <files>",
        "dotnet csharpier format --include <files>",
    ),
    ("prek run --files=a.rs,b.rs", "prek run --files=a.rs,b.rs", "prek run --files=a.rs,b.rs"),
    (
        "pwsh -File X:/scratch/Temp/agent/run.ps1 -Case One",
        "pwsh -File \u{2026} -Case One",
        "pwsh -File \u{2026} -Case One",
    ),
    (
        r#"npx vitest run -t "parses a line""#,
        r#"npx vitest run -t "parses a line""#,
        "npx vitest run <filter>",
    ),
    ("npx vitest run -t --watch", "npx vitest run -t --watch", "npx vitest run -t --watch"),
    ("dotnet test -t --no-build", "dotnet test -t --no-build", "dotnet test -t --no-build"),
    ("dotnet test -t Parser", "dotnet test -t Parser", "dotnet test -t Parser"),
    (
        "cargo test --manifest-path X:/work/repo.wt/slug/crates/a/Cargo.toml",
        "cargo test --manifest-path crates/a/Cargo.toml",
        "cargo test --manifest-path crates/a/Cargo.toml",
    ),
    ("type x:/WORK/repo.wt/slug/README.md", "type README.md", "type README.md"),
    ("cargo run -- X:/work/repo.wt/slug", "cargo run -- .", "cargo run -- <args>"),
    (
        "diff X:/work/repo.wt/other/a.txt X:/work/repo.wt/slugger/b.txt",
        "diff repo:a.txt repo:b.txt",
        "diff repo:a.txt repo:b.txt",
    ),
    (
        "cargo test --manifest-path X:/work/other.wt/s/Cargo.toml",
        "cargo test --manifest-path other:Cargo.toml",
        "cargo test --manifest-path other:Cargo.toml",
    ),
    (
        r"cargo test --manifest-path=D:\tools.wt\main\Cargo.toml",
        "cargo test --manifest-path=tools:Cargo.toml",
        "cargo test --manifest-path=tools:Cargo.toml",
    ),
    (
        r"cargo test --manifest-path D:\repo.wt\slug\Cargo.toml",
        "cargo test --manifest-path Cargo.toml",
        "cargo test --manifest-path Cargo.toml",
    ),
    (
        "dotnet test --filter=Category=Fast",
        "dotnet test --filter=Category=Fast",
        "dotnet test <filter>",
    ),
    ("uv run pytest tests/test_a.py", "uv run pytest tests/test_a.py", "uv run pytest <files>"),
];

#[test]
fn normalize_table_of_real_commands() {
    for (command, exact, family) in COMMANDS {
        let key = local_key(command);
        assert_eq!(
            (key.exact.as_str(), key.family.as_str()),
            (format!("local::repo | {exact}").as_str(), format!("local::repo | {family}").as_str()),
            "command {command}"
        );
    }
}

#[test]
fn key_over_200_chars_is_cut_with_sha8() {
    let command = format!("echo {}", "a".repeat(300));
    let full = format!("local::repo | {command}");

    let key = local_key(&command);

    assert_eq!(key.exact, format!("{}{}", &full[..200], sha8(&full)));
    assert_eq!(key.family, key.exact, "a key without filters is its own family");

    let edge = format!("echo {}", "a".repeat(200 - "local::repo | echo ".len()));
    assert_eq!(
        local_key(&edge).exact,
        format!("local::repo | {edge}"),
        "a key of exactly 200 characters stays whole"
    );

    let wide = format!("echo {}", "\u{e9}".repeat(300));
    let wide_full = format!("local::repo | {wide}");
    let cut: String = wide_full.chars().take(200).collect();
    assert_eq!(
        local_key(&wide).exact,
        format!("{cut}{}", sha8(&wide_full)),
        "the cut counts characters, not bytes"
    );
}

/// The first 8 hex digits of the SHA-256 of `text`.
fn sha8(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    format!("{:02x}{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2], digest[3])
}

#[test]
fn exact_key_keeps_filter_family_key_replaces_it() {
    let journal = local_key(r#"cargo nextest run -E "test(/^journal::/)""#);
    let slots = local_key(r#"cargo nextest run -E "test(/^slots::/)""#);
    assert_ne!(journal.exact, slots.exact, "each filter has its own exact key");
    assert_eq!(journal.family, slots.family, "the filters share one family key");
    assert_eq!(journal.family, "local::repo | cargo nextest run <filter>");

    for (command, family) in [
        ("dotnet test --filter-class Parser.Tests", "dotnet test <filter>"),
        ("pwsh -File t.ps1 -filter Pipeline", "pwsh -File t.ps1 <filter>"),
        ("cargo test -T x -t y", "cargo test -T x -t y"),
        ("cargo nextest run -E -E x", "cargo nextest run -E <filter>"),
        ("cargo nextest run -E", "cargo nextest run -E"),
    ] {
        let key = local_key(command);
        assert_eq!(
            key.exact,
            format!("local::repo | {command}"),
            "the exact key keeps the filter of {command}"
        );
        assert_eq!(key.family, format!("local::repo | {family}"), "the family key of {command}");
    }
}

#[test]
fn a_cwd_outside_git_keys_on_its_full_path() {
    let folder = KeyPlace::OutsideGit {
        cwd: "X:/scratch/loose".to_owned(),
    };

    let key = key_in(&folder, "tool X:/work/other.wt/s/c.txt X:/scratch/loose/d.txt X:/work/other.wt/s");

    assert_eq!(
        key.exact, "local::x:/scratch/loose | tool other:c.txt X:/scratch/loose/d.txt other:.",
        "outside git the `.wt` component rule shortens a worktree path and keeps its repo"
    );
}

#[test]
fn an_outside_git_folder_keys_case_and_slash_insensitively() {
    let spellings = [r"X:\Scratch\Loose\", "x:/scratch/loose", "X:/SCRATCH/loose/"];

    let keys: Vec<String> = spellings
        .iter()
        .map(|cwd| key_in(&KeyPlace::OutsideGit { cwd: (*cwd).to_owned() }, "cargo build").exact)
        .collect();

    assert_eq!(keys, ["local::x:/scratch/loose | cargo build"; 3]);
}

#[test]
fn a_worktree_path_spelled_through_another_drive_shares_the_key() {
    let through_root = local_key("cargo test --manifest-path X:/work/repo.wt/slug/crates/a/Cargo.toml");

    let through_other_drive = local_key(r"cargo test --manifest-path D:\repo.wt\slug\crates\a\Cargo.toml");

    assert_eq!(through_other_drive, through_root);
    assert_eq!(through_root.exact, "local::repo | cargo test --manifest-path crates/a/Cargo.toml");
}

#[test]
fn a_flag_equals_path_value_loses_the_worktree_root() {
    for (command, exact) in [
        (
            "cargo test --manifest-path=X:/work/repo.wt/slug/crates/a/Cargo.toml",
            "cargo test --manifest-path=crates/a/Cargo.toml",
        ),
        (r"tool --out=D:\repo.wt\slug\target\x", "tool --out=target/x"),
        ("tool --root=X:/work/repo.wt/slug", "tool --root=."),
        ("dotnet test --filter=Category=Fast", "dotnet test --filter=Category=Fast"),
    ] {
        assert_eq!(local_key(command).exact, format!("local::repo | {exact}"), "command {command}");
    }
}

#[test]
fn a_remote_place_and_the_crit_class_are_in_the_key() {
    let folder = in_repo(r"crates\x/");

    let key = duration_key(&KeyInputs {
        folder: &folder,
        remote_host: Some(HOST),
        critical: true,
        temp_root: None,
        command: "cargo build",
    });

    assert_eq!(key.exact, "remote:builder@build-box:crit:repo/crates/x | cargo build");
    let local = local_key("cargo build");
    assert_eq!(local.exact, "local::repo | cargo build", "a local run in no class leaves both empty");
}

#[test]
fn p50_is_median_of_five_most_recent() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[100.0, 100.0, 100.0, 100.0, 100.0, 5.0, 1.0, 4.0, 2.0, 3.0]);

    let estimate = store.estimate(&key, ts(NOW)).expect("ten passing runs give an estimate");

    assert_eq!((estimate.p50, estimate.p90, estimate.p99, estimate.runs), (3.0, 100.0, 100.0, 10));
    assert_eq!(estimate.adjusted_p99, Some(200.0));
    assert!(!estimate.family);
    assert_eq!(estimate.key, key.exact);
}

#[test]
fn p90_p99_raised_to_p50() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    let mut walls = vec![1.0; 25];
    walls.extend([10.0, 1.0, 10.0, 1.0, 10.0]);
    record_walls(&mut store, &key, &walls);

    let estimate = store.estimate(&key, ts(NOW)).expect("thirty passing runs give an estimate");

    assert_eq!(
        (estimate.p50, estimate.p90, estimate.p99),
        (10.0, 10.0, 10.0),
        "p90 by nearest rank is 1 s, raised to the recent median"
    );
}

/// Records five passing runs of 10 wall seconds under `key`, the first `adjusted` of them with 1 adjusted second.
fn record_adjusted(store: &mut DurationStore, key: &DurationKey, adjusted: usize) {
    for minutes in 1..=5 {
        let facts = RunFacts {
            adjusted_seconds: (minutes <= adjusted).then_some(1.0),
            ..passed(10.0)
        };
        store.record(key, minutes_before_now(minutes), &facts, false);
    }
}

#[test]
fn adjusted_p99_is_not_raised_to_the_wall_p50() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_adjusted(&mut store, &key, 5);

    let estimate = store.estimate(&key, ts(NOW)).expect("five passing runs give an estimate");

    assert_eq!(
        (estimate.p50, estimate.adjusted_p90, estimate.adjusted_p99),
        (10.0, Some(1.0), Some(1.0)),
        "the wall p50 counts wall seconds, the adjusted percentiles load-adjusted ones"
    );
}

#[test]
fn adjusted_p99_needs_five_adjusted_samples() {
    let key = local_key("cargo build");
    let mut four = DurationStore::new();
    record_adjusted(&mut four, &key, 4);
    let mut five = DurationStore::new();
    record_adjusted(&mut five, &key, 5);

    let of = |store: &DurationStore| {
        let estimate = store.estimate(&key, ts(NOW)).expect("five passing runs give an estimate");
        (estimate.adjusted_p90, estimate.adjusted_p99)
    };

    assert_eq!(of(&four), (None, None), "four runs with adjusted seconds are too few");
    assert_eq!(of(&five), (Some(1.0), Some(1.0)));
}

#[test]
fn adjusted_p90_and_p99_differ_over_a_wide_window() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    let mut adjusteds = vec![1.0; 18];
    adjusteds.extend([2.0, 9.0]);
    for (index, adjusted) in adjusteds.into_iter().enumerate() {
        let facts = RunFacts {
            adjusted_seconds: Some(adjusted),
            ..passed(10.0)
        };
        store.record(&key, minutes_before_now(20 - index), &facts, false);
    }

    let estimate = store.estimate(&key, ts(NOW)).expect("twenty passing runs give an estimate");

    assert_eq!(
        (estimate.adjusted_p90, estimate.adjusted_p99),
        (Some(1.0), Some(9.0)),
        "the 90th and 99th percentiles of the adjusted seconds differ"
    );
}

#[test]
fn the_usual_time_is_the_median_of_the_last_five_passing_runs_from_one_up() {
    let key = local_key("cargo build");
    let table: [(&[f64], Option<f64>); 5] = [
        (&[], None),
        (&[7.0], Some(7.0)),
        (&[20.0, 10.0], Some(10.0)),
        (&[5.0, 1.0, 4.0, 2.0, 3.0], Some(3.0)),
        (&[100.0, 100.0, 5.0, 1.0, 4.0, 2.0, 3.0], Some(3.0)),
    ];

    for (walls, usual) in table {
        let mut store = DurationStore::new();
        record_walls(&mut store, &key, walls);
        assert_eq!(store.usual(&key, ts(NOW)), usual, "{walls:?}");
    }
}

#[test]
fn the_usual_time_counts_only_passing_runs_of_the_last_14_days() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    for minutes in 1..=5 {
        let time = days_before_now(14) - SignedDuration::from_mins(minutes);
        store.record(&key, time, &passed(100.0), false);
    }
    store.record(&key, minutes_before_now(2), &failed(50.0), false);
    assert_eq!(store.usual(&key, ts(NOW)), None, "older passing runs and a failed one");

    store.record(&key, minutes_before_now(1), &passed(3.0), false);
    assert_eq!(store.usual(&key, ts(NOW)), Some(3.0), "the one run in the window");
}

#[test]
fn the_usual_time_never_comes_from_a_family_key() {
    let mut store = DurationStore::new();
    record_walls(&mut store, &local_key("cargo nextest run -E other"), &[100.0; 5]);
    let mine = local_key("cargo nextest run -E mine");

    assert!(
        store.estimate(&mine, ts(NOW)).is_some_and(|estimate| estimate.family),
        "the family key has history"
    );
    assert_eq!(store.usual(&mine, ts(NOW)), None);
}

#[test]
fn five_passing_runs_needed() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[2.0, 2.0, 2.0, 2.0]);
    for minutes in 1..=3 {
        store.record(&key, minutes_before_now(minutes), &failed(9.0), false);
    }
    assert_eq!(store.estimate(&key, ts(NOW)), None, "four passing runs and three failures are not enough");

    store.record(&key, ts(NOW), &passed(2.0), false);

    assert_eq!(store.estimate(&key, ts(NOW)).map(|estimate| estimate.runs), Some(5));
}

#[test]
fn window_is_30_runs_or_14_days_whichever_is_fewer() {
    let many = local_key("cargo build");
    let mut store = DurationStore::new();
    let mut walls = vec![1000.0; 10];
    walls.extend((1..=30).map(f64::from));
    record_walls(&mut store, &many, &walls);

    let estimate = store.estimate(&many, ts(NOW)).expect("forty runs give an estimate");

    assert_eq!(
        (estimate.runs, estimate.p50, estimate.p90, estimate.p99),
        (30, 28.0, 28.0, 30.0),
        "only the newest thirty runs count; p90 by rank, 27 s, is raised to the recent median"
    );

    let old = local_key("cargo test");
    for _ in 0..10 {
        store.record(&old, days_before_now(20), &passed(1000.0), false);
    }
    record_walls(&mut store, &old, &[2.0; 6]);

    let recent = store.estimate(&old, ts(NOW)).expect("six recent runs give an estimate");

    assert_eq!((recent.runs, recent.p99), (6, 2.0), "runs more than 14 days old do not count");
    let edge = store.estimate(&old, ts(NOW) + SignedDuration::from_hours(14 * 24));
    assert_eq!(edge, None, "fourteen days on, the newest run has left the window");
}

#[test]
fn a_passing_cold_run_is_filed_apart_and_leaves_the_estimate_unchanged() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0, 11.0, 12.0, 13.0, 14.0]);
    let warm = store.estimate(&key, ts(NOW)).expect("five warm runs give an estimate");

    store.record(&key, ts(NOW), &passed(900.0), true);

    assert_eq!(
        store.estimate(&key, ts(NOW)),
        Some(warm),
        "a passing cold run leaves the estimate as it was"
    );
    let history = store.history(&key.exact).expect("the key has a history");
    let cold: Vec<f64> = history.cold.iter().map(|sample| sample.wall).collect();
    assert_eq!(
        (walls_of(&store, &key.exact), cold),
        (vec![10.0, 11.0, 12.0, 13.0, 14.0], vec![900.0]),
        "the warm runs stay the samples, the cold run goes apart"
    );
}

#[test]
fn a_failing_cold_run_is_counted_as_failed() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 5]);

    store.record(&key, ts(NOW), &failed(900.0), true);

    let history = store.history(&key.exact).expect("the key has a history");
    assert_eq!(
        (history.failed, history.samples.len(), history.cold.len()),
        (1, 5, 0),
        "a failing cold run is counted, never timed"
    );
}

#[test]
fn the_cold_list_keeps_the_newest_ten_within_the_window() {
    let windowed = local_key("cargo test");
    let mut short = DurationStore::new();
    short.record(&windowed, days_before_now(20), &passed(1000.0), true);
    short.record(&windowed, minutes_before_now(2), &passed(2.0), true);
    short.record(&windowed, minutes_before_now(1), &passed(1.0), true);

    let dropped: Vec<f64> = short
        .history(&windowed.exact)
        .expect("the key has a history")
        .cold
        .iter()
        .map(|sample| sample.wall)
        .collect();

    assert_eq!(
        dropped,
        [2.0, 1.0],
        "the cold run 20 days old leaves the window while the list is still short of ten"
    );

    let capped = local_key("cargo build");
    let mut store = DurationStore::new();
    let walls = [12.0, 11.0, 10.0, 9.0, 8.0, 7.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0];
    for (index, wall) in walls.iter().enumerate() {
        store.record(&capped, minutes_before_now(walls.len() - index), &passed(*wall), true);
    }

    let kept: Vec<f64> = store
        .history(&capped.exact)
        .expect("the key has a history")
        .cold
        .iter()
        .map(|sample| sample.wall)
        .collect();

    assert_eq!(
        kept,
        (1..=10).rev().map(f64::from).collect::<Vec<_>>(),
        "the newest ten cold runs, oldest first, the two oldest dropped"
    );
}

/// Records passing cold runs of `walls` under `key`, oldest first, one minute apart, the last a minute before [`NOW`].
fn record_cold(store: &mut DurationStore, key: &DurationKey, walls: &[f64]) {
    for (index, wall) in walls.iter().enumerate() {
        store.record(key, minutes_before_now(walls.len() - index), &passed(*wall), true);
    }
}

/// The cold gap of `key`'s estimate at `now`; `None` without an estimate or without a gap.
fn cold_gap_at(store: &DurationStore, key: &DurationKey, now: Timestamp) -> Option<f64> {
    store.estimate(key, now).and_then(|estimate| estimate.cold_gap)
}

#[test]
fn a_key_with_enough_cold_runs_gives_a_cold_gap_over_its_warm_figure() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 5]);
    record_cold(&mut store, &key, &[30.0, 100.0, 40.0]);

    assert_eq!(
        cold_gap_at(&store, &key, ts(NOW)),
        Some(30.0),
        "the cold runs' median 40 s over the warm mean 10 s, not their mean"
    );
}

#[test]
fn a_key_with_fewer_than_three_cold_runs_gives_no_cold_gap() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 5]);
    record_cold(&mut store, &key, &[40.0, 40.0]);

    assert_eq!(cold_gap_at(&store, &key, ts(NOW)), None, "two cold runs are too few");
}

#[test]
fn a_cold_run_older_than_the_window_does_not_count_toward_the_gap() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    store.record(&key, days_before_now(10), &passed(40.0), true);
    record_walls(&mut store, &key, &[10.0; 5]);
    record_cold(&mut store, &key, &[40.0, 40.0]);

    assert_eq!(cold_gap_at(&store, &key, ts(NOW)), Some(30.0), "three cold runs in the window give a gap");
    let later = ts(NOW) + SignedDuration::from_hours(5 * 24);
    assert_eq!(
        cold_gap_at(&store, &key, later),
        None,
        "five days on, the cold run 10 days old has left the window, leaving two"
    );
}

#[test]
fn a_cold_gap_below_zero_counts_as_zero() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 5]);
    record_cold(&mut store, &key, &[4.0, 4.0, 4.0]);

    assert_eq!(
        cold_gap_at(&store, &key, ts(NOW)),
        Some(0.0),
        "cold runs faster than warm ones cost nothing"
    );
}

#[test]
fn a_key_with_cold_runs_and_no_warm_estimate_gives_no_cold_gap() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 4]);
    record_cold(&mut store, &key, &[40.0; 5]);

    assert_eq!(store.estimate(&key, ts(NOW)), None, "four warm runs give no estimate");
    assert_eq!(cold_gap_at(&store, &key, ts(NOW)), None, "nor a gap, whatever the cold runs");
}

#[test]
fn the_cold_gap_comes_from_the_same_key_as_the_warm_figure() {
    let mine = local_key("cargo nextest run -E mine");
    let other = local_key("cargo nextest run -E other");
    let third = local_key("cargo nextest run -E third");
    assert_eq!((&mine.family, &other.family), (&third.family, &third.family), "one family");
    let mut store = DurationStore::new();
    record_walls(&mut store, &mine, &[10.0; 5]);
    record_cold(&mut store, &mine, &[40.0; 3]);
    record_cold(&mut store, &other, &[400.0; 3]);

    let exact = store.estimate(&mine, ts(NOW)).expect("five warm runs give an estimate");
    assert_eq!(
        (exact.family, exact.cold_gap),
        (false, Some(30.0)),
        "the exact key's own cold runs, never the family's"
    );
    let family = store.estimate(&third, ts(NOW)).expect("the family key gives an estimate");
    assert_eq!(
        (family.family, family.cold_gap),
        (true, Some(210.0)),
        "the family's cold median 220 s over its warm mean 10 s"
    );
}

#[test]
fn the_mean_is_over_the_window() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    for _ in 0..3 {
        store.record(&key, days_before_now(20), &passed(5000.0), false);
    }
    let mut walls = vec![1000.0; 10];
    walls.extend((1..=30).map(f64::from));
    record_walls(&mut store, &key, &walls);
    store.record(&key, ts(NOW), &failed(9000.0), false);

    let estimate = store.estimate(&key, ts(NOW)).expect("forty recent runs give an estimate");

    assert_eq!(
        (estimate.runs, estimate.mean),
        (30, 15.5),
        "the mean of the newest thirty passing runs, without older runs or failures"
    );
}

#[test]
fn failures_are_counted_not_timed() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 5]);
    for minutes in 1..=3 {
        store.record(&key, minutes_before_now(minutes), &failed(999.0), false);
    }
    store.record(
        &key,
        ts(NOW),
        &RunFacts {
            verdict: Verdict::TimedOut,
            ..passed(999.0)
        },
        false,
    );

    let history = store.history(&key.exact).expect("the key has a history");

    assert_eq!((history.failed, history.samples.len(), history.last), (4, 5, ts(NOW)));
    let estimate = store.estimate(&key, ts(NOW)).expect("five passing runs give an estimate");
    assert_eq!((estimate.runs, estimate.p99), (5, 10.0));
}

#[test]
fn family_runs_counts_passes_cold_runs_and_failures() {
    let filtered = |filter: &str| local_key(&format!("cargo nextest run -E {filter}"));
    let mut store = DurationStore::new();
    let asked = filtered("asked");
    assert_eq!(store.family_runs(&asked, ts(NOW)), 0, "no history");

    store.record(&filtered("a"), minutes_before_now(5), &passed(1.0), false);
    store.record(&filtered("b"), minutes_before_now(4), &passed(2.0), false);
    store.record(&filtered("a"), minutes_before_now(3), &passed(9.0), true);
    store.record(&filtered("b"), minutes_before_now(2), &failed(1.0), false);
    store.record(&filtered("c"), minutes_before_now(1), &failed(1.0), false);

    assert_eq!(
        store.family_runs(&asked, ts(NOW)),
        5,
        "two passes, a cold run and two failures of the family"
    );
    assert_eq!(
        store.family_runs(&local_key("cargo build"), ts(NOW)),
        0,
        "another command's family has none"
    );

    let mut idle = DurationStore::new();
    idle.record(&asked, days_before_now(14), &passed(1.0), false);
    assert_eq!(idle.family_runs(&asked, ts(NOW)), 1, "a newest release at the window's start counts");
    let later = ts(NOW) + SignedDuration::from_secs(1);
    assert_eq!(idle.family_runs(&asked, later), 0, "a key idle for more than 14 days has none");
}

#[test]
fn a_transfer_that_timed_out_leaves_the_history_unchanged() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 5]);
    let before = store.history(&key.exact).expect("the key has a history").clone();

    store.record(
        &key,
        ts(NOW),
        &RunFacts {
            verdict: Verdict::TransferTimedOut,
            ..passed(999.0)
        },
        false,
    );

    assert_eq!(store.history(&key.exact), Some(&before));
}

#[test]
fn a_transfer_that_failed_leaves_the_history_unchanged() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 5]);
    let before = store.history(&key.exact).expect("the key has a history").clone();

    store.record(
        &key,
        ts(NOW),
        &RunFacts {
            verdict: Verdict::TransferFailed,
            ..passed(999.0)
        },
        false,
    );

    assert_eq!(store.history(&key.exact), Some(&before));
}

#[test]
fn three_passing_runs_give_a_score_and_no_estimate() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    record_walls(&mut store, &key, &[10.0; 2]);
    assert_eq!(store.score_estimate(&key, ts(NOW)), None, "two runs give no score");
    assert_eq!(store.estimate(&key, ts(NOW)), None);

    record_walls(&mut store, &key, &[10.0]);
    let score = store.score_estimate(&key, ts(NOW)).expect("three runs give a score");

    assert_eq!((score.runs, score.adjusted_p90, score.adjusted_p99), (3, None, None));
    assert_eq!(store.estimate(&key, ts(NOW)), None);

    let own = local_key("cargo nextest run -E a");
    record_walls(&mut store, &local_key("cargo nextest run -E b"), &[10.0]);
    record_walls(&mut store, &own, &[10.0; 2]);
    let score = store.score_estimate(&own, ts(NOW)).expect("the family has three runs");

    assert!(score.family);
    assert_eq!((score.key.as_str(), score.runs), (own.family.as_str(), 3));
}

#[test]
fn a_family_estimate_says_it_is_one() {
    let filtered = |filter: &str| local_key(&format!("cargo nextest run -E test({filter})"));
    let mut store = DurationStore::new();
    for (minutes, filter) in [(5, "a"), (4, "b"), (3, "a"), (2, "c"), (1, "b")] {
        store.record(&filtered(filter), minutes_before_now(minutes), &passed(10.0), false);
    }
    let unseen = filtered("d");

    let estimate = store.estimate(&unseen, ts(NOW)).expect("the family has five runs");

    assert!(estimate.family);
    assert_eq!((estimate.key.as_str(), estimate.runs), (unseen.family.as_str(), 5));

    let own = filtered("a");
    record_walls(&mut store, &own, &[20.0; 3]);
    let exact = store.estimate(&own, ts(NOW)).expect("the exact key has five runs");
    assert!(!exact.family);
    assert_eq!((exact.key.as_str(), exact.runs), (own.exact.as_str(), 5));
}

#[test]
fn odd_release_values_are_not_samples() {
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    for wall in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        store.record(&key, ts(NOW), &passed(wall), false);
    }
    store.record(
        &key,
        ts(NOW),
        &RunFacts {
            verdict: Verdict::Unknown,
            ..passed(1.0)
        },
        false,
    );
    assert_eq!(store.history(&key.exact), None, "no run was filed");

    let root = fresh_dir("durations_odd_release_values");
    let line = |verdict: &str, wall: &str| {
        format!(
            concat!(
                r#"{{"v":1,"time":"2026-10-03T01:00:00Z","event":"release","pid":{},"kind":"heavy","cwd":"{ROOT}","#,
                r#""command":"cargo build","wallSeconds":{wall},"verdict":"{verdict}"}}"#
            ),
            verdict.len(),
            // A format string a macro builds cannot take its names from the scope.
            ROOT = ROOT,
            wall = wall,
            verdict = verdict,
        )
    };
    write_lines(
        &root.join("events.jsonl"),
        &[line("bogus", "1.0"), line("passed", "null"), line("unknown", "1.0")],
    );

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    assert_eq!(
        rebuilt.store.keys().count(),
        0,
        "an unknown verdict word, a missing wall time and `unknown` file nothing"
    );
    assert!(rebuilt.notes.is_empty(), "{:?}", rebuilt.notes);
}

#[test]
fn a_missing_store_reads_as_no_history_silently() {
    let root = fresh_dir("durations_missing_store");

    let read = read_store(&root, &local_key("cargo build"));

    assert_eq!(read, StoreRead::NeedsRebuild(RebuildReason::Missing));
}

/// Writes `text` as the shard of `command`'s one key in the store under `root`, whose folder is made when it is not there; its
/// path.
fn seed_shard(root: &Path, command: &str, text: &str) -> PathBuf {
    fs::create_dir_all(store_folder(root)).expect("the store's folder can be made");
    let path = shard_path(root, local_key(command).exact_shard());
    fs::write(&path, text).expect("a shard can be seeded");
    path
}

#[test]
fn a_torn_store_asks_for_a_rebuild_with_its_reason() {
    let root = fresh_dir("durations_torn_store");
    let torn = r#"{"v":1,"keyVersion":3,"keys":{"local::repo | cargo b"#;
    let path = seed_shard(&root, "cargo build", torn);

    let error = invalid(&root).expect("a torn store does not read");

    assert_eq!(error.path, path);
    assert_ne!(error.reason, "", "a torn store says why");
    assert_eq!(error.to_string(), format!("cannot read {} ({})", path.display(), error.reason));
    assert_eq!(
        record_run(&root, &local_key("cargo build"), ts(NOW), &passed(1.0), RunMarks::default()),
        Ok(Recorded::NeedsRebuild(RebuildReason::Invalid(error)))
    );
    assert_eq!(
        fs::read_to_string(&path).expect("the store can be read"),
        torn,
        "a torn store is left for the rebuild"
    );
}

#[test]
fn an_unknown_format_or_key_version_asks_for_a_rebuild() {
    for (name, text, reason) in [
        ("format", r#"{"v":2,"keyVersion":3,"keys":{}}"#, "format version 2 is not 1"),
        ("no_format", r#"{"keyVersion":3,"keys":{}}"#, "no format version"),
        ("key", r#"{"v":1,"keyVersion":1,"keys":{}}"#, "key version 1 is not 3"),
        ("no_key", r#"{"v":1,"keys":{}}"#, "no key version"),
    ] {
        let root = fresh_dir(&format!("durations_unknown_version_{name}"));
        seed_shard(&root, "cargo build", text);

        let error = invalid(&root).expect("a shard of another version does not read");

        assert_eq!(error.reason, reason);
        let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
        let swap = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");
        assert_eq!(swap.outcome, Swapped::Replaced);
        assert_eq!(current(&root), Some(DurationStore::new()), "the rebuild replaces it");
    }
}

#[test]
fn an_older_store_reads_as_missing_and_stays_untouched() {
    let root = fresh_dir("durations_older_store");
    let old = [root.join("durations.json"), root.join("durations-1").join("00.json")];
    let text = r#"{"v":1,"keyVersion":1,"keys":{}}"#;
    fs::create_dir_all(root.join("durations-1")).expect("an older store's folder can be made");
    for path in &old {
        fs::write(path, text).expect("an older store can be seeded");
    }
    let key = local_key("cargo build");

    assert_eq!(read_store(&root, &key), StoreRead::NeedsRebuild(RebuildReason::Missing));
    assert_eq!(
        record_run(&root, &key, ts(NOW), &passed(1.0), RunMarks::default()),
        Ok(Recorded::NeedsRebuild(RebuildReason::Missing))
    );
    assert!(!store_folder(&root).exists(), "a missing store is left for the rebuild");
    for path in &old {
        assert_eq!(fs::read_to_string(path).expect("the older store reads"), text, "{}", path.display());
    }

    write_store(&root, &DurationStore::new()).expect("an empty store can be written");
    assert_eq!(record_run(&root, &key, ts(NOW), &passed(1.0), RunMarks::default()), Ok(Recorded::Written));
    let store = current(&root).expect("the store is current after a run wrote it");
    assert_eq!(walls_of(&store, &key.exact), [1.0]);
}

#[test]
fn a_newer_key_version_is_left_alone() {
    let root = fresh_dir("durations_newer_key_version");
    let folder = root.join(format!("durations-{}", KEY_VERSION + 1));
    fs::create_dir_all(&folder).expect("a newer build's folder can be made");
    let path = folder.join("00.json");
    let newer = format!(r#"{{"v":1,"keyVersion":{},"keys":{{}}}}"#, KEY_VERSION + 1);
    fs::write(&path, &newer).expect("a newer build's store can be seeded");
    let key = local_key("cargo build");

    assert_eq!(read_store(&root, &key), StoreRead::Newer, "no history, no rebuild and nothing to say");
    assert_eq!(record_run(&root, &key, ts(NOW), &passed(1.0), RunMarks::default()), Ok(Recorded::Newer));
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0)]);
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    let swap = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!(
        swap.outcome,
        Swapped::Kept,
        "a rebuild begun before the newer store came makes none beside it"
    );
    assert!(!store_folder(&root).exists(), "no store of this build's is made");
    assert_eq!(
        fs::read_to_string(&path).expect("the store can be read"),
        newer,
        "a newer build's store is never written"
    );
}

/// A command whose one key is in the shard of `command`'s, or in another when `shared` is false.
fn command_near(command: &str, shared: bool) -> String {
    let shard = local_key(command).exact_shard();
    (0..100_000)
        .map(|number| format!("cargo near{number}"))
        .find(|near| (local_key(near).exact_shard() == shard) == shared)
        .expect("one command in 256 is in a given shard")
}

#[test]
fn a_run_prunes_the_keys_with_no_release_in_14_days_of_its_shard() {
    let root = fresh_dir("durations_key_pruned");
    let new = local_key("cargo new");
    let old = local_key(&command_near("cargo new", true));
    let elsewhere = local_key(&command_near("cargo new", false));
    let mut store = DurationStore::new();
    store.record(&old, days_before_now(15), &passed(1.0), false);
    store.record(&elsewhere, days_before_now(15), &passed(1.0), false);
    write_store(&root, &store).expect("the store can be seeded");

    assert_eq!(record_run(&root, &new, ts(NOW), &passed(2.0), RunMarks::default()), Ok(Recorded::Written));

    let kept = current(&root).expect("the store is current");
    let mut names = [elsewhere.exact.as_str(), new.exact.as_str()];
    names.sort_unstable();
    assert_eq!(kept.keys().collect::<Vec<_>>(), names, "a shard no run files in is left as it is");
}

#[test]
fn a_failure_within_14_days_keeps_a_key() {
    let root = fresh_dir("durations_failure_keeps_key");
    let new = local_key("cargo new");
    let failing = local_key(&command_near("cargo new", true));
    let mut store = DurationStore::new();
    store.record(&failing, days_before_now(15), &passed(1.0), false);
    store.record(&failing, days_before_now(1), &failed(1.0), false);
    write_store(&root, &store).expect("the store can be seeded");

    assert_eq!(record_run(&root, &new, ts(NOW), &passed(2.0), RunMarks::default()), Ok(Recorded::Written));

    let kept = current(&root).expect("the store is current");
    assert_eq!(kept.history(&failing.exact).map(|history| history.last), Some(days_before_now(1)));
}

/// A release line as the gate writes it.
pub struct Release<'a> {
    time: &'a str,
    cwd: &'a str,
    command: &'a str,
    kind: &'a str,
    host: Option<&'a str>,
    facts: RunFacts,
    cold: bool,
}

impl<'a> Release<'a> {
    /// The line of the same run on the builder `host`, or here when it is `None`.
    pub fn on(self, host: Option<&'a str>) -> Self {
        Release { host, ..self }
    }

    pub fn line(&self) -> String {
        let identity = JournalIdentity {
            pid: 4242,
            process_start: ts("2026-10-01T00:00:00Z"),
            kind: self.kind.to_owned(),
            cwd: self.cwd.to_owned(),
            command: self.command.to_owned(),
            commit: false,
        };
        let event = JournalEvent::Release {
            slots: vec![r"Local\gate-heavy-slot-0".to_owned()],
            held_seconds: 99.0,
            status: Some(i64::from(self.facts.verdict != Verdict::Passed)),
            facts: Some(self.facts),
            trace: Box::new(RunTrace::default()),
            cold: self.cold,
            path: None,
            routing: None,
        };
        let tag = self.host.map(|host| RemoteTag {
            host: host.to_owned(),
            key: "repo-1234".to_owned(),
            critical_pid: None,
        });
        journal_line(&identity, ts(self.time), &event, tag.as_ref(), None)
    }
}

pub fn local_release<'a>(time: &'a str, cwd: &'a str, command: &'a str, facts: RunFacts) -> Release<'a> {
    Release {
        time,
        cwd,
        command,
        kind: "heavy",
        host: None,
        facts,
        cold: false,
    }
}

/// The line of a local passing `cargo build` at the worktree root, released at `time` after `wall` seconds.
fn build_at(time: &str, wall: f64) -> String {
    local_release(time, ROOT, "cargo build", passed(wall)).line()
}

pub fn write_lines(path: &Path, lines: &[String]) {
    let text: String = lines.iter().flat_map(|line| [line.as_str(), "\n"]).collect();
    fs::write(path, text).expect("a journal file can be seeded");
}

pub fn append_journal(root: &Path, line: &str) {
    let mut journal = OpenOptions::new()
        .append(true)
        .create(true)
        .open(root.join("events.jsonl"))
        .expect("the journal can be opened");
    journal.write_all(format!("{line}\n").as_bytes()).expect("a line can be appended");
}

fn write_archive(root: &Path, name: &str, lines: &[String]) {
    let dir = root.join("archive");
    fs::create_dir_all(&dir).expect("the archive folder can be made");
    let mut encoder = GzEncoder::new(File::create(dir.join(name)).expect("an archive can be made"), Compression::default());
    for line in lines {
        encoder.write_all(line.as_bytes()).expect("an archive line can be written");
        encoder.write_all(b"\n").expect("an archive line feed can be written");
    }
    encoder.finish().expect("the archive can be finished");
}

/// The main-checkout check of a rebuild test whose folders have no repository beside their worktrees.
pub fn no_pair(_: &Beside<'_>) -> bool {
    false
}

/// The git lookup of the rebuild tests: the worktree root and one folder under it are in the repo; git places nothing
/// else, as for a folder that no longer exists.
pub fn lookup(cwd: &Path) -> Option<KeyPlace> {
    match cwd.to_string_lossy().replace('\\', "/").as_str() {
        ROOT => Some(in_repo("")),
        "X:/work/repo.wt/slug/crates/a" => Some(in_repo("crates/a")),
        _ => None,
    }
}

#[test]
fn rebuild_reads_the_live_journal_and_the_archive() {
    let root = fresh_dir("durations_rebuild_reads_everything");
    let shared = local_release("2026-10-02T03:00:00Z", ROOT, "cargo build", failed(50.0)).line();
    write_archive(
        &root,
        "events-20261002T040000Z.jsonl.gz",
        &[
            build_at("2026-10-02T01:00:00Z", 10.0),
            build_at("2026-10-02T02:00:00Z", 12.0),
            shared.clone(),
        ],
    );
    fs::write(root.join("archive").join("events-20261002T040000Z.jsonl.gz.77.tmp"), "not gzip").expect("a temp file can be seeded");
    write_lines(
        &root.join("events.1.jsonl"),
        &[
            r#"{"v":1,"time":"2026-10-02T02:59:00Z","event":"take","pid":4242}"#.to_owned(),
            shared,
            build_at("2026-10-02T05:00:00Z", 14.0),
        ],
    );
    let critical_remote = Release {
        time: "2026-10-03T01:00:00Z",
        cwd: ROOT,
        command: "cargo build",
        kind: "critical",
        host: Some(HOST),
        facts: passed(16.0),
        cold: false,
    };
    write_lines(
        &root.join("events.jsonl"),
        &[
            critical_remote.line(),
            local_release("2026-10-03T02:00:00Z", "X:/work/repo.wt/slug/crates/a", "cargo test", passed(18.0)).line(),
            r#"{"v":1,"time":"2026-10-03T03:00:00Z","event":"release","pid":"#.to_owned(),
        ],
    );

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    let build = rebuilt.store.history("local::repo | cargo build").expect("the local build has a history");
    assert_eq!(
        (walls_of(&rebuilt.store, "local::repo | cargo build"), build.failed),
        (vec![10.0, 12.0, 14.0], 1),
        "the wall seconds, the shared line once"
    );
    assert_eq!(build.samples[0].adjusted, Some(20.0));
    assert_eq!((build.samples[0].avg_cores, build.samples[0].peak_cores), (Some(1.5), Some(3.0)));
    assert_eq!(
        (build.samples[0].time, build.last),
        (ts("2026-10-02T01:00:00Z"), ts("2026-10-02T05:00:00Z"))
    );
    assert_eq!(walls_of(&rebuilt.store, "remote:builder@build-box:crit:repo | cargo build"), [16.0]);
    assert_eq!(walls_of(&rebuilt.store, "local::repo/crates/a | cargo test"), [18.0]);
    assert_eq!(
        rebuilt.notes,
        [format!(
            "skipped 1 release line(s) of {} that do not parse",
            root.join("events.jsonl").display()
        )]
    );
}

#[test]
fn a_rebuild_files_a_cold_release_line_apart() {
    let root = fresh_dir("durations_rebuild_cold");
    let cold = Release {
        time: "2026-10-03T02:00:00Z",
        cwd: ROOT,
        command: "cargo build",
        kind: "heavy",
        host: Some(HOST),
        facts: passed(900.0),
        cold: true,
    };
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0), cold.line()]);

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    let routed = rebuilt
        .store
        .history("remote:builder@build-box::repo | cargo build")
        .expect("the routed key has a history");
    let apart: Vec<f64> = routed.cold.iter().map(|sample| sample.wall).collect();
    assert_eq!(
        walls_of(&rebuilt.store, "local::repo | cargo build"),
        [10.0],
        "the line without `cold` files as warm"
    );
    assert_eq!(apart, [900.0], "the routed cold line files in its own key's cold list");
    assert!(routed.samples.is_empty(), "a cold line files no sample: {routed:?}");
}

#[test]
fn a_key_without_cold_runs_is_written_as_before() {
    let root = fresh_dir("durations_no_cold_runs");
    let key = local_key("cargo build");
    let mut store = DurationStore::new();
    store.record(&key, minutes_before_now(2), &passed(10.0), false);
    write_store(&root, &store).expect("the store can be written");

    let text = fs::read_to_string(shard_path(&root, key.exact_shard())).expect("the store can be read");
    assert!(!text.contains("\"cold\""), "a key with no cold runs gains no `cold` key: {text}");

    let mut mixed = DurationStore::new();
    mixed.record(&key, minutes_before_now(3), &passed(1.0), true);
    mixed.record(&key, minutes_before_now(2), &passed(2.0), true);
    mixed.record(&key, minutes_before_now(1), &passed(3.0), false);
    write_store(&root, &mixed).expect("the store can be written");

    let read = current(&root).expect("the store reads back");
    let history = read.history(&key.exact).expect("the key has a history");
    let cold: Vec<f64> = history.cold.iter().map(|sample| sample.wall).collect();
    assert_eq!(
        (cold, walls_of(&read, &key.exact)),
        (vec![1.0, 2.0], vec![3.0]),
        "the cold runs round-trip in order, apart from the samples"
    );
}

#[test]
fn a_release_s_trace_fields_neither_fail_its_parse_nor_change_what_is_filed() {
    let root = fresh_dir("durations_rebuild_ignores_the_trace");
    let identity = JournalIdentity {
        pid: 4242,
        process_start: ts("2026-10-01T00:00:00Z"),
        kind: "heavy".to_owned(),
        cwd: ROOT.to_owned(),
        command: "cargo build".to_owned(),
        commit: false,
    };
    let traced = JournalEvent::Release {
        slots: vec![r"Local\gate-heavy-slot-0".to_owned()],
        held_seconds: 99.0,
        status: Some(0),
        facts: Some(passed(10.0)),
        trace: Box::new(crate::journal_write::full_trace()),
        cold: false,
        path: None,
        routing: None,
    };
    let line = journal_line(&identity, ts("2026-10-03T01:00:00Z"), &traced, None, None);
    assert!(line.contains(r#""children":"#), "the line carries the trace: {line}");
    write_lines(&root.join("events.jsonl"), &[line, build_at("2026-10-03T02:00:00Z", 12.0)]);

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    assert_eq!(rebuilt.notes, Vec::<String>::new(), "every release line parses");
    let build = rebuilt.store.history("local::repo | cargo build").expect("the local build has a history");
    assert_eq!(walls_of(&rebuilt.store, "local::repo | cargo build"), [10.0, 12.0]);
    assert_eq!(
        (build.samples[0].adjusted, build.samples[0].avg_cores, build.samples[0].peak_cores),
        (Some(20.0), Some(1.5), Some(3.0)),
        "the traced line is filed from its run facts alone"
    );
}

#[test]
fn rebuild_keys_a_removed_worktree_by_its_path_shape() {
    let root = fresh_dir("durations_rebuild_keys_by_shape");
    write_lines(
        &root.join("events.jsonl"),
        &[
            local_release(
                "2026-10-03T01:00:00Z",
                "X:/work/gone.wt/old-slug/crates/b",
                "cargo build X:/work/gone.wt/old-slug/src/x.rs",
                passed(10.0),
            )
            .line(),
            local_release("2026-10-03T02:00:00Z", r"X:\Scratch\Gone", "cargo build", passed(11.0)).line(),
        ],
    );

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    assert_eq!(
        rebuilt.store.keys().collect::<Vec<_>>(),
        ["local::gone/crates/b | cargo build src/x.rs", "local::x:/scratch/gone | cargo build"]
    );
    assert!(rebuilt.notes.is_empty(), "{:?}", rebuilt.notes);
    assert_eq!(
        place_by_shape("X:/work/gone.wt/old-slug", no_pair),
        KeyPlace::InGit {
            repo: "gone".to_owned(),
            sub: String::new(),
            worktree_root: "X:/work/gone.wt/old-slug".to_owned(),
        }
    );
    assert_eq!(
        place_by_shape("X:/work/gone.wt", no_pair),
        KeyPlace::OutsideGit {
            cwd: "X:/work/gone.wt".to_owned()
        },
        "a worktrees folder with no slug after it is not a worktree"
    );
}

#[test]
fn a_path_is_placed_by_the_repository_beside_its_worktrees_folder() {
    let is_paired = |beside: &Beside<'_>| beside.parent == "X:/dev" && matches!(beside.component, "yaat" | "yaat-server");
    let in_git = |repo: &str, sub: &str, worktree_root: &str| KeyPlace::InGit {
        repo: repo.to_owned(),
        sub: sub.to_owned(),
        worktree_root: worktree_root.to_owned(),
    };
    let cases = [
        ("X:/dev/yaat.wt/a/yaat", in_git("yaat", "", "X:/dev/yaat.wt/a/yaat")),
        ("X:/dev/yaat.wt/a/yaat/src", in_git("yaat", "src", "X:/dev/yaat.wt/a/yaat")),
        ("X:/dev/yaat.wt/a/yaat-server", in_git("yaat-server", "", "X:/dev/yaat.wt/a/yaat-server")),
        ("X:/dev/yaat.wt/a/src", in_git("yaat", "src", "X:/dev/yaat.wt/a")),
        ("X:/dev/yaat.wt/a/", in_git("yaat", "", "X:/dev/yaat.wt/a")),
        (
            r"X:\dev\yaat.wt\a\yaat-server\crates\b",
            in_git("yaat-server", "crates/b", "X:/dev/yaat.wt/a/yaat-server"),
        ),
        ("X:/dev/yaat.WT/a/yaat/src", in_git("yaat", "src", "X:/dev/yaat.WT/a/yaat")),
        (
            "X:/dev/other/a/yaat",
            KeyPlace::OutsideGit {
                cwd: "X:/dev/other/a/yaat".to_owned(),
            },
        ),
    ];

    for (cwd, expected) in cases {
        assert_eq!(place_by_shape(cwd, is_paired), expected, "{cwd}");
    }
}

#[test]
fn rebuild_skips_archives_older_than_the_window() {
    let root = fresh_dir("durations_rebuild_skips_old_archives");
    let in_old_archive = local_release("2026-10-02T00:00:00Z", ROOT, "cargo old-archive", passed(1.0)).line();
    write_archive(&root, "events-20260910T000000Z.jsonl.gz", &[in_old_archive]);
    let in_recent_archive = local_release("2026-10-02T01:00:00Z", ROOT, "cargo recent-archive", passed(2.0)).line();
    write_archive(&root, "events-20261002T040000Z.jsonl.gz", &[in_recent_archive]);
    write_lines(
        &root.join("events.jsonl"),
        &[local_release("2026-09-18T00:00:00Z", ROOT, "cargo stale-key", passed(3.0)).line()],
    );

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    assert_eq!(
        rebuilt.store.keys().collect::<Vec<_>>(),
        ["local::repo | cargo recent-archive"],
        "an archive stamped before the window is not read, and a key with no release in it is dropped"
    );
}

#[test]
fn rebuild_survives_a_roll_between_its_reads() {
    let root = fresh_dir("durations_rebuild_survives_a_roll");
    write_archive(&root, "events-20261002T010000Z.jsonl.gz", &[build_at("2026-10-02T00:30:00Z", 5.0)]);
    write_lines(
        &root.join("events.jsonl"),
        &[build_at("2026-10-02T02:00:00Z", 10.0), build_at("2026-10-02T03:00:00Z", 12.0)],
    );

    let mut reads = RebuildReads::journal(&root, ts(NOW));
    // The journal rolls: it moves over the rolled journal, its release lines are archived, and a new journal begins.
    fs::rename(root.join("events.jsonl"), root.join("events.1.jsonl")).expect("the journal can be rolled");
    assert_eq!(archive_rolled_journal(&root, ts(NOW)), Vec::<String>::new());
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-02T04:00:00Z", 14.0)]);
    reads.rolled();
    reads.archives(ts(NOW));
    let rebuilt = reads.finish(Some(TEMP), ts(NOW), lookup, no_pair);

    assert_eq!(
        walls_of(&rebuilt.store, "local::repo | cargo build"),
        [5.0, 10.0, 12.0],
        "every line read before the roll, each once"
    );
    let swap = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");
    assert_eq!(swap.outcome, Swapped::Replaced);
    let swapped = current(&root).expect("the swapped store is current");
    assert_eq!(
        walls_of(&swapped, "local::repo | cargo build"),
        [5.0, 10.0, 12.0, 14.0],
        "the new journal's line is filed at the swap"
    );
}

#[test]
fn rebuild_swap_is_skipped_when_the_store_was_written_meanwhile() {
    let root = fresh_dir("durations_rebuild_swap");
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0)]);
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    let mut meanwhile = DurationStore::new();
    meanwhile.record(&local_key("cargo test"), ts(NOW), &passed(3.0), false);
    write_store(&root, &meanwhile).expect("another gate's store can be written");

    let kept = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!((kept.outcome, kept.notes.len()), (Swapped::Kept, 0));
    assert_eq!(current(&root), Some(meanwhile), "the store written meanwhile is kept");

    fs::remove_dir_all(store_folder(&root)).expect("the store can be removed");
    append_journal(&root, &build_at("2026-10-03T02:00:00Z", 11.0));
    let replaced = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");
    assert_eq!(replaced.outcome, Swapped::Replaced);
    let swapped = current(&root).expect("the rebuilt store is current");
    assert_eq!(
        walls_of(&swapped, "local::repo | cargo build"),
        [10.0, 11.0],
        "a missing store is made of the rebuilt one with the runs released since"
    );

    let busy = swap_rebuilt(&root, &FakeLock::Busy, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair);
    assert!(matches!(busy, Err(StoreError::Lock(_))), "a lock not taken swaps nothing: {busy:?}");
    assert_eq!(current(&root), Some(swapped), "the store is left as it was");
}

/// Rolls `root`'s journal as an append does at `at`: it moves over the rolled journal and its release lines are
/// archived.
fn roll(root: &Path, at: Timestamp) {
    fs::rename(root.join("events.jsonl"), root.join("events.1.jsonl")).expect("the journal can be rolled");
    assert_eq!(archive_rolled_journal(root, at), Vec::<String>::new());
}

#[test]
fn two_rolls_between_the_rebuild_and_its_swap_lose_nothing() {
    let root = fresh_dir("durations_two_rolls_before_the_swap");
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0)]);
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    append_journal(&root, &build_at("2026-10-03T02:00:00Z", 11.0));
    roll(&root, ts(NOW) + SignedDuration::from_mins(1));
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T03:00:00Z", 12.0)]);
    roll(&root, ts(NOW) + SignedDuration::from_mins(2));
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T04:00:00Z", 13.0)]);

    let swap = swap_rebuilt(
        &root,
        &FakeLock::Free,
        &rebuilt,
        SwapBy {
            now: ts(NOW) + SignedDuration::from_mins(3),
            owner: ME,
        },
        &no_pair,
    )
    .expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Replaced);
    let swapped = current(&root).expect("the swapped store is current");
    assert_eq!(
        walls_of(&swapped, "local::repo | cargo build"),
        [10.0, 11.0, 12.0, 13.0],
        "the line appended to the journal the rebuild read survives only in an archive, and is read from it"
    );
}

#[test]
fn a_roll_whose_new_journal_outgrows_the_old_offset_is_seen() {
    let root = fresh_dir("durations_roll_outgrows_offset");
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0)]);
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    roll(&root, ts(NOW) + SignedDuration::from_mins(1));
    let padding = format!(r#"{{"v":1,"event":"queue","pad":"{}"}}"#, "x".repeat(4000));
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T02:00:00Z", 12.0), padding]);

    let swap = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Replaced);
    let swapped = current(&root).expect("the swapped store is current");
    assert_eq!(
        walls_of(&swapped, "local::repo | cargo build"),
        [10.0, 12.0],
        "a new journal longer than the old one is still read from its start"
    );
}

#[test]
fn rebuild_store_reads_newest_first() {
    let root = fresh_dir("durations_rebuild_reads_newest_first");
    let torn = r#"{"v":1,"event":"release","pid":"#.to_owned();
    write_archive(&root, "events-20261001T000000Z.jsonl.gz", std::slice::from_ref(&torn));
    write_archive(&root, "events-20261002T000000Z.jsonl.gz", std::slice::from_ref(&torn));
    write_lines(&root.join("events.1.jsonl"), std::slice::from_ref(&torn));
    write_lines(&root.join("events.jsonl"), std::slice::from_ref(&torn));

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    let archive = root.join("archive");
    let files = [
        root.join("events.jsonl"),
        root.join("events.1.jsonl"),
        archive.join("events-20261002T000000Z.jsonl.gz"),
        archive.join("events-20261001T000000Z.jsonl.gz"),
    ];
    let expected: Vec<String> = files
        .iter()
        .map(|file| format!("skipped 1 release line(s) of {} that do not parse", file.display()))
        .collect();
    assert_eq!(
        rebuilt.notes, expected,
        "the journal, then the rolled journal, then the archives newest first"
    );
}

#[test]
fn a_swap_prunes_keys_outside_the_window() {
    let root = fresh_dir("durations_swap_prunes");
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0)]);
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    assert_eq!(rebuilt.store.keys().count(), 1);

    let swap = swap_rebuilt(
        &root,
        &FakeLock::Free,
        &rebuilt,
        SwapBy {
            now: days_before_now(-15),
            owner: ME,
        },
        &no_pair,
    )
    .expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Replaced);
    assert_eq!(
        current(&root),
        Some(DurationStore::new()),
        "a key with no release in the 14 days before the swap is dropped"
    );
}

#[test]
fn a_run_released_during_a_rebuild_from_a_main_checkout_subfolder_keys_by_its_repo() {
    let root = fresh_dir("durations_main_checkout_subfolder");
    let checkout = |path: &str, repo: &str| KeyPlace::InGit {
        repo: repo.to_owned(),
        sub: String::new(),
        worktree_root: path.to_owned(),
    };
    let main_checkout = |cwd: &Path| match cwd.to_string_lossy().as_ref() {
        "X:/work/repo" => Some(checkout("X:/work/repo", "repo")),
        "X:/work/repo/vendor/lib" => Some(checkout("X:/work/repo/vendor/lib", "lib")),
        _ => None,
    };
    write_lines(
        &root.join("events.jsonl"),
        &[
            local_release("2026-10-03T01:00:00Z", "X:/work/repo", "cargo build", passed(10.0)).line(),
            local_release("2026-10-03T01:30:00Z", "X:/work/repo/vendor/lib", "cargo build", passed(20.0)).line(),
        ],
    );
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), main_checkout, no_pair);
    append_journal(
        &root,
        &local_release("2026-10-03T02:00:00Z", r"x:\Work\Repo\crates\new", "cargo build", passed(11.0)).line(),
    );
    append_journal(
        &root,
        &local_release("2026-10-03T03:00:00Z", "X:/work/repo/vendor/lib/src", "cargo build", passed(21.0)).line(),
    );
    append_journal(
        &root,
        &local_release("2026-10-03T04:00:00Z", "X:/work/repository", "cargo build", passed(31.0)).line(),
    );

    swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    let swapped = current(&root).expect("the swapped store is current");
    assert_eq!(walls_of(&swapped, "local::repo/crates/new | cargo build"), [11.0]);
    assert_eq!(
        walls_of(&swapped, "local::lib/src | cargo build"),
        [21.0],
        "the longest worktree root the folder is under places it"
    );
    assert_eq!(
        walls_of(&swapped, "local::x:/work/repository | cargo build"),
        [31.0],
        "a root matches only at a folder boundary"
    );
}

#[test]
fn a_store_that_cannot_be_opened_is_no_history_without_a_rebuild() {
    let root = fresh_dir("durations_store_cannot_be_opened");
    let path = shard_path(&root, local_key("cargo build").exact_shard());
    fs::create_dir_all(&path).expect("a folder can stand where the shard goes");

    let read = read_store(&root, &local_key("cargo build"));

    let error = match read {
        StoreRead::Unavailable(error) => Some(error),
        _ => None,
    }
    .expect("a store that cannot be opened is unavailable");
    assert_eq!(error.path, path);
    assert_ne!(error.reason, "", "it says why");
    assert_eq!(
        record_run(&root, &local_key("cargo build"), ts(NOW), &passed(1.0), RunMarks::default()),
        Ok(Recorded::Unavailable(error)),
        "the run is not recorded and no rebuild is asked for"
    );
    assert!(path.is_dir(), "nothing was written over it");
}

#[test]
fn a_release_written_during_a_rebuild_is_in_the_swapped_store() {
    let root = fresh_dir("durations_release_during_rebuild");
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0)]);
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    append_journal(
        &root,
        &local_release("2026-10-03T02:00:00Z", "X:/work/repo.wt/slug/crates/new", "cargo build", passed(11.0)).line(),
    );

    let swap = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Replaced);
    let swapped = current(&root).expect("the swapped store is current");
    assert_eq!(walls_of(&swapped, "local::repo | cargo build"), [10.0]);
    assert_eq!(
        walls_of(&swapped, "local::repo/crates/new | cargo build"),
        [11.0],
        "a folder the rebuild did not place is placed by its path's shape"
    );
}

#[test]
fn a_run_released_in_a_paired_worktree_is_not_filed_under_its_slug_s_root() {
    let root = fresh_dir("durations_pair_under_a_slug_root");
    write_lines(&root.join("events.jsonl"), &[build_at("2026-10-03T01:00:00Z", 10.0)]);
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    append_journal(
        &root,
        &local_release("2026-10-03T02:00:00Z", "X:/work/repo.wt/slug/other/src", "cargo build", passed(11.0)).line(),
    );
    let other = |beside: &Beside<'_>| beside.component == "other";

    swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &other).expect("the swap runs");

    let swapped = current(&root).expect("the swapped store is current");
    assert_eq!(walls_of(&swapped, "local::other/src | cargo build"), [11.0]);
}

fn marker(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(rebuilding_path(root)).expect("the marker can be read")).expect("the marker is JSON")
}

/// The gate that rebuilds in most tests.
pub const ME: RebuildOwner = RebuildOwner { pid: 1, start_ms: 10 };

fn gate(pid: u32, start_ms: u64) -> RebuildOwner {
    RebuildOwner { pid, start_ms }
}

#[test]
fn a_second_rebuild_waits_on_a_live_marker() {
    let root = fresh_dir("durations_second_rebuild_waits");
    let first = gate(100, 1_000);
    assert!(begin_rebuild(&root, &FakeLock::Free, first, |_, _| true).expect("the first gate marks the rebuild"));
    let mut asked = None;

    let second = begin_rebuild(&root, &FakeLock::Free, gate(200, 2_000), |pid, start| {
        asked = Some((pid, start));
        true
    })
    .expect("the second gate reads the marker");

    assert!(!second, "a live marker means another gate rebuilds");
    assert_eq!(asked, Some((100, 1_000)));
    assert_eq!(marker(&root), json!({"pid": 100, "start": 1000}));
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: first }, &no_pair).expect("the swap runs");
    assert!(!rebuilding_path(&root).exists(), "the swap removes its own marker");
    assert!(begin_rebuild(&root, &FakeLock::Free, gate(200, 2_000), |_, _| true).expect("a rebuild may begin again"));
}

#[test]
fn a_dead_rebuilders_marker_is_taken_over() {
    let root = fresh_dir("durations_dead_rebuilder");
    fs::write(rebuilding_path(&root), r#"{"pid":100,"start":1000}"#).expect("a dead gate's marker can be seeded");

    assert!(begin_rebuild(&root, &FakeLock::Free, gate(200, 2_000), |_, _| false).expect("the marker is taken over"));
    assert_eq!(marker(&root), json!({"pid": 200, "start": 2000}));

    fs::write(rebuilding_path(&root), "{torn").expect("a torn marker can be seeded");
    assert!(
        begin_rebuild(&root, &FakeLock::Free, gate(300, 3_000), |_, _| true).expect("the marker is taken over"),
        "a marker that does not read is taken over"
    );
    assert_eq!(marker(&root), json!({"pid": 300, "start": 3000}));
}

#[test]
#[cfg(windows)]
fn an_unreadable_marker_held_open_is_not_taken_over() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = fresh_dir("durations_unreadable_marker_held_open");
    let path = rebuilding_path(&root);
    fs::write(&path, r#"{"pid":100,"start":1000}"#).expect("a marker can be seeded");
    // Opened sharing nothing, the marker can be neither read nor removed by another handle.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("the marker can be held open");

    let claimed = begin_rebuild(&root, &FakeLock::Free, gate(200, 2_000), |_, _| false);
    drop(held);

    assert_eq!(claimed, Ok(false), "a marker another process holds open means this gate does not rebuild");
    assert_eq!(marker(&root), json!({"pid": 100, "start": 1000}), "the marker is left as it was");
}

/// A journal lock with one holder at a time: a take while it is held is refused at once.
#[derive(Default)]
struct OneHolder(Cell<bool>);

struct OneHolderGuard<'a>(&'a OneHolder);

impl Drop for OneHolderGuard<'_> {
    fn drop(&mut self) {
        self.0.0.set(false);
    }
}

impl JournalLock for OneHolder {
    type Guard<'a> = OneHolderGuard<'a>;

    fn name(&self) -> &str {
        LOCK_NAME
    }

    fn acquire(&self, _timeout: Duration) -> Result<Held<OneHolderGuard<'_>>, LockError> {
        if self.0.replace(true) {
            return Err(LockError(format!("{LOCK_NAME} is held")));
        }
        Ok(Held {
            guard: OneHolderGuard(self),
            abandoned: false,
        })
    }
}

#[test]
fn two_gates_taking_over_one_dead_marker_rebuild_once() {
    let root = fresh_dir("durations_two_gates_take_over");
    fs::write(rebuilding_path(&root), r#"{"pid":1,"start":1}"#).expect("a dead gate's marker can be seeded");
    let lock = OneHolder::default();
    let mut second = None;

    // The second gate tries its takeover while the first is judging the dead marker.
    let first = begin_rebuild(&root, &lock, gate(100, 1_000), |pid, start| {
        second = Some(begin_rebuild(&root, &lock, gate(200, 2_000), |_, _| false));
        (pid, start) != (1, 1)
    })
    .expect("the first gate takes the marker over");

    assert!(first);
    assert!(!matches!(second, Some(Ok(true))), "only one gate rebuilds: {second:?}");
    assert_eq!(marker(&root), json!({"pid": 100, "start": 1000}));
}

#[test]
fn a_marker_is_never_read_empty_by_a_second_gate() {
    const ROUNDS: usize = 200;
    let base = fresh_dir("durations_marker_never_empty");
    let round = AtomicUsize::new(0);
    let reads = thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut whole = 0;
            let mut partial = Vec::new();
            loop {
                let at = round.load(Ordering::SeqCst);
                if at >= ROUNDS {
                    return (whole, partial);
                }
                if let Ok(bytes) = fs::read(rebuilding_path(&base.join(at.to_string()))) {
                    if serde_json::from_slice::<Value>(&bytes).is_ok() {
                        whole += 1;
                    } else {
                        partial.push(String::from_utf8_lossy(&bytes).into_owned());
                    }
                }
                thread::yield_now();
            }
        });
        for at in 0..ROUNDS {
            let root = base.join(at.to_string());
            fs::create_dir_all(&root).expect("a state root can be made");
            assert!(begin_rebuild(&root, &FakeLock::Free, ME, |_, _| true).expect("the marker can be made"));
            round.store(at + 1, Ordering::SeqCst);
        }
        reader.join().expect("the reader ends")
    });

    assert_eq!(
        reads.1,
        Vec::<String>::new(),
        "every read of the marker holds its whole content ({} whole reads)",
        reads.0
    );
}

#[test]
fn a_swap_that_cannot_take_the_lock_removes_its_marker() {
    let root = fresh_dir("durations_swap_busy_removes_marker");
    assert!(begin_rebuild(&root, &FakeLock::Free, ME, |_, _| true).expect("the marker can be made"));
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    let swap = swap_rebuilt(&root, &FakeLock::Busy, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair);

    assert!(matches!(swap, Err(StoreError::Lock(_))), "{swap:?}");
    assert!(!rebuilding_path(&root).exists(), "the gate lets the rebuild go to another");
}

#[test]
fn a_swap_leaves_a_marker_another_gate_took_over() {
    let root = fresh_dir("durations_swap_leaves_other_marker");
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    assert!(begin_rebuild(&root, &FakeLock::Free, gate(2, 20), |_, _| false).expect("another gate marks the rebuild"));

    let swap = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Replaced);
    assert_eq!(marker(&root), json!({"pid": 2, "start": 20}), "another gate's marker is left");
}

/// A journal lock that records each take and release with the journal's line count at that moment.
struct OrderLock {
    journal: PathBuf,
    events: RefCell<Vec<String>>,
}

impl OrderLock {
    fn record(&self, what: &str) {
        let lines = fs::read_to_string(&self.journal).map_or(0, |text| text.lines().count());
        self.events.borrow_mut().push(format!("{what} with {lines} line(s)"));
    }
}

struct OrderGuard<'a>(&'a OrderLock);

impl Drop for OrderGuard<'_> {
    fn drop(&mut self) {
        self.0.record("release");
    }
}

impl JournalLock for OrderLock {
    type Guard<'a> = OrderGuard<'a>;

    fn name(&self) -> &str {
        LOCK_NAME
    }

    fn acquire(&self, _timeout: Duration) -> Result<Held<OrderGuard<'_>>, LockError> {
        self.record("acquire");
        Ok(Held {
            guard: OrderGuard(self),
            abandoned: false,
        })
    }
}

#[test]
fn append_line_then_runs_inside_the_journal_hold() {
    let root = fresh_dir("append_line_then_runs_inside_the_journal_hold");
    let line = r#"{"v":1,"event":"release","pid":1}"#;
    let lock = OrderLock {
        journal: root.join("events.jsonl"),
        events: RefCell::new(Vec::new()),
    };

    let (appended, after) = append_line_then(&root, &lock, fixed(line), ts(NOW), || {
        lock.record("after");
        7
    });

    assert!(appended.written && appended.notes.is_empty(), "{appended:?}");
    assert_eq!(after, Some(7));
    assert_eq!(
        lock.events.into_inner(),
        ["acquire with 0 line(s)", "after with 1 line(s)", "release with 1 line(s)"],
        "the step runs after the line is written and before the lock is let go"
    );

    let (appended, after) = append_line_then(&root, &FakeLock::Busy, fixed(line), ts(NOW), || 7);
    assert!(!appended.written);
    assert_eq!(after, None, "a line not written runs no step");
}
