//! `gate box prune --root <folder> [--keys <key>...]`: removes keys' work folders from a builder root, in one of two
//! modes. The age prune, without `--keys`, which a scheduled task on the builder runs every few hours, removes the work
//! folders no run has used for over 12 hours: a folder's last use is the newest last write of the folder, each tree's
//! `.git\FETCH_HEAD` (every run fetches into each tree it checks out), the key's records and its lock. After its age
//! pass, its cap pass removes each work folder the age pass kept whose files total over [`FOLDER_CAP`] and that no run
//! holds, whatever its last use, as the age pass removes one: a folder in daily use is never idle, and its build
//! outputs grow without end. A folder whose lock the age pass found held is not measured. Then the age prune keeps the
//! root's volume from filling: while its free space is under the low mark of the volume's floor
//! ([`gate_wire::floor_marks`]), it removes the work folders the cap pass kept that no run holds, least recent use
//! first, one at a time, until the free space is at the high mark. The keyed prune removes the keys it is given,
//! whatever their last use, and no other: the PC names the keys of worktrees it found gone.
//! Either way a key's work folder `<root>\work\<key>` goes only with its lock `<root>\work\<key>.lock` held, so no run
//! is using it and none can start in it meanwhile (one that tries waits for the lock, and is refused
//! busy, status 75, only when it is still held once the wait is over); a key whose lock is held is kept.
//! The folder's layout record is marked changing and its other records removed first, then the folder is renamed into
//! `<root>\pruned` under the lock, so no run ever sees it half removed, and its layout and index records go once it is
//! there; a rename that fails leaves the layout marked changing, so the next run clears the folder whole. The folder is
//! removed from `pruned` after the lock is let go; what a removal leaves there the next sweep takes. A key with no
//! folder has its records removed.
//! The keyed prune also deletes the key's refs `refs/gate/<key>`, `refs/gate-bridge/<key>`, `refs/gate-back/<key>`,
//! `refs/gate-base/<key>` and `refs/gate-head/<key>`, themselves and never what a symbolic one points to, in every bare
//! repository `<root>\<name>.git`: still under the lock, once the folder is out of `work` or found absent. A key whose
//! folder could not be renamed aside keeps them, and so does every key of a root another account may write in
//! ([`gate_win32::check_work_root`]), where no git runs. The age prune never deletes a ref: a worktree still alive may
//! have pushed one just before the lock was taken. A lock the keyed prune made for a key is deleted as it is let go, so
//! a key the builder never had leaves nothing behind.
//! Nothing after the root is opened is looked up by path but a bare repository, which git is given by its path: the
//! root, `work` and `pruned` are opened as themselves and held for the whole sweep, and every name in them is opened
//! beneath its folder's handle as itself, never followed. A bare repository is opened as itself for reading and listing,
//! sharing no deletion, and held while git deletes its refs, so no one can rename it and swap a link in where it was. A
//! link where the root, `work`, `pruned` or a work folder goes is refused; a link named as a bare repository, or a
//! `.git` folder without `HEAD`, `objects` and `refs`, is skipped; and a link inside a folder is removed as itself.
//! Both modes first read the builder's drain barrier, read only ([`drain::barrier_stands`]), and the keyed prune reads
//! it again before each key: while it stands, the age prune touches nothing and the keyed prune keeps each key left. A
//! barrier that cannot be read fails the prune. A critical claim that stands ([`slots::critical_stands`]), a measuring
//! run having the builder, is read beside the barrier each time and holds the prune back the same way. Once its sweep
//! is done, the age prune runs `git gc --auto` in each bare
//! repository, one at a time in name order, since the preflight has turned off the gc a push to one would start: only in a root
//! [`gate_win32::check_work_root`] passes, and each only while neither the barrier nor a critical claim, read again before it, stands. A gc
//! that fails is said and the next goes on.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gate_args::BoxSeams;
use gate_router::escaped;
use gate_win32::{DiskSpace, Make, Share};
use gate_wire::floor::FOLDER_CAP;
use gate_wire::{GIB, LAYOUT_CHANGING, floor_marks, is_drive_path, is_key};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES,
};

use crate::answer::{FAILED_STATUS, USAGE_STATUS};
use crate::boxside::forward::{ClientGone, OutputLock};
use crate::boxside::preflight::{Git, GitClass, GitFailure, GitOutput, GitStep, Pipe, Shared, Streams, is_folder_itself, written_beneath};
use crate::boxside::run::{FILE_FLAG_OPEN_REPARSE_POINT, LOCK_VIOLATION, SHARING_VIOLATION};
use crate::boxside::{drain, slots, stamping};
use crate::console::Console;

/// How long a work folder goes unused before a sweep removes it.
const IDLE_AGE: Duration = Duration::from_hours(12);
/// The extensions of the files beside a work folder `<key>` named `<key>.<extension>`: its lock and its records.
const KEY_FILES: [&str; 11] = [
    "lock",
    "warm",
    "layout",
    "inputs",
    "sent-build",
    "tools",
    "packages",
    "index",
    "ceiling",
    "command",
    "ran",
];
/// The records a sweep removes before it renames the work folder aside, in the order the box clears them; `ceiling` is
/// a command's ceiling reading a box that was ended hard left, `command` the interrupted-command record, cleared like
/// the others, and `ran` the record of a command started there.
const RECORDS_BEFORE: [&str; 8] = ["warm", "ran", "packages", "tools", "inputs", "sent-build", "ceiling", "command"];
/// The access a sweep looks at a work folder with before it knows the folder is idle: its attributes, and its listing
/// for the trees in it. No open's sharing refuses the first, and any open that shares reading allows the second, so a
/// folder in use, held without delete sharing, is looked at without a failure.
const LOOK_ACCESS: u32 = FILE_READ_ATTRIBUTES | FILE_LIST_DIRECTORY;
/// The records a sweep removes once the work folder is renamed aside: the layout, marked changing until then, and the
/// index. The lock stays.
const RECORDS_AFTER: [&str; 2] = ["layout", "index"];
/// The seconds in an hour, as the idle time is said.
const HOUR_SECONDS: u64 = 3600;
/// The access a sweep holds a key's lock with: enough to keep every run, which opens it for reading and writing sharing
/// nothing, and every other sweep, which asks for `DELETE` sharing no deletion, out while it is held.
const LOCK_ACCESS: u32 = FILE_GENERIC_READ | DELETE;
/// The kinds of a key's refs in a bare repository, each `refs/<kind>/<key>`: the PC's snapshot, its bridge, the box's
/// back commit, and the PC's default branch and `HEAD`.
const REF_KINDS: [&str; 5] = ["gate", "gate-bridge", "gate-back", "gate-base", "gate-head"];
/// The git step that deletes a key's refs in one bare repository, as its lines and `--test-box-git-limit` name it.
const REFS_STEP: &str = "update-ref";
/// The git step that collects one bare repository after the age prune's sweep, as `--test-box-git-limit` names it.
const GC_STEP: &str = "gc";

/// Prunes the root `root`, after what an earlier sweep left in `<root>\pruned`: without `keys`, the work folders no
/// run has used for over [`IDLE_AGE`] before `now` ([`aged`]); with them, those keys alone ([`named`]). The exit
/// status: [`USAGE_STATUS`] for a root that is not an absolute path on a drive or a key that is no key, before anything
/// is opened; [`FAILED_STATUS`] when the root, the work folders or the `pruned` folder could not be opened or listed,
/// or one of them is not a plain folder, or the drain barrier could not be read; else each mode's own. The barrier is
/// judged at the time `seams` give, and the keyed prune's check of the root walks the folders above it up to the
/// suite's walk stop, when `seams` give one.
pub(crate) fn prune(root: &Path, keys: &[String], seams: &BoxSeams, now: SystemTime, console: &mut Console) -> u32 {
    // The parse takes keys alone; this guards the names the sweep opens beneath `work` all the same.
    if let Some(word) = keys.iter().find(|key| !is_key(key)) {
        stamping::err(console, &format!("gate: box prune --keys holds a word that is not a key: {word:?}"));
        return u32::from(USAGE_STATUS);
    }
    let Some(text) = root.to_str().filter(|text| is_drive_path(text)) else {
        stamping::err(
            console,
            &format!("gate: box prune --root is not an absolute path on a drive: {:?}", root.to_string_lossy()),
        );
        return u32::from(USAGE_STATUS);
    };
    let root = text.trim_end_matches(['\\', '/']);
    let swept = if keys.is_empty() {
        aged(root, now, seams, console)
    } else {
        named(root, keys, seams, now, console)
    };
    match swept {
        Ok(status) => status,
        Err(line) => {
            stamping::err(console, &line);
            u32::from(FAILED_STATUS)
        }
    }
}

/// The age prune of the root `root`, the space of its volume read as [`space_read`] reads it and the size of each work
/// folder as [`size_read`] does ([`aged_with`]).
fn aged(root: &str, now: SystemTime, seams: &BoxSeams, console: &mut Console) -> Result<u32, String> {
    let reads = Reads {
        space: &space_read,
        size: &size_read,
    };
    aged_with(root, now, seams, &reads, console)
}

