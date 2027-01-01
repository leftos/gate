//! What keeps a builder's slots from this PC's runs, read from the markers `gate.exe`'s runs hold open and from the box
//! slots cache: the measuring run that holds the builder, the runs that wait behind it or behind a drain, and the
//! builder's own slots. It is a reader: it makes, writes and deletes nothing.

use std::fs;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use proc_table::ProcessTree;
use serde_json::Value;

use crate::model::{Behind, BuilderHold, CwdReader, Generation, HeldBackRun, StateInputs};
use crate::state::iso_utc;
use crate::v1::{self, BoxSlotHolder, BoxSlotsRecord};

#[cfg(windows)]
const FILE_SHARE_READ: u32 = 0x1;
#[cfg(windows)]
const FILE_SHARE_WRITE: u32 = 0x2;
#[cfg(windows)]
const FILE_SHARE_DELETE: u32 = 0x4;
/// `FILE_FLAG_OPEN_REPARSE_POINT`: a link is opened as itself.
#[cfg(windows)]
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
/// `ERROR_SHARING_VIOLATION`: another open does not share what this one asks for.
#[cfg(windows)]
const SHARING_VIOLATION: i32 = 32;
/// `ERROR_LOCK_VIOLATION`: another process has locked a part of the file.
#[cfg(windows)]
const LOCK_VIOLATION: i32 = 33;

/// What one builder's markers and its box slots cache say.
#[derive(Default)]
pub(crate) struct PoolHolds {
    /// The measuring run that holds the builder.
    pub hold: Option<BuilderHold>,
    /// The runs waiting behind a hold or a drain, oldest first.
    pub held_back: Vec<HeldBackRun>,
    /// The builder's own slots.
    pub box_slots: Option<BoxSlotsRecord>,
}

/// Where the builders' markers and caches are read from, and what a waiting run's row is filled from.
pub(crate) struct Holds<'a> {
    /// `gate.exe`'s state root; `None` when no marker and no cache is read.
    root: Option<&'a Path>,
    processes: &'a ProcessTree,
    cwds: &'a dyn CwdReader,
}

impl<'a> Holds<'a> {
    /// The reader of the markers and caches under `state_dir`. It reads none for [`Generation::PowerShell`], whose gate
    /// writes none, nor under a test prefix, which names no marker.
    pub(crate) fn new(inputs: &StateInputs, state_dir: &'a Path, processes: &'a ProcessTree, cwds: &'a dyn CwdReader) -> Self {
        let read = matches!(inputs.generation, Generation::V1) && inputs.slot_prefix.is_empty();
        Self {
            root: read.then_some(state_dir),
            processes,
            cwds,
        }
    }

    /// What the markers and the cache of the builder whose id is `id` say, `None` for `host`.
    pub(crate) fn of(&self, id: Option<&str>) -> PoolHolds {
        let Some(root) = self.root else {
            return PoolHolds::default();
        };
        let box_slots = fs::read(v1::box_slots_path(root, id)).ok().and_then(|bytes| v1::box_slots(&bytes).ok());
        PoolHolds {
            hold: hold(&v1::measuring_marker_dir(root, id), box_slots.as_ref()),
            held_back: self.held_back(root, id),
            box_slots,
        }
    }

    /// The runs whose hold-wait or drain marker for the builder `id` is live, oldest marker first, then by pid.
    fn held_back(&self, root: &Path, id: Option<&str>) -> Vec<HeldBackRun> {
        let folders = [
            (Behind::Hold, v1::hold_wait_marker_dir(root, id)),
            (Behind::Drain, v1::drain_marker_dir(root, id)),
        ];
        let mut waiting: Vec<(Behind, Marker)> = folders
            .into_iter()
            .flat_map(|(behind, folder)| live_markers(&folder).into_iter().map(move |marker| (behind, marker)))
            .collect();
        waiting.sort_by(|(_, a), (_, b)| a.age_order().cmp(&b.age_order()));
        waiting
            .into_iter()
            .map(|(behind, marker)| HeldBackRun {
                pid: marker.pid,
                behind,
                since: marker.since,
                cwd: self.cwds.current_dir(marker.pid),
                command_line: self.processes.get(marker.pid).and_then(|process| process.command_line.clone()),
            })
            .collect()
    }
}

