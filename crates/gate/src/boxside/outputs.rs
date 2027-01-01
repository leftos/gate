//! A routed run's outputs on the box. A run with output globs reads the PC's manifest on stdin once its heartbeat beats,
//! removes the outputs archives older than a day, lists the files under the globs before the command, and after a
//! passing command and its back commit packs the files the PC lacks or holds otherwise into `<key>-<nonce>.tar.zst` in
//! the output folder, as the PowerShell wrapper's `Publish-RunOutput` does. The `outputs` verb sends one such archive
//! raw on stdout, or over a data channel the request asks for, then removes it unless a barrier stands and the run's
//! session is not live; it takes no work folder lock, and waits on a run only when the PC asks it to, after a cut
//! (`CutWaitMs`), by the run's stop event and the archive's sharing, never a lock. A run whose command started and whose
//! client went, or whose stop came, packs its failed run's set for that call. A pack that pushes the folder past
//! its size budget removes the archives last written before its own, oldest first, never one written with or after
//! it, and removes its own when that alone is over the budget, ending the run's outputs as not brought back.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufWriter, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gate_args::BoxSeams;
use gate_inputs::failure::{self, Capping, Caps};
use gate_inputs::hash::Hashing;
use gate_router::escaped;
use gate_win32::NamedEvent;
use gate_win32::socket::Stream;
use gate_wire::{
    Channel, Payload, Refusal, SHA256_BYTES, archive_file_name, archive_key, channel_not_completed_line, channel_sent_line, lower_hex, refused_line,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

use crate::answer::{FAILED_STATUS, USAGE_STATUS};
use crate::boxside::channel::{Acked, CHANNEL_CHUNK, Limit, SEND_BUFFER, Watch, proved, read_exactly, shown_error, written};
use crate::boxside::drain;
use crate::boxside::forward::{ClientGone, DRAIN, OutputLock};
use crate::boxside::heartbeat;
use crate::boxside::run::{CLOSED_STATUS, FILE_FLAG_OPEN_REPARSE_POINT, REFUSED_STATUS, SHARING_VIOLATION};
use crate::boxside::stamping;
use crate::boxside::stop::stop_event_name;
use crate::console::Console;
use crate::outputs::archive::pack;
use crate::outputs::glob::Globs;
use crate::outputs::hash::file_sha256;
use crate::outputs::manifest::{Chosen, Listing, Manifest, Wrote, hash_possible_copies, select};
use crate::outputs::walk::{Found, in_context, walk_outputs, walk_with_refused};

/// How long an outputs archive is kept in the output folder before a run with output globs removes it, as the wrapper's
/// `$OutputArchiveHours` keeps it.
const ARCHIVE_AGE: Duration = Duration::from_hours(24);
/// The most the PC's manifest line may hold, its newline included: the shared limit, as the reads count it.
const MANIFEST_LIMIT: u64 = crate::outputs::manifest::MANIFEST_LIMIT as u64;
/// The bytes in one gibibyte, as [`OUTPUTS_BUDGET`] and an over-large archive's size in the line saying so are counted.
const GIB: u64 = 1024 * 1024 * 1024;
/// The most of the output folder's outputs archives the box keeps, in bytes: 50 GiB. A pack that pushes the folder past
/// it removes the other archives, oldest first, until it fits again. The client unpacks an archive to no more bytes.
pub(crate) const OUTPUTS_BUDGET: u64 = 50 * GIB;
/// The line a pack says when there was nothing to bring back, and so no archive was written.
pub(super) const NOTHING_PACKED: &str = "gate-remote-outputs: 0";
/// How long is added to the idle limit for the PC's acknowledgement for each whole MiB the send buffer can still hold
/// unsent: it covers a path of 128 KiB/s.
const ACK_SLOW_PATH_PER_MIB: Duration = Duration::from_secs(8);

/// What a run with output or failure output globs asks for: the globs, the failure output globs, whether every file
/// counts as changed (`OutputsFull`), the caps a failed command's set is held to, the name of its archive and the folder
/// it goes in.
pub(super) struct Asked<'a> {
    globs: Globs,
    /// The run's failure output globs, which a failed command brings back beside its test reports; `None` for a run
    /// without any.
    failure: Option<Globs>,
    full: bool,
    capping: Capping,
    /// Whether only the files the run created or changed are packed: a failed command's set, whose test reports and
    /// failure outputs say what this run did, and a passing command's under `OutputsWritten`.
    written_only: bool,
    /// The name of the run's own outputs archive in its output folder.
    pub(super) archive: String,
    /// The output folder the archive is written in.
    pub(super) folder: &'a str,
}

impl<'a> Asked<'a> {
    /// The outputs of a run of the work folder `key`, its outputs nonce `nonce`, asking for the output globs `globs`
    /// and the failure output globs `failure`: `None` when both are empty; else the usage line saying why a glob cannot
    /// be matched.
    pub(super) fn new(
        (globs, failure): (&[String], &[String]),
        full: bool,
        key: &str,
        nonce: &str,
        folder: &'a str,
    ) -> Result<Option<Asked<'a>>, String> {
        if globs.is_empty() && failure.is_empty() {
            return Ok(None);
        }
        let globs = Globs::new(globs).map_err(|reason| format!("gate: box payload Outputs {reason}"))?;
        let failure = if failure.is_empty() {
            None
        } else {
            Some(Globs::new(failure).map_err(|reason| format!("gate: box payload FailureOutputs {reason}"))?)
        };
        Ok(Some(Asked {
            globs,
            failure,
            full,
            capping: Capping::Uncapped,
            written_only: false,
            archive: archive_file_name(key, nonce),
            folder,
        }))
    }

    /// These outputs, holding only the files the run created or changed for a passing command too when `written` says so
    /// (`OutputsWritten`).
    pub(super) fn written_only(self, written: bool) -> Asked<'a> {
        Asked {
            written_only: written,
            ..self
        }
    }

    /// What a failed command brings back, in the same archive and folder: the failed run's set of these outputs
    /// ([`failure::failed_run_globs`]), its failure outputs held to `caps` ([`Capping`]), holding only the files the run
    /// created or changed; `None` when no glob names a `TestResults` folder and there are no failure output globs.
    pub(super) fn failed_run(&self, caps: Caps) -> Option<Asked<'a>> {
        let (globs, capping) = failure::failed_run_globs(&self.globs, self.failure.as_ref(), caps)?;
        Some(Asked {
            globs,
            failure: None,
            full: self.full,
            capping,
            written_only: true,
            archive: self.archive.clone(),
            folder: self.folder,
        })
    }

    /// The globs the listing before the command walks: the output globs and the failure output globs together, so a
    /// failed command's outputs are judged by it as a passing one's are, under `OutputsFull` too, where the listing
    /// still tells each file the run wrote from one it did not ([`Listing::written`]).
    fn listed_globs(&self) -> Globs {
        self.failure
            .as_ref()
            .map_or_else(|| self.globs.clone(), |failure| self.globs.joined(failure))
    }

    /// The files of `chosen` this set packs: only those the run wrote ([`Wrote::ThisRun`]) for a failed command's set
    /// and under `OutputsWritten`, else all of them.
    fn kept<'found>(&self, chosen: Vec<Chosen<'found>>) -> Vec<Chosen<'found>> {
        if self.written_only {
            chosen.into_iter().filter(|item| item.wrote == Wrote::ThisRun).collect()
        } else {
            chosen
        }
    }
}