/// The age prune of the root `root`, given without a trailing separator: removes the work folders idle at `now`, and
/// the records of a key whose folder is gone, then those of the cap pass ([`Sweep::cap_removed`]), the size of each
/// folder read by `reads`, then those of the floor pass ([`Sweep::floor_removed`]), the space of the root's volume read
/// by `reads`; says each folder removed and how many, with a line on stderr for each key kept for a failure, then runs
/// gc in each bare repository ([`Gc::bares_collected`]), and gives 0. Under a standing drain barrier or a critical claim ([`barred`]), judged at
/// the time `seams` give, it says so and touches nothing. Else the line saying why the sweep ended, or the barrier could not be
/// read. A root or work folder that is not there holds nothing to remove.
fn aged_with(root: &str, now: SystemTime, seams: &BoxSeams, reads: &Reads<'_>, console: &mut Console) -> Result<u32, String> {
    if let Some(why) = barred(root, seams)? {
        stamping::out(console, &format!("gate: remote prune skipped: {why}"));
        return Ok(0);
    }
    let Some(sweep) = Sweep::opened(root, now, Mode::Aged, console)? else {
        stamping::out(console, "gate: remote prune removed 0 of 0 work folders");
        return Ok(0);
    };
    let listed = listed(&sweep.work).map_err(|error| cannot_list(Path::new(&sweep.work_path), &error))?;
    let mut removed = 0;
    // The cap pass takes the keys the age pass kept, each marked held when a run held its lock; one it failed has said
    // its line once.
    let mut left = Vec::new();
    for key in &listed.keys {
        match sweep.aged_key(key, console) {
            Pruned::Removed(_) => removed += 1,
            Pruned::Failed => {}
            Pruned::Held => left.push((key.as_str(), true)),
            Pruned::Kept => left.push((key.as_str(), false)),
        }
    }
    // The floor pass takes the keys the cap pass kept, so a folder it removed is neither taken nor counted again.
    let (capped, left) = sweep.cap_removed(&left, reads.size, console);
    removed += capped;
    removed += sweep.floor_removed(&left, reads.space, console);
    stamping::out(
        console,
        &format!("gate: remote prune removed {removed} of {} work folders", listed.folders),
    );
    // The gc holds only the root: `work` and `pruned` are let go once the sweep is done.
    let Sweep {
        root: swept,
        root_folder,
        work,
        pruned,
        git,
        ..
    } = sweep;
    drop((work, pruned));
    let gc = Gc {
        root: &swept,
        root_folder: &root_folder,
        git: &git,
        seams,
    };
    gc.bares_collected(console)?;
    Ok(0)
}

/// The reader of the space of the volume holding a root, given without a trailing separator, which a test replaces.
type SpaceRead<'a> = dyn Fn(&str) -> io::Result<DiskSpace> + 'a;

/// The reader of the size of a key's work folder, given the key and the folder held open for listing as itself, which a
/// test replaces.
type SizeRead<'a> = dyn Fn(&str, &File) -> io::Result<u64> + 'a;

/// What the age prune reads beyond its root, which a test replaces: the space of the root's volume, and the size of a
/// work folder.
struct Reads<'a> {
    space: &'a SpaceRead<'a>,
    size: &'a SizeRead<'a>,
}

/// The size of the key `key`'s work folder `folder`, held open for listing as itself ([`folder_bytes`]); in a build with
/// the test seams, `GATE_BOX_TEST_FOLDER_BYTES` gives the size of each key it names in place of the folder's own.
fn size_read(key: &str, folder: &File) -> io::Result<u64> {
    // Set by the suite's cap cases in tests/suite/boxside/prune.rs.
    #[cfg(feature = "test-seams")]
    if let Some(bytes) = seam_folder_bytes(key)? {
        return Ok(bytes);
    }
    #[cfg(not(feature = "test-seams"))]
    let _ = key;
    folder_bytes(folder)
}

/// The bytes `GATE_BOX_TEST_FOLDER_BYTES`, a comma list of `<key>=<bytes>`, gives for the key `key`; `None` when it is
/// not set or does not name the key. Else that it is no such list.
#[cfg(feature = "test-seams")]
fn seam_folder_bytes(key: &str) -> io::Result<Option<u64>> {
    const NAME: &str = "GATE_BOX_TEST_FOLDER_BYTES";
    let Some(value) = std::env::var_os(NAME) else {
        return Ok(None);
    };
    let invalid = || io::Error::new(ErrorKind::InvalidInput, format!("{NAME} is not a list of key=bytes pairs"));
    for pair in value.to_str().ok_or_else(invalid)?.split(',') {
        let (named, bytes) = pair.split_once('=').ok_or_else(invalid)?;
        if named.trim() == key {
            return bytes.trim().parse().map(Some).map_err(|_| invalid());
        }
    }
    Ok(None)
}

/// The sum of the sizes of the files beneath the folder `folder`, held open for listing as itself, each size and kind
/// taken from its folder's listing ([`gate_win32::entries_beneath`]), so no file is opened. A link or a junction is
/// neither counted nor entered. The walk is depth first, holding open only the folders on its current path, each
/// opened beneath its parent's handle as itself; a folder beneath that cannot be opened or listed is skipped. Else why
/// `folder` itself cannot be listed.
fn folder_bytes(folder: &File) -> io::Result<u64> {
    let mut total: u64 = 0;
    // `held[n]` is the folder whose listing is `pending[n + 1]`; `pending[0]` is `folder`'s own.
    let mut pending = vec![gate_win32::entries_beneath(folder)?.into_iter()];
    let mut held: Vec<File> = Vec::new();
    while let Some(entries) = pending.last_mut() {
        let Some(entry) = entries.next() else {
            pending.pop();
            held.pop();
            continue;
        };
        if entry.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        if entry.attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            total = total.saturating_add(entry.size);
        } else if let Some((beneath, listing)) = listed_folder(held.last().unwrap_or(folder), &entry.name) {
            held.push(beneath);
            pending.push(listing.into_iter());
        }
    }
    Ok(total)
}

/// The folder `name` in the held folder `parent`, opened beneath it as itself for listing, and its listing; `None`
/// when it cannot be opened or listed, or is no folder of its own.
fn listed_folder(parent: &File, name: &OsStr) -> Option<(File, Vec<gate_win32::ListedEntry>)> {
    let folder = gate_win32::open_beneath_as(parent, name.to_str()?, LOOK_ACCESS, Share::All, Make::Open).ok()?;
    if !is_folder_itself(&folder).ok()? {
        return None;
    }
    let listing = gate_win32::entries_beneath(&folder).ok()?;
    Some((folder, listing))
}

/// The reads of the space of a volume this process has made, which pick the value of a sequence the free-space seam
/// gives.
#[cfg(feature = "test-seams")]
static SPACE_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The space of the volume holding the root `root`, given without a trailing separator ([`gate_win32::disk_space`]);
/// in a build with the test seams, the free bytes `GATE_BOX_TEST_FREE_BYTES` and the volume's size
/// `GATE_BOX_TEST_TOTAL_BYTES` give each in place of the volume's own when set. The free bytes may be a comma list: the
/// process's first read takes the first, each read after it the next, and every read past its end the last.
pub(crate) fn space_read(root: &str) -> io::Result<DiskSpace> {
    let named = root_name(root);
    // Set by the suite's floor cases in tests/suite/boxside/prune.rs.
    #[cfg(feature = "test-seams")]
    {
        let read = SPACE_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (free, total) = (seam_bytes("GATE_BOX_TEST_FREE_BYTES", read)?, seam_bytes("GATE_BOX_TEST_TOTAL_BYTES", 0)?);
        if let (Some(free_to_caller), Some(total)) = (free, total) {
            return Ok(DiskSpace { free_to_caller, total });
        }
        if free.is_some() || total.is_some() {
            let read = gate_win32::disk_space(Path::new(&named))?;
            return Ok(DiskSpace {
                free_to_caller: free.unwrap_or(read.free_to_caller),
                total: total.unwrap_or(read.total),
            });
        }
    }
    gate_win32::disk_space(Path::new(&named))
}

/// The count of bytes the environment variable `name` holds for the read `read`, the counts of a comma list taken in
/// turn and the last past its end; `None` when it is not set. Else that it is no count.
#[cfg(feature = "test-seams")]
fn seam_bytes(name: &str, read: usize) -> io::Result<Option<u64>> {
    let Some(value) = std::env::var_os(name) else {
        return Ok(None);
    };
    let counts: Vec<&str> = value.to_str().map_or_default(|text| text.split(',').collect());
    counts
        .get(read)
        .or(counts.last())
        .and_then(|count| count.trim().parse().ok())
        .map(Some)
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("{name} is not a count of bytes")))
}

/// The age prune's gc of the bare repositories of a root, once its sweep is done: the root, without a trailing
/// separator, and its handle, held for the whole gc; git; and the seams the drain barrier and the root's check take.
struct Gc<'a> {
    root: &'a str,
    root_folder: &'a File,
    git: &'a Git,
    seams: &'a BoxSeams,
}

/// How one bare repository's gc ended.
enum Collected {
    /// It ran to its end with status 0, or the bare was skipped.
    Done,
    /// It failed, for this reason.
    Failed(String),
    /// The client is gone: no further gc starts.
    ClientGone,
}

impl Gc<'_> {
    /// Runs `git gc --auto` in each bare repository of the root ([`held_bare`]), one at a time in name order, each held
    /// while its gc runs ([`Gc::collected`]), once the root passes [`gate_win32::check_work_root`], whose hold lasts the
    /// whole gc, and each only while the drain barrier does not stand. A gc that fails, a bare that cannot be opened, a
    /// root that cannot be listed and a root the check refuses are each a line on stdout, and the next bare goes on; a
    /// standing barrier is a line that ends the gc, and so is a gone client, with none. Whether a standing barrier ended
    /// it; else the line saying the barrier could not be read.
    fn bares_collected(&self, console: &mut Console) -> Result<bool, String> {
        let names = match self.bare_names() {
            Ok(names) if names.is_empty() => return Ok(false),
            Ok(names) => names,
            Err(error) => {
                stamping::out(console, &gc_failed(self.root, &error.to_string()));
                return Ok(false);
            }
        };
        let checked = gate_win32::check_work_root(Path::new(&root_name(self.root)), self.seams.root_walk_stop.as_deref());
        if let Err(why) = &checked {
            stamping::out(console, &gc_failed(self.root, &why.to_string()));
            return Ok(false);
        }
        for name in names {
            if let Some(why) = barred(self.root, self.seams)? {
                stamping::out(console, &format!("gate: remote prune gc stopped: {why}"));
                return Ok(true);
            }
            match self.collected(&name, console) {
                Collected::Done => {}
                Collected::Failed(why) => stamping::out(console, &gc_failed(&name, &why)),
                Collected::ClientGone => break,
            }
        }
        drop(checked);
        Ok(false)
    }

    /// The names in the root that name a bare repository ([`is_bare_name`]), in name order; else why the root cannot be
    /// listed.
    fn bare_names(&self) -> io::Result<Vec<String>> {
        let mut names: Vec<String> = gate_win32::names_beneath(self.root_folder)?
            .into_iter()
            .filter_map(|name| name.into_string().ok())
            .filter(|name| is_bare_name(name))
            .collect();
        names.sort();
        Ok(names)
    }

    /// Runs `git gc --auto` in the bare repository `<root>\<name>` when it is a whole one, held while it runs, and never
    /// detached, as a long write of the shared bare repository a gone client does not cut short
    /// ([`GitClass::LongBare`]). A failure names git's last line on stderr, which names its failure, or why it did not
    /// run to its end.
    fn collected(&self, name: &str, console: &mut Console) -> Collected {
        let held = match held_bare(self.root_folder, name) {
            Ok(Some(held)) => held,
            Ok(None) => return Collected::Done,
            Err(error) => return Collected::Failed(error.to_string()),
        };
        let git_dir = format!(r"--git-dir={}\{name}", self.root);
        let streams = Streams {
            stdout: Pipe::Discard,
            stderr: Pipe::Read,
            feed: None,
        };
        let step = GitStep {
            name: GC_STEP,
            class: GitClass::LongBare,
        };
        let (lock, gone) = (OutputLock::default(), ClientGone::default());
        let args = [git_dir.as_str(), "-c", "gc.autoDetach=false", "gc", "--auto"];
        let ran = self.git.run(&args, step, &streams, Shared::alone(&lock, &gone), console);
        drop(held);
        match ran {
            Ok(GitOutput { code: 0, .. }) => Collected::Done,
            Ok(ran) => {
                let stderr = String::from_utf8_lossy(&ran.stderr);
                let said = stderr.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or_default();
                Collected::Failed(if said.is_empty() {
                    format!("git exited with status {}", ran.code)
                } else {
                    said.to_owned()
                })
            }
            Err(GitFailure::NotStarted(why) | GitFailure::Failed(why)) => Collected::Failed(why),
            Err(GitFailure::ClientGone) => Collected::ClientGone,
        }
    }
}

