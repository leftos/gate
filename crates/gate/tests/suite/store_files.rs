//! A case's durations store as its files hold it: read whole, seeded, ruined and removed, so no case knows the files' layout.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use gate_state::root_hash;
use serde_json::{Map, Value, json};

use crate::support::Case;

/// The store's folder under a state root.
pub(crate) const STORE_FOLDER: &str = "durations-2";
/// The folder of a newer build's store.
const NEWER_FOLDER: &str = "durations-999";
/// The folder of an older build's store.
const OLDER_FOLDER: &str = "durations-1";
/// The most characters a key has uncut; a longer one is cut to them and ends with its hash.
const KEY_CAP: usize = 200;
/// How many characters of its hash a cut key ends with.
const HASH_CHARS: usize = 8;

/// The path of the store under the state root `root`, as the gate's lines name it.
pub(crate) fn store_path(root: &Path) -> PathBuf {
    root.join(STORE_FOLDER)
}

/// The path of the shard file `case`'s store keeps the uncut key `key` in, as the gate's lines name it.
pub(crate) fn shard_path(case: &Case, key: &str) -> PathBuf {
    store_path(&case.root()).join(format!("{}.json", hashed_shard(key)))
}

/// The two hex digits that name the shard of the uncut key `key`: the first of the hash of its text without its place.
fn hashed_shard(key: &str) -> String {
    assert!(key.chars().count() <= KEY_CAP, "a cut key's shard cannot be told from it: {key}");
    root_hash(without_place(key))[..2].to_owned()
}

/// `key` without the place it starts with, `local:` or `remote:<alias>:`.
fn without_place(key: &str) -> &str {
    let rest = key.strip_prefix("remote:").unwrap_or(key);
    rest.split_once(':').expect("a key starts with its place").1
}

/// The histories of each shard file of `case`'s store, by the two hex digits that name it; `None` when there is no store.
fn shards(case: &Case) -> Option<BTreeMap<String, Map<String, Value>>> {
    let folder = store_path(&case.root());
    if !folder.exists() {
        return None;
    }
    let read = |path: PathBuf| {
        let text = fs::read_to_string(&path).expect("a shard can be read");
        let mut file: Value = serde_json::from_str(&text).expect("a shard is JSON");
        let keys = std::mem::take(file["keys"].as_object_mut().expect("a shard holds its keys"));
        let name = path.file_stem().expect("a shard has a name").to_string_lossy().into_owned();
        (name, keys)
    };
    Some(files(&folder).into_iter().map(read).collect())
}

/// The files of `folder`, in order.
fn files(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder)
        .expect("the store can be listed")
        .map(|entry| entry.expect("a store entry can be read").path())
        .collect();
    files.sort();
    files
}

/// The whole store `case`'s gates wrote, its histories by key under `keys`; `None` when there is none.
pub(crate) fn store(case: &Case) -> Option<Value> {
    let keys: Map<String, Value> = shards(case)?.into_values().flatten().collect();
    Some(json!({ "keys": keys }))
}

/// Every build's store of `case` as its files on disk read, each after its path, whatever they hold.
pub(crate) fn store_text(case: &Case) -> String {
    let files: Vec<PathBuf> = store_folders(case).iter().flat_map(|folder| files(folder)).collect();
    assert!(!files.is_empty(), "a store was written");
    let read = |path: PathBuf| format!("{}\n{}\n", path.display(), fs::read_to_string(&path).expect("the store reads"));
    files.into_iter().map(read).collect()
}

/// The folder of every build's store of `case`, in order.
fn store_folders(case: &Case) -> Vec<PathBuf> {
    let mut names: Vec<String> = case.root_entries().into_iter().filter(|name| name.starts_with("durations-")).collect();
    names.sort();
    names.iter().map(|name| case.root().join(name)).collect()
}