/// The caps a failed command's failure outputs are held to: the `--test-box-failure-cap-bytes` seam's when given, else
/// [`Caps::BUILT_IN`].
pub(super) fn failure_caps(seams: &BoxSeams) -> Caps {
    seams.failure_cap_bytes.map_or(Caps::BUILT_IN, Caps::of_seam)
}

/// The PC's manifest, read from `input` up to its first newline or its end, never waiting past the newline and never
/// reading more than [`MANIFEST_LIMIT`] bytes; else why it cannot be read, which the run says once its command has
/// passed. A line that reaches the limit without its newline cannot be read. The read has no deadline: a client that
/// stops sending is ended by its own watchdog, which closes the connection and so ends the input.
pub(super) fn read_manifest(input: impl BufRead) -> Result<Manifest, String> {
    let line = super::bounded_line(input, MANIFEST_LIMIT).map_err(|unread| match unread {
        super::Unread::OverLimit => "the outputs manifest reaches 64 MiB without a newline".to_owned(),
        super::Unread::Failed(error) => format!("the outputs manifest could not be read: {error}"),
    })?;
    let line = String::from_utf8(line).map_err(|_| "the outputs manifest is not UTF-8".to_owned())?;
    Manifest::parse(&line)
}

/// Removes each outputs archive in `asked`'s output folder, a file named `<key>-<nonce>.tar.zst` as the box names one,
/// last written more than [`ARCHIVE_AGE`] before `now`; every other file is left alone. The lines saying each archive
/// that could not be removed, or that the folder could not be listed. A missing folder holds nothing to remove, and an
/// archive gone before its removal, as another run's prune may take it, counts as removed.
pub(super) fn prune(asked: &Asked<'_>, now: SystemTime) -> Vec<String> {
    let folder = Path::new(asked.folder);
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => return vec![not_listed(folder, &error)],
    };
    let mut lines = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                // Not read further: a listing that failed once can fail the same way at each later entry.
                lines.push(not_listed(folder, &error));
                break;
            }
        };
        if let Err(error) = remove_if_old(&entry, now) {
            lines.push(could_not_remove(&entry.path(), &error));
        }
    }
    lines
}

/// The line saying the outputs archive at `path` could not be removed, for `error`.
fn could_not_remove(path: &Path, error: &io::Error) -> String {
    format!(
        "gate: remote could not remove the old outputs archive {}",
        escaped(&in_context(path, error).to_string())
    )
}

/// The line saying the outputs archive at `path` could not be read, for `error`.
fn could_not_read(path: &Path, error: &io::Error) -> String {
    format!(
        "gate: remote could not read the outputs archive {}",
        escaped(&in_context(path, error).to_string())
    )
}

/// The line saying the output folder `folder` could not be listed for its old archives, for `error`.
fn not_listed(folder: &Path, error: &io::Error) -> String {
    format!(
        "gate: remote could not list the old outputs archives in {}",
        escaped(&in_context(folder, error).to_string())
    )
}

/// Removes the file `entry` when it is an outputs archive last written more than [`ARCHIVE_AGE`] before `now`; one
/// already gone counts as removed.
fn remove_if_old(entry: &fs::DirEntry, now: SystemTime) -> io::Result<()> {
    if entry.file_name().to_str().and_then(archive_key).is_none() {
        return Ok(());
    }
    let metadata = entry.metadata()?;
    let old = now.duration_since(metadata.modified()?).is_ok_and(|age| age > ARCHIVE_AGE);
    if !(metadata.is_file() && old) {
        return Ok(());
    }
    remove_archive(&entry.path())
}

/// Removes the outputs archive at `path`; one already gone, as another run's trim may take it, counts as removed.
fn remove_archive(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// An outputs archive in the output folder: where it is, how big it is, its last write, and whether it is the run's own.
struct Archive {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    own: bool,
}

/// What a trim of the output folder found.
pub(super) struct Trimmed {
    /// The lines saying each archive that could not be removed, in the order they were tried.
    pub(super) lines: Vec<String>,
    /// Why the run's own archive is not brought back, `None` when it is: [`over_budget_reason`]'s line for one alone
    /// over the budget, which has been removed, or [`GONE_BEFORE_SENT`] for one gone before the trim.
    pub(super) reason: Option<String>,
}

/// The output folder's size budget: the `--test-outputs-budget-bytes` seam's bytes when given, else [`OUTPUTS_BUDGET`].
pub(super) fn budget(seams: &BoxSeams) -> u64 {
    seams.outputs_budget_bytes.unwrap_or(OUTPUTS_BUDGET)
}

/// Brings the output folder back within `budget` bytes after a pack wrote the run's own archive named `own`. An own
/// archive gone before the trim is not brought back ([`GONE_BEFORE_SENT`]); one alone larger than the budget is removed
/// and no other archive is touched, since none of them could bring the folder within it and they belong to runs whose
/// PCs may still fetch them; else the archives last written strictly before the run's own are removed, oldest first,
/// until the folder fits. An archive last written with the run's own or after it is never removed, so two runs packing
/// at once never remove each other's fresh archives: the newer run's own trim covers the older ones. The lines saying
/// each archive that could not be removed are returned beside why the run's own archive is not brought back, `None`
/// when it is. A folder that could not be listed whole is left as it is, its line returned.
pub(super) fn trim(folder: &Path, own: &str, budget: u64) -> Trimmed {
    let mut lines = Vec::new();
    let Some(archives) = archives(folder, own, &mut lines) else {
        return Trimmed { lines, reason: None };
    };
    let Some(mine) = archives.iter().find(|archive| archive.own) else {
        return Trimmed {
            lines,
            reason: Some(GONE_BEFORE_SENT.to_owned()),
        };
    };
    if mine.size > budget {
        if let Err(error) = remove_archive(&mine.path) {
            lines.push(could_not_remove(&mine.path, &error));
        }
        return Trimmed {
            lines,
            reason: Some(over_budget_reason(mine.size)),
        };
    }
    let total = archives.iter().fold(0_u64, |total, archive| total.saturating_add(archive.size));
    trim_to_fit(&archives, mine, total, budget, &mut lines);
    Trimmed { lines, reason: None }
}

/// The reason a passing run's outputs are not brought back when the run's own archive was gone before the trim, as
/// another run's trim or the age prune may take it.
const GONE_BEFORE_SENT: &str = "the archive was removed before it could be sent";

/// The reason a passing run's outputs are not brought back when the run's own archive alone is over the budget: its
/// size in GiB to one decimal, and the budget the box keeps.
fn over_budget_reason(bytes: u64) -> String {
    let tenths = bytes.saturating_mul(10) / GIB;
    format!(
        "the archive is {}.{} GiB, more than the box keeps ({} GiB)",
        tenths / 10,
        tenths % 10,
        OUTPUTS_BUDGET / GIB
    )
}

/// The outputs archives in `folder`, the run's own named `own` marked, with their sizes and last writes; `None` when
/// the folder or an entry of the listing could not be read, its line pushed to `lines`, so a trim is never taken from a
/// listing that is not whole. An entry that is not an outputs archive, or is not a plain file, is left out, and one
/// whose metadata cannot be read is said and left out too.
fn archives(folder: &Path, own: &str, lines: &mut Vec<String>) -> Option<Vec<Archive>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(error) => {
            lines.push(not_listed(folder, &error));
            return None;
        }
    };
    let mut archives = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                lines.push(not_listed(folder, &error));
                return None;
            }
        };
        match archive_of(&entry, own) {
            Ok(Some(archive)) => archives.push(archive),
            Ok(None) => {}
            Err(error) => lines.push(could_not_read(&entry.path(), &error)),
        }
    }
    Some(archives)
}