/// Why no prune may touch the root `root`, given without a trailing separator, at the time `seams` give: the drain
/// barrier stands ([`drain::barrier_stands`]), or a measuring run has the builder ([`slots::critical_stands`]); `None`
/// when it may. Both are only read. Else the line saying the prune failed for why one could not be.
fn barred(root: &str, seams: &BoxSeams) -> Result<Option<&'static str>, String> {
    let root = root_name(root);
    let root = Path::new(&root);
    let failed = |why: String| format!("gate: remote prune failed: {why}");
    if drain::barrier_stands(root, seams).map_err(failed)? {
        return Ok(Some("the builder is drained"));
    }
    let measuring = slots::critical_stands(root, seams).map_err(failed)?;
    Ok(measuring.then_some("the builder is held for a measuring run"))
}

/// Says each key of `keys` kept, for `why` ([`barred`]).
fn kept_barred(keys: &[String], why: &str, console: &mut Console) {
    for key in keys {
        stamping::out(console, &format!("gate: remote kept {}: {why}", escaped(key)));
    }
}

/// The keyed prune of the root `root`, given without a trailing separator: removes each key of `keys` whatever its
/// last use, and no other, saying for each that it was pruned, kept as in use, or could not be pruned. Gives
/// [`FAILED_STATUS`] when a key could not be pruned, else 0; else the line saying why the sweep ended. A root that is
/// not there holds nothing of any key, unless its drive is not there either, which says nothing of them. A root
/// [`gate_win32::check_work_root`] refuses, with its walk above ending at the walk stop `seams` give, has its keys'
/// folders and records removed, but no git runs in it, so each key keeps its refs and could not be pruned. Under a
/// standing drain barrier, read before the sweep and before each key, each key left is kept.
fn named(root: &str, keys: &[String], seams: &BoxSeams, now: SystemTime, console: &mut Console) -> Result<u32, String> {
    if !drive_is_there(root) {
        for key in keys {
            stamping::err(console, &could_not_prune(key, "the root's drive is not there"));
        }
        return Ok(u32::from(FAILED_STATUS));
    }
    if let Some(why) = barred(root, seams)? {
        kept_barred(keys, why, console);
        return Ok(0);
    }
    let Some(mut sweep) = Sweep::opened(root, now, Mode::Named, console)? else {
        for key in keys {
            stamping::out(console, &gone_line(key));
        }
        return Ok(0);
    };
    // Held, when it passes, until every key is done, as the preflight holds the root it checked.
    let checked = gate_win32::check_work_root(Path::new(&root_name(root)), seams.root_walk_stop.as_deref());
    sweep.refused = checked.as_ref().err().map(ToString::to_string);
    let failed = sweep.named_keys(keys, seams, console)?;
    drop(checked);
    Ok(if failed { u32::from(FAILED_STATUS) } else { 0 })
}

/// The line saying the keyed prune removed what was left of the key `key`.
fn gone_line(key: &str) -> String {
    format!("gate: remote pruned {} (worktree gone)", escaped(key))
}

