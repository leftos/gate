//! The durations store on disk: `<root>\durations-<key version>\<00..ff>.json`, one file for each shard that has keys.
//!
//! A key's shard comes from its text without the place, so the histories a command has here and on every builder are in the
//! same shards: a run rewrites, inside the journal hold, only the shards of its two keys ([`record_run`]), and a reader, who
//! takes no lock, asks for the key of one place and gets them all ([`read_store`]).
//!
//! The folder is there only when the store is whole: a finished rebuild renames it into place
//! ([`swap_rebuilt`](crate::swap_rebuilt)) and nothing else makes it, since a folder with a few stray shards would read as a
//! nearly empty store. A shard that is missing from it has no keys. A build with other key rules keeps a folder of its own
//! beside it, and an old one is removed at a journal rollover ([`sweep_old_stores`]).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::counts::{WRITE_ATTEMPTS, remove_if_present, with_retry, write_replacing_here};
use crate::durations::{DurationKey, DurationStore, Histories, KEY_VERSION, Outcome, RunMarks, drop_idle, file_under};
use crate::journal_writer::{LockError, RunFacts};

/// What a store folder's name starts with, its key version following.
const FOLDER_PREFIX: &str = "durations-";
/// The one file the store was before it was split into shards.
const ONE_FILE: &str = "durations.json";
/// A shard file's format version, its `v`.
const STORE_VERSION: u64 = 1;
/// How long an old store must have been left alone before the sweep removes it, so an older gate still running keeps its own.
const OLD_KEPT: SignedDuration = SignedDuration::from_hours(24);

/// One of the 256 parts the duration keys fall in, shown as two lower-case hex digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Shard(u8);

impl Shard {
    /// The shard of `text`, a key's whole text without its place: the first byte of its SHA-256, which shows as the first two
    /// hex digits of its [`root_hash`](crate::root_hash).
    pub(crate) fn of(text: &str) -> Shard {
        Shard(Sha256::digest(text.as_bytes())[0])
    }

    /// The shard whose file is named `name`; `None` for any other name, such as a write's temp file.
    fn of_file(name: &str) -> Option<Shard> {
        let shard = Shard(u8::from_str_radix(name.strip_suffix(".json")?, 16).ok()?);
        (file_name(shard) == name).then_some(shard)
    }
}

impl fmt::Display for Shard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:02x}", self.0)
    }
}

/// The folder of this build's store under the state root `root`.
#[must_use]
pub fn store_folder(root: &Path) -> PathBuf {
    root.join(format!("{FOLDER_PREFIX}{KEY_VERSION}"))
}

/// The file of `shard` in this build's store under the state root `root`.
#[must_use]
pub fn shard_path(root: &Path, shard: Shard) -> PathBuf {
    shard_file(&store_folder(root), shard)
}

/// The file of `shard` in the store folder `folder`.
pub(crate) fn shard_file(folder: &Path, shard: Shard) -> PathBuf {
    folder.join(file_name(shard))
}

fn file_name(shard: Shard) -> String {
    format!("{shard}.json")
}

/// The folder the gate `pid` writes a whole store to before it is renamed to [`store_folder`].
pub(crate) fn stage_folder(root: &Path, pid: u32) -> PathBuf {
    root.join(format!("{FOLDER_PREFIX}{KEY_VERSION}.{pid}.tmp"))
}

/// A shard file as written: `{"v": 1, "keyVersion": 3, "keys": {key: {"last", "failed", "samples", "cold"}}}`, a key without
/// cold runs left out of `cold`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ShardFileOut<'a> {
    v: u64,
    key_version: u64,
    keys: &'a Histories,
}

/// The keys of a shard file read back once its versions are checked.
#[derive(Deserialize)]
struct ShardFileIn {
    keys: Histories,
}

/// What reading the store found.
#[derive(Clone, Debug, PartialEq)]
pub enum StoreRead {
    /// A store under this build's key version.
    Current(DurationStore),
    /// No usable store: no history until it is rebuilt.
    NeedsRebuild(RebuildReason),
    /// The store is there but cannot be read now, such as while another process holds it: no history for this run, no
    /// rebuild, the reason said once.
    Unavailable(StoreReadError),
    /// Only a newer build's store, under a higher key version: no history for this build, which neither files into it nor
    /// makes one of its own, and says nothing of it.
    Newer,
}

/// Why the store needs a rebuild.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebuildReason {
    /// There is no store: nothing to say.
    Missing,
    /// A shard reads but does not parse, or has another format or key version, and only it is rebuilt: said once, with the
    /// reason.
    Invalid(StoreReadError),
}