/// The outputs archive `entry` is, the run's own when its name is `own`; `None` when it is not an outputs archive or is
/// not a plain file; else why it could not be read.
fn archive_of(entry: &fs::DirEntry, own: &str) -> io::Result<Option<Archive>> {
    let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
        return Ok(None);
    };
    if archive_key(&name).is_none() {
        return Ok(None);
    }
    let metadata = entry.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    Ok(Some(Archive {
        path: entry.path(),
        size: metadata.len(),
        modified: metadata.modified()?,
        own: name == own,
    }))
}

/// Removes the archives of `archives` last written strictly before the run's own `mine`, oldest first and by path among
/// ones last written together, until their `total` size is within `budget`, saying each that cannot be removed and going
/// on to the next. An archive written with the run's own or after it is left alone, and the folder stays over the budget
/// when no older one is left.
fn trim_to_fit(archives: &[Archive], mine: &Archive, mut total: u64, budget: u64, lines: &mut Vec<String>) {
    let mut older: Vec<&Archive> = archives.iter().filter(|archive| archive.modified < mine.modified).collect();
    older.sort_by(|left, right| left.modified.cmp(&right.modified).then_with(|| left.path.cmp(&right.path)));
    for archive in older {
        if total <= budget {
            return;
        }
        match remove_archive(&archive.path) {
            Ok(()) => total = total.saturating_sub(archive.size),
            Err(error) => lines.push(could_not_remove(&archive.path, &error)),
        }
    }
}

/// The stat listing of the files under [`Asked::listed_globs`] in `work`, taken before the command so a file below a
/// `.tmp` folder comes back only from the run that wrote it, marked [`Listing::under_outputs_full`] under
/// `OutputsFull`, and a failed command's set, and a passing one's under `OutputsWritten`, hold only the files it shows the run created or
/// changed; or, when the
/// walk fails, no listing and the line saying so ([`unlisted_line`]): then every file outside a `.tmp` folder counts as
/// changed and none below one comes back ([`select`]), and a set of only the files the run wrote holds none.
pub(super) fn listing(asked: &Asked<'_>, work: &Path) -> (Option<Listing>, Option<String>) {
    let globs = asked.listed_globs();
    let found = if globs.is_empty() {
        Vec::new()
    } else {
        match walk_outputs(work, &globs) {
            Ok(found) => found,
            Err(error) => return (None, Some(unlisted_line(&error.to_string(), asked.written_only))),
        }
    };
    let listing = Listing::of(&found);
    (Some(if asked.full { listing.under_outputs_full() } else { listing }), None)
}

/// The line the box says when its listing before the command could not be taken for `error`, and what is then not brought back: every
/// output of a run that brings back only what its command wrote, as `written_only` says.
fn unlisted_line(error: &str, written_only: bool) -> String {
    let left = if written_only {
        "the outputs are not brought back this run"
    } else {
        "outputs under .tmp, and every output of a failed command, are not brought back this run"
    };
    format!("gate: remote could not list the outputs before the command: {}; {left}", escaped(error))
}

/// Packs the files under `asked`'s globs in `work` to bring back after a passing command ([`select`]),
/// under `OutputsWritten` only those its command created or changed, or a failed one's
/// test reports and failure outputs ([`Asked::failed_run`]), only the files `listing` shows the run created or changed
/// ([`Wrote::ThisRun`]), the failure outputs held to their caps, leaving out `skip`, the paths of the run's back commit,
/// which the sync-back replaces on the PC, so no copy is made from the PC's file at one of them either: the line saying
/// how many were packed and the archive's name, and the line before it saying the archive's size in bytes as the pack wrote them
/// ([`size_line`]); or `gate-remote-outputs: 0` with no archive written when none were; and before them the line saying
/// the files [`select`] would have packed but for a name this PC cannot take ([`skipped_line`]), when there were any.
/// Else why the outputs are not brought back; an archive left half written is removed. The archive is made anew: a file
/// or a link already at its name fails the pack and is left as it is. A file whose final path is not inside `work`
/// fails the pack ([`pack`]). The archive is opened sharing reads only while it is packed, so another run's trim cannot
/// remove it before it is whole, and an `outputs` call that waits for its run sends none of it before it is whole.
/// `--test-box-pack-delay-ms` stands in for a slow pack as `delay`: the wait between the archive's creation and its
/// first byte.
pub(super) fn bring_back(
    asked: &Asked<'_>,
    manifest: &Result<Manifest, String>,
    listing: Option<&Listing>,
    work: &Path,
    (skip, delay): (&[String], Option<Duration>),
) -> Result<Brought, String> {
    let manifest = manifest.as_ref().map_err(Clone::clone)?;
    if asked.globs.is_empty() {
        return Ok(Brought {
            skipped: None,
            left: Vec::new(),
            size: None,
            line: NOTHING_PACKED.to_owned(),
        });
    }
    let walked = walk_with_refused(work, &asked.globs).map_err(|error| format!("the outputs could not be listed: {error}"))?;
    let hash = |file: &Found| file_sha256(&file.full);
    let refused = asked.kept(select(&walked.refused, manifest, listing, skip, hash).map_err(|error| error.to_string())?);
    let skipped = skipped_line(&refused.iter().map(|chosen| chosen.file).collect::<Vec<_>>());
    let chosen = asked.kept(select(&walked.found, manifest, listing, skip, hash).map_err(|error| error.to_string())?);
    let (mut chosen, left) = asked.capping.capped(chosen);
    if chosen.is_empty() {
        return Ok(Brought {
            skipped,
            left,
            size: None,
            line: NOTHING_PACKED.to_owned(),
        });
    }
    hash_possible_copies(&mut chosen, manifest, hash).map_err(|error| error.to_string())?;
    fs::create_dir_all(asked.folder).map_err(|error| format!("cannot make the output folder {}: {error}", asked.folder))?;
    let path = Path::new(asked.folder).join(&asked.archive);
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ)
        .open(&path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    if let Some(delay) = delay {
        thread::sleep(delay);
    }
    match pack(BufWriter::new(file), work, &chosen, &manifest.by_hash(skip)) {
        Ok(packed) => Ok(Brought {
            skipped,
            left,
            size: Some(size_line(packed.compressed)),
            line: format!("gate-remote-outputs: {} {}", packed.entries.len(), asked.archive),
        }),
        Err(error) => match fs::remove_file(&path) {
            Ok(()) => Err(error.to_string()),
            Err(removal) => Err(format!("{error}; and {} could not be removed: {removal}", path.display())),
        },
    }
}

/// What [`bring_back`] has the box say: the line of the files left out for names this PC cannot take, when there were
/// any; the line saying each failure output left on the builder for a cap, in walk order; the archive's size line, when
/// it packed one; and the outputs line, said last.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Brought {
    pub(super) skipped: Option<String>,
    pub(super) left: Vec<String>,
    pub(super) size: Option<String>,
    pub(super) line: String,
}

/// The line the box says just before its outputs line once it packed an archive of `bytes`: a line of its own, so a PC
/// that reads only the outputs line, which it compares whole, still takes the box's.
fn size_line(bytes: u64) -> String {
    format!("gate-remote-outputs-size: {bytes}")
}

/// The start of the line saying the run's outputs leave out files for names this PC cannot take ([`skipped_line`]),
/// which the PC's client reads on standard error. A command can print it too, which only makes the PC count the run's
/// outputs as not brought back.
pub(crate) const NAMES_SKIPPED: &str = "gate: remote outputs: skipped ";