/// The name the system is given for the root `root`, given without a trailing separator: a drive's own root, such as
/// `C:`, with its separator, since `C:` alone names the current folder on that drive; any other root as it is.
fn root_name(root: &str) -> String {
    if root.ends_with(':') { format!(r"{root}\") } else { root.to_owned() }
}

/// The root `root` opened as itself, held so no one can rename or remove it; `None` when it is not there. Else the line
/// saying it cannot be opened, or is a link, a junction or not a folder.
fn opened_root(root: &str) -> Result<Option<File>, String> {
    let named = root_name(root);
    let opened = OpenOptions::new()
        .read(true)
        .share_mode(Share::NoDelete.mode())
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&named);
    let path = Path::new(&named);
    match opened {
        Ok(folder) if is_folder_itself(&folder).map_err(|error| cannot_list(path, &error))? => Ok(Some(folder)),
        Ok(_) => Err(not_plain(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(cannot_list(path, &error)),
    }
}

/// The folder `name` of the held root `root`, at `path`, opened as itself (or made, as `make` says) and held so no one
/// can rename or remove it; `None` when it is not there. Else the line saying it cannot be opened, or is a link, a
/// junction or not a folder.
fn folder_beneath(root: &File, name: &str, path: &Path, make: Make) -> Result<Option<File>, String> {
    match gate_win32::open_beneath_as(root, name, FILE_GENERIC_READ, Share::NoDelete, make) {
        Ok(folder) if is_folder_itself(&folder).map_err(|error| cannot_list(path, &error))? => Ok(Some(folder)),
        Ok(_) => Err(not_plain(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(cannot_list(path, &error)),
    }
}

/// Removes each entry an earlier sweep left in the held `pruned` folder at `path`, each opened beneath it as itself and
/// removed through its handle, a line on stderr for each that cannot be removed; else the line saying the folder cannot
/// be listed, which ends the sweep.
fn leftovers_removed(pruned: &File, path: &Path, console: &mut Console) -> Result<(), String> {
    let names = gate_win32::names_beneath(pruned).map_err(|error| cannot_list(path, &error))?;
    for name in names {
        let shown = path.join(&name);
        let Some(name) = name.to_str() else {
            let error = io::Error::new(ErrorKind::InvalidData, "its name is not valid Unicode");
            stamping::err(console, &could_not_remove_pruned(&shown, &error));
            continue;
        };
        if let Err(error) = removed_beneath(pruned, name) {
            stamping::err(console, &could_not_remove_pruned(&shown, &error));
        }
    }
    Ok(())
}

/// Removes the entry `name` of the held folder `folder`, opened beneath it as itself, and a folder of its own with
/// everything in it, through its handle ([`gate_win32::delete_tree_opened`]); nothing when nothing has the name.
fn removed_beneath(folder: &File, name: &str) -> io::Result<()> {
    match gate_win32::open_beneath_as(folder, name, DELETE | FILE_READ_ATTRIBUTES, Share::NoDelete, Make::Open) {
        Ok(entry) => gate_win32::delete_tree_opened(&entry),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// How a sweep prunes a key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The age prune: an idle folder alone, and the lock kept.
    Aged,
    /// The age prune's floor pass: a folder whatever its last use, and the lock kept.
    Floor,
    /// The age prune's cap pass: a folder over [`FOLDER_CAP`] whatever its last use, and the lock kept.
    Cap,
    /// The keyed prune: whatever the folder's last use, the lock it made removed, and the key's refs deleted.
    Named,
}

/// One sweep: the root, its path without a trailing separator, and its work folder and `pruned` folder, with their
/// paths for its lines, each held until the sweep is done so no one can rename or remove it meanwhile; the time it
/// judges by; why the root may not have git run in it, when the keyed prune's check of it refused it; git, for the
/// refs; and the keys whose lock this sweep made, which the floor pass's order does not count as a use.
struct Sweep {
    root: String,
    root_folder: File,
    work: File,
    work_path: String,
    pruned: File,
    pruned_path: PathBuf,
    now: SystemTime,
    refused: Option<String>,
    git: Git,
    made_locks: RefCell<Vec<String>>,
}

/// A key's lock as a sweep holds it, and its last write from before the sweep took it, `None` for one the sweep made.
struct KeyLock {
    file: File,
    written: Option<SystemTime>,
}

/// What became of one key of a sweep.
enum Pruned {
    /// Its lock taken, its work folder and records removed, and in the keyed prune its refs: the folder renamed aside,
    /// idle as long as given in the age prune, or there was none.
    Removed(Option<Duration>),
    /// A run or another sweep holds its lock.
    Held,
    /// The age prune keeps it: its folder is not idle, or it has none, its records alone removed.
    Kept,
    /// It could not be pruned, as a line on stderr said.
    Failed,
}

/// What a sweep found of a key's work folder, its lock held.
enum Found {
    /// No folder: its records are removed.
    Missing,
    /// A folder the age prune finds not idle, left as it is.
    Fresh,
    /// The folder, renamed aside.
    Aside(Aside),
}

/// What the work folder holds: each key, named by a folder or by a file beside one, sorted without regard to case; and
/// how many of the keys' entries are plain folders.
struct Listed {
    keys: Vec<String>,
    folders: usize,
}

/// A work folder renamed aside: its handle, where it now is, how long it had been idle, which the keyed prune does not
/// judge, and the line saying a record that could not be removed once it was aside.
struct Aside {
    folder: File,
    path: PathBuf,
    idle: Option<Duration>,
    left: Option<String>,
}

impl Sweep {
    /// The sweep of the root `root`, given without a trailing separator, at `now`, for the prune `mode` names: the
    /// root, `pruned` (made when missing, and what an earlier sweep left in it removed) and `work` held; the keyed prune
    /// makes a missing `work`, so each key's lock is taken there as a run takes it. `None` when the root, or for the age
    /// prune `work`, is not there. Else the line saying why the sweep ended.
    fn opened(root: &str, now: SystemTime, mode: Mode, console: &mut Console) -> Result<Option<Sweep>, String> {
        let Some(root_folder) = opened_root(root)? else {
            return Ok(None);
        };
        let pruned_path = PathBuf::from(format!(r"{root}\pruned"));
        let pruned = folder_beneath(&root_folder, "pruned", &pruned_path, Make::Folder)?
            .ok_or_else(|| cannot_list(&pruned_path, &io::Error::from(ErrorKind::NotFound)))?;
        leftovers_removed(&pruned, &pruned_path, console)?;
        let work_path = format!(r"{root}\work");
        let make = if mode == Mode::Named { Make::Folder } else { Make::Open };
        let Some(work) = folder_beneath(&root_folder, "work", Path::new(&work_path), make)? else {
            return Ok(None);
        };
        Ok(Some(Sweep {
            root: root.to_owned(),
            root_folder,
            work,
            work_path,
            pruned,
            pruned_path,
            now,
            refused: None,
            git: Git::find(),
            made_locks: RefCell::default(),
        }))
    }

    /// The age prune of the key `key` ([`Sweep::pruned_key`]), saying the folder removed and how long it was idle;
    /// what became of the key.
    fn aged_key(&self, key: &str, console: &mut Console) -> Pruned {
        let pruned = self.pruned_key(key, Mode::Aged, console);
        if let Pruned::Removed(Some(idle)) = pruned {
            let hours = idle.as_secs() / HOUR_SECONDS;
            stamping::out(console, &format!("gate: remote pruned {}: idle {hours} h", escaped(key)));
        }
        pruned
    }

    /// The age prune's cap pass over the keys `left` after its age pass, each marked held when a run held its lock then:
    /// removes each work folder whose files total over [`FOLDER_CAP`], its size read by `size` ([`Sweep::size_said`]),
    /// when no run holds its key's lock ([`Mode::Cap`]), whatever its last use, saying each removed with its size in
    /// whole GiB. A key marked held is kept unmeasured. How many it removed, and the keys it kept, a key that failed left
    /// out as the age pass leaves it out, for it has said its line.
    fn cap_removed<'k>(&self, left: &[(&'k str, bool)], size: &SizeRead<'_>, console: &mut Console) -> (usize, Vec<&'k str>) {
        let (mut removed, mut kept) = (0, Vec::new());
        for &(key, held) in left {
            let measured = if held { None } else { self.size_said(key, size, console) };
            let Some(bytes) = measured.filter(|bytes| *bytes > FOLDER_CAP) else {
                kept.push(key);
                continue;
            };
            match self.pruned_key(key, Mode::Cap, console) {
                Pruned::Removed(_) => {
                    removed += 1;
                    let (gib, cap) = (bytes / GIB, FOLDER_CAP / GIB);
                    stamping::out(
                        console,
                        &format!("gate: remote pruned {}: {gib} GiB, over the {cap} GiB cap", escaped(key)),
                    );
                }
                Pruned::Failed => {}
                Pruned::Held | Pruned::Kept => kept.push(key),
            }
        }
        (removed, kept)
    }

    /// The size of the key's work folder, opened beneath the work folder as itself for listing and read by `size`;
    /// `None` when it has no folder or it is no folder of its own, or once a line on stderr said it cannot be opened,
    /// looked at or read.
    fn size_said(&self, key: &str, size: &SizeRead<'_>, console: &mut Console) -> Option<u64> {
        let say = |error: &io::Error, console: &mut Console| {
            let why = escaped(&error.to_string());
            stamping::err(console, &format!("gate: remote could not size {}: {why}", escaped(key)));
        };
        let looked = match gate_win32::open_beneath_as(&self.work, key, LOOK_ACCESS, Share::All, Make::Open) {
            Ok(looked) => looked,
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            Err(error) => {
                say(&error, console);
                return None;
            }
        };
        match is_folder_itself(&looked) {
            Ok(true) => {}
            // A key whose folder is a link, a junction or a file failed the age pass, which said why.
            Ok(false) => return None,
            Err(error) => {
                say(&error, console);
                return None;
            }
        }
        size(key, &looked).inspect_err(|error| say(error, console)).ok()
    }

    /// The age prune's floor pass over the keys `left` after its age pass: while the free space of the root's volume,
    /// read by `space`, is under the low mark of the volume's floor ([`floor_marks`]), removes their work folders that
    /// no run holds, least recent use first ([`Sweep::floor_order`]), one at a time and the free space read again after
    /// each, until it is at the high mark ([`Sweep::floored`]). Says on stderr a free space that cannot be read, which
    /// ends the pass, or a floor not reached once no folder is left. How many it removed.
    fn floor_removed(&self, left: &[&str], space: &SpaceRead<'_>, console: &mut Console) -> usize {
        let Some(start) = self.space_said(space, console) else {
            return 0;
        };
        let marks = floor_marks(start.total);
        if start.free_to_caller >= marks.low {
            return 0;
        }
        let order = self.floor_order(left, console);
        let (removed, free) = self.floored(&order, space, start, console);
        if let Some(free) = free
            && free < marks.high
        {
            stamping::err(
                console,
                &format!("gate: remote prune could not reach the free-space floor: {} GiB free", free / GIB),
            );
        }
        removed
    }

    /// Removes the work folders of the keys `order` in turn ([`Mode::Floor`]), from the space `start` of the root's
    /// volume, until its free space is at the high mark of its floor, each removal said with the free space, in whole
    /// GiB, before it, the free space read by `space` again after each; a removal that freed nothing moves on to the
    /// next key, and a free space that cannot be read ends it. How many it removed, and the free space last read,
    /// `None` when that read failed.
    fn floored(&self, order: &[&str], space: &SpaceRead<'_>, start: DiskSpace, console: &mut Console) -> (usize, Option<u64>) {
        let high = floor_marks(start.total).high;
        let (mut removed, mut free) = (0, start.free_to_caller);
        for key in order {
            if free >= high {
                break;
            }
            if !matches!(self.pruned_key(key, Mode::Floor, console), Pruned::Removed(_)) {
                continue;
            }
            removed += 1;
            stamping::out(console, &format!("gate: remote pruned {}: {} GiB free", escaped(key), free / GIB));
            let Some(read) = self.space_said(space, console) else {
                return (removed, None);
            };
            free = read.free_to_caller;
        }
        (removed, Some(free))
    }

    /// The space of the root's volume, read by `space`; `None` once a line on stderr said it cannot be read.
    fn space_said(&self, space: &SpaceRead<'_>, console: &mut Console) -> Option<DiskSpace> {
        space(&self.root)
            .inspect_err(|error| {
                stamping::err(
                    console,
                    &format!(
                        "gate: remote could not read the free space of {}: {}",
                        escaped(&self.root),
                        escaped(&error.to_string())
                    ),
                );
            })
            .ok()
    }

    /// The keys of `keys` with a work folder whose last use can be read ([`Sweep::folder_last_use`]), least recent use
    /// first; a last use after the sweep's time is the most recent.
    fn floor_order<'k>(&self, keys: &[&'k str], console: &mut Console) -> Vec<&'k str> {
        let mut dated: Vec<(SystemTime, &str)> = Vec::new();
        for key in keys {
            // A key with no plain folder, or whose last use cannot be read, is left out of the floor pass: the age pass
            // said why it could not prune a folder it could not read, and an unreadable lock stamp is said here.
            if let Some(last_use) = self.folder_last_use(key, console) {
                dated.push((last_use, key));
            }
        }
        dated.sort_unstable();
        dated.into_iter().map(|(_, key)| key).collect()
    }

    /// The last use of the key's work folder, looked at as the age pass looks at it ([`Sweep::last_use`]), with its
    /// lock's last write, which a lock this sweep made does not count, as the age pass does not count it. `None` when it
    /// has no plain folder or any of it cannot be read; a lock whose last write cannot be read is a line on stderr.
    fn folder_last_use(&self, key: &str, console: &mut Console) -> Option<SystemTime> {
        let looked = gate_win32::open_beneath_as(&self.work, key, LOOK_ACCESS, Share::All, Make::Open).ok()?;
        if !is_folder_itself(&looked).ok()? {
            return None;
        }
        let lock_written = if self.made_locks.borrow().iter().any(|made| made == key) {
            None
        } else {
            match written(&self.work, &format!("{key}.lock")) {
                Ok(written) => written,
                Err(error) => {
                    let why = escaped(&error.to_string());
                    stamping::err(console, &format!("gate: remote could not read the lock of {}: {why}", escaped(key)));
                    return None;
                }
            }
        };
        self.last_use(key, &looked, lock_written).ok()
    }

    /// The keyed prune of each key of `keys` in turn ([`Sweep::pruned_key`]), each said as it ends, the drain barrier
    /// read before each at the time `seams` give: once it stands, each key left is kept. Whether a key could not be
    /// pruned; else the line saying the barrier could not be read.
    fn named_keys(&self, keys: &[String], seams: &BoxSeams, console: &mut Console) -> Result<bool, String> {
        let mut failed = false;
        for (at, key) in keys.iter().enumerate() {
            if let Some(why) = barred(&self.root, seams)? {
                kept_barred(keys.get(at..).unwrap_or_default(), why, console);
                break;
            }
            match self.pruned_key(key, Mode::Named, console) {
                Pruned::Removed(_) => stamping::out(console, &gone_line(key)),
                Pruned::Held => stamping::out(console, &format!("gate: remote kept {}: in use", escaped(key))),
                // The keyed prune judges no age, so it keeps a key only for a held lock or a failure.
                Pruned::Kept => {}
                Pruned::Failed => failed = true,
            }
        }
        Ok(failed)
    }

    /// Prunes the key `key` as `mode` says when no run holds its lock and, in the age prune, its work folder is idle:
    /// its folder renamed aside, its records removed, in the keyed prune its refs too, and the folder removed once the
    /// lock is let go. A failure is a line on stderr and keeps what is left.
    fn pruned_key(&self, key: &str, mode: Mode, console: &mut Console) -> Pruned {
        let lock = match self.lock(key, mode) {
            Ok(Some(lock)) => lock,
            Ok(None) => return Pruned::Held,
            Err(line) => {
                stamping::err(console, &line);
                return Pruned::Failed;
            }
        };
        let aside = match self.set_aside(key, lock.written, mode) {
            Ok(Found::Aside(aside)) => Some(aside),
            Ok(Found::Missing) if mode == Mode::Named => None,
            Ok(Found::Missing | Found::Fresh) => {
                self.let_go(key, lock, mode, console);
                return Pruned::Kept;
            }
            Err(line) => {
                self.let_go(key, lock, mode, console);
                stamping::err(console, &line);
                return Pruned::Failed;
            }
        };
        self.removed(key, lock, aside, mode, console)
    }

    /// With the key's lock `lock` held and its work folder `aside` renamed aside, or none there: in the keyed prune its
    /// refs deleted, then the lock let go and the folder removed. A folder that cannot be removed is a line on stderr,
    /// which the next sweep takes. A record left once the folder was aside is a line on stderr, and fails the key in the
    /// keyed prune; refs that cannot be deleted are the key's line saying why.
    fn removed(&self, key: &str, lock: KeyLock, aside: Option<Aside>, mode: Mode, console: &mut Console) -> Pruned {
        let named = mode == Mode::Named;
        // The age prune leaves every ref: a worktree still alive may have pushed one just before the lock was taken, and
        // its run's fetch would fail where a rebuilt folder alone does no harm. A gone worktree pushes nothing.
        // Under the lock and with the folder out of `work`, so a run that comes for the key waits, then finds neither.
        let refs = if named { self.refs_removed(key, console) } else { Ok(()) };
        self.let_go(key, lock, mode, console);
        let (idle, left) = match aside {
            Some(aside) => {
                if let Err(error) = gate_win32::delete_tree_opened(&aside.folder) {
                    stamping::err(console, &could_not_remove_pruned(&aside.path, &error));
                }
                (aside.idle, aside.left)
            }
            None => (None, None),
        };
        if let Some(line) = left {
            stamping::err(console, &line);
            if named {
                return Pruned::Failed;
            }
        }
        match refs {
            Ok(()) => Pruned::Removed(idle),
            Err(why) => {
                stamping::err(console, &could_not_prune(key, &format!("its refs could not be removed: {why}")));
                Pruned::Failed
            }
        }
    }

    /// Lets the key's lock `lock` go; in the keyed prune, one the sweep made is deleted first, through its handle, so a
    /// key the builder never had leaves nothing behind. A lock that cannot be deleted is a line on stderr.
    fn let_go(&self, key: &str, lock: KeyLock, mode: Mode, console: &mut Console) {
        if mode == Mode::Named
            && lock.written.is_none()
            && let Err(error) = gate_win32::delete_opened(&lock.file)
        {
            stamping::err(
                console,
                &format!(
                    "gate: remote could not remove the work folder lock {}: {}",
                    escaped(&format!(r"{}\{key}.lock", self.work_path)),
                    escaped(&error.to_string())
                ),
            );
        }
        drop(lock);
    }

    /// Deletes the key's refs of [`REF_KINDS`] in each bare repository of the root ([`held_bare`]), every one tried
    /// whatever one before it did; else why the first could not be, or why the root's check refused git in it.
    fn refs_removed(&self, key: &str, console: &mut Console) -> Result<(), String> {
        if let Some(why) = &self.refused {
            return Err(why.clone());
        }
        let input = REF_KINDS.map(|kind| format!("delete refs/{kind}/{key}\n")).concat();
        let names = gate_win32::names_beneath(&self.root_folder).map_err(|error| error.to_string())?;
        let mut first = None;
        for name in names {
            let Some(name) = name.to_str().filter(|name| is_bare_name(name)) else {
                continue;
            };
            let held = match held_bare(&self.root_folder, name) {
                Ok(Some(held)) => held,
                Ok(None) => continue,
                Err(error) => {
                    first.get_or_insert(error.to_string());
                    continue;
                }
            };
            if let Err(why) = self.refs_deleted(name, &input, console) {
                first.get_or_insert(why);
            }
            drop(held);
        }
        first.map_or(Ok(()), Err)
    }

    /// Runs `git update-ref --no-deref --stdin` in the bare repository `<root>\<name>`, fed `input`, as a write of the shared bare
    /// repository a gone client does not cut short ([`GitClass::ShortBare`]); else git's first line on stderr, or why
    /// it did not run to its end.
    fn refs_deleted(&self, name: &str, input: &str, console: &mut Console) -> Result<(), String> {
        let git_dir = format!(r"--git-dir={}\{name}", self.root);
        let streams = Streams {
            stdout: Pipe::Discard,
            stderr: Pipe::Read,
            feed: Some(input.as_bytes()),
        };
        let step = GitStep {
            name: REFS_STEP,
            class: GitClass::ShortBare,
        };
        let (lock, gone) = (OutputLock::default(), ClientGone::default());
        match self.git.run(
            &[&git_dir, "update-ref", "--no-deref", "--stdin"],
            step,
            &streams,
            Shared::alone(&lock, &gone),
            console,
        ) {
            Ok(GitOutput { code: 0, .. }) => Ok(()),
            Ok(ran) => {
                let said = String::from_utf8_lossy(&ran.stderr).lines().next().unwrap_or_default().to_owned();
                Err(if said.is_empty() {
                    format!("git exited with status {}", ran.code)
                } else {
                    said
                })
            }
            Err(GitFailure::NotStarted(why) | GitFailure::Failed(why)) => Err(why),
            Err(GitFailure::ClientGone) => Err("the client is gone".to_owned()),
        }
    }

    /// The key's lock opened beneath the work folder as itself, made when missing, and held as [`LOCK_ACCESS`] says,
    /// with its last write from before this sweep took it (`None` for a lock the sweep made); `None` when a run or
    /// another sweep holds it, or made it meanwhile. Else the line saying it cannot be opened or is not a plain file:
    /// in the keyed prune, the key's own line.
    fn lock(&self, key: &str, mode: Mode) -> Result<Option<KeyLock>, String> {
        let name = format!("{key}.lock");
        let cannot = |error: io::Error| {
            if mode == Mode::Named {
                return could_not_prune(key, &error.to_string());
            }
            format!(
                "gate: remote could not open the work folder lock {}: {}",
                escaped(&format!(r"{}\{name}", self.work_path)),
                escaped(&error.to_string())
            )
        };
        let open = |make| gate_win32::open_beneath_as(&self.work, &name, LOCK_ACCESS, Share::NoDelete, make);
        let opened = match open(Make::Open) {
            Err(error) if error.kind() == ErrorKind::NotFound => open(Make::NewFile).map(|lock| (lock, false)),
            opened => opened.map(|lock| (lock, true)),
        };
        match opened {
            Ok((lock, existed)) => {
                gate_win32::check_plain_file(&lock).map_err(cannot)?;
                let written = if existed {
                    Some(lock.metadata().and_then(|metadata| metadata.modified()).map_err(cannot)?)
                } else {
                    self.made_locks.borrow_mut().push(key.to_owned());
                    None
                };
                Ok(Some(KeyLock { file: lock, written }))
            }
            Err(error) if matches!(error.raw_os_error(), Some(SHARING_VIOLATION | LOCK_VIOLATION)) => Ok(None),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(None),
            Err(error) => Err(cannot(error)),
        }
    }

    /// With the key's lock held, last written at `lock_written`: its layout marked changing, its other records removed
    /// and its work folder renamed aside when the folder is idle, or whatever its last use in the keyed prune, then its
    /// layout and index records removed; the records alone removed when it has no folder; a folder not idle left. Else
    /// the line saying why the key is kept. A record that cannot be removed once the folder is aside is the aside
    /// folder's line saying so ([`Aside::left`]).
    fn set_aside(&self, key: &str, lock_written: Option<SystemTime>, mode: Mode) -> Result<Found, String> {
        let keep = |why: &dyn ToString| could_not_prune(key, &why.to_string());
        let looked = match gate_win32::open_beneath_as(&self.work, key, LOOK_ACCESS, Share::All, Make::Open) {
            Ok(looked) => looked,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.records_removed(key, &RECORDS_BEFORE)?;
                return self.records_removed(key, &RECORDS_AFTER).map(|()| Found::Missing);
            }
            Err(error) => return Err(keep(&error)),
        };
        if !is_folder_itself(&looked).map_err(|error| keep(&error))? {
            return Err(keep(&"its work folder is not a plain folder"));
        }
        let idle = if mode == Mode::Aged {
            let last_use = self.last_use(key, &looked, lock_written).map_err(|error| keep(&error))?;
            let Some(idle) = idle_for(last_use, self.now) else {
                return Ok(Found::Fresh);
            };
            Some(idle)
        } else {
            None
        };
        let folder =
            gate_win32::open_beneath_as(&self.work, key, FILE_GENERIC_READ | DELETE, Share::NoDelete, Make::Open).map_err(|error| keep(&error))?;
        if !gate_win32::same_file(&looked, &folder).map_err(|error| keep(&error))? {
            return Err(keep(&"its work folder changed during the sweep"));
        }
        drop(looked);
        written_beneath(&self.work, &format!("{key}.layout"), LAYOUT_CHANGING).map_err(|why| keep(&why))?;
        self.records_removed(key, &RECORDS_BEFORE)?;
        // The nonce only keeps two names apart within a sweep, so a clock before 1970 may give 0.
        let nanos = self.now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        let name = format!("{key}-{}-{nanos}", std::process::id());
        gate_win32::rename_beneath_no_replace(&folder, &self.pruned, &name).map_err(|error| keep(&error))?;
        Ok(Found::Aside(Aside {
            folder,
            path: self.pruned_path.join(name),
            idle,
            left: self.records_removed(key, &RECORDS_AFTER).err(),
        }))
    }

    /// The newest last write among the held work folder `folder`, each tree's `.git\FETCH_HEAD` in it, the key's records
    /// beside it and its lock, last written at `lock_written`; each read through a handle opened as itself, never
    /// through a link, and one that is not there skipped.
    fn last_use(&self, key: &str, folder: &File, lock_written: Option<SystemTime>) -> io::Result<SystemTime> {
        let mut newest = folder.metadata()?.modified()?;
        let mut stamps = vec![lock_written, fetched(folder)?];
        for name in gate_win32::names_beneath(folder)? {
            let Some(name) = name.to_str() else {
                continue;
            };
            if let Some(tree) = opened_folder(folder, name)? {
                stamps.push(fetched(&tree)?);
            }
        }
        for extension in KEY_FILES.iter().filter(|extension| **extension != "lock") {
            stamps.push(written(&self.work, &format!("{key}.{extension}"))?);
        }
        for stamp in stamps.into_iter().flatten() {
            newest = newest.max(stamp);
        }
        Ok(newest)
    }

    /// Removes the key's records `extensions`, in order, each opened beneath the work folder as itself and removed
    /// through its handle; else the line saying the first that could not be removed.
    fn records_removed(&self, key: &str, extensions: &[&str]) -> Result<(), String> {
        for extension in extensions {
            removed_beneath(&self.work, &format!("{key}.{extension}")).map_err(|error| could_not_prune(key, &error.to_string()))?;
        }
        Ok(())
    }
}

