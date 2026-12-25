//! A routed run's outputs on the PC, up to its run call's end: the manifest of the files the PC holds under the run's
//! output globs, hashed before the run call, each file whose stamp the hash cache holds taking its hash from it, and
//! sent on its standard input; the pending marker, written after the push and before the run call and removed once the
//! outputs step completes, whose presence makes the next routed run of the worktree ask for every output that differs
//! from the PC's (`OutputsFull`); the box's `gate-remote-outputs:` line the client takes from the run call; and the
//! outputs call that fetches the archive it names into the worktree's `.tmp` folder, for [`install`](super::install)
//! to put into the worktree.

use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::num::{NonZeroU64, NonZeroUsize};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use gate_inputs::failure;
use gate_router::escaped;
use gate_state::v1;
use gate_wire::{PathForm, archive_file_name, channel_sent_line, trees};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo, GetFileInformationByHandle, SetFileInformationByHandle,
};

use super::channel::{self, Dialled};
use super::client::{self, Attempt, Called, End, Limits, RawSink, Transferred, Watch};
use super::git::{FAILURE_BYTES, first_bytes};
use super::install::{self, Fetched};
use super::payload::Location;
use super::retry::SSH_FAILED;
use super::syncback::Synced;
use super::watchdog::Cut;
use super::{RemoteCall, Sibling};
use crate::outputs::archive::final_path;
use crate::outputs::cache::{HashCache, file_time_now};
use crate::outputs::glob::Globs;
use crate::outputs::hash::sha256_of;
use crate::outputs::manifest::{MANIFEST_LIMIT, Manifest, build_manifest_with};
use crate::outputs::walk::{Found, Stamp, in_context, stamp_of, walk};

/// Why a manifest line longer than [`MANIFEST_LIMIT`] is not sent.
const PAST_THE_CAP: &str = "it is larger than the box takes (64 MiB)";
/// The start of the box's line saying what it packed: `gate-remote-outputs: 0`, or `gate-remote-outputs: <n> <archive>`.
const OUTPUTS: &str = "gate-remote-outputs: ";
/// The start of the box's line, said just before its outputs line when it packed an archive, saying the archive's size:
/// `gate-remote-outputs-size: <bytes>`.
const OUTPUTS_SIZE: &str = "gate-remote-outputs-size: ";
/// Why a passing run whose box said no outputs line the client accepts brings nothing back, as the PowerShell client
/// says it.
pub(super) const NO_OUTPUTS_LINE: &str = "the box printed no 'gate-remote-outputs: <n> <archive>' line";
/// The worktree's folder the fetched archive is kept in, made when missing.
const TMP: &str = ".tmp";
/// Why a fetch the watchdog stopped brings nothing back, as the PowerShell client says it.
const STOPPED: &str = "the fetch was stopped by the watchdog";
/// What an archive a fetch was cut short of, or that was not installed for the run's end, is called when it cannot be
/// removed.
const PARTIAL: &str = "partial";
/// `GENERIC_WRITE`, which lives in `Win32_Foundation`, a feature this crate does not enable: the access the archive
/// file is made with, beside [`DELETE`] so a make it refuses can remove that file through the same handle.
pub(super) const GENERIC_WRITE: u32 = 0x4000_0000;
/// `DELETE`, from `Win32_Foundation` too: the access that lets [`Archive::create`] remove a file it refuses through the
/// handle it made it with, whatever its name now resolves to.
pub(super) const DELETE: u32 = 0x0001_0000;
/// The most of an outputs cap record that is read: its one count fits many times over.
const CAP_RECORD_BYTES: u64 = 4096;
/// The most of the record of the work folder's last complete outputs pull that is read: a builder's alias fits many
/// times over, so a longer file is not one.
const OUTPUTS_FROM_LIMIT: usize = 512;
/// What an archive fetched whole and handed to the install is called when it cannot be removed.
pub(super) const FETCHED: &str = "fetched";

/// How a run's run call ended, for its outputs step: the work folder's place on the builder, the outputs nonce the run
/// sent, the call's status, the command's own, and whether the box said it skipped outputs for names this PC cannot
/// take.
pub(super) struct Ran<'r> {
    pub(super) location: &'r Location,
    pub(super) nonce: &'r str,
    pub(super) status: i64,
    pub(super) names_skipped: bool,
    /// Whether the box said the run's cross build brought no Windows outputs back ([`gate_wire::is_cross_not_brought_back`]).
    pub(super) cross_not_brought_back: bool,
}

/// The file in the worktree a fetched archive is written to, the worktree it must sit inside, the `.tmp` folder held
/// open for the run's life, and whether an attempt of this run made the file.
pub(super) struct Archive {
    root: PathBuf,
    path: PathBuf,
    /// The archive's own folder, opened and held from the first make until this run's end: the handle shares neither
    /// its delete nor its rename, so the folder cannot be moved or removed while the archive and the stage the install
    /// makes beside it are in it, and it is the worktree's own `.tmp`, not a link or a junction.
    hold: Option<File>,
    made: bool,
}

impl Archive {
    /// The file at `path` in the worktree `root`, which no attempt made yet.
    pub(super) fn new(root: &Path, path: PathBuf) -> Archive {
        Archive {
            root: root.to_path_buf(),
            path,
            hold: None,
            made: false,
        }
    }

    /// The file's path.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// The file an outputs call's attempt writes its standard output to raw: made new, its folder made when missing
    /// and held from then on, once the file an earlier attempt of this run made is removed; a file of the name this run
    /// did not make is never removed, and fails the make. The copy into it is capped at `cap` bytes. The folder must be
    /// a folder itself, and the worktree's own `.tmp`, or the make fails; a file whose own final path is outside the
    /// worktree fails the make too, and is removed through its own handle. Else why it cannot be written.
    pub(super) fn create(&mut self, cap: NonZeroU64) -> Result<RawSink, String> {
        let shown = self.path.display().to_string();
        let cannot = |error: io::Error| format!("cannot write {shown}: {error}");
        if self.made {
            match fs::remove_file(&self.path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(cannot(error)),
                _ => self.made = false,
            }
        }
        if let Some(folder) = self.path.parent().map(Path::to_path_buf) {
            fs::create_dir_all(&folder).map_err(cannot)?;
            self.hold(&folder).map_err(cannot)?;
        }
        let inside = fs::canonicalize(&self.root).map_err(cannot)?;
        let file = OpenOptions::new()
            .write(true)
            .access_mode(GENERIC_WRITE | DELETE)
            .create_new(true)
            .open(&self.path)
            .map_err(cannot)?;
        self.made = true;
        if !final_path(&file).map_err(cannot)?.starts_with(&inside) {
            let outside = format!("the outputs archive {} is not inside the worktree", self.path.display());
            if let Err(error) = delete_through(&file) {
                // Still made: the failed fetch removes it by name once more, and says its own line when that fails.
                return Err(format!("{outside}; and it could not be removed: {error}"));
            }
            self.made = false;
            return Err(outside);
        }
        Ok(RawSink { file, shown, cap })
    }

    /// Holds the folder `folder` for the rest of this run, opening it once: a handle that shares neither its delete
    /// nor its rename, so nothing can move the folder or remove it while the archive, and the stage the install makes
    /// beside it, are in it. The handle also says through the folder itself that it is a folder, not a link or a
    /// junction, and that its final path is the worktree's own `.tmp`. Else why it cannot be held.
    pub(super) fn hold(&mut self, folder: &Path) -> io::Result<()> {
        if self.hold.is_some() {
            return Ok(());
        }
        let opened = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(folder)?;
        if attributes(&opened)? & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("it is a link or a junction, not a folder"));
        }
        let inside = fs::canonicalize(&self.root)?;
        if final_path(&opened)? != inside.join(TMP) {
            return Err(io::Error::other(format!(
                "it is not the worktree's {TMP} folder, but {}",
                folder.display()
            )));
        }
        self.hold = Some(opened);
        Ok(())
    }

    /// Removes the file an attempt of this run made, when one did; one already gone counts as removed. Else why it
    /// could not be removed, the archive called `which`: [`PARTIAL`] or [`FETCHED`].
    fn remove(&self, which: &str) -> Result<(), String> {
        if !self.made {
            return Ok(());
        }
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(format!("cannot remove the {which} outputs archive {}: {error}", self.path.display()))
            }
            _ => Ok(()),
        }
    }
}

/// The file attributes the system holds for the open file `opened`.
fn attributes(opened: &File) -> io::Result<u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `opened` owns an open handle for the whole call, and `info` is a writable `BY_HANDLE_FILE_INFORMATION`.
    if unsafe { GetFileInformationByHandle(opened.as_raw_handle(), &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.dwFileAttributes)
}

/// Removes the open file `file` by setting its delete on the handle it is already open with, so it goes however its
/// name now resolves: a name a link or a junction was swapped in at cannot redirect the removal.
fn delete_through(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    let size = u32::try_from(size_of::<FILE_DISPOSITION_INFO>()).map_err(io::Error::other)?;
    // SAFETY: `file` owns the handle for the whole call and was made with [`DELETE`] access, `info` is a
    // `FILE_DISPOSITION_INFO` that outlives the call, and `size` is its size in bytes.
    let set = unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfo, std::ptr::from_ref(&info).cast(), size) };
    if set == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Why the manifest was not built: the console interrupt was raised while it was, or a reason it could not be.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unbuilt {
    Interrupted,
    Failed(String),
}

/// What the box's accepted outputs line says it packed: nothing, or `count` files in the archive `name`, `size` bytes
/// long when the box said its size (a box not yet pushed says none).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Brought {
    Nothing,
    Archive { count: u64, name: String, size: Option<u64> },
}

/// What a run call carries of the run's outputs, and what the client keeps for after it.
pub(super) struct Sent<'a> {
    /// The output globs the run call carries: the run's, or none when it has none or its manifest was not built.
    pub(super) globs: &'a [String],
    /// The failure output globs the run call carries: the run's, or none when it has none, its manifest was not built,
    /// or they were dropped because the manifest over both lists could not be built ([`manifest_over`]).
    pub(super) failure_globs: &'a [String],
    /// Whether the run asks for every output that differs from the PC's: the pending marker was there, or the record of
    /// the work folder's last complete outputs pull ([`v1::outputs_from_path`]) names another builder than this run's.
    pub(super) full: bool,
    /// The manifest line, fed on the run call's standard input.
    pub(super) manifest: Option<Arc<str>>,
    /// The pending marker, written after the push by [`marked`]; `None` for a run with no output globs and no failure
    /// output globs, for one with only failure output globs whose manifest could not be built, which carries nothing,
    /// and for a run whose outputs the route withheld, whose marker is [`Sent::withheld`] alone.
    marker: Option<PathBuf>,
    /// The pending marker a run whose outputs the route withheld writes after the push ([`marked`]) and never clears:
    /// the builder builds and its bins do not come back, so the next run asks for every output that differs from the
    /// PC's.
    /// Taken out when its send of the PC's build lands ([`Sent::take_withheld`]), so such a run writes no marker.
    withheld: Option<PathBuf>,
    /// The manifest the line holds, its files' stamps, which the install checks the PC's files against: over the output
    /// and failure output globs, or the output globs alone when the failure output globs were dropped ([`sent`]); empty
    /// for a run that carries nothing. Else why it could not be built, which a passing run says as it fails.
    built: Result<Manifest, String>,
}

impl Sent<'_> {
    /// What a call that touches no outputs state carries: no globs, no manifest line, and no pending marker to write.
    pub(super) fn nothing() -> Self {
        Sent {
            globs: &[],
            failure_globs: &[],
            full: false,
            manifest: None,
            marker: None,
            withheld: None,
            built: Ok(Manifest::default()),
        }
    }

    /// Whether the run has an outputs step ([`ended`]): a manifest build was made for it, built or not.
    fn stepped(&self) -> bool {
        self.manifest.is_some() || self.built.is_err()
    }

    /// Takes out the withheld-outputs marker [`marked`] would write, for a run whose send of the PC's build landed: it
    /// keeps its `--no-build` and builds nothing on the builder, so it leaves no marker. The marker taken, for a run
    /// the box then refuses for that build, which runs again with `--no-build` dropped ([`Sent::withhold`]).
    pub(super) fn take_withheld(&mut self) -> Option<PathBuf> {
        self.withheld.take()
    }

    /// Puts back the withheld-outputs marker [`Sent::take_withheld`] took, for [`marked`] to write.
    pub(super) fn withhold(&mut self, withheld: Option<PathBuf>) {
        self.withheld = withheld;
    }
}

/// What `attempt`'s run call carries of its outputs. A run whose outputs the route withheld (its bin globs dropped, its
/// other globs kept) records the marker's path as [`Sent::withheld`] alone, for [`marked`] to write unless its send of
/// the PC's build lands, and no end to clear, whatever globs it has. A run with no output globs and no failure output globs carries none, and reads neither the
/// pending marker nor the record of the work folder's last complete outputs pull. One with either reads both, asking for
/// every output that differs from the PC's ([`Sent::full`]) when the marker is there or that record
/// ([`v1::outputs_from_path`]) names another builder, builds the manifest over both lists ([`manifest_over`]), polling
/// the console interrupt as it hashes and taking each hash the worktree's hash cache holds at the file's stamp, unless
/// the marker is there, saves the cache that build leaves, whatever the run's end, unless it equals the one it read or
/// the route withheld the run's outputs or its bins ([`RemoteCall::bins_withheld`]),
/// and, unless the route withheld its outputs, records the marker's path for [`marked`] to write once the snapshot is
/// pushed. A run with only failure output globs does so too: a failed command brings back the
/// files under them, and a passing one nothing. When the build over both lists fails and one over the output globs
/// alone does not, the failure output globs are dropped from the run call, said in a line, and that manifest is sent; a
/// run with no output globs then carries nothing, as one with no globs at all. When the output globs alone fail too,
/// the run ends as one whose manifest could not be built, and says no such line. A manifest that cannot be built is kept for the
/// outputs step, saves no cache, and the run call then carries no globs. Else the interrupt that ended the build.
pub(super) fn sent<'a>(attempt: &mut Attempt<'_, 'a>) -> Result<Sent<'a>, End> {
    let call: &RemoteCall<'a> = attempt.call;
    let mut sent = Sent::nothing();
    if call.outputs_withheld {
        sent.withheld = Some(v1::outputs_pending_path(call.state_dir, call.base_key()));
    }
    if call.outputs.is_empty() && call.failure_outputs.is_empty() {
        return Ok(sent);
    }
    let marker = v1::outputs_pending_path(call.state_dir, call.base_key());
    let marker_full = pending(&marker);
    let from = v1::outputs_from_path(call.state_dir, call.base_key());
    // Only a run with output globs records its builder, so only one is held to the switch: a failure-only run brings
    // nothing back and would otherwise send full for good.
    let full = marker_full || (!call.outputs.is_empty() && !pulled_by(&from, &call.builder.alias));
    let hashes = v1::outputs_hashes_path(call.state_dir, call.builder.id.as_deref(), call.key);
    // The marker's full send is the recovery path: it reuses no hash that may be wrong, and its own then replace the
    // cache's. A run sent full only because another builder made the last pull is not: the cache holds this PC's own
    // hashes, which hold whichever builder the run goes to.
    let previous = if marker_full { None } else { HashCache::load(&hashes) };
    let none = HashCache::default();
    let cache = previous.as_ref().unwrap_or(&none);
    let lists = (call.outputs, call.failure_outputs);
    let manifested = manifest_over(Path::new(call.root), lists, MANIFEST_LIMIT, cache, || attempt.go_on().is_ok());
    if let Some(why) = &manifested.dropped {
        attempt.say(format!("gate: failure outputs not asked for this run: {why}"));
    }
    let failure_globs: &'a [String] = if manifested.dropped.is_some() { &[] } else { call.failure_outputs };
    // A withheld run's marker lives in `sent.withheld` alone, so a landed send of the PC's build leaves none to write.
    let marker = (!call.outputs_withheld).then_some(marker);
    match manifested.built {
        None => return Ok(sent),
        Some(Ok((line, files, next))) => {
            // A withheld run's manifest covers its non-bin and failure output globs alone, and one whose bins were withheld
            // covers no bin glob: saved, either would replace hashes the next run needs, which would then hash every file
            // again.
            if !call.outputs_withheld && !call.bins_withheld && previous.as_ref() != Some(&next) {
                next.save(&hashes);
            }
            sent.globs = call.outputs;
            sent.failure_globs = failure_globs;
            sent.full = full;
            sent.manifest = Some(Arc::from(line));
            sent.built = Ok(files);
        }
        Some(Err(Unbuilt::Interrupted)) => return Err(End::Interrupted),
        Some(Err(Unbuilt::Failed(reason))) => sent.built = Err(reason),
    }
    sent.marker = marker;
    Ok(sent)
}

/// Writes the pending marker `sent` records, once the snapshot is pushed and before the run call, so a run the client
/// sends after the push leaves it on every end but a passing run whose box packed nothing, and a run refused before
/// the push, at the preflight or by the parity check, leaves none. A run with no output globs and no failure output
/// globs records none, nor does one with only failure output globs whose manifest could not be built, unless the route
/// withheld its outputs, whose marker no end clears and which a landed send of the PC's build takes out. A run with
/// only failure output globs records it as one with output globs does. Else why it could not be written.
pub(super) fn marked(sent: &Sent<'_>) -> Result<(), End> {
    match sent.marker.as_ref().or(sent.withheld.as_ref()) {
        Some(marker) => mark_pending(marker).map_err(End::Failed),
        None => Ok(()),
    }
}

/// The end of `attempt`'s run once its sync-back ended it `synced`, its run call having ended as `ran` says, and the
/// box having said it `brought` its outputs or not, for a run that carried `sent`: the outputs step of a run with output
/// globs or failure output globs; a run with neither, or with only failure output globs whose manifest was not built,
/// has none. A run whose passing status the sync-back turned to 1 says its outputs were not brought back, for the
/// sync-back's reason ([`turned_reason`]). A passing run whose manifest was not built, or whose box said no outputs
/// line the client accepts, says why and ends 1. A passing run whose box packed an archive fetches it, as [`fetched`]
/// says. A passing run whose box packed nothing first records its builder as the work folder's last complete outputs
/// pull ([`recorded`]), then removes the pending marker and the outputs cap record ([`uncapped`]), unless the route
/// withheld its outputs, when it touches neither; a record it cannot write is said and leaves the marker, so the next
/// run is full, while one that cannot be removed is said and the run's status stands. A withheld run whose send of the
/// PC's build landed has no marker, but still its outputs step. The other ends that do not reach [`fetched`] leave
/// both. A run whose command failed brings back its test reports and the files under its failure output globs when its
/// box packed them, as [`reports_end`] says, keeping its status, and otherwise says nothing and leaves both. A run with
/// only failure output globs takes the same steps: its passing command's box packs nothing.
///
/// The attempt's outputs are marked brought back only when a passing run's install ends complete, as
/// [`install::installed`] says, or when its box packed nothing for a manifest that held files under its output globs
/// ([`holds_outputs`]); never when the box said it skipped outputs for names this PC cannot take, nor for a run whose
/// bin globs the route withheld ([`RemoteCall::bins_withheld`], [`RemoteCall::outputs_withheld`]), whose other globs'
/// files still come back, nor for a failed run, whatever its reports' install did. Every other end marks them not
/// brought back.
pub(super) fn ended(attempt: &mut Attempt<'_, '_>, sent: &Sent<'_>, ran: &Ran<'_>, synced: Synced, brought: Option<&Brought>) -> End {
    let (end, complete) = step_end(attempt, sent, ran, synced, brought);
    let withheld = attempt.call.bins_withheld || attempt.call.outputs_withheld;
    attempt.brought_back = Some(complete && !ran.names_skipped && !withheld);
    end
}