/// The line saying the run's outputs leave out the files `skipped` for names this PC cannot take, naming the first, cut
/// to [`NAMED_PATH_LIMIT`] bytes, and marking that more follow; `None` when there are none.
fn skipped_line(skipped: &[&Found]) -> Option<String> {
    let first = skipped.first()?;
    let named = &first.path[..first.path.floor_char_boundary(NAMED_PATH_LIMIT)];
    let cut = if named.len() < first.path.len() { "\u{2026}" } else { "" };
    let more = if skipped.len() > 1 { ", \u{2026}" } else { "" };
    Some(format!(
        "{NAMES_SKIPPED}{} file(s) with names this PC cannot take: {}{cut}{more}",
        skipped.len(),
        escaped(named)
    ))
}

/// The most bytes of a path [`skipped_line`] names, which keeps the line well under the PC's line cap.
const NAMED_PATH_LIMIT: usize = 1024;

/// The line saying a passing run's outputs are not brought back, for `reason`.
pub(super) fn not_brought_back(reason: &str) -> String {
    format!("gate: remote outputs not brought back: {}", escaped(reason))
}

/// Answers `gate box outputs`: the archive the payload's `Name` names in its `OutputFolder`, sent raw on stdout, then
/// removed. A work folder or output folder the payload gets wrong, or a payload without a `Name`, is a usage error (2);
/// a `Name` given that is not an outputs archive of the work folder, an archive that does not exist or one that cannot
/// be read or sent ends with status 1, and a sent archive that cannot be removed is said and left for a later run's
/// [`prune`], status 0; one already gone says nothing.
///
/// Before it sends, the call renews the payload's drain session ([`drain::renewed_at`]) and holds it until it returns.
/// It is never refused: an archive of a session the drain found dead while a barrier stands is sent and kept, said
/// with [`KEPT_DRAINED`], as is one sent when the drain could not be read, said `gate: drain failed: {why}`.
///
/// A payload with a `Channel` ([`Payload::channel`]) has the archive sent over a data channel of its own instead
/// ([`served`]), only once every check above passed and the archive is open: nothing goes on stdout, the archive is
/// removed (or kept, as above) only once the PC's ack matched what was sent, and a channel that did not complete keeps
/// it, says the `channel` refusal tag and why, and ends with the refusal status.
///
/// A payload with `CutWaitMs` ([`Payload::cut_wait`]), sent after the PC cut the run, also names the run's `Job` and
/// has the call wait, once its session is renewed, for that run to be over ([`waited`]) before it opens the archive: a
/// run over that packed nothing says `gate-remote-outputs: 0` and sends nothing, status 0, and a run still going once
/// the wait's bound has passed is said as not finished, status 1, nothing sent. A call whose own caller goes while it
/// waits stops waiting, sends and says nothing, and ends with 255, the archive left for the prune.
pub(super) fn outputs(payload: &Payload, seams: &BoxSeams, console: &mut Console) -> u32 {
    let (work, folder, session, channel) = match asked_of(payload) {
        Ok(read) => read,
        Err(line) => {
            stamping::err(console, &line);
            return u32::from(USAGE_STATUS);
        }
    };
    let name = match payload.archive_name() {
        Ok(name) => name,
        Err(line) => {
            stamping::err(console, &line);
            let lacking = payload.text("Name").is_err();
            return u32::from(if lacking { USAGE_STATUS } else { FAILED_STATUS });
        }
    };
    let waits = match cut_waited(payload) {
        Ok(waits) => waits.map(|(bound, job)| Waiting { bound, job, work }),
        Err(line) => {
            stamping::err(console, &line);
            return u32::from(USAGE_STATUS);
        }
    };
    let path = Path::new(folder).join(name);
    let (_held, removal) = renewal(work, session, seams, console);
    let archive = match archive_opened(&path, name, waits, seams, console) {
        Ok(archive) => archive,
        Err(status) => return status,
    };
    let then = |console: &mut Console| removed(&removal, &path, name, console);
    match &channel {
        Some((channel, nonce)) => over_channel(&archive, (channel, nonce), seams, console, then),
        None => over_stdout(archive, name, console, then),
    }
}

/// A call's wait for its run: the bound it waits, the run's `job` for its stop event, and its work folder `work`, whose
/// work root each beat touches before its line.
struct Waiting<'a> {
    bound: Duration,
    job: &'a str,
    /// The run's work folder, `<root>\work\<key>`; the beat touches its work root.
    work: &'a str,
}

/// The archive `name` at `path` opened for sending: at once for a call that does not wait, else once the run that
/// `waits` names, with its bound, is over ([`waited`]). Else the status the verb ends on, its line said: 0 for a run
/// over that packed nothing, 1 for a run still going or an archive that cannot be opened, and 255, saying nothing, for
/// a call whose own caller went while it waited, the archive left for the prune.
fn archive_opened(path: &Path, name: &str, waits: Option<Waiting<'_>>, seams: &BoxSeams, console: &mut Console) -> Result<File, u32> {
    let Some(waiting) = waits else {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        return opened(path, share).map_err(|unsent| failed_said(&unsent.line(name), console));
    };
    let event = stop_event_name(waiting.job);
    match waited(path, &event, &waiting, seams, console) {
        Ok(archive) => Ok(archive),
        Err(Unwaited::Nothing) => {
            stamping::protocol(console, NOTHING_PACKED);
            Err(0)
        }
        // No one is left to tell: nothing is sent or said.
        Err(Unwaited::CallerGone) => Err(CLOSED_STATUS),
        Err(Unwaited::Going) => Err(failed_said(&still_going_line(name, waiting.bound), console)),
        Err(Unwaited::Unsent(unsent)) => Err(failed_said(&unsent.line(name), console)),
    }
}

/// Says `line` on stderr; the verb's failure status, 1.
fn failed_said(line: &str, console: &mut Console) -> u32 {
    stamping::err(console, line);
    u32::from(FAILED_STATUS)
}

/// How often a call that waits for its run ([`waited`]) looks whether the run is over.
const CUT_WAIT_STEP: Duration = Duration::from_millis(100);

/// The wait the payload asks for ([`Payload::cut_wait`]) and the job name of the run it waits for; `None` for a call
/// that does not wait, which reads no job name. Else the usage line.
fn cut_waited(payload: &Payload) -> Result<Option<(Duration, &str)>, String> {
    match payload.cut_wait()? {
        Some(bound) => Ok(Some((bound, payload.key().and_then(|key| payload.job(key))?))),
        None => Ok(None),
    }
}

/// Why a call that waits for its run sends no archive.
enum Unwaited {
    /// The run is over and packed nothing: no archive is at its name.
    Nothing,
    /// The run was still going, or still writing the archive, once the wait's bound had passed.
    Going,
    /// The archive could not be opened, for this.
    Unsent(Unsent),
    /// The call's own caller went while it waited: its heartbeat found stderr's reader gone.
    CallerGone,
}