/// The keys in the held work folder `work` and how many of their entries are plain folders: each name that is a key,
/// and each `<key>.<extension>` of [`KEY_FILES`]; other names are left out. Else why it cannot be listed.
fn listed(work: &File) -> io::Result<Listed> {
    let mut keys: BTreeMap<String, String> = BTreeMap::new();
    let mut folders = 0;
    for name in gate_win32::names_beneath(work)? {
        let Some(name) = name.to_str() else {
            continue;
        };
        if is_key(name) {
            // An entry that cannot be opened is no plain folder seen; the key's own sweep says why.
            if opened_folder(work, name).is_ok_and(|folder| folder.is_some()) {
                folders += 1;
            }
            keys.insert(name.to_ascii_lowercase(), name.to_owned());
        } else if let Some(stem) = key_file_stem(name) {
            keys.entry(stem.to_ascii_lowercase()).or_insert_with(|| stem.to_owned());
        }
    }
    Ok(Listed {
        keys: keys.into_values().collect(),
        folders,
    })
}

/// The key of `name` when it is `<key>.<extension>` for one of [`KEY_FILES`], the extension in any case.
fn key_file_stem(name: &str) -> Option<&str> {
    let (stem, extension) = name.rsplit_once('.')?;
    let known = KEY_FILES.iter().any(|known| known.eq_ignore_ascii_case(extension));
    (known && is_key(stem)).then_some(stem)
}