/// Why the outputs of a run whose command ended `status` were not brought back once its sync-back ended as `synced`:
/// for a passing run the sync-back turned to 1, the sync-back's own reason, and for a single repository's, whose
/// sync-back gives none, the remote changes that were not applied. `None` for any other end.
fn turned_reason(status: i64, synced: &Synced) -> Option<&'static str> {
    (status == 0 && matches!(synced.end, End::Status(1))).then(|| synced.reason.unwrap_or(REMOTE_CHANGES_NOT_APPLIED))
}

/// Why a single repository's passing run that its sync-back turned to 1 brings no outputs back.
const REMOTE_CHANGES_NOT_APPLIED: &str = "the remote changes were not applied";

/// The end of the outputs step [`ended`] says, and whether it left the PC every output the box packed or found the PC
/// holding them all, the box's names skip aside: never for a failed run, whose end [`reports_end`] gives. A passing run
/// whose box packed nothing and whose outputs the route did not withhold also records its builder as the work folder's
/// last complete outputs pull ([`recorded`]) before it clears the marker, for a run with output globs: a failure-only
/// run brings nothing back ([`holds_outputs`]). A record that cannot be written is said, and the marker is left, so the
/// next run asks for every output that differs rather than send a stale builder's changed set.
fn step_end(attempt: &mut Attempt<'_, '_>, sent: &Sent<'_>, ran: &Ran<'_>, synced: Synced, brought: Option<&Brought>) -> (End, bool) {
    let reason = turned_reason(ran.status, &synced);
    let synced = synced.end;
    let End::Status(now) = &synced else {
        return (synced, false);
    };
    if !sent.stepped() {
        return (synced, false);
    }
    // The marker is only ever cleared here, and a withheld run's never is: `sent.withheld` stays out of it.
    let marker = sent.marker.as_deref();
    if let Some(reason) = reason {
        attempt.say(not_brought_back(Bringing::Outputs, reason));
        return (synced, false);
    }
    if *now != 0 {
        return reports_end(attempt, sent, ran, (marker, *now), brought);
    }
    let reason = match (&sent.built, brought) {
        (Err(reason), _) => format!("the manifest could not be built: {reason}"),
        // The box said the cross build this call sent brought nothing back, and the passing command keeps its status.
        (Ok(_), None) if ran.cross_not_brought_back && attempt.call.cross_build.is_some() => return (synced, false),
        (Ok(_), None) => NO_OUTPUTS_LINE.to_owned(),
        (Ok(files), Some(Brought::Archive { count, size, .. })) => {
            let kept = Kept {
                globs: sent.globs,
                files,
                marker,
                packed: Packed::Archive { count: *count, size: *size },
                reports: None,
            };
            return fetched(attempt, &kept, ran, synced);
        }
        (Ok(files), Some(Brought::Nothing)) => {
            if !attempt.call.outputs_withheld {
                // The record goes before the marker's clear: a gate killed between the two, or a record it cannot
                // write, leaves the marker, so the next run is full rather than the old builder's changed set.
                // A failure-only run has no output globs, so it completed no outputs pull and records no builder.
                let written = sent.globs.is_empty()
                    || match recorded(attempt) {
                        Ok(()) => true,
                        Err(why) => {
                            attempt.say(format!("gate: {why}"));
                            false
                        }
                    };
                if written
                    && let Some(marker) = marker
                    && let Err(why) = clear_pending(marker)
                {
                    attempt.say(format!("gate: {why}"));
                }
                // The run's outputs step ran whatever its record's write did, so the fetch cap's count in a row ends
                // with it: only the marker stays, to make the next run full.
                uncapped(attempt);
            }
            return (synced, holds_outputs(files, sent.globs));
        }
    };
    attempt.say(not_brought_back(Bringing::Outputs, &reason));
    (End::Status(1), false)
}

/// Whether the manifest `files` holds a file under the output globs `globs`: what a passing run whose box packed
/// nothing finds the PC already holding, the files only its failure output globs list left out.
fn holds_outputs(files: &Manifest, globs: &[String]) -> bool {
    Globs::new(globs).is_ok_and(|globs| files.files().any(|(path, _)| globs.matches(path)))
}

/// The end of the outputs step of a run whose command failed with the status `now`, the pending marker `marker`, whose
/// box said it `brought` its outputs or not: when the box packed an archive, the PC's manifest was built and one of the
/// run's output globs names a `TestResults` folder or the run has failure output globs, the failed run's narrowed set
/// ([`failure::failed_run_set`]) is fetched and installed as [`fetched`] says for [`Bringing::Reports`], its lines
/// naming the failed run's outputs when the set holds a failure output glob. Every end of that but a Ctrl+C or the
/// watchdog's stop keeps `now`: a failure of the pull or the install is said and never takes the command's status. Any other failed run says nothing
/// and touches neither the pending marker nor the outputs cap record. A failed run's outputs are never marked brought
/// back.
fn reports_end(
    attempt: &mut Attempt<'_, '_>,
    sent: &Sent<'_>,
    ran: &Ran<'_>,
    (marker, now): (Option<&Path>, i64),
    brought: Option<&Brought>,
) -> (End, bool) {
    let end = match narrowed_fetched(attempt, (sent, ran), (marker, now, Cause::Failed), archive_of(brought)) {
        None | Some(End::Status(_) | End::Failed(_)) => End::Status(now),
        Some(end) => end,
    };
    (end, false)
}

/// How the TRANSFER FAILED line of a killed run's pull says its command ended ([`killed_end`]).
pub(super) const KILLED_AT_ITS_CEILING: &str = "the box killed the command at its ceiling";

/// The end of the outputs step of a run whose command the box killed at its ceiling, its run `ran` ending with the
/// kill's status, whose box said it `brought` its outputs or not: for a run with an outputs step ([`Sent::stepped`]),
/// the killed run's narrowed set fetched and installed as [`reports_end`] fetches a failed run's, its lines naming the
/// killed run's outputs or test reports ([`Cause::Killed`]), when the box packed one; nothing, and no line, otherwise
/// (a box backstop kill, or a ceiling kill too near the PC's backstop, packs none). A pull that failed every attempt
/// says the TRANSFER FAILED line naming the kill ([`KILLED_AT_ITS_CEILING`], [`Attempt::say_transfer_failed`]).
/// Always [`End::Killed`], whatever the fetch, the install, the watchdog's stop or a Ctrl+C during them gives. It never
/// clears the pending marker, never touches the outputs cap record, makes no sync-back and never marks the outputs
/// brought back.
pub(super) fn killed_end(attempt: &mut Attempt<'_, '_>, sent: &Sent<'_>, ran: &Ran<'_>, brought: Option<&Brought>) -> End {
    if sent.stepped() {
        let marker = sent.marker.as_deref();
        // The run ends killed whatever the fetch gave; only a transfer that failed every attempt is said here.
        if let Some(End::TransferFailed(why)) = narrowed_fetched(attempt, (sent, ran), (marker, ran.status, Cause::Killed), archive_of(brought)) {
            attempt.say_transfer_failed(KILLED_AT_ITS_CEILING, &why);
        }
    }
    End::Killed
}

/// How the TRANSFER FAILED line of a fetch after the PC's own cut of the run call says its command ended ([`cut_end`]).
pub(super) const PC_STOPPED: &str = "the PC stopped the command";

/// How the TRANSFER FAILED line of a fetch after the run call's connection was lost says its command ended
/// ([`cut_end`]).
pub(super) const CONNECTION_LOST: &str = "the connection was lost";

/// The outputs step of a run whose run call ended before the box said its own end, its run `ran` ending with the cut's
/// status, as `cause` says it ended: the PC's own watchdog cut it, for a stall or its backstop, and stopped its command
/// ([`Cause::Killed`]), or its connection was lost after the command's start ([`Cause::Disconnected`]). For a run with
/// an outputs step ([`Sent::stepped`]) whose narrowed set holds globs, that set fetched by its name alone, with no
/// count, no size and no data channel, the outputs call asking the box to wait for the run's pack
/// ([`Attempt::cut_wait`]), and installed as [`killed_end`] installs a box-killed run's, its lines naming the set for
/// `cause`. A box that packed nothing says so in the log alone. A pull that failed every attempt, or one the box could
/// not wait for, says the TRANSFER FAILED line naming how the command ended, `ended` ([`PC_STOPPED`],
/// [`CONNECTION_LOST`]). The caller keeps the cut's own end whatever the fetch, the install, the watchdog's stop or a
/// Ctrl+C during them gives. It never clears the pending marker, never touches the outputs cap record, makes no
/// sync-back and never marks the outputs brought back.
pub(super) fn cut_end(attempt: &mut Attempt<'_, '_>, sent: &Sent<'_>, ran: &Ran<'_>, (cause, ended): (Cause, &str)) {
    if sent.stepped() {
        let marker = sent.marker.as_deref();
        let packed = Packed::Cut(attempt.cut_wait);
        if let Some(End::TransferFailed(why)) = narrowed_fetched(attempt, (sent, ran), (marker, ran.status, cause), Some(packed)) {
            attempt.say_transfer_failed(ended, &why);
        }
    }
}

/// What an outputs pull knows of the archive it fetches ([`Kept`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Packed {
    /// The archive the box said it packed: its file count and, when it said one, its size in bytes.
    Archive { count: u64, size: Option<u64> },
    /// A fetch after the PC's own cut of the run call or after its lost connection ([`cut_end`]), whose box said nothing
    /// of what it packed: its count and size are unknown, and its outputs call asks the box to wait this long for the
    /// run's pack, with no data channel.
    Cut(Duration),
}

impl Packed {
    /// The files the box said the archive holds; `None` for a fetch after a cut or a lost connection.
    fn count(self) -> Option<u64> {
        match self {
            Packed::Archive { count, .. } => Some(count),
            Packed::Cut(_) => None,
        }
    }

    /// The archive's size in bytes, when the box said it; `None` for a fetch after a cut or a lost connection.
    fn size(self) -> Option<u64> {
        match self {
            Packed::Archive { size, .. } => size,
            Packed::Cut(_) => None,
        }
    }

    /// How long the outputs call asks the box to wait for the run's pack: only for a fetch after a cut or a lost
    /// connection.
    fn cut_wait(self) -> Option<Duration> {
        match self {
            Packed::Archive { .. } => None,
            Packed::Cut(wait) => Some(wait),
        }
    }
}

/// The archive the box said it `brought`, as [`narrowed_fetched`] takes it; `None` unless it packed one.
fn archive_of(brought: Option<&Brought>) -> Option<Packed> {
    match brought {
        Some(Brought::Archive { count, size, .. }) => Some(Packed::Archive { count: *count, size: *size }),
        _ => None,
    }
}

/// The end [`fetched`] gives for the narrowed set of a run that ended at `now` as `cause` says, with the pending marker
/// `marker`, for the archive `packed` says: `None`, nothing fetched and nothing said, unless there is an archive to
/// fetch, the PC's manifest was built and one of the run's output globs names a `TestResults` folder or the run has
/// failure output globs; else the narrowed set ([`failure::failed_run_set`]) fetched and installed as [`fetched`] says
/// for [`Bringing::Reports`], its lines naming the run's outputs when the set holds a failure output glob, else its
/// test reports. A fetch after the PC's own cut or after a lost connection ([`Packed::Cut`]) asks the box to wait for
/// the run's pack.
fn narrowed_fetched(
    attempt: &mut Attempt<'_, '_>,
    (sent, ran): (&Sent<'_>, &Ran<'_>),
    (marker, now, cause): (Option<&Path>, i64, Cause),
    packed: Option<Packed>,
) -> Option<End> {
    let (Ok(files), Some(packed)) = (&sent.built, packed) else {
        return None;
    };
    // Output globs that cannot be matched name no `TestResults` folder, as an empty list names none.
    let outputs = Globs::new(sent.globs).or_else(|_| Globs::new(&[]));
    let failure_globs = Some(sent.failure_globs)
        .filter(|globs| !globs.is_empty())
        .and_then(|globs| Globs::new(globs).ok());
    let reports = outputs.ok().and_then(|outputs| outputs.test_results_only());
    let narrowed = failure::failed_run_set(reports.as_ref(), failure_globs.as_ref())?;
    let named = if failure_globs.is_some() {
        Narrowed::Outputs
    } else {
        Narrowed::TestReports
    };
    let kept = Kept {
        globs: sent.globs,
        files,
        marker,
        packed,
        reports: Some((&narrowed, named, cause)),
    };
    Some(fetched(attempt, &kept, ran, End::Status(now)).0)
}

/// What an outputs pull brings back, which its lines, its install and the records it keeps follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bringing {
    /// A passing run's outputs, under every output glob of the run.
    Outputs,
    /// A failed, killed or disconnected run's narrowed set: its outputs under the globs that name a `TestResults` folder
    /// ([`Globs::test_results_only`]) and under its failure output globs, which the lines name as [`Narrowed`] and
    /// [`Cause`] say. Their pull and install keep the run's end, leave the outputs cap record and never clear the
    /// pending marker.
    Reports(Narrowed, Cause),
}

/// What a failed, killed or disconnected run's narrowed set holds, which the lines of its pull and install name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Narrowed {
    /// The globs that name a `TestResults` folder alone: the run's test reports.
    TestReports,
    /// A failure output glob among them: the run's outputs.
    Outputs,
}

/// How the run whose narrowed set is brought back ended, which the lines of its pull and install name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// Its command exited non-zero: the failed run's.
    Failed,
    /// The box killed its command at its ceiling, or the PC's own watchdog cut its run call for a stall or its backstop
    /// and stopped it: the killed run's.
    Killed,
    /// The run call's connection was lost after the command's start, before the box said its own end: the disconnected
    /// run's.
    Disconnected,
}

impl Bringing {
    /// What the pull's lines and the install's success line say they bring: `outputs`, or the failed, killed or
    /// disconnected run's
    /// ([`Bringing::narrowed`]).
    pub(super) fn pulled(self) -> &'static str {
        match self {
            Bringing::Outputs => "outputs",
            Bringing::Reports(narrowed, cause) => Bringing::narrowed(narrowed, cause),
        }
    }

    /// What the lines saying what was not brought back name: `remote outputs`, or the failed, killed or disconnected
    /// run's
    /// ([`Bringing::narrowed`]).
    pub(super) fn unbrought(self) -> &'static str {
        match self {
            Bringing::Outputs => "remote outputs",
            Bringing::Reports(narrowed, cause) => Bringing::narrowed(narrowed, cause),
        }
    }

    /// The words the pull's hang hint names its phase with, before the builder's alias: `pulling` what the pull brings
    /// ([`Bringing::pulled`]) `from`.
    pub(super) fn pulling_from(self) -> String {
        format!("pulling {} from", self.pulled())
    }

    /// What the watchdog's line says a fetch it stopped was doing: fetching the outputs, or the failed, killed or
    /// disconnected run's
    /// ([`Bringing::narrowed`]).
    fn fetching(self) -> String {
        match self {
            Bringing::Outputs => "fetching the outputs".to_owned(),
            Bringing::Reports(narrowed, cause) => format!("fetching {}", Bringing::narrowed(narrowed, cause)),
        }
    }

    /// What the lines of a failed, killed or disconnected run's pull and install call what they bring back: its test reports, or
    /// its outputs when its narrowed set holds a failure output glob, named for how the run ended (`cause`).
    fn narrowed(narrowed: Narrowed, cause: Cause) -> &'static str {
        match (narrowed, cause) {
            (Narrowed::TestReports, Cause::Failed) => "the failed run's test reports",
            (Narrowed::Outputs, Cause::Failed) => "the failed run's outputs",
            (Narrowed::TestReports, Cause::Killed) => "the killed run's test reports",
            (Narrowed::Outputs, Cause::Killed) => "the killed run's outputs",
            (Narrowed::TestReports, Cause::Disconnected) => "the disconnected run's test reports",
            (Narrowed::Outputs, Cause::Disconnected) => "the disconnected run's outputs",
        }
    }
}

/// What the outputs step of a run whose box packed an archive keeps for its pull and install: the run's output globs,
/// the PC's manifest and the pending marker, `None` for a run whose outputs the route withheld, whose marker no end
/// clears; what it knows of the archive ([`Packed`]): the files the box said it packed and the archive's size in bytes
/// when it said one, or, for a fetch after the PC's own cut or a lost connection, whose box said nothing, how long its
/// outputs call asks the box to wait for the run's pack; and, for a failed, killed or disconnected run, its narrowed set ([`narrowed_fetched`]), which the
/// install is held to, what the set holds and how the run ended.
struct Kept<'k> {
    globs: &'k [String],
    files: &'k Manifest,
    marker: Option<&'k Path>,
    packed: Packed,
    reports: Option<(&'k Globs, Narrowed, Cause)>,
}

impl Kept<'_> {
    /// What the pull brings: a failed, killed or disconnected run's narrowed set when it carries one, else outputs.
    fn bringing(&self) -> Bringing {
        self.reports
            .map_or(Bringing::Outputs, |(_, narrowed, cause)| Bringing::Reports(narrowed, cause))
    }
}