/// The archive at `path` opened once the run that packs it is over: once the run's stop event `event` no longer
/// exists, as the run drops it only after its pack, and then only once no writer holds the archive open. Looks every
/// [`CUT_WAIT_STEP`] for up to `bound`; meanwhile the heartbeat says `gate-remote-heartbeat: 0` on stderr every period
/// ([`heartbeat::period`]), so the PC's watch of a silent call does not cut it. Each beat first opens and drops the work
/// root of `waiting.work` ([`heartbeat::touched_root`]), so a volume that stops answering silences the beats and the
/// PC's stall watch ends the call. An event that cannot be looked at is a run still going: nothing half written is ever
/// sent. A beat that finds the call's own caller gone ends the wait ([`Unwaited::CallerGone`]).
fn waited(path: &Path, event: &str, waiting: &Waiting<'_>, seams: &BoxSeams, console: &mut Console) -> Result<File, Unwaited> {
    let lock = OutputLock::default();
    let gone = ClientGone::default();
    let pump = heartbeat::start(&lock, &gone, heartbeat::period(seams), heartbeat::touched_root(waiting.work))
        .inspect_err(|error| stamping::err(console, &gate_watchdog::start_failed_line(&error)))
        .ok();
    let began = Instant::now();
    let found = loop {
        if gone.load(Ordering::SeqCst) {
            break Err(Unwaited::CallerGone);
        }
        if let Some(found) = run_over(path, event) {
            break found;
        }
        if began.elapsed() >= waiting.bound {
            break Err(Unwaited::Going);
        }
        thread::sleep(CUT_WAIT_STEP);
    };
    if let Some(pump) = pump {
        // Stopped before any other line, so none lands inside a beat; a pump left stuck changes nothing here.
        let _ = pump.stop_within(DRAIN);
    }
    found
}

/// The archive at `path` once the run whose stop event is `event` is over and no writer holds the archive open:
/// opened sharing reads and deletes only, so an open writer fails the open with a sharing violation; `Nothing` when
/// the run is over and no archive is there. `None` while the run or its writer may still be going.
fn run_over(path: &Path, event: &str) -> Option<Result<File, Unwaited>> {
    // The handle is dropped at once: the look holds nothing of the run's.
    if !matches!(NamedEvent::open_existing(event), Ok(None)) {
        return None;
    }
    match opened(path, FILE_SHARE_READ | FILE_SHARE_DELETE) {
        Ok(archive) => Some(Ok(archive)),
        Err(Unsent::Missing) => Some(Err(Unwaited::Nothing)),
        Err(Unsent::Unread(error)) if error.raw_os_error() == Some(SHARING_VIOLATION) => None,
        Err(unsent) => Some(Err(Unwaited::Unsent(unsent))),
    }
}

/// The line a call that waited `bound` for its run says of the archive `name` it did not send: the bound in whole
/// seconds, rounded up, at least 1.
fn still_going_line(name: &str, bound: Duration) -> String {
    let seconds = bound.as_millis().div_ceil(1000).max(1);
    format!("gate: remote outputs archive {name} is not finished: the run is still going after {seconds} s")
}

/// The work folder, the output folder, the drain session and the data channel with its nonce the payload asks for;
/// else the usage line.
#[expect(clippy::type_complexity, reason = "the four reads the verb takes at once, each named where it is bound")]
fn asked_of(payload: &Payload) -> Result<(&str, &str, Option<&str>, Option<(Channel, &str)>), String> {
    let (_, work) = payload.work_folder()?;
    Ok((work, payload.output_folder(work)?, payload.session()?, asked_channel(payload)?))
}

/// The drain renewal of the call's session and what the call does with the archive once it is sent: removes it, keeps
/// it for a dead session under a standing barrier, or keeps it when the drain could not be read, which it says.
fn renewal(work: &str, session: Option<&str>, seams: &BoxSeams, console: &mut Console) -> (Option<drain::Admitted>, Removal) {
    match drain::renewed_at(work, session, seams, console) {
        Ok(renewal) if renewal.may_delete => (renewal.held, Removal::Remove),
        Ok(renewal) => (renewal.held, Removal::KeepDrained),
        Err(why) => {
            stamping::err(console, &format!("gate: drain failed: {why}"));
            (None, Removal::Keep)
        }
    }
}

/// Sends the opened `archive` named `name` on stdout, then does `then` with it; the verb's status.
fn over_stdout(archive: File, name: &str, console: &mut Console, then: impl FnOnce(&mut Console)) -> u32 {
    match copy(archive, &mut io::stdout().lock()) {
        Ok(()) => {
            then(console);
            0
        }
        Err(unsent) => {
            stamping::err(console, &unsent.line(name));
            u32::from(FAILED_STATUS)
        }
    }
}

/// Sends the opened `archive` over the data channel of the call carrying the nonce ([`served`]); once the PC's ack
/// matched, does `then` with it and waits for the PC to close. The verb's status: 0, or the refusal status once the
/// `channel` refusal tag and why are said.
fn over_channel(archive: &File, asked: (&Channel, &str), seams: &BoxSeams, console: &mut Console, then: impl FnOnce(&mut Console)) -> u32 {
    let (channel, nonce) = asked;
    match served(archive, channel, nonce, seams, console) {
        Ok(acked) => {
            then(console);
            acked.closed();
            0
        }
        Err(why) => {
            stamping::protocol(console, &refused_line(nonce, Refusal::Channel));
            stamping::err(console, &channel_not_completed_line(&why));
            REFUSED_STATUS
        }
    }
}

/// The request's data channel and the nonce its lines carry; `None` for a request without one. Else the usage line.
fn asked_channel(payload: &Payload) -> Result<Option<(Channel, &str)>, String> {
    match payload.channel()? {
        Some(channel) => Ok(Some((channel, payload.nonce()?))),
        None => Ok(None),
    }
}

/// Does with the sent archive `name` at `path` what `removal` says.
fn removed(removal: &Removal, path: &Path, name: &str, console: &mut Console) {
    match removal {
        Removal::Remove => removed_after_send(path, name, console),
        Removal::KeepDrained => stamping::err(console, KEPT_DRAINED),
        Removal::Keep => {}
    }
}

/// How long the box waits for the PC's acknowledgement once `sent` bytes are in a `send_buffer`-byte send buffer: `idle`
/// plus [`ACK_SLOW_PATH_PER_MIB`] for each whole MiB of `sent` the buffer can still hold unsent, a negative buffer
/// counting as 0.
fn ack_wait(idle: Duration, sent: u64, send_buffer: i32) -> Duration {
    let buffered = sent.min(u64::from(send_buffer.max(0).cast_unsigned()));
    let whole_mib = buffered / (1024 * 1024);
    idle + ACK_SLOW_PATH_PER_MIB * u32::try_from(whole_mib).unwrap_or(u32::MAX)
}

/// Reads the PC's acknowledgement of the archive on `stream` within `wait`: when `beat` holds the period, the heartbeat
/// says `gate-remote-heartbeat: 0` on stderr every period meanwhile, as [`waited`] beats, so the PC's stall watch does
/// not cut the wait; a beat that cannot start is said and the wait goes on without. The acknowledgement, else why it did
/// not come.
fn acknowledged(
    stream: &Stream,
    wait: Duration,
    beat: Option<Duration>,
    console: &mut Console,
    watch: &mut Watch,
) -> Result<[u8; SHA256_BYTES], String> {
    let lock = OutputLock::default();
    let gone = ClientGone::default();
    let pump = beat.and_then(|period| {
        // The archive is sent; the volume no longer matters to this wait.
        heartbeat::start(&lock, &gone, period, None)
            .inspect_err(|error| stamping::err(console, &gate_watchdog::start_failed_line(&error)))
            .ok()
    });
    let mut ack = [0_u8; SHA256_BYTES];
    let read = read_exactly(stream, &mut ack, Limit::Idle(wait), watch);
    if let Some(pump) = pump {
        // Stopped before any other line, so none lands inside a beat; a pump left stuck changes nothing here.
        let _ = pump.stop_within(DRAIN);
    }
    read.map(|()| ack).map_err(|why| format!("{why} before its acknowledgement"))
}

