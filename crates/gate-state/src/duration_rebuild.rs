//! The durations store rebuilt from the journal and the archive.
//!
//! One gate at a time ([`begin_rebuild`]) reads the release lines outside the journal hold ([`rebuild_store`]), and
//! [`swap_rebuilt`] puts what it read in place under the journal lock after filing the runs released meanwhile: a store that
//! is missing whole, staged in a folder beside it and renamed into place, so its folder is never there half written; of one
//! that is there only the shards that cannot be used.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use flate2::read::GzDecoder;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::archive::{ARCHIVE_DIR, archive_stamp, release_lines};
use crate::counts::{WRITE_ATTEMPTS, with_retry};
use crate::duration_shards::{
    Shard, StoreError, StoreFolder, StoreWriteError, corrupt_shards, is_corrupt, look_for_store, replace_shard, shard_file, shard_text, stage_folder,
    store_folder,
};
use crate::durations::{
    Beside, DurationStore, KeyInputs, KeyPlace, Outcome, RunMarks, duration_key, iso_time, missed_trial, place_by_shape, sample, under_root,
    window_start,
};
use crate::journal::{FileIdentity, file_identity};
use crate::journal_writer::{JOURNAL_FILE, JOURNAL_WAIT, JournalLock, ROLLED_JOURNAL_FILE};
use crate::state::CRITICAL;
use crate::verdict::Verdict;

/// The marker's file name under the state root while a gate rebuilds the store.
pub const REBUILDING_FILE: &str = "durations.rebuilding";
/// The `kind` a `--slot none` run's journal lines carry.
const NO_SLOT: &str = "none";

/// The rebuild marker's path under the state root `root`.
#[must_use]
pub fn rebuilding_path(root: &Path) -> PathBuf {
    root.join(REBUILDING_FILE)
}

/// Who rebuilds the store, as the marker holds it.
#[derive(Serialize, Deserialize)]
struct Rebuilder {
    pid: u32,
    start: u64,
}

/// The gate that rebuilds the store: its pid and its process's start in milliseconds since the Unix epoch, as v1's
/// tickets name a gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RebuildOwner {
    /// The gate's process id.
    pub pid: u32,
    /// The gate process's start, in milliseconds since the Unix epoch.
    pub start_ms: u64,
}

/// Claims the store's rebuild for `owner` by putting the marker `durations.rebuilding` in place whole: written to a temp
/// file beside it and hard-linked to its name, which fails when a marker is already there, so no gate reads one half
/// written. Returns whether this gate rebuilds. A marker already there is judged under the journal lock, waiting
/// [`JOURNAL_WAIT`] for it, so two gates never take one over together: one whose holder `holder_live` finds running
/// means another gate rebuilds; one whose holder is gone, or that does not read, is replaced by this gate's, unless
/// another process holds it open so it cannot be removed, which also means this gate does not rebuild.
/// [`swap_rebuilt`] removes it, or [`abandon_rebuild`] for a rebuild that ends without a swap.
///
/// # Errors
///
/// The marker could not be made, or a dead one removed for a reason other than another process holding it open, or the
/// journal lock was not taken to judge one already there.
pub fn begin_rebuild<L: JournalLock>(
    root: &Path,
    lock: &L,
    owner: RebuildOwner,
    holder_live: impl FnOnce(u32, u64) -> bool,
) -> Result<bool, StoreError> {
    let path = rebuilding_path(root);
    let failed = |error: io::Error| StoreError::Marker {
        path: path.clone(),
        reason: error.to_string(),
    };
    if link_marker(&path, owner).map_err(failed)? {
        return Ok(true);
    }
    let _held = lock.acquire(JOURNAL_WAIT)?;
    match read_marker(&path) {
        MarkerRead::Missing => {}
        MarkerRead::Holder(holder) if holder_live(holder.pid, holder.start) => return Ok(false),
        MarkerRead::Holder(_) | MarkerRead::Unreadable => match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) if held_open(&error) => return Ok(false),
            Err(error) => return Err(failed(error)),
        },
    }
    link_marker(&path, owner).map_err(failed)
}

/// `ERROR_SHARING_VIOLATION`: another process has the file open without sharing its delete.
const ERROR_SHARING_VIOLATION: i32 = 32;