/// Why the store could not be read; it then reads as no history.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cannot read {path} ({reason})", path = .path.display())]
pub struct StoreReadError {
    /// The shard file that could not be read, or the folder.
    pub path: PathBuf,
    /// Why, such as the parse error of a torn file.
    pub reason: String,
}

/// Why the store could not be written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("cannot write {path} ({reason})", path = .path.display())]
pub struct StoreWriteError {
    /// The shard file that could not be written, or the folder for a whole store.
    pub path: PathBuf,
    /// Why.
    pub reason: String,
}

/// A store that cannot be read cannot be put right either.
impl From<StoreReadError> for StoreWriteError {
    fn from(error: StoreReadError) -> Self {
        StoreWriteError {
            path: error.path,
            reason: error.reason,
        }
    }
}

/// Why a store update or swap did not happen.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The store could not be written.
    #[error(transparent)]
    Write(#[from] StoreWriteError),
    /// The journal lock was not taken.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The rebuild marker could not be made, read or removed.
    #[error("cannot mark the rebuild in {path} ({reason})", path = .path.display())]
    Marker {
        /// The marker's path.
        path: PathBuf,
        /// Why.
        reason: String,
    },
}

/// Which store there is under a state root.
pub(crate) enum StoreFolder {
    /// This build's, whatever other builds' are beside it.
    Here,
    /// Only one of a higher key version.
    Newer,
    /// Neither.
    Missing,
    /// It cannot be told, or what stands at the folder's name is none.
    Unavailable(StoreReadError),
}