/// The entry `name` of the held root `root` opened as itself for reading and listing, sharing no deletion, so while it
/// is held no one can rename it, and so swap a link in where it was, nor remove it; when it is a whole bare repository,
/// a folder of its own holding `HEAD`, `objects` and `refs`, each looked up beneath its handle. `None` when it is not
/// there, is a link, a junction or a file, or is not a whole bare repository.
fn held_bare(root: &File, name: &str) -> io::Result<Option<File>> {
    let bare = match gate_win32::open_beneath_as(root, name, FILE_GENERIC_READ, Share::NoDelete, Make::Open) {
        Ok(bare) => bare,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !is_folder_itself(&bare)? {
        return Ok(None);
    }
    for part in ["HEAD", "objects", "refs"] {
        if opened_beneath(&bare, part)?.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(bare))
}

/// Whether the drive of the root `root`, an absolute path on a drive, is there: its own root can be read. A drive that
/// cannot be read for any reason counts as not there, so a key on it is never taken for gone.
fn drive_is_there(root: &str) -> bool {
    root.get(..2).is_some_and(|drive| std::fs::metadata(format!(r"{drive}\")).is_ok())
}

/// Whether `name` names a bare repository of the root: `<name>.git`, the extension in any case.
fn is_bare_name(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(stem, extension)| !stem.is_empty() && extension.eq_ignore_ascii_case("git"))
}

/// The entry `name` of the open folder `folder`, opened as itself for its attributes alone, so no other open's sharing
/// refuses it; `None` when nothing has the name.
fn opened_beneath(folder: &File, name: &str) -> io::Result<Option<File>> {
    match gate_win32::open_beneath_as(folder, name, FILE_READ_ATTRIBUTES, Share::All, Make::Open) {
        Ok(entry) => Ok(Some(entry)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The entry `name` of the open folder `folder` when it is a folder of its own, opened as [`opened_beneath`] opens it;
/// `None` when it is not there, or is a link, a junction or a file.
fn opened_folder(folder: &File, name: &str) -> io::Result<Option<File>> {
    match opened_beneath(folder, name)? {
        Some(entry) if is_folder_itself(&entry)? => Ok(Some(entry)),
        _ => Ok(None),
    }
}

/// The last write of the tree `tree`'s `.git\FETCH_HEAD`, read only through a `.git` that is a folder of its own;
/// `None` when either is not there or `.git` is a link.
fn fetched(tree: &File) -> io::Result<Option<SystemTime>> {
    match opened_folder(tree, ".git")? {
        Some(git) => written(&git, "FETCH_HEAD"),
        None => Ok(None),
    }
}

/// The last write of the entry `name` of the open folder `folder`, read through its handle as itself; `None` when
/// nothing has the name.
fn written(folder: &File, name: &str) -> io::Result<Option<SystemTime>> {
    opened_beneath(folder, name)?
        .map(|entry| entry.metadata().and_then(|metadata| metadata.modified()))
        .transpose()
}

/// How long a folder last used at `last_use` has been idle at `now`, when that is over [`IDLE_AGE`]; `None` while it
/// is not, a last use after `now` included.
fn idle_for(last_use: SystemTime, now: SystemTime) -> Option<Duration> {
    now.duration_since(last_use).ok().filter(|idle| *idle > IDLE_AGE)
}

/// The line saying the folder `path` is a link, a junction or not a folder, which ends the sweep.
fn not_plain(path: &Path) -> String {
    format!(
        "gate: remote could not prune: {} is not a plain folder",
        escaped(&path.display().to_string())
    )
}

/// The line saying the key `key` is kept, for `why`.
fn could_not_prune(key: &str, why: &str) -> String {
    format!("gate: remote could not prune {}: {}", escaped(key), escaped(why))
}

/// The line saying `git gc --auto` failed in the bare repository `name`, or could not run in the root `name`, for `why`.
fn gc_failed(name: &str, why: &str) -> String {
    format!("gate: remote prune gc failed: {}: {}", escaped(name), escaped(why))
}

/// The line saying the folder `path`, renamed aside, could not be removed, for `error`.
fn could_not_remove_pruned(path: &Path, error: &io::Error) -> String {
    format!(
        "gate: remote could not remove the pruned folder {}: {}",
        escaped(&path.display().to_string()),
        escaped(&error.to_string())
    )
}

/// The line saying the folder `path` cannot be opened or listed, for `error`.
fn cannot_list(path: &Path, error: &io::Error) -> String {
    format!(
        "gate: remote cannot list {}: {}",
        escaped(&path.display().to_string()),
        escaped(&error.to_string())
    )
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::fs::{self, File};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use gate_args::BoxSeams;
    use gate_router::escaped;
    use gate_win32::DiskSpace;
    use gate_wire::GIB;
    use gate_wire::slots::{Claim, SessionClaim, SessionKind};
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    use super::{
        Gc, IDLE_AGE, RECORDS_BEFORE, Reads, SpaceRead, aged_with, folder_bytes, held_bare, idle_for, key_file_stem, opened_root, prune, root_name,
        size_read,
    };
    use crate::boxside::preflight::Git;

    #[test]
    fn a_key_s_ceiling_reading_is_one_of_its_files() {
        assert_eq!(key_file_stem("k.ceiling"), Some("k"));
        assert_eq!(key_file_stem("k.CEILING"), Some("k"), "the extension in any case");
        assert!(RECORDS_BEFORE.contains(&"ceiling"), "a sweep removes it before the work folder");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a test that cannot make or remove its root must fail loudly")]
    fn the_gc_reads_the_barrier_and_the_critical_claim_before_each_bare_and_stops_under_either() {
        let root = crate::test_support::temp_dir().join(format!("gate-prune-gc-drained-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).expect("an earlier root can be removed");
        }
        let bare = root.join("a.git");
        fs::create_dir_all(bare.join("objects")).expect("the objects folder can be made");
        fs::create_dir_all(bare.join("refs")).expect("the refs folder can be made");
        // No repository git can read: a gc that started would fail, and say so.
        fs::write(bare.join("HEAD"), "not a ref\n").expect("HEAD can be written");
        fs::create_dir_all(root.join("drain")).expect("the drain folder can be made");
        fs::write(root.join(r"drain\barrier"), r#"{"Raised":1000,"Lapses":2800,"Generation":1}"#).expect("the barrier can be written");
        let text = root.to_str().expect("the root is Unicode").to_owned();
        let root_folder = opened_root(&text).expect("the root opens").expect("the root is there");
        let (git, walk_stop) = (Git::find(), crate::test_support::temp_dir().to_path_buf());
        let at = |now| BoxSeams {
            now: Some(now),
            root_walk_stop: Some(walk_stop.clone()),
            ..BoxSeams::default()
        };
        // A critical claim got the builder just as the barrier lapsed, its session last called then.
        fs::create_dir_all(root.join("slots")).expect("the slots folder can be made");
        fs::create_dir_all(root.join(r"drain\sessions")).expect("the sessions folder can be made");
        let claim = SessionClaim {
            kind: SessionKind::Critical {
                admitted: Some("1970-01-01T00:46:40Z".to_owned()),
            },
            ..SessionClaim::capped("c1", "pc1", "bench", "bench", "1970-01-01T00:46:40Z")
        };
        fs::write(root.join(r"slots\64.json"), Claim::Session(claim).text()).expect("the claim can be written");
        fs::write(root.join(r"drain\sessions\c1"), r#"{"Called":2800}"#).expect("the session can be written");
        let (standing, measuring, lapsed) = (at(1000), at(2850), at(3000));
        let gc = |seams| {
            Gc {
                root: &text,
                root_folder: &root_folder,
                git: &git,
                seams,
            }
            .bares_collected(&mut Console::new())
        };

        let under_barrier = gc(&standing);
        let beside_a_measuring_run = gc(&measuring);
        let after_lapse = gc(&lapsed);

        drop(root_folder);
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(under_barrier, Ok(true), "a standing barrier stops the gc before the bare");
        assert_eq!(beside_a_measuring_run, Ok(true), "a critical claim stops it the same way");
        assert_eq!(after_lapse, Ok(false), "once both are over it runs");
    }

    #[test]
    fn a_drive_s_own_root_is_named_with_its_separator_and_any_other_root_as_given() {
        assert_eq!(root_name("C:"), r"C:\", "`C:` alone is the current folder on C, not its root");
        assert_eq!(root_name(r"D:\gate-remote"), r"D:\gate-remote");
    }
    use crate::answer::USAGE_STATUS;
    use crate::console::Console;

    #[test]
    #[expect(clippy::expect_used, reason = "a test that cannot make, hold or remove its folders must fail loudly")]
    fn a_held_bare_repository_cannot_be_renamed_and_a_stray_one_is_not_held() {
        let root = std::env::temp_dir().join(format!("gate-prune-held-bare-{}", std::process::id()));
        let bare = root.join("a.git");
        fs::create_dir_all(bare.join("objects")).expect("the objects folder can be made");
        fs::create_dir_all(bare.join("refs")).expect("the refs folder can be made");
        fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD can be written");
        fs::create_dir_all(root.join("x.git")).expect("a stray folder can be made");
        let root_folder = opened_root(root.to_str().expect("the root is Unicode"))
            .expect("the root opens")
            .expect("the root is there");

        let held = held_bare(&root_folder, "a.git").expect("the bare opens").expect("a whole bare is held");
        let renamed = fs::rename(&bare, root.join("b.git"));
        let stray = held_bare(&root_folder, "x.git").expect("the stray folder opens");
        drop((held, root_folder));

        let left = fs::remove_dir_all(&root);
        assert!(renamed.is_err(), "a held bare repository cannot be renamed");
        assert!(stray.is_none(), "a folder that is no whole bare repository is not held");
        left.expect("the test's folders can be removed");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a test that cannot make or remove its root must fail loudly")]
    fn a_word_that_is_not_a_key_is_refused_before_the_root_is_opened() {
        let root = std::env::temp_dir().join(format!("gate-prune-not-a-key-{}", std::process::id()));
        fs::create_dir_all(&root).expect("the root can be made");
        let keys = ["k".to_owned(), r"..\x".to_owned()];

        let status = prune(&root, &keys, &BoxSeams::default(), SystemTime::now(), &mut Console::new());

        let made = root.join("pruned").exists() || root.join("work").exists();
        fs::remove_dir(&root).expect("the root is left empty and can be removed");
        assert_eq!(status, u32::from(USAGE_STATUS));
        assert!(!made, "nothing is opened or made beneath the root");
    }

    #[test]
    fn a_folder_last_used_exactly_12_hours_ago_is_not_idle() {
        let now = SystemTime::now();

        assert_eq!(IDLE_AGE, Duration::from_hours(12));
        assert_eq!(idle_for(now - IDLE_AGE, now), None);
    }

    #[test]
    fn a_folder_last_used_12_hours_and_a_second_ago_is_idle() {
        let now = SystemTime::now();
        let idle = IDLE_AGE + Duration::from_secs(1);

        assert_eq!(idle_for(now - idle, now), Some(idle));
    }

    #[test]
    fn a_folder_last_used_in_the_future_is_not_idle() {
        let now = SystemTime::now();

        assert_eq!(idle_for(now + Duration::from_hours(48), now), None);
    }

    const OLDEST: &str = "oldest";
    const OLDER: &str = "older";
    const RECENT: &str = "recent";
    const NEWEST: &str = "newest";
    const HELD: &str = "held";
    const STALE: &str = "stale";
    /// A volume of 500 GiB, whose floor is 100 GiB to 150 GiB.
    const TOTAL: u64 = 500 * GIB;

    /// A builder root for the floor case `name` under the temp folder, with an empty `work`, removed first if an earlier
    /// run left it.
    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    fn floor_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("gate-prune-floor-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).expect("an earlier root can be removed");
        }
        fs::create_dir_all(root.join("work")).expect("the work folder can be made");
        root
    }

    /// The work folder of `key` under `root`, holding a file, and its lock, both last written `age` before `now`.
    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    fn used_folder(root: &Path, key: &str, age: Duration, now: SystemTime) -> PathBuf {
        let folder = root.join("work").join(key);
        fs::create_dir(&folder).expect("the work folder can be made");
        fs::write(folder.join("file"), "x").expect("a file can be written in it");
        let lock = root.join("work").join(format!("{key}.lock"));
        fs::write(&lock, "").expect("the lock can be written");
        for path in [&lock, &folder] {
            File::options()
                .write(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .and_then(|opened| opened.set_modified(now - age))
                .expect("the last write can be set");
        }
        folder
    }

    /// A reader of the space of a 500 GiB volume: `start` GiB free, and `each` more for every key of `keys` whose work
    /// folder is gone from `root`.
    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    fn freeing(root: &Path, keys: &'static [&'static str], start: u64, each: u64) -> impl Fn(&str) -> io::Result<DiskSpace> + use<> {
        let work = root.join("work");
        move |_| {
            let gone = u64::try_from(keys.iter().filter(|key| !work.join(key).exists()).count()).expect("a count fits");
            Ok(DiskSpace {
                free_to_caller: (start + each * gone) * GIB,
                total: TOTAL,
            })
        }
    }

    /// The age prune of `root` at `now`, the space of its volume read by `space`: its status and the lines it said on
    /// stderr.
    fn floor_swept(root: &Path, now: SystemTime, space: &SpaceRead<'_>) -> (Result<u32, String>, Vec<String>) {
        swept(root, now, &Reads { space, size: &size_read })
    }

    /// The age prune of `root` at `now`, the space of its volume and the size of each work folder read by `reads`: its
    /// status and the lines it said on stderr.
    #[expect(clippy::expect_used, reason = "a case whose root is not Unicode must fail loudly")]
    fn swept(root: &Path, now: SystemTime, reads: &Reads<'_>) -> (Result<u32, String>, Vec<String>) {
        let mut console = Console::new();
        let text = root.to_str().expect("the root is Unicode");
        let status = aged_with(text, now, &BoxSeams::default(), reads, &mut console);
        (status, console.take_notes())
    }

    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    #[test]
    fn under_the_floor_the_least_recently_used_free_folders_go_until_the_high_mark_and_a_held_one_stays() {
        let (root, now) = (floor_root("order"), SystemTime::now());
        used_folder(&root, OLDEST, Duration::from_hours(10), now);
        used_folder(&root, OLDER, Duration::from_hours(8), now);
        used_folder(&root, RECENT, Duration::from_mins(10), now);
        let newest = used_folder(&root, NEWEST, Duration::from_mins(5), now);
        let held = used_folder(&root, HELD, Duration::from_hours(11), now);
        // A run holds its lock sharing nothing.
        let run = File::options()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(root.join(format!(r"work\{HELD}.lock")));
        let free = freeing(&root, &[OLDEST, OLDER, RECENT, NEWEST], 90, 25);

        let (status, said) = floor_swept(&root, now, &free);

        drop(run.expect("the run's hold is taken"));
        let gone = [OLDEST, OLDER, RECENT].map(|key| !root.join("work").join(key).exists());
        let kept = newest.is_dir() && held.is_dir();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(gone, [true; 3], "the three least recently used go, 90, 115 and 140 GiB free before each");
        assert!(kept, "the high mark reached, the newest stays, and the held one is never taken");
    }

    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    #[test]
    fn at_the_low_mark_nothing_goes_beyond_the_age_pass() {
        let (root, now) = (floor_root("over"), SystemTime::now());
        let stale = used_folder(&root, STALE, Duration::from_hours(13), now);
        let recent = used_folder(&root, RECENT, Duration::from_hours(1), now);

        let (status, said) = floor_swept(&root, now, &|_| {
            Ok(DiskSpace {
                free_to_caller: 100 * GIB,
                total: TOTAL,
            })
        });

        let (stale_gone, recent_kept) = (!stale.exists(), recent.is_dir());
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "{said:?}");
        assert!(stale_gone, "the age pass removes the folder idle 13 hours");
        assert!(recent_kept, "at the low mark the floor pass removes nothing");
    }

    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    #[test]
    fn a_free_space_that_cannot_be_read_is_said_and_nothing_more_goes() {
        let (root, now) = (floor_root("unread"), SystemTime::now());
        let recent = used_folder(&root, RECENT, Duration::from_hours(1), now);

        let (status, said) = floor_swept(&root, now, &|_| Err(io::Error::other("the volume is gone")));

        let kept = recent.is_dir();
        fs::remove_dir_all(&root).expect("the root can be removed");
        let shown = escaped(root.to_str().expect("the root is Unicode"));
        assert_eq!(status, Ok(0));
        assert_eq!(
            said,
            [format!("gate: remote could not read the free space of {shown}: the volume is gone")]
        );
        assert!(kept);
    }

    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    #[test]
    fn a_floor_pass_that_ends_under_the_high_mark_says_so() {
        let (root, now) = (floor_root("short"), SystemTime::now());
        let recent = used_folder(&root, RECENT, Duration::from_hours(1), now);

        let (status, said) = floor_swept(&root, now, &|_| {
            Ok(DiskSpace {
                free_to_caller: 90 * GIB,
                total: TOTAL,
            })
        });

        let gone = !recent.exists();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert_eq!(said, ["gate: remote prune could not reach the free-space floor: 90 GiB free"]);
        assert!(gone, "the one folder goes, and with no key left the pass ends");
    }

    /// A reader of the space of a [`TOTAL`] volume: `steps[n]` GiB free once `n` keys of `keys` have their work folder
    /// gone from `root`, the last step past the end.
    fn stepped(root: &Path, keys: &'static [&'static str], steps: &'static [u64]) -> impl Fn(&str) -> io::Result<DiskSpace> + use<> {
        let work = root.join("work");
        move |_| {
            let gone = keys.iter().filter(|key| !work.join(key).exists()).count();
            let gib = steps.get(gone).or(steps.last()).copied().unwrap_or_default();
            Ok(DiskSpace {
                free_to_caller: gib * GIB,
                total: TOTAL,
            })
        }
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    fn a_removal_that_frees_nothing_moves_on_to_the_next_folder() {
        let (root, now) = (floor_root("flat"), SystemTime::now());
        used_folder(&root, OLDEST, Duration::from_hours(10), now);
        used_folder(&root, OLDER, Duration::from_hours(8), now);
        let recent = used_folder(&root, RECENT, Duration::from_mins(10), now);
        // Flat after the first removal, over the high mark after the second.
        let free = stepped(&root, &[OLDEST, OLDER, RECENT], &[90, 90, 160]);

        let (status, said) = floor_swept(&root, now, &free);

        let gone = [OLDEST, OLDER].map(|key| !root.join("work").join(key).exists());
        let kept = recent.is_dir();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "{said:?}");
        assert_eq!(gone, [true; 2], "a removal that freed nothing moves on to the next folder");
        assert!(kept, "the pass ends at the high mark");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    fn a_free_space_that_cannot_be_read_again_ends_the_pass_with_its_line_alone() {
        let (root, now) = (floor_root("reread"), SystemTime::now());
        let oldest = used_folder(&root, OLDEST, Duration::from_hours(10), now);
        let older = used_folder(&root, OLDER, Duration::from_hours(8), now);
        let reads = Cell::new(0);
        let space = |_: &str| {
            reads.set(reads.get() + 1);
            if reads.get() == 1 {
                Ok(DiskSpace {
                    free_to_caller: 90 * GIB,
                    total: TOTAL,
                })
            } else {
                Err(io::Error::other("the volume is gone"))
            }
        };

        let (status, said) = floor_swept(&root, now, &space);

        let (oldest_gone, older_kept) = (!oldest.exists(), older.is_dir());
        fs::remove_dir_all(&root).expect("the root can be removed");
        let shown = escaped(root.to_str().expect("the root is Unicode"));
        assert_eq!(status, Ok(0));
        assert_eq!(
            said,
            [format!("gate: remote could not read the free space of {shown}: the volume is gone")]
        );
        assert!(oldest_gone && older_kept, "the pass ends at the failed read");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a floor case that cannot make, age or remove its folders must fail loudly")]
    fn a_lock_the_age_pass_made_does_not_make_its_folder_recent() {
        let (root, now) = (floor_root("made-lock"), SystemTime::now());
        let unlocked = used_folder(&root, OLDEST, Duration::from_hours(10), now);
        fs::remove_file(root.join(format!(r"work\{OLDEST}.lock"))).expect("the lock can be removed");
        let older = used_folder(&root, OLDER, Duration::from_hours(8), now);
        let free = stepped(&root, &[OLDEST, OLDER], &[90, 160]);

        let (status, said) = floor_swept(&root, now, &free);

        let (unlocked_gone, older_kept) = (!unlocked.exists(), older.is_dir());
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "{said:?}");
        assert!(unlocked_gone, "the folder used 10 hours ago goes first, whatever its new lock's stamp");
        assert!(older_kept, "the high mark is reached before it");
    }

    const BIG: &str = "big";

    /// The age prune of `root` at `now`, its volume with 1000 GiB free so the floor pass never acts, and the work folder
    /// [`BIG`] measured as `big` bytes, every other as one byte: its status and the lines it said on stderr.
    fn cap_swept(root: &Path, now: SystemTime, big: io::Result<u64>) -> (Result<u32, String>, Vec<String>) {
        let plenty = |_: &str| {
            Ok(DiskSpace {
                free_to_caller: 1000 * GIB,
                total: TOTAL,
            })
        };
        let big = RefCell::new(Some(big));
        let size = |key: &str, _: &File| {
            if key == BIG {
                big.borrow_mut().take().unwrap_or_else(|| Err(io::Error::other("measured twice")))
            } else {
                Ok(1)
            }
        };
        swept(root, now, &Reads { space: &plenty, size: &size })
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a cap case that cannot make, age or remove its folders must fail loudly")]
    fn a_recent_folder_over_the_cap_that_no_run_holds_goes() {
        let (root, now) = (floor_root("cap-over"), SystemTime::now());
        let big = used_folder(&root, BIG, Duration::from_mins(5), now);
        let recent = used_folder(&root, RECENT, Duration::from_mins(5), now);

        let (status, said) = cap_swept(&root, now, Ok(60 * GIB + 1));

        let (big_gone, recent_kept) = (!big.exists(), recent.is_dir());
        let lock_kept = root.join(format!(r"work\{BIG}.lock")).is_file();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "{said:?}");
        assert!(big_gone, "a folder a byte over 60 GiB goes, however recent");
        assert!(lock_kept, "its lock stays, as the age pass leaves it");
        assert!(recent_kept, "a folder under the cap stays");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a cap case that cannot make, age or remove its folders must fail loudly")]
    fn a_folder_over_the_cap_a_run_holds_stays() {
        let (root, now) = (floor_root("cap-held"), SystemTime::now());
        let big = used_folder(&root, BIG, Duration::from_mins(5), now);
        // A run holds its lock sharing nothing.
        let run = File::options()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(root.join(format!(r"work\{BIG}.lock")));

        let (status, said) = cap_swept(&root, now, Ok(100 * GIB));

        drop(run.expect("the run's hold is taken"));
        let kept = big.is_dir();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "{said:?}");
        assert!(kept, "a folder whose lock a run holds stays, whatever its size");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a cap case that cannot make, age or remove its folders must fail loudly")]
    fn a_folder_of_60_gib_exactly_stays() {
        let (root, now) = (floor_root("cap-at"), SystemTime::now());
        let big = used_folder(&root, BIG, Duration::from_mins(5), now);

        let (status, said) = cap_swept(&root, now, Ok(60 * GIB));

        let kept = big.is_dir();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "{said:?}");
        assert!(kept, "the cap removes a folder over 60 GiB alone");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a cap case that cannot make, age or remove its folders must fail loudly")]
    fn a_folder_whose_size_cannot_be_read_is_said_and_stays() {
        let (root, now) = (floor_root("cap-unsized"), SystemTime::now());
        let big = used_folder(&root, BIG, Duration::from_mins(5), now);

        let (status, said) = cap_swept(&root, now, Err(io::Error::other("the folder is gone")));

        let kept = big.is_dir();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert_eq!(said, [format!("gate: remote could not size {BIG}: the folder is gone")]);
        assert!(kept);
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a cap case that cannot make, hold or remove its folders must fail loudly")]
    fn a_folder_a_run_holds_is_not_measured() {
        let (root, now) = (floor_root("cap-unmeasured"), SystemTime::now());
        let big = used_folder(&root, BIG, Duration::from_mins(5), now);
        let run = File::options()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(root.join(format!(r"work\{BIG}.lock")));

        // A measure would fail, and say so.
        let (status, said) = cap_swept(&root, now, Err(io::Error::other("measured")));

        drop(run.expect("the run's hold is taken"));
        let kept = big.is_dir();
        fs::remove_dir_all(&root).expect("the root can be removed");
        assert_eq!(status, Ok(0));
        assert!(said.is_empty(), "a held folder is never measured: {said:?}");
        assert!(kept);
    }

    /// A folder under the temp folder for the walk case `name`, holding `a.txt` (3 bytes), `sub\b.txt` (5 bytes) and
    /// `sub\deep\c.txt` (7 bytes), removed first if an earlier run left it.
    #[expect(clippy::expect_used, reason = "a walk case that cannot make its folders must fail loudly")]
    fn walk_folder(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("gate-prune-walk-{name}-{}", std::process::id()));
        if base.exists() {
            fs::remove_dir_all(&base).expect("an earlier folder can be removed");
        }
        let top = base.join("top");
        fs::create_dir_all(top.join(r"sub\deep")).expect("the folders can be made");
        fs::write(top.join("a.txt"), "aaa").expect("a file can be written");
        fs::write(top.join(r"sub\b.txt"), "bbbbb").expect("a file can be written");
        fs::write(top.join(r"sub\deep\c.txt"), "ccccccc").expect("a file can be written");
        base
    }

    /// The size [`folder_bytes`] reads of the folder `top`, opened for listing.
    #[expect(clippy::expect_used, reason = "a walk case that cannot open its folder must fail loudly")]
    fn walked(top: &Path) -> u64 {
        let folder = File::options()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(top)
            .expect("the folder opens");
        folder_bytes(&folder).expect("the folder is measured")
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a walk case that cannot remove its folders must fail loudly")]
    fn the_walk_sums_the_files_of_every_nested_folder() {
        let base = walk_folder("nested");

        let bytes = walked(&base.join("top"));

        fs::remove_dir_all(&base).expect("the folders can be removed");
        assert_eq!(bytes, 15);
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a walk case that cannot make or remove its folders must fail loudly")]
    fn the_walk_neither_counts_nor_enters_a_junction() {
        let base = walk_folder("junction");
        let outside = base.join("outside");
        fs::create_dir(&outside).expect("the outside folder can be made");
        fs::write(outside.join("e.txt"), "eeeeeeeeeeeee").expect("a file can be written");
        crate::test_support::junction(&base.join(r"top\sub\link"), &outside);

        let bytes = walked(&base.join("top"));

        fs::remove_dir(base.join(r"top\sub\link")).expect("the junction can be removed");
        fs::remove_dir_all(&base).expect("the folders can be removed");
        assert_eq!(bytes, 15, "the 13 bytes through the junction are not counted");
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a walk case that cannot make, hold or remove its folders must fail loudly")]
    fn the_walk_skips_a_folder_it_cannot_list_and_sums_the_rest() {
        let base = walk_folder("unlisted");
        let locked = base.join(r"top\locked");
        fs::create_dir(&locked).expect("the folder can be made");
        fs::write(locked.join("d.txt"), "ddddddddddd").expect("a file can be written");
        // Held sharing nothing, so the walk cannot open it to list it.
        let hold = File::options()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&locked)
            .expect("the folder can be held");

        let bytes = walked(&base.join("top"));

        drop(hold);
        fs::remove_dir_all(&base).expect("the folders can be removed");
        assert_eq!(bytes, 15, "the 11 bytes in the folder it cannot list are skipped");
    }
}