/// Whether `error`, met removing the marker, says another process holds it open: a sharing violation, or access denied,
/// as Windows says it of a file another handle keeps pending delete.
fn held_open(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied || (cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// Ends `owner`'s rebuild without a swap, as a gate interrupted while it rebuilds does: removes the marker when it is
/// still `owner`'s, so the next gate claims the rebuild at once. Why the marker could not be removed, when it could not.
#[must_use]
pub fn abandon_rebuild(root: &Path, owner: RebuildOwner) -> Option<String> {
    remove_own_marker(root, owner)
}

/// What the marker holds.
enum MarkerRead {
    /// There is no marker.
    Missing,
    /// The gate that holds it.
    Holder(Rebuilder),
    /// A marker that cannot be read or does not parse.
    Unreadable,
}

fn read_marker(path: &Path) -> MarkerRead {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_or(MarkerRead::Unreadable, MarkerRead::Holder),
        Err(error) if error.kind() == io::ErrorKind::NotFound => MarkerRead::Missing,
        Err(_) => MarkerRead::Unreadable,
    }
}

/// Puts `owner`'s marker at `path` whole: written to `<marker>.<pid>.tmp` beside it, then hard-linked to its name;
/// `false` when a marker is already there.
fn link_marker(path: &Path, owner: RebuildOwner) -> io::Result<bool> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let temp = path.with_file_name(format!("{REBUILDING_FILE}.{}.tmp", owner.pid));
    let holder = Rebuilder {
        pid: owner.pid,
        start: owner.start_ms,
    };
    fs::write(&temp, serde_json::to_string(&holder).map_err(io::Error::other)?)?;
    // A hard link fails when the name exists, on Windows and Linux alike, so a marker already there is never replaced.
    let linked = fs::hard_link(&temp, path);
    // The temp file is only the marker's staging copy, rewritten whole by this gate's next claim; the link's own
    // outcome is the one to report.
    let _ = fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Removes the marker when it is still `owner`'s; another gate's, taken over meanwhile, is left. Returns why one could
/// not be removed.
fn remove_own_marker(root: &Path, owner: RebuildOwner) -> Option<String> {
    let path = rebuilding_path(root);
    let MarkerRead::Holder(holder) = read_marker(&path) else {
        return None;
    };
    if (holder.pid, holder.start) != (owner.pid, owner.start_ms) {
        return None;
    }
    match fs::remove_file(&path) {
        Ok(()) => None,
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => Some(format!("could not remove {}: {error}", path.display())),
    }
}

/// How far a rebuild read the live journal: its creation time, the byte past its last complete line, and the rolled
/// journal's identity, both taken before the read, so a roll after them shows at the swap; and when it read it, so the
/// swap finds the archives rolled since.
#[derive(Clone, Debug, PartialEq)]
struct JournalMark {
    created: Option<SystemTime>,
    offset: usize,
    rolled: Option<FileIdentity>,
    read_at: Timestamp,
}

/// How long before a rebuild's read of the journal an archive may be stamped and still hold lines appended after it:
/// the slack between the rebuild's clock and the clock the rolling gate stamped the archive with.
const ROLL_SLACK: SignedDuration = SignedDuration::from_hours(1);

/// A store rebuilt from the journal and the archive, what the rebuild has to say, and what [`swap_rebuilt`] needs to
/// file the runs released after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Rebuilt {
    /// The rebuilt store.
    pub store: DurationStore,
    /// Each file that could not be read, and each file's count of release lines that do not parse.
    pub notes: Vec<String>,
    mark: JournalMark,
    seen: HashSet<(Timestamp, Option<u64>)>,
    places: HashMap<String, KeyPlace>,
    temp_root: Option<String>,
}