/// Each tree the box checked the run out in, as [`trees`] places it in the work folder of `location`, with the PC root
/// it stands for: the main repo's tree with the worktree root, then each sibling's with the sibling's root, in the
/// pair's order. A sibling's output is never brought back; its tree is here for a main repo's file that records it.
///
/// # Panics
///
/// When the location's pair names another number of siblings than the call carries: the location is built from the
/// call's siblings, so that is a bug, and a sibling paired with no root would keep its box path unseen.
pub(super) fn box_trees<'a>(location: &Location, call: &RemoteCall<'a>) -> (String, Vec<(String, &'a str)>) {
    let names: Vec<&str> = location.pair.iter().flat_map(|pair| pair.siblings.iter().map(String::as_str)).collect();
    assert_eq!(
        names.len(),
        call.siblings.len(),
        "the run's Pair names {} siblings but the call carries {}",
        names.len(),
        call.siblings.len()
    );
    let siblings: Vec<(&str, &'a str)> = names.into_iter().zip(call.siblings.iter().map(Sibling::root)).collect();
    let leaf = location.pair.as_ref().map_or(call.leaf, |pair| pair.leaf.as_str());
    let ((main, _), siblings) = trees_of(&location.work, leaf, call.root, &siblings, location.form);
    (main, siblings)
}

/// Each tree a routed run is checked out in, as [`trees`] places it in the work folder `work` of a box reading paths
/// under `form`, with the PC root it stands for: the main repo's tree (`work` itself with no sibling, else
/// `{work}\{leaf}`, `/` under [`PathForm::Unix`]) with `main_root`, then each of `siblings`, a folder name and its root,
/// in order. The outputs' install ([`box_trees`]) and the path-map word ([`super::box_trees`]) both pair the trees
/// through this.
pub(super) fn trees_of<'a>(
    work: &str,
    leaf: &str,
    main_root: &'a str,
    siblings: &[(&str, &'a str)],
    form: PathForm,
) -> ((String, &'a str), Vec<(String, &'a str)>) {
    let names: Vec<&str> = siblings.iter().map(|(name, _)| *name).collect();
    let pair = (!names.is_empty()).then_some((leaf, names.as_slice()));
    let (main, trees) = trees(work, pair, form);
    ((main, main_root), trees.into_iter().zip(siblings.iter().map(|(_, root)| *root)).collect())
}

/// The outputs call of a run whose box packed an archive, `synced` its end so far: the archive the run's own
/// key and nonce name, never the box's line, is fetched raw into the worktree's `.tmp` folder, which is held until this
/// run's end. One fetched whole is installed, as [`install::installed`] says, through a stage folder beside it named
/// for the same key and nonce. A fetch the watchdog stops says the watchdog's line and ends the run killed; a Ctrl+C
/// ends it as an interrupt, with no `stop` call; any other failure says why, the box's last standard error line when it
/// said one, and fails the run, but one whose archive passed the fetch cap installs nothing and is judged as [`capped`]
/// says. Each of these removes what was fetched, and says so when it cannot; each says the outputs were not brought back
/// but the interrupt. The worktree's outputs cap record ([`uncapped`]) is removed once the fetch ends whole, before the
/// install, and on every other end but the cap and a Ctrl+C during the fetch; a run whose outputs the route withheld
/// leaves it as it is on every end. With the end, whether the install was complete; a fetch that did not end whole
/// installs nothing.
///
/// The pull says its start ([`pull_start_line`]) before the outputs call, and its progress while it runs, as the call's
/// watch does; one that did not end whole says how long it ran and what it received ([`pull_ended_line`]) before any
/// other line of its end.
///
/// A failed or box-killed run's test reports (a `kept` carrying their narrowed globs, [`Bringing::Reports`]) are pulled
/// and installed the same way, each line naming them, but the outputs cap record is neither removed nor counted on any
/// end, a fetch past the cap only says so, and the install is held to the narrowed globs; the ends that fail a passing
/// run are handed back as they are, and [`reports_end`] turns them to the command's status, while [`killed_end`] turns
/// every one of them to [`End::Killed`].
///
/// The narrowed set of a run whose run call the PC's own watchdog cut, or whose connection was lost after its command
/// started (a `kept` with a cut wait, [`Packed::Cut`]), is fetched the same way, by the same name, with no count or size
/// said, its outputs call asking the box to wait for the run's pack and dialling no data channel. A box that says it
/// packed nothing on the call's first attempt installs nothing and is said in the log alone; one that says so on a
/// retry, or that the run was still going when its wait ran out, fails the pull as a transfer that failed every attempt
/// ([`retried_call`]), which [`cut_end`] says; its caller keeps the run's own end whatever this gives, [`End::Killed`]
/// for a cut and [`End::Lost`] for a lost connection.
fn fetched(attempt: &mut Attempt<'_, '_>, kept: &Kept<'_>, ran: &Ran<'_>, synced: End) -> (End, bool) {
    // The install stamps each file the run wrote with the snapshot time; an attempt past its run without one is a bug of
    // the client's, which pulls nothing rather than stamp the outputs with another time.
    let Some(snapshot) = attempt.snapshot_taken else {
        let reason = "the attempt reached its outputs with no snapshot time, which the install stamps each file the run wrote with";
        attempt.say(not_brought_back(kept.bringing(), reason));
        return (End::Failed(reason.to_owned()), false);
    };
    let started = Instant::now();
    let bringing = kept.bringing();
    attempt.say(pull_start_line(bringing, attempt.call.host(), kept.packed.count(), kept.packed.size()));
    let name = archive_file_name(attempt.call.key, ran.nonce);
    let tmp = Path::new(attempt.call.root).join(TMP);
    let mut archive = Archive::new(Path::new(attempt.call.root), tmp.join(&name));
    let limits = attempt.limits_for("outputs");
    let pull = client::Pull {
        total: kept.packed.size(),
        started,
        bringing,
        cut_wait: kept.packed.cut_wait(),
    };
    let retried = retried_call(attempt, (ran.location, &name), &mut archive, (limits, pull), bringing);
    let (called, exhausted) = match retried {
        Ok((called, exhausted)) => (Ok(called), exhausted),
        Err(end) => (Err(end), false),
    };
    attempt.split.outputs = Some(started.elapsed());
    // The fetch alone runs to the archive's last byte; one that wrote none, to the call's end.
    let pulled = attempt
        .pulled_last
        .map_or_else(|| started.elapsed(), |last| last.saturating_duration_since(started));
    // A Ctrl+C raised by the call's end is read once, so the early end's line and `judged` agree on a pull not whole.
    let interrupted = attempt.go_on().is_err();
    match &called {
        Ok(called) if pulled_whole(called, interrupted) => {
            if let Some(line) = channel_pull_line(called) {
                attempt.logged(&line);
            }
        }
        _ => attempt.say(pull_ended_line(bringing, pulled, attempt.pulled_bytes)),
    }
    match called {
        // A fetch after the PC's cut, whose box said it packed nothing, installs nothing and says so in the log alone.
        Ok(called) if matches!(kept.packed, Packed::Cut(_)) && pulled_whole(&called, interrupted) && packed_nothing(called.outputs.as_ref()) => {
            attempt.logged(&format!("gate: the builder packed none of {}", bringing.pulled()));
            removed(attempt, &archive, PARTIAL);
            (synced, false)
        }
        // `judged` hands back the run's end so far only when the archive was fetched whole, and `called` a cut when it
        // was not: an archive past the fetch cap installs nothing.
        Ok(called) => {
            let whole = pulled_whole(&called, interrupted);
            match judged(attempt, (&archive, bringing), (&called, exhausted), synced, interrupted) {
                End::Status(_) if whole => {
                    // The fetch ended whole, under the cap: how the install ends no longer bears on the count, which a
                    // failed run's pull never does, nor a withheld run's.
                    if bringing == Bringing::Outputs && !attempt.call.outputs_withheld {
                        uncapped(attempt);
                    }
                    let (main_tree, sibling_trees) = box_trees(ran.location, attempt.call);
                    let fetched = Fetched {
                        archive: &archive,
                        stage: tmp.join(format!("{}-{}", attempt.call.key, ran.nonce)),
                        marker: kept.marker,
                        manifest: kept.files,
                        globs: kept.globs,
                        count: kept.packed.count(),
                        main_tree,
                        sibling_trees,
                        started,
                        snapshot,
                        pulled,
                        reports: kept.reports,
                    };
                    install::installed(attempt, &fetched)
                }
                end => (settled(attempt, bringing, called.cut, end), false),
            }
        }
        Err(End::Failed(reason)) => {
            let end = unfetched(attempt, (&archive, bringing), &reason, End::Status(1));
            (settled(attempt, bringing, None, end), false)
        }
        Err(end) => {
            removed(attempt, &archive, PARTIAL);
            (settled(attempt, bringing, None, end), false)
        }
    }
}

/// The outputs call to the builder at `location` for the archive `name`, made by [`Attempt::outputs_call`] into
/// `archive`, watched by `limits` as the pull `pull` of what `bringing` names, and made again as
/// [`Attempt::transfer_call`] makes a transfer after ssh's own failure status, each retry said with the line the
/// failure gives. Three answers fail the pull as [`End::TransferFailed`]: a retry the box answers that the archive does
/// not exist, as it removes the archive once it sent it all, for the first call's failure; for a fetch after the PC's
/// own cut ([`client::Pull::cut_wait`]), a retry the box answers `gate-remote-outputs: 0`, the archive gone with the
/// call before it, for the first call's failure too; and, for such a fetch, the box's answer that the archive is not
/// finished, the run still going when its wait ran out, for that answer. What the pull received is summed over
/// every call. The call that counts, and whether it failed as a connection fails with no retry left; else that end, why
/// the file or the call could not be made, or the interrupt.
fn retried_call(
    attempt: &mut Attempt<'_, '_>,
    (location, name): (&Location, &str),
    archive: &mut Archive,
    (limits, pull): (Limits, client::Pull),
    bringing: Bringing,
) -> Result<(Called, bool), End> {
    let mut received = 0;
    let transferred = attempt.transfer_call(
        SSH_FAILED,
        Watch::Fetch(limits, None),
        |attempt, watch| {
            let called = attempt.outputs_call(location, name, archive, watch, pull);
            received += attempt.pulled_bytes;
            called
        },
        |called| unbrought(bringing, &failure(called)),
    );
    attempt.pulled_bytes = received;
    match transferred? {
        Transferred {
            called, first: Some(first), ..
        } if archive_gone(&called) => Err(End::TransferFailed(first)),
        // A fetch after the PC's cut whose retry finds nothing packed lost the archive with the call before it.
        Transferred {
            called, first: Some(first), ..
        } if pull.cut_wait.is_some() && packed_nothing(called.outputs.as_ref()) => Err(End::TransferFailed(first)),
        // A fetch after the PC's cut whose box's wait ran out before the run's pack ended fails as a transfer does.
        Transferred { called, .. } if pull.cut_wait.is_some() && not_finished(&called) => {
            Err(End::TransferFailed(unbrought(bringing, &failure(&called))))
        }
        Transferred { called, exhausted, .. } => Ok((called, exhausted)),
    }
}

/// Whether the outputs call that ended as `called` failed for the box's answer, on any line it said, that the archive
/// is not finished: the run that packs it was still going when the call's wait ran out.
fn not_finished(called: &Called) -> bool {
    called.status != 0
        && called
            .said()
            .any(|line| line.starts_with("gate: remote outputs archive ") && line.contains(" is not finished: "))
}

/// Whether the outputs call that ended as `called` failed for the box's answer, on any line it said, that the archive
/// does not exist.
fn archive_gone(called: &Called) -> bool {
    called.status != 0
        && called
            .said()
            .any(|line| line.starts_with("gate: remote outputs archive ") && line.ends_with(" does not exist"))
}

/// Why the outputs call that ended as `called`, neither whole nor cut, failed: the box's last standard error line,
/// its first [`FAILURE_BYTES`], or its status when it said none.
fn failure(called: &Called) -> String {
    match &called.last_error {
        Some(line) => first_bytes(line, FAILURE_BYTES).to_owned(),
        None => format!("the outputs call failed (status {})", called.status),
    }
}

/// Whether the outputs call that ended as `called` brought its archive whole: it ended 0, uncut, no Ctrl+C was raised
/// by its end (`interrupted`), and, for a call whose archive came over a data channel, the box's own line on the call's
/// ssh stderr says the bytes and SHA-256 the PC counted ([`channel_whole`]). [`judged`] hands back the run's end so far
/// for such a pull alone.
fn pulled_whole(called: &Called, interrupted: bool) -> bool {
    !interrupted && called.cut.is_none() && called.status == 0 && channel_whole(called)
}

/// Whether what came over the outputs call's data channel is what the box says it sent: true for a call that asked for
/// no channel; for one that did, only once the PC acked a pull whose count and SHA-256 are the box's last sent line's,
/// read on ssh, never from the channel.
fn channel_whole(called: &Called) -> bool {
    match &called.channel {
        None => true,
        Some(Dialled::Pulled { bytes, sha256, .. }) => {
            let sent = channel_sent_line(*bytes, sha256);
            called.channel_sent.as_deref().is_some_and(|line| line.ends_with(&sent))
        }
        Some(_) => false,
    }
}

/// The line the log gets for the outputs call that ended as `called`, judged whole ([`pulled_whole`]), when its archive
/// came over a data channel ([`channel::pull_line`]); `None` for a call whose archive came over ssh.
fn channel_pull_line(called: &Called) -> Option<String> {
    match &called.channel {
        Some(Dialled::Pulled { bytes, took, .. }) => Some(channel::pull_line(*bytes, *took)),
        _ => None,
    }
}

/// `end`, that of a fetch of what `bringing` names that did not end whole, cut for `cut` when the client cut it, the
/// worktree's outputs cap record removed first ([`uncapped`]) unless the fetch ended at the cap or by a Ctrl+C, or
/// brought a failed run's test reports, or is a run's whose outputs the route withheld
/// ([`RemoteCall::outputs_withheld`]), whose pull never bears on the record. After every line of a fetch the watchdog
/// stopped for a stall, the builder's work volume is checked, and named when it is stuck ([`Attempt::builder_stuck`]):
/// that changes no end, nor does a Ctrl+C during the check, as the fetch had ended.
fn settled(attempt: &mut Attempt<'_, '_>, bringing: Bringing, cut: Option<Cut>, end: End) -> End {
    let counts = bringing == Bringing::Outputs && !attempt.call.outputs_withheld;
    let at_the_cap = matches!(cut, Some(Cut::ArchiveTooBig(_)));
    if counts && !at_the_cap && !matches!(end, End::Interrupted) {
        uncapped(attempt);
    }
    if matches!((cut, &end), (Some(Cut::Silent(_)), End::Killed)) {
        // The stop is the run's end whatever the check gives.
        let _ = attempt.builder_stuck();
    }
    end
}

/// The end of the outputs step once its outputs call ended as `called`, `exhausted` when it failed as a connection
/// fails with no retry left ([`retried_call`]), having written to `archive` what it brings (`bringing`), a Ctrl+C
/// raised by its end or not (`interrupted`, read once by the caller), the run's end so far `synced`: as [`fetched`]
/// says, `synced` for a pull whole ([`pulled_whole`]). A failed run's test reports past the fetch cap are said not
/// brought back, with `synced`, and no hit is counted.
pub(super) fn judged(
    attempt: &mut Attempt<'_, '_>,
    (archive, bringing): (&Archive, Bringing),
    (called, exhausted): (&Called, bool),
    synced: End,
    interrupted: bool,
) -> End {
    if pulled_whole(called, interrupted) {
        return synced;
    }
    // A Ctrl+C raised by the call's end is the run's end, however the call ended, as after the run call.
    if interrupted {
        removed(attempt, archive, PARTIAL);
        return End::Interrupted;
    }
    let fetch = (archive, bringing);
    if let Some(cut) = called.cut {
        if let Some(line) = client::watchdog_line(cut, &bringing.fetching()) {
            attempt.say(line);
            attempt.noted(called);
            return unfetched(attempt, fetch, &stopped_reason(called.received), End::Killed);
        }
        attempt.noted(called);
        if let Cut::ArchiveTooBig(_) = cut {
            if matches!(bringing, Bringing::Reports(..)) {
                return unfetched(attempt, fetch, &cut.reason("the archive"), synced);
            }
            return capped(attempt, archive, &cut.reason("the archive"), synced);
        }
        return unfetched(attempt, fetch, &cut.reason("the outputs call"), End::Status(1));
    }
    // Neither whole, nor interrupted, nor cut: the call failed. One that failed as a connection fails with no retry left
    // ends the run saying the transfer failed.
    let reason = failure(called);
    if exhausted {
        removed(attempt, archive, PARTIAL);
        return End::TransferFailed(unbrought(bringing, &reason));
    }
    unfetched(attempt, fetch, &reason, End::Status(1))
}

/// Why a fetch the watchdog stopped brings nothing back: [`STOPPED`], and, when its raw copy's count is known
/// (`received`), the bytes it had written into the archive by the cut, the whole seconds the call had run by then, at
/// least 1, and the average rate over them, each size as [`size`](super::watchdog::size) spells it.
fn stopped_reason(received: Option<client::Received>) -> String {
    let Some(client::Received { bytes, after }) = received else {
        return STOPPED.to_owned();
    };
    let seconds = after.as_secs().max(1);
    let (fetched, rate) = (super::watchdog::size(bytes), super::watchdog::size(bytes / seconds));
    format!("{STOPPED} after {fetched} in {seconds} s ({rate}/s)")
}

/// The end of a fetch cut for the archive it passed, `reason` saying so, the run's end so far `synced`: the outputs are
/// said not brought back, `archive` is removed and the hit is counted in the worktree's outputs cap record. The first
/// hit in a row keeps the run's status: the box's work is sound, the archive of it is not, and the next routed run asks
/// for it again. A later hit in a row says the cap was passed again and fails the run. A run whose outputs the route
/// withheld ([`RemoteCall::outputs_withheld`]) counts no hit and keeps its status: its marker makes every such run ask
/// for everything again, so its hits would fail a run of sound work.
fn capped(attempt: &mut Attempt<'_, '_>, archive: &Archive, reason: &str, synced: End) -> End {
    let end = unfetched(attempt, (archive, Bringing::Outputs), reason, synced);
    if attempt.call.outputs_withheld {
        return end;
    }
    let hits = counted_hit(attempt);
    if hits < 2 {
        return end;
    }
    attempt.say(format!(
        "gate: the builder's outputs passed the cap again, {hits} runs in a row; this run fails"
    ));
    End::Status(1)
}

/// The cap hits in a row of the worktree's outputs cap record once this one is added, the record written with them. A
/// record that is missing or cannot be read holds none; one that cannot be written is said, and the count stands.
fn counted_hit(attempt: &mut Attempt<'_, '_>) -> u64 {
    let path = v1::outputs_capped_path(attempt.call.state_dir, attempt.call.builder.id.as_deref(), attempt.call.key);
    let hits = hits_read(&path).saturating_add(1);
    if let Err(error) = v1::write_outputs_capped(&path, &v1::OutputsCappedRecord { hits }) {
        attempt.say(format!("gate: cannot write the outputs cap record {}: {error}", path.display()));
    }
    hits
}

/// The hits the outputs cap record at `path` holds: a link or junction at its name is read as itself, and at most
/// [`CAP_RECORD_BYTES`] of it. One that is missing, cannot be opened or read, or is not of its format holds none.
fn hits_read(path: &Path) -> u64 {
    let Ok(file) = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path) else {
        return 0;
    };
    let mut bytes = Vec::new();
    if file.take(CAP_RECORD_BYTES).read_to_end(&mut bytes).is_err() {
        return 0;
    }
    v1::outputs_capped_record(&bytes).map_or(0, |record| record.hits)
}

/// Removes the worktree's outputs cap record, its outputs step having ended other than at the fetch cap; one already
/// gone counts as removed, and one that cannot be removed is said and changes no end. Never called for a run whose
/// outputs the route withheld, which leaves the record as it is.
pub(super) fn uncapped(attempt: &mut Attempt<'_, '_>) {
    let path = v1::outputs_capped_path(attempt.call.state_dir, attempt.call.builder.id.as_deref(), attempt.call.key);
    if let Err(error) = fs::remove_file(&path)
        && error.kind() != io::ErrorKind::NotFound
    {
        attempt.say(format!("gate: cannot remove the outputs cap record {}: {error}", path.display()));
    }
}

/// Says what the pull brings (`bringing`) was not brought back, for `reason`, and removes what `archive` holds of it;
/// `end`.
fn unfetched(attempt: &mut Attempt<'_, '_>, (archive, bringing): (&Archive, Bringing), reason: &str, end: End) -> End {
    attempt.say(not_brought_back(bringing, reason));
    removed(attempt, archive, PARTIAL);
    end
}

/// Removes what `archive`, called `which` ([`Archive::remove`]), holds of a fetch; a removal that fails is said, and
/// changes no end.
pub(super) fn removed(attempt: &mut Attempt<'_, '_>, archive: &Archive, which: &str) {
    if let Err(why) = archive.remove(which) {
        attempt.say(format!("gate: {why}"));
    }
}

/// The manifest a run with output or failure output globs sends, and what its run call carries of them.
#[derive(Debug, PartialEq, Eq)]
struct Manifested {
    /// The manifest line, the manifest it holds and the hash cache its build leaves ([`manifest_line`]); else why it was
    /// not built. `None` for a run with no output globs whose failure output globs were dropped: it carries nothing.
    built: Option<Result<(String, Manifest, HashCache), Unbuilt>>,
    /// Why the run's failure output globs were dropped from its run call: the reason the build over both lists failed.
    /// `None` when the run carries them, or has none.
    dropped: Option<String>,
}

/// The manifest of the files under the output globs `outputs` and the failure output globs `failure` in the worktree
/// `root`, built as [`manifest_line`] builds one, held to `cap` bytes. A build over both lists that fails for any reason
/// but an interrupt is built again over `outputs` alone; when that build is made, the failure output globs are dropped
/// from the run. A run with no output globs then builds nothing and carries nothing. When the build over `outputs`
/// alone fails too, nothing is dropped: the run ends as one whose manifest could not be built, for the reason that
/// build gave, since the failure output globs were not the cause; an interrupt of it is the build's end. A failure output glob so never fails a
/// manifest the output globs alone fit.
fn manifest_over(root: &Path, (outputs, failure): (&[String], &[String]), cap: usize, cache: &HashCache, go_on: impl Fn() -> bool) -> Manifested {
    let listed: Vec<String> = outputs.iter().chain(failure).cloned().collect();
    let reason = match manifest_line(root, &listed, cap, cache, &go_on) {
        Err(Unbuilt::Failed(reason)) if !failure.is_empty() => reason,
        built => {
            return Manifested {
                built: Some(built),
                dropped: None,
            };
        }
    };
    if outputs.is_empty() {
        return Manifested {
            built: None,
            dropped: Some(reason),
        };
    }
    match manifest_line(root, outputs, cap, cache, &go_on) {
        Ok(built) => Manifested {
            built: Some(Ok(built)),
            dropped: Some(reason),
        },
        Err(Unbuilt::Interrupted) => Manifested {
            built: Some(Err(Unbuilt::Interrupted)),
            dropped: None,
        },
        Err(Unbuilt::Failed(alone)) => Manifested {
            built: Some(Err(Unbuilt::Failed(alone))),
            dropped: None,
        },
    }
}

/// The fewest files the cache holds among a walk's files before their cached stamps are checked on threads: below it,
/// opening each file in turn costs little enough that the threads would only add their own cost.
const THREADED_FROM: usize = 64;

/// The most threads that check cached files at once: opening a file waits on the system and the virus scanner, not the
/// processor, and 16 threads were measured no faster than 8.
const STAMPING_THREADS: usize = 8;

/// How long the calling thread waits for a worker's report before asking `go_on` again.
const STAMP_POLL: Duration = Duration::from_millis(100);

/// The manifest line, newline included, of the files under `globs` in the worktree `root`, the manifest it holds, and
/// the hash cache the next build may reuse. When `cache` holds at least [`THREADED_FROM`] of the walk's files, workers
/// first open each cached file, with no `go_on` before each open, on up to [`STAMPING_THREADS`] threads
/// ([`cached_stamps`]), and take its cached hash when the handle reads the cached stamp, which the folder listing the
/// walk read can lag behind; every other file is then handled in order. In order, `go_on` is asked before a file is
/// opened and before each of its reads, the file is opened once and its stamp read from that handle
/// (`GetFileInformationByHandle`), and a cached file takes its cached hash when its handle reads the cached stamp, else
/// is hashed through that handle. A file whose stamp did not match for a worker is opened a second time in order. Every
/// file's final path is checked to be inside `root`'s. The cache returned holds each file last written at least
/// [`WINDOW`](crate::outputs::cache::WINDOW) before the walk began. A line longer than `cap` bytes is refused, its
/// files' entries counted before each is hashed and the whole line checked at the end. [`Unbuilt::Interrupted`] once
/// `go_on` says no; else why the globs, the walk or a file cannot be read, or why the line is not sent.
fn manifest_line(
    root: &Path,
    globs: &[String],
    cap: usize,
    cache: &HashCache,
    go_on: impl Fn() -> bool,
) -> Result<(String, Manifest, HashCache), Unbuilt> {
    let failed = |error: io::Error| Unbuilt::Failed(error.to_string());
    let globs = Globs::new(globs).map_err(Unbuilt::Failed)?;
    let started = file_time_now();
    let found = walk(root, &globs).map_err(failed)?;
    let inside = fs::canonicalize(root).map_err(|error| failed(in_context(root, &error)))?;
    let stopped = Cell::new(false);
    let cached = found.iter().filter(|file| cache.held(&file.path).is_some()).count();
    let stamps = if cached >= THREADED_FROM {
        let Some(stamps) = cached_stamps(&found, &inside, cache, &go_on) else {
            return Err(Unbuilt::Interrupted);
        };
        stamps
    } else {
        Vec::new()
    };
    let next_index = Cell::new(0_usize);
    let mut next = HashCache::default();
    let built = build_manifest_with(&found, cap, |file| {
        let index = next_index.get();
        next_index.set(index + 1);
        let (sha256, stamp) = match stamps.get(index).and_then(Option::as_ref) {
            Some((sha256, stamp)) => {
                asked(&go_on, &stopped)?;
                (sha256.clone(), *stamp)
            }
            None => sha256_for(file, &inside, cache, &go_on, &stopped)?,
        };
        next.keep(&file.path, stamp, &sha256, started);
        Ok((sha256, stamp))
    });
    if stopped.get() {
        return Err(Unbuilt::Interrupted);
    }
    let manifest = match built {
        Ok(manifest) => manifest,
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => return Err(Unbuilt::Failed(PAST_THE_CAP.to_owned())),
        Err(error) => return Err(failed(error)),
    };
    let line = manifest.line();
    within_cap(line.len(), cap).map_err(Unbuilt::Failed)?;
    Ok((line, manifest, next))
}

/// The cached hash and stamp of each of `files` whose cache entry's stamp the file's open handle reads, at its index in
/// `files`, and `None` at every other index; `None` once `go_on` says no. Checked on up to [`STAMPING_THREADS`]
/// threads.
fn cached_stamps(files: &[Found], inside: &Path, cache: &HashCache, go_on: impl Fn() -> bool) -> Option<Vec<Option<(String, Stamp)>>> {
    checked_on_threads(files.len(), stamping_threads(), |index| cached_stamp(&files[index], inside, cache), go_on)
}

/// The cached hash of `file` and the stamp its open handle reads, when the cache holds the file at that stamp and the
/// open file's final path is inside `inside`; `None` when the cache does not hold it, the open fails or leaves the
/// worktree, or the handle reads another stamp.
fn cached_stamp(file: &Found, inside: &Path, cache: &HashCache) -> Option<(String, Stamp)> {
    let held = cache.held(&file.path)?;
    let opened = opened_inside(&file.full, inside).ok()?;
    let stamp = stamp_of(&opened.metadata().ok()?);
    (held.stamp == stamp).then(|| (held.sha256.clone(), stamp))
}

/// The number of threads that check cached files at once: the machine's available parallelism, at most
/// [`STAMPING_THREADS`] and at least one.
fn stamping_threads() -> usize {
    std::thread::available_parallelism().map_or(1, NonZeroUsize::get).min(STAMPING_THREADS)
}

/// Checks the `count` indices `0..count` with `check` on up to `threads` threads (at least one), returning each index's
/// answer in index order, or `None` once `go_on` says no with every worker stopped before it returns. `go_on` is asked on
/// the calling thread after each report is taken, and at least every [`STAMP_POLL`] while none comes. A worker's panic
/// propagates.
fn checked_on_threads(
    count: usize,
    threads: usize,
    check: impl Fn(usize) -> Option<(String, Stamp)> + Sync,
    go_on: impl Fn() -> bool,
) -> Option<Vec<Option<(String, Stamp)>>> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let (sender, receiver) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            let sender = sender.clone();
            let check = &check;
            let (next, stop) = (&next, &stop);
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= count {
                        break;
                    }
                    let answer = check(index);
                    if sender.send((index, answer)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        let mut answers: Vec<Option<(String, Stamp)>> = (0..count).map(|_| None).collect();
        loop {
            match receiver.recv_timeout(STAMP_POLL) {
                Ok((index, answer)) => {
                    answers[index] = answer;
                    if !go_on() {
                        stop.store(true, Ordering::Relaxed);
                        return None;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    if !go_on() {
                        stop.store(true, Ordering::Relaxed);
                        return None;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Some(answers),
            }
        }
    })
}

/// The SHA-256 of the file a walk `found` and the stamp its handle reads, taken before the hash. `go_on` is asked first,
/// as a read asks it, so an interrupt stops the file before it is opened. A file whose path the cache does not hold is
/// then read by [`hashed`]; one it holds is opened as [`opened_inside`] checks it and takes the hash the cache holds at
/// the stamp that handle reads: the walk's stamp comes from the folder listing, which can lag a file still being
/// written, and only the handle's is what the install compares. On a mismatch the file is hashed through the handle
/// already opened. The stamp is taken before the hash, never after: a write during the hash then leaves the file refused
/// by the install as changed during the run, where a stamp read after would pair the old hash with the new stamp and let
/// the install replace the write.
pub(super) fn sha256_for(
    file: &Found,
    inside: &Path,
    cache: &HashCache,
    go_on: &dyn Fn() -> bool,
    stopped: &Cell<bool>,
) -> io::Result<(String, Stamp)> {
    asked(go_on, stopped)?;
    let Some(held) = cache.held(&file.path) else {
        return hashed(&file.full, inside, go_on, stopped);
    };
    let opened = opened_inside(&file.full, inside)?;
    let stamp = stamp_of(&opened.metadata().map_err(|error| in_context(&file.full, &error))?);
    if held.stamp == stamp {
        return Ok((held.sha256.clone(), stamp));
    }
    Ok((read_sha256(&opened, &file.full, go_on, stopped)?, stamp))
}

/// Asks `go_on` whether to go on; once it says no, marks `stopped` and fails as the console interrupt.
fn asked(go_on: &dyn Fn() -> bool, stopped: &Cell<bool>) -> io::Result<()> {
    if go_on() {
        return Ok(());
    }
    stopped.set(true);
    // Not `ErrorKind::Interrupted`, which a copy retries.
    Err(io::Error::other("the console interrupt was raised"))
}

/// The file at `path`, opened, once its final path, as the system resolves the open file, is found inside `inside`,
/// the worktree's own final path: a folder swapped for a junction after the walk is not followed out of it. Else why
/// it cannot be opened or is refused, its path named.
fn opened_inside(path: &Path, inside: &Path) -> io::Result<File> {
    let file = File::open(path).map_err(|error| in_context(path, &error))?;
    if !final_path(&file).map_err(|error| in_context(path, &error))?.starts_with(inside) {
        return Err(io::Error::other(format!("{} resolves outside the worktree", path.display())));
    }
    Ok(file)
}

/// The SHA-256 of the file at `path` and the stamp its handle reads, taken before the hash, opened once as
/// [`opened_inside`] finds it inside `inside`. Else why it cannot be read or is refused, its path named.
fn hashed(path: &Path, inside: &Path, go_on: &dyn Fn() -> bool, stopped: &Cell<bool>) -> io::Result<(String, Stamp)> {
    let file = opened_inside(path, inside)?;
    let stamp = stamp_of(&file.metadata().map_err(|error| in_context(path, &error))?);
    Ok((read_sha256(&file, path, go_on, stopped)?, stamp))
}

/// The SHA-256 of an opened `file` at `path`, read through a [`Polled`] reader that asks `go_on` before each of its
/// reads; else why its read failed, its path named.
fn read_sha256(file: &File, path: &Path, go_on: &dyn Fn() -> bool, stopped: &Cell<bool>) -> io::Result<String> {
    let polled = Polled { inner: file, go_on, stopped };
    sha256_of(polled).map(|(sha256, _)| sha256).map_err(|error| in_context(path, &error))
}

/// A reader that asks `go_on` before each read, and fails the read once it says no, marking `stopped`.
pub(super) struct Polled<'p, R> {
    pub(super) inner: R,
    pub(super) go_on: &'p dyn Fn() -> bool,
    pub(super) stopped: &'p Cell<bool>,
}

impl<R: Read> Read for Polled<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        asked(self.go_on, self.stopped)?;
        self.inner.read(buffer)
    }
}