/// Rewrites the store of `case` with what `edit` makes of its histories by key, each in the shard a gate looks for it in; what
/// `edit` returned.
pub(crate) fn edit_store<T>(case: &Case, edit: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
    let shards = shards(case).expect("the store was written");
    let placed: BTreeMap<String, String> = shards
        .iter()
        .flat_map(|(shard, keys)| keys.keys().map(move |key| (key.clone(), shard.clone())))
        .collect();
    let mut edited: BTreeMap<String, Map<String, Value>> = shards.keys().map(|shard| (shard.clone(), Map::new())).collect();
    let mut keys: Map<String, Value> = shards.into_values().flatten().collect();
    let returned = edit(&mut keys);
    for (key, history) in keys {
        let shard = placed.get(&key).cloned().unwrap_or_else(|| shard_beside(&key, &placed));
        edited.entry(shard).or_default().insert(key, history);
    }
    for (shard, keys) in edited {
        let path = store_path(&case.root()).join(format!("{shard}.json"));
        if keys.is_empty() {
            fs::remove_file(path).expect("a shard can be removed");
        } else {
            let file = json!({ "v": 1, "keyVersion": 2, "keys": keys });
            fs::write(path, file.to_string()).expect("a shard can be written");
        }
    }
    returned
}

/// The shard of the new key `key` in a store whose keys are in the shards `placed`: for a cut one, whose shard its text does
/// not tell, that of the same command's key under another place.
fn shard_beside(key: &str, placed: &BTreeMap<String, String>) -> String {
    if key.chars().count() <= KEY_CAP {
        return hashed_shard(key);
    }
    let kept = kept_text(key);
    let is_same = |other: &str| {
        let text = kept_text(other);
        text.starts_with(kept) || (other.chars().count() > KEY_CAP && kept.starts_with(text))
    };
    let found: BTreeSet<&String> = placed.iter().filter(|(other, _)| is_same(other)).map(|(_, shard)| shard).collect();
    assert_eq!(found.len(), 1, "one command of the store has the cut key {key}");
    found.into_iter().next().expect("checked above").clone()
}

/// The text `key` keeps of its command's, without its place and, for a cut one, without its hash.
fn kept_text(key: &str) -> &str {
    let text = without_place(key);
    if key.chars().count() <= KEY_CAP {
        return text;
    }
    &text[..text.len() - HASH_CHARS]
}

/// Leaves `case` a store whose every shard is torn, so it does not parse.
pub(crate) fn ruin_store(case: &Case) {
    let folder = store_path(&case.root());
    fs::create_dir_all(&folder).expect("the store's folder can be made");
    for shard in 0..=u8::MAX {
        tear(&folder.join(format!("{shard:02x}.json")));
    }
}

/// Leaves the shard file at `path` torn.
pub(crate) fn tear(path: &Path) {
    fs::write(path, r#"{"v":1,"keyVersion":2,"keys":{"#).expect("a shard can be written");
}

/// Leaves `case` an empty store of a newer build's key version alone.
pub(crate) fn write_newer_store(case: &Case) {
    write_other_store(case, NEWER_FOLDER, r#"{"v":1,"keyVersion":999,"keys":{}}"#);
}

/// Leaves `case` an empty store of an older build's key version alone.
pub(crate) fn write_older_store(case: &Case) {
    write_other_store(case, OLDER_FOLDER, r#"{"v":1,"keyVersion":1,"keys":{}}"#);
}

fn write_other_store(case: &Case, folder: &str, text: &str) {
    remove_store(case);
    let folder = case.root().join(folder);
    fs::create_dir(&folder).expect("another build's folder can be made");
    fs::write(folder.join("00.json"), text).expect("another build's store can be written");
}

/// Removes the store of `case`, whichever build's it is.
pub(crate) fn remove_store(case: &Case) {
    let folders = store_folders(case);
    assert!(!folders.is_empty(), "there is a store to remove");
    for folder in folders {
        fs::remove_dir_all(folder).expect("the store can be removed");
    }
}