impl Rebuilt {
    /// The rebuilt store with every release line written after its reads filed and the keys with no release in the 14 days
    /// before `now` dropped, and what reading those lines had to say. A folder the rebuild did not place is placed under the
    /// longest worktree root it did place that holds it, else by its path's shape, so no git runs under the lock. `is_paired`
    /// runs under the lock too, so it must not touch the disk.
    fn with_later_runs(&self, root: &Path, now: Timestamp, is_paired: &dyn Fn(&Beside<'_>) -> bool) -> (DurationStore, Vec<String>) {
        let mut releases = Releases {
            seen: self.seen.clone(),
            ..Releases::default()
        };
        read_after(root, &self.mark, &mut releases);
        let mut store = self.store.clone();
        releases.file_into(&mut store, self.temp_root.as_deref(), |cwd| {
            self.places
                .get(cwd)
                .cloned()
                .or_else(|| place_under_known_root(&self.places, cwd, is_paired))
                .unwrap_or_else(|| place_by_shape(cwd, is_paired))
        });
        store.prune(now);
        (store, releases.notes)
    }
}

/// The fields of a release line the rebuild reads.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseLine {
    #[serde(deserialize_with = "iso_time::deserialize")]
    time: Timestamp,
    pid: Option<u64>,
    #[serde(default)]
    kind: String,
    cwd: String,
    command: String,
    #[serde(default)]
    remote: bool,
    /// Whether the run was routed to a work tree its own preflight laid out; a line without the field is a warm run.
    #[serde(default)]
    cold: bool,
    host: Option<String>,
    /// The builder the run's decision sent it to as a trial, from the line's `balanced` ([`trial_builder`]).
    #[serde(default, rename = "balanced", deserialize_with = "trial_builder")]
    trial_builder: Option<String>,
    wall_seconds: Option<f64>,
    adjusted_seconds: Option<f64>,
    avg_cores: Option<f64>,
    peak_cores: Option<f64>,
    verdict: Option<String>,
}

/// The builder of the entry marked `trial` in a release line's `balanced` value; `None` without one, also in a value of
/// another shape, which so never costs the release.
fn trial_builder<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let balanced = Value::deserialize(deserializer)?;
    let trial = balanced
        .as_array()
        .and_then(|entries| entries.iter().find(|entry| entry["trial"] == true));
    Ok(trial.and_then(|entry| entry["builder"].as_str()).map(str::to_owned))
}

impl ReleaseLine {
    /// The builder the run was released on; `None` for a run here.
    fn ran_on(&self) -> Option<&str> {
        self.host.as_deref().filter(|_| self.remote)
    }

    /// How the run is filed: a trial when the builder it ran on is the one it went to as a trial, never when it ran here.
    fn marks(&self) -> RunMarks {
        RunMarks {
            cold: self.cold,
            trial: self.trial_builder.is_some() && self.trial_builder.as_deref() == self.ran_on(),
        }
    }

    fn outcome(&self) -> Option<Outcome> {
        let verdict = self.verdict.as_deref().and_then(Verdict::named)?;
        let cores = (self.avg_cores, self.peak_cores);
        Outcome::new(verdict, sample(self.time, self.wall_seconds, self.adjusted_seconds, cores))
    }
}

/// The release lines read so far, each counted once by its `time` and `pid`, and what reading them had to say.
#[derive(Default)]
struct Releases {
    seen: HashSet<(Timestamp, Option<u64>)>,
    runs: Vec<ReleaseLine>,
    notes: Vec<String>,
}

impl Releases {
    /// Reads the whole file at `path`, ungzipped for an archive; a missing file reads as empty.
    fn read(&mut self, path: &Path) {
        if let Some(bytes) = read_source(path, &mut self.notes) {
            self.collect(&bytes, path);
        }
    }