/// Whether a manifest line `length` bytes long, its newline included, is within `cap`; else why not.
fn within_cap(length: usize, cap: usize) -> Result<(), String> {
    if length > cap {
        return Err(PAST_THE_CAP.to_owned());
    }
    Ok(())
}

/// The line saying what a run's pull brings (`bringing`) is not brought back, for `reason`.
pub(super) fn not_brought_back(bringing: Bringing, reason: &str) -> String {
    format!("gate: {}", unbrought(bringing, reason))
}

/// What a run's pull brings (`bringing`) not brought back for `reason`, as [`not_brought_back`] says it without its
/// `gate: `.
fn unbrought(bringing: Bringing, reason: &str) -> String {
    format!("{} not brought back: {}", bringing.unbrought(), escaped(reason))
}

/// Whether the pending marker at `marker` is there. One whose presence cannot be read counts as there: the run then
/// asks for every output that differs from the PC's, which is never wrong, only slower.
fn pending(marker: &Path) -> bool {
    marker.try_exists().unwrap_or(true)
}

/// The builder alias the record at `path` ([`v1::outputs_from_path`]) names, read as the outputs cap record beside it
/// is: a link or junction at its name is read as itself, and at most [`OUTPUTS_FROM_LIMIT`] bytes. `None` when the
/// record is missing, cannot be opened or read, is not UTF-8, or is over [`OUTPUTS_FROM_LIMIT`] bytes, which the reader
/// tells by taking one byte past that; `Some` of nothing when it holds no alias.
fn pulled_from(path: &Path) -> Option<String> {
    let file = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path).ok()?;
    let limit = u64::try_from(OUTPUTS_FROM_LIMIT).ok()?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes).ok()?;
    if bytes.len() > OUTPUTS_FROM_LIMIT {
        return None;
    }
    let alias = String::from_utf8(bytes).ok()?;
    let alias = alias.trim();
    (!alias.is_empty()).then(|| alias.to_owned())
}

/// Whether the record at `path` ([`v1::outputs_from_path`]) says the work folder's last complete outputs pull was made
/// on the builder whose alias is `alias`, compared without regard to ASCII case. A record that is not there, cannot be
/// read, is empty or is over [`OUTPUTS_FROM_LIMIT`] bytes says another builder's, so the run asks for every output that
/// differs from the PC's: a full send is never wrong, only slower.
fn pulled_by(path: &Path, alias: &str) -> bool {
    pulled_from(path).is_some_and(|last| last.eq_ignore_ascii_case(alias.trim()))
}

/// Writes the alias of `attempt`'s builder to the record of the work folder's last complete outputs pull
/// ([`v1::outputs_from_path`]) whole or not at all, over whatever it held: this run brought the worktree's outputs back
/// whole, so a later run on another builder asks for every output that differs from the PC's ([`Sent::full`]). Else
/// why it could not be written, which the run says and leaves its marker for: the next run is then full.
pub(super) fn recorded(attempt: &mut Attempt<'_, '_>) -> Result<(), String> {
    let path = v1::outputs_from_path(attempt.call.state_dir, attempt.call.base_key());
    v1::write_outputs_from(&path, &attempt.call.builder.alias).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Writes the pending marker at `marker`, its folder made when missing; else why it could not be written.
fn mark_pending(marker: &Path) -> Result<(), String> {
    let cannot = |error: io::Error| format!("cannot write the outputs pending marker {}: {error}", marker.display());
    if let Some(folder) = marker.parent() {
        fs::create_dir_all(folder).map_err(cannot)?;
    }
    fs::write(marker, "").map_err(cannot)
}

/// Removes the pending marker at `marker`; one already gone counts as removed. Else why it could not be removed.
pub(super) fn clear_pending(marker: &Path) -> Result<(), String> {
    match fs::remove_file(marker) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("cannot remove the outputs pending marker {}: {error}", marker.display()))
        }
        _ => Ok(()),
    }
}

/// A call's last outputs line on standard error, and the size line heard just before it, when there was one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OutputsLines {
    pub(super) line: String,
    pub(super) size: Option<String>,
}

/// Keeps `line` as `kept`, a call's last outputs line, when it came on standard error (`stderr`) and starts
/// `gate-remote-outputs: `, with `previous`, the standard error line heard just before it, as its size line when that
/// starts `gate-remote-outputs-size: `. A line on standard output never counts, and a later outputs line replaces an
/// earlier one with its own size line or none. The box says its size line just before its outputs line, so a size line
/// the command printed anywhere else is never taken; the size line does not start as the outputs line does, so a PC that
/// reads only the outputs line passes it by. With a box too old to say the size line, a command's own last standard
/// error line that starts `gate-remote-outputs-size: ` is read as the size, which only misstates the size and the
/// estimate the pull's start and progress lines say.
pub(super) fn keep_outputs_lines(kept: &mut Option<OutputsLines>, previous: Option<&str>, line: &str, stderr: bool) {
    if stderr && line.starts_with(OUTPUTS) {
        *kept = Some(OutputsLines {
            line: line.to_owned(),
            size: previous.filter(|previous| previous.starts_with(OUTPUTS_SIZE)).map(str::to_owned),
        });
    }
}

/// What the box packed, from `heard`, the run call's last outputs line on standard error and its size line
/// ([`keep_outputs_lines`]): when the outputs line is `gate-remote-outputs: 0` or names `<count> <key>-<nonce>.tar.zst`,
/// the archive of the work folder `key` and of this run's outputs `nonce`, its size in bytes read from the size line
/// when that is `gate-remote-outputs-size: <bytes>`; a box not yet pushed says none, and any other size line gives no
/// size. Any other outputs line, or none, brings nothing back: the command's own output can print such a line, but not
/// after the box's own, which comes last.
pub(super) fn accepted(heard: Option<&OutputsLines>, key: &str, nonce: &str) -> Option<Brought> {
    let heard = heard?;
    let size_line = heard.size.as_deref();
    let said = heard.line.strip_prefix(OUTPUTS)?;
    if said == "0" {
        return Some(Brought::Nothing);
    }
    let (count, name) = said.split_once(' ')?;
    let count = whole_number(count).filter(|count| *count > 0)?;
    let size = size_line.and_then(|line| line.strip_prefix(OUTPUTS_SIZE)).and_then(whole_number);
    (name == archive_file_name(key, nonce)).then(|| Brought::Archive {
        count,
        name: name.to_owned(),
        size,
    })
}

/// Whether `heard`, a call's last outputs line on standard error ([`keep_outputs_lines`]), is the box's
/// `gate-remote-outputs: 0`: it packed nothing.
pub(super) fn packed_nothing(heard: Option<&OutputsLines>) -> bool {
    heard.is_some_and(|heard| heard.line.strip_prefix(OUTPUTS) == Some("0"))
}

/// `text` as a whole number when it is ASCII digits alone and fits a `u64`; else `None`.
fn whole_number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// `bytes` in the outputs success line's megabytes (1048576 bytes, [`install::MB`]) to one decimal, a half rounded away
/// from zero, as `{x.x} MB`, so every `MB` figure one pull says is the same number for the same bytes. Every figure of
/// the outputs pull's lines is said through this; a rate is this of the bytes per second, followed by `/s`
/// ([`mb_rate`]).
pub(super) fn mb_size(bytes: f64) -> String {
    format!("{} MB", install::one_decimal(bytes / install::MB))
}

/// The mean rate of `bytes` over `seconds`, as [`mb_size`] says it, followed by `/s`; 0 over no time at all.
#[expect(clippy::cast_precision_loss, reason = "a rate said to one decimal of a megabyte")]
pub(super) fn mb_rate(bytes: u64, seconds: f64) -> String {
    let per_second = if seconds > 0.0 { bytes as f64 / seconds } else { 0.0 };
    format!("{}/s", mb_size(per_second))
}

/// The line an outputs pull of what it brings (`bringing`) says as it starts, from the builder `builder` (its alias),
/// for `count` files and, when the box said it, the archive's `size` in bytes; with no count, a fetch after the PC's own
/// cut whose box said nothing, neither is said.
#[expect(clippy::cast_precision_loss, reason = "a size said to one decimal of a megabyte")]
fn pull_start_line(bringing: Bringing, builder: &str, count: Option<u64>, size: Option<u64>) -> String {
    let what = bringing.pulled();
    match (count, size) {
        (Some(count), Some(size)) => format!("gate: pulling {what} from {builder}: {count} file(s), {}", mb_size(size as f64)),
        (Some(count), None) => format!("gate: pulling {what} from {builder}: {count} file(s)"),
        (None, _) => format!("gate: pulling {what} from {builder}"),
    }
}