/// Serves the opened `archive` over the data channel `channel` of the call carrying `nonce`: opens it ([`proved`]),
/// sends the archive and checks the PC's ack against its SHA-256, then says the sent line. The connection once acked;
/// else why the channel did not complete, which never holds a proof.
fn served(archive: &File, channel: &Channel, nonce: &str, seams: &BoxSeams, console: &mut Console) -> Result<Acked, String> {
    let (stream, idle, mut watch) = proved(channel, nonce, seams, console)?;
    let send_buffer = match seams.channel_send_buffer_bytes {
        Some(bytes) => i32::try_from(bytes).map_err(|error| format!("cannot set the send buffer: {error}"))?,
        None => SEND_BUFFER,
    };
    stream
        .set_send_buffer(send_buffer)
        .map_err(|error| format!("cannot set the send buffer: {}", shown_error(&error)))?;
    let (sha256, bytes) = archive_sent(archive, &stream, idle, &mut watch)?;
    let wait = ack_wait(idle, bytes, send_buffer);
    let beat = (wait > idle).then(|| heartbeat::period(seams));
    let ack = acknowledged(&stream, wait, beat, console, &mut watch)?;
    if lower_hex(&ack) != sha256 {
        return Err("the PC's acknowledgement does not match what was sent".to_owned());
    }
    stamping::err(console, &channel_sent_line(bytes, &sha256));
    Ok(Acked { stream, idle, watch })
}

/// Sends the whole of `archive` on `stream` in [`CHANNEL_CHUNK`] pieces; the SHA-256 in lower-case hex and the count of
/// the bytes sent, else why not.
fn archive_sent(archive: &File, stream: &Stream, idle: Duration, watch: &mut Watch) -> Result<(String, u64), String> {
    let mut buffer = vec![0_u8; CHANNEL_CHUNK];
    let mut reader = Hashing::new(archive);
    loop {
        let read = match io::Read::read(&mut reader, &mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(format!("cannot read the archive: {}", shown_error(&error))),
        };
        written(stream, &buffer[..read], idle, watch)?;
    }
    Ok(reader.finish())
}

/// The line an `outputs` call says when it keeps the archive it sent, its session dead under a standing barrier.
const KEPT_DRAINED: &str = "gate: remote outputs kept: the builder is drained";

/// What an `outputs` call does with the archive it sent.
enum Removal {
    Remove,
    /// Kept, its session dead under a standing barrier.
    KeepDrained,
    /// Kept, the drain unread.
    Keep,
}

/// Removes the sent archive `name` at `path`, saying a removal that failed.
fn removed_after_send(path: &Path, name: &str, console: &mut Console) {
    if let Err(error) = remove_archive(path) {
        stamping::err(
            console,
            &format!(
                "gate: remote could not remove the outputs archive {name}: {}",
                escaped(&error.to_string())
            ),
        );
    }
}

/// Why an archive was not sent.
enum Unsent {
    Missing,
    Unread(io::Error),
    Unwritten(io::Error),
}

impl Unsent {
    /// The line saying so of the archive `name`, an archive name the payload's check let through.
    fn line(&self, name: &str) -> String {
        match self {
            Unsent::Missing => format!("gate: remote outputs archive {name} does not exist"),
            Unsent::Unread(error) => format!("gate: remote could not read the outputs archive {name}: {}", escaped(&error.to_string())),
            Unsent::Unwritten(error) => format!("gate: remote could not send the outputs archive {name}: {}", escaped(&error.to_string())),
        }
    }
}

/// The plain file at `path` opened for reading, sharing what `share` allows, never a link's target; else why it cannot
/// be sent.
fn opened(path: &Path, share: u32) -> Result<File, Unsent> {
    let archive = match OpenOptions::new()
        .read(true)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(archive) => archive,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Unsent::Missing),
        Err(error) => return Err(Unsent::Unread(error)),
    };
    gate_win32::check_plain_file(&archive).map_err(Unsent::Unread)?;
    Ok(archive)
}