/// Looks for the store under `root`, reading none of it.
pub(crate) fn look_for_store(root: &Path) -> StoreFolder {
    let folder = store_folder(root);
    let unavailable = |path: &Path, reason: String| {
        StoreFolder::Unavailable(StoreReadError {
            path: path.to_path_buf(),
            reason,
        })
    };
    match fs::metadata(&folder) {
        Ok(metadata) if metadata.is_dir() => StoreFolder::Here,
        Ok(_) => unavailable(&folder, "it is not a folder".to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => match has_newer_store(root) {
            Ok(true) => StoreFolder::Newer,
            Ok(false) => StoreFolder::Missing,
            Err(error) => unavailable(root, error.to_string()),
        },
        Err(error) => unavailable(&folder, error.to_string()),
    }
}

/// Whether `root` has the store folder of a higher key version.
fn has_newer_store(root: &Path) -> io::Result<bool> {
    let entries = match fs::read_dir(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let newer = folder_version(&entry.file_name().to_string_lossy()).is_some_and(|version| version > KEY_VERSION);
        if newer && entry.file_type()?.is_dir() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The key version of the store folder named `name`; `None` for any other name.
fn folder_version(name: &str) -> Option<u64> {
    let version: u64 = name.strip_prefix(FOLDER_PREFIX)?.parse().ok()?;
    (format!("{FOLDER_PREFIX}{version}") == name).then_some(version)
}

/// Why a shard gave no histories.
enum ShardProblem {
    /// It reads but is no shard of this build's: it is to be rebuilt.
    Corrupt(StoreReadError),
    /// It cannot be read now.
    Unavailable(StoreReadError),
}

/// The histories of `shard` in `root`'s store, whose folder is there: none for one without a file.
fn read_shard(root: &Path, shard: Shard) -> Result<Histories, ShardProblem> {
    let path = shard_path(root, shard);
    let parsed = match fs::read_to_string(&path) {
        Ok(text) => parse_shard(&text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Histories::new()),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Err(error.to_string()),
        Err(error) => {
            return Err(ShardProblem::Unavailable(StoreReadError {
                path,
                reason: error.to_string(),
            }));
        }
    };
    parsed.map_err(|reason| ShardProblem::Corrupt(StoreReadError { path, reason }))
}

fn parse_shard(text: &str) -> Result<Histories, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    for (field, name, wanted) in [("v", "format version", STORE_VERSION), ("keyVersion", "key version", KEY_VERSION)] {
        match value.get(field).and_then(Value::as_u64) {
            Some(found) if found == wanted => {}
            Some(found) => return Err(format!("{name} {found} is not {wanted}")),
            None => return Err(format!("no {name}")),
        }
    }
    let file: ShardFileIn = serde_json::from_value(value).map_err(|error| error.to_string())?;
    Ok(file.keys)
}

/// The shards that could be read, one without a file as empty, and the problem of those that could not: a corrupt one's
/// before one that cannot be read now, since a rebuild helps it.
struct Loaded {
    shards: BTreeMap<Shard, Histories>,
    problem: Option<ShardProblem>,
}

fn load(root: &Path, shards: impl IntoIterator<Item = Shard>) -> Loaded {
    let mut loaded = Loaded {
        shards: BTreeMap::new(),
        problem: None,
    };
    for shard in shards {
        match read_shard(root, shard) {
            Ok(histories) => {
                loaded.shards.insert(shard, histories);
            }
            Err(problem) => {
                let is_first_corrupt = matches!(problem, ShardProblem::Corrupt(_)) && !matches!(loaded.problem, Some(ShardProblem::Corrupt(_)));
                if is_first_corrupt || loaded.problem.is_none() {
                    loaded.problem = Some(problem);
                }
            }
        }
    }
    loaded
}

/// The shards of `root`'s store `listed` gives, asked only when the store is there: current only when each can be used.
fn read_shards(root: &Path, listed: impl FnOnce() -> Result<Vec<Shard>, StoreReadError>) -> StoreRead {
    match look_for_store(root) {
        StoreFolder::Here => {}
        StoreFolder::Newer => return StoreRead::Newer,
        StoreFolder::Missing => return StoreRead::NeedsRebuild(RebuildReason::Missing),
        StoreFolder::Unavailable(error) => return StoreRead::Unavailable(error),
    }
    let loaded = match listed() {
        Ok(shards) => load(root, shards),
        Err(error) => return StoreRead::Unavailable(error),
    };
    match loaded.problem {
        None => StoreRead::Current(DurationStore::of(loaded.shards)),
        Some(ShardProblem::Corrupt(error)) => StoreRead::NeedsRebuild(RebuildReason::Invalid(error)),
        Some(ShardProblem::Unavailable(error)) => StoreRead::Unavailable(error),
    }
}

/// Reads the shards of `key`'s exact and family keys from `root`'s store, taking no lock: a current store of every key in
/// them, which holds the command of `key` under every place and none of its keys when it is not known, or why the store
/// cannot be used for that command.
#[must_use]
pub fn read_store(root: &Path, key: &DurationKey) -> StoreRead {
    read_shards(root, || Ok(key.shards().collect()))
}

/// Reads the whole of `root`'s store, every key, taking no lock: a store under this key version, why it needs a rebuild, or
/// why it cannot be read now. A caller that needs one command's keys reads them with [`read_store`].
#[must_use]
pub fn read_all_shards(root: &Path) -> StoreRead {
    read_shards(root, || list_shards(root))
}

/// The shards `root`'s store has a file of, in order.
fn list_shards(root: &Path) -> Result<Vec<Shard>, StoreReadError> {
    let folder = store_folder(root);
    let list = || -> io::Result<Vec<Shard>> {
        let mut shards = Vec::new();
        for entry in fs::read_dir(&folder)? {
            shards.extend(Shard::of_file(&entry?.file_name().to_string_lossy()));
        }
        shards.sort_unstable();
        Ok(shards)
    };
    list().map_err(|error| StoreReadError {
        path: folder.clone(),
        reason: error.to_string(),
    })
}

/// The shards of `root`'s store, whose folder is there, that are to be rebuilt.
pub(crate) fn corrupt_shards(root: &Path) -> Result<Vec<Shard>, StoreReadError> {
    let shards = list_shards(root)?;
    Ok(shards.into_iter().filter(|shard| is_corrupt(root, *shard)).collect())
}

/// Whether `shard` of `root`'s store is to be rebuilt.
pub(crate) fn is_corrupt(root: &Path, shard: Shard) -> bool {
    matches!(read_shard(root, shard), Err(ShardProblem::Corrupt(_)))
}

/// The text of the file of a shard that holds `histories`.
pub(crate) fn shard_text(histories: &Histories) -> io::Result<String> {
    let file = ShardFileOut {
        v: STORE_VERSION,
        key_version: KEY_VERSION,
        keys: histories,
    };
    serde_json::to_string(&file).map_err(io::Error::other)
}

/// Writes `histories` over `shard` of `root`'s store, whole, so a reader never sees it torn. The store's folder is never
/// made: without it the write fails.
fn write_shard(root: &Path, shard: Shard, histories: &Histories) -> Result<(), StoreWriteError> {
    let path = shard_path(root, shard);
    let written = shard_text(histories).and_then(|text| write_replacing_here(&path, &text));
    written.map_err(|error| StoreWriteError {
        path,
        reason: error.to_string(),
    })
}

/// Puts `histories` in place of `shard` of `root`'s store, whose folder is there; its file is removed for `None`, since a
/// shard without keys has none.
pub(crate) fn replace_shard(root: &Path, shard: Shard, histories: Option<&Histories>) -> Result<(), StoreWriteError> {
    if let Some(histories) = histories {
        return write_shard(root, shard, histories);
    }
    let path = shard_path(root, shard);
    with_retry(WRITE_ATTEMPTS, || remove_if_present(&path)).map_err(|error| StoreWriteError {
        path,
        reason: error.to_string(),
    })
}

/// What [`record_run`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// The run is in the store, or failed under keys it has no history of, which files nothing.
    Written,
    /// The store needs a rebuild: nothing was written to one that is missing, and of the run's two shards only the one that
    /// can be used holds it.
    NeedsRebuild(RebuildReason),
    /// The store, or one of the run's two shards, cannot be read now: the run is recorded only in the other, if at all.
    Unavailable(StoreReadError),
    /// Only a newer build's store ([`StoreRead::Newer`]): this run is not recorded, and nothing was written.
    Newer,
}

/// Files a run released at `time` in the shards of its exact and its family key in `root`'s store, the step a gate runs
/// inside the journal hold once its `release` line is written. Each of the two that can be used drops its keys with no
/// release in the 14 days before `time`, takes the run and is written back, the exact key's first, unless the run is not
/// filed in it: a failed run is counted only under a key that has a history, unless `marks` say it was a trial, which
/// makes the key ([`RunMarks`]). A store or a shard that needs a rebuild is left for [`rebuild_store`](crate::rebuild_store).
///
/// # Errors
///
/// A shard could not be written; the ones after it are then left as they were.
pub fn record_run(root: &Path, key: &DurationKey, time: Timestamp, facts: &RunFacts, marks: RunMarks) -> Result<Recorded, StoreError> {
    file_in_shards(root, key, time, Outcome::of_run(time, facts).as_ref(), marks)
}

/// Counts the trial a run released at `time` missed ([`missed_trial`](crate::missed_trial)) as one failure under the exact
/// and the family key of `key`, the command's on the trial's builder, as [`record_run`] files a failed trial: a key that is
/// not there is made. The step a gate runs in the same journal hold, after the run's own filing.
///
/// # Errors
///
/// A shard could not be written; the ones after it are then left as they were.
pub fn record_missed_trial(root: &Path, key: &DurationKey, time: Timestamp) -> Result<Recorded, StoreError> {
    file_in_shards(root, key, time, Some(&Outcome::Failed), RunMarks::MISSED_TRIAL)
}

/// Files `outcome`, of a run released at `time`, in the shards of `key` as [`record_run`] says; `None`, a run that does not
/// count, writes nothing but still tells what the store is.
fn file_in_shards(root: &Path, key: &DurationKey, time: Timestamp, outcome: Option<&Outcome>, marks: RunMarks) -> Result<Recorded, StoreError> {
    if let Some(recorded) = not_filed(look_for_store(root)) {
        return Ok(recorded);
    }
    let mut loaded = load(root, key.shards());
    if let Some(outcome) = outcome {
        for shard in key.shards() {
            let Some(mut histories) = loaded.shards.remove(&shard) else {
                continue;
            };
            let names = key.names().filter(|(of, _)| *of == shard).map(|(_, name)| name);
            if prune_and_file(&mut histories, names, time, outcome, marks) {
                write_shard(root, shard, &histories)?;
            }
        }
    }
    Ok(recorded_past(loaded.problem))
}

/// What a run does with no store of this build's to file it in; `None` when there is one.
fn not_filed(folder: StoreFolder) -> Option<Recorded> {
    match folder {
        StoreFolder::Here => None,
        StoreFolder::Newer => Some(Recorded::Newer),
        StoreFolder::Missing => Some(Recorded::NeedsRebuild(RebuildReason::Missing)),
        StoreFolder::Unavailable(error) => Some(Recorded::Unavailable(error)),
    }
}

/// Drops the idle keys of `histories` and files the run under each of `names`; whether any took it.
fn prune_and_file<'a>(histories: &mut Histories, names: impl Iterator<Item = &'a str>, time: Timestamp, outcome: &Outcome, marks: RunMarks) -> bool {
    drop_idle(histories, time);
    let mut filed = false;
    for name in names {
        filed |= file_under(histories, name, time, outcome, marks);
    }
    filed
}