/// The line an outputs pull of what it brings (`bringing`) says every period while it runs, `done` bytes in after
/// `elapsed`, of the archive's `total` when the box said it: how much, the mean rate since the pull's start and, with a
/// total and a rate above 0, about how long is left at that rate ([`left_text`]).
#[expect(clippy::cast_precision_loss, reason = "sizes said to one decimal of a megabyte")]
pub(super) fn progress_line(bringing: Bringing, done: u64, total: Option<u64>, elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    let rate = mb_rate(done, seconds);
    let shown = mb_size(done as f64);
    let what = bringing.pulled();
    match total {
        None => format!("gate: pulling {what}: {shown} so far, {rate}"),
        Some(total) if done > 0 && seconds > 0.0 => {
            let left = total.saturating_sub(done) as f64 / (done as f64 / seconds);
            format!(
                "gate: pulling {what}: {shown} of {}, {rate}, about {} left",
                mb_size(total as f64),
                left_text(left)
            )
        }
        Some(total) => format!("gate: pulling {what}: {shown} of {}, {rate}", mb_size(total as f64)),
    }
}

/// How long an outputs pull has left, `seconds`: in whole minutes, rounded to the nearest, from 60 s, else in whole
/// seconds, rounded to the nearest.
fn left_text(seconds: f64) -> String {
    if seconds >= 60.0 {
        return format!("{} min", (seconds / 60.0).round());
    }
    format!("{} s", seconds.round())
}

