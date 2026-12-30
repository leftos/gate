//! The store's shard files: the shard each duration key falls in, the read of one command's histories under every place, the
//! two shards a run rewrites, a whole store swapped in and the repair of a shard that cannot be used.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use gate_state::{
    DurationKey, DurationStore, Held, JournalLock, KeyInputs, KeyPlace, LockError, RebuildReason, Recorded, RunFacts, RunMarks, StoreError,
    StoreRead, SwapBy, Swapped, Verdict, is_counted, missed_trial, read_all_shards, read_store, rebuild_store, record_missed_trial, record_run,
    root_hash, shard_path, store_folder, swap_rebuilt, write_store,
};
use serde_json::{Value, json};

use crate::durations::{ME, NOW, ROOT, TEMP, append_journal, failed, local_release, lookup, no_pair, passed, write_lines};
use crate::journal_write::{FakeLock, LOCK_NAME, fresh_dir};
use crate::support::ts;

/// The alias of a build box.
const HOST: &str = "win-1";
/// The alias of another build box.
const OTHER: &str = "win-2";

/// The key of `command` on `remote_host`, or here when it is `None`, at the root of a worktree of `repo`.
fn key_on(remote_host: Option<&str>, command: &str) -> DurationKey {
    gate_state::duration_key(&KeyInputs {
        folder: &KeyPlace::InGit {
            repo: "repo".to_owned(),
            sub: String::new(),
            worktree_root: "X:/work/repo.wt/slug".to_owned(),
        },
        remote_host,
        critical: false,
        temp_root: None,
        command,
    })
}

/// A command of over 300 characters with a filter value, so its keys are cut and its exact and family keys differ.
fn long_command() -> String {
    format!("cargo nextest run -E mine {}", "a".repeat(300))
}

#[test]
fn a_long_command_has_the_same_shards_here_and_on_every_builder() {
    let command = long_command();
    let here = key_on(None, &command);

    for alias in [HOST, "me@a-builder-with-a-much-longer-alias"] {
        let there = key_on(Some(alias), &command);
        assert_ne!(there.exact, here.exact, "the keys name their places");
        assert_eq!(there.exact_shard(), here.exact_shard(), "exact on {alias}");
        assert_eq!(there.family_shard(), here.family_shard(), "family on {alias}");
    }
}

#[test]
fn two_commands_can_have_different_shards() {
    let differ = (0..100)
        .map(|number| key_on(None, &format!("echo {number}")).exact_shard())
        .any(|shard| shard != key_on(None, "echo 0").exact_shard());

    assert!(differ, "100 commands are not all in one shard");
}

#[test]
fn a_shard_shows_as_the_first_two_hex_digits_of_the_hash_of_the_key_without_its_place() {
    let key = key_on(Some(HOST), "cargo nextest run -E mine");
    assert_eq!(key.exact_shard().to_string(), root_hash(":repo | cargo nextest run -E mine")[..2]);
    assert_eq!(key.family_shard().to_string(), root_hash(":repo | cargo nextest run <filter>")[..2]);

    let low = (0..10_000)
        .map(|number| format!("echo {number}"))
        .find(|command| root_hash(&format!(":repo | {command}")).starts_with('0'))
        .expect("one command in sixteen has a hash that starts with 0");
    let shown = key_on(None, &low).exact_shard().to_string();
    assert_eq!(
        (shown.len(), shown.starts_with('0')),
        (2, true),
        "a low shard keeps its first digit: {shown}"
    );
}

/// The key of `command` here for a critical gate.
fn critical_key(command: &str) -> DurationKey {
    gate_state::duration_key(&KeyInputs {
        folder: &KeyPlace::InGit {
            repo: "repo".to_owned(),
            sub: String::new(),
            worktree_root: "X:/work/repo.wt/slug".to_owned(),
        },
        remote_host: None,
        critical: true,
        temp_root: None,
        command,
    })
}