/// What a run filed in the shards that could be used says of `problem`, the one that could not.
fn recorded_past(problem: Option<ShardProblem>) -> Recorded {
    match problem {
        None => Recorded::Written,
        Some(ShardProblem::Corrupt(error)) => Recorded::NeedsRebuild(RebuildReason::Invalid(error)),
        Some(ShardProblem::Unavailable(error)) => Recorded::Unavailable(error),
    }
}

/// Removes the stores no gate of this build reads from `root`: the one file the store was and its temp files, the folders of
/// lower key versions, and the stages of whole stores that never got into place. Each only once it was left alone for the
/// day before `now`, so an older gate still running keeps its own, and none before this build's store is there. The
/// step of a journal rollover, under the journal lock. Returns each that could not be removed, a line the gate prints after
/// `gate: `.
pub(crate) fn sweep_old_stores(root: &Path, now: Timestamp) -> Vec<String> {
    if !matches!(look_for_store(root), StoreFolder::Here) {
        return Vec::new();
    }
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => return vec![format!("could not list {}: {error}", root.display())],
    };
    let sweep = |entry: io::Result<fs::DirEntry>| match entry {
        Ok(entry) => sweep_entry(&entry.path(), now)
            .err()
            .map(|error| format!("could not delete {}: {error}", entry.path().display())),
        Err(error) => Some(format!("could not list {}: {error}", root.display())),
    };
    entries.filter_map(sweep).collect()
}