/// Copies the opened `archive` to `sink` through a fixed buffer, then flushes it.
fn copy(mut archive: File, sink: &mut impl Write) -> Result<(), Unsent> {
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let read = match io::Read::read(&mut archive, &mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(Unsent::Unread(error)),
        };
        sink.write_all(&buffer[..read]).map_err(Unsent::Unwritten)?;
    }
    sink.flush().map_err(Unsent::Unwritten)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::fs::{self, File};
    use std::io::Cursor;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    use super::{
        ARCHIVE_AGE, Asked, GONE_BEFORE_SENT, MANIFEST_LIMIT, ack_wait, prune, read_manifest, remove_archive, remove_if_old, skipped_line, trim,
    };
    use crate::outputs::walk::{Found, Stamp};

    /// The name of an outputs archive of the work folder `k`, its nonce 32 copies of `digit`.
    fn archive(digit: char) -> String {
        format!("k-{}.tar.zst", digit.to_string().repeat(32))
    }

    /// A scratch folder for one test, emptied first.
    fn scratch(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-box-outputs-{name}-{}", std::process::id()));
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("an earlier scratch folder can be removed");
        }
        fs::create_dir_all(&folder).expect("the scratch folder can be made");
        folder
    }

    #[test]
    fn a_manifest_is_read_up_to_its_newline_and_what_follows_is_left_unread() {
        let mut input = Cursor::new(b"{\"files\":{}}\nmore".to_vec());
        assert_eq!(read_manifest(&mut input), Ok(super::Manifest::default()));
        assert_eq!(input.position(), 13, "nothing past the newline is read");
        assert_eq!(read_manifest(Cursor::new(Vec::new())), Ok(super::Manifest::default()), "an empty input");
        assert_eq!(
            read_manifest(Cursor::new(b"\xff\n".to_vec())),
            Err("the outputs manifest is not UTF-8".to_owned())
        );
    }

    #[test]
    fn a_manifest_reaching_the_limit_without_a_newline_is_refused_unread_past_it() {
        let limit = usize::try_from(MANIFEST_LIMIT).expect("the limit fits a usize");
        let mut input = Cursor::new(vec![b'x'; limit + 1]);
        assert_eq!(
            read_manifest(&mut input),
            Err("the outputs manifest reaches 64 MiB without a newline".to_owned())
        );
        assert_eq!(input.position(), MANIFEST_LIMIT, "nothing past the limit is read");
    }

    /// Runs icacls on `path` with `args`, which must succeed.
    #[expect(clippy::disallowed_methods, reason = "a test's own icacls calls take no spawn lock")]
    fn icacls(path: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("icacls").arg(path).args(args).output().expect("icacls starts");
        assert!(output.status.success(), "icacls {} {args:?}: {output:?}", path.display());
    }

    #[test]
    fn a_listing_that_cannot_be_taken_brings_back_no_tmp_file_and_says_so() {
        let root = scratch("unlisted");
        let work = root.join("work");
        for (path, text) in [(".tmp/old.json", "old"), ("bin/a.txt", "a")] {
            let file = work.join(path);
            fs::create_dir_all(file.parent().expect("a file has a folder")).expect("the folder can be made");
            fs::write(file, text).expect("the file can be written");
        }
        let locked = work.join("locked");
        fs::create_dir_all(&locked).expect("the locked folder can be made");
        let folder = root.join("outputs");
        let folder = folder.to_str().expect("the scratch folder is Unicode");
        let globs = ["bin/**".to_owned(), ".tmp/*.json".to_owned(), "locked/**".to_owned()];
        let asked = Asked::new((&globs, &[]), false, "k", "n", folder)
            .expect("the globs are fine")
            .expect("globs ask");

        icacls(&locked, &["/deny", "*S-1-1-0:(RD)", "/q"]);
        let (taken, line) = super::listing(&asked, &work);
        icacls(&locked, &["/remove:d", "*S-1-1-0", "/q"]);

        assert!(taken.is_none(), "no listing when the walk fails");
        let line = line.expect("the failed listing is said");
        assert!(
            line.starts_with("gate: remote could not list the outputs before the command: ")
                && line.ends_with("; outputs under .tmp, and every output of a failed command, are not brought back this run"),
            "{line}"
        );
        let brought = super::bring_back(&asked, &Ok(super::Manifest::default()), taken.as_ref(), &work, (&[], None)).expect("the pack works");
        assert_eq!(
            brought.line,
            format!("gate-remote-outputs: 1 {}", asked.archive),
            "the file outside .tmp comes back, the old one below it does not"
        );
    }

    #[test]
    fn a_failed_run_without_a_listing_brings_nothing_back() {
        let root = scratch("unlisted-failed");
        let work = root.join("work");
        let file = work.join("bin/a.txt");
        fs::create_dir_all(file.parent().expect("a file has a folder")).expect("the folder can be made");
        fs::write(file, "a").expect("the file can be written");
        let folder = root.join("outputs");
        let folder = folder.to_str().expect("the scratch folder is Unicode");
        let asked = Asked::new((&["bin/**".to_owned()], &["bin/**".to_owned()]), false, "k", "n", folder)
            .expect("the globs are fine")
            .expect("globs ask");
        let failed = asked.failed_run(super::Caps::BUILT_IN).expect("a failure glob asks");

        let brought = super::bring_back(&failed, &Ok(super::Manifest::default()), None, &work, (&[], None)).expect("the pack works");

        assert_eq!(brought.line, "gate-remote-outputs: 0", "no listing shows the failed run wrote anything");
    }

    #[test]
    fn no_globs_ask_for_no_outputs() {
        let asked = Asked::new((&[], &[]), true, "k", "n", r"C:\outputs").expect("no globs are fine");
        assert!(asked.is_none());
    }

    /// The outputs of a run of the work folder `k` asking for every file, its output folder `folder`.
    fn asked(folder: &str) -> Asked<'_> {
        Asked::new((&["**".to_owned()], &[]), false, "k", "n", folder)
            .expect("the glob is fine")
            .expect("globs ask")
    }

    /// Makes an empty file `name` in `folder` last written `age` before `now`.
    fn aged(folder: &std::path::Path, name: &str, now: SystemTime, age: Duration) {
        let file = File::create(folder.join(name)).expect("a file can be made");
        file.set_modified(now - age).expect("its last write can be set");
    }

    #[test]
    fn prune_removes_only_outputs_archives_older_than_a_day() {
        let folder = scratch("prune");
        let text = folder.to_str().expect("the scratch folder is Unicode").to_owned();
        let now = SystemTime::now();
        let old = ARCHIVE_AGE + Duration::from_secs(60);
        let removed = [archive('0'), format!("other_key-2{}.tar.zst", "0".repeat(31))];
        let mut kept = vec![
            "k-old.tar.zst".to_owned(),
            "notes.tar.zst".to_owned(),
            ".tar.zst".to_owned(),
            "old.txt".to_owned(),
            format!("k-{}.tar.zst", "0".repeat(31)),
            format!("k-{}.tar.zst", "A".repeat(32)),
            format!("k-{}.TAR.ZST", "f".repeat(32)),
        ];
        for name in removed.iter().chain(&kept) {
            aged(&folder, name, now, old);
        }
        aged(&folder, &archive('1'), now, Duration::from_hours(23));
        kept.push(archive('1'));
        kept.sort();
        let asked = asked(&text);

        assert!(prune(&asked, now).is_empty(), "nothing failed");

        let mut left: Vec<String> = fs::read_dir(&folder)
            .expect("the folder can be listed")
            .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, kept, "only old files named as outputs archives are removed");
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
        assert!(prune(&asked, now).is_empty(), "a missing folder holds nothing to remove");
    }

    #[test]
    fn removing_an_archive_already_gone_says_nothing() {
        let folder = scratch("prune-gone");
        let now = SystemTime::now();
        aged(&folder, &archive('0'), now, ARCHIVE_AGE + Duration::from_secs(60));
        let entry = fs::read_dir(&folder)
            .expect("the folder can be listed")
            .next()
            .expect("the archive is listed")
            .expect("its entry can be read");
        fs::remove_file(entry.path()).expect("the archive can be removed first");

        assert_eq!(
            remove_if_old(&entry, now).map_err(|error| error.to_string()),
            Ok(()),
            "an archive another run removed counts as removed"
        );
    }

    #[test]
    fn an_output_folder_that_cannot_be_listed_is_named_with_its_control_characters_escaped() {
        // In a folder that exists, so the name itself is refused, not found missing.
        let parent = crate::test_support::temp_dir();
        let parent = parent.to_str().expect("the temp folder is Unicode").trim_end_matches('\\');
        let lines = prune(&asked(&format!("{parent}\\a\u{1}b")), SystemTime::now());

        assert_eq!(lines.len(), 1, "{lines:?}");
        let listing = format!(r"gate: remote could not list the old outputs archives in {parent}\a\u{{1}}b: ");
        assert!(lines[0].starts_with(&listing), "{listing:?} in {lines:?}");
        assert!(!lines[0].contains('\u{1}'), "{lines:?}");
    }

    /// Makes a file `name` in `folder` holding `bytes` zero bytes, last written `age` before `now`.
    fn sized(folder: &std::path::Path, name: &str, bytes: usize, now: SystemTime, age: Duration) {
        let path = folder.join(name);
        fs::write(&path, vec![0_u8; bytes]).expect("a file of many bytes can be written");
        let file = fs::OpenOptions::new().write(true).open(&path).expect("the file can be opened");
        file.set_modified(now - age).expect("its last write can be set");
    }

    #[test]
    fn the_trim_removes_the_oldest_archives_until_the_folder_fits() {
        let folder = scratch("trim-fits");
        let now = SystemTime::now();
        sized(&folder, &archive('9'), 100, now, Duration::ZERO);
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(3));
        sized(&folder, &archive('2'), 100, now, Duration::from_secs(2));
        sized(&folder, &archive('3'), 100, now, Duration::from_secs(1));

        let trimmed = trim(&folder, &archive('9'), 250);

        assert!(trimmed.lines.is_empty(), "{:?}", trimmed.lines);
        assert!(trimmed.reason.is_none(), "the run's own archive fits the budget");
        assert!(!folder.join(archive('1')).exists(), "the oldest archive is removed");
        assert!(!folder.join(archive('2')).exists(), "so is the next oldest");
        assert!(
            folder.join(archive('3')).exists(),
            "the folder fits once they are gone, so the newest stays"
        );
        assert!(folder.join(archive('9')).exists(), "the run's own archive stays");
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    #[test]
    fn the_trim_never_removes_the_runs_own_archive() {
        let folder = scratch("trim-own");
        let now = SystemTime::now();
        sized(&folder, &archive('9'), 100, now, Duration::from_secs(5));
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(9));
        sized(&folder, &archive('2'), 100, now, Duration::from_secs(8));

        let trimmed = trim(&folder, &archive('9'), 100);

        assert!(trimmed.lines.is_empty(), "{:?}", trimmed.lines);
        assert!(trimmed.reason.is_none(), "the run's own archive is within the budget");
        assert!(folder.join(archive('9')).exists(), "the run's own archive stays");
        assert!(!folder.join(archive('1')).exists(), "an older archive is removed instead");
        assert!(!folder.join(archive('2')).exists(), "and the next older one, until none is left");
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    #[test]
    fn the_trim_never_removes_an_archive_newer_than_its_own() {
        let folder = scratch("trim-newer");
        let now = SystemTime::now();
        sized(&folder, &archive('9'), 100, now, Duration::from_secs(5));
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(5));
        sized(&folder, &archive('2'), 100, now, Duration::from_secs(1));
        sized(&folder, &archive('3'), 100, now, Duration::from_secs(9));

        let trimmed = trim(&folder, &archive('9'), 100);

        assert!(trimmed.lines.is_empty(), "{:?}", trimmed.lines);
        assert!(trimmed.reason.is_none());
        assert!(!folder.join(archive('3')).exists(), "an archive older than the run's own is removed");
        assert!(
            folder.join(archive('1')).exists(),
            "an archive last written with the run's own is left alone"
        );
        assert!(folder.join(archive('2')).exists(), "an archive newer than the run's own is left alone");
        assert!(folder.join(archive('9')).exists(), "the run's own archive stays");
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    #[test]
    fn files_that_are_not_archives_are_neither_counted_nor_removed() {
        let folder = scratch("trim-not-archives");
        let now = SystemTime::now();
        sized(&folder, &archive('9'), 100, now, Duration::ZERO);
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(2));
        sized(&folder, "old.txt", 10_000, now, Duration::from_secs(2));
        sized(&folder, "k-old.tar.zst", 10_000, now, Duration::from_secs(2));

        let trimmed = trim(&folder, &archive('9'), 250);

        assert!(trimmed.lines.is_empty(), "{:?}", trimmed.lines);
        assert!(trimmed.reason.is_none());
        assert!(
            folder.join(archive('1')).exists(),
            "no archive is removed to make room for a file that is not counted"
        );
        assert!(folder.join("old.txt").exists(), "a file that is not an archive is left alone");
        assert!(
            folder.join("k-old.tar.zst").exists(),
            "a .tar.zst file not named as an outputs archive is left alone"
        );
        assert!(folder.join(archive('9')).exists());
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    #[test]
    fn an_own_archive_larger_than_the_budget_is_reported() {
        let folder = scratch("trim-own-large");
        let now = SystemTime::now();
        sized(&folder, &archive('9'), 1_000, now, Duration::from_secs(1));
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(9));

        let trimmed = trim(&folder, &archive('9'), 500);

        assert_eq!(
            trimmed.reason.as_deref(),
            Some("the archive is 0.0 GiB, more than the box keeps (50 GiB)"),
            "the run's own archive alone is over the budget"
        );
        assert!(trimmed.lines.is_empty(), "{:?}", trimmed.lines);
        assert!(!folder.join(archive('9')).exists(), "the run's own archive is removed");
        assert!(folder.join(archive('1')).exists(), "every other archive is left alone");
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    #[test]
    fn an_own_archive_gone_before_the_trim_is_not_brought_back() {
        let folder = scratch("trim-own-gone");
        let now = SystemTime::now();
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(9));

        let trimmed = trim(&folder, &archive('9'), 100);

        assert_eq!(
            trimmed.reason.as_deref(),
            Some(GONE_BEFORE_SENT),
            "an own archive gone before the trim is not brought back"
        );
        assert!(trimmed.lines.is_empty(), "{:?}", trimmed.lines);
        assert!(
            folder.join(archive('1')).exists(),
            "nothing is removed while the run's own archive cannot be found"
        );
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    #[test]
    fn a_failed_removal_moves_on_to_the_next_oldest() {
        let folder = scratch("trim-failed-removal");
        let now = SystemTime::now();
        sized(&folder, &archive('9'), 100, now, Duration::ZERO);
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(9));
        sized(&folder, &archive('2'), 100, now, Duration::from_secs(8));
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(folder.join(archive('1')))
            .expect("the oldest archive can be held open sharing nothing");

        let trimmed = trim(&folder, &archive('9'), 100);

        let refused = format!(
            "gate: remote could not remove the old outputs archive {}: ",
            folder.join(archive('1')).display()
        );
        assert_eq!(trimmed.lines.len(), 1, "{:?}", trimmed.lines);
        assert!(trimmed.lines[0].starts_with(&refused), "{refused:?} in {:?}", trimmed.lines);
        assert!(folder.join(archive('1')).exists(), "an archive that cannot be removed stays");
        assert!(!folder.join(archive('2')).exists(), "the trim goes on to the next oldest");
        drop(held);
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    #[test]
    fn an_archive_gone_before_its_removal_counts_as_removed() {
        let folder = scratch("trim-gone");
        let now = SystemTime::now();
        sized(&folder, &archive('1'), 100, now, Duration::from_secs(1));
        let path = folder.join(archive('1'));
        fs::remove_file(&path).expect("the archive can be removed first, as another run's trim may");

        assert_eq!(
            remove_archive(&path).map_err(|error| error.to_string()),
            Ok(()),
            "an archive another run removed counts as removed"
        );
        fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
    }

    /// A refused file at the relative `path`.
    fn refused(path: &str) -> Found {
        Found {
            path: path.to_owned(),
            full: PathBuf::from(path),
            stamp: Stamp { size: 1, modified: 1 },
        }
    }

    #[test]
    fn the_skipped_line_names_the_first_path_whole_when_it_is_short() {
        let (first, second) = (refused("bin/m~10.txt"), refused("bin/report."));
        assert_eq!(skipped_line(&[]), None);
        assert_eq!(
            skipped_line(&[&first]).as_deref(),
            Some("gate: remote outputs: skipped 1 file(s) with names this PC cannot take: bin/m~10.txt")
        );
        assert_eq!(
            skipped_line(&[&first, &second]).as_deref(),
            Some("gate: remote outputs: skipped 2 file(s) with names this PC cannot take: bin/m~10.txt, \u{2026}")
        );
    }

    #[test]
    fn the_ack_wait_grows_with_what_the_send_buffer_can_still_hold() {
        const MIB: u64 = 1024 * 1024;
        const BUFFER: i32 = 16 * 1024 * 1024;
        let idle = Duration::from_secs(10);
        let cases = [
            (0, BUFFER, idle),
            (MIB - 1, BUFFER, idle),
            (MIB, BUFFER, idle + Duration::from_secs(8)),
            (16 * MIB, BUFFER, idle + Duration::from_secs(128)),
            (1 << 30, BUFFER, idle + Duration::from_secs(128)),
            (1 << 30, 4096, idle),
            (1 << 30, -1, idle),
        ];

        for (sent, send_buffer, expected) in cases {
            assert_eq!(
                ack_wait(idle, sent, send_buffer),
                expected,
                "{sent} bytes with a {send_buffer}-byte buffer"
            );
        }
    }

    #[test]
    fn the_skipped_line_cuts_a_long_first_path_at_a_char_boundary_below_one_kib() {
        let long = refused(&format!("a{}", "\u{e9}".repeat(600)));
        let line = skipped_line(&[&long, &long]).expect("two files were skipped");
        assert_eq!(
            line,
            format!(
                "gate: remote outputs: skipped 2 file(s) with names this PC cannot take: a{}\u{2026}, \u{2026}",
                "\u{e9}".repeat(511)
            )
        );
    }
}