/// Writes into `root` a store holding one passing run of each of `keys`.
fn write_runs(root: &Path, keys: &[&DurationKey]) {
    let facts = RunFacts {
        wall_seconds: 1.0,
        adjusted_seconds: None,
        avg_cores: None,
        peak_cores: None,
        free_cores: None,
        verdict: Verdict::Passed,
    };
    let mut store = DurationStore::new();
    for key in keys {
        store.record(key, ts("2026-10-03T12:00:00Z"), &facts, false);
    }
    write_store(root, &store).expect("the store can be written");
}

/// The keys of `read`, in order; `None` when it is not a current store.
fn keys_of(read: &StoreRead) -> Option<Vec<&str>> {
    match read {
        StoreRead::Current(store) => Some(store.keys().collect()),
        _ => None,
    }
}

/// The exact and family keys of `keys`, each once, in order.
fn names<'a>(keys: &[&'a DurationKey]) -> Vec<&'a str> {
    let mut names: Vec<&str> = keys.iter().flat_map(|key| [key.exact.as_str(), key.family.as_str()]).collect();
    names.sort_unstable();
    names.dedup();
    names
}

#[test]
fn a_store_read_by_key_holds_the_command_of_that_key_under_every_place() {
    let short = "cargo nextest run -E mine";
    let long = long_command();
    let wanted = [short, long.as_str()].map(|command| [None, Some(HOST), Some("me@box")].map(|host| key_on(host, command)));
    let others = [
        key_on(None, "cargo nextest run -E other"),
        key_on(Some(HOST), "cargo build"),
        critical_key(short),
        // Alike to the end of a cut key's first 200 characters, so only their hashes tell the two apart.
        key_on(None, &format!("{long}b")),
    ];
    let all: Vec<&DurationKey> = wanted.iter().flatten().chain(&others).collect();
    let root = fresh_dir("duration_shards_read_by_key");
    write_runs(&root, &all);

    for places in &wanted {
        for key in places {
            let read = read_store(&root, key);
            let held = keys_of(&read).expect("the store is current");
            let missing: Vec<&str> = names(&places.each_ref()).into_iter().filter(|name| !held.contains(name)).collect();
            assert_eq!(missing, Vec::<&str>::new(), "read by {}", key.exact);
        }
    }
    assert_eq!(keys_of(&read_all_shards(&root)), Some(names(&all)), "the whole store holds every key");
}

#[test]
fn a_store_read_by_an_unknown_key_is_current_without_it() {
    let root = fresh_dir("duration_shards_unknown_key");
    write_runs(&root, &[&key_on(None, "cargo build")]);
    let unknown = key_on(None, "cargo test");

    let read = read_store(&root, &unknown);

    assert!(keys_of(&read).is_some_and(|held| !held.contains(&unknown.exact.as_str())), "{read:?}");
}

/// The key here of a command with a filter value, whose exact and family keys are in one shard when `shared`, else in two.
fn filtered_key(shared: bool) -> (String, DurationKey) {
    (0..100_000)
        .map(|number| format!("cargo nextest run -E mine{number}"))
        .map(|command| (command.clone(), key_on(None, &command)))
        .find(|(_, key)| (key.exact_shard() == key.family_shard()) == shared)
        .expect("one filter value in 256 puts the two keys in one shard")
}

/// The text of each file of the store under `root`, by name.
fn files(root: &Path) -> BTreeMap<String, String> {
    entries(&store_folder(root))
        .into_iter()
        .map(|name| {
            let text = fs::read_to_string(store_folder(root).join(&name)).expect("a shard reads");
            (name, text)
        })
        .collect()
}