/// What an entry of the state root is to the sweep, by its name alone.
enum Entry {
    /// The one file the store was, or a temp file of it.
    OneFile,
    /// A store folder, with its key version.
    Folder(u64),
    /// A store folder on its way in or out, `durations-<key version>.<pid>.tmp`, with its key version.
    Stage(u64),
    /// Nothing of the store's.
    Foreign,
}

impl Entry {
    fn of(name: &str) -> Self {
        let temp_of_one_file = name
            .strip_prefix(ONE_FILE)
            .is_some_and(|rest| rest.starts_with('.') && rest.strip_suffix(".tmp").is_some());
        if name == ONE_FILE || temp_of_one_file {
            return Entry::OneFile;
        }
        if let Some(version) = folder_version(name) {
            return Entry::Folder(version);
        }
        let stage = name.strip_suffix(".tmp").and_then(|name| name.rsplit_once('.'));
        stage.and_then(|(folder, _)| folder_version(folder)).map_or(Entry::Foreign, Entry::Stage)
    }

    /// Whether no gate of this build reads it: not this build's own folder, nor anything of a newer one.
    fn is_old(&self) -> bool {
        match *self {
            Entry::OneFile => true,
            Entry::Folder(version) => version < KEY_VERSION,
            Entry::Stage(version) => version <= KEY_VERSION,
            Entry::Foreign => false,
        }
    }
}

/// Removes what stands at `path` when it is an old store left alone for the day before `now`.
fn sweep_entry(path: &Path, now: Timestamp) -> io::Result<()> {
    let entry = Entry::of(&path.file_name().unwrap_or_default().to_string_lossy());
    if !entry.is_old() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)?;
    let modified = Timestamp::try_from(metadata.modified()?).map_err(io::Error::other)?;
    if now.duration_since(modified) < OLD_KEPT {
        return Ok(());
    }
    match entry {
        Entry::OneFile if metadata.is_file() => remove_if_present(path),
        Entry::Folder(_) if metadata.is_dir() => remove_store_folder(path, false),
        Entry::Stage(_) if metadata.is_dir() => remove_store_folder(path, true),
        _ => Ok(()),
    }
}

/// Removes the store folder at `path`, renamed to a stage's name first unless `is_stage`, so it is never there half removed
/// under a name a gate reads.
fn remove_store_folder(path: &Path, is_stage: bool) -> io::Result<()> {
    if is_stage {
        return fs::remove_dir_all(path);
    }
    let mut aside = path.as_os_str().to_owned();
    aside.push(format!(".{}.tmp", std::process::id()));
    fs::rename(path, &aside)?;
    fs::remove_dir_all(&aside)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::fs;

    use super::{Histories, Shard, store_folder, write_shard};

    #[test]
    fn a_shard_written_without_the_store_s_folder_fails_and_makes_none() {
        let root = crate::test_support::temp_dir().join(format!("gate-state-shard-no-folder-{}", std::process::id()));
        fs::create_dir_all(&root).expect("the state root can be made");

        let written = write_shard(&root, Shard(7), &Histories::new());

        assert!(written.is_err(), "{written:?}");
        assert!(!store_folder(&root).exists(), "the folder is never made by a shard's write");
        fs::remove_dir_all(&root).expect("the state root can be removed");
    }
}