/// A live marker, a file a run holds open.
struct Marker {
    path: PathBuf,
    /// The pid of the run's gate.
    pid: u32,
    /// The run's drain session.
    session: String,
    /// The file's last write, ISO 8601 UTC with seven fractional digits; `None` when it could not be read.
    since: Option<String>,
}

impl Marker {
    /// The marker at `path`, or `None` for a file whose name is no marker's and for a marker no run holds.
    fn live(path: PathBuf) -> Option<Self> {
        let (pid, session) = marker_name(path.file_name()?.to_str()?)?;
        if !is_held(&path) {
            return None;
        }
        Some(Self {
            pid,
            session: session.to_owned(),
            since: last_write(&path),
            path,
        })
    }

    /// The marker's place among others: the oldest first, one of unknown age last, then by pid.
    fn age_order(&self) -> (bool, Option<&str>, u32) {
        (self.since.is_none(), self.since.as_deref(), self.pid)
    }
}

/// The hold of the oldest live measuring marker in `folder`, `admitted` when the builder's box slots cache `box_slots`
/// says its session got the builder.
fn hold(folder: &Path, box_slots: Option<&BoxSlotsRecord>) -> Option<BuilderHold> {
    let marker = live_markers(folder).into_iter().min_by(|a, b| a.age_order().cmp(&b.age_order()))?;
    let run = marker_run(&marker.path);
    let said = |key: &str| run.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(BuilderHold {
        pid: marker.pid,
        repo: said("repo"),
        command: said("command"),
        admitted: box_slots.and_then(|slots| admitted(slots, &marker.session)),
        since: marker.since,
    })
}

/// When the critical run of `session` got the builder, as its box slots cache says; `None` when the cache has no critical
/// holder of that session or the run still waits for the builder.
fn admitted(box_slots: &BoxSlotsRecord, session: &str) -> Option<String> {
    box_slots.holders.iter().find_map(|holder| match holder {
        BoxSlotHolder::Session {
            session: held_by,
            critical: true,
            admitted,
            ..
        } if held_by == session => admitted.clone(),
        _ => None,
    })
}

/// The live markers in `folder`, in no order; none when the folder is missing or cannot be listed.
fn live_markers(folder: &Path) -> Vec<Marker> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    entries.flatten().filter_map(|entry| Marker::live(entry.path())).collect()
}

/// The pid and the session of a marker's name, `<pid>-<session>`; `None` for any other name.
fn marker_name(name: &str) -> Option<(u32, &str)> {
    let (pid, session) = name.split_once('-')?;
    if session.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((pid.parse().ok()?, session))
}

/// The JSON a measuring marker holds, read through an open that shares everything, as its holder's own access needs;
/// null for a text that is not JSON or cannot be read.
fn marker_run(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// When the file at `path` was last written, a link's own time for a link.
fn last_write(path: &Path) -> Option<String> {
    let written = fs::symlink_metadata(path).ok()?.modified().ok()?;
    Timestamp::try_from(written).ok().map(iso_utc)
}

/// Whether a run holds the marker at `path` open: an open for reading and writing, which no holder shares, fails with a
/// sharing or lock violation. A file that opens is dead, and any other failure says nothing of a holder. The open shares
/// everything, deleting included, so a gate that removes the dead marker meanwhile still can.
#[cfg(windows)]
fn is_held(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt as _;
    let refused = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(path)
        .err();
    matches!(refused.and_then(|error| error.raw_os_error()), Some(SHARING_VIOLATION | LOCK_VIOLATION))
}

/// No marker is live off Windows, where no gate holds one.
#[cfg(not(windows))]
fn is_held(_path: &Path) -> bool {
    false
}