    /// Reads the archives of `root` stamped at or after `since`, newest first.
    fn read_archives(&mut self, root: &Path, since: Timestamp) {
        let dir = root.join(ARCHIVE_DIR);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return,
            Err(error) => {
                self.notes.push(format!("could not list the archive folder {}: {error}", dir.display()));
                return;
            }
        };
        let mut archives = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => {
                    let stamp = archive_stamp(&entry.file_name().to_string_lossy());
                    if stamp.is_some_and(|stamp| stamp >= since) {
                        archives.push(entry.path());
                    }
                }
                Err(error) => self.notes.push(format!("could not list the archive folder {}: {error}", dir.display())),
            }
        }
        archives.sort_unstable_by(|a, b| b.cmp(a));
        for archive in archives {
            self.read(&archive);
        }
    }

    /// Adds the release lines of `bytes`, read from `source`, not seen before.
    fn collect(&mut self, bytes: &[u8], source: &Path) {
        let (lines, mut skipped) = release_lines(bytes);
        for line in lines {
            match serde_json::from_slice::<ReleaseLine>(line) {
                Ok(run) => {
                    if self.seen.insert((run.time, run.pid)) {
                        self.runs.push(run);
                    }
                }
                Err(_) => skipped += 1,
            }
        }
        if skipped > 0 {
            self.notes
                .push(format!("skipped {skipped} release line(s) of {} that do not parse", source.display()));
        }
    }

    /// Files the runs oldest first under the keys their folders give, placed by `place_of`, each with the trial it
    /// missed ([`missed_trial`]) as one failure of that builder. A `--slot none` run took no
    /// slot, and is left out as a live run leaves it out.
    fn file_into(&mut self, store: &mut DurationStore, temp_root: Option<&str>, mut place_of: impl FnMut(&str) -> KeyPlace) {
        let mut runs = std::mem::take(&mut self.runs);
        runs.sort_by_key(|run| run.time);
        for run in &runs {
            if run.kind == NO_SLOT {
                continue;
            }
            let outcome = run.outcome();
            let missed = missed_trial(run.trial_builder.as_deref(), run.ran_on(), outcome.is_some());
            if outcome.is_none() && missed.is_none() {
                continue;
            }
            let place = place_of(&run.cwd);
            let key = |remote_host: Option<&str>| {
                duration_key(&KeyInputs {
                    folder: &place,
                    remote_host,
                    critical: run.kind == CRITICAL,
                    temp_root,
                    command: &run.command,
                })
            };
            if let Some(outcome) = outcome {
                store.file(&key(run.ran_on()), run.time, &outcome, run.marks());
            }
            if missed.is_some() {
                store.file(&key(missed), run.time, &Outcome::Failed, RunMarks::MISSED_TRIAL);
            }
        }
    }
}

/// A rebuild's reads, newest file first, so a roll between two reads leaves lines read twice, never missed: the live
/// journal ([`RebuildReads::journal`]), then the rolled journal ([`RebuildReads::rolled`]), then the archives
/// ([`RebuildReads::archives`]). [`rebuild_store`] runs them in that order.
pub struct RebuildReads {
    root: PathBuf,
    mark: JournalMark,
    releases: Releases,
}

impl RebuildReads {
    /// Reads the release lines of `root`'s `events.jsonl` up to its last complete line, first taking its creation time
    /// and the rolled journal's identity, and marks the read as made at `now`.
    #[must_use]
    pub fn journal(root: &Path, now: Timestamp) -> Self {
        let mut releases = Releases::default();
        let journal = root.join(JOURNAL_FILE);
        let rolled = rolled_identity(root, &mut releases.notes);
        let created = fs::metadata(&journal).and_then(|metadata| metadata.created()).ok();
        let bytes = read_source(&journal, &mut releases.notes).unwrap_or_default();
        let offset = bytes.iter().rposition(|byte| *byte == b'\n').map_or(0, |at| at + 1);
        releases.collect(&bytes[..offset], &journal);
        RebuildReads {
            root: root.to_path_buf(),
            mark: JournalMark {
                created,
                offset,
                rolled,
                read_at: now,
            },
            releases,
        }
    }

    /// Reads the release lines of `events.1.jsonl`.
    pub fn rolled(&mut self) {
        self.releases.read(&self.root.join(ROLLED_JOURNAL_FILE));
    }

    /// Reads the release lines of the archives stamped within the 14 days before `now`, newest first; older archives
    /// hold only runs past the window.
    pub fn archives(&mut self, now: Timestamp) {
        self.releases.read_archives(&self.root, window_start(now));
    }

