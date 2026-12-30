//! The shard each duration key falls in, and the store read by key: the histories of one command under every place.

use std::path::Path;

use gate_state::{
    DurationKey, DurationStore, KeyInputs, KeyPlace, RunFacts, StoreRead, Verdict, read_all_shards, read_store, root_hash, write_store,
};

use crate::journal_write::fresh_dir;
use crate::support::ts;

/// The alias of a build box.
const HOST: &str = "win-1";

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
    assert_eq!(key.family_shard().to_string(), root_hash(":repo | cargo nextest run -E <filter>")[..2]);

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
fn a_store_read_by_key_holds_the_command_of_that_key_under_every_place_and_nothing_else() {
    let short = "cargo nextest run -E mine";
    let long = long_command();
    let long_here = key_on(None, &long);
    // Alike to the end of a cut key's first 200 characters, so only their hashes tell the two apart.
    let long_other = key_on(None, &format!("{long}b"));
    assert_eq!(long_here.exact[..200], long_other.exact[..200]);
    let wanted = [short, long.as_str()].map(|command| [None, Some(HOST), Some("me@box")].map(|host| key_on(host, command)));
    let others = [
        key_on(None, "cargo nextest run -E other"),
        key_on(Some(HOST), "cargo build"),
        critical_key(short),
        long_other,
    ];
    let all: Vec<&DurationKey> = wanted.iter().flatten().chain(&others).collect();
    let root = fresh_dir("duration_shards_read_by_key");
    write_runs(&root, &all);

    for places in &wanted {
        let expected = names(&places.each_ref());
        for key in places {
            let read = read_store(&root, key);
            assert_eq!(keys_of(&read), Some(expected.clone()), "read by {}", key.exact);
        }
    }
    assert_eq!(keys_of(&read_all_shards(&root)), Some(names(&all)), "the whole store holds every key");
}

#[test]
fn a_store_read_by_an_unknown_key_is_current_and_empty() {
    let root = fresh_dir("duration_shards_unknown_key");
    write_runs(&root, &[&key_on(None, "cargo build")]);

    let read = read_store(&root, &key_on(None, "cargo test"));

    assert_eq!(read, StoreRead::Current(DurationStore::new()));
}