/// The names of the entries of `folder`, in order.
fn entries(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("the folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names
}

/// The wall seconds of the samples under the exact and the family key of `key`, each read from its own shard's file.
fn walls(root: &Path, key: &DurationKey) -> [Vec<f64>; 2] {
    [(key.exact_shard(), &key.exact), (key.family_shard(), &key.family)].map(|(shard, name)| {
        let text = fs::read_to_string(shard_path(root, shard)).expect("the shard reads");
        let file: Value = serde_json::from_str(&text).expect("the shard is JSON");
        let samples = file["keys"][name]["samples"].as_array().expect("the key has a history");
        samples.iter().map(|sample| sample["wall"].as_f64().expect("a wall time")).collect()
    })
}

#[test]
fn a_run_with_no_store_makes_none() {
    let root = fresh_dir("duration_shards_no_store");

    let recorded = record_run(&root, &filtered_key(false).1, ts(NOW), &passed(1.0), RunMarks::default());

    assert_eq!(recorded, Ok(Recorded::NeedsRebuild(RebuildReason::Missing)));
    assert_eq!(entries(&root), Vec::<String>::new(), "only a finished rebuild makes the store's folder");
}

#[test]
fn a_run_rewrites_only_the_shards_of_its_two_keys() {
    let root = fresh_dir("duration_shards_two_rewritten");
    let key = filtered_key(false).1;
    let others: Vec<DurationKey> = (0..40).map(|number| key_on(None, &format!("echo {number}"))).collect();
    write_runs(&root, &others.iter().chain([&key]).collect::<Vec<_>>());
    let two = [key.exact_shard(), key.family_shard()].map(|shard| shard_path(&root, shard));
    // Pretty, so a rewrite of any other shard changes its bytes.
    for name in entries(&store_folder(&root)) {
        let path = store_folder(&root).join(name);
        if !two.contains(&path) {
            let text = fs::read_to_string(&path).expect("a shard reads");
            let shard: Value = serde_json::from_str(&text).expect("a shard is JSON");
            let pretty = serde_json::to_string_pretty(&shard).expect("a shard prints");
            fs::write(&path, pretty).expect("a shard can be written");
        }
    }
    let before = files(&root);

    assert_eq!(record_run(&root, &key, ts(NOW), &passed(2.0), RunMarks::default()), Ok(Recorded::Written));

    let after = files(&root);
    let changed: Vec<&String> = after
        .iter()
        .filter(|(name, text)| before.get(*name) != Some(text))
        .map(|(name, _)| name)
        .collect();
    let mut expected = [key.exact_shard(), key.family_shard()].map(|shard| format!("{shard}.json"));
    expected.sort_unstable();
    assert_eq!(changed, expected.iter().collect::<Vec<_>>());
    assert_eq!(after.len(), before.len(), "no file comes or goes");
}

#[test]
fn a_failed_run_counts_under_a_key_that_is_there_and_makes_none() {
    let root = fresh_dir("duration_shards_failed_run");
    let known = filtered_key(false).1;
    // In a shard that is there, so a new key would show in its file.
    let unknown = (0..100_000)
        .map(|number| key_on(None, &format!("echo {number}")))
        .find(|key| key.exact_shard() == known.exact_shard())
        .expect("one command in 256 is in a given shard");
    write_runs(&root, &[&known]);
    let before = files(&root);

    assert_eq!(
        record_run(&root, &unknown, ts(NOW), &failed(1.0), RunMarks::default()),
        Ok(Recorded::Written)
    );
    assert_eq!(files(&root), before, "a failure of an unknown key changes nothing");

    assert_eq!(
        record_run(&root, &known, ts(NOW), &failed(1.0), RunMarks::default()),
        Ok(Recorded::Written)
    );
    let read = read_store(&root, &known);
    let failures = [&known.exact, &known.family].map(|name| match &read {
        StoreRead::Current(store) => store.history(name).map(|history| history.failed),
        _ => None,
    });
    assert_eq!(failures, [Some(1), Some(1)], "{read:?}");
}

#[test]
fn a_rebuild_files_failed_runs_as_live_filing_does() {
    let live = fresh_dir("duration_shards_failures_live");
    let rebuilt_root = fresh_dir("duration_shards_failures_rebuilt");
    write_store(&live, &DurationStore::new()).expect("an empty store can be written");
    let runs = [
        ("2026-10-03T01:00:00Z", "cargo nextest run -E one", failed(1.0)),
        ("2026-10-03T02:00:00Z", "cargo nextest run -E two", passed(2.0)),
        ("2026-10-03T03:00:00Z", "cargo nextest run -E one", failed(3.0)),
        ("2026-10-03T04:00:00Z", "cargo nextest run -E two", failed(4.0)),
    ];
    let mut lines = Vec::new();
    for (time, command, facts) in runs {
        lines.push(local_release(time, ROOT, command, facts).line());
        record_run(&live, &key_on(None, command), ts(time), &facts, RunMarks::default()).expect("the run is filed");
    }
    write_lines(&rebuilt_root.join("events.jsonl"), &lines);

    let rebuilt = rebuild_store(&rebuilt_root, Some(TEMP), ts(NOW), lookup, no_pair);

    let two = key_on(None, "cargo nextest run -E two");
    assert_eq!(
        rebuilt.store.keys().collect::<Vec<_>>(),
        names(&[&two]),
        "a key of failures alone is not made"
    );
    assert_eq!(
        rebuilt.store.history(&two.family).map(|history| history.failed),
        Some(2),
        "the family key counts the failures that came once it was there"
    );
    assert_eq!(read_all_shards(&live), StoreRead::Current(rebuilt.store));
}

/// What the store under `root` counts under each of `key`'s two keys: its samples, its cold runs and its failures.
fn counted(root: &Path, key: &DurationKey) -> [Option<(usize, usize, u64)>; 2] {
    let read = read_store(root, key);
    assert!(matches!(read, StoreRead::Current(_)), "the store reads: {read:?}");
    [&key.exact, &key.family].map(|name| {
        let history = match &read {
            StoreRead::Current(store) => store.history(name),
            _ => None,
        };
        history.map(|history| (history.samples.len(), history.cold.len(), history.failed))
    })
}

#[test]
fn a_failed_trial_makes_the_keys_and_counts() {
    let root = fresh_dir("duration_shards_failed_trial");
    let key = filtered_key(false).1;
    write_store(&root, &DurationStore::new()).expect("an empty store can be written");
    let fail = |trial: bool| record_run(&root, &key, ts(NOW), &failed(1.0), RunMarks { cold: false, trial });

    assert_eq!(fail(false), Ok(Recorded::Written));
    assert_eq!(counted(&root, &key), [None, None], "a failed run that is no trial makes nothing");

    assert_eq!(fail(true), Ok(Recorded::Written));
    assert_eq!(counted(&root, &key), [Some((0, 0, 1)); 2], "the trial makes both keys");

    assert_eq!(fail(false), Ok(Recorded::Written));
    assert_eq!(counted(&root, &key), [Some((0, 0, 2)); 2], "a later failure counts under them");
}

/// Files in `root`, as a live gate does, the release at `time` of a run of `command`: where it `ran` (here for `None`),
/// the builder its decision sent it to as a trial, and its facts, `None` for one that reached no verdict.
fn file_live(root: &Path, command: &str, time: &str, (ran, trial, facts): (Option<&str>, Option<&str>, Option<RunFacts>)) {
    if let Some(facts) = &facts {
        let marks = RunMarks {
            cold: false,
            trial: trial.is_some() && ran == trial,
        };
        record_run(root, &key_on(ran, command), ts(time), facts, marks).expect("the run is filed");
    }
    if let Some(missed) = missed_trial(trial, ran, facts.as_ref().is_some_and(is_counted)) {
        record_missed_trial(root, &key_on(Some(missed), command), ts(time)).expect("the missed trial is filed");
    }
}

#[test]
fn a_missed_trial_counts_a_failure_as_live_filing_does() {
    const COMMAND: &str = "cargo nextest run -E one";
    const TIME: &str = "2026-10-03T01:00:00Z";
    let marked = json!([{ "builder": HOST, "trial": true }, { "builder": OTHER }]);
    let unmarked = json!([{ "builder": HOST }, { "builder": OTHER }]);
    let lost = RunFacts {
        verdict: Verdict::TransferFailed,
        ..passed(1.0)
    };
    let (sample, failure) = (Some((1, 0, 0)), Some((0, 0, 1)));
    // A case's name, where the run was released, whether `HOST` was its trial, its facts, and what each key of the place it
    // ran on and of `HOST` then counts.
    let cases = [
        ("passed on the trial builder", Some(HOST), true, Some(passed(1.0)), sample, sample),
        ("failed on it", Some(HOST), true, Some(failed(1.0)), failure, failure),
        ("a failed transfer from it", Some(HOST), true, Some(lost), failure, failure),
        ("no verdict on it", Some(HOST), true, None, failure, failure),
        ("passed on another builder", Some(OTHER), true, Some(passed(1.0)), sample, failure),
        ("passed here", None, true, Some(passed(1.0)), sample, failure),
        ("no trial, passed on another builder", Some(OTHER), false, Some(passed(1.0)), sample, None),
    ];
    for (index, (name, ran, is_trial, facts, own, on_trial)) in cases.into_iter().enumerate() {
        let live = fresh_dir(&format!("duration_shards_missed_live_{index}"));
        let rebuilt_root = fresh_dir(&format!("duration_shards_missed_rebuilt_{index}"));
        write_store(&live, &DurationStore::new()).expect("an empty store can be written");
        let line = local_release(TIME, ROOT, COMMAND, facts.unwrap_or(passed(1.0))).on(ran).line();
        let mut line: Value = serde_json::from_str(&line).expect("a line is JSON");
        line["balanced"] = if is_trial { marked.clone() } else { unmarked.clone() };
        if facts.is_none() {
            line["verdict"] = Value::Null;
            line["wallSeconds"] = Value::Null;
        }
        write_lines(&rebuilt_root.join("events.jsonl"), &[line.to_string()]);
        file_live(&live, COMMAND, TIME, (ran, is_trial.then_some(HOST), facts));

        let rebuilt = rebuild_store(&rebuilt_root, Some(TEMP), ts(NOW), lookup, no_pair);

        assert_eq!(counted(&live, &key_on(ran, COMMAND)), [own; 2], "{name}: where it ran");
        assert_eq!(counted(&live, &key_on(Some(HOST), COMMAND)), [on_trial; 2], "{name}: the trial builder");
        assert_eq!(read_all_shards(&live), StoreRead::Current(rebuilt.store), "{name}");
    }

    let root = fresh_dir("duration_shards_missed_twice");
    let key = filtered_key(false).1;
    let others: Vec<DurationKey> = (0..20).map(|number| key_on(None, &format!("echo {number}"))).collect();
    write_runs(&root, &others.iter().collect::<Vec<_>>());
    let elsewhere = || {
        let own = [key.exact_shard(), key.family_shard()].map(|shard| format!("{shard}.json"));
        let mut files = files(&root);
        files.retain(|name, _| !own.contains(name));
        files
    };
    let before = elsewhere();
    for count in 1..=2 {
        assert_eq!(record_missed_trial(&root, &key, ts(NOW)), Ok(Recorded::Written));
        assert_eq!(counted(&root, &key), [Some((0, 0, count)); 2], "each missed trial counts once");
    }
    assert!(!before.is_empty() && elsewhere() == before, "no other shard changes");
}

#[test]
fn a_rebuild_drops_a_key_idle_between_two_runs_as_live_filing_does() {
    const COMMAND: &str = "cargo nextest run -E one";
    let balanced = r#"[{"builder":"win-1","free":6,"cold":false,"trial":true},{"builder":"win-2","free":6,"cold":false}]"#;
    // A case's name, the second run of the key, and the samples, cold runs and failures each key then counts.
    let cases = [
        ("a failure, then a failure after the window", failed(1.0), Some((0, 0, 1))),
        ("a failure, then a pass after the window", passed(1.0), Some((1, 0, 0))),
    ];
    for (index, (name, second, expected)) in cases.into_iter().enumerate() {
        let live = fresh_dir(&format!("duration_shards_idle_live_{index}"));
        let rebuilt_root = fresh_dir(&format!("duration_shards_idle_rebuilt_{index}"));
        write_store(&live, &DurationStore::new()).expect("an empty store can be written");
        let mut lines = Vec::new();
        for (time, facts) in [("2026-09-01T01:00:00Z", failed(1.0)), ("2026-09-25T01:00:00Z", second)] {
            let line = local_release(time, ROOT, COMMAND, facts).on(Some(HOST)).line();
            let open = line.strip_suffix('}').expect("a line is an object");
            lines.push(format!("{open},\"balanced\":{balanced}}}"));
            file_live(&live, COMMAND, time, (Some(HOST), Some(HOST), Some(facts)));
        }
        write_lines(&rebuilt_root.join("events.jsonl"), &lines);

        let rebuilt = rebuild_store(&rebuilt_root, Some(TEMP), ts(NOW), lookup, no_pair);

        assert_eq!(counted(&live, &key_on(Some(HOST), COMMAND)), [expected; 2], "{name}: filed live");
        assert_eq!(read_all_shards(&live), StoreRead::Current(rebuilt.store), "{name}");
    }
}

#[test]
fn a_rebuild_files_a_failed_trial_as_live_filing_does() {
    const COMMAND: &str = "cargo nextest run -E one";
    let ours = r#"[{"builder":"win-1","free":6,"cold":false,"trial":true},{"builder":"win-2","free":6,"cold":false}]"#;
    let theirs = r#"[{"builder":"win-2","free":6,"cold":false,"trial":true},{"builder":"win-1","free":6,"cold":false}]"#;
    let both = [passed(1.0), failed(1.0)];
    let failure = [failed(1.0)];
    // A case's name, the builder it ran on, its release lines' `balanced`, the builder that marks a trial, its runs, and the
    // samples, cold runs and failures each key of the builder it ran on then counts.
    let cases = [
        ("the host's entry", Some(HOST), ours, Some(HOST), &failure[..], Some((0, 0, 1))),
        ("another builder's entry", Some(HOST), theirs, Some(OTHER), &failure, None),
        ("a run here", None, ours, Some(HOST), &failure, None),
        ("a text", Some(HOST), r#""win-1""#, None, &both, Some((1, 0, 1))),
        (
            "an object",
            Some(HOST),
            r#"{"builder":"win-1","trial":true}"#,
            None,
            &both,
            Some((1, 0, 1)),
        ),
        (
            "entries of other shapes",
            Some(HOST),
            r#"[7,{"builder":7,"trial":true},{"builder":"win-1","trial":"x"}]"#,
            None,
            &both,
            Some((1, 0, 1)),
        ),
    ];
    for (index, (name, host, balanced, trial, runs, expected)) in cases.into_iter().enumerate() {
        let live = fresh_dir(&format!("duration_shards_trial_live_{index}"));
        let rebuilt_root = fresh_dir(&format!("duration_shards_trial_rebuilt_{index}"));
        write_store(&live, &DurationStore::new()).expect("an empty store can be written");
        let key = key_on(host, COMMAND);
        let mut lines = Vec::new();
        for (time, facts) in ["2026-10-03T01:00:00Z", "2026-10-03T02:00:00Z"].into_iter().zip(runs) {
            let line = local_release(time, ROOT, COMMAND, *facts).on(host).line();
            let open = line.strip_suffix('}').expect("a line is an object");
            lines.push(format!("{open},\"balanced\":{balanced}}}"));
            file_live(&live, COMMAND, time, (host, trial, Some(*facts)));
        }
        write_lines(&rebuilt_root.join("events.jsonl"), &lines);

        let rebuilt = rebuild_store(&rebuilt_root, Some(TEMP), ts(NOW), lookup, no_pair);

        assert!(rebuilt.notes.is_empty(), "{name}: no line is dropped: {:?}", rebuilt.notes);
        assert_eq!(counted(&live, &key), [expected; 2], "{name}");
        if let Some(missed) = trial.filter(|trial| host != Some(*trial)) {
            assert_eq!(
                counted(&live, &key_on(Some(missed), COMMAND)),
                [Some((0, 0, 1)); 2],
                "{name}: the missed trial counts"
            );
        }
        assert_eq!(read_all_shards(&live), StoreRead::Current(rebuilt.store), "{name}");
    }
}

#[test]
fn two_keys_in_one_shard_are_both_filed() {
    let root = fresh_dir("duration_shards_shared");
    let key = filtered_key(true).1;
    write_store(&root, &DurationStore::new()).expect("an empty store can be written");

    for wall in [1.0, 2.0] {
        assert_eq!(
            record_run(&root, &key, ts(NOW), &passed(wall), RunMarks::default()),
            Ok(Recorded::Written)
        );
    }

    assert_eq!(walls(&root, &key), [[1.0, 2.0], [1.0, 2.0]]);
    assert_eq!(files(&root).len(), 1);
}

#[test]
fn a_gate_killed_between_its_two_writes_leaves_a_usable_store() {
    let root = fresh_dir("duration_shards_killed_between_writes");
    let key = filtered_key(false).1;
    write_store(&root, &DurationStore::new()).expect("an empty store can be written");
    record_run(&root, &key, ts(NOW), &passed(1.0), RunMarks::default()).expect("the run is filed");
    let family = shard_path(&root, key.family_shard());
    let old = fs::read(&family).expect("the family shard reads");
    record_run(&root, &key, ts(NOW), &passed(2.0), RunMarks::default()).expect("the run is filed");
    // As the gate leaves it when it is killed with only the exact shard written.
    fs::write(&family, old).expect("the family shard can be put back");

    assert!(matches!(read_store(&root, &key), StoreRead::Current(_)));
    assert_eq!(record_run(&root, &key, ts(NOW), &passed(3.0), RunMarks::default()), Ok(Recorded::Written));

    assert_eq!(
        walls(&root, &key),
        [vec![1.0, 2.0, 3.0], vec![1.0, 3.0]],
        "only the family key lost the run"
    );
}

#[cfg(windows)]
#[test]
fn a_failed_exact_write_leaves_the_family_shard_alone() {
    use std::os::windows::fs::OpenOptionsExt;

    // Read and write sharing without delete sharing: the file reads, and nothing can replace it.
    const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    let root = fresh_dir("duration_shards_failed_exact_write");
    let key = filtered_key(false).1;
    write_runs(&root, &[&key]);
    let exact = shard_path(&root, key.exact_shard());
    let family = shard_path(&root, key.family_shard());
    let before = fs::read(&family).expect("the family shard reads");
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .open(&exact)
        .expect("the exact shard opens");

    let failure = record_run(&root, &key, ts(NOW), &passed(2.0), RunMarks::default());

    assert!(matches!(&failure, Err(StoreError::Write(error)) if error.path == exact), "{failure:?}");
    assert_eq!(fs::read(&family).expect("the family shard reads"), before);
    drop(held);
    assert_eq!(record_run(&root, &key, ts(NOW), &passed(2.0), RunMarks::default()), Ok(Recorded::Written));
    assert_eq!(walls(&root, &key), [[1.0, 2.0], [1.0, 2.0]]);
}

/// A journal lock that runs its step as it is taken, as what another gate did just before.
struct LockAfter<F: Fn()>(F);

impl<F: Fn()> JournalLock for LockAfter<F> {
    type Guard<'a>
        = ()
    where
        Self: 'a;

    fn name(&self) -> &str {
        LOCK_NAME
    }

    fn acquire(&self, _timeout: Duration) -> Result<Held<()>, LockError> {
        (self.0)();
        Ok(Held { guard: (), abandoned: false })
    }
}

#[test]
fn a_whole_rebuild_goes_in_with_the_runs_released_since_and_leaves_no_stage() {
    let root = fresh_dir("duration_shards_whole_rebuild");
    let (command, key) = filtered_key(false);
    let journal = root.join("events.jsonl");
    write_lines(&journal, &[local_release("2026-10-03T01:00:00Z", ROOT, &command, passed(1.0)).line()]);
    // A stage an earlier gate of the same pid left, with a shard of its own.
    let stage = root.join(format!("durations-3.{}.tmp", ME.pid));
    fs::create_dir_all(&stage).expect("an old stage can be made");
    fs::write(stage.join("stray.json"), "stray").expect("an old stage can hold a file");
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    append_journal(&root, &local_release("2026-10-03T02:00:00Z", ROOT, &command, passed(2.0)).line());
    let during = || assert!(!store_folder(&root).exists(), "the store is not there before it is whole");

    let swap = swap_rebuilt(&root, &LockAfter(during), &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Replaced);
    assert_eq!(walls(&root, &key), [[1.0, 2.0], [1.0, 2.0]]);
    assert_eq!(files(&root).len(), 2, "the old stage's file is not in the store");
    assert_eq!(entries(&root), ["durations-3", "events.jsonl"]);
}

#[test]
fn a_busy_lock_leaves_no_stage_folder() {
    let root = fresh_dir("duration_shards_busy_lock");
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);

    let swap = swap_rebuilt(&root, &FakeLock::Busy, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair);

    assert!(matches!(swap, Err(StoreError::Lock(_))), "{swap:?}");
    assert_eq!(entries(&root), Vec::<String>::new());
}

#[test]
fn a_store_that_came_during_a_whole_rebuild_is_kept_even_with_a_torn_shard() {
    let root = fresh_dir("duration_shards_came_meanwhile");
    let key = filtered_key(false).1;
    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    let came = || {
        write_runs(&root, &[&key]);
        fs::write(shard_path(&root, key.family_shard()), "torn").expect("a shard can be torn");
    };

    let swap = swap_rebuilt(&root, &LockAfter(came), &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Kept, "a folder that is there is never swapped");
    assert_eq!(entries(&root), ["durations-3"]);
    let files = files(&root);
    assert_eq!(files.len(), 2);
    assert_eq!(
        files[&format!("{}.json", key.family_shard())],
        "torn",
        "the torn shard is left to a repair"
    );
}

#[test]
fn this_build_s_store_is_used_beside_a_newer_one() {
    let root = fresh_dir("duration_shards_beside_newer");
    let key = filtered_key(false).1;
    fs::create_dir_all(root.join("durations-4")).expect("a newer build's folder can be made");
    assert_eq!(read_store(&root, &key), StoreRead::Newer);
    assert_eq!(read_all_shards(&root), StoreRead::Newer);

    write_runs(&root, &[&key]);

    assert_eq!(keys_of(&read_store(&root, &key)), Some(names(&[&key])));
    assert_eq!(record_run(&root, &key, ts(NOW), &passed(2.0), RunMarks::default()), Ok(Recorded::Written));
}

#[test]
fn a_corrupt_family_shard_is_repaired_alone_with_each_run_counted_once() {
    let root = fresh_dir("duration_shards_repair");
    let (command, key) = filtered_key(false);
    let healthy = (0..1_000)
        .map(|number| key_on(None, &format!("echo {number}")))
        .find(|other| ![key.exact_shard(), key.family_shard()].contains(&other.exact_shard()))
        .expect("most commands are in other shards");
    // The healthy command's run is in no journal, so a rebuild of its shard would lose it.
    write_runs(&root, &[&healthy]);
    let family = shard_path(&root, key.family_shard());
    let release = |time: &str, wall: f64| {
        append_journal(&root, &local_release(time, ROOT, &command, passed(wall)).line());
        record_run(&root, &key, ts(time), &passed(wall), RunMarks::default())
    };
    write_lines(&root.join("events.jsonl"), &[]);
    assert_eq!(release("2026-10-03T01:00:00Z", 1.0), Ok(Recorded::Written));
    fs::write(&family, "torn").expect("the family shard can be torn");

    let filed = release("2026-10-03T02:00:00Z", 2.0);

    let error = match filed {
        Ok(Recorded::NeedsRebuild(RebuildReason::Invalid(error))) => Some(error),
        _ => None,
    }
    .expect("the torn shard is said");
    assert_eq!(error.path, family);
    assert_eq!(read_store(&root, &key), StoreRead::NeedsRebuild(RebuildReason::Invalid(error)));
    assert!(
        matches!(read_store(&root, &healthy), StoreRead::Current(_)),
        "another command's shards still serve"
    );

    let rebuilt = rebuild_store(&root, Some(TEMP), ts(NOW), lookup, no_pair);
    assert!(matches!(release("2026-10-03T03:00:00Z", 3.0), Ok(Recorded::NeedsRebuild(_))));
    let mut before = files(&root);
    let swap = swap_rebuilt(&root, &FakeLock::Free, &rebuilt, SwapBy { now: ts(NOW), owner: ME }, &no_pair).expect("the swap runs");

    assert_eq!(swap.outcome, Swapped::Replaced);
    assert_eq!(walls(&root, &key), [[1.0, 2.0, 3.0], [1.0, 2.0, 3.0]], "each run once in each key");
    let mut after = files(&root);
    let name = format!("{}.json", key.family_shard());
    assert!(before.remove(&name).is_some() && after.remove(&name).is_some());
    assert_eq!(after, before, "every other shard is left as it was");
}