/// The line an outputs pull of what it brings (`bringing`) that ended other than whole says before its end's own lines:
/// how long it ran, `pulled`, and the bytes it had `received` by then.
#[expect(clippy::cast_precision_loss, reason = "a size said to one decimal of a megabyte")]
fn pull_ended_line(bringing: Bringing, pulled: Duration, received: u64) -> String {
    format!(
        "gate: pulling {} ended after {} s with {} received",
        bringing.pulled(),
        install::one_decimal(pulled.as_secs_f64()),
        mb_size(received as f64)
    )
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::thread::ThreadId;
    use std::time::{Duration, Instant, SystemTime};

    use gate_router::DEFAULT_OUTPUTS;

    use super::{
        Archive, Bringing, Brought, Cause, MANIFEST_LIMIT, Manifest, Manifested, Narrowed, NonZeroU64, PARTIAL, PAST_THE_CAP, Unbuilt, accepted,
        cached_stamp, checked_on_threads, hashed, holds_outputs, keep_outputs_lines, manifest_line, manifest_over, mb_size, not_brought_back,
        pending, sha256_for, stopped_reason, turned_reason, within_cap,
    };
    use crate::outputs::cache::{HashCache, file_time_now};
    use crate::outputs::glob::Globs;
    use crate::outputs::hash::file_sha256;
    use crate::outputs::walk::{Found, Stamp, stamp_of, walk};
    use crate::remote::client::End;
    use crate::remote::syncback::{PAIR_NOT_APPLIED, Synced};

    const KEY: &str = "app-1a2b3c4d";
    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    const OTHER_NONCE: &str = "fedcba9876543210fedcba9876543210";

    /// A box-killed run's narrowed set of test reports alone, and of outputs.
    const KILLED_SETS: [(Bringing, &str); 2] = [
        (Bringing::Reports(Narrowed::TestReports, Cause::Killed), "the killed run's test reports"),
        (Bringing::Reports(Narrowed::Outputs, Cause::Killed), "the killed run's outputs"),
    ];

    /// Every phrase a box-killed run's pull names its set with names it the killed run's, never the failed run's.
    #[test]
    fn a_killed_run_s_pull_names_its_set_the_killed_run_s() {
        for (bringing, set) in KILLED_SETS {
            assert_eq!(bringing.pulled(), set);
            assert_eq!(bringing.unbrought(), set);
            assert_eq!(bringing.pulling_from(), format!("pulling {set} from"));
            assert_eq!(bringing.fetching(), format!("fetching {set}"));
        }
        assert_eq!(
            Bringing::Reports(Narrowed::Outputs, Cause::Killed).pulling_from(),
            "pulling the killed run's outputs from"
        );
        assert_eq!(
            Bringing::Reports(Narrowed::TestReports, Cause::Killed).fetching(),
            "fetching the killed run's test reports"
        );
    }

    /// A disconnected run's narrowed set of test reports alone, and of outputs.
    const DISCONNECTED_SETS: [(Bringing, &str); 2] = [
        (
            Bringing::Reports(Narrowed::TestReports, Cause::Disconnected),
            "the disconnected run's test reports",
        ),
        (
            Bringing::Reports(Narrowed::Outputs, Cause::Disconnected),
            "the disconnected run's outputs",
        ),
    ];

    /// Every phrase the pull of a run whose connection was lost names its set with names it the disconnected run's.
    #[test]
    fn a_disconnected_run_s_pull_names_its_set_the_disconnected_run_s() {
        for (bringing, set) in DISCONNECTED_SETS {
            assert_eq!(bringing.pulled(), set);
            assert_eq!(bringing.unbrought(), set);
            assert_eq!(bringing.pulling_from(), format!("pulling {set} from"));
            assert_eq!(bringing.fetching(), format!("fetching {set}"));
        }
    }

    /// A disconnected run's set not brought back is said as the disconnected run's.
    #[test]
    fn a_disconnected_run_s_set_not_brought_back_names_the_disconnected_run_s() {
        assert_eq!(
            not_brought_back(Bringing::Reports(Narrowed::Outputs, Cause::Disconnected), "why"),
            "gate: the disconnected run's outputs not brought back: why"
        );
        assert_eq!(
            not_brought_back(Bringing::Reports(Narrowed::TestReports, Cause::Disconnected), "why"),
            "gate: the disconnected run's test reports not brought back: why"
        );
    }

    /// A box-killed run's set not brought back is said as the killed run's.
    #[test]
    fn a_killed_run_s_set_not_brought_back_names_the_killed_run_s() {
        assert_eq!(
            not_brought_back(Bringing::Reports(Narrowed::Outputs, Cause::Killed), "the manifest could not be built"),
            "gate: the killed run's outputs not brought back: the manifest could not be built"
        );
        assert_eq!(
            not_brought_back(Bringing::Reports(Narrowed::TestReports, Cause::Killed), "why"),
            "gate: the killed run's test reports not brought back: why"
        );
    }

    /// The watchdog's line for a box-killed run's fetch it stopped at its ceiling names what the fetch was bringing.
    #[test]
    fn a_stopped_killed_run_s_fetch_says_transfer_timed_out_fetching_the_killed_run_s_set() {
        for (bringing, set) in KILLED_SETS {
            assert_eq!(
                crate::remote::watchdog::transfer_line(Duration::from_mins(30), &bringing.fetching()),
                format!("gate: TRANSFER TIMED OUT after 1800 s fetching {set}")
            );
        }
    }

    #[test]
    fn a_stopped_fetch_says_the_bytes_it_had_fetched_in_whole_seconds_and_their_rate() {
        let stopped = |bytes: u64, millis: u64| {
            stopped_reason(Some(crate::remote::client::Received {
                bytes,
                after: Duration::from_millis(millis),
            }))
        };
        assert_eq!(
            stopped(3 << 20, 2_000),
            "the fetch was stopped by the watchdog after 3.0 MiB in 2 s (1.5 MiB/s)"
        );
        assert_eq!(
            stopped(1 << 30, 1_800_400),
            "the fetch was stopped by the watchdog after 1.0 GiB in 1800 s (582.5 KiB/s)",
            "the seconds are whole, cut down"
        );
        assert_eq!(
            stopped(100, 300),
            "the fetch was stopped by the watchdog after 100 B in 1 s (100 B/s)",
            "under 1 s counts as 1 s"
        );
        assert_eq!(
            stopped(0, 0),
            "the fetch was stopped by the watchdog after 0 B in 1 s (0 B/s)",
            "nothing came"
        );
        assert_eq!(
            stopped_reason(None),
            "the fetch was stopped by the watchdog",
            "an unknown count says what it always said"
        );
    }
    const ERR: bool = true;
    const OUT: bool = false;

    /// What the client accepts of a run call that wrote `lines`, each on standard error or not, in order.
    fn accepted_of(lines: &[(bool, &str)]) -> Option<Brought> {
        let (mut kept, mut previous) = (None, None);
        for (stderr, line) in lines {
            keep_outputs_lines(&mut kept, previous, line, *stderr);
            if *stderr {
                previous = Some(*line);
            }
        }
        accepted(kept.as_ref(), KEY, NONCE)
    }

    /// The box's line for `count` files packed in the archive of `key` and `nonce`.
    fn named(count: u64, key: &str, nonce: &str) -> String {
        format!("gate-remote-outputs: {count} {key}-{nonce}.tar.zst")
    }

    /// What the box's line for `count` files of this run's archive says it brought.
    fn archive(count: u64) -> Brought {
        Brought::Archive {
            count,
            name: format!("{KEY}-{NONCE}.tar.zst"),
            size: None,
        }
    }

    /// What the box's size line and outputs line for `count` files of this run's archive, `size` bytes, say it brought.
    fn sized(count: u64, size: u64) -> Brought {
        Brought::Archive {
            count,
            name: format!("{KEY}-{NONCE}.tar.zst"),
            size: Some(size),
        }
    }

    #[test]
    fn the_pc_reads_the_box_s_size_line() {
        let line = named(2, KEY, NONCE);
        assert_eq!(
            accepted_of(&[(ERR, "gate-remote-outputs-size: 4096"), (ERR, line.as_str())]),
            Some(sized(2, 4096))
        );
        assert_eq!(
            accepted_of(&[(ERR, "gate-remote-outputs-size: 0"), (ERR, line.as_str())]),
            Some(sized(2, 0)),
            "a size of 0 is a size"
        );
        assert_eq!(
            accepted_of(&[
                (ERR, "gate-remote-outputs-size: 1"),
                (ERR, "gate-remote-outputs-size: 7"),
                (ERR, line.as_str())
            ]),
            Some(sized(2, 7)),
            "the last size line counts"
        );
        assert_eq!(
            accepted_of(&[(OUT, "gate-remote-outputs-size: 4096"), (ERR, line.as_str())]),
            Some(archive(2)),
            "a size line on standard output never counts"
        );
        assert_eq!(
            accepted_of(&[(ERR, "gate-remote-outputs-size: 4096"), (ERR, "gate-remote-outputs: 0")]),
            Some(Brought::Nothing),
            "no archive has no size"
        );
    }

    #[test]
    fn only_the_size_line_just_before_the_outputs_line_gives_a_size() {
        let line = named(2, KEY, NONCE);
        assert_eq!(
            accepted_of(&[(ERR, "gate-remote-outputs-size: 4096"), (ERR, line.as_str())]),
            Some(sized(2, 4096)),
            "the size line just before the outputs line"
        );
        assert_eq!(
            accepted_of(&[
                (ERR, "gate-remote-outputs-size: 4096"),
                (ERR, "the command's own line"),
                (ERR, line.as_str())
            ]),
            Some(archive(2)),
            "a size line with another standard error line between gives no size"
        );
        assert_eq!(
            accepted_of(&[
                (ERR, "gate-remote-outputs-size: 4096"),
                (ERR, line.as_str()),
                (ERR, "the command's own line"),
                (ERR, line.as_str())
            ]),
            Some(archive(2)),
            "the size goes with the last outputs line, not an earlier one"
        );
        assert_eq!(
            accepted_of(&[
                (ERR, "gate-remote-outputs-size: 4096"),
                (OUT, "a line on standard output"),
                (ERR, line.as_str())
            ]),
            Some(sized(2, 4096)),
            "a standard output line between does not part them"
        );
    }

    #[test]
    fn an_outputs_line_without_a_size_line_still_reads() {
        let bare = named(2, KEY, NONCE);
        assert_eq!(
            accepted_of(&[(ERR, bare.as_str())]),
            Some(archive(2)),
            "a builder not yet pushed says no size"
        );
    }

    #[test]
    fn a_size_line_whose_size_is_not_a_number_gives_no_size() {
        let line = named(1, KEY, NONCE);
        for size in ["x", "+5", "-5", "1.5", "", " 5", "5 ", "5 6", "99999999999999999999999"] {
            let said = format!("gate-remote-outputs-size: {size}");
            assert_eq!(accepted_of(&[(ERR, said.as_str()), (ERR, line.as_str())]), Some(archive(1)), "{said:?}");
        }
    }

    /// An older PC keeps the last line starting `gate-remote-outputs: `, as [`keep_outputs_lines`] does: the size line
    /// does not start so, so it is never kept as the outputs line and cannot replace the box's own.
    #[test]
    fn an_older_pc_s_reading_ignores_the_size_line() {
        let mut kept = None;
        keep_outputs_lines(&mut kept, None, "gate-remote-outputs-size: 4096", ERR);
        assert_eq!(kept, None, "the size line is no outputs line");
        let line = named(1, KEY, NONCE);
        keep_outputs_lines(&mut kept, None, &line, ERR);
        keep_outputs_lines(&mut kept, Some(line.as_str()), "gate-remote-outputs-size: 4096", ERR);
        assert_eq!(
            kept.map(|kept| kept.line),
            Some(line),
            "a size line after it leaves the outputs line kept"
        );
    }

    #[test]
    fn sizes_read_in_the_success_line_s_megabytes() {
        assert_eq!(mb_size(0.0), "0.0 MB");
        assert_eq!(mb_size(52_428.0), "0.0 MB", "just under half a tenth of 1048576 bytes");
        assert_eq!(mb_size(52_429.0), "0.1 MB", "a half rounds away from zero");
        assert_eq!(mb_size(300_000.0), "0.3 MB");
        assert_eq!(mb_size(1_048_576.0), "1.0 MB", "1048576 bytes, as the success line counts a megabyte");
        assert_eq!(mb_size(1_000_000_000.0), "953.7 MB");
        assert_eq!(mb_size(12_345_678_901.0), "11773.8 MB", "never another unit");
    }

    #[test]
    fn a_pair_sync_back_s_refusal_keeps_its_reason_and_a_single_repo_s_says_not_applied() {
        let synced = |status: i64, reason: Option<&'static str>| Synced {
            end: End::Status(status),
            reason,
        };

        assert_eq!(
            turned_reason(0, &synced(1, Some(PAIR_NOT_APPLIED))),
            Some("the pair's remote changes were not applied"),
            "a pair's refusal is not a single repository's"
        );
        assert_eq!(turned_reason(0, &synced(1, None)), Some("the remote changes were not applied"));
        assert_eq!(turned_reason(0, &synced(0, None)), None, "a passing run that synced back");
        assert_eq!(
            turned_reason(3, &synced(3, Some(PAIR_NOT_APPLIED))),
            None,
            "a failing run keeps its own status"
        );
        let failed = Synced {
            end: End::Failed("git apply failed in lib".to_owned()),
            reason: None,
        };
        assert_eq!(turned_reason(0, &failed), None, "a partial apply fails the run and says so itself");
    }

    /// A scratch folder for one test, emptied first.
    fn scratch(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-remote-outputs-{}-{name}", std::process::id()));
        // A folder left by an earlier run of the test may not be there.
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the scratch folder can be made");
        folder
    }

    /// Makes `link` a junction to the folder `target`.
    #[expect(clippy::disallowed_methods, reason = "a test's one mklink takes no spawn lock")]
    fn junction(link: &Path, target: &Path) {
        let made = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("cmd.exe runs");
        assert!(made.status.success(), "a junction needs no privilege: {made:?}");
    }

    #[test]
    fn the_last_outputs_line_on_stderr_wins() {
        let named_line = named(2, KEY, NONCE);
        let zero_then_named = [(ERR, "gate-remote-outputs: 0"), (OUT, "built"), (ERR, named_line.as_str()), (ERR, "done")];
        assert_eq!(accepted_of(&zero_then_named), Some(archive(2)));
        let named_then_zero = [(ERR, named_line.as_str()), (ERR, "gate-remote-outputs: 0")];
        assert_eq!(accepted_of(&named_then_zero), Some(Brought::Nothing));
        assert_eq!(accepted_of(&[(ERR, "gate: remote said something else")]), None, "no outputs line");
        assert_eq!(accepted_of(&[]), None, "no line at all");
    }

    #[test]
    fn a_line_naming_another_nonce_is_not_accepted() {
        let foreign = named(1, KEY, OTHER_NONCE);
        assert_eq!(accepted_of(&[(ERR, foreign.as_str())]), None);
        assert_eq!(accepted_of(&[(ERR, named(1, "app-99999999", NONCE).as_str())]), None, "another key");
        let own = named(1, KEY, NONCE);
        assert_eq!(
            accepted_of(&[(ERR, own.as_str()), (ERR, foreign.as_str())]),
            None,
            "only the last line counts"
        );
    }

    #[test]
    fn an_outputs_line_on_stdout_is_ignored() {
        let box_line = named(3, KEY, NONCE);
        assert_eq!(
            accepted_of(&[(ERR, box_line.as_str()), (OUT, "gate-remote-outputs: 0")]),
            Some(archive(3))
        );
        assert_eq!(accepted_of(&[(OUT, "gate-remote-outputs: 0")]), None);
        assert_eq!(accepted_of(&[(OUT, named(1, KEY, NONCE).as_str())]), None);
    }

    #[test]
    fn outputs_zero_is_accepted_without_a_name() {
        assert_eq!(accepted_of(&[(ERR, "gate-remote-outputs: 0")]), Some(Brought::Nothing));
        let zero_named = format!("gate-remote-outputs: 0 {KEY}-{NONCE}.tar.zst");
        assert_eq!(accepted_of(&[(ERR, zero_named.as_str())]), None, "no archive holds no file");
    }

    #[test]
    fn a_malformed_outputs_line_is_not_accepted() {
        let name = format!("{KEY}-{NONCE}.tar.zst");
        for line in [
            "gate-remote-outputs: ".to_owned(),
            "gate-remote-outputs: 1".to_owned(),
            "gate-remote-outputs: 00".to_owned(),
            "gate-remote-outputs: 0 ".to_owned(),
            format!("gate-remote-outputs: x {name}"),
            format!("gate-remote-outputs: +1 {name}"),
            format!("gate-remote-outputs: -1 {name}"),
            format!("gate-remote-outputs:  1 {name}"),
            format!("gate-remote-outputs: 1 {name} "),
            format!("gate-remote-outputs: 1 {name} more"),
            format!("gate-remote-outputs: 1 {name} 4096"),
            format!("gate-remote-outputs: 1 {KEY}-{NONCE}.tar.xz"),
        ] {
            assert_eq!(accepted_of(&[(ERR, line.as_str())]), None, "{line:?}");
        }
    }

    #[test]
    fn a_manifest_over_64_mib_is_refused() {
        assert_eq!(MANIFEST_LIMIT, 64 * 1024 * 1024);
        assert_eq!(within_cap(MANIFEST_LIMIT, MANIFEST_LIMIT), Ok(()), "64 MiB, its newline included, fits");
        assert_eq!(
            within_cap(MANIFEST_LIMIT + 1, MANIFEST_LIMIT),
            Err("it is larger than the box takes (64 MiB)".to_owned())
        );
    }

    /// The entries' count stops short of the line's outer braces, so only the check of the whole line refuses a line
    /// one byte past the cap.
    #[test]
    fn the_whole_manifest_line_is_checked_against_the_cap() {
        let root = scratch("cap");
        fs::create_dir_all(root.join("bin")).expect("the folder can be made");
        fs::write(root.join("bin").join("a.dll"), "abc").expect("the file can be written");
        let globs = ["**".to_owned()];
        let none = HashCache::default();
        let (line, _, _) = manifest_line(&root, &globs, MANIFEST_LIMIT, &none, || true).expect("the manifest is built");

        let fits = manifest_line(&root, &globs, line.len(), &none, || true).map(|(fitting, _, _)| fitting);
        assert_eq!(fits, Ok(line.clone()));
        let refused = Err(Unbuilt::Failed("it is larger than the box takes (64 MiB)".to_owned()));
        assert_eq!(manifest_line(&root, &globs, line.len() - 1, &none, || true), refused, "the whole line");
        assert_eq!(manifest_line(&root, &globs, 10, &none, || true), refused, "the entries, before any hash");
        assert_eq!(manifest_line(&root, &globs, MANIFEST_LIMIT, &none, || false), Err(Unbuilt::Interrupted));
    }

    /// The output globs and the failure output globs of [`dumped_worktree`].
    fn dumped_lists() -> ([String; 1], [String; 1]) {
        (["bin/**".to_owned()], ["dumps/*.dmp".to_owned()])
    }

    /// A worktree holding `dumps/a.dmp`, which only the failure output globs of [`dumped_lists`] list, and
    /// `bin/a.dll` too when `with_output`.
    fn dumped_worktree(name: &str, with_output: bool) -> PathBuf {
        let root = scratch(name);
        fs::create_dir_all(root.join("dumps")).expect("the folder can be made");
        fs::write(root.join("dumps").join("a.dmp"), "dump").expect("the file can be written");
        if with_output {
            fs::create_dir_all(root.join("bin")).expect("the folder can be made");
            fs::write(root.join("bin").join("a.dll"), "abc").expect("the file can be written");
        }
        root
    }

    #[test]
    fn a_failure_glob_past_the_limit_drops_the_failure_globs_and_keeps_the_outputs_manifest() {
        let root = dumped_worktree("failure-past-the-limit", true);
        let (outputs, failure) = dumped_lists();
        let none = HashCache::default();
        let (alone, alone_files, _) = manifest_line(&root, &outputs, MANIFEST_LIMIT, &none, || true).expect("the outputs fit");
        let limit = alone.len();

        let Manifested { built, dropped } = manifest_over(&root, (&outputs, &failure), limit, &none, || true);

        assert_eq!(
            dropped.as_deref(),
            Some(PAST_THE_CAP),
            "the failure output globs are dropped for the failed build's reason"
        );
        let (line, files, _) = built.expect("the outputs manifest is built").expect("the outputs alone fit");
        assert_eq!((line, files), (alone, alone_files), "the manifest holds the outputs alone");
        let roomy = manifest_over(&root, (&outputs, &failure), MANIFEST_LIMIT, &none, || true);
        assert_eq!(roomy.dropped, None, "both lists fit, so the failure output globs are carried");
        let (_, files, _) = roomy.built.expect("the manifest is built").expect("both lists fit");
        assert_eq!(files.files().count(), 2, "both files are listed");
        let interrupted = manifest_over(&root, (&outputs, &failure), limit, &none, || false);
        assert_eq!(
            interrupted,
            Manifested {
                built: Some(Err(Unbuilt::Interrupted)),
                dropped: None
            },
            "an interrupt builds nothing again"
        );
    }

    #[test]
    fn outputs_past_the_limit_too_says_no_failure_outputs_line() {
        let root = dumped_worktree("outputs-past-the-limit-too", true);
        let (outputs, failure) = dumped_lists();

        let none = HashCache::default();
        let alone = manifest_line(&root, &outputs, 10, &none, || true).map(|_| ());

        let manifested = manifest_over(&root, (&outputs, &failure), 10, &none, || true);

        assert_eq!(alone, Err(Unbuilt::Failed(PAST_THE_CAP.to_owned())), "the outputs alone do not fit");
        assert_eq!(
            manifested,
            Manifested {
                built: Some(Err(Unbuilt::Failed(PAST_THE_CAP.to_owned()))),
                dropped: None
            },
            "the run ends as a failed build for the outputs alone's reason, the failure output globs not named as the cause"
        );
    }

    #[test]
    fn a_failure_only_list_past_the_limit_carries_nothing() {
        let root = dumped_worktree("failure-only-past-the-limit", false);
        let (_, failure) = dumped_lists();

        let manifested = manifest_over(&root, (&[], &failure), 10, &HashCache::default(), || true);

        assert_eq!(
            manifested,
            Manifested {
                built: None,
                dropped: Some(PAST_THE_CAP.to_owned())
            }
        );
    }

    #[test]
    fn a_passing_run_whose_manifest_holds_only_failure_files_brought_nothing_back() {
        let (outputs, failure) = dumped_lists();
        let listed = [outputs[0].clone(), failure[0].clone()];
        let none = HashCache::default();
        let root = dumped_worktree("failure-files-only", false);
        let (_, files, _) = manifest_line(&root, &listed, MANIFEST_LIMIT, &none, || true).expect("the manifest is built");
        assert_ne!(files, Manifest::default(), "the manifest holds the dump");

        assert!(!holds_outputs(&files, &outputs), "a failure output is not an output brought back");

        let root = dumped_worktree("failure-files-and-outputs", true);
        let (_, files, _) = manifest_line(&root, &listed, MANIFEST_LIMIT, &none, || true).expect("the manifest is built");
        assert!(holds_outputs(&files, &outputs), "an output the PC holds is");
    }

    /// An hour, the age a file is given so a build takes it as settled.
    const HOUR: Duration = Duration::from_hours(1);

    /// A SHA-256 no file of a test holds, which a build can take only from the cache.
    fn sentinel() -> String {
        "f".repeat(64)
    }

    /// Sets the last write of the file at `path` to `at`.
    fn written_at(path: &Path, at: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(at))
            .expect("the file's last write can be set");
    }

    /// The files below `root`, as a build's walk finds them.
    fn walked(root: &Path) -> Vec<Found> {
        walk(root, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the walk")
    }

    /// A worktree holding `bin/a.dll`, last written an hour ago, and a cache holding the sentinel for it at its stamp.
    fn cached_worktree(name: &str) -> (PathBuf, HashCache) {
        let root = scratch(name);
        fs::create_dir_all(root.join("bin")).expect("the folder can be made");
        let file = root.join("bin").join("a.dll");
        fs::write(&file, "abc").expect("the file can be written");
        written_at(&file, SystemTime::now() - HOUR);
        let mut cache = HashCache::default();
        let file = &walked(&root)[0];
        cache.keep(&file.path, file.stamp, &sentinel(), file_time_now());
        (root, cache)
    }

    /// The SHA-256 a manifest built of the worktree `root` with `cache` holds for `bin/a.dll`.
    fn built_sha256(root: &Path, cache: &HashCache) -> Option<String> {
        let (_, files, _) = manifest_line(root, &["**".to_owned()], MANIFEST_LIMIT, cache, || true).expect("the manifest is built");
        files.get("bin/a.dll").map(|held| held.sha256.clone())
    }

    /// A hit takes the sentinel, which no file holds, and asks `go_on` as a read does: a `go_on` that says no stops a
    /// build that would read no byte.
    #[test]
    fn a_cached_stamp_is_not_hashed_again() {
        let (root, cache) = cached_worktree("cache-hit");
        let globs = ["**".to_owned()];

        let (line, files, next) = manifest_line(&root, &globs, MANIFEST_LIMIT, &cache, || true).expect("the manifest is built");

        assert!(line.contains(&sentinel()), "{line}");
        assert_eq!(files.get("bin/a.dll").map(|held| held.sha256.clone()), Some(sentinel()));
        assert_eq!(next, cache, "the hash taken from the cache is kept");
        let asked = manifest_line(&root, &globs, MANIFEST_LIMIT, &cache, || false).map(|(asked, _, _)| asked);
        assert_eq!(asked, Err(Unbuilt::Interrupted), "a hit asks go_on");
    }

    /// The cache is keyed by the stamp the opened file's handle reads, which the walk's listing can lag behind: an entry
    /// saved at the listing's stamp is a miss, and the file is hashed.
    #[test]
    fn an_entry_saved_at_the_listing_stamp_misses_when_the_handle_stamp_differs() {
        let (root, _) = cached_worktree("cache-handle-stamp");
        let mut listed = walked(&root).remove(0);
        listed.stamp.modified -= 10_000_000;
        let mut cache = HashCache::default();
        cache.keep(&listed.path, listed.stamp, &sentinel(), file_time_now());
        assert_eq!(
            cache.held(&listed.path).map(|held| held.stamp),
            Some(listed.stamp),
            "the cache holds the listed stamp"
        );
        let inside = fs::canonicalize(&root).expect("the worktree resolves");

        let taken = sha256_for(&listed, &inside, &cache, &|| true, &Cell::new(false));

        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            taken.map(|(sha256, _)| sha256).map_err(|error| error.to_string()),
            Ok(abc.to_owned()),
            "an entry at the listing's stamp is not the handle's"
        );
    }

    /// A `go_on` that writes each of `writes` in turn over the file at `path`, setting its last write to `at` after
    /// each, and says to go on; once every write has landed, later asks only say to go on. The build asks `go_on` before
    /// it opens a file and again before each read of one, so which of the two a write lands between is the test's choice.
    fn written_during<'a>(path: &'a Path, writes: &'static [&'static [u8]], at: SystemTime) -> impl Fn() -> bool + 'a {
        let done = Cell::new(0_usize);
        move || {
            if let Some(bytes) = writes.get(done.get()) {
                let mut file = File::options().write(true).open(path).expect("the file can be written during the run");
                file.write_all(bytes).expect("the file can be written during the run");
                file.set_modified(at).expect("the file's last write can be set");
                done.set(done.get() + 1);
            }
            true
        }
    }

    /// The stamp the file at `path` reads from its handle, as a cache lookup takes it.
    fn read_stamp(path: &Path) -> Stamp {
        let held = File::open(path)
            .expect("the file opens")
            .metadata()
            .expect("the file's handle reads its stamp");
        stamp_of(&held)
    }

    /// A worktree holding `bin/a.dll` written `abc`, its last write `at`, and that file's path.
    fn abc_worktree(name: &str, at: SystemTime) -> (PathBuf, PathBuf) {
        let root = scratch(name);
        fs::create_dir_all(root.join("bin")).expect("the folder can be made");
        let file = root.join("bin").join("a.dll");
        fs::write(&file, "abc").expect("the file can be written");
        written_at(&file, at);
        (root, file)
    }

    /// The manifest's stamp is the one the file's handle read at the open, not the walk's: the walk's comes from the
    /// folder listing, which can lag a file still being written, while the install compares the manifest's stamp
    /// against a handle read of its own. The file is written during the run, after the walk and before the open.
    #[test]
    fn a_miss_takes_its_manifest_stamp_from_the_handle() {
        let at = SystemTime::now() - HOUR;
        let (root, file) = abc_worktree("miss-handle-stamp", at);
        let listed = walked(&root).remove(0);

        let (_, files, _) = manifest_line(
            &root,
            &["**".to_owned()],
            MANIFEST_LIMIT,
            &HashCache::default(),
            written_during(&file, &[b"abcd"], at),
        )
        .expect("the manifest is built");

        assert_eq!(
            files.get("bin/a.dll").map(|held| held.stamp),
            Some(Stamp {
                size: 4,
                modified: listed.stamp.modified
            }),
            "the stamp the handle read of the written file, not the walk's of the one before it"
        );
    }

    /// The cache is keyed by the stamp the file's handle reads, not the walk's: an entry saved at the handle's stamp
    /// hits a file whose listing stamp is another, so the run takes the saved hash instead of reading the file.
    #[test]
    fn a_hit_is_keyed_by_the_handle_stamp_not_the_listing_one() {
        let at = SystemTime::now() - HOUR;
        let (root, file) = abc_worktree("hit-handle-key", at);
        fs::write(&file, "abcd").expect("the file can be written");
        written_at(&file, at);
        let handled = walked(&root).remove(0).stamp;
        fs::write(&file, "abc").expect("the file can be written back");
        written_at(&file, at);
        let path = scratch("hit-handle-key-cache").join("app-1a2b3c4d.outputs-hashes");
        let entry = format!(
            "{{\"files\":{{\"bin/a.dll\":{{\"size\":{},\"modified\":{},\"sha256\":\"{}\"}}}}}}\n",
            handled.size,
            handled.modified,
            sentinel()
        );
        fs::write(&path, entry).expect("the cache can be written");
        let cache = HashCache::load(&path).expect("the cache loads");

        let (_, files, _) =
            manifest_line(&root, &["**".to_owned()], MANIFEST_LIMIT, &cache, written_during(&file, &[b"abcd"], at)).expect("the manifest is built");

        assert_eq!(files.get("bin/a.dll").map(|held| held.sha256.clone()), Some(sentinel()));
    }

    /// A file written while it is hashed keeps the stamp read before the hash, never one read after: the install then
    /// refuses it as changed during the run rather than replacing the write. This build is asked to go on before it
    /// opens the file and again before each read of it, and the file is written on each of the first two asks: `abcd`
    /// before the open, so the handle reads the written file, and `abcde` between the stamp read and the hash. A stamp
    /// read after the hash would be the last write's, letting the install replace the write.
    #[test]
    fn a_write_during_the_hash_leaves_the_stamp_read_before_it() {
        let at = SystemTime::now() - HOUR;
        let (root, file) = abc_worktree("write-during-hash", at);
        let listed = walked(&root).remove(0);

        let (_, files, _) = manifest_line(
            &root,
            &["**".to_owned()],
            MANIFEST_LIMIT,
            &HashCache::default(),
            written_during(&file, &[b"abcd", b"abcde"], at),
        )
        .expect("the manifest is built");

        assert_eq!(
            files.get("bin/a.dll").map(|held| held.stamp),
            Some(Stamp {
                size: 4,
                modified: listed.stamp.modified
            }),
            "the stamp the handle read before the hash, not the one the last write left after it"
        );
    }

    /// The cap counts the entry the line will hold, not the walk's: a file written during the run whose handle stamp
    /// carries a size digit the walk's does not pushes the count past the cap, so the file after it is never read. That
    /// file is removed on the same ask, so a build that reaches it fails some other way than the cap.
    #[test]
    fn a_written_files_entry_is_counted_as_the_line_holds_it() {
        let at = SystemTime::now() - HOUR;
        let (one, one_file) = abc_worktree("cap-count-one", at);
        let line = manifest_line(
            &one,
            &["**".to_owned()],
            MANIFEST_LIMIT,
            &HashCache::default(),
            written_during(&one_file, &[b"0123456789"], at),
        )
        .map(|(line, _, _)| line)
        .expect("the manifest is built");
        // The bytes one entry of `bin/a.dll` counts, from the line of one file: that line is the entry without its last
        // comma, plus `{"files":{}}` and a newline. Both files here are `abc` at the same instant, so the walk's own
        // count of the two is that entry twice — one byte under what the count becomes once the write's ten bytes, with
        // a size digit the walk's three does not have, are read.
        let entry = line.len() - "{\"files\":{}}\n".len();
        let cap = 2 * entry;

        let (two, two_file) = abc_worktree("cap-count-two", at);
        let later = two.join("bin").join("b.dll");
        fs::write(&later, "abc").expect("the file can be written");
        written_at(&later, at);
        let done = Cell::new(false);
        let during = || {
            if !done.replace(true) {
                let mut file = File::options()
                    .write(true)
                    .open(&two_file)
                    .expect("the file can be written during the run");
                file.write_all(b"0123456789").expect("the file can be written during the run");
                file.set_modified(at).expect("the file's last write can be set");
                fs::remove_file(&later).expect("the file after it can be removed");
            }
            true
        };

        assert_eq!(
            manifest_line(&two, &["**".to_owned()], cap, &HashCache::default(), during),
            Err(Unbuilt::Failed(PAST_THE_CAP.to_owned())),
            "the count of the entry the line holds stops the build before the file after it"
        );
    }

    #[test]
    fn a_changed_size_or_modified_is_hashed_again() {
        let (root, cache) = cached_worktree("cache-miss");
        let file = root.join("bin").join("a.dll");

        written_at(&file, SystemTime::now() - 2 * HOUR);
        let other_write = built_sha256(&root, &cache);
        fs::write(&file, "abcd").expect("the file can be rewritten");
        written_at(&file, SystemTime::now() - HOUR);
        let other_size = built_sha256(&root, &cache);

        assert_eq!(
            other_write.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
            "the same size, another last write"
        );
        assert_eq!(other_size, Some(file_sha256(&file).expect("the file can be hashed")), "another size");
    }

    #[test]
    fn a_build_keeps_the_hashes_of_settled_files_only() {
        let root = scratch("cache-keep");
        fs::create_dir_all(root.join("bin")).expect("the folder can be made");
        for (name, at) in [("settled.dll", SystemTime::now() - HOUR), ("ahead.dll", SystemTime::now() + HOUR)] {
            fs::write(root.join("bin").join(name), "abc").expect("the file can be written");
            written_at(&root.join("bin").join(name), at);
        }

        let (_, files, next) =
            manifest_line(&root, &["**".to_owned()], MANIFEST_LIMIT, &HashCache::default(), || true).expect("the manifest is built");

        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let found = walked(&root);
        let (ahead, settled) = (&found[0], &found[1]);
        assert_eq!(
            next.held(&settled.path).map(|held| held.sha256.as_str()),
            Some(abc),
            "a file written an hour before the build"
        );
        assert_eq!(next.held(&ahead.path), None, "a file written after the build began");
        assert!(files.get("bin/ahead.dll").is_some(), "the manifest holds every file");
    }

    /// The junction check of [`hashed`] holds for a hash taken from the cache too: a folder swapped for a junction
    /// after the walk is not followed out of the worktree.
    #[test]
    fn a_cache_hit_still_refuses_a_file_that_leaves_the_worktree() {
        let folder = scratch("cache-final-path");
        let (root, elsewhere) = (folder.join("worktree"), folder.join("elsewhere"));
        fs::create_dir_all(&root).expect("the worktree can be made");
        fs::create_dir_all(&elsewhere).expect("the outside folder can be made");
        fs::write(elsewhere.join("secret.dll"), "abc").expect("the file can be written");
        written_at(&elsewhere.join("secret.dll"), SystemTime::now() - HOUR);
        junction(&root.join("bin"), &elsewhere);
        let through = Found {
            path: "bin/secret.dll".to_owned(),
            full: root.join("bin").join("secret.dll"),
            stamp: walked(&elsewhere)[0].stamp,
        };
        let mut cache = HashCache::default();
        cache.keep(&through.path, through.stamp, &sentinel(), file_time_now());
        assert_eq!(
            cache.held(&through.path).map(|held| held.sha256.as_str()),
            Some(sentinel().as_str()),
            "the cache holds the file"
        );
        let inside = fs::canonicalize(&root).expect("the worktree resolves");

        let taken = sha256_for(&through, &inside, &cache, &|| true, &Cell::new(false));

        let refused = taken.expect_err("a file reached through a junction is refused").to_string();
        assert_eq!(refused, format!("{} resolves outside the worktree", through.full.display()));
    }

    #[test]
    fn a_file_whose_final_path_leaves_the_worktree_is_refused() {
        let folder = scratch("final-path");
        let (root, elsewhere) = (folder.join("worktree"), folder.join("elsewhere"));
        fs::create_dir_all(&root).expect("the worktree can be made");
        fs::create_dir_all(&elsewhere).expect("the outside folder can be made");
        fs::write(root.join("own.dll"), "abc").expect("the file can be written");
        fs::write(elsewhere.join("secret.dll"), "abc").expect("the file can be written");
        junction(&root.join("bin"), &elsewhere);
        let inside = fs::canonicalize(&root).expect("the worktree resolves");
        let stopped = Cell::new(false);

        let own = hashed(&root.join("own.dll"), &inside, &|| true, &stopped);
        let through = root.join("bin").join("secret.dll");
        let outside = hashed(&through, &inside, &|| true, &stopped);

        assert!(own.is_ok(), "{own:?}");
        let refused = outside.expect_err("a file reached through a junction is refused").to_string();
        assert_eq!(refused, format!("{} resolves outside the worktree", through.display()));
    }

    /// A scratch worktree holding `count` files under `bin`, each written an hour ago, and the hash cache a build over
    /// them saves.
    fn many_cached_files(name: &str, count: usize) -> (PathBuf, HashCache) {
        let root = scratch(name);
        fs::create_dir_all(root.join("bin")).expect("the folder can be made");
        let at = SystemTime::now() - HOUR;
        for index in 0..count {
            let file = root.join("bin").join(format!("f{index:03}.dll"));
            fs::write(&file, format!("payload-{index}")).expect("the file can be written");
            written_at(&file, at);
        }
        let (_, _, cache) = manifest_line(&root, &["**".to_owned()], MANIFEST_LIMIT, &HashCache::default(), || true).expect("the cache is built");
        (root, cache)
    }

    /// Many cached files, one changed since the cache and one new: the threaded cache check builds the same line, manifest
    /// and cache as a build with an empty cache.
    #[test]
    fn a_large_cached_set_builds_as_an_empty_cache_does() {
        let (root, cache) = many_cached_files("threaded-cache", 200);
        assert!(
            cache.held("bin/f000.dll").is_some() && cache.held("bin/f199.dll").is_some(),
            "the cache holds the files"
        );
        let at = SystemTime::now() - HOUR;
        let changed = root.join("bin").join("f042.dll");
        fs::write(&changed, "changed-payload").expect("the file can be rewritten");
        written_at(&changed, at);
        let added = root.join("bin").join("new.dll");
        fs::write(&added, "new-payload").expect("the file can be written");
        written_at(&added, at);
        let globs = ["**".to_owned()];

        let (line, files, next) = manifest_line(&root, &globs, MANIFEST_LIMIT, &cache, || true).expect("the manifest is built");
        let (expected_line, expected_files, expected_cache) =
            manifest_line(&root, &globs, MANIFEST_LIMIT, &HashCache::default(), || true).expect("the manifest is built");

        assert_eq!(line, expected_line);
        assert_eq!(files, expected_files);
        assert_eq!(next, expected_cache);
    }

    /// A cached file reached through a junction to a folder outside the worktree is not taken from the cache: the
    /// worker's check gives `None`, while the same file inside the worktree gives the cached hash at its stamp.
    #[test]
    fn a_cached_stamp_refuses_a_file_that_leaves_the_worktree() {
        let folder = scratch("threaded-junction");
        let (root, elsewhere) = (folder.join("worktree"), folder.join("elsewhere"));
        fs::create_dir_all(root.join("own")).expect("the worktree can be made");
        fs::create_dir_all(&elsewhere).expect("the outside folder can be made");
        let at = SystemTime::now() - HOUR;
        for folder in [root.join("own"), elsewhere.clone()] {
            fs::write(folder.join("secret.dll"), "abc").expect("the file can be written");
            written_at(&folder.join("secret.dll"), at);
        }
        junction(&root.join("bin"), &elsewhere);
        let inside = fs::canonicalize(&root).expect("the worktree resolves");
        let through = Found {
            path: "bin/secret.dll".to_owned(),
            full: root.join("bin").join("secret.dll"),
            stamp: walked(&elsewhere)[0].stamp,
        };
        let own = walked(&root).remove(0);
        let mut cache = HashCache::default();
        cache.keep(&through.path, through.stamp, &sentinel(), file_time_now());
        cache.keep(&own.path, own.stamp, &sentinel(), file_time_now());
        assert_eq!(
            cache.held(&through.path).map(|held| held.sha256.as_str()),
            Some(sentinel().as_str()),
            "the cache holds the outside file"
        );

        let outside = cached_stamp(&through, &inside, &cache);
        let inside_answer = cached_stamp(&own, &inside, &cache);

        assert_eq!(outside, None, "a file whose final path leaves the worktree gives no cached stamp");
        assert_eq!(
            inside_answer,
            Some((sentinel(), own.stamp)),
            "the same file inside the worktree takes its cached hash at its stamp"
        );
    }

    /// A `go_on` that says no on its first call only interrupts the build during the cached checks: a threaded check
    /// that ignored the no would finish the build on `go_on`'s later yeses.
    #[test]
    fn an_interrupt_during_the_cached_checks_interrupts_the_manifest() {
        let (root, cache) = many_cached_files("threaded-interrupt", 200);
        let globs = ["**".to_owned()];
        let first = Cell::new(true);
        let go_on = || !first.replace(false);

        let manifest = manifest_line(&root, &globs, MANIFEST_LIMIT, &cache, go_on).map(|(line, _, _)| line);

        assert_eq!(manifest, Err(Unbuilt::Interrupted));
    }

    /// The threaded check runs only from [`THREADED_FROM`](super::THREADED_FROM) cached files: over 200 cached unchanged files `go_on` is
    /// asked once per threaded report and once per file in order, at least 400 times; over 63 cached files it is asked
    /// once per file in order, exactly 63 times.
    #[test]
    fn the_threaded_check_runs_only_from_the_threshold() {
        let globs = ["**".to_owned()];
        let (many, many_cache) = many_cached_files("threaded-count", 200);
        let asked = Cell::new(0_usize);
        let go_on = || {
            asked.set(asked.get() + 1);
            true
        };

        manifest_line(&many, &globs, MANIFEST_LIMIT, &many_cache, go_on).expect("the manifest is built");
        let threaded = asked.get();
        assert!(threaded >= 400, "one ask per threaded report and per file in order: {threaded}");

        let (few, few_cache) = many_cached_files("threaded-count-few", 63);
        let asked = Cell::new(0_usize);
        let go_on = || {
            asked.set(asked.get() + 1);
            true
        };

        manifest_line(&few, &globs, MANIFEST_LIMIT, &few_cache, go_on).expect("the manifest is built");
        assert_eq!(asked.get(), 63, "no threaded check below the threshold, one ask per file in order");
    }

    /// A wait no passing test reaches: a wait that outlasts it fails as "hung".
    const HANG_GUARD: Duration = Duration::from_secs(60);

    /// The threads that reached a test's check and whether index 2 has been entered, and the condvar index 0 waits on.
    #[derive(Default)]
    struct Arrivals {
        seen: Vec<ThreadId>,
        two_entered: bool,
    }

    /// The gate between a test's checks and its `go_on`: checks wait until `go_on` has said no, and `go_on` waits until a
    /// check has started.
    #[derive(Default)]
    struct Gate {
        started: usize,
        asked: bool,
    }

    /// Two thread ids reach the check together, and index 1's report always comes before index 0's: index 0 is held
    /// until index 2 has been entered, so answers kept in arrival order fail. A one-thread run holds index 0 at the
    /// condvar until the hang guard fails it as hung. The answers come back in index order.
    #[test]
    fn checked_on_threads_checks_on_more_than_one_thread() {
        let arrivals = Mutex::new(Arrivals::default());
        let enough = Condvar::new();
        let check = |index: usize| {
            let mut state = arrivals.lock().expect("the arrivals' lock is not poisoned");
            let id = std::thread::current().id();
            if !state.seen.contains(&id) {
                state.seen.push(id);
            }
            if index == 2 {
                state.two_entered = true;
                enough.notify_all();
            }
            if index == 0 {
                let deadline = Instant::now() + HANG_GUARD;
                while !state.two_entered {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let (guard, waited) = enough.wait_timeout(state, left).expect("the arrivals' lock is not poisoned");
                    state = guard;
                    assert!(!waited.timed_out(), "hung: index 2 was not entered within {HANG_GUARD:?}");
                }
            }
            Some((index.to_string(), Stamp { size: 1, modified: 0 }))
        };

        let answers = checked_on_threads(3, 2, check, || true).expect("all three checks finish");

        let expected: Vec<Option<(String, Stamp)>> = (0..3).map(|index| Some((index.to_string(), Stamp { size: 1, modified: 0 }))).collect();
        assert_eq!(answers, expected, "each index's answer in index order");
        let state = arrivals.lock().expect("the arrivals' lock is not poisoned");
        assert_eq!(state.seen.len(), 2, "two different threads made the checks");
    }

    /// `go_on` says no once a check has started: fewer than all 10,000 indices are checked and the answer is `None`.
    #[test]
    fn an_interrupt_stops_checked_on_threads_before_every_index_is_checked() {
        let gate = Mutex::new(Gate::default());
        let entered = Condvar::new();
        let release = Condvar::new();
        let made = AtomicUsize::new(0);
        let check = |_index: usize| {
            made.fetch_add(1, Ordering::Relaxed);
            let mut state = gate.lock().expect("the gate's lock is not poisoned");
            state.started += 1;
            entered.notify_all();
            let deadline = Instant::now() + HANG_GUARD;
            while !state.asked {
                let left = deadline.saturating_duration_since(Instant::now());
                let (guard, waited) = release.wait_timeout(state, left).expect("the gate's lock is not poisoned");
                state = guard;
                assert!(!waited.timed_out(), "hung: go_on was never asked");
            }
            drop(state);
            // Each check after the release sleeps 10 ms, so all 10,000 would take most of a minute on two threads, while
            // a stop that works ends far sooner on any machine. Nothing asserts a time.
            std::thread::sleep(Duration::from_millis(10));
            None
        };
        let go_on = || {
            let mut state = gate.lock().expect("the gate's lock is not poisoned");
            let deadline = Instant::now() + HANG_GUARD;
            while state.started == 0 {
                let left = deadline.saturating_duration_since(Instant::now());
                let (guard, waited) = entered.wait_timeout(state, left).expect("the gate's lock is not poisoned");
                state = guard;
                assert!(!waited.timed_out(), "hung: no check started before go_on was asked");
            }
            state.asked = true;
            release.notify_all();
            false
        };

        let answers = checked_on_threads(10_000, 2, check, go_on);

        assert_eq!(answers, None, "an interrupt is answered with None");
        let checked = made.load(Ordering::Relaxed);
        assert!(checked < 10_000, "fewer checks than indices: {checked}");
    }

    #[test]
    fn an_archive_create_whose_tmp_is_a_junction_is_refused_and_writes_nothing_through_it() {
        let folder = scratch("archive-create-junction");
        let (root, elsewhere) = (folder.join("worktree"), folder.join("elsewhere"));
        fs::create_dir_all(&root).expect("the worktree can be made");
        fs::create_dir_all(&elsewhere).expect("the outside folder can be made");
        junction(&root.join(".tmp"), &elsewhere);
        let path = root.join(".tmp").join("app.tar.zst");
        let mut archive = Archive::new(&root, path.clone());

        let refused = archive.create(NonZeroU64::MAX).map(drop);

        let why = refused.expect_err("a junction .tmp is refused");
        assert!(why.ends_with("it is a link or a junction, not a folder"), "{why}");
        assert!(!elsewhere.join("app.tar.zst").exists(), "nothing is written through the junction");
        assert!(!path.exists(), "no archive is made");
    }

    /// The `.tmp` folder is held for the archive's and the stage's life: while it is held it can be neither renamed nor
    /// removed, so no one can swap it for a junction under the fetch or the install that follow.
    #[test]
    fn an_archive_holds_its_tmp_folder_against_a_rename_until_it_is_dropped() {
        let root = scratch("archive-hold");
        let path = root.join(".tmp").join("app.tar.zst");
        let mut archive = Archive::new(&root, path.clone());
        let made = archive.create(NonZeroU64::MAX).expect("the archive is made");
        drop(made);
        let elsewhere = root.join("elsewhere");

        let renamed = fs::rename(root.join(".tmp"), &elsewhere);

        assert!(renamed.is_err(), "a held .tmp cannot be renamed: {renamed:?}");
        assert!(root.join(".tmp").is_dir(), "it is still the worktree's .tmp");
        drop(archive);
        let freed = fs::rename(root.join(".tmp"), &elsewhere);
        assert!(freed.is_ok(), "the hold lasted as long as the archive: {freed:?}");
    }

    /// A path whose folder is not the worktree's own `.tmp` is refused before anything is made there.
    #[test]
    fn an_archive_made_outside_the_worktree_s_tmp_folder_is_refused() {
        let folder = scratch("archive-outside");
        let (root, elsewhere) = (folder.join("worktree"), folder.join("elsewhere"));
        fs::create_dir_all(&root).expect("the worktree can be made");
        fs::create_dir_all(&elsewhere).expect("the outside folder can be made");
        let path = elsewhere.join("app.tar.zst");
        let mut archive = Archive::new(&root, path.clone());

        let refused = archive.create(NonZeroU64::MAX).map(drop);

        let why = refused.expect_err("a folder that is not the worktree's .tmp is refused");
        assert!(why.contains("is not the worktree's .tmp folder"), "{why}");
        assert!(!path.exists(), "no archive is made");
        assert_eq!(archive.remove(PARTIAL), Ok(()), "nothing this run made is removed");
    }

    #[test]
    fn an_archive_file_is_made_anew_for_each_attempt_and_removed_only_when_made() {
        let root = scratch("archive");
        let path = root.join(".tmp").join("app.tar.zst");
        let mut archive = Archive::new(&root, path.clone());
        assert_eq!(archive.remove(PARTIAL), Ok(()), "nothing made, nothing removed");

        let mut first = archive.create(NonZeroU64::MAX).expect("the first attempt's file is made, its folder too");
        first.file.write_all(b"partial").expect("the file can be written");
        drop(first);
        drop(
            archive
                .create(NonZeroU64::MAX)
                .expect("a retry removes the first attempt's file and makes it anew"),
        );
        assert_eq!(
            fs::read(&path).expect("the file can be read"),
            Vec::<u8>::new(),
            "the retry's file starts empty"
        );
        assert_eq!(archive.remove(PARTIAL), Ok(()));
        assert!(!path.exists(), "a file this run made is removed");

        fs::write(&path, "another run's").expect("the file can be written");
        let mut fresh = Archive::new(&root, path.clone());
        let refused = fresh.create(NonZeroU64::MAX).map(drop);
        let cannot = format!("cannot write {}: ", path.display());
        assert!(refused.as_ref().is_err_and(|why| why.starts_with(&cannot)), "{refused:?}");
        assert_eq!(fresh.remove(PARTIAL), Ok(()));
        assert_eq!(
            fs::read_to_string(&path).expect("the file is there"),
            "another run's",
            "a file this run did not make stays"
        );
    }

    /// The tests of the record of the work folder's last complete outputs pull: they drive the client's own attempt,
    /// which only the `test-seams` feature builds (`Attempt::for_tests` and the local transport).
    #[cfg(feature = "test-seams")]
    mod seams {
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::sync::LazyLock;
        use std::time::SystemTime;

        use gate_router::{Builder, BuilderOs};
        use gate_state::{StateRoot, v1};

        use super::super::{Brought, OUTPUTS_FROM_LIMIT, Ran, ended, sent, step_end};
        use super::{HOUR, KEY, NONCE, cached_worktree, scratch, sentinel, written_at};
        use crate::outputs::hash::sha256_of;
        use crate::remote::client::{Attempt, End};
        use crate::remote::payload::Location;
        use crate::remote::syncback::Synced;
        use crate::remote::transport::{Local, Profile};
        use crate::remote::{RemoteCall, Warmth};

        /// A state root no run here reads: every call names its own state folder for what it touches.
        static STATE: LazyLock<StateRoot> = LazyLock::new(|| StateRoot::new(r"C:\gate-outputs-tests", None));

        /// The `mac-1` builder of the runs here: an entry with an id of its own, so its caches sit in their own folder.
        static MAC: LazyLock<Builder> = LazyLock::new(|| Builder {
            alias: "mac-1".to_owned(),
            os: BuilderOs::Macos,
            root: Some("/Users/b/gate-remote".to_owned()),
            slots: 1,
            id: Some("1f0efc62".to_owned()),
            data: None,
        });

        /// A call running in `root`, its state under `state` and its lines written to `log`.
        fn call_in<'a>(root: &'a str, state: &'a Path, log: &'a Path) -> RemoteCall<'a> {
            RemoteCall {
                commit_stage: false,
                builder: &crate::test_support::HOST,
                key: KEY,
                lane: None,
                session: "0123456789abcdef0123456789abcdef",
                root,
                root_id: gate_router::FolderId { volume: 0, file: [0; 16] },
                leaf: "app",
                siblings: Vec::new(),
                repo: "app",
                subfolder: "",
                words: &[],
                outputs: &[],
                outputs_withheld: false,
                bins_withheld: false,
                pre_restore: None,
                failure_outputs: &[],
                dropped_no_build: false,
                send: None,
                cross_build: None,
                desktop: None,
                inputs: &[],
                user_tools: &[],
                log,
                timeout: 60,
                usual: None,
                stall: 60,
                tail: 0,
                no_markers: false,
                bring_tracked: &[],
                lock: None,
                godot: None,
                env: &[],
                interrupt: None,
                state: &STATE,
                state_dir: state,
                spare_folders: &[],
                warmth: Warmth::Unasked,
            }
        }

        /// A call of [`call_in`]'s on `builder`, its output globs `globs`.
        fn on<'a>(builder: &'a Builder, root: &'a str, globs: &'a [String], state: &'a Path, log: &'a Path) -> RemoteCall<'a> {
            RemoteCall {
                commit_stage: false,
                builder,
                outputs: globs,
                ..call_in(root, state, log)
            }
        }

        /// The transport no run here reaches: a local one at a folder that does not exist.
        fn nowhere() -> Local {
            Local::new(r"local:C:\builder", None).expect("a local transport")
        }

        /// An attempt of `call` through `transport`, as the client makes one.
        fn attempt_of<'c, 'a>(call: &'c RemoteCall<'a>, transport: &'c Local) -> Attempt<'c, 'a> {
            Attempt::for_tests(call, transport)
        }

        /// The place of a run in the work folder [`KEY`].
        fn location() -> Location {
            Location::under(&Profile::new("builder", BuilderOs::Windows, r"C:\builder"), "app", KEY, "0123456789ab")
        }

        /// The state folder of the test `name`, its `remote` folder made.
        fn state_of(name: &str) -> PathBuf {
            let state = scratch(&format!("{name}-state"));
            fs::create_dir_all(v1::remote_dir(&state)).expect("the remote folder can be made");
            state
        }

        /// A scratch worktree at `name`'s folder, and the state folder and log beside it.
        fn worktree(name: &str) -> (PathBuf, PathBuf, PathBuf) {
            let root = scratch(&format!("{name}-app")).join("app");
            fs::create_dir_all(&root).expect("the worktree can be made");
            let log = scratch(&format!("{name}-log")).join("out.log");
            (root, state_of(name), log)
        }

        /// A passing run's [`Ran`], its place in the work folder [`KEY`].
        fn passed(place: &Location) -> Ran<'_> {
            Ran {
                location: place,
                nonce: NONCE,
                status: 0,
                names_skipped: false,
                cross_not_brought_back: false,
            }
        }

        /// The record of the work folder [`KEY`]'s last complete outputs pull in `state`, holding `mac-1`'s alias.
        fn record_of_another_builder(state: &Path) -> PathBuf {
            let record = v1::outputs_from_path(state, KEY);
            fs::write(&record, "mac-1").expect("the record can be written");
            record
        }

        /// The record says the PC's outputs came from another builder, so the run asks for every output that differs from
        /// the PC's (`OutputsFull`) though no pending marker is there. The hash cache holds this PC's own hashes, which hold
        /// for whichever builder ran, so the full send reads it.
        /// A run whose bins the route withheld covers no bin glob, so its manifest's cache is not saved over the one the
        /// next run needs: that run would hash every bin file again.
        #[test]
        fn a_run_whose_bins_are_withheld_saves_no_hash_cache() {
            let globs = ["**/bin/**".to_owned()];
            for (withheld, saved) in [(false, true), (true, false)] {
                let name = format!("bins-withheld-cache-{withheld}");
                let (root, _) = cached_worktree(&name);
                let state = state_of(&name);
                let log = scratch(&format!("{name}-log")).join("out.log");
                let root = root.to_string_lossy().into_owned();
                let call = RemoteCall {
                    commit_stage: false,
                    bins_withheld: withheld,
                    ..on(&crate::test_support::HOST, &root, &globs, &state, &log)
                };
                let transport = nowhere();

                sent(&mut attempt_of(&call, &transport)).expect("the manifest is built");

                assert_eq!(v1::outputs_hashes_path(&state, None, KEY).exists(), saved, "bins withheld: {withheld}");
            }
        }

        /// A run whose outputs the route withheld covers only its data and failure globs, so its manifest's cache is not
        /// saved over the one the next run needs: that run would hash every bin file again.
        #[test]
        fn a_withheld_run_with_a_data_glob_saves_no_hash_cache() {
            let globs = [".tmp/*.jsonl".to_owned()];
            for (withheld, saved) in [(false, true), (true, false)] {
                let name = format!("outputs-withheld-cache-{withheld}");
                let (root, state, log) = worktree(&name);
                fs::create_dir_all(root.join(".tmp")).expect("the folder can be made");
                let file = root.join(".tmp").join("x.jsonl");
                fs::write(&file, "data").expect("the file can be written");
                written_at(&file, SystemTime::now() - HOUR);
                let root = root.to_string_lossy().into_owned();
                let call = RemoteCall {
                    commit_stage: false,
                    outputs_withheld: withheld,
                    ..on(&crate::test_support::HOST, &root, &globs, &state, &log)
                };
                let transport = nowhere();

                sent(&mut attempt_of(&call, &transport)).expect("the manifest is built");

                assert_eq!(v1::outputs_hashes_path(&state, None, KEY).exists(), saved, "outputs withheld: {withheld}");
            }
        }

        #[test]
        fn a_run_on_another_builder_than_the_last_pull_s_sends_full_and_reads_the_cache() {
            let (root, cache) = cached_worktree("switch-full");
            let state = state_of("switch-full");
            let log = scratch("switch-full-log").join("out.log");
            let globs = ["**/bin/**".to_owned()];
            let hashes = v1::outputs_hashes_path(&state, None, KEY);
            cache.save(&hashes);
            let record = record_of_another_builder(&state);
            let root = root.to_string_lossy().into_owned();
            let call = on(&crate::test_support::HOST, &root, &globs, &state, &log);
            let transport = nowhere();

            let sent = sent(&mut attempt_of(&call, &transport)).expect("the manifest is built");

            assert!(sent.full, "another builder's pull makes the run ask for every output");
            assert_eq!(
                sent.built
                    .as_ref()
                    .ok()
                    .and_then(|files| files.get("bin/a.dll"))
                    .map(|held| held.sha256.clone()),
                Some(sentinel()),
                "the switch's full send still reuses the PC's own hashes: {record:?}"
            );
        }

        /// A builder's alias is compared without regard to ASCII case: `Mac-1` and `mac-1` are one builder, so a run on it
        /// sends only what changed.
        #[test]
        fn a_run_on_the_last_pull_s_builder_in_another_letter_case_sends_changed_only() {
            let (root, state, log) = worktree("switch-case");
            let globs = ["**/bin/**".to_owned()];
            fs::write(v1::outputs_from_path(&state, KEY), "Mac-1").expect("the record can be written");
            let root = root.to_string_lossy().into_owned();
            let call = on(&MAC, &root, &globs, &state, &log);
            let transport = nowhere();

            let sent = sent(&mut attempt_of(&call, &transport)).expect("the manifest is built");

            assert!(!sent.full, "the same builder's alias in another case is no switch");
        }

        /// Whether a run on `host` with the record `write` plants at the record's path sends full.
        fn sends_full(name: &str, globs: &[String], write: impl Fn(&Path)) -> bool {
            let (root, state, log) = worktree(name);
            let record = v1::outputs_from_path(&state, KEY);
            write(&record);
            let root = root.to_string_lossy().into_owned();
            let call = on(&crate::test_support::HOST, &root, globs, &state, &log);
            let transport = nowhere();
            sent(&mut attempt_of(&call, &transport)).expect("the manifest is built").full
        }

        /// A record that is not there, cannot be read, is empty or is absurdly long says another builder's, so the run asks
        /// for every output that differs from the PC's: a full send is never wrong, only slower.
        #[test]
        fn a_missing_or_unreadable_outputs_from_record_sends_full() {
            let globs = ["**/bin/**".to_owned()];

            assert!(sends_full("from-missing", &globs, |_| {}), "no record yet");
            assert!(
                sends_full("from-empty", &globs, |record| fs::write(record, "").expect("the record can be written")),
                "an empty record"
            );
            assert!(
                sends_full("from-long", &globs, |record| fs::write(record, "a".repeat(OUTPUTS_FROM_LIMIT + 1))
                    .expect("the record can be written")),
                "a record over the limit"
            );
            assert!(
                sends_full("from-folder", &globs, |record| fs::create_dir(record).expect("the folder can be made")),
                "a record that cannot be read as a file"
            );
        }

        /// A passing run whose box packed nothing, its outputs not withheld, completed its outputs step: it records its
        /// builder as the work folder's last complete outputs pull, even when its manifest held nothing under the globs.
        #[test]
        fn a_passing_run_the_box_packed_nothing_for_records_its_builder() {
            let (root, state, log) = worktree("record-nothing");
            let globs = ["**/bin/**".to_owned()];
            let record = record_of_another_builder(&state);
            let place = location();
            let root = root.to_string_lossy().into_owned();
            let call = on(&crate::test_support::HOST, &root, &globs, &state, &log);
            let transport = nowhere();
            let mut attempt = attempt_of(&call, &transport);
            let sent = sent(&mut attempt).expect("the manifest is built");

            let (end, complete) = step_end(
                &mut attempt,
                &sent,
                &passed(&place),
                Synced {
                    end: End::Status(0),
                    reason: None,
                },
                Some(&Brought::Nothing),
            );

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert!(
                !complete,
                "a manifest holding nothing under the globs leaves no output to have brought back"
            );
            assert_eq!(
                fs::read_to_string(&record).expect("the record is there"),
                "builder",
                "the run's builder is recorded"
            );
        }

        /// A run whose outputs the route withheld, and a failed run's report pull, leave the record as it was: neither
        /// brought the worktree's outputs back whole.
        #[test]
        fn a_withheld_run_and_a_failed_run_s_report_pull_leave_the_record() {
            let (root, state, log) = worktree("record-kept");
            let globs = ["**/bin/**".to_owned()];
            let record = record_of_another_builder(&state);
            let place = location();
            let root = root.to_string_lossy().into_owned();
            let transport = nowhere();
            let held = RemoteCall {
                commit_stage: false,
                outputs_withheld: true,
                bins_withheld: false,
                pre_restore: None,
                ..on(&crate::test_support::HOST, &root, &globs, &state, &log)
            };
            let mut attempt = attempt_of(&held, &transport);
            let withheld_sent = sent(&mut attempt).expect("the withheld run's manifest is built");

            let (end, _) = step_end(
                &mut attempt,
                &withheld_sent,
                &passed(&place),
                Synced {
                    end: End::Status(0),
                    reason: None,
                },
                Some(&Brought::Nothing),
            );

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert_eq!(
                fs::read_to_string(&record).expect("the record is there"),
                "mac-1",
                "a withheld run records no builder"
            );
            let failed = on(&crate::test_support::HOST, &root, &globs, &state, &log);
            let mut attempt = attempt_of(&failed, &transport);
            let failed_sent = sent(&mut attempt).expect("the failed run's manifest is built");
            let ran = Ran {
                location: &place,
                nonce: NONCE,
                status: 3,
                names_skipped: false,
                cross_not_brought_back: false,
            };

            let (end, complete) = step_end(
                &mut attempt,
                &failed_sent,
                &ran,
                Synced {
                    end: End::Status(3),
                    reason: None,
                },
                Some(&Brought::Nothing),
            );

            assert!(matches!(end, End::Status(3)), "{end:?}");
            assert!(!complete, "a failed run brings no outputs back");
            assert_eq!(
                fs::read_to_string(&record).expect("the record is there"),
                "mac-1",
                "a failed run's report pull leaves it"
            );
        }

        /// A run whose bins the route withheld still brings back its data glob's files, but its outputs step never
        /// counts as a whole pull: the PC's bins stay stale, so the record stands and the outputs are not brought back.
        #[test]
        fn a_withheld_run_with_a_data_glob_that_completes_is_not_brought_back() {
            let (root, state, log) = worktree("withheld-data-complete");
            fs::create_dir_all(root.join(".tmp")).expect("the folder can be made");
            fs::write(root.join(".tmp").join("x.jsonl"), "data").expect("the file can be written");
            let globs = [".tmp/*.jsonl".to_owned()];
            let record = record_of_another_builder(&state);
            let place = location();
            let root = root.to_string_lossy().into_owned();
            let transport = nowhere();
            let held = RemoteCall {
                commit_stage: false,
                outputs_withheld: true,
                bins_withheld: false,
                pre_restore: None,
                ..on(&crate::test_support::HOST, &root, &globs, &state, &log)
            };
            let mut attempt = attempt_of(&held, &transport);
            let sent = sent(&mut attempt).expect("the withheld run's manifest is built");

            let end = ended(
                &mut attempt,
                &sent,
                &passed(&place),
                Synced {
                    end: End::Status(0),
                    reason: None,
                },
                Some(&Brought::Nothing),
            );

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert_eq!(attempt.brought_back, Some(false), "a withheld run's bins never came back");
            assert_eq!(
                fs::read_to_string(&record).expect("the record is there"),
                "mac-1",
                "a withheld run records no builder"
            );
        }

        /// A failure-only run has no output globs, so its box packing nothing for a passing command completes no outputs
        /// pull: the record stays another builder's, and the next run asks full again.
        #[test]
        fn a_failure_only_run_that_brings_nothing_leaves_the_record() {
            let (root, state, log) = worktree("record-failure-only");
            let failure = ["**/TestResults/**".to_owned()];
            let record = record_of_another_builder(&state);
            let place = location();
            let root = root.to_string_lossy().into_owned();
            let call = RemoteCall {
                commit_stage: false,
                failure_outputs: &failure,
                ..call_in(&root, &state, &log)
            };
            let transport = nowhere();
            let mut attempt = attempt_of(&call, &transport);
            let sent = sent(&mut attempt).expect("the manifest is built");

            let (end, _) = step_end(
                &mut attempt,
                &sent,
                &passed(&place),
                Synced {
                    end: End::Status(0),
                    reason: None,
                },
                Some(&Brought::Nothing),
            );

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert_eq!(
                fs::read_to_string(&record).expect("the record is there"),
                "mac-1",
                "a failure-only run brings nothing back"
            );
        }

        /// The marker's full send is still the recovery path: it reuses no hash of the cache, since one may be wrong, while
        /// a send made full only by another builder's pull reads it.
        #[test]
        fn a_marker_full_send_still_bypasses_the_cache() {
            let (root, cache) = cached_worktree("marker-bypass");
            let state = state_of("marker-bypass");
            let log = scratch("marker-bypass-log").join("out.log");
            let globs = ["**/bin/**".to_owned()];
            cache.save(&v1::outputs_hashes_path(&state, None, KEY));
            fs::write(v1::outputs_from_path(&state, KEY), "builder").expect("the record can be written");
            fs::write(v1::outputs_pending_path(&state, KEY), "").expect("the marker can be written");
            let root = root.to_string_lossy().into_owned();
            let call = on(&crate::test_support::HOST, &root, &globs, &state, &log);
            let transport = nowhere();
            let (abc, _) = sha256_of(&b"abc"[..]).expect("the file's bytes hash");

            let sent = sent(&mut attempt_of(&call, &transport)).expect("the manifest is built");

            assert!(sent.full, "the marker asks for every output");
            assert_eq!(
                sent.built
                    .as_ref()
                    .ok()
                    .and_then(|files| files.get("bin/a.dll"))
                    .map(|held| held.sha256.clone()),
                Some(abc),
                "the marker's full send hashes the file again rather than reuse a hash that may be wrong"
            );
        }

        /// A record the gate cannot write is said, and its marker is left: the next run then asks for every output that
        /// differs rather than send a stale builder's changed set, so a gate killed between the record and the clear,
        /// or one that cannot write its record, is never an under-ask.
        #[test]
        fn a_record_that_cannot_be_written_leaves_the_marker_and_the_next_run_sends_full() {
            let (root, state, log) = worktree("record-unwritable");
            let globs = ["**/bin/**".to_owned()];
            // A folder where the record belongs, which the write's move over it cannot replace.
            let record = v1::outputs_from_path(&state, KEY);
            fs::create_dir(&record).expect("the folder can be made");
            let marker = v1::outputs_pending_path(&state, KEY);
            fs::write(&marker, "").expect("the marker can be written");
            // The fetch cap's count in a row: this run's outputs step ends whatever its record's write did.
            let capped = v1::outputs_capped_path(&state, None, KEY);
            fs::write(&capped, r#"{"v":1,"hits":1}"#).expect("the cap record can be written");
            let place = location();
            let root = root.to_string_lossy().into_owned();
            let call = on(&crate::test_support::HOST, &root, &globs, &state, &log);
            let transport = nowhere();
            let mut attempt = attempt_of(&call, &transport);
            let first = sent(&mut attempt).expect("the manifest is built");

            let (end, _) = step_end(
                &mut attempt,
                &first,
                &passed(&place),
                Synced {
                    end: End::Status(0),
                    reason: None,
                },
                Some(&Brought::Nothing),
            );

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert!(marker.is_file(), "a record the gate cannot write leaves the marker");
            assert!(record.is_dir(), "the record's place holds the folder that was there");
            assert!(!capped.exists(), "the outputs step's end resets the fetch cap's count in a row");
            let said = crate::remote::log_texts(&log);
            let cannot = format!("gate: cannot write {}: ", record.display());
            assert!(said.contains(&cannot), "the run says the record it cannot write: {said}");
            let next = sent(&mut attempt_of(&call, &transport)).expect("the next run's manifest is built");
            assert!(next.full, "the marker left sends the next run full");
        }

        /// A run with no output globs records no builder, so it is held to the marker alone: a failure-only run of a
        /// worktree with no record sends only what changed rather than full for good.
        #[test]
        fn a_failure_only_run_with_no_record_sends_changed_only() {
            let (root, state, log) = worktree("failure-only-no-record");
            let failure = ["**/TestResults/**".to_owned()];
            let root = root.to_string_lossy().into_owned();
            let call = RemoteCall {
                commit_stage: false,
                failure_outputs: &failure,
                ..call_in(&root, &state, &log)
            };
            let transport = nowhere();

            let sent = sent(&mut attempt_of(&call, &transport)).expect("the manifest is built");

            assert!(!sent.full, "a run with no output globs is held to the marker alone");
        }
    }

    #[test]
    fn a_marker_whose_presence_cannot_be_read_counts_as_pending() {
        let folder = scratch("pending");
        assert!(!pending(&folder.join("app-1a2b3c4d.outputs-pending")), "a missing marker");
        fs::write(folder.join("app-1a2b3c4d.outputs-pending"), "").expect("the marker can be written");
        assert!(pending(&folder.join("app-1a2b3c4d.outputs-pending")), "a marker that is there");
        assert!(pending(Path::new("app\0.outputs-pending")), "a path the system cannot look up");
    }

    /// A lab measurement, not a check: how long the walk and the whole manifest build take on a real built worktree,
    /// cold, with an empty hash cache, and warm, with the cache the cold build saves loaded back. Reads the tree from
    /// `GATE_MEASURE_ROOT` and its globs from `GATE_MEASURE_GLOBS` (`;`-separated, [`DEFAULT_OUTPUTS`] when unset),
    /// prints one line of figures, and asserts nothing about time.
    #[test]
    #[ignore = "a lab measurement: set GATE_MEASURE_ROOT to a built worktree"]
    #[expect(clippy::print_stdout, reason = "a lab measurement prints its figures for the operator to read")]
    #[expect(clippy::cast_precision_loss, reason = "a size said to one decimal of a megabyte")]
    fn measure_the_manifest_time_of_a_real_tree() {
        let Ok(root) = std::env::var("GATE_MEASURE_ROOT") else {
            println!("measure: set GATE_MEASURE_ROOT to a built worktree to run this measurement");
            return;
        };
        let root = PathBuf::from(root);
        let globs: Vec<String> = match std::env::var("GATE_MEASURE_GLOBS") {
            Ok(list) => list.split(';').map(str::to_owned).collect(),
            Err(_) => DEFAULT_OUTPUTS.map(str::to_owned).to_vec(),
        };

        let started = Instant::now();
        let parsed = Globs::new(&globs).expect("the measurement's globs are well formed");
        let found = walk(&root, &parsed).expect("the measured tree can be walked");
        let walk_seconds = started.elapsed().as_secs_f64();
        let bytes: u64 = found.iter().map(|file| file.stamp.size).sum();

        let started = Instant::now();
        let built = manifest_line(&root, &globs, usize::MAX, &HashCache::default(), || true);
        let (line, _, saved) = built.expect("the measured tree can be hashed");
        let cold_seconds = started.elapsed().as_secs_f64();
        let path = scratch("measure").join("measure.outputs-hashes");
        saved.save(&path);

        let started = Instant::now();
        let cache = HashCache::load(&path).expect("the saved cache loads");
        manifest_line(&root, &globs, usize::MAX, &cache, || true).expect("the measured tree can be hashed again");
        let warm_seconds = started.elapsed().as_secs_f64();
        let cached = found
            .iter()
            .filter(|file| cache.held(&file.path).is_some_and(|held| held.stamp == read_stamp(&file.full)))
            .count();

        let mib = bytes as f64 / (1024.0 * 1024.0);
        println!(
            "manifest: {}: {} files, {mib:.1} MiB; walk {walk_seconds:.3} s; manifest_line cold {cold_seconds:.3} s, warm {warm_seconds:.3} s \
             ({cached} files cached); line {} bytes",
            root.display(),
            found.len(),
            line.len()
        );
    }

    /// The SHA-256 the PC counted over the channel in the cases below.
    const PULLED_SHA: &str = "aa00000000000000000000000000000000000000000000000000000000000001";

    /// An outputs call that exited 0 having pulled 4096 bytes whose SHA-256 is [`PULLED_SHA`] over a data channel, and
    /// whose ssh stderr said `sent` as the box's sent line, or none.
    fn channel_pulled(sent: Option<String>) -> crate::remote::client::Called {
        let mut called = crate::remote::client::Called::exited_for_tests(0);
        called.channel = Some(super::Dialled::Pulled {
            bytes: 4096,
            sha256: PULLED_SHA.to_owned(),
            took: Duration::from_millis(1_500),
        });
        called.channel_sent = sent.map(|line| format!("[box] {line}"));
        called
    }

    #[test]
    fn a_channel_pull_whose_sent_line_says_the_bytes_and_sha_the_pc_counted_is_whole_and_says_its_pull_line() {
        let called = channel_pulled(Some(gate_wire::channel_sent_line(4096, PULLED_SHA)));

        assert!(super::pulled_whole(&called, false));
        assert_eq!(
            super::channel_pull_line(&called).as_deref(),
            Some("gate: data channel: pull 4096 in 1.5 s")
        );
    }

    /// The PC's own compare of what it pulled with the box's sent line: another SHA-256, another count, or no sent line
    /// at all each leave the pull not whole, so nothing is installed from it and no pull line is said.
    #[test]
    fn a_channel_pull_whose_sent_line_differs_or_is_missing_is_not_whole() {
        let other_sha = "bb00000000000000000000000000000000000000000000000000000000000002";
        for (sent, what) in [
            (Some(gate_wire::channel_sent_line(4096, other_sha)), "another SHA-256"),
            (Some(gate_wire::channel_sent_line(4095, PULLED_SHA)), "another byte count"),
            (None, "no sent line"),
        ] {
            assert!(!super::pulled_whole(&channel_pulled(sent), false), "{what}");
        }
    }
}