    /// The store of the runs read, filed oldest first by their `wallSeconds`, then the keys with no release in the 14
    /// days before `now` dropped. `key_place` places each folder, asked once per folder; a folder it cannot place is
    /// placed by its path's shape ([`place_by_shape`], which asks `is_paired`).
    #[must_use]
    pub fn finish(
        mut self,
        temp_root: Option<&str>,
        now: Timestamp,
        key_place: impl Fn(&Path) -> Option<KeyPlace>,
        is_paired: impl Fn(&Beside<'_>) -> bool,
    ) -> Rebuilt {
        let mut store = DurationStore::new();
        let mut places: HashMap<String, KeyPlace> = HashMap::new();
        self.releases.file_into(&mut store, temp_root, |cwd| {
            places
                .entry(cwd.to_owned())
                .or_insert_with(|| key_place(Path::new(cwd)).unwrap_or_else(|| place_by_shape(cwd, &is_paired)))
                .clone()
        });
        store.prune(now);
        Rebuilt {
            store,
            notes: self.releases.notes,
            mark: self.mark,
            seen: self.releases.seen,
            places,
            temp_root: temp_root.map(str::to_owned),
        }
    }
}

/// Rebuilds the store from the release lines of `root`'s `events.jsonl`, `events.1.jsonl` and the archives stamped in
/// the 14 days before `now`, newest first, taking no lock ([`RebuildReads`]): a line found twice counts once, by its
/// `time` and `pid`. A file that is missing reads as empty.
#[must_use]
pub fn rebuild_store(
    root: &Path,
    temp_root: Option<&str>,
    now: Timestamp,
    key_place: impl Fn(&Path) -> Option<KeyPlace>,
    is_paired: impl Fn(&Beside<'_>) -> bool,
) -> Rebuilt {
    let mut reads = RebuildReads::journal(root, now);
    reads.rolled();
    reads.archives(now);
    reads.finish(temp_root, now, key_place, is_paired)
}

/// The rolled journal's identity, or `None` (noted) when it cannot be told.
fn rolled_identity(root: &Path, notes: &mut Vec<String>) -> Option<FileIdentity> {
    let rolled = root.join(ROLLED_JOURNAL_FILE);
    file_identity(&rolled).unwrap_or_else(|error| {
        notes.push(format!("could not read {}: {error}", rolled.display()));
        None
    })
}

/// The bytes of a journal file, ungzipped for an archive, or `None` when it is missing or cannot be read (noted).
fn read_source(path: &Path, notes: &mut Vec<String>) -> Option<Vec<u8>> {
    let read = if path.extension().is_some_and(|extension| extension == "gz") {
        read_gzip(path)
    } else {
        fs::read(path)
    };
    match read {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            notes.push(format!("could not read {}: {error}", path.display()));
            None
        }
    }
}

fn read_gzip(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    GzDecoder::new(File::open(path)?).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Who swaps a rebuilt store in, and when.
#[derive(Clone, Copy, Debug)]
pub struct SwapBy {
    /// The time of the swap, which the 14-day window ends at.
    pub now: Timestamp,
    /// The gate whose marker the swap removes.
    pub owner: RebuildOwner,
}

/// What [`swap_rebuilt`] did to the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Swapped {
    /// The rebuilt store, or its shards in place of the ones that could not be used, is in place with the runs released
    /// since its reads.
    Replaced,
    /// A store came while the rebuild ran, a newer build's is there, or every shard can be used again: it is kept.
    Kept,
}

/// What [`swap_rebuilt`] did, and what it has to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Swap {
    /// Whether anything rebuilt went in.
    pub outcome: Swapped,
    /// Each journal file that could not be read, its count of release lines that do not parse, and a marker that could
    /// not be removed.
    pub notes: Vec<String>,
}

impl Swap {
    fn kept() -> Swap {
        Swap {
            outcome: Swapped::Kept,
            notes: Vec::new(),
        }
    }
}

/// Puts a rebuilt store in place under the journal lock, waiting [`JOURNAL_WAIT`] for it, then removes the rebuild
/// marker when it is still `by.owner`'s, on every path: when the lock is not taken and when the write fails too.
///
/// A missing store is written whole before the lock, to a stage folder of `by.owner`'s beside it, and renamed into place; one
/// that came meanwhile is kept, as is a newer build's ([`StoreRead::Newer`](crate::StoreRead::Newer)). Of a store that is
/// there only the shards that cannot be used, before the lock and still under it, are replaced, each in place. Either way
/// what goes in holds every release line written after the rebuild's reads: the rest of the journal it read, or after a
/// roll the whole rolled journal, the whole journal and the archives stamped from an hour before its read on, each line
/// counted once. A folder of those runs asks `is_paired` ([`place_by_shape`]) under the lock, so
/// `is_paired` must not touch the disk: it answers from what was looked at before. The keys with no
/// release in the 14 days before `by.now` are dropped.
///
/// # Errors
///
/// The lock was not taken, or the store could not be written; a stage folder is then removed.
pub fn swap_rebuilt<L: JournalLock>(
    root: &Path,
    lock: &L,
    rebuilt: &Rebuilt,
    by: SwapBy,
    is_paired: &dyn Fn(&Beside<'_>) -> bool,
) -> Result<Swap, StoreError> {
    let swapped = match look_for_store(root) {
        StoreFolder::Here => repair(root, lock, rebuilt, by.now, is_paired),
        StoreFolder::Missing => swap_whole(root, lock, rebuilt, by, is_paired),
        StoreFolder::Newer => Ok(Swap::kept()),
        StoreFolder::Unavailable(error) => Err(StoreWriteError::from(error).into()),
    };
    let unremoved = remove_own_marker(root, by.owner);
    let mut swap = swapped?;
    swap.notes.extend(unremoved);
    Ok(swap)
}

/// [`swap_rebuilt`] where there was no store.
fn swap_whole<L: JournalLock>(
    root: &Path,
    lock: &L,
    rebuilt: &Rebuilt,
    by: SwapBy,
    is_paired: &dyn Fn(&Beside<'_>) -> bool,
) -> Result<Swap, StoreError> {
    let stage = Stage::write(root, by.owner.pid, &rebuilt.store)?;
    let _held = lock.acquire(JOURNAL_WAIT)?;
    match look_for_store(root) {
        StoreFolder::Missing => {}
        StoreFolder::Here | StoreFolder::Newer => return Ok(Swap::kept()),
        StoreFolder::Unavailable(error) => return Err(StoreWriteError::from(error).into()),
    }
    let (store, notes) = rebuilt.with_later_runs(root, by.now, is_paired);
    stage.rewrite(&rebuilt.store, &store)?;
    stage.put_in_place()?;
    Ok(Swap {
        outcome: Swapped::Replaced,
        notes,
    })
}

/// [`swap_rebuilt`] where the store is there: the shards that cannot be used are found before the lock, and only they are
/// read again under it.
fn repair<L: JournalLock>(
    root: &Path,
    lock: &L,
    rebuilt: &Rebuilt,
    now: Timestamp,
    is_paired: &dyn Fn(&Beside<'_>) -> bool,
) -> Result<Swap, StoreError> {
    let found = corrupt_shards(root).map_err(StoreWriteError::from)?;
    let _held = lock.acquire(JOURNAL_WAIT)?;
    let corrupt: Vec<Shard> = found.into_iter().filter(|shard| is_corrupt(root, *shard)).collect();
    if corrupt.is_empty() {
        return Ok(Swap::kept());
    }
    let (store, notes) = rebuilt.with_later_runs(root, now, is_paired);
    for shard in corrupt {
        replace_shard(root, shard, store.shards().get(&shard))?;
    }
    Ok(Swap {
        outcome: Swapped::Replaced,
        notes,
    })
}

/// A whole store written to a folder beside the one it is for, which is removed unless it was put in place.
struct Stage {
    folder: PathBuf,
    target: PathBuf,
    placed: bool,
}

impl Stage {
    /// Writes `store` to the stage folder of the gate `pid` under `root`, first removing one an earlier gate of that pid left.
    fn write(root: &Path, pid: u32, store: &DurationStore) -> Result<Stage, StoreWriteError> {
        let stage = Stage {
            folder: stage_folder(root, pid),
            target: store_folder(root),
            placed: false,
        };
        let made = match fs::remove_dir_all(&stage.folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => fs::create_dir_all(&stage.folder),
        };
        made.map_err(|error| stage.failed(&error))?;
        stage.rewrite(&DurationStore::new(), store)?;
        Ok(stage)
    }

    /// Makes the stage, which holds `from`, hold `to`: writes the shards that differ and removes the ones `to` has no key in.
    fn rewrite(&self, from: &DurationStore, to: &DurationStore) -> Result<(), StoreWriteError> {
        let shards: BTreeSet<Shard> = from.shards().keys().chain(to.shards().keys()).copied().collect();
        for shard in shards {
            let histories = to.shards().get(&shard);
            if from.shards().get(&shard) == histories {
                continue;
            }
            let path = shard_file(&self.folder, shard);
            let written = match histories {
                Some(histories) => shard_text(histories).and_then(|text| fs::write(&path, text)),
                None => fs::remove_file(&path),
            };
            written.map_err(|error| self.failed(&error))?;
        }
        Ok(())
    }

    /// Renames the stage to the store's folder, which is not there: a scanner still holding one of its files blocks the
    /// rename for that moment, so it is tried as a file's move is.
    fn put_in_place(mut self) -> Result<(), StoreWriteError> {
        with_retry(WRITE_ATTEMPTS, || fs::rename(&self.folder, &self.target)).map_err(|error| self.failed(&error))?;
        self.placed = true;
        Ok(())
    }

    fn failed(&self, error: &io::Error) -> StoreWriteError {
        StoreWriteError {
            path: self.target.clone(),
            reason: error.to_string(),
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.placed {
            // What ended the swap is what is reported; a stage that cannot be removed now is removed by a later rollover's
            // sweep, and no reader takes it for the store.
            let _ = fs::remove_dir_all(&self.folder);
        }
    }
}

/// Puts `store` in `root` in place of any store of this build's there, for a test to seed one: no gate calls it, and it takes
/// no lock.
///
/// # Errors
///
/// The store there could not be removed, or the new one not written.
#[doc(hidden)]
pub fn write_store(root: &Path, store: &DurationStore) -> Result<(), StoreWriteError> {
    let stage = Stage::write(root, std::process::id(), store)?;
    match fs::remove_dir_all(&stage.target) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(stage.failed(&error)),
        _ => {}
    }
    stage.put_in_place()
}

/// `cwd` placed under the longest worktree root among `places` that holds it at a folder boundary (ASCII case and `/`
/// against `\` ignored), or `None` when none does. For a `cwd` in a paired repository's worktree by `is_paired`, a root
/// that holds its slug folder, the slug folder itself included, does not count: the path's shape places it.
fn place_under_known_root(places: &HashMap<String, KeyPlace>, cwd: &str, is_paired: &dyn Fn(&Beside<'_>) -> bool) -> Option<KeyPlace> {
    let slug = place_by_shape(cwd, |_| false);
    let paired_in = slug.worktree_root().filter(|_| place_by_shape(cwd, is_paired) != slug);
    places
        .values()
        .filter_map(|place| match place {
            KeyPlace::InGit { repo, worktree_root, .. } => under_root(cwd, worktree_root).map(|rest| (repo, worktree_root, rest)),
            KeyPlace::OutsideGit { .. } => None,
        })
        .filter(|(_, worktree_root, _)| paired_in.is_none_or(|slug| under_root(slug, worktree_root).is_none()))
        .max_by_key(|(_, worktree_root, _)| worktree_root.len())
        .map(|(repo, worktree_root, rest)| KeyPlace::InGit {
            repo: repo.clone(),
            sub: if rest == "." { String::new() } else { rest },
            worktree_root: worktree_root.clone(),
        })
}

/// Reads the release lines written after `mark`: the rest of the journal when it was not rolled since; else the whole
/// rolled journal, the whole journal, and the archives stamped from [`ROLL_SLACK`] before the mark's read on, since a
/// second roll leaves the journal the rebuild read only in an archive.
fn read_after(root: &Path, mark: &JournalMark, releases: &mut Releases) {
    let journal = root.join(JOURNAL_FILE);
    let rolled = rolled_identity(root, &mut releases.notes);
    let created = fs::metadata(&journal).and_then(|metadata| metadata.created()).ok();
    let bytes = read_source(&journal, &mut releases.notes).unwrap_or_default();
    if rolled == mark.rolled && created == mark.created && bytes.len() >= mark.offset {
        releases.collect(&bytes[mark.offset..], &journal);
        return;
    }
    releases.read(&root.join(ROLLED_JOURNAL_FILE));
    releases.collect(&bytes, &journal);
    releases.read_archives(root, mark.read_at.checked_sub(ROLL_SLACK).unwrap_or(Timestamp::MIN));
}
