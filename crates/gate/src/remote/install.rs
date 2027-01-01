//! A routed run's fetched outputs archive put into the worktree: unpacked into a stage folder beside it, which checks
//! every member's path and hash and makes each copy the archive lists from its member, or from a PC file holding its
//! bytes, checked by hashing them as they are copied; each member then checked against the run's output globs, against
//! the PC's manifest (a file it held must still have its size and last write, one it lacked must still be missing, else
//! the PC's file must already hold the member's bytes, which leaves it in place, or be one another install put there,
//! which gives way to a later snapshot's and is kept over an earlier one's ([`merge`]); a file that records a root is left in
//! place whenever a PC writer changed or made it, and one a PC writer deleted counts as unchanged; every member failing
//! this is named; and one that records a root and reads as the install would rewrite the member is in place whatever the
//! times say), and one that counts as tracked (its git index, a submodule or a nested repository holds it) unless a
//! `--bring-tracked` glob matches it, or whose PC file is in use or read-only, or that records one of the run's box
//! trees but is not text the install can rewrite, skipped and said; each of the run's trees on the box rewritten to its
//! root on this PC in the files that record it (the work folder to the worktree for one repo; for a pair, the main's
//! tree to the worktree and each sibling's to the sibling's root); and each file, its last write set in the stage: one
//! the run wrote to the time the attempt began its snapshot, clamped to this PC's clock, so a source changed here after
//! the snapshot is newer than every output the run built from it, and one the archive's list marks as not written by
//! the run to the box's own last write, clamped to that same time, so an output an earlier build left on the box never
//! looks newer than the sources it was built from; then checked against the manifest once more, moved into place, unless
//! its PC file is now in place by the same rule, which is left as it is, or something holds it open against the move,
//! which is skipped as in use and said. A file the run did not write whose PC file is newer than the box's is left out
//! before any of that, the PC's file kept, and one line says so: a file an install put here is as old as the box it came
//! from wrote it, which the worktree's installed record holds for each file the moves put in place, and any other as old
//! as its own last write, unless the record lacks it and is no older than it, when nothing says who wrote it and the
//! box's is installed. A complete install also keeps the hash of each file it put in place, at the stamp read from its
//! staged file before the moves, in the worktree's hash cache, so the next run takes it instead of reading the file
//! again. The success line says what came back; every end removes the archive and the stage this run made, and the
//! pending marker is cleared by a success whose skips every later run would repeat, and by a refusal a refetch of the
//! same archive would be refused the same way.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use gate_inputs::archive::{Item, Limits};
use gate_router::{escaped, is_layout_char};
use gate_state::v1;
use gate_win32::Interrupt;
use gate_wire::ordinal_upper;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

use self::ahead::{Ahead, Stamped, remembered, save_ahead, stamp_ahead};
use self::merge::{Merge, Merged, lost, own_of};
use self::settle::{Opened, Outcome, open, settle};
use super::RemoteCall;
use super::client::{Attempt, End};
use super::git::{Git, GitError};
use super::outputs::rewalk::Own;
use super::outputs::{self, Archive, Bringing, Cause, Narrowed, Polled};
use super::syncback::is_routing_file;
use crate::outputs::archive::{Entry, PcFiles, UnpackError, below, check_folder, unpack};
use crate::outputs::cache::{HashCache, file_time_now};
use crate::outputs::glob::Globs;
use crate::outputs::hash::file_sha256;
use crate::outputs::installed::InstalledRecord;
use crate::outputs::manifest::{MANIFEST_LIMIT, Manifest, Wrote};
use crate::outputs::walk::{Stamp, in_context, stamp_of};
use crate::route::is_run_log;

mod ahead;
mod merge;
pub(super) mod rewrite;
mod settle;

/// The name of the ASP.NET test host's file of content roots, which records the box's work folder.
const TEST_HOST_MANIFEST: &str = "MvcTestingAppManifest.json";
/// The start of the name of the coverage collector's file of source roots, which records the box's work folder.
const COVERAGE_ROOTS: &str = ".msCoverageSourceRootsMapping_";
/// The bytes a UTF-8 text file may start with to say it is UTF-8.
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
/// The bytes a UTF-16 text file starts with to say its body is 16-bit units in little-endian byte order.
const UTF16_LE_BOM: &[u8] = b"\xFF\xFE";
/// The bytes a UTF-16 text file starts with to say its body is 16-bit units in big-endian byte order.
const UTF16_BE_BOM: &[u8] = b"\xFE\xFF";
/// The bytes a UTF-32 text file starts with to say its body is 32-bit units in little-endian byte order, which would
/// otherwise read as UTF-16 little-endian with a leading NUL unit: a file the install rewrites is never one.
const UTF32_LE_BOM: &[u8] = b"\xFF\xFE\x00\x00";
/// The Windows file time ticks of 100 ns in a second.
const TICKS_PER_SECOND: u64 = 10_000_000;
/// The largest file the install rewrites, 16 MiB: a larger one is skipped before it is read.
const REWRITE_LIMIT: u64 = 16 * 1024 * 1024;
/// The most files, members and copies together, and the most folders a run's outputs archive may bring back: well past
/// what a pair of .NET solutions builds from cold, which passes the inputs' [`gate_inputs::archive::MEMBER_LIMIT`].
const OUTPUT_FILES: usize = 200_000;
/// The bytes in a megabyte, as the success line counts them.
pub(super) const MB: f64 = 1024.0 * 1024.0;
/// The seam's name for the install, to `--test-remote-interrupt-at`: the interrupt is raised before the second file's
/// move, never for an install of a single file.
const INSTALL: &str = "install";
/// How long an install waits for the worktree's lock another run holds: a hang guard, since the longest hold, a run
/// making its snapshot and hashing its inputs or installing outputs, ends in minutes.
const INSTALL_LOCK_WAIT: Duration = Duration::from_mins(30);
/// The most members whose PC files changed during the run a refusal names, one line each; the rest are counted.
const CHANGED_NAMED: usize = 10;
/// The line ending a passing run's outputs install refused only because the PC changed its own copies: the install is
/// all or nothing, so none of the outputs came back, and the run's own status stands.
const PC_CHANGES_KEPT: &str =
    "gate: the command passed; none of its outputs were brought back, since the PC changed the files named above during the run";

/// What the install of a fetched archive needs: the archive, the stage folder beside it, the pending marker (`None` for
/// a withheld run whose send of the PC's build landed, which records none), the PC's manifest and the run's output
/// globs, the box path of each of the run's trees with the PC root it stands for, and when the fetch started.
pub(super) struct Fetched<'f> {
    pub(super) archive: &'f Archive,
    pub(super) stage: PathBuf,
    pub(super) marker: Option<&'f Path>,
    pub(super) manifest: &'f Manifest,
    pub(super) globs: &'f [String],
    /// The files the pull's start line said the archive brings, which the install's start line says again; `None` for a
    /// fetch after the PC's own cut of the run call, whose box said nothing of what it packed.
    pub(super) count: Option<u64>,
    /// The main repo's tree on the box, which stands for the worktree: the work folder for a run of one repo,
    /// `{work}\{leaf}` for a pair.
    pub(super) main_tree: String,
    /// Each sibling's tree on the box and the sibling's root it stands for, in the pair's order; none for one repo.
    pub(super) sibling_trees: Vec<(String, &'f str)>,
    pub(super) started: Instant,
    /// The moment the attempt began making its snapshot, by this PC's clock, less the `--test-remote-snapshot-age-ms` age
    /// when a test gives one: the last write each file the run wrote takes as the install moves it into place, clamped
    /// to this PC's clock as the moves begin, and the latest a file the run did not write keeps of the box's own.
    pub(super) snapshot: SystemTime,
    /// How long the fetch alone took, from its start to the archive's last byte.
    pub(super) pulled: Duration,
    /// For a failed or killed run, its narrowed set, the output globs that name a `TestResults` folder joined with its
    /// failure output globs, what the set holds and how the run ended: the install is held to them in place of
    /// `globs`, clears the pending marker only for a run with failure output globs alone ([`settle`]), and its lines name
    /// what the set holds and the run's end.
    pub(super) reports: Option<(&'f Globs, Narrowed, Cause)>,
    /// Whether the box said it skipped outputs for names this PC cannot take.
    pub(super) names_skipped: bool,
}

impl Fetched<'_> {
    /// What the archive brings: a failed or killed run's narrowed set when it carries one, else outputs.
    fn bringing(&self) -> Bringing {
        self.reports
            .map_or(Bringing::Outputs, |(_, narrowed, cause)| Bringing::Reports(narrowed, cause))
    }

    /// Whether the run of `call` brought everything back, its install `complete` or not ([`outputs::brought_everything`]):
    /// never a run that brings a narrowed set, which did not pass.
    fn brought_back(&self, call: &RemoteCall<'_>, complete: bool) -> bool {
        self.bringing() == Bringing::Outputs && outputs::brought_everything(call, complete, self.names_skipped)
    }
}

/// What an install put into the worktree: the files it moved, their bytes, and the archive's bytes; the paths of the
/// files it skipped, each with why; and the files it moved into place, for the hash cache it keeps ([`cached`]).
struct Installed {
    count: usize,
    bytes: u64,
    compressed: u64,
    skipped: Vec<(String, Skip)>,
    /// Each file the install moved into place, with its stamp as read before the moves; never a member left in
    /// place ([`Placed::InPlace`]).
    moved: Vec<Moved>,
}

/// A file the install moved into place: the archive's entry for it, whose SHA-256 [`unpack`] verified against the
/// staged bytes, the stamp the installed file has, read from the staged file before the move, none when that read failed,
/// and the box's own last write of it, as a Windows file time.
#[derive(Debug, PartialEq, Eq)]
struct Moved {
    entry: Entry,
    stamp: Option<Stamp>,
    builder: u64,
}

impl Installed {
    /// Whether the install left the PC every output the box packed: false only for a skip that keeps the pending marker,
    /// so a file the install cannot rewrite leaves an install whole, since a later run would skip it the same way and
    /// the skip line says so each time. Every other end is incomplete.
    fn complete(&self) -> bool {
        self.skipped.iter().all(|(_, skip)| !skip.keeps_marker())
    }
}

/// Why the install skipped a member, which then counts as not brought back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skip {
    /// The worktree's git index holds its path, and no `--bring-tracked` glob matches it.
    Tracked,
    /// The PC's file is in use or read-only ([`writable`]).
    InUse,
    /// It records the box's work folder but is not text the install can rewrite ([`Unrewritable`]).
    Unrewritable(Unrewritable),
    /// It is this run's own log, or the log's `.err` file, which the run is writing ([`never_written`]).
    OwnLog,
    /// It is the repo's routing declaration, which says what the next run sends and no builder changes ([`never_written`]).
    RoutingDeclaration,
    /// The run did not write it and the PC's file is newer than the box's ([`newer_here`]).
    NewerHere,
    /// Another install put the PC's file there since the run's manifest, from a later snapshot ([`merge`]).
    LaterRun,
}

impl Skip {
    /// The end of the line that says a member was skipped for this reason.
    fn said(self) -> String {
        match self {
            Skip::Tracked => "is tracked by git".to_owned(),
            Skip::InUse => "is in use or read-only".to_owned(),
            Skip::Unrewritable(Unrewritable::NotText) => "cannot be rewritten (it is not UTF-8 or UTF-16 with a byte order mark)".to_owned(),
            Skip::Unrewritable(Unrewritable::TooLarge(bytes)) => format!("cannot be rewritten ({bytes} bytes, over 16 MiB)"),
            Skip::OwnLog => "is this run's own log".to_owned(),
            Skip::RoutingDeclaration => "is the repo's routing declaration".to_owned(),
            Skip::NewerHere => "is newer here than the builder's copy".to_owned(),
            Skip::LaterRun => "was brought back by a later run".to_owned(),
        }
    }

    /// Whether this skip keeps the pending marker and makes the install incomplete, so a later run asks for every output
    /// again: a file git tracks, or one in use or read-only, differs from the PC's next run, and a PC file kept as newer
    /// than the box's is not what the builder holds and may be built from an edit undone since, so no record may count it
    /// as brought back, nor one a later run brought back, which this run's builder does not hold either. A file the install
    /// cannot rewrite, this run's own log or the repo's routing declaration is skipped
    /// the same way on every run, so it needs no full send and does not stop an install counting whole.
    fn keeps_marker(self) -> bool {
        match self {
            Skip::Tracked | Skip::InUse | Skip::NewerHere | Skip::LaterRun => true,
            Skip::Unrewritable(_) | Skip::OwnLog | Skip::RoutingDeclaration => false,
        }
    }
}

/// Why a file that records the box's work folder is one the install cannot rewrite, and so is skipped rather than
/// installed with the box's paths in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unrewritable {
    /// It is not UTF-8, nor UTF-16 whose byte order mark names the order of its body.
    NotText,
    /// It is over [`REWRITE_LIMIT`] bytes, which the rewrite refuses before it is read.
    TooLarge(u64),
}

/// Why an install did not complete.
#[derive(Debug, PartialEq, Eq)]
enum Unmet {
    /// The console interrupt, once `done` of `total` files were moved; none when it came before the move.
    Interrupted { done: usize, total: usize },
    /// Why the outputs were not brought back.
    Refused(Refused),
    /// Why the worktree's lock could not be had, before anything of the PC's was read, why the install could not be opened
    /// in the record of the worktree's outputs ([`open`]), or which content a copy lists no PC file holds since something
    /// else changed those outputs ([`staged_items`]): each before any file was moved.
    Unlocked(String),
}

/// Why an install refused to bring the outputs back, each reason said on a line of its own, and whether a refetch of the
/// same outputs would be refused the same way.
#[derive(Debug, PartialEq, Eq)]
struct Refused {
    reasons: Vec<String>,
    kind: Kind,
}

/// Whether a refusal would happen again for the same archive. The archive's own members and the run's globs decide the
/// first kind, which leaves the pending marker cleared where the worktree's whole set is the run's own and the route
/// withheld neither its outputs nor its bins ([`settle`]): a later run of the worktree would refetch everything only to
/// refuse again, so it is left to send its normal manifest. Any other refusal keeps the marker, since the next fetch may
/// succeed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// The archive's own entries and the globs decide it.
    Deterministic,
    /// Anything else: a refetch may clear it.
    Transient,
    /// Only members whose PC file changed during the run: the PC's copies are kept, so a passing run's outputs install
    /// ends 0 on it, and, like [`Kind::Transient`], it keeps the pending marker, since a refetch may clear it.
    PcChanged,
}

impl Refused {
    /// The refusal a refetch of the same outputs would be refused the same way.
    fn deterministic(reason: impl Into<String>) -> Refused {
        Refused {
            reasons: vec![reason.into()],
            kind: Kind::Deterministic,
        }
    }

    /// The refusal of anything a refetch may clear.
    fn transient(reason: impl Into<String>) -> Refused {
        Refused {
            reasons: vec![reason.into()],
            kind: Kind::Transient,
        }
    }

    /// The refusal of the members whose PC files changed during the run or could not be checked, `found` holding why for
    /// each, in archive order: the first [`CHANGED_NAMED`] of them, then one counting the rest when there are more. The
    /// PC's own worktree decides it, so a refetch may clear either kind: [`Kind::PcChanged`] when every reason is a PC
    /// file that changed during the run, [`Kind::Transient`] when one is instead not a file or cannot be read.
    fn changed(mut found: Vec<String>, kind: Kind) -> Refused {
        let more = found.len().saturating_sub(CHANGED_NAMED);
        found.truncate(CHANGED_NAMED);
        if more > 0 {
            found.push(format!("{more} more files changed during the run"));
        }
        Refused { reasons: found, kind }
    }
}

/// The refusal of anything but the archive's own members and the run's globs ([`Refused::transient`]), in the [`Unmet`]
/// it ends an install with.
fn transient(reason: String) -> Unmet {
    Unmet::Refused(Refused::transient(reason))
}

/// The refusal of an archive `detail` says the install could not read: one whose own members `members` reports the
/// archive's reader refusing for what they are is refused for good, and any other fault may be cleared by a refetch.
fn unpack_refused(detail: String, members: bool) -> Unmet {
    if members {
        Unmet::Refused(Refused::deterministic(detail))
    } else {
        transient(detail)
    }
}

/// Why the move of the files stopped.
#[derive(Debug, PartialEq, Eq)]
enum Unmoved {
    /// The console interrupt, once `done` files were moved.
    Interrupted { done: usize },
    /// Why a file failed, and how many were moved before it.
    Failed(String),
    /// The PC's file of a member changed during the run before any file was moved, which [`install`] refuses of the kind
    /// a passing run's outputs install ends 0 on ([`Kind::PcChanged`]), naming the member.
    PcChanged(String),
}

/// A PC root as the install pairs it with its box tree: read against the working directory, with `\` separators. The
/// worktree root and each sibling's are spelled through this, for the install and for the path-map word alike.
pub(super) fn pc_spelling(root: &str) -> io::Result<PathBuf> {
    std::path::absolute(root)
}

/// The end of a passing run whose outputs archive `fetched` holds was fetched whole: installed, it says the success
/// line and ends 0, clearing the pending marker ([`settle`]) unless it skipped a file that keeps it
/// ([`Skip::keeps_marker`]): one git tracks, one in use or read-only, or one the PC holds newer, which it says ([`said`]).
/// A refusal says why the outputs were not brought back and ends the run 1, clearing the marker when a refetch of the
/// same archive would be refused the same way ([`Kind`]), the worktree's whole set is the run's own and the route
/// withheld neither its outputs nor its bins, but one refused only because the PC changed its own copies leaves a passing
/// run's outputs install 0, keeping those copies ([`Kind::PcChanged`]); a Ctrl+C ends it as an interrupt, saying how
/// many files were installed when any were ([`ending`]). Every end removes the archive and the stage folder this run
/// made, never one that was there before, saying a removal that fails; the files it was to move are dropped from the hash cache before the first move
/// ([`forgotten`]), whatever its end, and only a success that skipped nothing keeps the hashes of the files it put in
/// place ([`cached`]), which no other end does.
/// With the end, whether the install was complete ([`Installed::complete`]): a success whose skips are all ones a
/// refetch of the same outputs would clear, and so the one whose files the hash cache may keep, and which claims
/// that the run brought the worktree's outputs back whole ([`settle`]) before clearing the marker.
///
/// A failed run's test reports ([`Bringing::Reports`]) are installed the same way, each line naming them, but only the
/// complete install of a run with failure output globs alone clears the pending marker ([`settle`]). Its time is the run's
/// install phase, however it ends.
///
/// The install holds the worktree's lock ([`Attempt::main_held`]) from before its first check of a PC file until its
/// records are written, the nothing-back record of a run that failed or did not bring everything back among them
/// ([`settle`]), so no other run's install, snapshot, send or sync-back of the worktree runs beside it; the unpack into
/// the stage folder comes before. An install that cannot have the lock, as when another run held it for
/// [`INSTALL_LOCK_WAIT`], brings nothing back, says why, and leaves the command's status and the pending marker, and so
/// does one that cannot be opened in the record of the worktree's outputs before its first move ([`open`]), and one whose
/// archive lists a copy of a PC file another install replaced since the manifest.
pub(super) fn installed(attempt: &mut Attempt<'_, '_>, fetched: &Fetched<'_>) -> (End, bool) {
    let started = Instant::now();
    let ended = installing(attempt, fetched, INSTALL_LOCK_WAIT);
    attempt.split.install = Some(started.elapsed());
    ended
}

/// The install [`installed`] times: what writes the fetched files into the worktree and says how it ended, the worktree's
/// lock waited for up to `limit`.
fn installing(attempt: &mut Attempt<'_, '_>, fetched: &Fetched<'_>, limit: Duration) -> (End, bool) {
    let staged = Cell::new(false);
    let bringing = fetched.bringing();
    attempt.say(match fetched.count {
        Some(count) => install_start_line(bringing, count),
        None => uncounted_start_line(bringing),
    });
    let mut locks = Vec::new();
    let mut opened = None;
    let mut own = HashMap::new();
    let ended = staged_items(attempt, fetched, &staged, limit).and_then(|unpacked| {
        locks = attempt.main_held(limit).map_err(unlocked)?;
        install(attempt, fetched, unpacked, &mut opened, &mut own)
    });
    let (end, lines, outcome) = match ended {
        Ok((done, started)) => {
            cached(&hashes_path(attempt), &done, started);
            let lines = said(bringing, &done, fetched.started.elapsed().as_secs_f64(), fetched.pulled.as_secs_f64());
            (End::Status(0), lines, Outcome::of(&done, own))
        }
        Err(unmet) => {
            let outcome = Outcome::unmet(&unmet);
            let (end, lines) = ending(bringing, unmet);
            (end, lines, outcome)
        }
    };
    settle(attempt, fetched, &outcome, opened.as_ref(), locks);
    for line in lines {
        attempt.say(line);
    }
    if staged.get()
        && let Err(error) = fs::remove_dir_all(&fetched.stage)
        && error.kind() != io::ErrorKind::NotFound
    {
        attempt.say(format!("gate: cannot remove the outputs stage {}: {error}", fetched.stage.display()));
    }
    outputs::removed(attempt, fetched.archive, outputs::FETCHED);
    (end, outcome.complete)
}

/// The end of an install whose take of the worktree's lock ended as `end`: the interrupt, before any move, or why it could
/// not be had.
fn unlocked(end: End) -> Unmet {
    match end {
        End::Failed(why) => Unmet::Unlocked(why),
        // The take ends no other way than on the interrupt.
        _ => Unmet::Interrupted { done: 0, total: 0 },
    }
}

/// The end of an install of what `bringing` names that did not complete as `unmet` says, and the lines it says: one for
/// each reason of a refusal, and for a Ctrl+C one count of the files installed before it, `0 of {total}` when it moved
/// none, so the install's start line always has an end. A refusal whose every reason is a PC file changed during the run
/// ([`Kind::PcChanged`]) ends a passing run's outputs 0, its reasons followed by [`PC_CHANGES_KEPT`]; every other one
/// ends the run 1. An install stopped before its first move for another run ([`Unmet::Unlocked`]) says why and ends 0, the
/// command's status standing.
fn ending(bringing: Bringing, unmet: Unmet) -> (End, Vec<String>) {
    match unmet {
        Unmet::Interrupted { done, total } => {
            let reason = format!("{done} of {total} files were installed before the interrupt");
            (End::Interrupted, vec![outputs::not_brought_back(bringing, &reason)])
        }
        Unmet::Unlocked(reason) => (End::Status(0), vec![outputs::not_brought_back(bringing, &reason)]),
        Unmet::Refused(refused) => {
            let mut lines: Vec<String> = refused.reasons.iter().map(|reason| outputs::not_brought_back(bringing, reason)).collect();
            if refused.kind == Kind::PcChanged && bringing == Bringing::Outputs {
                lines.push(PC_CHANGES_KEPT.to_owned());
                (End::Status(0), lines)
            } else {
                (End::Status(1), lines)
            }
        }
    }
}

/// An archive unpacked into the stage folder: its items, its own bytes, and the worktree's root as the install spells it
/// ([`pc_spelling`]).
struct Staged {
    items: Vec<Item>,
    compressed: u64,
    root: PathBuf,
}

/// Unpacks the archive `fetched` holds into the stage folder, marking `staged` once the unpack ended having made the folder
/// ([`stage_made`]); else why not. The one part of the install made without the worktree's lock: a PC file it copies from
/// is checked against its hash as it is copied. A copy whose content no PC file holds any more ends the install as
/// [`lost`] says, the worktree's lock waited for up to `limit`.
fn staged_items(attempt: &mut Attempt<'_, '_>, fetched: &Fetched<'_>, staged: &Cell<bool>, limit: Duration) -> Result<Staged, Unmet> {
    let path = fetched.archive.path();
    let name = path
        .file_name()
        .map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());
    let why = |error: &UnpackError| format!("the outputs archive {name} cannot be opened: {error}");
    let unopened = |error: &UnpackError| unpack_refused(why(error), error.members());
    let file = File::open(path).map_err(|error| unopened(&error.into()))?;
    let compressed = file.metadata().map_err(|error| unopened(&error.into()))?.len();
    let root = pc_spelling(attempt.call.root).map_err(|error| transient(in_context(Path::new(attempt.call.root), &error).to_string()))?;
    let stopped = Cell::new(false);
    let pc = PcFiles {
        root: &root,
        manifest: fetched.manifest,
        go_on: &|| attempt.go_on().is_ok(),
    };
    let unpacking = unpacked(file, &fetched.stage, attempt.outputs_budget, &pc, &stopped);
    staged.set(stage_made(&unpacking));
    let items = match unpacking {
        Ok(items) => items,
        Err(_) if stopped.get() => return Err(Unmet::Interrupted { done: 0, total: 0 }),
        Err(error) if error.lost() => return Err(lost(attempt, limit, why(&error))),
        Err(error) => return Err(unopened(&error)),
    };
    Ok(Staged { items, compressed, root })
}

/// Installs the `unpacked` archive `fetched` holds into the attempt's worktree, whose lock the caller holds, as
/// [`installed`] says; it drops from the hash cache the entry of every file it
/// is about to move ([`forgotten`]), sets each staged file's final last write ([`stamp_ahead`]) and saves them as moving
/// in the worktree's installed record ([`save_ahead`]), between the two leaving in `opened` what it wrote to the record of
/// the worktree's outputs ([`open`]), whatever its own end, then moves them, and writes each it moved, whether or not the
/// moves ended whole, to that record ([`remembered`]), which it read before, its moving files taken
/// ([`InstalledRecord::resolve`]), to tell which PC files another install put there since the manifest ([`Merge`]) and which
/// are newer ([`newer_here`]); and it returns what it installed and the file time its moves began, which the hash cache keeps
/// their hashes against ([`cached`]). `own` is then what each member it moved or found in place must still be when the
/// outputs are walked again ([`own_of`]).
fn install(
    attempt: &Attempt<'_, '_>,
    fetched: &Fetched<'_>,
    unpacked: Staged,
    opened: &mut Option<Opened>,
    own: &mut HashMap<String, Own>,
) -> Result<(Installed, u64), Unmet> {
    let Staged { items, compressed, root } = unpacked;
    let all;
    let globs = if let Some((reports, _, _)) = fetched.reports {
        reports
    } else {
        all = Globs::new(fetched.globs).map_err(transient)?;
        &all
    };
    let log = super::inputs::relative(Path::new(attempt.call.root), attempt.call.log);
    let (items, mut skipped) = never_written(items, log.as_deref());
    let record_path = v1::outputs_installed_path(attempt.call.state_dir, attempt.call.base_key());
    let mut record = InstalledRecord::load(&record_path);
    if let Some(record) = &mut record {
        record.resolve(&root);
    }
    let merge = Merge::new(&fetched.stage, record.as_ref(), fetched.snapshot);
    let checks = checked(&root, &items, globs, fetched.manifest, |item, now| merge.of(item, now)).map_err(Unmet::Refused)?;
    skipped.extend(checks.kept.iter().cloned());
    let in_place = checks.in_place.iter().map(|(entry, _)| entry.path.as_str());
    let stays: HashSet<&str> = in_place.chain(checks.kept.iter().map(|(path, _)| path.as_str())).collect();
    let items: Vec<Item> = items.into_iter().filter(|item| !stays.contains(item.entry.path.as_str())).collect();
    let trees = trees_of(fetched, &root)?;
    let recording = items.iter().map(|item| item.entry.clone()).filter(|entry| records_a_root(&entry.path));
    let mut already: Vec<Entry> = recording.collect();
    let items = not_yet_rewritten((&fetched.stage, &root), items, &trees);
    already.retain(|entry| !items.iter().any(|item| item.entry.path == entry.path));
    // An accepted member was judged against the PC's file as it is now; the manifest tells only of the others.
    let (accepted, items): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|item| checks.accepted.contains_key(&item.entry.path));
    let mut items = newer_here((&fetched.stage, &root), items, fetched.manifest, record.as_ref(), &mut skipped)?;
    items.extend(accepted);
    skipped.extend(skips(attempt, &root, &items, &checks.in_use)?);
    let skipped_paths: HashSet<&str> = skipped.iter().map(|(path, _)| path.as_str()).collect();
    let items: Vec<Item> = items
        .into_iter()
        .filter(|item| !skipped_paths.contains(item.entry.path.as_str()))
        .collect();
    let unrewritable = rewritten(&fetched.stage, &items, &trees).map_err(Unmet::Refused)?;
    let unrewritten: HashSet<&str> = unrewritable.iter().map(|(path, _)| path.as_str()).collect();
    let items: Vec<Item> = items.into_iter().filter(|item| !unrewritten.contains(item.entry.path.as_str())).collect();
    skipped.extend(unrewritable);
    forgotten(&hashes_path(attempt), &items);
    let raise = attempt.call.interrupt.filter(|_| attempt.raises_at(INSTALL));
    let total = items.len();
    let stamped = stamp_ahead(&fetched.stage, &items, fetched.snapshot);
    open(attempt, &items, opened)?;
    let record = save_ahead(&record_path, record, &stamped, MANIFEST_LIMIT);
    // The file time the moves begin at, from which the racy rule keeps the hash of a file written long enough before.
    let started = file_time_now();
    let (moves, ended) = moved((&fetched.stage, &root), stamped, fetched.manifest, &checks.accepted, |done| {
        goes_on(attempt, done, raise)
    });
    remembered(&record_path, &root, record, &moves.moved);
    ended.map_err(|unmoved| stopped(unmoved, total))?;
    let found = checks.in_place.iter().chain(&moves.in_place).map(|(entry, now)| (entry, Some(*now)));
    // The checks found each of these as the manifest holds it.
    let already = already
        .iter()
        .map(|entry| (entry, fetched.manifest.get(&entry.path).map(|held| held.stamp)));
    *own = own_of(found.chain(already).chain(moves.moved.iter().map(|file| (&file.entry, file.stamp))));
    skipped.extend(moves.in_use.into_iter().map(|path| (path, Skip::InUse)));
    let moved = moves.moved;
    Ok((
        Installed {
            count: moved.len(),
            bytes: moved.iter().map(|moved| moved.entry.size).sum(),
            compressed,
            skipped,
            moved,
        },
        started,
    ))
}

/// Whether the moves of `attempt`'s install go on once `done` files were handled, as [`moved`] asks before each: not after
/// an interrupt, the one `raise` gives raised before the second file's move. The seam's parks are here, `install-opened`
/// before the first move and `install-moved` before the second; one that hung stops the moves as an interrupt does, so
/// its case fails.
fn goes_on(attempt: &Attempt<'_, '_>, done: usize, raise: Option<Interrupt>) -> bool {
    #[cfg(feature = "test-seams")]
    if !parked(attempt, done) {
        return false;
    }
    if done == 1
        && let Some(interrupt) = raise
    {
        interrupt.raise();
    }
    attempt.go_on().is_ok()
}

/// Parks the install of `attempt` where a case asks before the move after `done` files ([`goes_on`]); `false` when the
/// park hung.
#[cfg(feature = "test-seams")]
fn parked(attempt: &Attempt<'_, '_>, done: usize) -> bool {
    let point = match done {
        0 => "install-opened",
        1 => "install-moved",
        _ => return true,
    };
    attempt.park_at(point).is_ok()
}

/// The end of an install of `total` files whose moves stopped as `unmoved` says.
fn stopped(unmoved: Unmoved, total: usize) -> Unmet {
    match unmoved {
        Unmoved::Interrupted { done } => Unmet::Interrupted { done, total },
        Unmoved::Failed(reason) => transient(reason),
        Unmoved::PcChanged(reason) => Unmet::Refused(Refused {
            reasons: vec![reason],
            kind: Kind::PcChanged,
        }),
    }
}

/// Each of the run's trees on the box with the PC root it stands for, the main's worktree at `root` first; else why a
/// sibling's root cannot be spelled.
fn trees_of(fetched: &Fetched<'_>, root: &Path) -> Result<Vec<(String, String)>, Unmet> {
    let siblings = fetched.sibling_trees.iter().map(|(tree, pc_root)| {
        pc_spelling(pc_root)
            .map(|pc_root| (tree.clone(), pc_root.display().to_string()))
            .map_err(|error| transient(in_context(Path::new(pc_root), &error).to_string()))
    });
    std::iter::once(Ok((fetched.main_tree.clone(), root.display().to_string())))
        .chain(siblings)
        .collect()
}

/// Those of `items` the install goes on with, in archive order: each that records a root ([`records_a_root`]) and whose
/// staged file, rewritten as the install would write it, reads as the PC's file does is in place whatever the times say,
/// and left out unsaid.
fn not_yet_rewritten((stage, root): (&Path, &Path), items: Vec<Item>, trees: &[(String, String)]) -> Vec<Item> {
    let trees = ended_plain(trees);
    let in_place = |path: &str| records_a_root(path) && holds_the_rewritten((stage, root), path, &trees);
    items.into_iter().filter(|item| !in_place(&item.entry.path)).collect()
}

/// Whether the PC's file at `path` below `root` holds the bytes the install would write for the staged one below `stage`
/// ([`rewriting`]). One that cannot be read does not, nor does a staged file that cannot be read or rewritten: the install
/// then judges, skips or refuses the member by its other rules.
fn holds_the_rewritten((stage, root): (&Path, &Path), path: &str, trees: &[(String, String)]) -> bool {
    let target = below(root, path);
    rewriting(&below(stage, path), path, trees).is_ok_and(|new| {
        fs::metadata(&target).is_ok_and(|held| usize::try_from(held.len()).is_ok_and(|length| length == new.bytes.len()))
            && fs::read(&target).is_ok_and(|held| held == new.bytes)
    })
}

/// `trees` with no path of a pair ending in `\`, as the rewrite matches and writes them.
fn ended_plain(trees: &[(String, String)]) -> Vec<(String, String)> {
    trees
        .iter()
        .map(|(tree, pc_root)| (tree.trim_end_matches('\\').to_owned(), pc_root.trim_end_matches('\\').to_owned()))
        .collect()
}

/// `entries` split into those the install goes on with and those it never writes, whatever glob matched them. This run's
/// own log ([`Skip::OwnLog`]) is the member whose path is `log`, the run's log as a `/`-separated path relative to the
/// worktree, or that path with `.err` after it, compared without regard to ASCII letter case ([`is_run_log`]); a log
/// outside the worktree (`None`) is no member. The repo's routing declaration ([`Skip::RoutingDeclaration`]) is every
/// member [`is_routing_file`] names.
fn never_written<M: Member>(entries: Vec<M>, log: Option<&str>) -> (Vec<M>, Vec<(String, Skip)>) {
    let mut kept = Vec::new();
    let mut skipped = Vec::new();
    for member in entries {
        let path = &member.entry().path;
        let skip = if is_run_log(path, log) {
            Skip::OwnLog
        } else if is_routing_file(path) {
            Skip::RoutingDeclaration
        } else {
            kept.push(member);
            continue;
        };
        skipped.push((path.clone(), skip));
    }
    (kept, skipped)
}

/// A member of the archive as the install's checks read it: its entry, alone or in the list's item it was unpacked as.
trait Member {
    /// The member's entry.
    fn entry(&self) -> &Entry;
}

impl Member for Entry {
    fn entry(&self) -> &Entry {
        self
    }
}

impl Member for Item {
    fn entry(&self) -> &Entry {
        &self.entry
    }
}

/// Those of `items` the install goes on with, in archive order: each [`is_newer_here`] says the PC's own copy of is
/// newer is left out and listed in `skipped` as [`Skip::NewerHere`], the PC's file kept. With no `record` of what the
/// installs put here nothing tells a file built here from one installed under a run's own time, so every item goes on.
fn newer_here(
    (stage, root): (&Path, &Path),
    items: Vec<Item>,
    manifest: &Manifest,
    record: Option<&InstalledRecord>,
    skipped: &mut Vec<(String, Skip)>,
) -> Result<Vec<Item>, Unmet> {
    let Some(record) = record else {
        return Ok(items);
    };
    let mut going = Vec::with_capacity(items.len());
    for item in items {
        if is_newer_here((stage, root), &item, manifest, record)? {
            skipped.push((item.entry.path, Skip::NewerHere));
        } else {
            going.push(item);
        }
    }
    Ok(going)
}

/// Whether the run did not write `item` ([`Wrote::Earlier`]) and the PC's file, as `manifest` holds it, was written in a
/// later whole second than its staged file below `stage`, which still has the box's last write, held to the second. A PC
/// file `record` holds at the manifest's own stamp is the one an install put there, written when its builder wrote it;
/// one it holds at another stamp was written here since, at its own last write, and so was one it lacks whose last write
/// is later than the record's own start ([`InstalledRecord::since`]). Any other it lacks is not newer: an install may
/// have put it there before there was a record, under its run's time; nor is one deleted below `root` since the manifest,
/// which leaves nothing to keep. Else why the staged file cannot be read.
fn is_newer_here((stage, root): (&Path, &Path), item: &Item, manifest: &Manifest, record: &InstalledRecord) -> Result<bool, Unmet> {
    let (Wrote::Earlier, Some(held)) = (item.wrote, manifest.get(&item.entry.path)) else {
        return Ok(false);
    };
    if !below(root, &item.entry.path).exists() {
        return Ok(false);
    }
    let staged = below(stage, &item.entry.path);
    let metadata = fs::metadata(&staged).map_err(|error| transient(in_context(&staged, &error).to_string()))?;
    let written = match record.get(&item.entry.path) {
        Some(installed) if installed.stamp == held.stamp => installed.builder,
        None if held.stamp.modified <= record.since() => return Ok(false),
        _ => held.stamp.modified,
    };
    // Both are Windows file times, whose start is a whole number of seconds before 1970.
    Ok(written / TICKS_PER_SECOND > stamp_of(&metadata).modified / TICKS_PER_SECOND)
}

/// What the install skips of `entries`, below the worktree `root`, `in_use` being the paths of those whose PC file is in
/// use or read-only: each member that counts as tracked and no `--bring-tracked` glob matches ([`tracked`]), its index
/// read with one `git ls-files -z -s` over the whole of it, and each in use ([`reasons`]). An archive with no members
/// asks git nothing. Else why the install is refused, or the interrupt ([`unmet_of`]).
fn skips(attempt: &Attempt<'_, '_>, root: &Path, entries: &[impl Member], in_use: &[String]) -> Result<Vec<(String, Skip)>, Unmet> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let bring = Globs::bring_tracked(attempt.call.bring_tracked).map_err(transient)?;
    let git = Git::find(Path::new(attempt.call.root)).map_err(transient)?;
    let listing = attempt.git_bytes(&git, &["ls-files", "-z", "-s"]).map_err(unmet_of)?;
    let index = Index::of(&listing).map_err(transient)?;
    let in_use: HashSet<&str> = in_use.iter().map(String::as_str).collect();
    Ok(reasons(entries, &tracked(&index, root, entries, &bring), &in_use))
}

/// The end of an install whose read of the git index failed as `error`: the console interrupt is an interrupt before
/// any move; a failure, or a listing past the git runner's cap, refuses the install.
fn unmet_of(error: GitError) -> Unmet {
    match error {
        GitError::Interrupted => Unmet::Interrupted { done: 0, total: 0 },
        GitError::Failed(why) | GitError::OverCap(why) => transient(why),
    }
}

/// The mode `git ls-files -s` gives a gitlink, a submodule's entry in its superproject's index.
const GITLINK: &str = "160000";

/// What the worktree's git index holds, as `git ls-files -z -s` lists it, each path keyed by [`ordinal_upper`]: the
/// worktree's files match without regard to case.
#[derive(Debug, Default)]
struct Index {
    /// Each path it lists.
    paths: HashSet<String>,
    /// Each folder every member below which counts as tracked: a submodule's (a gitlink), whose files the index does not
    /// list, initialised or not; and the one holding a folder whose name is not UTF-8.
    below: HashSet<String>,
    /// Each folder every member directly in which counts as tracked: the one holding a file whose name is not UTF-8,
    /// which Git for Windows checks out under a decoded name the install cannot match exactly.
    within: HashSet<String>,
}

impl Index {
    /// The index `listing` lists, each record `<mode> <object> <stage>\t<path>` ended by a NUL; else why it cannot be
    /// read.
    fn of(listing: &[u8]) -> Result<Index, String> {
        let mut index = Index::default();
        for record in listing.split(|byte| *byte == 0).filter(|record| !record.is_empty()) {
            let Some((mode, path)) = record_parts(record) else {
                return Err(format!(
                    "git ls-files -z -s wrote a record that is not '<mode> <object> <stage>\\t<path>': {}",
                    escaped(&String::from_utf8_lossy(record))
                ));
            };
            match std::str::from_utf8(path) {
                Ok(path) if mode == GITLINK => {
                    index.below.insert(ordinal_upper(path));
                    index.paths.insert(ordinal_upper(path));
                }
                Ok(path) => {
                    index.paths.insert(ordinal_upper(path));
                }
                Err(_) => index.undecodable(path),
            }
        }
        Ok(index)
    }

    /// Records the listed `path`, which is not UTF-8, by the folder its first part that is not holds: the members
    /// directly in that folder count as tracked when the part is the file's name, every member below it when the part
    /// is a folder's.
    fn undecodable(&mut self, path: &[u8]) {
        let parts: Vec<&str> = path
            .split(|byte| *byte == b'/')
            .map_while(|part| std::str::from_utf8(part).ok())
            .collect();
        let folder = ordinal_upper(&parts.join("/"));
        // A `/` is never inside a UTF-8 sequence, so the parts that decode end at a part of its own that does not.
        let named_file = path.split(|byte| *byte == b'/').count() == parts.len() + 1;
        if named_file {
            self.within.insert(folder);
        } else {
            self.below.insert(folder);
        }
    }

    /// Whether the member at `path` counts as tracked: the index lists it, or its folder or one above it is one whose
    /// members all count ([`Index::below`], [`Index::within`]).
    fn holds(&self, path: &str) -> bool {
        let key = ordinal_upper(path);
        let parent = key.rfind('/').map_or("", |end| &key[..end]);
        self.paths.contains(&key)
            || self.within.contains(parent)
            || std::iter::once("")
                .chain(key.match_indices('/').map(|(end, _)| &key[..end]))
                .any(|folder| self.below.contains(folder))
    }
}

/// The mode and the path of a `git ls-files -z -s` record, `<mode> <object> <stage>\t<path>`; `None` for one of
/// another shape.
fn record_parts(record: &[u8]) -> Option<(&str, &[u8])> {
    let tab = record.iter().position(|byte| *byte == b'\t')?;
    let fields: Vec<&str> = std::str::from_utf8(&record[..tab]).ok()?.split(' ').collect();
    match fields.as_slice() {
        [mode, _object, _stage] => Some((mode, &record[tab + 1..])),
        _ => None,
    }
}

/// The paths of the `entries` below the worktree `root` that count as tracked, but for those a `bring` glob matches:
/// each `index` holds ([`Index::holds`]), and each below a folder holding a repository of its own ([`nested`]).
fn tracked<'e, M: Member>(index: &Index, root: &Path, entries: &'e [M], bring: &Globs) -> HashSet<&'e str> {
    let mut seen = HashMap::new();
    entries
        .iter()
        .map(Member::entry)
        .filter(|entry| !bring.matches(&entry.path) && (index.holds(&entry.path) || nested(root, &entry.path, &mut seen)))
        .map(|entry| entry.path.as_str())
        .collect()
}

/// Whether a folder of the member at the `/`-separated `path` below the worktree `root`, the root not counted, holds a
/// `.git` entry of its own: a repository the worktree's does not track, whose files no index the install reads lists.
/// `seen` keeps each folder's answer.
fn nested(root: &Path, path: &str, seen: &mut HashMap<String, bool>) -> bool {
    path.match_indices('/').any(|(end, _)| {
        let folder = &path[..end];
        *seen.entry(ordinal_upper(folder)).or_insert_with(|| holds_git(&below(root, folder)))
    })
}

/// Whether `folder` holds a `.git` file or folder. A missing folder, or a file in its place, holds none; one that
/// cannot be read counts as holding one, so a tracked file is never overwritten for want of a look.
fn holds_git(folder: &Path) -> bool {
    match fs::symlink_metadata(folder.join(".git")) {
        Ok(_) => true,
        Err(error) => !matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory),
    }
}

/// Each of `entries` the install skips and why, in order: one in `tracked` as tracked, whether or not it is also
/// `in_use`, then one in `in_use` as in use.
fn reasons(entries: &[impl Member], tracked: &HashSet<&str>, in_use: &HashSet<&str>) -> Vec<(String, Skip)> {
    entries
        .iter()
        .map(Member::entry)
        .filter_map(|entry| {
            let skip = if tracked.contains(entry.path.as_str()) {
                Skip::Tracked
            } else if in_use.contains(entry.path.as_str()) {
                Skip::InUse
            } else {
                return None;
            };
            Some((entry.path.clone(), skip))
        })
        .collect()
}

/// The line an install of what `bringing` names says as it starts, for the `count` files its pull said it was bringing.
fn install_start_line(bringing: Bringing, count: u64) -> String {
    format!("gate: installing {}: {count} file(s)", bringing.pulled())
}

/// The line an install of what `bringing` names says as it starts when its pull said no count: a fetch after the PC's
/// own cut of the run call, whose box said nothing of what it packed.
fn uncounted_start_line(bringing: Bringing) -> String {
    format!("gate: installing {}", bringing.pulled())
}

/// The one line naming the files of `skipped` the install kept for the reason `kept`, as newer here than the builder's
/// ([`Skip::NewerHere`]) or a later run's ([`Skip::LaterRun`]): the first in archive order, and how many more, then why, in
/// `one`'s words or `many`'s; none when it kept none.
fn kept_line(skipped: &[(String, Skip)], kept: Skip, [one, many]: [&str; 2]) -> Option<String> {
    let mut paths = skipped.iter().filter(|(_, skip)| *skip == kept).map(|(path, _)| path);
    let first = escaped(paths.next()?);
    Some(match paths.count() {
        0 => format!("gate: outputs: kept {first}, {one}"),
        more => format!("gate: outputs: kept {first} and {more} more, {many}"),
    })
}

/// The lines an install of what `bringing` names that put `installed` into the worktree says, `seconds` after its fetch
/// started, the fetch alone having taken `pulled`: one for each file it skipped, saying why, but one for all it kept as
/// newer here and one for all it kept as a later run's ([`kept_line`]), then the success line.
fn said(bringing: Bringing, installed: &Installed, seconds: f64, pulled: f64) -> Vec<String> {
    let mut lines: Vec<String> = installed
        .skipped
        .iter()
        .filter(|(_, skip)| !matches!(skip, Skip::NewerHere | Skip::LaterRun))
        .map(|(path, skip)| {
            format!(
                "gate: {} not fully brought back: {}",
                bringing.unbrought(),
                escaped(&format!("{path} {}", skip.said()))
            )
        })
        .collect();
    let newer = ["newer here than the builder's copy", "newer here than the builder's copies"];
    lines.extend(kept_line(&installed.skipped, Skip::NewerHere, newer));
    lines.extend(kept_line(&installed.skipped, Skip::LaterRun, ["brought back by a later run"; 2]));
    lines.push(success_line(bringing, installed, seconds, pulled));
    lines
}

/// The line an install of what `bringing` names that put `installed` into the worktree says, `seconds` after its fetch
/// started, the fetch alone having taken `pulled`: the fetch's seconds and the archive's mean rate over them close it.
#[expect(clippy::cast_precision_loss, reason = "a size said to one decimal of a megabyte")]
fn success_line(bringing: Bringing, installed: &Installed, seconds: f64, pulled: f64) -> String {
    let bytes = one_decimal(installed.bytes as f64 / MB);
    let compressed = one_decimal(installed.compressed as f64 / MB);
    let seconds = one_decimal(seconds);
    let rate = super::outputs::mb_rate(installed.compressed, pulled);
    format!(
        "gate: {}: {} file(s), {bytes} MB ({compressed} MB compressed) in {seconds} s (pulled in {} s, {rate})",
        bringing.pulled(),
        installed.count,
        one_decimal(pulled)
    )
}

/// `value` to one decimal, a half rounded away from zero as .NET's `{0:0.0}` rounds it; Rust's `{:.1}` rounds a half
/// to even.
pub(super) fn one_decimal(value: f64) -> String {
    format!("{:.1}", (value * 10.0).round() / 10.0)
}

/// Whether an unpack into the stage folder that ended as `unpacking` made the folder, which is then this run's to
/// remove: not when the folder was there before, which the unpack refuses and leaves as it is.
fn stage_made<T>(unpacking: &Result<T, UnpackError>) -> bool {
    !matches!(unpacking, Err(error) if error.is_fault(io::ErrorKind::AlreadyExists))
}

/// Unpacks the archive `source` into the folder `stage`, which must not exist yet, to at most `limit` bytes and
/// [`OUTPUT_FILES`] files, each copy it lists made from its member or from a file of `pc` whose bytes still hash to it,
/// asking `pc`'s `go_on` before each read of the archive, before each copy and after each buffer a copy writes, and
/// marking `stopped` once it says no. The list's item of every path, which says whether the run wrote it, else why
/// not.
fn unpacked(source: impl Read, stage: &Path, limit: u64, pc: &PcFiles<'_>, stopped: &Cell<bool>) -> Result<Vec<Item>, UnpackError> {
    let go_on = || {
        let on = (pc.go_on)();
        if !on {
            stopped.set(true);
        }
        on
    };
    unpack(
        Polled {
            inner: source,
            go_on: pc.go_on,
            stopped,
        },
        stage,
        Limits {
            bytes: limit,
            files: OUTPUT_FILES,
        },
        &PcFiles {
            root: pc.root,
            manifest: pc.manifest,
            go_on: &go_on,
        },
    )
}

/// What the checks before the moves found of an archive's members, each list holding paths in archive order.
#[derive(Debug, Default, PartialEq, Eq)]
struct Checked {
    /// The members whose PC file is as the manifest holds it but not replaceable ([`writable`]), which the install skips.
    in_use: Vec<String>,
    /// The members whose PC file changed during the run to the member's own bytes, or that record a root and whose PC
    /// file changed during the run at all ([`Pc::InPlace`]), which the install neither moves nor says, each with the stamp
    /// its PC file had.
    in_place: Vec<(Entry, Stamp)>,
    /// The members that go in over a file another install put there since the manifest ([`Merged::Accepted`]), each with the
    /// stamp that file had.
    accepted: HashMap<String, Stamp>,
    /// The members another install's file is kept over ([`Merged::Kept`]), which the install skips, each with why.
    kept: Vec<(String, Skip)>,
}

/// Whether each of `entries`, to be installed below the worktree `root`, may be: every one under `globs`, then every
/// one unchanged since `manifest` or in place, a root-recording one whose PC file changed counted so ([`pc_file`]); else
/// the refusal. The one kind a refetch of the same archive would be refused for again is a member outside the globs
/// ([`Refused::deterministic`]); the PC's own worktree decides the rest. Every member whose PC file changed otherwise,
/// was deleted during the run, is not a file or cannot be read is collected, in archive order, and all are refused
/// together ([`Refused::changed`]), of the kind [`Kind::PcChanged`] when every one of them is a PC file that changed
/// during the run and [`Kind::Transient`] when one was deleted, is not a file or cannot be read. `merge` is asked of each
/// whose PC file changed, given the stamp that file has now: one another install put there ([`Merged`]) refuses nothing.
/// What the checks found ([`Checked`]).
fn checked<M: Member>(
    root: &Path,
    entries: &[M],
    globs: &Globs,
    manifest: &Manifest,
    merge: impl Fn(&M, Stamp) -> Result<Option<Merged>, String>,
) -> Result<Checked, Refused> {
    if let Some(outside) = entries.iter().map(Member::entry).find(|entry| !globs.matches(&entry.path)) {
        return Err(Refused::deterministic(format!(
            "the archive member {} is not under the output globs",
            outside.path
        )));
    }
    let mut checks = Checked::default();
    let mut found = Vec::new();
    let mut kind = Kind::PcChanged;
    for member in entries {
        let entry = member.entry();
        let judged = pc_file(root, entry, manifest.get(&entry.path).map(|held| held.stamp)).and_then(|pc| match pc {
            Pc::Changed(now) => merge(member, now).map(|merged| (pc, merged)),
            _ => Ok((pc, None)),
        });
        let noted = judged
            .map_err(|why| (why, Kind::Transient))
            .and_then(|judged| checks.noted(root, entry, judged));
        if let Err((why, of)) = noted {
            if of != Kind::PcChanged {
                kind = of;
            }
            found.push(why);
        }
    }
    if found.is_empty() {
        Ok(checks)
    } else {
        Err(Refused::changed(found, kind))
    }
}

/// What the PC's file of a member is, set against the manifest the run sent, or against the file another install put there
/// that the checks accepted the member over ([`Merged::Accepted`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pc {
    /// As the manifest holds it: one it holds still has its size and last write, one it lacks is still missing. So is
    /// one that records a root ([`records_a_root`]) which the manifest held and a PC writer deleted during the run (a
    /// clean, a rebuild): the rewritten member fills its empty place.
    AsHeld,
    /// Changed during the run, but to the member's own bytes ([`holds_the_member`]): the member is already in place. So is
    /// a member that records a root ([`records_a_root`]) whose PC file a PC writer changed or made during the run: that
    /// file already records the PC's roots, and the PC's file, of this stamp, is kept.
    InPlace(Stamp),
    /// Changed during the run otherwise, to a file of this stamp.
    Changed(Stamp),
    /// The manifest held it and the PC deleted it during the run, as a clean does.
    Deleted,
}

/// What the PC's file of `entry` below `root` is against the stamp `held`, `None` for a file that was not there ([`Pc`]);
/// else why it cannot be told, which names a folder in the file's place as not a file. Every one of these depends
/// on the PC's own worktree, whose next run may find
/// it otherwise, so each refuses as one a refetch may clear ([`Refused::transient`]).
fn pc_file(root: &Path, entry: &Entry, held: Option<Stamp>) -> Result<Pc, String> {
    let target = below(root, &entry.path);
    let now = match fs::metadata(&target) {
        Ok(metadata) if !metadata.is_file() => return Err(format!("{} is not a file", entry.path)),
        Ok(metadata) => Some(stamp_of(&metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(in_context(&target, &error).to_string()),
    };
    Ok(match (held, now) {
        (Some(held), Some(stamp)) if held == stamp => Pc::AsHeld,
        (None, None) => Pc::AsHeld,
        (Some(_), None) if records_a_root(&entry.path) => Pc::AsHeld,
        (Some(_), None) => Pc::Deleted,
        (_, Some(stamp)) if records_a_root(&entry.path) => Pc::InPlace(stamp),
        (_, Some(stamp)) if holds_the_member(&target, entry, stamp.size) => Pc::InPlace(stamp),
        (_, Some(stamp)) => Pc::Changed(stamp),
    })
}

/// Whether the PC file at `target`, `size` bytes long, holds the bytes of `entry`, the archive's member for it: the same
/// size and SHA-256. A file that cannot be read for its hash does not, nor does one that records a root
/// ([`records_a_root`]), whose installed bytes are the rewritten ones, never the member's; [`pc_file`] keeps such a file
/// in place by its own rule.
fn holds_the_member(target: &Path, entry: &Entry, size: u64) -> bool {
    !records_a_root(&entry.path) && size == entry.size && file_sha256(target).is_ok_and(|sha256| sha256 == entry.sha256)
}

/// Whether the PC's file of `entry` below `root`, when there is one, opens for reading and writing with no sharing,
/// so a move can replace it.
fn writable(root: &Path, entry: &Entry) -> bool {
    let target = below(root, &entry.path);
    // Opened and closed at once: only whether it opens counts, and the file is then said as in use or read-only.
    !target.is_file() || OpenOptions::new().read(true).write(true).share_mode(0).open(&target).is_ok()
}

/// Rewrites each box tree of `trees` to the PC root paired with it in each of the staged `entries` below `stage` that
/// records a root ([`records_a_root`]), as [`rewrite_file`] does: the paths, in order, of those that are not text the
/// install can rewrite, each with its [`Skip`], since one installed as it stands would keep the box's paths; else why
/// one cannot be read or written.
fn rewritten(stage: &Path, entries: &[impl Member], trees: &[(String, String)]) -> Result<Vec<(String, Skip)>, Refused> {
    let trees = ended_plain(trees);
    let mut skipped = Vec::new();
    for entry in entries.iter().map(Member::entry).filter(|entry| records_a_root(&entry.path)) {
        match rewrite_file(&below(stage, &entry.path), &entry.path, &trees) {
            Ok(()) => {}
            Err(CannotRewrite::Skipped(why)) => skipped.push((entry.path.clone(), Skip::Unrewritable(why))),
            Err(CannotRewrite::Failed(refused)) => return Err(refused),
        }
    }
    Ok(skipped)
}

/// Whether the file at the `/`-separated `path` records the folder it was built in: its name, in any case, is the test
/// host's [`TEST_HOST_MANIFEST`], starts with the coverage collector's [`COVERAGE_ROOTS`], or is that of a web project's
/// runtime assets file ([`rewrite::is_runtime_assets`]).
fn records_a_root(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.eq_ignore_ascii_case(TEST_HOST_MANIFEST)
        || name
            .get(..COVERAGE_ROOTS.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(COVERAGE_ROOTS))
        || rewrite::is_runtime_assets(name)
}

/// Rewrites each box tree of `trees` to the PC root paired with it in the text file at `path`, shown as `shown`, as
/// [`replaced`] matches them: their JSON-escaped forms (each `\` doubled) first, then their raw forms, each without
/// regard to case as .NET's `OrdinalIgnoreCase` compares. A tree holding no `\`, a Unix box's, reads the same in both
/// forms, so the file's kind decides ([`rewrite::both_passes`]): the test host's [`TEST_HOST_MANIFEST`] and a runtime
/// assets file, both JSON, get the JSON-escaped PC root alone, any other the raw one. In a runtime assets file the builder's `NuGet` folder
/// becomes this PC's as a tree does ([`rewrite::nuget_pairs`]). The file is read in the encoding its byte order mark names
/// ([`Encoding`]): UTF-8, or UTF-16 in the byte order its mark gives, read as 16-bit units. A file whose text changes
/// is written back in the same encoding, with the same byte order mark, and its last write kept. Else the skip
/// ([`CannotRewrite::Skipped`]): a file over [`REWRITE_LIMIT`] bytes, refused before it is read, or one whose body is
/// not text in the encoding its mark names. A file that cannot be read or written is refused.
fn rewrite_file(path: &Path, shown: &str, trees: &[(String, String)]) -> Result<(), CannotRewrite> {
    let new = rewriting(path, shown, trees)?;
    if !new.changed {
        return Ok(());
    }
    let cannot = |error: io::Error| cannot_rewrite(shown, &error);
    fs::write(path, new.bytes).map_err(cannot)?;
    OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(new.modified))
        .map_err(cannot)
}

/// What [`rewrite_file`] makes of a file: the bytes it holds once rewritten, whether they differ from those it holds, and
/// its last write.
struct Rewriting {
    bytes: Vec<u8>,
    changed: bool,
    modified: SystemTime,
}

/// The refusal of a file shown as `shown` that cannot be read or written for its rewrite.
fn cannot_rewrite(shown: &str, error: &io::Error) -> CannotRewrite {
    CannotRewrite::Failed(Refused::transient(format!("cannot rewrite {shown}: {error}")))
}

/// What [`rewrite_file`] would write to the file at `path`, which this leaves as it is; else why it cannot be rewritten.
fn rewriting(path: &Path, shown: &str, trees: &[(String, String)]) -> Result<Rewriting, CannotRewrite> {
    let cannot = |error: io::Error| cannot_rewrite(shown, &error);
    let mut file = File::open(path).map_err(cannot)?;
    let metadata = file.metadata().map_err(cannot)?;
    if metadata.len() > REWRITE_LIMIT {
        return Err(CannotRewrite::Skipped(Unrewritable::TooLarge(metadata.len())));
    }
    let modified = metadata.modified().map_err(cannot)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(cannot)?;
    drop(file);
    // Which byte is not text in the encoding the mark names is no use to the reader; that the file is not is the one
    // reason said.
    let (encoding, text) = decoded(&bytes).ok_or(CannotRewrite::Skipped(Unrewritable::NotText))?;
    let name = shown.rsplit('/').next().unwrap_or(shown);
    let runtime = rewrite::is_runtime_assets(name);
    let json = runtime || name.eq_ignore_ascii_case(TEST_HOST_MANIFEST);
    let mut trees = trees.to_vec();
    if runtime && let Some(folder) = rewrite::pc_nuget_folder() {
        let nuget = rewrite::nuget_pairs(&text, &trees, &folder);
        trees.extend(nuget);
    }
    let new = rewrite::both_passes(&text, &trees, json);
    let changed = new != text;
    Ok(Rewriting {
        bytes: if changed { encoded(&new, encoding) } else { bytes },
        changed,
        modified,
    })
}

/// Why a file the install rewrites was not: either its member is skipped, or the install is refused.
#[derive(Debug, PartialEq, Eq)]
enum CannotRewrite {
    /// The file is not one the install rewrites, or is over its limit: its member is skipped ([`Skip::Unrewritable`]).
    Skipped(Unrewritable),
    /// Why the file could not be read or written: the install is refused, as any other I/O failure.
    Failed(Refused),
}

/// How a file the install rewrites is encoded, as its byte order mark says: UTF-8 with or without its mark, or UTF-16
/// whose mark names the byte order of its body. A file with no byte order mark is read as UTF-8; no other encoding is
/// guessed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// UTF-8, with no byte order mark.
    Utf8,
    /// UTF-8 with its byte order mark.
    Utf8Bom,
    /// UTF-16 in the byte order, whose byte order mark the file has.
    Utf16(Order),
}

/// The byte order a UTF-16 body's 16-bit units are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    /// Little-endian.
    Little,
    /// Big-endian.
    Big,
}

/// The encoding `bytes` is in and the text it holds: UTF-8 when it starts with the UTF-8 mark or with none, UTF-16 in
/// the byte order its mark names. `None` for a body that is not text in the encoding its mark names: not UTF-8, a
/// UTF-16 body of an odd length, or one holding an unpaired surrogate, and for the mark of a UTF-32 little-endian file,
/// which this never reads as UTF-16.
fn decoded(bytes: &[u8]) -> Option<(Encoding, String)> {
    if let Some(body) = bytes.strip_prefix(UTF8_BOM) {
        return std::str::from_utf8(body).ok().map(|text| (Encoding::Utf8Bom, text.to_owned()));
    }
    if bytes.starts_with(UTF32_LE_BOM) {
        return None;
    }
    if let Some(body) = bytes.strip_prefix(UTF16_LE_BOM) {
        return from_utf16(body, Order::Little).map(|text| (Encoding::Utf16(Order::Little), text));
    }
    if let Some(body) = bytes.strip_prefix(UTF16_BE_BOM) {
        return from_utf16(body, Order::Big).map(|text| (Encoding::Utf16(Order::Big), text));
    }
    std::str::from_utf8(bytes).ok().map(|text| (Encoding::Utf8, text.to_owned()))
}

/// The text the UTF-16 body `body` holds, each pair of bytes a 16-bit unit in `order`'s byte order; `None` for an odd
/// body, or one holding an unpaired surrogate.
fn from_utf16(body: &[u8], order: Order) -> Option<String> {
    let (pairs, rest) = body.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let units: Vec<u16> = pairs.iter().map(|pair| bytes_to_unit(*pair, order)).collect();
    String::from_utf16(&units).ok()
}

/// The 16-bit unit the two bytes `pair` hold, in `order`'s byte order.
fn bytes_to_unit(pair: [u8; 2], order: Order) -> u16 {
    match order {
        Order::Little => u16::from_le_bytes(pair),
        Order::Big => u16::from_be_bytes(pair),
    }
}

/// The two bytes `unit` is written as, in `order`'s byte order.
fn unit_to_bytes(unit: u16, order: Order) -> [u8; 2] {
    match order {
        Order::Little => unit.to_le_bytes(),
        Order::Big => unit.to_be_bytes(),
    }
}

/// `text` in `encoding`, the byte order mark it had written before it.
fn encoded(text: &str, encoding: Encoding) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf8Bom => [UTF8_BOM, text.as_bytes()].concat(),
        Encoding::Utf16(order) => {
            let mut bytes = match order {
                Order::Little => UTF16_LE_BOM.to_vec(),
                Order::Big => UTF16_BE_BOM.to_vec(),
            };
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&unit_to_bytes(unit, order));
            }
            bytes
        }
    }
}

/// `text` with each run of characters equal to the `from` of a `(from, to)` of `pairs`, without regard to case, that
/// ends a path component replaced by its `to`, the longest `from` tried first. The match on whole components
/// ([`ends_a_component`]) is what keeps a tree off another whose name extends its own (`yaat`, `yaat-server`), so each
/// path is rewritten from its own tree. An empty `from` matches nothing.
fn replaced(text: &str, pairs: &[(String, String)]) -> String {
    // `ordinal_upper` maps each character to one, so the characters of `text` and of its uppercase line up.
    let mut wanted: Vec<(Vec<char>, &str)> = pairs
        .iter()
        .filter(|(from, _)| !from.is_empty())
        .map(|(from, to)| (ordinal_upper(from).chars().collect(), to.as_str()))
        .collect();
    wanted.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
    let upper: Vec<char> = ordinal_upper(text).chars().collect();
    let characters: Vec<char> = text.chars().collect();
    let mut new = String::with_capacity(text.len());
    let mut index = 0;
    while let Some(&character) = characters.get(index) {
        let rest = &upper[index..];
        let hit = wanted
            .iter()
            .find(|(from, _)| rest.starts_with(from) && ends_a_component(rest.get(from.len()).copied()));
        if let Some((from, to)) = hit {
            new.push_str(to);
            index += from.len();
        } else {
            new.push(character);
            index += 1;
        }
    }
    new
}

/// Whether `next`, the character after a box tree's path in a file, ends the tree's last path component: the end of the
/// text, or any character but one a folder name the box lays out is made of ([`is_layout_char`]), which would go on
/// with the name: so `{work}\yaat` is not matched at the start of `{work}\yaat-server`, nor `{work}` at the start of
/// `{work}.lock`, and each is matched before a separator, a quote or a list's `;`.
fn ends_a_component(next: Option<char>) -> bool {
    next.is_none_or(|next| !is_layout_char(next))
}

/// What the moves did, each list in archive order.
#[derive(Debug, PartialEq, Eq)]
struct Moves {
    /// Each file moved into place, with its stamp as read before the moves, none when that read failed.
    moved: Vec<Moved>,
    /// The paths of the members, any of them, whose PC file something held open against the move ([`Placed::InUse`]),
    /// which the install skips as in use ([`Skip::InUse`]).
    in_use: Vec<String>,
    /// Each member left in place ([`Placed::InPlace`]), with the stamp its PC file had.
    in_place: Vec<(Entry, Stamp)>,
}

/// Moves each of `stamped`'s items from `stage` into place below `root`, as [`move_one`] does against `manifest`, asking
/// `go_on`, given the files moved so far, before each one; else the interrupt once `go_on` says no, or why a file
/// failed, the files handled before it counted and left in place. Each folder on the way is made and checked once for
/// the set of moves. Each file has the last write [`stamp_ahead`] set on it. A member whose PC file changed after the
/// checks ([`Placed::Changed`]) ends them as [`Unmoved::PcChanged`] when none was moved yet, and as the failure naming
/// it otherwise. A member of `accepted` is held against its stamp there in place of the manifest's, as the checks accepted it
/// over that file ([`Merged::Accepted`]). What the moves did ([`Moves`]), whether or not they ended whole, and why they stopped when they did not;
/// a member left in place ([`Placed::InPlace`]) is in a list of its own.
fn moved(
    (stage, root): (&Path, &Path),
    stamped: Vec<Stamped<'_>>,
    manifest: &Manifest,
    accepted: &HashMap<String, Stamp>,
    go_on: impl FnMut(usize) -> bool,
) -> (Moves, Result<(), Unmoved>) {
    let mut moves = Moves {
        moved: Vec::with_capacity(stamped.len()),
        in_use: Vec::new(),
        in_place: Vec::new(),
    };
    let mut moving = Moving {
        stage,
        root,
        manifest,
        accepted,
        checked: HashSet::new(),
    };
    let ended = move_each(&mut moving, stamped, &mut moves, go_on);
    (moves, ended)
}

/// The moves [`moved`] makes, each file's counted in `moves` as it ends; else why they stopped.
fn move_each(moving: &mut Moving<'_>, stamped: Vec<Stamped<'_>>, moves: &mut Moves, mut go_on: impl FnMut(usize) -> bool) -> Result<(), Unmoved> {
    let total = stamped.len();
    for (done, (item, ahead)) in stamped.into_iter().enumerate() {
        if !go_on(done) {
            return Err(Unmoved::Interrupted { done });
        }
        let entry = &item.entry;
        let placed = move_one(moving, item, ahead)
            .map_err(|error| Unmoved::Failed(format!("{done} of {total} files were installed before {} failed: {error}", entry.path)))?;
        match placed {
            Placed::Moved { stamp, builder } => moves.moved.push(Moved {
                entry: entry.clone(),
                stamp,
                builder,
            }),
            Placed::InPlace(now) => moves.in_place.push((entry.clone(), now)),
            Placed::InUse => moves.in_use.push(entry.path.clone()),
            Placed::Changed if moves.moved.is_empty() => {
                return Err(Unmoved::PcChanged(format!("{} changed during the run", entry.path)));
            }
            Placed::Changed => {
                // The text a failure has always had: the files handled before this one are counted as installed.
                let reason = format!(
                    "{done} of {total} files were installed before {} failed: {} changed during the run",
                    entry.path, entry.path
                );
                return Err(Unmoved::Failed(reason));
            }
        }
    }
    Ok(())
}

/// How [`move_one`] put a member in place.
#[derive(Debug, PartialEq, Eq)]
enum Placed {
    /// Moved from the stage, with the stamp read from the staged file once its last write was set, none when that read
    /// failed, and the box's own last write of it, as a Windows file time.
    Moved { stamp: Option<Stamp>, builder: u64 },
    /// Left as it was: the PC's file changed during the run to the member's own bytes, or it records a root and changed
    /// during the run at all ([`Pc::InPlace`]); with that file's stamp.
    InPlace(Stamp),
    /// Not moved: something holds its PC file open against the rename ([`held_open`], [`held_against_replacing`]),
    /// whatever the member.
    InUse,
    /// Not moved: the PC's file changed during the run after the checks ([`Pc::Changed`]).
    Changed,
}

/// The moves' shared state: the stage folder and the worktree root the files move between, the PC's manifest they
/// are checked against, the stamps of the files accepted members go in over, and the folders they have made or found and checked, each once
/// for the set of moves.
struct Moving<'a> {
    stage: &'a Path,
    root: &'a Path,
    manifest: &'a Manifest,
    accepted: &'a HashMap<String, Stamp>,
    checked: HashSet<PathBuf>,
}

impl Moving<'_> {
    /// Makes each folder between the worktree root and the member at the `/`-separated `path`, passing over one the
    /// moves have already made or found and checked, and checking each one it does; returns the member's path below
    /// the root. Else why a folder cannot be made or is not a plain folder.
    fn target_of(&mut self, path: &str) -> io::Result<PathBuf> {
        let (parents, _) = path.rsplit_once('/').unwrap_or(("", path));
        let mut folder = self.root.to_path_buf();
        for part in parents.split('/').filter(|part| !part.is_empty()) {
            folder.push(part);
            if self.checked.contains(&folder) {
                continue;
            }
            match fs::create_dir(&folder) {
                Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(in_context(&folder, &error)),
                _ => check_folder(&folder)?,
            }
            self.checked.insert(folder.clone());
        }
        Ok(below(self.root, path))
    }

    /// Takes the folders between the worktree root and the member at the `/`-separated `path` out of the checked set,
    /// so the folder loop makes and checks each of them again.
    fn forget_folders(&mut self, path: &str) {
        let (parents, _) = path.rsplit_once('/').unwrap_or(("", path));
        let mut folder = self.root.to_path_buf();
        for part in parents.split('/').filter(|part| !part.is_empty()) {
            folder.push(part);
            self.checked.remove(&folder);
        }
    }

    /// What the PC's file of `entry` below the worktree root is against the manifest, or for an accepted member against the
    /// file it was accepted over ([`Pc`]), as the moves act on it: `Ok(None)` when it is as that holds it, so the
    /// file is renamed into place; else the [`Placed`] it ends as; or why it cannot be read, or that the PC deleted it
    /// during the run. The moves read it once before a file's first rename and once more when a folder the
    /// file was in went missing ([`Moving::retry_missing_folders`]).
    fn checked(&self, entry: &Entry) -> io::Result<Option<Placed>> {
        let accepted = self.accepted.get(&entry.path).copied();
        let held = accepted.or_else(|| self.manifest.get(&entry.path).map(|held| held.stamp));
        match pc_file(self.root, entry, held).map_err(io::Error::other)? {
            Pc::AsHeld => Ok(None),
            Pc::InPlace(now) => Ok(Some(Placed::InPlace(now))),
            Pc::Changed(_) => Ok(Some(Placed::Changed)),
            Pc::Deleted => Err(io::Error::other(format!("{} was deleted during the run", entry.path))),
        }
    }

    /// Makes the folders between the worktree root and `target` again after the rename found them missing
    /// ([`Moving::target_of`]), reads the PC's file of `entry` once more ([`Moving::checked`]) and renames the staged
    /// file at `source` over `target` once more only when it is still as the manifest held it, whose error is the
    /// failure: `Ok(None)` once the file is in place, else the [`Placed`] the second check ends as.
    fn retry_missing_folders(&mut self, source: &Path, target: &Path, entry: &Entry) -> io::Result<Option<Placed>> {
        self.forget_folders(entry.path.as_str());
        self.target_of(entry.path.as_str())?;
        if let Some(placed) = self.checked(entry)? {
            return Ok(Some(placed));
        }
        fs::rename(source, target)?;
        Ok(None)
    }

    /// Renames the staged file at `source` over the target at `target` of `entry`, returning `Ok(None)` once the file
    /// is in place, or the [`Placed`] the PC's file ends the move as; else why the rename failed. A rename refused
    /// because a target folder went missing since the moves passed it (a clean on the PC) takes
    /// [`Moving::retry_missing_folders`]; any other error keeps its path: one held open ([`held_open`]) is
    /// [`Placed::InUse`] when the PC's file is the one held ([`held_against_replacing`]) and else tried once more, whose
    /// error is the failure; any other error is the failure at once.
    fn renamed(&mut self, source: &Path, target: &Path, entry: &Entry) -> io::Result<Option<Placed>> {
        if let Err(error) = fs::rename(source, target) {
            if error.kind() == io::ErrorKind::NotFound {
                return self.retry_missing_folders(source, target, entry);
            }
            if !held_open(&error) {
                return Err(error);
            }
            if held_against_replacing(target) {
                return Ok(Some(Placed::InUse));
            }
            // The PC's file is free or missing: the staged file was held, or the PC file's holder let go since. One
            // more rename tells them apart, and its error is the failure.
            fs::rename(source, target)?;
        }
        Ok(None)
    }
}

/// Moves the staged file of `item` from the stage folder of `moving` to the same path below the worktree's root,
/// replacing a file there, each folder between the root and it made when missing and refused when it is a link, a
/// junction or not a folder, once for the set of moves ([`Moving::target_of`]). Its last write is the one
/// [`stamp_ahead`] set, and `ahead` is what that made of it, or why it could not, which is then the failure. The PC's
/// file is checked against the manifest once more ([`pc_file`]), just before the move, and one in place is left
/// ([`Placed::InPlace`]): one already holding the member's bytes, or one recording a root that a PC writer changed or
/// made. One that changed is [`Placed::Changed`], and one the PC deleted during the run is the failure saying so. Any
/// member whose rename is refused because something holds a file open ([`held_open`]) is not moved when its PC file is
/// the one held, as it is when that file cannot be opened for deletion ([`held_against_replacing`]) ([`Placed::InUse`]);
/// else the rename is tried once more, and its error, a held staged file's included, is the failure. A rename whose target
/// folder went missing during the moves makes the folders again and checks the PC's file once more
/// ([`Moving::retry_missing_folders`]); any other rename error is the failure at once. A moved file is returned with the
/// stamp and the box's last write of `ahead`.
fn move_one(moving: &mut Moving<'_>, item: &Item, ahead: io::Result<Ahead>) -> io::Result<Placed> {
    let entry = &item.entry;
    let path = entry.path.as_str();
    let source = below(moving.stage, path);
    let target = moving.target_of(path)?;
    let Ahead { stamp, builder } = ahead?;
    // A file refused here was checked before the moves; one that changed in between is [`Placed::Changed`], which ends a
    // run whose moves began with none as the checks' own refusal did, one deleted in between is the failure saying so,
    // and one in place is left as it is.
    if let Some(placed) = moving.checked(entry)? {
        return Ok(placed);
    }
    if let Some(placed) = moving.renamed(&source, &target, entry)? {
        return Ok(placed);
    }
    Ok(Placed::Moved { stamp, builder })
}

/// Whether a rename failed because something holds one of its files open: a sharing or lock violation, or the access
/// denial a rename of or onto a file open without delete sharing ends with.
fn held_open(error: &io::Error) -> bool {
    error
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        .is_some_and(|code| [ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION, ERROR_ACCESS_DENIED].contains(&code))
}

/// Whether something holds the PC's file at `target` open against a rename over it: it cannot be opened for deletion
/// with every sharing given, failing as a held file does ([`held_open`]). A missing file, or one whose holders all share
/// its deletion, is not held.
fn held_against_replacing(target: &Path) -> bool {
    // Opened and closed at once: only whether it opens counts.
    OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(target)
        .is_err_and(|error| held_open(&error))
}

/// The hash cache path of `attempt`'s work folder on its builder, in the state root.
fn hashes_path(attempt: &Attempt<'_, '_>) -> PathBuf {
    v1::outputs_hashes_path(attempt.call.state_dir, attempt.call.builder.id.as_deref(), attempt.call.key)
}

/// Drops from the hash cache at `path` the entry of every file `items` names, before any of them is moved: a moved file
/// the run did not write takes the box's own last write, which can match the cache's older entry for that path, so an
/// install that does not complete would leave the old hash over bytes it replaced ([`cached`]). Saves the cache only
/// when it dropped at least one entry; a cache that is missing or cannot be read is left as it is.
fn forgotten(path: &Path, items: &[Item]) {
    let Some(mut cache) = HashCache::load(path) else {
        return;
    };
    let mut dropped = false;
    for item in items {
        if cache.held(&item.entry.path).is_some() {
            cache.forget(&item.entry.path);
            dropped = true;
        }
    }
    if dropped {
        cache.save(path);
    }
}

/// Writes the hash cache at `path` for the files an install put in place: an entry for each of `installed.moved`, at
/// the stamp read before the moves and the hash [`unpack`] verified, kept against `started`, the file time the
/// moves began, so the next run reads no file whose size and last write still match. Nothing is written when the install
/// is not complete ([`Installed::complete`]): only an archive whose skips a later run repeats none of is one whose files
/// the run after it may take as the PC's, and the entries of the files an incomplete one was to move were dropped before
/// its first move ([`forgotten`]), so the next run hashes them again. A file the install rewrote
/// ([`records_a_root`]) is left out, its bytes
/// no longer the hash's, and so is one whose stamp could not be read before its move. The cache the file at `path` holds
/// is read first, so entries another run saved meanwhile are kept; one missing or corrupt starts empty. The cache is
/// saved only when it kept at least one entry.
fn cached(path: &Path, installed: &Installed, started: u64) {
    if !installed.complete() {
        return;
    }
    let mut cache = HashCache::load(path).unwrap_or_default();
    let mut kept = false;
    for moved in &installed.moved {
        let Some(stamp) = moved.stamp else { continue };
        if records_a_root(&moved.entry.path) {
            continue;
        }
        let (file, sha256) = (moved.entry.path.as_str(), moved.entry.sha256.as_str());
        cache.keep(file, stamp, sha256, started);
        kept |= cache.held(file).is_some_and(|held| held.stamp == stamp && held.sha256 == sha256);
    }
    if kept {
        cache.save(path);
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::cell::Cell;
    use std::collections::{HashMap, HashSet};
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use gate_inputs::archive::{Item, MEMBER_LIMIT, WINDOW_LOG_MAX};
    use gate_inputs::pack::Packer;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

    use super::outputs::{Cause, Narrowed};
    use super::stamp_ahead;
    use super::{
        Bringing, Checked, Index, Installed, Kind as RefusalKind, Moved, Moves, Moving, Placed, Refused, Skip, TICKS_PER_SECOND, Unmet, Unmoved,
        Unrewritable, cached, ending, install_start_line, never_written, newer_here, reasons, rewritten, said, stage_made, success_line, tracked,
        unmet_of, unpacked,
    };
    use crate::boxside::outputs::OUTPUTS_BUDGET;
    use crate::outputs::archive::{Entry, PcFiles, UnpackError, pack};
    use crate::outputs::cache::{HashCache, file_time_now};
    use crate::outputs::glob::Globs;
    use crate::outputs::hash::{file_sha256, sha256_of};
    use crate::outputs::installed::{InstalledFile, InstalledRecord};
    use crate::outputs::manifest::{Chosen, Held, HeldBy, Manifest, Wrote};
    use crate::outputs::walk::{Stamp, walk};
    use crate::remote::client::End;
    use crate::remote::git::GitError;
    use crate::remote::inputs::Kind;

    pub(super) const BOX_WORK: &str = r"D:\gate-remote\work\app-1a2b3c4d";
    const PC_ROOT: &str = r"C:\src\app";
    /// The line ending a passing run's outputs install that was refused only because the PC changed its own copies.
    const KEPT_AS_THE_PC_HAS_THEM: &str =
        "gate: the command passed; none of its outputs were brought back, since the PC changed the files named above during the run";

    /// What the checks of `entries` find where no other install put a file ([`super::checked`]).
    fn checked(root: &Path, entries: &[Entry], globs: &Globs, manifest: &Manifest) -> Result<Checked, Refused> {
        super::checked(root, entries, globs, manifest, |_, _| Ok(None))
    }

    /// What the moves of `items` did when they ended whole ([`super::moved`]); else why they stopped.
    fn moved(
        folders: (&Path, &Path),
        items: &[Item],
        manifest: &Manifest,
        snapshot: SystemTime,
        go_on: impl FnMut(usize) -> bool,
    ) -> Result<Moves, Unmoved> {
        let stamped = stamp_ahead(folders.0, items, snapshot);
        let (moves, ended) = super::moved(folders, stamped, manifest, &HashMap::new(), go_on);
        ended.map(|()| moves)
    }

    /// The trees of a run of one repo: the box's work folder, rewritten to the worktree's root.
    fn one_tree() -> Vec<(String, String)> {
        vec![(BOX_WORK.to_owned(), PC_ROOT.to_owned())]
    }

    /// A scratch folder for one test, emptied first.
    pub(super) fn scratch(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-install-{}-{name}", std::process::id()));
        // A folder left by an earlier run of the test may not be there.
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the scratch folder can be made");
        folder
    }

    /// Writes `text` to `path` below `root`, its folders made.
    pub(super) fn put(root: &Path, path: &str, text: &[u8]) -> PathBuf {
        let full = super::below(root, path);
        fs::create_dir_all(full.parent().expect("a file has a folder")).expect("the folder can be made");
        fs::write(&full, text).expect("the file can be written");
        full
    }

    /// An entry of the archive for `path`, its size and hash not checked here.
    pub(super) fn entry(path: &str) -> Entry {
        Entry {
            path: path.to_owned(),
            size: 1,
            sha256: "0".repeat(64),
        }
    }

    /// The archive's entry for `path` holding `bytes`, its size and hash theirs.
    pub(super) fn member(path: &str, bytes: &[u8]) -> Entry {
        let (sha256, size) = sha256_of(bytes).expect("the bytes hash");
        Entry {
            path: path.to_owned(),
            size,
            sha256,
        }
    }

    /// The list's items of `entries`, each a member the run wrote.
    pub(super) fn this_run(entries: &[Entry]) -> Vec<Item> {
        entries
            .iter()
            .map(|entry| Item {
                entry: entry.clone(),
                copy: None,
                wrote: Wrote::ThisRun,
            })
            .collect()
    }

    /// The stamp of the file at `full`.
    pub(super) fn stamp(full: &Path) -> Stamp {
        let metadata = fs::metadata(full).expect("the file is there");
        Stamp {
            size: metadata.file_size(),
            modified: metadata.last_write_time(),
        }
    }

    /// A manifest holding each of `paths` below `root` with its stamp now.
    pub(super) fn manifest_of(root: &Path, paths: &[&str]) -> Manifest {
        let mut manifest = Manifest::default();
        for path in paths {
            let held = Held {
                stamp: stamp(&super::below(root, path)),
                sha256: "0".repeat(64),
            };
            manifest.insert((*path).to_owned(), held);
        }
        manifest
    }

    fn bin_globs() -> Globs {
        Globs::new(&["**/bin/**".to_owned()]).expect("the globs can be matched")
    }

    /// `text` as UTF-16 little-endian bytes, the byte order mark first.
    fn utf16_le(text: &str) -> Vec<u8> {
        let mut bytes = b"\xFF\xFE".to_vec();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    /// `text` as UTF-16 big-endian bytes, the byte order mark first.
    fn utf16_be(text: &str) -> Vec<u8> {
        let mut bytes = b"\xFE\xFF".to_vec();
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        bytes
    }

    #[test]
    fn a_member_outside_the_globs_or_under_an_excluded_folder_is_refused() {
        let root = scratch("globs");
        let manifest = Manifest::default();
        for path in ["obj/a.dll", "bin/.tmp/a.dll", ".git/bin/a", "src/bin/TestResults/a.trx"] {
            let refused = checked(&root, &[entry("bin/ok.dll"), entry(path)], &bin_globs(), &manifest);
            assert_eq!(
                refused,
                Err(Refused::deterministic(format!("the archive member {path} is not under the output globs"))),
                "{path}"
            );
        }
        assert_eq!(checked(&root, &[entry("src/bin/a.dll")], &bin_globs(), &manifest), Ok(Checked::default()));
    }

    #[test]
    fn a_member_under_tmp_a_glob_names_is_installed() {
        let root = scratch("named-tmp");
        let manifest = Manifest::default();
        let naming = Globs::new(&["**/bin/**".to_owned(), ".tmp/taxi-*.json".to_owned()]).expect("the globs can be matched");
        let report = ".tmp/taxi-coverage-1.json";
        assert_eq!(
            checked(&root, &[entry(report)], &naming, &manifest),
            Ok(Checked::default()),
            "the glob that names .tmp brings the file in"
        );
        for refused in [".tmp/sub/taxi-1.json", "bin/.tmp/taxi-1.json"] {
            assert_eq!(
                checked(&root, &[entry(refused)], &naming, &manifest),
                Err(Refused::deterministic(format!(
                    "the archive member {refused} is not under the output globs"
                ))),
                "{refused} lies where no glob names its .tmp"
            );
        }
        assert_eq!(
            checked(&root, &[entry(report)], &bin_globs(), &manifest),
            Err(Refused::deterministic(format!(
                "the archive member {report} is not under the output globs"
            ))),
            "the default globs bring in nothing under .tmp"
        );
    }

    #[test]
    fn a_gate_own_tmp_member_is_refused_whatever_the_glob() {
        let root = scratch("own-tmp");
        let manifest = Manifest::default();
        let nonce = "0123456789abcdef0123456789abcdef";
        for path in [
            format!(".tmp/yaat-1a2b3c4d-{nonce}.tar.zst"),
            format!(".tmp/yaat-1a2b3c4d-{nonce}/bin/a.dll"),
            format!(".tmp/yaat-1a2b3c4d-{nonce}.inputs.tar.zst"),
            format!(".TMP/YAAT-1A2B3C4D-{}.LFS-DIFF", nonce.to_uppercase()),
        ] {
            let globs = Globs::new(&[".tmp/**".to_owned(), path.clone()]).expect("the globs can be matched");
            assert_eq!(
                checked(&root, &[entry(&path)], &globs, &manifest),
                Err(Refused::deterministic(format!("the archive member {path} is not under the output globs"))),
                "{path} is the gate's own"
            );
        }
    }

    #[test]
    fn the_gate_s_own_tmp_names_as_its_makers_make_them_never_come_back() {
        let nonce = crate::remote::payload::run_nonce();
        for root in ["X:/dev/yaat", "X:/dev/gate.wt/841-tmp-outputs", "C:/Users/a b/.dotted repo"] {
            let key = gate_router::work_folder_key(root);
            let mut names = vec![gate_wire::archive_file_name(&key, &nonce), format!("{key}-{nonce}/bin/a.dll")];
            for kind in [Kind::Inputs, Kind::Build("p/bin/Release")] {
                names.push(format!("{key}-{nonce}.{}.tar.zst", kind.file()));
                names.push(format!("{key}-{nonce}.{}-diff", kind.file()));
            }
            // The main repo's LFS files, then a sibling's.
            for at in [0, 1] {
                names.push(crate::remote::lfs::archive_name(&key, &nonce, at));
                names.push(crate::remote::lfs::diff_name(&key, &nonce, at));
            }
            for name in names {
                let path = format!(".tmp/{name}");
                let globs = Globs::new(&[".tmp/**".to_owned(), path.clone()]).expect("the globs can be matched");
                assert!(!globs.matches(&path), "{path} is the gate's own");
            }
            let near = format!(".tmp/{key}.json");
            let globs = Globs::new(&[".tmp/**".to_owned()]).expect("the glob can be matched");
            assert!(globs.matches(&near), "{near} is not the gate's own shape, so the glob reaches it");
        }
    }

    #[test]
    fn a_member_that_is_this_run_s_own_log_is_skipped_not_installed() {
        let entries = || {
            [".tmp/gate-build.log", ".TMP/Gate-Build.LOG.err", ".tmp/gate-build.log.1", "bin/a.dll"]
                .into_iter()
                .map(entry)
                .collect::<Vec<Entry>>()
        };
        let (kept, skipped) = never_written(entries(), Some(".tmp/gate-build.log"));
        let kept: Vec<&str> = kept.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(kept, [".tmp/gate-build.log.1", "bin/a.dll"], "every other member goes on");
        assert_eq!(
            skipped,
            [
                (".tmp/gate-build.log".to_owned(), Skip::OwnLog),
                (".TMP/Gate-Build.LOG.err".to_owned(), Skip::OwnLog)
            ],
            "the log and its .err are skipped, in any letter case"
        );
        let (all, none) = never_written(entries(), None);
        assert_eq!((all.len(), none), (4, Vec::new()), "a log outside the worktree skips nothing");
        let installed = Installed {
            count: 0,
            bytes: 0,
            compressed: 0,
            skipped,
            moved: Vec::new(),
        };
        assert!(
            installed.complete(),
            "skipping the run's own log leaves the install whole, so the marker clears"
        );
        let line = "gate: remote outputs not fully brought back: .tmp/gate-build.log is this run's own log";
        assert_eq!(said(Bringing::Outputs, &installed, 1.0, 0.5)[0], line, "the skip is said");
    }

    #[test]
    fn a_fetched_trx_a_glob_names_is_installed() {
        let root = scratch("named-trx");
        let manifest = Manifest::default();
        let naming = Globs::new(&["**/bin/**".to_owned(), "tests/*/bin/*/*/TestResults/*.trx".to_owned()]).expect("the globs can be matched");
        let trx = "tests/p/bin/Release/net10.0/TestResults/sim.trx";

        assert_eq!(
            checked(&root, &[entry(trx)], &naming, &manifest),
            Ok(Checked::default()),
            "the glob that names TestResults brings the TRX in"
        );
        assert_eq!(
            checked(&root, &[entry(trx)], &bin_globs(), &manifest),
            Err(Refused::deterministic(format!("the archive member {trx} is not under the output globs"))),
            "the default globs bring in nothing under TestResults"
        );
    }

    #[test]
    fn a_pc_file_changed_since_the_manifest_is_refused() {
        let root = scratch("unchanged");
        put(&root, "bin/size.dll", b"abc");
        let written = put(&root, "bin/time.dll", b"abc");
        put(&root, "bin/same.dll", b"abc");
        let manifest = manifest_of(&root, &["bin/size.dll", "bin/time.dll", "bin/same.dll"]);
        put(&root, "bin/size.dll", b"abcd");
        File::options()
            .write(true)
            .open(&written)
            .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_hours(1)))
            .expect("the last write can be set");
        put(&root, "bin/new.dll", b"made during the run");

        for path in ["bin/size.dll", "bin/time.dll", "bin/new.dll"] {
            let refused = checked(&root, &[entry(path)], &bin_globs(), &manifest);
            let changed = Refused::changed(vec![format!("{path} changed during the run")], RefusalKind::PcChanged);
            assert_eq!(refused, Err(changed), "{path}");
        }
        fs::create_dir_all(root.join("bin").join("folder.dll")).expect("a folder in a file's place");
        let folder = checked(&root, &[entry("bin/folder.dll")], &bin_globs(), &manifest);
        assert_eq!(folder, Err(Refused::transient("bin/folder.dll is not a file".to_owned())));
        assert_eq!(
            checked(&root, &[entry("bin/same.dll"), entry("bin/absent.dll")], &bin_globs(), &manifest),
            Ok(Checked::default())
        );
    }

    /// A member the manifest held whose PC file the PC deleted during the run is refused as one a refetch may not clear,
    /// so a passing run still ends 1: the PC has no copy of it at all.
    #[test]
    fn a_pc_output_deleted_during_the_run_is_refused_and_keeps_a_passing_run_1() {
        let root = scratch("deleted");
        let gone = put(&root, "bin/gone.dll", b"abc");
        let manifest = manifest_of(&root, &["bin/gone.dll"]);
        fs::remove_file(&gone).expect("the file can be removed");

        let refused = checked(&root, &[entry("bin/gone.dll")], &bin_globs(), &manifest).expect_err("the file is gone");
        let expected = Refused::changed(vec!["bin/gone.dll was deleted during the run".to_owned()], RefusalKind::Transient);
        assert_eq!(refused, expected);

        let (end, lines) = ending(Bringing::Outputs, Unmet::Refused(refused));
        assert!(matches!(end, End::Status(1)), "{end:?}");
        assert_eq!(lines, ["gate: remote outputs not brought back: bin/gone.dll was deleted during the run"]);
    }

    #[test]
    fn a_pc_file_held_open_sharing_nothing_is_skipped() {
        let root = scratch("writable");
        let full = put(&root, "bin/held.dll", b"abc");
        put(&root, "bin/free.dll", b"abc");
        let manifest = manifest_of(&root, &["bin/held.dll", "bin/free.dll"]);
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&full).expect("the file can be held");
        let entries = [entry("bin/free.dll"), entry("bin/held.dll"), entry("bin/new.dll")];

        let skipped = checked(&root, &entries, &bin_globs(), &manifest);
        drop(held);

        let held_only = Checked {
            in_use: vec!["bin/held.dll".to_owned()],
            in_place: Vec::new(),
            ..Checked::default()
        };
        assert_eq!(skipped, Ok(held_only), "only the held file is skipped");
        assert_eq!(checked(&root, &entries, &bin_globs(), &manifest), Ok(Checked::default()), "released");
    }

    #[test]
    fn the_box_work_folder_is_rewritten_in_the_files_that_record_it() {
        let stage = scratch("rewrite");
        let escaped_box = BOX_WORK.replace('\\', r"\\");
        let json = format!(r#"{{"App":"{}\\src\\App","Other":"{}\\x"}}"#, escaped_box.to_uppercase(), escaped_box);
        let mut bom_json = b"\xEF\xBB\xBF".to_vec();
        bom_json.extend_from_slice(json.as_bytes());
        let raw = format!("{}\\src;{BOX_WORK}\\tests\n", BOX_WORK.to_lowercase());
        let manifest = put(&stage, "bin/MvcTestingAppManifest.json", &bom_json);
        let coverage = put(&stage, "bin/.msCoverageSourceRootsMapping_App", raw.as_bytes());
        let untouched = put(&stage, "bin/app.deps.json", raw.as_bytes());
        let old = SystemTime::now() - Duration::from_hours(2);
        for full in [&manifest, &coverage] {
            File::options()
                .write(true)
                .open(full)
                .and_then(|file| file.set_modified(old))
                .expect("the last write can be set");
        }
        let entries = [
            entry("bin/MvcTestingAppManifest.json"),
            entry("bin/.msCoverageSourceRootsMapping_App"),
            entry("bin/app.deps.json"),
        ];

        assert_eq!(rewritten(&stage, &entries, &one_tree()), Ok(Vec::new()));

        let pc_escaped = PC_ROOT.replace('\\', r"\\");
        let mut expected = b"\xEF\xBB\xBF".to_vec();
        expected.extend_from_slice(format!(r#"{{"App":"{pc_escaped}\\src\\App","Other":"{pc_escaped}\\x"}}"#).as_bytes());
        assert_eq!(
            fs::read(&manifest).expect("the file is there"),
            expected,
            "escaped, any case, its BOM kept"
        );
        let coverage_text = fs::read_to_string(&coverage).expect("the file is there");
        assert_eq!(coverage_text, format!("{PC_ROOT}\\src;{PC_ROOT}\\tests\n"), "raw, any case");
        for full in [&manifest, &coverage] {
            let modified = fs::metadata(full).and_then(|metadata| metadata.modified()).expect("a last write");
            assert_eq!(modified, old, "{} keeps its last write", full.display());
        }
        assert_eq!(
            fs::read_to_string(&untouched).expect("the file is there"),
            raw,
            "another file is left alone"
        );
    }

    #[test]
    fn a_unix_box_work_folder_is_rewritten_to_the_pc_root_and_the_slash_separated_rest_is_kept() {
        let stage = scratch("rewrite-unix");
        let unix_work = "/Users/b/gate-remote/work/app-1a2b3c4d";
        let text = |root: &str| format!(r#"<Deployment runDeploymentRoot="{root}/tests/App.Tests/bin" /><File path="{root}/tests/a.cs" />"#);
        let coverage = put(&stage, "bin/.msCoverageSourceRootsMapping_App", text(unix_work).as_bytes());
        let trees = vec![(unix_work.to_owned(), PC_ROOT.to_owned())];

        assert_eq!(
            rewritten(&stage, &[entry("bin/.msCoverageSourceRootsMapping_App")], &trees),
            Ok(Vec::new())
        );

        assert_eq!(
            fs::read_to_string(&coverage).expect("the file is there"),
            text(PC_ROOT),
            "only the box tree is replaced; the rest keeps its `/`"
        );
    }

    #[test]
    fn a_coverage_mapping_named_like_json_gets_the_plain_pc_root_for_a_unix_box_work_folder() {
        let stage = scratch("rewrite-unix-json-named");
        let unix_work = "/Users/b/gate-remote/work/app-1a2b3c4d";
        let path = "bin/.msCoverageSourceRootsMapping_App.Json";
        let coverage = put(&stage, path, format!("{unix_work}/src;{unix_work}/tests\n").as_bytes());
        let trees = vec![(unix_work.to_owned(), PC_ROOT.to_owned())];

        assert_eq!(rewritten(&stage, &[entry(path)], &trees), Ok(Vec::new()));

        assert_eq!(
            fs::read_to_string(&coverage).expect("the file is there"),
            format!("{PC_ROOT}/src;{PC_ROOT}/tests\n"),
            "only the test host's manifest takes the JSON-escaped root"
        );
    }

    #[test]
    fn a_unix_box_work_folder_in_a_json_test_host_manifest_reads_back_as_the_pc_root_and_the_slash_separated_rest() {
        let stage = scratch("rewrite-unix-json");
        let unix_work = "/Users/b/gate-remote/work/app-1a2b3c4d";
        let json = format!(r#"{{"App":"{unix_work}/src/App","Tests":"{unix_work}/tests/App.Tests"}}"#);
        let manifest = put(&stage, "bin/MvcTestingAppManifest.json", json.as_bytes());
        let trees = vec![(unix_work.to_owned(), PC_ROOT.to_owned())];

        assert_eq!(rewritten(&stage, &[entry("bin/MvcTestingAppManifest.json")], &trees), Ok(Vec::new()));

        let text = fs::read_to_string(&manifest).expect("the file is there");
        let read: serde_json::Value = serde_json::from_str(&text).expect("the file is still JSON");
        assert_eq!(
            read,
            serde_json::json!({ "App": format!("{PC_ROOT}/src/App"), "Tests": format!("{PC_ROOT}/tests/App.Tests") }),
            "{text}"
        );
    }

    #[test]
    fn a_one_repo_work_folder_is_rewritten_only_where_its_last_name_ends() {
        let stage = scratch("rewrite-boundary");
        let doubled = |path: &str| path.replace('\\', r"\\");
        let box_escaped = doubled(BOX_WORK);
        // Each root is followed by `"`, `;`, `|`, `/`, `\` and the end of the text; the work folder's `.lock` and a
        // folder whose name runs on past the work folder's are no paths in it.
        let raw = |root: &str| format!(r#"{root}" {root}; {root}| {root}/x {root}\y {BOX_WORK}.lock {BOX_WORK}-x\a {root}"#);
        let escaped = |root: &str| format!(r#"{root}" {root}; {root}| {root}/x {root}\\y {box_escaped}.lock {box_escaped}-x\\a {root}"#);
        let coverage = put(&stage, "bin/.msCoverageSourceRootsMapping_App", raw(BOX_WORK).as_bytes());
        let manifest = put(&stage, "bin/MvcTestingAppManifest.json", escaped(&box_escaped).as_bytes());
        let entries = [entry("bin/.msCoverageSourceRootsMapping_App"), entry("bin/MvcTestingAppManifest.json")];

        assert_eq!(rewritten(&stage, &entries, &one_tree()), Ok(Vec::new()));

        assert_eq!(fs::read_to_string(&coverage).expect("the file is there"), raw(PC_ROOT), "raw");
        assert_eq!(
            fs::read_to_string(&manifest).expect("the file is there"),
            escaped(&doubled(PC_ROOT)),
            "escaped"
        );
    }

    #[test]
    fn a_pair_rewrites_each_tree_to_its_own_root() {
        let stage = scratch("rewrite-pair");
        let trees = vec![
            (format!(r"{BOX_WORK}\app"), PC_ROOT.to_owned()),
            (format!(r"{BOX_WORK}\lib"), r"C:\src\lib".to_owned()),
        ];
        let escaped_box = BOX_WORK.replace('\\', r"\\");
        let json = format!(
            r#"{{"App":"{}\\app\\src","Lib":"{escaped_box}\\LIB\\src","Work":"{escaped_box}\\other"}}"#,
            escaped_box.to_uppercase()
        );
        let raw = format!("{}\\app\\src;{BOX_WORK}\\Lib\\tests;{BOX_WORK}\\other\n", BOX_WORK.to_lowercase());
        let manifest = put(&stage, "bin/MvcTestingAppManifest.json", json.as_bytes());
        let coverage = put(&stage, "bin/.msCoverageSourceRootsMapping_App", raw.as_bytes());
        let entries = [entry("bin/MvcTestingAppManifest.json"), entry("bin/.msCoverageSourceRootsMapping_App")];

        assert_eq!(rewritten(&stage, &entries, &trees), Ok(Vec::new()));

        assert_eq!(
            fs::read_to_string(&manifest).expect("the file is there"),
            format!(r#"{{"App":"C:\\src\\app\\src","Lib":"C:\\src\\lib\\src","Work":"{escaped_box}\\other"}}"#),
            "escaped, any case: each tree to its own root, the work folder's other folder left alone"
        );
        assert_eq!(
            fs::read_to_string(&coverage).expect("the file is there"),
            format!("C:\\src\\app\\src;C:\\src\\lib\\tests;{BOX_WORK}\\other\n"),
            "raw, any case"
        );
    }

    #[test]
    fn a_sibling_whose_name_extends_another_s_is_rewritten_to_its_own_root() {
        let stage = scratch("rewrite-prefix");
        let raw = format!("{BOX_WORK}\\yaat-server\\src;{BOX_WORK}\\yaat\\src;{BOX_WORK}\\yaat;{BOX_WORK}\\yaatx\n");
        let escaped_box = BOX_WORK.replace('\\', r"\\");
        let json = format!(r#"{{"Server":"{escaped_box}\\yaat-server","App":"{escaped_box}\\yaat"}}"#);
        let coverage = put(&stage, "bin/.msCoverageSourceRootsMapping_App", raw.as_bytes());
        let manifest = put(&stage, "bin/MvcTestingAppManifest.json", json.as_bytes());
        let entries = [entry("bin/.msCoverageSourceRootsMapping_App"), entry("bin/MvcTestingAppManifest.json")];
        // The shorter name first, so only the match on whole components keeps it off the longer one.
        for trees in [
            vec![
                (format!(r"{BOX_WORK}\yaat"), r"C:\src\yaat".to_owned()),
                (format!(r"{BOX_WORK}\yaat-server"), r"C:\src\yaat-server".to_owned()),
            ],
            vec![
                (format!(r"{BOX_WORK}\yaat-server"), r"C:\src\yaat-server".to_owned()),
                (format!(r"{BOX_WORK}\yaat"), r"C:\src\yaat".to_owned()),
            ],
        ] {
            fs::write(&coverage, &raw).expect("the file can be written");
            fs::write(&manifest, &json).expect("the file can be written");

            assert_eq!(rewritten(&stage, &entries, &trees), Ok(Vec::new()));

            assert_eq!(
                fs::read_to_string(&coverage).expect("the file is there"),
                format!("C:\\src\\yaat-server\\src;C:\\src\\yaat\\src;C:\\src\\yaat;{BOX_WORK}\\yaatx\n"),
                "raw: {trees:?}"
            );
            assert_eq!(
                fs::read_to_string(&manifest).expect("the file is there"),
                r#"{"Server":"C:\\src\\yaat-server","App":"C:\\src\\yaat"}"#,
                "escaped: {trees:?}"
            );
        }
    }

    #[test]
    fn a_utf16_file_to_rewrite_is_rewritten_in_its_own_byte_order_with_its_bom() {
        for (order, encode) in [("LE", utf16_le as fn(&str) -> Vec<u8>), ("BE", utf16_be)] {
            let stage = scratch(&format!("rewrite-utf16-{}", order.to_lowercase()));
            let recorded = format!("{BOX_WORK}\\src;{BOX_WORK}\\tests\n");
            let full = put(&stage, "bin/.msCoverageSourceRootsMapping_App", &encode(&recorded));
            let old = SystemTime::now() - Duration::from_hours(2);
            File::options()
                .write(true)
                .open(&full)
                .and_then(|file| file.set_modified(old))
                .expect("the last write can be set");
            let entries = [entry("bin/.msCoverageSourceRootsMapping_App")];

            assert_eq!(rewritten(&stage, &entries, &one_tree()), Ok(Vec::new()), "{order}");

            let expected = encode(&format!("{PC_ROOT}\\src;{PC_ROOT}\\tests\n"));
            assert_eq!(fs::read(&full).expect("the file is there"), expected, "UTF-16 {order}, its BOM kept");
            let modified = fs::metadata(&full).and_then(|metadata| metadata.modified()).expect("a last write");
            assert_eq!(modified, old, "{order} keeps its last write");
        }
    }

    /// Asserts that the coverage mapping of `bytes`, in a stage of its own named `name`, is skipped as text the install
    /// cannot rewrite, and so is not installed with the box's paths in it.
    fn assert_not_text(name: &str, bytes: &[u8]) {
        let stage = scratch(name);
        put(&stage, "bin/.msCoverageSourceRootsMapping_App", bytes);

        assert_eq!(
            rewritten(&stage, &[entry("bin/.msCoverageSourceRootsMapping_App")], &one_tree()),
            Ok(vec![(
                "bin/.msCoverageSourceRootsMapping_App".to_owned(),
                Skip::Unrewritable(Unrewritable::NotText)
            )])
        );
    }

    #[test]
    fn a_file_to_rewrite_that_is_not_text_is_skipped() {
        assert_not_text("rewrite-not-text", b"\xEF\xBB\xBF\xFF\xFE");
    }

    #[test]
    fn a_utf16_file_of_odd_length_cannot_be_rewritten_and_is_skipped() {
        assert_not_text("rewrite-utf16-odd", b"\xFF\xFEa");
    }

    #[test]
    fn a_utf16_file_with_an_unpaired_surrogate_cannot_be_rewritten_and_is_skipped() {
        assert_not_text("rewrite-utf16-surrogate", b"\xFF\xFE\x00\xD8");
    }

    #[test]
    fn a_utf32_le_file_cannot_be_rewritten_and_is_skipped() {
        // `FF FE 00 00` then `A` as a 32-bit little-endian unit: the mark of a UTF-32 LE file, never read as UTF-16 LE.
        assert_not_text("rewrite-utf32-le", b"\xFF\xFE\x00\x00A\x00\x00\x00");
    }

    #[test]
    fn a_file_to_rewrite_over_16_mib_is_skipped_and_one_of_16_mib_rewritten() {
        let stage = scratch("rewrite-large");
        let full = put(&stage, "bin/MvcTestingAppManifest.json", b"");
        let entries = [entry("bin/MvcTestingAppManifest.json")];
        let sized = |length: u64| {
            File::options()
                .write(true)
                .open(&full)
                .and_then(|file| file.set_len(length))
                .expect("the file can be sized");
        };

        sized(16 * 1024 * 1024 + 1);
        assert_eq!(
            rewritten(&stage, &entries, &one_tree()),
            Ok(vec![(
                "bin/MvcTestingAppManifest.json".to_owned(),
                Skip::Unrewritable(Unrewritable::TooLarge(16 * 1024 * 1024 + 1))
            )])
        );
        sized(16 * 1024 * 1024);
        assert_eq!(rewritten(&stage, &entries, &one_tree()), Ok(Vec::new()), "16 MiB is not over");
    }

    #[test]
    fn an_unrewritable_file_is_said_with_its_size() {
        let installed = Installed {
            count: 0,
            bytes: 0,
            compressed: 0,
            skipped: vec![(
                "bin/big.json".to_owned(),
                Skip::Unrewritable(Unrewritable::TooLarge(16 * 1024 * 1024 + 1)),
            )],
            moved: Vec::new(),
        };

        let line = "gate: remote outputs not fully brought back: bin/big.json cannot be rewritten (16777217 bytes, over 16 MiB)";
        assert_eq!(said(Bringing::Outputs, &installed, 0.0, 0.0).first().map(String::as_str), Some(line));
    }

    /// An install that skipped a file it cannot rewrite is whole, which the marker, `brought_back` and the hash cache
    /// all follow; one in-use skip beside it makes it short again, since a later run finds the holder gone.
    #[test]
    fn an_in_use_skip_beside_an_unrewritable_one_leaves_the_install_incomplete() {
        let mapping = "bin/.msCoverageSourceRootsMapping_App".to_owned();
        let unrewritable = Installed {
            count: 1,
            bytes: 1,
            compressed: 1,
            skipped: vec![(mapping.clone(), Skip::Unrewritable(Unrewritable::NotText))],
            moved: Vec::new(),
        };
        assert!(unrewritable.complete(), "a file it cannot rewrite leaves the install whole");

        let held = Installed {
            count: 1,
            bytes: 1,
            compressed: 1,
            skipped: vec![
                (mapping, Skip::Unrewritable(Unrewritable::NotText)),
                ("bin/held.dll".to_owned(), Skip::InUse),
            ],
            moved: Vec::new(),
        };
        assert!(!held.complete(), "the in-use skip leaves it short of the box's outputs");
    }

    #[test]
    fn the_success_line_rounds_as_powershell_does() {
        let installed = Installed {
            count: 3,
            bytes: 3_145_728,
            compressed: 1_048_576,
            skipped: vec![("bin/held.dll".to_owned(), Skip::InUse), ("bin/kept.dll".to_owned(), Skip::Tracked)],
            moved: Vec::new(),
        };
        let success = "gate: outputs: 3 file(s), 3.0 MB (1.0 MB compressed) in 2.3 s (pulled in 0.5 s, 2.0 MB/s)";
        assert_eq!(
            success_line(Bringing::Outputs, &installed, 2.25, 0.5),
            success,
            "half a tenth rounds away from zero"
        );
        let in_use = "gate: remote outputs not fully brought back: bin/held.dll is in use or read-only";
        let tracked = "gate: remote outputs not fully brought back: bin/kept.dll is tracked by git";
        assert_eq!(
            said(Bringing::Outputs, &installed, 2.25, 0.5),
            [in_use, tracked, success],
            "each skipped file and why, then the success line"
        );
    }

    /// The globs of no `--bring-tracked`.
    fn none_brought() -> Globs {
        Globs::bring_tracked(&[]).expect("no globs can be matched")
    }

    /// A `git ls-files -z -s` listing of `records`, each a mode and a path.
    fn listed(records: &[(&str, &[u8])]) -> Vec<u8> {
        let mut listing = Vec::new();
        for (mode, path) in records {
            listing.extend_from_slice(format!("{mode} {} 0\t", "1".repeat(40)).as_bytes());
            listing.extend_from_slice(path);
            listing.push(0);
        }
        listing
    }

    /// A file's listing of each of `paths`.
    fn files(paths: &[&[u8]]) -> Vec<u8> {
        listed(&paths.iter().map(|path| ("100644", *path)).collect::<Vec<_>>())
    }

    /// The members among `entries` the index `listing` makes tracked, below a worktree `root` and with `bring` the
    /// `--bring-tracked` globs.
    fn tracked_of<'e>(listing: &[u8], root: &Path, entries: &'e [Entry], bring: &Globs) -> HashSet<&'e str> {
        tracked(&Index::of(listing).expect("the listing can be read"), root, entries, bring)
    }

    fn set<'p>(paths: &[&'p str]) -> HashSet<&'p str> {
        paths.iter().copied().collect()
    }

    #[test]
    fn a_member_the_index_lists_is_tracked_whatever_its_case() {
        let root = scratch("tracked-case");
        let entries = [entry("bin/a.dll"), entry("BIN/B.dll"), entry("bin/c.dll")];
        let listing = files(&[b"src/main.rs", b"bin/a.dll", b"bin/b.DLL"]);

        assert_eq!(tracked_of(&listing, &root, &entries, &none_brought()), set(&["bin/a.dll", "BIN/B.dll"]));
        assert_eq!(tracked_of(b"", &root, &entries, &none_brought()), set(&[]), "an empty index");
    }

    #[test]
    fn a_member_under_a_submodule_is_tracked() {
        let root = scratch("tracked-gitlink");
        let entries = [
            entry("lib/sub/bin/a.dll"),
            entry("LIB/SUB/x.dll"),
            entry("lib/sub"),
            entry("lib/subway/a.dll"),
            entry("lib/a.dll"),
        ];
        let listing = listed(&[("160000", b"lib/sub"), ("100644", b"src/main.rs")]);

        assert_eq!(
            tracked_of(&listing, &root, &entries, &none_brought()),
            set(&["lib/sub/bin/a.dll", "LIB/SUB/x.dll", "lib/sub"])
        );
    }

    #[test]
    fn a_member_below_a_folder_holding_its_own_git_is_tracked() {
        let root = scratch("tracked-nested");
        put(&root, ".git/HEAD", b"ref: refs/heads/main");
        put(&root, "vendor/lib/.git", b"gitdir: elsewhere");
        put(&root, "tools/.git/HEAD", b"ref: refs/heads/main");
        let entries = [
            entry("vendor/lib/bin/a.dll"),
            entry("vendor/bin/a.dll"),
            entry("Tools/bin/x.dll"),
            entry("bin/a.dll"),
            entry("missing/bin/a.dll"),
        ];

        assert_eq!(
            tracked_of(b"", &root, &entries, &none_brought()),
            set(&["vendor/lib/bin/a.dll", "Tools/bin/x.dll"]),
            "the worktree's own .git does not count"
        );
    }

    #[test]
    fn an_index_path_that_is_not_utf8_makes_its_folder_tracked() {
        let root = scratch("tracked-not-utf8");
        let entries = [
            entry("bin/\u{FFFD}.dll"),
            entry("BIN/a.dll"),
            entry("bin/sub/a.dll"),
            entry("obj/a.dll"),
            entry("obj/sub/a.dll"),
            entry("a.dll"),
            entry("lib/a.dll"),
        ];

        let file_name = files(&[b"bin/\xFF.dll"]);
        assert_eq!(
            tracked_of(&file_name, &root, &entries, &none_brought()),
            set(&["bin/\u{FFFD}.dll", "BIN/a.dll"]),
            "the members in its folder, none below"
        );
        let folder_name = files(&[b"obj/\xFF/a.dll"]);
        assert_eq!(
            tracked_of(&folder_name, &root, &entries, &none_brought()),
            set(&["obj/a.dll", "obj/sub/a.dll"]),
            "a folder name that is not UTF-8: every member below the folder holding it"
        );
        let at_the_root = files(&[b"\xFF.txt"]);
        assert_eq!(tracked_of(&at_the_root, &root, &entries, &none_brought()), set(&["a.dll"]));
    }

    #[test]
    fn a_listing_record_git_does_not_write_refuses_the_install() {
        assert_eq!(
            Index::of(b"100644 1111 0\tbin/a.dll\0bin/b.dll\0").err(),
            Some("git ls-files -z -s wrote a record that is not '<mode> <object> <stage>\\t<path>': bin/b.dll".to_owned())
        );
    }

    #[test]
    fn a_bring_tracked_glob_installs_the_members_it_matches_and_no_excluded_one() {
        let root = scratch("tracked-bring");
        let listing = files(&[b"bin/a.dll", b"obj/a.dll", b"bin/TestResults/a.trx"]);
        let entries = [entry("bin/a.dll"), entry("obj/a.dll"), entry("bin/TestResults/a.trx")];
        let bin = Globs::bring_tracked(&["BIN/**".to_owned()]).expect("the glob can be matched");
        assert_eq!(
            tracked_of(&listing, &root, &entries, &bin),
            set(&["obj/a.dll", "bin/TestResults/a.trx"]),
            "matched in any case"
        );

        let everything = Globs::bring_tracked(&["**".to_owned()]).expect("the glob can be matched");
        assert_eq!(
            tracked_of(&listing, &root, &entries, &everything),
            set(&["bin/TestResults/a.trx"]),
            "an excluded path is never brought"
        );
    }

    #[test]
    fn a_member_tracked_and_in_use_is_said_once_as_tracked() {
        let entries = [entry("bin/a.dll"), entry("bin/b.dll"), entry("bin/c.dll"), entry("bin/d.dll")];
        let tracked = set(&["bin/c.dll", "bin/b.dll"]);
        let in_use = set(&["bin/b.dll", "bin/d.dll"]);

        assert_eq!(
            reasons(&entries, &tracked, &in_use),
            [
                ("bin/b.dll".to_owned(), Skip::Tracked),
                ("bin/c.dll".to_owned(), Skip::Tracked),
                ("bin/d.dll".to_owned(), Skip::InUse)
            ]
        );
    }

    #[test]
    fn an_index_that_cannot_be_read_whole_refuses_the_install_and_an_interrupt_ends_it() {
        for error in [
            GitError::Failed("git ls-files -z failed in C:\\src\\app (status 128): fatal: bad index".to_owned()),
            GitError::OverCap("git ls-files -z in C:\\src\\app wrote more than 16 MiB".to_owned()),
        ] {
            let why = String::from(match &error {
                GitError::Failed(why) | GitError::OverCap(why) => why.as_str(),
                GitError::Interrupted => "",
            });
            let (end, line) = ending(Bringing::Outputs, unmet_of(error));
            assert!(matches!(end, End::Status(1)), "{end:?}");
            assert_eq!(line, [format!("gate: remote outputs not brought back: {why}")]);
        }
        assert_eq!(unmet_of(GitError::Interrupted), Unmet::Interrupted { done: 0, total: 0 });
        let (end, line) = ending(Bringing::Outputs, unmet_of(GitError::Interrupted));
        assert!(matches!(end, End::Interrupted), "{end:?}");
        let counted = "gate: remote outputs not brought back: 0 of 0 files were installed before the interrupt";
        assert_eq!(line, [counted], "an interrupt before any file moved still closes the install's step");
    }

    /// The reason of a move that failed; else what stopped it, which no failure's reason starts with.
    fn failure(unmoved: Unmoved) -> String {
        match unmoved {
            Unmoved::Failed(reason) => reason,
            other => format!("{other:?}"),
        }
    }

    /// The paths of the files below `root`, `/`-separated and sorted.
    pub(super) fn files_below(root: &Path) -> Vec<String> {
        let found = walk(root, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the folder can be walked");
        found.into_iter().map(|file| file.path).collect()
    }

    #[test]
    fn a_move_that_fails_says_how_many_were_installed_and_keeps_them() {
        let folder = scratch("move-fails");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        for path in ["bin/a.txt", "bin/b.txt", "bin/c.txt"] {
            put(&stage, path, b"box");
        }
        fs::create_dir_all(root.join("bin").join("b.txt")).expect("a folder in the file's place");
        let entries = [entry("bin/a.txt"), entry("bin/b.txt"), entry("bin/c.txt")];

        let unmoved =
            moved((&stage, &root), &this_run(&entries), &Manifest::default(), an_hour_ago(), |_| true).expect_err("b cannot be moved over a folder");

        let reason = failure(unmoved);
        assert!(reason.starts_with("1 of 3 files were installed before bin/b.txt failed: "), "{reason}");
        assert_eq!(fs::read_to_string(root.join("bin").join("a.txt")).expect("a stays"), "box");
        assert!(!root.join("bin").join("c.txt").exists(), "nothing after the failure is moved");
    }

    #[test]
    fn a_move_stops_between_files_once_the_interrupt_is_raised() {
        let folder = scratch("move-interrupted");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"a");
        put(&stage, "bin/b.txt", b"b");
        fs::create_dir_all(&root).expect("the root can be made");
        let entries = [entry("bin/a.txt"), entry("bin/b.txt")];

        let unmoved = moved((&stage, &root), &this_run(&entries), &Manifest::default(), an_hour_ago(), |done| done < 1);

        assert_eq!(unmoved, Err(Unmoved::Interrupted { done: 1 }));
        assert_eq!(files_below(&root), ["bin/a.txt"]);
    }

    #[test]
    fn a_folder_deleted_during_the_moves_is_made_again_for_the_next_file() {
        let folder = scratch("move-folder-deleted");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "fresh/a.txt", b"a");
        put(&stage, "fresh/b.txt", b"b");
        fs::create_dir_all(&root).expect("the root can be made");
        let entries = [entry("fresh/a.txt"), entry("fresh/b.txt")];

        let moved = moved((&stage, &root), &this_run(&entries), &Manifest::default(), an_hour_ago(), |done| {
            if done == 1 {
                fs::remove_dir_all(root.join("fresh")).expect("the folder can be removed with its file");
            }
            true
        })
        .expect("the folder is made again for the next file");

        let paths: Vec<&str> = moved.moved.iter().map(|moved| moved.entry.path.as_str()).collect();
        assert_eq!(paths, ["fresh/a.txt", "fresh/b.txt"], "both files are installed");
        assert_eq!(fs::read_to_string(root.join("fresh").join("b.txt")).expect("b is installed"), "b");
    }

    /// A file the PC deleted with its folder during the moves is not put back when the retry makes the folder again.
    #[test]
    fn a_file_deleted_with_its_folder_is_not_put_back() {
        let folder = scratch("retry-deleted");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "fresh/a.txt", b"box");
        fs::create_dir_all(&root).expect("the root can be made");
        let mut manifest = Manifest::default();
        manifest.insert(
            "fresh/a.txt".to_owned(),
            Held {
                stamp: Stamp { size: 3, modified: 1 },
                sha256: "0".repeat(64),
            },
        );
        let source = super::below(&stage, "fresh/a.txt");
        let target = super::below(&root, "fresh/a.txt");
        let mut moving = Moving {
            stage: &stage,
            root: &root,
            manifest: &manifest,
            accepted: &HashMap::new(),
            checked: HashSet::new(),
        };

        let error = moving
            .retry_missing_folders(&source, &target, &member("fresh/a.txt", b"box"))
            .expect_err("the deleted file is not put back");

        assert!(error.to_string().ends_with("fresh/a.txt was deleted during the run"), "{error}");
        assert!(!target.exists(), "nothing is put back where the PC deleted it");
    }

    /// A file the PC made again with its folder during the moves is not overwritten when the retry makes the folder
    /// again.
    #[test]
    fn a_file_made_again_with_its_folder_is_not_overwritten() {
        let folder = scratch("retry-rebuilt");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "fresh/a.txt", b"box");
        put(&root, "fresh/a.txt", b"pc");
        let manifest = manifest_of(&root, &["fresh/a.txt"]);
        put(&root, "fresh/a.txt", b"new");
        let source = super::below(&stage, "fresh/a.txt");
        let target = super::below(&root, "fresh/a.txt");
        let mut moving = Moving {
            stage: &stage,
            root: &root,
            manifest: &manifest,
            accepted: &HashMap::new(),
            checked: HashSet::new(),
        };

        let placed = moving
            .retry_missing_folders(&source, &target, &member("fresh/a.txt", b"box"))
            .expect("the PC's file is checked");

        assert_eq!(placed, Some(Placed::Changed));
        assert_eq!(fs::read(&target).expect("the PC's file stays"), b"new");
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
    fn a_move_through_a_junction_is_refused() {
        let folder = scratch("move-junction");
        let (stage, root, outside) = (folder.join("stage"), folder.join("root"), folder.join("outside"));
        put(&stage, "bin/a.txt", b"a");
        fs::create_dir_all(&root).expect("the root can be made");
        fs::create_dir_all(&outside).expect("the outside folder can be made");
        junction(&root.join("bin"), &outside);

        let unmoved = moved(
            (&stage, &root),
            &this_run(&[entry("bin/a.txt")]),
            &Manifest::default(),
            an_hour_ago(),
            |_| true,
        )
        .expect_err("the junction is refused");

        let reason = failure(unmoved);
        assert!(reason.starts_with("0 of 1 files were installed before bin/a.txt failed: "), "{reason}");
        assert!(reason.ends_with("is a link or a junction, not a folder"), "{reason}");
        assert_eq!(
            fs::read_dir(&outside).expect("the outside folder").count(),
            0,
            "nothing is moved through it"
        );
    }

    /// Stages `bin/ahead.txt`, last written three hours past this clock, and `bin/behind.txt`, three hours before it,
    /// below `stage`, and makes `root`; the time `behind.txt` was given.
    fn staged_either_side_of_this_clock(stage: &Path, root: &Path) -> SystemTime {
        let ahead = put(stage, "bin/ahead.txt", b"a");
        let behind = put(stage, "bin/behind.txt", b"b");
        fs::create_dir_all(root).expect("the root can be made");
        let past = SystemTime::now() - Duration::from_hours(3);
        for (full, time) in [(&ahead, SystemTime::now() + Duration::from_hours(3)), (&behind, past)] {
            File::options()
                .write(true)
                .open(full)
                .and_then(|file| file.set_modified(time))
                .expect("the last write can be set");
        }
        past
    }

    #[test]
    fn a_box_last_write_either_side_of_this_clock_gives_way_to_the_snapshot_time() {
        let folder = scratch("move-clamp");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        staged_either_side_of_this_clock(&stage, &root);

        let entries = [entry("bin/ahead.txt"), entry("bin/behind.txt")];
        let snapshot = an_hour_ago();
        assert!(moved((&stage, &root), &this_run(&entries), &Manifest::default(), snapshot, |_| true).is_ok());

        assert_eq!(
            modified(&root.join("bin").join("ahead.txt")),
            snapshot,
            "a written box write ahead of this clock"
        );
        assert_eq!(modified(&root.join("bin").join("behind.txt")), snapshot, "a written box write behind it");
    }

    #[test]
    fn a_file_the_run_did_not_write_keeps_its_box_time_clamped_to_the_snapshot_and_now() {
        let folder = scratch("move-unwritten");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        let past = staged_either_side_of_this_clock(&stage, &root);
        let items: Vec<Item> = this_run(&[entry("bin/ahead.txt"), entry("bin/behind.txt")])
            .into_iter()
            .map(|item| Item {
                wrote: Wrote::Earlier,
                ..item
            })
            .collect();

        let snapshot = an_hour_ago();
        assert!(moved((&stage, &root), &items, &Manifest::default(), snapshot, |_| true).is_ok());

        assert_eq!(
            modified(&root.join("bin").join("ahead.txt")),
            snapshot,
            "a box write ahead of this clock gives way to the snapshot time"
        );
        assert_eq!(
            modified(&root.join("bin").join("behind.txt")),
            past,
            "a box write before the snapshot is kept"
        );
    }

    #[test]
    fn a_moved_file_takes_the_snapshot_time_and_an_in_place_one_keeps_its_own() {
        let folder = scratch("move-snapshot");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        let snapshot = an_hour_ago();
        let staged = put(&stage, "bin/a.txt", b"box");
        put(&stage, "bin/b.txt", b"box");
        let in_place = put(&root, "bin/b.txt", b"box");
        for full in [&staged, &in_place] {
            File::options()
                .write(true)
                .open(full)
                .and_then(|file| file.set_modified(snapshot - Duration::from_hours(1)))
                .expect("the last write can be set");
        }
        let kept = modified(&in_place);
        let entries = [entry("bin/a.txt"), member("bin/b.txt", b"box")];

        let moves = moved((&stage, &root), &this_run(&entries), &Manifest::default(), snapshot, |_| true).expect("the files are handled");

        let paths: Vec<&str> = moves.moved.iter().map(|moved| moved.entry.path.as_str()).collect();
        assert_eq!(paths, ["bin/a.txt"], "b is left in place: {moves:?}");
        assert_eq!(
            modified(&root.join("bin").join("a.txt")),
            snapshot,
            "the moved file takes the snapshot time"
        );
        assert_eq!(modified(&in_place), kept, "the file left in place keeps its own");

        put(&stage, "bin/c.txt", b"box");
        let future = SystemTime::now() + Duration::from_hours(3);
        moved((&stage, &root), &this_run(&[entry("bin/c.txt")]), &Manifest::default(), future, |_| true).expect("c is moved");
        let clamped = modified(&root.join("bin").join("c.txt"));
        assert!(clamped < future, "a snapshot time past this clock is clamped to it: {clamped:?}");
        assert!(clamped <= SystemTime::now(), "clamped to this clock: {clamped:?}");
    }

    /// The last write of the file at `full`.
    fn modified(full: &Path) -> SystemTime {
        fs::metadata(full).and_then(|metadata| metadata.modified()).expect("a last write")
    }

    /// A snapshot time an hour ago: long enough before any move that the racy rule keeps a file stamped with it.
    pub(super) fn an_hour_ago() -> SystemTime {
        SystemTime::now() - Duration::from_hours(1)
    }

    /// An install that moved `moved` into place and skipped no file.
    fn installed_of(moved: Vec<Moved>) -> Installed {
        Installed {
            count: moved.len(),
            bytes: 0,
            compressed: 0,
            skipped: Vec::new(),
            moved,
        }
    }

    /// Sets the last write of the file at `full` to `age` before now, so a run takes it as settled.
    fn aged(full: &Path, age: Duration) {
        File::options()
            .write(true)
            .open(full)
            .and_then(|file| file.set_modified(SystemTime::now() - age))
            .expect("the last write can be set");
    }

    /// The hash cache path of a scratch `folder`, as the client names it.
    fn cache_path(folder: &Path) -> PathBuf {
        folder.join("app-1a2b3c4d.outputs-hashes")
    }

    /// The test of the record of the worktree's outputs: it drives the client's own attempt,
    /// which only the `test-seams` feature builds (`Attempt::for_tests` and the local transport).
    #[cfg(feature = "test-seams")]
    pub(in crate::remote::install) mod seams {
        use std::fs::{self, File};
        use std::path::{Path, PathBuf};
        use std::process::Command;
        use std::sync::LazyLock;
        use std::time::{Duration, Instant, SystemTime};

        use gate_router::SendPlan;
        use gate_state::StateRoot;
        use gate_state::v1::{NothingBackRecord, OutputsFrom, OutputsFromRead, Whole, outputs_from_read, write_outputs_from};

        use gate_win32::Interrupt;

        use super::super::{Fetched, INSTALL, installed, installing};
        use super::{
            BOX_WORK, BOX_WRITTEN, HashCache, InstalledRecord, Packer, UNIX_EPOCH, WINDOW_LOG_MAX, an_hour_ago, file_time_now, files_below,
            manifest_hashed, put, scratch, set_written, sha256_of, stamp,
        };
        use crate::outputs::archive::pack;
        use crate::outputs::glob::Globs;
        use crate::outputs::manifest::{Chosen, Held, HeldBy, Manifest, Wrote};
        use crate::outputs::walk::walk;
        use crate::remote::client::{Attempt, End};
        use crate::remote::outputs::{Archive, Cause, Narrowed, from};
        use crate::remote::transport::Local;
        use crate::remote::worktree_lock::tests::{held_elsewhere, lock_name};
        use crate::remote::{RemoteCall, Warmth};

        /// A state root no run here reads: the call below names its own state folder for what it touches.
        pub(in crate::remote::install) static STATE: LazyLock<StateRoot> = LazyLock::new(|| StateRoot::new(r"C:\gate-install-tests", None));

        /// A call running in `root`, its state under `state` and its lines written to `log`.
        pub(in crate::remote::install) fn call_in<'a>(root: &'a str, state: &'a Path, log: &'a Path) -> RemoteCall<'a> {
            RemoteCall {
                commit_stage: false,
                critical: false,
                builder: &crate::test_support::HOST,
                key: "app-1a2b3c4d",
                lane: None,
                session: "0123456789abcdef0123456789abcdef",
                root,
                root_id: crate::route::root_id(root).expect("the worktree's id is read"),
                leaf: "app",
                siblings: Vec::new(),
                repo: "app",
                subfolder: "",
                words: &[],
                outputs: &[],
                outputs_list: None,
                outputs_withheld: false,
                bins_withheld: false,
                given: &[],
                declared_no_outputs: false,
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

        /// The whole set of `builder` in the work folder `folder`, under the PC's list.
        pub(in crate::remote::install) fn whole_set(builder: &str, folder: &str) -> Whole {
            Whole {
                builder: builder.to_owned(),
                folder: folder.to_owned(),
                list: None,
            }
        }

        /// Plants at `path` the record of a worktree whose outputs came back whole from `builder` in the work folder `folder`.
        fn plant_whole(path: &Path, builder: &str, folder: &str) {
            let record = OutputsFrom {
                id: "0".repeat(32),
                whole: Some(whole_set(builder, folder)),
                mixed: Vec::new(),
            };
            write_outputs_from(path, &record).expect("the record can be written");
        }

        /// The builder and work folder whose whole set the record at `path` names, `None` when it names none.
        fn whole_of(path: &Path) -> Option<(String, String)> {
            match outputs_from_read(path) {
                OutputsFromRead::Record(record) => record.whole.map(|whole| (whole.builder, whole.folder)),
                _ => None,
            }
        }

        /// The transport no install here reaches: a local one at a folder that does not exist.
        pub(in crate::remote::install) fn nowhere() -> Local {
            Local::new(r"local:C:\builder", None).expect("a local transport")
        }

        /// A complete install brought the worktree's outputs back whole, so it records the run's builder and
        /// work folder: a later run on another builder then asks for every output that differs
        /// from the PC's.
        #[test]
        fn a_complete_install_records_its_builder() {
            let folder = scratch("record-install");
            let root = folder.join("root");
            fs::create_dir_all(&root).expect("the worktree can be made");
            let source = folder.join("source");
            fs::create_dir_all(&source).expect("the source folder can be made");
            let archive = folder.join("outputs.tar.zst");
            let file = File::create(&archive).expect("the archive can be made");
            pack(file, &source, &[], &HeldBy::new()).expect("an archive of no members is packed");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let key = "app-1a2b3c4d";
            let marker = gate_state::v1::outputs_pending_path(&state, key);
            fs::write(&marker, "").expect("the marker can be written");
            let globs = ["**/bin/**".to_owned()];
            let root = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let call = RemoteCall {
                outputs_list: Some("aa"),
                ..call_in(&root, &state, &log)
            };
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(Path::new(&root), archive);
            let manifest = Manifest::default();
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: r"D:\gate-remote\work\app-1a2b3c4d".to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: SystemTime::now() - Duration::from_hours(1),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };

            from::at_manifest(&mut attempt);

            let (end, complete) = installed(&mut attempt, &fetched);

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert!(complete, "an install that skipped nothing completed");
            assert!(!marker.exists(), "a complete install clears the marker");
            assert_eq!(
                whole_of(&gate_state::v1::outputs_from_path(&state, key)),
                Some(("builder".to_owned(), key.to_owned())),
                "the run's builder and work folder are recorded"
            );
            let OutputsFromRead::Record(record) = outputs_from_read(&gate_state::v1::outputs_from_path(&state, key)) else {
                unreachable!("the record was read just now");
            };
            assert_eq!(record.whole.and_then(|whole| whole.list).as_deref(), Some("aa"), "and the run's own list");
        }

        /// An install that cannot have the worktree's lock in time brings nothing back and says so; the command's status
        /// stands, and the marker makes the next run ask for every output.
        #[test]
        fn an_install_that_cannot_have_the_worktree_in_time_keeps_the_status_and_the_marker() {
            let folder = scratch("install-unlocked");
            let root = folder.join("root");
            fs::create_dir_all(&root).expect("the worktree can be made");
            let source = folder.join("source");
            put(&source, "bin/a.txt", b"box");
            let archive = packed_archive(&folder, &source, "outputs.tar.zst");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let marker = gate_state::v1::outputs_pending_path(&state, "app-1a2b3c4d");
            fs::write(&marker, "").expect("the marker can be written");
            let globs = ["**/bin/**".to_owned()];
            let root_text = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let call = call_in(&root_text, &state, &log);
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(&root, archive);
            let manifest = Manifest::default();
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: BOX_WORK.to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: an_hour_ago(),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };
            let (release, holder) = held_elsewhere(&lock_name(&STATE, &root_text));

            let (end, complete) = installing(&mut attempt, &fetched, Duration::ZERO);

            release.send(()).expect("the other run is still there");
            holder.join().expect("the other run ends");
            let log = fs::read_to_string(&log).expect("the log can be read");
            assert!(matches!(end, End::Status(0)), "the command's status stands: {end:?}");
            assert!(!complete, "nothing came back: {log}");
            let waiting = "gate: remote waiting for the worktree app: another run holds it";
            assert_eq!(log.matches(waiting).count(), 1, "{log}");
            let unbrought = "gate: remote outputs not brought back: another run held the worktree app for more than 0 s";
            assert!(log.contains(unbrought), "{log}");
            assert_eq!(files_below(&root), Vec::<String>::new(), "no file moved: {log}");
            assert!(marker.is_file(), "the marker stays, so the next run is full");
            assert!(!folder.join("stage").exists(), "the stage folder goes: {log}");
        }

        /// The same take that fails, over a PC file that changed since the manifest: the end is the lock's reason, never the
        /// refusal for the changed file, as nothing of the PC's is checked before the lock is had.
        #[test]
        fn an_install_that_cannot_have_the_worktree_in_time_checks_no_pc_file() {
            let folder = scratch("install-unlocked-changed");
            let root = folder.join("root");
            let pc_file = put(&root, "bin/a.txt", b"pc");
            let manifest = manifest_hashed(&root, &["bin/a.txt"]);
            fs::write(&pc_file, "changed since").expect("the PC's file can be changed");
            let source = folder.join("source");
            put(&source, "bin/a.txt", b"box");
            let archive = packed_archive(&folder, &source, "outputs.tar.zst");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let globs = ["**/bin/**".to_owned()];
            let root_text = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let words = RELEASE_BUILD.map(str::to_owned);
            let mut call = call_in(&root_text, &state, &log);
            call.words = &words;
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(&root, archive);
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: None,
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: BOX_WORK.to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: an_hour_ago(),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };
            let (release, holder) = held_elsewhere(&lock_name(&STATE, &root_text));

            let (end, complete) = installing(&mut attempt, &fetched, Duration::ZERO);

            release.send(()).expect("the other run is still there");
            holder.join().expect("the other run ends");
            let log = fs::read_to_string(&log).expect("the log can be read");
            assert!(matches!(end, End::Status(0)), "the command's status stands: {end:?}");
            assert!(!complete, "nothing came back: {log}");
            let reasons: Vec<&str> = log.lines().filter(|line| line.contains("not brought back")).collect();
            let unlocked = "gate: remote outputs not brought back: another run held the worktree app for more than 0 s";
            assert!(reasons.len() == 1 && reasons[0].contains(unlocked), "the lock's reason alone: {log}");
            assert_eq!(fs::read(&pc_file).expect("the PC's file"), b"changed since");
            let record = gate_state::v1::nothing_back_path(&state, "app-1a2b3c4d");
            assert!(!record.exists(), "the run's end writes the record of an install that never had the lock");
        }

        /// The outputs install of a routed run, as a nothing-back case varies it: one file under `bin`, which an earlier
        /// run wrote on the box.
        struct BuildInstalled {
            words: Vec<String>,
            /// Whether the PC's copy of the file is newer than the box's, so the install keeps it and ends incomplete.
            newer_here: bool,
            names_skipped: bool,
            dropped_no_build: bool,
            /// The send of the PC's build that landed, whose words the builder ran.
            landed: Option<SendPlan>,
            standing: Option<NothingBackRecord>,
            /// How the run ended, for the install of a failed, killed or disconnected run's narrowed set.
            failed: Option<Cause>,
        }

        impl BuildInstalled {
            /// A complete install of the run of `words`, over no record.
            fn of(words: &[&str]) -> BuildInstalled {
                BuildInstalled {
                    words: words.iter().map(|&word| word.to_owned()).collect(),
                    newer_here: false,
                    names_skipped: false,
                    dropped_no_build: false,
                    landed: None,
                    standing: None,
                    failed: None,
                }
            }

            /// Whether the install was complete, and the worktree's nothing-back record as [`installing`] returns, in the
            /// scratch folder `name`.
            fn left(&self, name: &str) -> (bool, Option<NothingBackRecord>) {
                let folder = scratch(name);
                let root = folder.join("root");
                let pc_file = put(&root, "bin/a.txt", b"pc");
                let written = if self.newer_here { BOX_WRITTEN + 100 } else { BOX_WRITTEN - 100 };
                set_written(&pc_file, UNIX_EPOCH + Duration::from_secs(written));
                let manifest = manifest_hashed(&root, &["bin/a.txt"]);
                let archive = folder.join("outputs.tar.zst");
                let mut packer = Packer::new(File::create(&archive).expect("the archive can be made"), WINDOW_LOG_MAX).expect("a packer");
                packer
                    .add("bin/a.txt", 3, BOX_WRITTEN, &b"box"[..], Wrote::Earlier)
                    .expect("the file packs");
                packer.finish().expect("the archive ends");
                let state = folder.join("state");
                fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
                let key = "app-1a2b3c4d";
                // A record made before the PC's file was written, which lacks it: the file counts as written here since.
                InstalledRecord::new(1).save(&gate_state::v1::outputs_installed_path(&state, key));
                let path = gate_state::v1::nothing_back_path(&state, key);
                if let Some(standing) = &self.standing {
                    gate_state::v1::write_nothing_back(&path, standing).expect("the standing record can be written");
                }
                let globs = ["**/bin/**".to_owned()];
                let root_text = root.to_string_lossy().into_owned();
                let log = folder.join("out.log");
                let mut call = call_in(&root_text, &state, &log);
                call.words = &self.words;
                call.dropped_no_build = self.dropped_no_build;
                call.send = self.landed.as_ref();
                let transport = nowhere();
                let mut attempt = Attempt::for_tests(&call, &transport);
                let held = Archive::new(&root, archive);
                let narrowed = Globs::new(&globs).expect("the globs are well formed");
                let fetched = Fetched {
                    archive: &held,
                    stage: folder.join("stage"),
                    marker: None,
                    manifest: &manifest,
                    globs: &globs,
                    count: Some(1),
                    main_tree: BOX_WORK.to_owned(),
                    sibling_trees: Vec::new(),
                    started: Instant::now(),
                    snapshot: an_hour_ago(),
                    pulled: Duration::ZERO,
                    reports: self.failed.map(|cause| (&narrowed, Narrowed::Outputs, cause)),
                    names_skipped: self.names_skipped,
                };

                let (end, complete) = installing(&mut attempt, &fetched, Duration::from_mins(1));

                assert!(matches!(end, End::Status(0)), "{name}: {end:?}");
                let record = path
                    .exists()
                    .then(|| gate_state::v1::nothing_back_record(&fs::read(&path).expect("the record reads")).expect("a record"));
                (complete, record)
            }
        }

        /// The record of the builder `host` whose build set the configuration `Release`.
        fn release_record(host: &str) -> NothingBackRecord {
            NothingBackRecord {
                host: host.to_owned(),
                configuration: Some("Release".to_owned()),
                ..NothingBackRecord::default()
            }
        }

        /// The plan of a send of the PC's Release build, whose words keep `--no-build`.
        pub(in crate::remote::install) fn landed_send() -> SendPlan {
            SendPlan {
                words: ["dotnet", "test", "-c", "Release", "--no-build"].map(str::to_owned).to_vec(),
                bin: "bin/Release".to_owned(),
                built_here: false,
                project_key: String::new(),
            }
        }

        const RELEASE_BUILD: [&str; 4] = ["dotnet", "build", "-c", "Release"];

        #[test]
        fn an_outputs_install_of_a_build_that_ends_short_has_left_the_nothing_back_record() {
            let short = BuildInstalled {
                newer_here: true,
                ..BuildInstalled::of(&RELEASE_BUILD)
            };
            assert_eq!(
                short.left("record-short"),
                (false, Some(release_record("builder"))),
                "a newer PC file was kept"
            );

            let whole = BuildInstalled::of(&RELEASE_BUILD);
            assert_eq!(whole.left("record-whole"), (true, None), "everything came back");

            let skipped = BuildInstalled {
                names_skipped: true,
                ..BuildInstalled::of(&RELEASE_BUILD)
            };
            assert_eq!(
                skipped.left("record-names"),
                (true, Some(release_record("builder"))),
                "the box skipped names"
            );
        }

        #[test]
        fn an_outputs_install_of_a_dropped_no_build_has_left_the_record_of_its_own_build() {
            let dropped = |standing| BuildInstalled {
                newer_here: true,
                dropped_no_build: true,
                standing,
                ..BuildInstalled::of(&["dotnet", "test", "-c", "Release"])
            };

            let written = dropped(None).left("record-dropped");
            assert_eq!(written, (false, Some(release_record("builder"))), "none stood");
            let over = dropped(Some(release_record("mac-1"))).left("record-dropped-standing");
            assert_eq!(over, (false, Some(release_record("builder"))), "over one of the same configuration");
        }

        /// A run whose send of the PC's build landed ran `--no-build`, though its call's own words lack it.
        #[test]
        fn an_outputs_install_of_a_command_that_built_nothing_leaves_no_record() {
            let other = BuildInstalled {
                newer_here: true,
                ..BuildInstalled::of(&["tool", "-c", "Release"])
            };
            assert_eq!(other.left("record-no-dotnet"), (false, None), "no dotnet command");

            let landed = BuildInstalled {
                newer_here: true,
                landed: Some(landed_send()),
                ..BuildInstalled::of(&["dotnet", "test", "-c", "Release"])
            };
            assert_eq!(landed.left("record-landed"), (false, None), "the builder kept --no-build");
        }

        /// A failed run's failure output globs may name a bin folder, so its install, complete or not, leaves the PC's build
        /// mixed as a short one of a passing run does.
        #[test]
        fn an_install_of_a_failed_build_s_narrowed_set_has_left_the_nothing_back_record() {
            for (at, cause) in [Cause::Failed, Cause::Killed, Cause::Disconnected].into_iter().enumerate() {
                let failed = BuildInstalled {
                    failed: Some(cause),
                    ..BuildInstalled::of(&["dotnet", "test", "-c", "Release"])
                };
                assert_eq!(
                    failed.left(&format!("record-failed-{at}")),
                    (true, Some(release_record("builder"))),
                    "{cause:?}"
                );
            }

            let dropped = |standing| BuildInstalled {
                failed: Some(Cause::Failed),
                dropped_no_build: true,
                standing,
                ..BuildInstalled::of(&["dotnet", "test", "-c", "Release"])
            };
            let written = dropped(None).left("record-failed-dropped");
            assert_eq!(written, (true, Some(release_record("builder"))), "none stood");
            let over = dropped(Some(release_record("mac-1"))).left("record-failed-dropped-standing");
            assert_eq!(over, (true, Some(release_record("builder"))), "over one of the same configuration");
        }

        #[test]
        fn an_install_of_a_failed_command_that_built_nothing_leaves_no_record() {
            let other = BuildInstalled {
                failed: Some(Cause::Failed),
                ..BuildInstalled::of(&["tool", "-c", "Release"])
            };
            assert_eq!(other.left("record-failed-no-dotnet"), (true, None), "no dotnet command");

            let landed = BuildInstalled {
                failed: Some(Cause::Failed),
                landed: Some(landed_send()),
                ..BuildInstalled::of(&["dotnet", "test", "-c", "Release"])
            };
            assert_eq!(landed.left("record-failed-landed"), (true, None), "the builder kept --no-build");
        }

        /// The file of content roots the root-recording cases install.
        const ROOTS: &str = "bin/MvcTestingAppManifest.json";

        /// What an install did with a [`ROOTS`] the run did not write, whose PC copy is newer than the box's.
        struct RootsInstalled {
            end: End,
            complete: bool,
            marked: bool,
            log: String,
            /// The PC's file after the install, and its last write.
            text: String,
            written: SystemTime,
        }

        /// The text of a file of content roots recording `root`, as the test host writes it.
        fn roots_text(root: &str) -> String {
            format!(r#"{{"App":"{}"}}"#, root.replace('\\', r"\\"))
        }

        /// The install, in the scratch folder `name`, of a [`ROOTS`] recording the box's work folder that an earlier run wrote
        /// there, over the PC's, which records what `recorded` makes of the worktree's root and was last written later.
        fn roots_installed(name: &str, recorded: impl Fn(&str) -> String) -> RootsInstalled {
            let folder = scratch(name);
            let root = folder.join("root");
            fs::create_dir_all(&root).expect("the worktree can be made");
            let root_text = root.to_string_lossy().into_owned();
            let pc_file = put(&root, ROOTS, roots_text(&recorded(&root_text)).as_bytes());
            let later = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN + 100);
            set_written(&pc_file, later);
            let manifest = manifest_hashed(&root, &[ROOTS]);
            let archive = folder.join("outputs.tar.zst");
            let box_text = roots_text(BOX_WORK);
            let mut packer = Packer::new(File::create(&archive).expect("the archive can be made"), WINDOW_LOG_MAX).expect("a packer");
            let size = u64::try_from(box_text.len()).expect("the size fits");
            packer
                .add(ROOTS, size, BOX_WRITTEN, box_text.as_bytes(), Wrote::Earlier)
                .expect("the file packs");
            packer.finish().expect("the archive ends");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let key = "app-1a2b3c4d";
            // A record made before the PC's file was written, which lacks it: the file counts as written here since.
            InstalledRecord::new(1).save(&gate_state::v1::outputs_installed_path(&state, key));
            let marker = gate_state::v1::outputs_pending_path(&state, key);
            fs::write(&marker, "").expect("the marker can be written");
            let globs = ["**/bin/**".to_owned()];
            let log = folder.join("out.log");
            let call = call_in(&root_text, &state, &log);
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(&root, archive);
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: BOX_WORK.to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: an_hour_ago(),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };

            from::at_manifest(&mut attempt);
            let (end, complete) = installed(&mut attempt, &fetched);

            RootsInstalled {
                end,
                complete,
                marked: marker.exists(),
                log: fs::read_to_string(&log).expect("the log can be read"),
                text: fs::read_to_string(&pc_file).expect("the PC's file can be read"),
                written: super::modified(&pc_file),
            }
        }

        /// A PC file that records this PC's root and otherwise reads as the box's is what the install would write, so a
        /// later last write of it neither keeps it as newer nor leaves the install short.
        #[test]
        fn a_root_recording_file_whose_rewritten_text_matches_is_in_place() {
            let done = roots_installed("roots-match", str::to_owned);

            assert!(matches!(done.end, End::Status(0)), "{:?}", done.end);
            assert!(!done.log.contains("newer here"), "{}", done.log);
            assert!(done.complete, "the file is in place: {}", done.log);
            assert!(!done.marked, "a complete install clears the marker");
            let later = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN + 100);
            assert_eq!(done.written, later, "the file is not moved");
        }

        #[test]
        fn a_newer_root_recording_file_whose_rewritten_text_differs_is_kept() {
            let done = roots_installed("roots-differ", |root| format!(r"{root}\other"));

            assert!(matches!(done.end, End::Status(0)), "{:?}", done.end);
            let kept = format!("gate: outputs: kept {ROOTS}, newer here than the builder's copy");
            assert!(done.log.contains(&kept), "{}", done.log);
            assert!(!done.complete && done.marked, "a kept file leaves the install short: {}", done.log);
            assert!(done.text.contains("other"), "the PC's file is kept: {}", done.text);
        }

        /// Runs `git` in `folder` with `words`: a test's own repository, made and added to itself.
        #[expect(clippy::disallowed_methods, reason = "a test's own git calls take no spawn lock")]
        fn git_in(folder: &Path, words: &[&str]) {
            let made = Command::new("git").arg("-C").arg(folder).args(words).output().expect("git runs");
            assert!(made.status.success(), "git {words:?} succeeds: {made:?}");
        }

        /// An install that skipped a file git tracks is incomplete, so it records no builder: the record stays as it
        /// was, and the marker stays too, so the next run asks for every output that differs.
        #[test]
        fn an_incomplete_install_leaves_the_record() {
            let folder = scratch("record-incomplete");
            let root = folder.join("root");
            fs::create_dir_all(root.join("bin")).expect("the worktree can be made");
            git_in(&root, &["init", "--quiet"]);
            fs::write(root.join("bin").join("a.txt"), "pc").expect("the file can be written");
            git_in(&root, &["add", "bin/a.txt"]);
            // A clean of a build's folder leaves the tracked file out of the PC's tree while the index still names it, as
            // a build of this worktree would: the manifest holds none, and the install finds it git tracks.
            fs::remove_file(root.join("bin").join("a.txt")).expect("the file can be removed");
            let source = folder.join("source");
            put(&source, "bin/a.txt", b"box");
            let archive = folder.join("outputs.tar.zst");
            let file = File::create(&archive).expect("the archive can be made");
            let found = walk(&source, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the source is walked");
            let chosen: Vec<Chosen<'_>> = found.iter().map(|file| Chosen::new(file, Wrote::ThisRun)).collect();
            pack(file, &source, &chosen, &HeldBy::new()).expect("the archive is packed");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let key = "app-1a2b3c4d";
            let marker = gate_state::v1::outputs_pending_path(&state, key);
            fs::write(&marker, "").expect("the marker can be written");
            let record = gate_state::v1::outputs_from_path(&state, key);
            plant_whole(&record, "mac-1", key);
            let globs = ["**/bin/**".to_owned()];
            let root = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let call = call_in(&root, &state, &log);
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(Path::new(&root), archive);
            let manifest = Manifest::default();
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: r"D:\gate-remote\work\app-1a2b3c4d".to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: SystemTime::now() - Duration::from_hours(1),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };

            from::at_manifest(&mut attempt);
            let (end, complete) = installed(&mut attempt, &fetched);

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert!(!complete, "a file git tracks skipped leaves the install incomplete");
            assert_eq!(
                whole_of(&record),
                Some(("mac-1".to_owned(), key.to_owned())),
                "an incomplete install records no builder"
            );
            assert!(marker.is_file(), "the marker stays, so the next run is full");
        }

        /// Saves a hash cache at `hashes` holding one settled entry per path of `paths`, returning the entries saved.
        fn plant_cache(folder: &Path, hashes: &Path, paths: &[&str]) -> Vec<Held> {
            let aged = put(folder, "aged.bin", b"old");
            File::options()
                .write(true)
                .open(&aged)
                .and_then(|file| file.set_modified(an_hour_ago()))
                .expect("the last write can be set");
            let stamp = stamp(&aged);
            let entries: Vec<Held> = paths
                .iter()
                .map(|path| Held {
                    stamp,
                    sha256: sha256_of(path.as_bytes()).expect("the path hashes").0,
                })
                .collect();
            let mut cache = HashCache::default();
            for (path, held) in paths.iter().zip(&entries) {
                cache.keep(path, held.stamp, &held.sha256, file_time_now());
            }
            cache.save(hashes);
            entries
        }

        /// An archive at `folder/save_as` of every file below `source`, each a member the run wrote.
        pub(in crate::remote::install) fn packed_archive(folder: &Path, source: &Path, save_as: &str) -> PathBuf {
            let archive = folder.join(save_as);
            let file = File::create(&archive).expect("the archive can be made");
            let found = walk(source, &Globs::new(&["**".to_owned(), "**/TestResults/**".to_owned()]).expect("globs")).expect("the source is walked");
            let chosen: Vec<Chosen<'_>> = found.iter().map(|file| Chosen::new(file, Wrote::ThisRun)).collect();
            pack(file, source, &chosen, &HeldBy::new()).expect("the archive is packed");
            archive
        }

        /// An incomplete install saves no new hash, and the moved file's entry was dropped from the cache before the
        /// move: the skipped file's entry and one path the archive lacks stay as they were.
        #[test]
        fn an_incomplete_install_drops_the_hashes_of_the_files_it_moved() {
            let folder = scratch("cache-incomplete-drops");
            let root = folder.join("root");
            fs::create_dir_all(root.join("bin")).expect("the worktree can be made");
            git_in(&root, &["init", "--quiet"]);
            fs::write(root.join("bin").join("tracked.txt"), "pc").expect("the file can be written");
            git_in(&root, &["add", "bin/tracked.txt"]);
            fs::remove_file(root.join("bin").join("tracked.txt")).expect("the file can be removed");
            let source = folder.join("source");
            put(&source, "bin/tracked.txt", b"box");
            put(&source, "bin/moved.txt", b"box");
            let archive = packed_archive(&folder, &source, "outputs.tar.zst");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let key = "app-1a2b3c4d";
            let marker = gate_state::v1::outputs_pending_path(&state, key);
            fs::write(&marker, "").expect("the marker can be written");
            let hashes = gate_state::v1::outputs_hashes_path(&state, None, key);
            let planted = plant_cache(&folder, &hashes, &["bin/moved.txt", "bin/tracked.txt", "bin/elsewhere.txt"]);
            let globs = ["**/bin/**".to_owned()];
            let root = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let call = call_in(&root, &state, &log);
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(Path::new(&root), archive);
            let manifest = Manifest::default();
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(2),
                main_tree: r"D:\gate-remote\work\app-1a2b3c4d".to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: SystemTime::now() - Duration::from_hours(1),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };

            let (end, complete) = installed(&mut attempt, &fetched);

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert!(!complete, "a file git tracks skipped leaves the install incomplete");
            let cache = HashCache::load(&hashes).expect("the cache can be read");
            assert_eq!(cache.held("bin/moved.txt"), None, "the moved file's old hash is dropped: {cache:?}");
            assert_eq!(
                cache.held("bin/tracked.txt"),
                Some(&planted[1]),
                "the skipped file's hash stays: {cache:?}"
            );
            assert_eq!(
                cache.held("bin/elsewhere.txt"),
                Some(&planted[2]),
                "a path the archive lacks stays: {cache:?}"
            );
        }

        /// An install interrupted after its first move dropped the entries of every file it was to move before the
        /// first move, so no old hash outlives a file the interrupt kept back.
        #[test]
        fn an_interrupted_install_leaves_no_hash_of_a_file_it_was_to_move() {
            let folder = scratch("cache-interrupted-drops");
            let root = folder.join("root");
            fs::create_dir_all(&root).expect("the worktree can be made");
            git_in(&root, &["init", "--quiet"]);
            let source = folder.join("source");
            put(&source, "bin/a.txt", b"a");
            put(&source, "bin/b.txt", b"b");
            let archive = packed_archive(&folder, &source, "outputs.tar.zst");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let key = "app-1a2b3c4d";
            let marker = gate_state::v1::outputs_pending_path(&state, key);
            fs::write(&marker, "").expect("the marker can be written");
            let hashes = gate_state::v1::outputs_hashes_path(&state, None, key);
            let planted = plant_cache(&folder, &hashes, &["bin/a.txt", "bin/b.txt", "bin/kept.txt"]);
            let globs = ["**/bin/**".to_owned()];
            let root = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let call = RemoteCall {
                interrupt: Some(Interrupt::install().expect("the console handler is installed")),
                ..call_in(&root, &state, &log)
            };
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            attempt.interrupt_at = Some(INSTALL);
            let held = Archive::new(Path::new(&root), archive);
            let manifest = Manifest::default();
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(2),
                main_tree: r"D:\gate-remote\work\app-1a2b3c4d".to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: SystemTime::now() - Duration::from_hours(1),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };

            let (end, complete) = installed(&mut attempt, &fetched);

            assert!(matches!(end, End::Interrupted), "{end:?}");
            assert!(!complete, "an interrupted install is not complete");
            let root = Path::new(&root);
            assert_eq!(files_below(root).len(), 1, "the interrupt let one file move: {end:?}");
            let cache = HashCache::load(&hashes).expect("the cache can be read");
            assert_eq!(cache.held("bin/a.txt"), None, "no hash of a file it was to move: {cache:?}");
            assert_eq!(cache.held("bin/b.txt"), None, "no hash of a file it was to move: {cache:?}");
            assert_eq!(cache.held("bin/kept.txt"), Some(&planted[2]), "a path the archive lacks stays: {cache:?}");
        }

        /// An install of a failed run's reports is complete but brings no outputs back, so it records no builder: the
        /// record stays as it was, and the marker stays too.
        #[test]
        fn a_reports_install_leaves_the_record() {
            let folder = scratch("record-reports");
            let root = folder.join("root");
            fs::create_dir_all(&root).expect("the worktree can be made");
            let source = folder.join("source");
            fs::create_dir_all(&source).expect("the source folder can be made");
            let archive = folder.join("outputs.tar.zst");
            let file = File::create(&archive).expect("the archive can be made");
            pack(file, &source, &[], &HeldBy::new()).expect("an archive of no members is packed");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let key = "app-1a2b3c4d";
            let marker = gate_state::v1::outputs_pending_path(&state, key);
            fs::write(&marker, "").expect("the marker can be written");
            let record = gate_state::v1::outputs_from_path(&state, key);
            plant_whole(&record, "mac-1", key);
            let globs = ["**/bin/**".to_owned()];
            let narrowed = Globs::new(&globs).expect("the globs are well formed");
            let root = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let call = call_in(&root, &state, &log);
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(Path::new(&root), archive);
            let manifest = Manifest::default();
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: r"D:\gate-remote\work\app-1a2b3c4d".to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: SystemTime::now() - Duration::from_hours(1),
                pulled: Duration::ZERO,
                reports: Some((&narrowed, Narrowed::TestReports, Cause::Failed)),
                names_skipped: false,
            };

            from::at_manifest(&mut attempt);
            let (end, complete) = installed(&mut attempt, &fetched);

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert!(complete, "a reports install of no members skipped nothing");
            assert_eq!(
                whole_of(&record),
                Some(("mac-1".to_owned(), key.to_owned())),
                "a failed run's reports record no builder"
            );
            assert!(marker.is_file(), "the marker stays, as a failed run's reports never clear it");
        }

        /// A record the gate cannot write is said, and its marker is left: a complete install that cannot record its
        /// builder still makes the next run ask for every output that differs.
        #[test]
        fn a_complete_install_whose_record_cannot_be_written_keeps_the_marker() {
            let folder = scratch("record-unwritable-install");
            let root = folder.join("root");
            fs::create_dir_all(&root).expect("the worktree can be made");
            let source = folder.join("source");
            fs::create_dir_all(&source).expect("the source folder can be made");
            let archive = folder.join("outputs.tar.zst");
            let file = File::create(&archive).expect("the archive can be made");
            pack(file, &source, &[], &HeldBy::new()).expect("an archive of no members is packed");
            let state = folder.join("state");
            fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
            let key = "app-1a2b3c4d";
            let marker = gate_state::v1::outputs_pending_path(&state, key);
            fs::write(&marker, "").expect("the marker can be written");
            // A folder where the record belongs, which the write's move over it cannot replace.
            let record = gate_state::v1::outputs_from_path(&state, key);
            fs::create_dir(&record).expect("the folder can be made");
            let globs = ["**/bin/**".to_owned()];
            let root = root.to_string_lossy().into_owned();
            let log = folder.join("out.log");
            let call = call_in(&root, &state, &log);
            let transport = nowhere();
            let mut attempt = Attempt::for_tests(&call, &transport);
            let held = Archive::new(Path::new(&root), archive);
            let manifest = Manifest::default();
            let fetched = Fetched {
                archive: &held,
                stage: folder.join("stage"),
                marker: Some(marker.as_path()),
                manifest: &manifest,
                globs: &globs,
                count: Some(1),
                main_tree: r"D:\gate-remote\work\app-1a2b3c4d".to_owned(),
                sibling_trees: Vec::new(),
                started: Instant::now(),
                snapshot: SystemTime::now() - Duration::from_hours(1),
                pulled: Duration::ZERO,
                reports: None,
                names_skipped: false,
            };

            from::at_manifest(&mut attempt);
            let (end, complete) = installed(&mut attempt, &fetched);

            assert!(matches!(end, End::Status(0)), "{end:?}");
            assert!(complete, "an install that skipped nothing completed");
            assert!(marker.is_file(), "a record the gate cannot write leaves the marker");
            assert!(record.is_dir(), "the record's place holds the folder that was there");
        }
    }

    #[test]
    fn a_moved_file_is_returned_with_its_installed_stamp() {
        let folder = scratch("moved-stamp");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        aged(&put(&stage, "bin/a.txt", b"box"), Duration::from_hours(2));
        fs::create_dir_all(&root).expect("the root can be made");

        let moved = moved(
            (&stage, &root),
            &this_run(&[entry("bin/a.txt")]),
            &Manifest::default(),
            an_hour_ago(),
            |_| true,
        )
        .expect("the file is moved")
        .moved;

        assert_eq!(moved.len(), 1, "{moved:?}");
        assert_eq!(moved[0].entry.path, "bin/a.txt");
        assert_eq!(
            moved[0].stamp,
            Some(stamp(&root.join("bin").join("a.txt"))),
            "the stamp the installed file has"
        );
    }

    #[test]
    fn a_file_clamped_to_now_is_not_cached() {
        let folder = scratch("cache-clamped");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/ahead.txt", b"a");
        put(&stage, "bin/behind.txt", b"b");
        fs::create_dir_all(&root).expect("the root can be made");
        let before = file_time_now();
        let future = SystemTime::now() + Duration::from_hours(3);
        let mut moved_files = moved(
            (&stage, &root),
            &this_run(&[entry("bin/ahead.txt")]),
            &Manifest::default(),
            future,
            |_| true,
        )
        .expect("the file of a snapshot time ahead is moved")
        .moved;
        let behind = moved(
            (&stage, &root),
            &this_run(&[entry("bin/behind.txt")]),
            &Manifest::default(),
            an_hour_ago(),
            |_| true,
        )
        .expect("the file of a snapshot time behind is moved");
        moved_files.extend(behind.moved);
        let moved = moved_files;
        let clamped = moved
            .iter()
            .find(|file| file.entry.path == "bin/ahead.txt")
            .and_then(|file| file.stamp)
            .expect("the clamped file's stamp is read");
        assert!(
            clamped.modified >= before,
            "clamped to this clock as the moves began: {clamped:?}, {before}"
        );
        assert!(clamped.modified <= file_time_now(), "not left at the time ahead: {clamped:?}");
        // The install takes the time its moves begin at after the files are stamped. The clamp itself is the earliest that
        // can be, so the case does not turn on how long this test took to get here.
        let started = clamped.modified;
        let path = cache_path(&folder);

        cached(&path, &installed_of(moved), started);

        let cache = HashCache::load(&path).expect("the install saves the cache");
        assert!(cache.held("bin/behind.txt").is_some(), "a file written long before the moves is kept");
        assert_eq!(cache.held("bin/ahead.txt"), None, "a file clamped to this clock is not kept");
    }

    #[test]
    fn a_rewritten_member_is_not_cached() {
        let folder = scratch("cache-rewritten");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        let paths = [
            "bin/MvcTestingAppManifest.json",
            "bin/.msCoverageSourceRootsMapping_App",
            "bin/app.deps.json",
        ];
        for path in paths {
            aged(&put(&stage, path, b"text"), Duration::from_hours(2));
        }
        fs::create_dir_all(&root).expect("the root can be made");
        let entries: Vec<Entry> = paths.iter().map(|path| entry(path)).collect();
        let moved = moved((&stage, &root), &this_run(&entries), &Manifest::default(), an_hour_ago(), |_| true)
            .expect("every file is moved")
            .moved;
        let path = cache_path(&folder);

        cached(&path, &installed_of(moved), file_time_now());

        let cache = HashCache::load(&path).expect("the install saves the cache");
        for rewritten in ["bin/MvcTestingAppManifest.json", "bin/.msCoverageSourceRootsMapping_App"] {
            assert_eq!(cache.held(rewritten), None, "a file the install rewrites is not cached");
        }
        assert!(cache.held("bin/app.deps.json").is_some(), "a file it leaves alone is cached");
    }

    #[test]
    fn a_partial_install_writes_no_cache_entry() {
        let folder = scratch("cache-partial");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        aged(&put(&stage, "bin/a.txt", b"a"), Duration::from_hours(2));
        fs::create_dir_all(&root).expect("the root can be made");
        let moved = moved(
            (&stage, &root),
            &this_run(&[entry("bin/a.txt")]),
            &Manifest::default(),
            an_hour_ago(),
            |_| true,
        )
        .expect("the file is moved")
        .moved;
        let mut installed = installed_of(moved);
        installed.skipped = vec![("bin/held.dll".to_owned(), Skip::InUse)];
        let path = cache_path(&folder);

        cached(&path, &installed, file_time_now());

        assert!(!path.exists(), "an install that skipped a file keeps no hash");
    }

    /// The staged file is held, sharing only its deletion, so it moves with its handle open and no one may open it for
    /// writing after: only a last write set on the stage, before the move, can succeed.
    #[test]
    fn the_snapshot_time_is_set_in_the_stage_never_on_the_target() {
        let folder = scratch("move-clamp-staged");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        let staged = put(&stage, "bin/ahead.txt", b"a");
        fs::create_dir_all(&root).expect("the root can be made");
        File::options()
            .write(true)
            .open(&staged)
            .and_then(|file| file.set_modified(SystemTime::now() + Duration::from_hours(3)))
            .expect("the last write can be set");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_DELETE)
            .open(&staged)
            .expect("the file can be held");

        let snapshot = an_hour_ago();
        let result = moved(
            (&stage, &root),
            &this_run(&[entry("bin/ahead.txt")]),
            &Manifest::default(),
            snapshot,
            |_| true,
        );
        drop(held);

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(modified(&root.join("bin").join("ahead.txt")), snapshot, "the snapshot time");
    }

    #[test]
    fn a_pc_file_changed_after_the_checks_is_refused_just_before_its_move() {
        let folder = scratch("move-changed");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"box");
        put(&stage, "bin/b.txt", b"box");
        let pc = put(&root, "bin/b.txt", b"pc");
        let manifest = manifest_of(&root, &["bin/b.txt"]);
        let entries = [entry("bin/a.txt"), entry("bin/b.txt")];

        let unmoved = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |done| {
            if done == 1 {
                fs::write(&pc, b"edited after the checks").expect("the file can be written");
            }
            true
        });

        let reason = "1 of 2 files were installed before bin/b.txt failed: bin/b.txt changed during the run";
        assert_eq!(unmoved, Err(Unmoved::Failed(reason.to_owned())));
        assert_eq!(fs::read_to_string(&pc).expect("b stays"), "edited after the checks");
        assert_eq!(fs::read_to_string(root.join("bin").join("a.txt")).expect("a is moved"), "box");
    }

    #[test]
    fn a_pc_file_changed_before_the_first_move_ends_like_one_the_checks_found() {
        let folder = scratch("move-changed-first");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"box");
        let pc = put(&root, "bin/a.txt", b"pc");
        let manifest = manifest_of(&root, &["bin/a.txt"]);
        let entries = [entry("bin/a.txt")];

        let unmoved = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |done| {
            if done == 0 {
                fs::write(&pc, b"edited after the checks").expect("the file can be written");
            }
            true
        });

        assert_eq!(unmoved, Err(Unmoved::PcChanged("bin/a.txt changed during the run".to_owned())));
        assert_eq!(fs::read_to_string(&pc).expect("a stays"), "edited after the checks");
    }

    #[test]
    fn a_pc_file_changed_after_only_in_place_members_ends_like_one_the_checks_found() {
        let folder = scratch("move-changed-after-in-place");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/.msCoverageSourceRootsMapping_X", b"box");
        put(&stage, "bin/b.txt", b"box");
        let roots = put(&root, "bin/.msCoverageSourceRootsMapping_X", b"pc");
        let pc = put(&root, "bin/b.txt", b"pc");
        let manifest = manifest_of(&root, &["bin/.msCoverageSourceRootsMapping_X", "bin/b.txt"]);
        fs::write(&roots, b"the PC writer's roots").expect("the file can be written");
        let entries = [member("bin/.msCoverageSourceRootsMapping_X", b"box"), entry("bin/b.txt")];

        let unmoved = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |done| {
            if done == 1 {
                fs::write(&pc, b"edited after the checks").expect("the file can be written");
            }
            true
        });

        assert_eq!(unmoved, Err(Unmoved::PcChanged("bin/b.txt changed during the run".to_owned())));
        assert_eq!(fs::read_to_string(&pc).expect("b stays"), "edited after the checks");
    }

    #[test]
    fn a_pc_file_rewritten_with_the_member_s_bytes_after_the_checks_is_left_in_place() {
        let folder = scratch("move-same-bytes");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"box");
        let staged = put(&stage, "bin/b.txt", b"box");
        let pc = put(&root, "bin/b.txt", b"pc");
        let manifest = manifest_of(&root, &["bin/b.txt"]);
        let entries = [entry("bin/a.txt"), member("bin/b.txt", b"box")];

        let installed = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |done| {
            if done == 1 {
                fs::write(&pc, b"box").expect("the file can be written");
            }
            true
        });

        let paths: Vec<&str> = installed
            .as_ref()
            .map_or_default(|moves| moves.moved.iter().map(|moved| moved.entry.path.as_str()).collect());
        assert_eq!(paths, ["bin/a.txt"], "only a is moved: {installed:?}");
        assert_eq!(fs::read_to_string(&pc).expect("b stays"), "box");
        assert!(staged.exists(), "the staged b is not moved");
        assert_eq!(fs::read_to_string(root.join("bin").join("a.txt")).expect("a is moved"), "box");
    }

    #[test]
    fn a_pc_file_rewritten_after_the_checks_to_the_member_s_size_but_other_bytes_is_refused_just_before_its_move() {
        let folder = scratch("move-same-size");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"box");
        put(&stage, "bin/b.txt", b"box");
        let pc = put(&root, "bin/b.txt", b"pc");
        let manifest = manifest_of(&root, &["bin/b.txt"]);
        let entries = [entry("bin/a.txt"), member("bin/b.txt", b"box")];

        let unmoved = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |done| {
            if done == 1 {
                fs::write(&pc, b"xyz").expect("the file can be written");
            }
            true
        });

        let reason = "1 of 2 files were installed before bin/b.txt failed: bin/b.txt changed during the run";
        assert_eq!(unmoved, Err(Unmoved::Failed(reason.to_owned())));
        assert_eq!(fs::read_to_string(&pc).expect("b stays"), "xyz");
    }

    #[test]
    fn a_stage_folder_there_before_the_install_is_not_its_to_remove() {
        let folder = scratch("stage-there");
        let source = folder.join("source");
        put(&source, "bin/a.txt", b"a");
        let found = walk(&source, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the walk");
        let chosen: Vec<Chosen<'_>> = found.iter().map(|file| Chosen::new(file, Wrote::ThisRun)).collect();
        let mut archive = Vec::new();
        pack(&mut archive, &source, &chosen, &HeldBy::new()).expect("the file packs");
        let stage = folder.join("stage");
        put(&stage, "kept.txt", b"another run's");

        let refused = unpacked_from(&archive[..], &stage, &folder, &Manifest::default());

        assert!(
            refused.as_ref().is_err_and(|error| error.is_fault(io::ErrorKind::AlreadyExists)),
            "{refused:?}"
        );
        assert!(!stage_made(&refused), "a folder there before is not the install's to remove");
        assert_eq!(fs::read_to_string(stage.join("kept.txt")).expect("its file survives"), "another run's");
        let fresh = unpacked_from(&archive[..], &folder.join("fresh"), &folder, &Manifest::default());
        assert!(fresh.is_ok() && stage_made(&fresh), "{fresh:?}");
        let garbage = unpacked_from(&b"not an archive"[..], &folder.join("garbage"), &folder, &Manifest::default());
        assert!(garbage.is_err() && stage_made(&garbage), "{garbage:?}");
    }

    #[test]
    fn an_interrupt_before_the_first_move_says_no_count() {
        let (end, line) = ending(Bringing::Outputs, Unmet::Interrupted { done: 0, total: 3 });
        assert!(matches!(end, End::Interrupted), "{end:?}");
        let counted = "gate: remote outputs not brought back: 0 of 3 files were installed before the interrupt";
        assert_eq!(line, [counted]);

        let (end, line) = ending(Bringing::Outputs, Unmet::Interrupted { done: 1, total: 3 });
        assert!(matches!(end, End::Interrupted), "{end:?}");
        let counted = "gate: remote outputs not brought back: 1 of 3 files were installed before the interrupt";
        assert_eq!(line, [counted]);

        let (end, line) = ending(
            Bringing::Outputs,
            Unmet::Refused(Refused::transient("bin/a.dll changed during the run".to_owned())),
        );
        assert!(matches!(end, End::Status(1)), "{end:?}");
        let refused = "gate: remote outputs not brought back: bin/a.dll changed during the run";
        assert_eq!(line, [refused]);
    }

    /// The install's start line says what the pull's said it brings, for the files it said were coming.
    #[test]
    fn the_install_s_start_line_says_what_the_pull_brings() {
        assert_eq!(install_start_line(Bringing::Outputs, 3), "gate: installing outputs: 3 file(s)");
        assert_eq!(
            install_start_line(Bringing::Reports(Narrowed::TestReports, Cause::Failed), 2),
            "gate: installing the failed run's test reports: 2 file(s)"
        );
    }

    /// A box-killed run's install start line names its set the killed run's.
    #[test]
    fn a_killed_run_s_install_start_line_names_the_killed_run_s_set() {
        assert_eq!(
            install_start_line(Bringing::Reports(Narrowed::TestReports, Cause::Killed), 2),
            "gate: installing the killed run's test reports: 2 file(s)"
        );
        assert_eq!(
            install_start_line(Bringing::Reports(Narrowed::Outputs, Cause::Killed), 1),
            "gate: installing the killed run's outputs: 1 file(s)"
        );
    }

    /// A disconnected run's install start line names its set the disconnected run's.
    #[test]
    fn a_disconnected_run_s_install_start_line_names_the_disconnected_run_s_set() {
        assert_eq!(
            install_start_line(Bringing::Reports(Narrowed::TestReports, Cause::Disconnected), 2),
            "gate: installing the disconnected run's test reports: 2 file(s)"
        );
        assert_eq!(
            install_start_line(Bringing::Reports(Narrowed::Outputs, Cause::Disconnected), 1),
            "gate: installing the disconnected run's outputs: 1 file(s)"
        );
    }

    #[test]
    fn the_checks_refuse_in_their_order_across_members() {
        let root = scratch("check-order");
        put(&root, "bin/changed.dll", b"abc");
        let both = put(&root, "bin/both.dll", b"abc");
        let manifest = manifest_of(&root, &["bin/changed.dll", "bin/both.dll"]);
        put(&root, "bin/changed.dll", b"abcd");

        let globs_first = checked(&root, &[entry("bin/changed.dll"), entry("obj/a.dll")], &bin_globs(), &manifest);
        assert_eq!(
            globs_first,
            Err(Refused::deterministic(
                "the archive member obj/a.dll is not under the output globs".to_owned()
            ))
        );

        fs::write(&both, b"abcd").expect("the file can be written");
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(&both).expect("the file can be held");
        let changed_first = checked(&root, &[entry("bin/both.dll")], &bin_globs(), &manifest);
        drop(held);
        let changed = Refused::changed(vec!["bin/both.dll changed during the run".to_owned()], RefusalKind::PcChanged);
        assert_eq!(changed_first, Err(changed));
    }

    #[test]
    fn a_refusal_names_ten_changed_files_then_counts_the_rest() {
        let root = scratch("changed-many");
        let paths: Vec<String> = (10..22).map(|number| format!("bin/f{number}.dll")).collect();
        for path in &paths {
            put(&root, path, b"abc");
        }
        let manifest = manifest_of(&root, &paths.iter().map(String::as_str).collect::<Vec<_>>());
        for path in &paths {
            put(&root, path, b"abcd");
        }
        let entries: Vec<Entry> = paths.iter().map(|path| entry(path)).collect();

        let refused = checked(&root, &entries, &bin_globs(), &manifest).expect_err("every file changed");
        let (end, lines) = ending(Bringing::Outputs, Unmet::Refused(refused));

        assert!(matches!(end, End::Status(0)), "only PC changes end a passing run 0: {end:?}");
        let mut expected: Vec<String> = paths[..10]
            .iter()
            .map(|path| format!("gate: remote outputs not brought back: {path} changed during the run"))
            .collect();
        expected.push("gate: remote outputs not brought back: 2 more files changed during the run".to_owned());
        expected.push(KEPT_AS_THE_PC_HAS_THEM.to_owned());
        assert_eq!(lines, expected);
    }

    #[test]
    fn a_refusal_of_exactly_ten_changed_files_names_each_and_counts_none() {
        let root = scratch("changed-ten");
        let paths: Vec<String> = (10..20).map(|number| format!("bin/f{number}.dll")).collect();
        for path in &paths {
            put(&root, path, b"abc");
        }
        let manifest = manifest_of(&root, &paths.iter().map(String::as_str).collect::<Vec<_>>());
        for path in &paths {
            put(&root, path, b"abcd");
        }
        let entries: Vec<Entry> = paths.iter().map(|path| entry(path)).collect();

        let refused = checked(&root, &entries, &bin_globs(), &manifest).expect_err("every file changed");
        let (_, lines) = ending(Bringing::Outputs, Unmet::Refused(refused));

        let mut expected: Vec<String> = paths
            .iter()
            .map(|path| format!("gate: remote outputs not brought back: {path} changed during the run"))
            .collect();
        expected.push(KEPT_AS_THE_PC_HAS_THEM.to_owned());
        assert_eq!(lines, expected);
    }

    #[test]
    fn a_pc_file_that_is_not_a_file_is_named_among_the_changed_ones_in_archive_order() {
        let root = scratch("changed-and-folder");
        put(&root, "bin/a.dll", b"abc");
        put(&root, "bin/c.dll", b"abc");
        let manifest = manifest_of(&root, &["bin/a.dll", "bin/c.dll"]);
        put(&root, "bin/a.dll", b"abcd");
        fs::create_dir_all(root.join("bin").join("b.dll")).expect("a folder in a file's place");
        put(&root, "bin/c.dll", b"abcd");
        let entries = [entry("bin/a.dll"), entry("bin/b.dll"), entry("bin/c.dll")];

        let refused = checked(&root, &entries, &bin_globs(), &manifest).expect_err("the files changed");
        let (_, lines) = ending(Bringing::Outputs, Unmet::Refused(refused));

        assert_eq!(
            lines,
            [
                "gate: remote outputs not brought back: bin/a.dll changed during the run",
                "gate: remote outputs not brought back: bin/b.dll is not a file",
                "gate: remote outputs not brought back: bin/c.dll changed during the run",
            ]
        );
    }

    /// A refusal whose every reason is a PC file changed during the run ends a passing run's outputs 0, saying so after
    /// the reasons.
    #[test]
    fn a_refusal_of_only_pc_changed_outputs_ends_a_passing_run_0() {
        let refused = Refused::changed(
            vec![
                "bin/a.dll changed during the run".to_owned(),
                "bin/b.dll changed during the run".to_owned(),
            ],
            RefusalKind::PcChanged,
        );

        let (end, lines) = ending(Bringing::Outputs, Unmet::Refused(refused));

        assert!(matches!(end, End::Status(0)), "{end:?}");
        assert_eq!(
            lines,
            [
                "gate: remote outputs not brought back: bin/a.dll changed during the run",
                "gate: remote outputs not brought back: bin/b.dll changed during the run",
                KEPT_AS_THE_PC_HAS_THEM,
            ]
        );
    }

    /// A failed run's reports refused for the PC's changes keep the run's own status, 1, and say nothing of a pass.
    #[test]
    fn a_failed_run_s_reports_refused_for_pc_changes_still_end_1() {
        let refused = Refused::changed(vec!["bin/a.dll changed during the run".to_owned()], RefusalKind::PcChanged);

        let (end, lines) = ending(Bringing::Reports(Narrowed::TestReports, Cause::Failed), Unmet::Refused(refused));

        assert!(matches!(end, End::Status(1)), "{end:?}");
        assert_eq!(
            lines,
            ["gate: the failed run's test reports not brought back: bin/a.dll changed during the run"]
        );
    }

    /// A box-killed run's set refused for the PC's changes is said not brought back as the killed run's.
    #[test]
    fn a_killed_run_s_set_refused_for_pc_changes_names_the_killed_run_s() {
        let refused = Refused::changed(vec!["dumps/a.dmp changed during the run".to_owned()], RefusalKind::PcChanged);

        let (_, lines) = ending(Bringing::Reports(Narrowed::Outputs, Cause::Killed), Unmet::Refused(refused));

        assert_eq!(
            lines,
            ["gate: the killed run's outputs not brought back: dumps/a.dmp changed during the run"]
        );
    }

    /// A disconnected run's set refused for the PC's changes is said not brought back as the disconnected run's.
    #[test]
    fn a_disconnected_run_s_set_refused_for_pc_changes_names_the_disconnected_run_s() {
        let refused = Refused::changed(vec!["dumps/a.dmp changed during the run".to_owned()], RefusalKind::PcChanged);

        let (_, lines) = ending(Bringing::Reports(Narrowed::Outputs, Cause::Disconnected), Unmet::Refused(refused));

        assert_eq!(
            lines,
            ["gate: the disconnected run's outputs not brought back: dumps/a.dmp changed during the run"]
        );
    }

    /// A PC file changed beside one that is not a file leaves the refusal one a refetch may not clear, so a passing run
    /// still ends 1.
    #[test]
    fn a_pc_change_beside_a_file_that_is_not_a_file_is_still_refused() {
        let root = scratch("changed-and-folder-mixed");
        put(&root, "bin/a.dll", b"abc");
        let manifest = manifest_of(&root, &["bin/a.dll"]);
        put(&root, "bin/a.dll", b"abcd");
        fs::create_dir_all(root.join("bin").join("b.dll")).expect("a folder in a file's place");
        let entries = [entry("bin/a.dll"), entry("bin/b.dll")];

        let refused = checked(&root, &entries, &bin_globs(), &manifest).expect_err("a member has no file to be");
        assert_eq!(refused.kind, RefusalKind::Transient);
        assert_eq!(
            refused.reasons,
            ["bin/a.dll changed during the run".to_owned(), "bin/b.dll is not a file".to_owned()]
        );

        let (end, _) = ending(Bringing::Outputs, Unmet::Refused(refused));
        assert!(matches!(end, End::Status(1)), "{end:?}");
    }

    #[test]
    fn a_pc_file_of_the_member_s_size_counts_in_place_only_with_the_member_s_bytes() {
        let root = scratch("same-size");
        put(&root, "bin/other.dll", b"pc");
        put(&root, "bin/same.dll", b"pc");
        let manifest = manifest_of(&root, &["bin/other.dll", "bin/same.dll"]);
        put(&root, "bin/other.dll", b"xyz");
        put(&root, "bin/same.dll", b"box");

        let other = checked(&root, &[member("bin/other.dll", b"box")], &bin_globs(), &manifest);
        let changed = Refused::changed(vec!["bin/other.dll changed during the run".to_owned()], RefusalKind::PcChanged);
        assert_eq!(other, Err(changed));
        let same = checked(&root, &[member("bin/same.dll", b"box")], &bin_globs(), &manifest);
        let in_place = Checked {
            in_use: Vec::new(),
            in_place: vec![(member("bin/same.dll", b"box"), stamp(&root.join("bin").join("same.dll")))],
            ..Checked::default()
        };
        assert_eq!(same, Ok(in_place));
    }

    #[test]
    fn a_pc_file_the_manifest_lacked_that_now_holds_the_member_s_bytes_counts_in_place() {
        let root = scratch("absent-in-place");
        let manifest = Manifest::default();
        put(&root, "bin/absent.dll", b"box");

        let checks = checked(&root, &[member("bin/absent.dll", b"box")], &bin_globs(), &manifest);

        let in_place = Checked {
            in_use: Vec::new(),
            in_place: vec![(member("bin/absent.dll", b"box"), stamp(&root.join("bin").join("absent.dll")))],
            ..Checked::default()
        };
        assert_eq!(checks, Ok(in_place));
    }

    /// The checks of `path`, a member recording a root whose PC file a PC writer rewrote during the run after the
    /// manifest recorded it as `before`, or made when `before` is none: it counts in place, which the install neither
    /// moves nor says.
    fn assert_root_recording_pc_file_kept(name: &str, path: &str, before: Option<&[u8]>) {
        let root = scratch(name);
        if let Some(before) = before {
            put(&root, path, before);
        }
        let held: Vec<&str> = before.iter().map(|_| path).collect();
        let manifest = manifest_of(&root, &held);
        put(&root, path, b"the PC writer's roots");

        let checks = checked(&root, &[member(path, b"the builder's roots")], &bin_globs(), &manifest);

        let kept = Checked {
            in_use: Vec::new(),
            in_place: vec![(member(path, b"the builder's roots"), stamp(&super::below(&root, path)))],
            ..Checked::default()
        };
        assert_eq!(checks, Ok(kept));
    }

    #[test]
    fn the_checks_take_a_root_recording_pc_file_untouched_or_deleted_as_held_and_refuse_another_deleted_one() {
        let root = scratch("roots-edges");
        put(&root, "bin/.msCoverageSourceRootsMapping_A", b"pc");
        let deleted = put(&root, "bin/MvcTestingAppManifest.json", b"pc");
        let gone = put(&root, "bin/gone.dll", b"pc");
        let manifest = manifest_of(
            &root,
            &["bin/.msCoverageSourceRootsMapping_A", "bin/MvcTestingAppManifest.json", "bin/gone.dll"],
        );
        fs::remove_file(&deleted).expect("the file can be removed");
        fs::remove_file(&gone).expect("the file can be removed");
        let roots = [
            member("bin/.msCoverageSourceRootsMapping_A", b"box"),
            member("bin/MvcTestingAppManifest.json", b"box"),
        ];

        assert_eq!(checked(&root, &roots, &bin_globs(), &manifest), Ok(Checked::default()));
        let other = checked(&root, &[member("bin/gone.dll", b"box")], &bin_globs(), &manifest);
        let deleted = Refused::changed(vec!["bin/gone.dll was deleted during the run".to_owned()], RefusalKind::Transient);
        assert_eq!(other, Err(deleted));
    }

    #[test]
    fn a_root_recording_pc_file_deleted_during_the_run_is_installed() {
        let folder = scratch("roots-deleted");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        let path = "bin/.msCoverageSourceRootsMapping_X";
        let recorded = format!("{BOX_WORK}\\src\n");
        put(&stage, path, recorded.as_bytes());
        let pc = put(&root, path, b"pc");
        let manifest = manifest_of(&root, &[path]);
        fs::remove_file(&pc).expect("the file can be removed");
        let entries = [member(path, recorded.as_bytes())];

        assert_eq!(checked(&root, &entries, &bin_globs(), &manifest), Ok(Checked::default()));
        assert_eq!(rewritten(&stage, &entries, &one_tree()), Ok(Vec::new()));
        let installed = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |_| true);

        let paths: Vec<&str> = installed
            .as_ref()
            .map_or_default(|moves| moves.moved.iter().map(|moved| moved.entry.path.as_str()).collect());
        assert_eq!(paths, [path], "the member is moved: {installed:?}");
        assert_eq!(fs::read_to_string(&pc).expect("the file lands"), format!("{PC_ROOT}\\src\n"));
    }

    /// The sharing a holder gives that lets a move rename over the held file or away from it.
    const SHARING_DELETION: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    /// The sharing a holder gives that refuses a move the held file.
    const NOT_SHARING_DELETION: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;

    /// Moves `bin/a.txt`, `path` and `bin/c.txt`, the PC file of `path` held open from the second move on, sharing
    /// reads and writes but not its deletion ([`moved_holding`]); what the moves returned, and the PC file's bytes after
    /// them.
    fn moved_onto_a_held_pc_file(name: &str, path: &str) -> (Result<Moves, Unmoved>, Vec<u8>) {
        let folder = scratch(name);
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"box");
        put(&stage, path, b"box");
        put(&stage, "bin/c.txt", b"box");
        let pc = put(&root, path, b"pc");
        let manifest = manifest_of(&root, &[path]);
        let entries = [entry("bin/a.txt"), member(path, b"box"), entry("bin/c.txt")];

        let installed = moved_holding(&stage, &root, &entries, &manifest, &[(&pc, NOT_SHARING_DELETION)]);

        (installed, fs::read(&pc).expect("the PC file stays"))
    }

    /// Moves `entries` from `stage` to `root` against `manifest`, holding each file of `holds` open from the second move
    /// on for reading, with the sharing paired with it; what the moves returned.
    fn moved_holding(stage: &Path, root: &Path, entries: &[Entry], manifest: &Manifest, holds: &[(&Path, u32)]) -> Result<Moves, Unmoved> {
        let mut held = Vec::new();
        let installed = moved((stage, root), &this_run(entries), manifest, an_hour_ago(), |done| {
            if done == 1 {
                for (full, sharing) in holds {
                    let file = fs::OpenOptions::new()
                        .read(true)
                        .share_mode(*sharing)
                        .open(full)
                        .expect("the file can be held");
                    held.push(file);
                }
            }
            true
        });
        drop(held);
        installed
    }

    /// Asserts that a PC file held open at its move, `path` recording a root or not, is skipped as in use, the members
    /// around it moved and its bytes untouched.
    fn assert_held_at_its_move_is_skipped(name: &str, path: &str) {
        let (installed, pc) = moved_onto_a_held_pc_file(name, path);

        let moves = installed.expect("the moves end");
        let paths: Vec<&str> = moves.moved.iter().map(|moved| moved.entry.path.as_str()).collect();
        assert_eq!(paths, ["bin/a.txt", "bin/c.txt"], "the members around it are moved: {moves:?}");
        assert_eq!(moves.in_use, [path], "the held file is skipped as in use");
        assert_eq!(pc, b"pc");
    }

    #[test]
    fn a_root_recording_pc_file_held_open_at_its_move_is_skipped_as_in_use() {
        assert_held_at_its_move_is_skipped("move-roots-held", "bin/.msCoverageSourceRootsMapping_X");
    }

    #[test]
    fn a_pc_file_held_open_at_its_move_is_skipped_as_in_use() {
        assert_held_at_its_move_is_skipped("move-held", "bin/b.dll");
    }

    /// How the PC's file of a member whose staged file is held at its move stands.
    #[derive(Clone, Copy)]
    enum PcSide {
        /// There is none.
        Missing,
        /// It is there, and nothing holds it.
        Free,
        /// It is there, held open sharing its deletion, so a rename over it goes through.
        HeldSharingDeletion,
    }

    /// Asserts that the staged file of a member held open at its move, sharing reads and writes but not its deletion,
    /// fails the install whatever the PC's file is (`pc_side`), for a member recording a root and one that does not:
    /// the file handled before it counted, and the PC's file untouched or still missing.
    fn assert_staged_hold_fails(name: &str, pc_side: PcSide) {
        for (kind, path) in [("roots", "bin/.msCoverageSourceRootsMapping_X"), ("plain", "bin/b.dll")] {
            let folder = scratch(&format!("{name}-{kind}"));
            let (stage, root) = (folder.join("stage"), folder.join("root"));
            put(&stage, "bin/a.txt", b"box");
            let staged = put(&stage, path, b"box");
            fs::create_dir_all(&root).expect("the root can be made");
            let pc = match pc_side {
                PcSide::Missing => None,
                PcSide::Free | PcSide::HeldSharingDeletion => Some(put(&root, path, b"pc")),
            };
            let manifest = pc.as_ref().map_or_else(Manifest::default, |_| manifest_of(&root, &[path]));
            let mut holds = vec![(staged.as_path(), NOT_SHARING_DELETION)];
            if let (PcSide::HeldSharingDeletion, Some(pc)) = (pc_side, &pc) {
                holds.push((pc.as_path(), SHARING_DELETION));
            }
            let entries = [entry("bin/a.txt"), member(path, b"box")];

            let installed = moved_holding(&stage, &root, &entries, &manifest, &holds);

            let reason = format!("1 of 2 files were installed before {path} failed:");
            assert!(
                matches!(&installed, Err(Unmoved::Failed(why)) if why.starts_with(&reason)),
                "{path}: {installed:?}"
            );
            match &pc {
                Some(pc) => assert_eq!(fs::read(pc).expect("the PC file stays"), b"pc", "{path}"),
                None => assert!(!super::below(&root, path).exists(), "nothing is put in the place of {path}"),
            }
        }
    }

    #[test]
    fn a_member_whose_staged_file_is_held_open_with_no_pc_file_fails_the_install() {
        assert_staged_hold_fails("move-staged-held", PcSide::Missing);
    }

    #[test]
    fn a_member_whose_staged_file_is_held_open_over_a_free_pc_file_fails_the_install() {
        assert_staged_hold_fails("move-staged-held-pc-free", PcSide::Free);
    }

    #[test]
    fn a_member_whose_staged_file_is_held_open_over_a_pc_file_held_sharing_its_deletion_fails_the_install() {
        assert_staged_hold_fails("move-staged-held-pc-shared", PcSide::HeldSharingDeletion);
    }

    #[test]
    fn a_failed_move_counts_a_member_left_in_place_among_the_files_before_it() {
        let folder = scratch("move-count");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"box");
        put(&stage, "bin/.msCoverageSourceRootsMapping_X", b"box");
        put(&stage, "bin/b.txt", b"box");
        let roots = put(&root, "bin/.msCoverageSourceRootsMapping_X", b"pc");
        let pc = put(&root, "bin/b.txt", b"pc");
        let manifest = manifest_of(&root, &["bin/.msCoverageSourceRootsMapping_X", "bin/b.txt"]);
        fs::write(&roots, b"the PC writer's roots").expect("the file can be written");
        let entries = [
            entry("bin/a.txt"),
            member("bin/.msCoverageSourceRootsMapping_X", b"box"),
            entry("bin/b.txt"),
        ];

        let unmoved = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |done| {
            if done == 2 {
                fs::write(&pc, b"edited after the checks").expect("the file can be written");
            }
            true
        });

        let reason = "2 of 3 files were installed before bin/b.txt failed: bin/b.txt changed during the run";
        assert_eq!(unmoved, Err(Unmoved::Failed(reason.to_owned())));
    }

    #[test]
    fn a_root_recording_pc_file_changed_during_the_run_is_kept() {
        assert_root_recording_pc_file_kept("roots-changed", "bin/.msCoverageSourceRootsMapping_X", Some(b"pc"));
    }

    #[test]
    fn a_root_recording_pc_file_the_manifest_lacked_is_kept() {
        assert_root_recording_pc_file_kept("roots-absent", "bin/.msCoverageSourceRootsMapping_X", None);
    }

    #[test]
    fn an_mvc_testing_app_manifest_changed_during_the_run_is_kept() {
        assert_root_recording_pc_file_kept("mvc-changed", "bin/MvcTestingAppManifest.json", Some(b"pc"));
    }

    #[test]
    fn a_root_recording_pc_file_rewritten_after_the_checks_is_kept_just_before_its_move() {
        let folder = scratch("move-roots-changed");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"box");
        let staged = put(&stage, "bin/.msCoverageSourceRootsMapping_X", b"the builder's roots");
        let pc = put(&root, "bin/.msCoverageSourceRootsMapping_X", b"pc");
        let manifest = manifest_of(&root, &["bin/.msCoverageSourceRootsMapping_X"]);
        let entries = [entry("bin/a.txt"), member("bin/.msCoverageSourceRootsMapping_X", b"the builder's roots")];

        let installed = moved((&stage, &root), &this_run(&entries), &manifest, an_hour_ago(), |done| {
            if done == 1 {
                fs::write(&pc, b"the PC writer's roots").expect("the file can be written");
            }
            true
        });

        let paths: Vec<&str> = installed
            .as_ref()
            .map_or_default(|moves| moves.moved.iter().map(|moved| moved.entry.path.as_str()).collect());
        assert_eq!(paths, ["bin/a.txt"], "only a is moved: {installed:?}");
        assert_eq!(fs::read(&pc).expect("the PC file stays"), b"the PC writer's roots");
        assert!(staged.exists(), "the staged roots file is not moved");
    }

    /// The size of the member the streaming case unpacks.
    const LARGE: u64 = 64 * 1024 * 1024;
    /// The most the unpack may hold back between the archive it reads and the file it writes: a quarter of [`LARGE`].
    /// One that held the member whole would hold back all of it.
    const HELD_BACK: u64 = 16 * 1024 * 1024;

    /// The archive file `inner`, read while noting, at each read, how far the bytes read so far run ahead of what the
    /// file at `target` holds: the widest such gap is the most the unpack held back.
    struct Watched<'w> {
        inner: File,
        target: &'w Path,
        given: u64,
        widest: &'w Cell<u64>,
    }

    impl Read for Watched<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let written = File::open(self.target)
                .and_then(|file| file.metadata())
                .map_or(0, |metadata| metadata.len());
            self.widest.set(self.widest.get().max(self.given.saturating_sub(written)));
            let read = self.inner.read(buffer)?;
            self.given += read as u64;
            Ok(read)
        }
    }

    /// Writes `size` pseudo-random bytes, which zstd cannot shrink, to `path`.
    fn random_file(path: &Path, size: u64) {
        let mut file = io::BufWriter::new(File::create(path).expect("the file can be made"));
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..size / 8 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            file.write_all(&state.to_le_bytes()).expect("the file can be written");
        }
        file.flush().expect("the file can be written");
    }

    /// Removes the folder it holds once dropped, so a test that fails leaves no scratch behind either.
    struct Removed(PathBuf);

    impl Drop for Removed {
        fn drop(&mut self) {
            // A folder that cannot be removed is left to the system's temp cleanup; the test's own result stands.
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_install_unpacks_a_member_larger_than_any_buffer_it_holds_as_a_stream() {
        let folder = scratch("streams");
        let _removed = Removed(folder.clone());
        let source = folder.join("source");
        fs::create_dir_all(source.join("bin")).expect("the folder can be made");
        random_file(&source.join("bin").join("large.bin"), LARGE);
        let found = walk(&source, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the walk");
        let archive = folder.join("archive.tar.zst");
        let chosen: Vec<Chosen<'_>> = found.iter().map(|file| Chosen::new(file, Wrote::ThisRun)).collect();
        pack(File::create(&archive).expect("the archive can be made"), &source, &chosen, &HeldBy::new()).expect("the file packs");
        let stage = folder.join("stage");
        let target = stage.join("bin").join("large.bin");
        let widest = Cell::new(0);
        let watched = Watched {
            inner: File::open(&archive).expect("the archive opens"),
            target: &target,
            given: 0,
            widest: &widest,
        };

        let items = unpacked_from(watched, &stage, &folder, &Manifest::default()).expect("the archive unpacks");

        assert_eq!(items.iter().map(|item| item.entry.size).collect::<Vec<_>>(), [LARGE]);
        assert!(widest.get() <= HELD_BACK, "the unpack held back {} bytes", widest.get());
    }

    #[test]
    fn an_unpack_stops_once_the_interrupt_is_raised() {
        let folder = scratch("unpack-interrupted");
        let source = folder.join("source");
        put(&source, "bin/a.txt", b"a");
        let found = walk(&source, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the walk");
        let chosen: Vec<Chosen<'_>> = found.iter().map(|file| Chosen::new(file, Wrote::ThisRun)).collect();
        let mut archive = Vec::new();
        pack(&mut archive, &source, &chosen, &HeldBy::new()).expect("the file packs");
        let stopped = Cell::new(false);

        let manifest = Manifest::default();
        let pc = PcFiles {
            root: &folder,
            manifest: &manifest,
            go_on: &|| false,
        };

        let unpacked = unpacked(&archive[..], &folder.join("stage"), OUTPUTS_BUDGET, &pc, &stopped);

        assert!(unpacked.is_err() && stopped.get(), "{unpacked:?}");
        assert!(!folder.join("stage").exists(), "the stage is removed");
    }

    /// An outputs archive of more paths than an inputs put may hold is refused only for its last copy's size: the list
    /// is judged before any copy is made, so nothing is written.
    #[test]
    fn an_outputs_archive_of_more_files_than_an_inputs_put_may_hold_is_not_refused_for_its_count() {
        let folder = scratch("outputs-files");
        let (sha256, size) = sha256_of(&b"a"[..]).expect("bytes hash");
        let mut archive = Vec::new();
        let mut packer = Packer::new(&mut archive, WINDOW_LOG_MAX).expect("a packer");
        packer.add("a", size, BOX_WRITTEN, &b"a"[..], Wrote::ThisRun).expect("a packs");
        for index in 0..MEMBER_LIMIT {
            let path = format!("c{index}");
            packer.copy(&path, size, BOX_WRITTEN, &sha256, Wrote::ThisRun).expect("a copy is listed");
        }
        let (other, _) = sha256_of(&b"another content"[..]).expect("bytes hash");
        let mut manifest = Manifest::default();
        manifest.insert(
            "bin/other.bin".to_owned(),
            Held {
                stamp: Stamp {
                    size: u64::MAX / 2,
                    modified: 1,
                },
                sha256: other.clone(),
            },
        );
        packer
            .copy("last", u64::MAX / 2, BOX_WRITTEN, &other, Wrote::ThisRun)
            .expect("the last copy is listed");
        packer.finish().expect("the archive ends");
        let stage = folder.join("stage");

        let reason = unpacked_from(&archive[..], &stage, &folder, &manifest)
            .expect_err("the last copy is too large")
            .to_string();

        assert!(reason.starts_with("the outputs archive copy 'last' is "), "{reason}");
        assert!(!stage.exists(), "the stage is removed");
    }

    /// `unpacked` of `source` into `stage` under the box's budget, never stopped, each copy from its member or from
    /// the file below `root` that `manifest` holds with its bytes.
    fn unpacked_from(source: impl Read, stage: &Path, root: &Path, manifest: &Manifest) -> Result<Vec<Item>, UnpackError> {
        let pc = PcFiles {
            root,
            manifest,
            go_on: &|| true,
        };
        unpacked(source, stage, OUTPUTS_BUDGET, &pc, &Cell::new(false))
    }

    /// The archive `archive` unpacked into `stage` and moved into place below `root`, which holds no file of it, as
    /// the install does: each file the list marks unwritten moved as one the run did not write, against `snapshot`.
    fn installed_from(archive: &[u8], stage: &Path, root: &Path, snapshot: SystemTime) -> Moves {
        let manifest = Manifest::default();
        let items = unpacked_from(archive, stage, root, &manifest).expect("the archive unpacks");
        moved((stage, root), &items, &manifest, snapshot, |_| true).expect("the files move")
    }

    /// The folder, its `pc` root, the manifest and the items of an archive of `bin/a.dll`, holding `box`, last written
    /// `BOX_WRITTEN` seconds after 1970 and marked as `wrote` says; the PC holds `pc!` there last written `pc_written`,
    /// or nothing when `None`.
    fn one_file_case(name: &str, wrote: Wrote, pc_written: Option<SystemTime>) -> (PathBuf, PathBuf, Manifest, Vec<Item>) {
        let folder = scratch(name);
        let root = folder.join("pc");
        fs::create_dir_all(&root).expect("the root can be made");
        let manifest = match pc_written {
            Some(at) => {
                set_written(&put(&root, "bin/a.dll", b"pc!"), at);
                manifest_hashed(&root, &["bin/a.dll"])
            }
            None => Manifest::default(),
        };
        let mut archive = Vec::new();
        let mut packer = Packer::new(&mut archive, WINDOW_LOG_MAX).expect("a packer");
        packer.add("bin/a.dll", 3, BOX_WRITTEN, &b"box"[..], wrote).expect("a packs");
        packer.finish().expect("the archive ends");
        let items = unpacked_from(&archive[..], &folder.join("stage"), &root, &manifest).expect("the archive unpacks");
        (folder, root, manifest, items)
    }

    /// Sets the last write of the file at `full` to `at`.
    pub(super) fn set_written(full: &Path, at: SystemTime) {
        File::options()
            .write(true)
            .open(full)
            .and_then(|file| file.set_modified(at))
            .expect("the last write can be set");
    }

    /// The paths `newer_here` keeps of the items of `folder`'s stage when no install put the PC's files there, and the
    /// moves of the rest into `root`.
    fn moved_but_the_newer(folder: &Path, root: &Path, manifest: &Manifest, items: Vec<Item>) -> (Vec<String>, Moves) {
        let stage = folder.join("stage");
        let mut kept = Vec::new();
        let items = newer_here((&stage, root), items, manifest, Some(&InstalledRecord::new(0)), &mut kept).expect("the staged files read");
        assert!(kept.iter().all(|(_, skip)| *skip == Skip::NewerHere), "{kept:?}");
        let moves = moved((&stage, root), &items, manifest, an_hour_ago(), |_| true).expect("the files move");
        (kept.into_iter().map(|(path, _)| path).collect(), moves)
    }

    #[test]
    fn a_pc_file_written_a_second_after_the_box_s_unwritten_one_is_kept_untouched() {
        let later = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN + 1);
        let (folder, root, manifest, items) = one_file_case("newer-later", Wrote::Earlier, Some(later));

        let (kept, moves) = moved_but_the_newer(&folder, &root, &manifest, items);

        let file = root.join("bin").join("a.dll");
        assert_eq!(kept, ["bin/a.dll"]);
        assert!(moves.moved.is_empty(), "{moves:?}");
        assert_eq!(fs::read(&file).expect("the PC's file"), b"pc!");
        assert_eq!(modified(&file), later);
    }

    #[test]
    fn a_pc_file_written_no_later_than_the_box_s_second_is_replaced() {
        let box_second = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN);
        for (name, at) in [
            ("newer-same-second", box_second + Duration::from_millis(900)),
            ("newer-earlier", box_second - Duration::from_secs(1)),
        ] {
            let (folder, root, manifest, items) = one_file_case(name, Wrote::Earlier, Some(at));

            let (kept, moves) = moved_but_the_newer(&folder, &root, &manifest, items);

            assert_eq!(kept, Vec::<String>::new(), "{name}");
            assert_eq!(moves.moved.len(), 1, "{name}: {moves:?}");
            assert_eq!(fs::read(root.join("bin").join("a.dll")).expect("the installed file"), b"box", "{name}");
        }
    }

    #[test]
    fn a_file_the_pc_lacks_and_one_the_run_wrote_are_installed_whatever_the_times() {
        let later = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN + 100);
        for (name, wrote, pc_written) in [("newer-lacking", Wrote::Earlier, None), ("newer-this-run", Wrote::ThisRun, Some(later))] {
            let (folder, root, manifest, items) = one_file_case(name, wrote, pc_written);

            let (kept, moves) = moved_but_the_newer(&folder, &root, &manifest, items);

            assert_eq!(kept, Vec::<String>::new(), "{name}");
            assert_eq!(moves.moved.len(), 1, "{name}: {moves:?}");
            assert_eq!(fs::read(root.join("bin").join("a.dll")).expect("the installed file"), b"box", "{name}");
        }
    }

    /// Which file is newer when an install may have put the PC's there: with no record nothing is kept, a file at the
    /// recorded stamp is as old as its builder wrote it, whatever its own last write, and one changed here since is as
    /// old as its own.
    #[test]
    fn a_recorded_pc_file_is_judged_by_its_builder_s_time_and_one_changed_since_by_its_own() {
        // The Windows file time `BOX_WRITTEN` is.
        let box_ticks = (BOX_WRITTEN + 11_644_473_600) * TICKS_PER_SECOND;
        let (earlier, later) = (box_ticks - TICKS_PER_SECOND, box_ticks + TICKS_PER_SECOND);
        // Each case: the PC file's last write against the box's in seconds, the recorded builder time when there is a
        // record, whether the file changed here since, and whether it is kept.
        let cases = [
            ("no-record", 100, None, false, false),
            ("builder-later", -100, Some(later), false, true),
            ("builder-same-second", 100, Some(box_ticks + TICKS_PER_SECOND - 1), false, false),
            ("builder-earlier", 100, Some(earlier), false, false),
            ("changed-later", 100, Some(earlier), true, true),
            ("changed-earlier", -100, Some(later), true, false),
        ];
        for (name, offset, builder, changed, kept) in cases {
            let at = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN.saturating_add_signed(offset));
            let (folder, root, manifest, items) = one_file_case(&format!("newer-record-{name}"), Wrote::Earlier, Some(at));
            let record = builder.map(|builder| {
                let mut stamp = manifest.get("bin/a.dll").expect("the PC holds it").stamp;
                stamp.modified -= u64::from(changed);
                let mut record = InstalledRecord::new(0);
                record.insert("bin/a.dll".to_owned(), InstalledFile { stamp, builder });
                record
            });
            let mut skipped = Vec::new();

            let going = newer_here((&folder.join("stage"), &root), items, &manifest, record.as_ref(), &mut skipped).expect("the staged file reads");

            assert_eq!((skipped.len(), going.len()), if kept { (1, 0) } else { (0, 1) }, "{name}");
        }
    }

    /// A PC file the record lacks was written here only when its last write is later than the record's own start: one no
    /// later may be an earlier install's, stamped with its run's time, so the box's copy replaces it.
    #[test]
    fn a_pc_file_the_record_lacks_is_kept_only_when_written_after_the_record_was_created() {
        let at = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN + 100);
        let ticks = (BOX_WRITTEN + 100 + 11_644_473_600) * TICKS_PER_SECOND;
        for (name, since, kept) in [
            ("at-since", ticks, false),
            ("a-tick-later", ticks - 1, true),
            ("before-since", ticks + 1, false),
        ] {
            let (folder, root, manifest, items) = one_file_case(&format!("newer-lacks-{name}"), Wrote::Earlier, Some(at));
            let record = InstalledRecord::new(since);
            let mut skipped = Vec::new();

            let going = newer_here((&folder.join("stage"), &root), items, &manifest, Some(&record), &mut skipped).expect("the staged file reads");

            assert_eq!((skipped.len(), going.len()), if kept { (1, 0) } else { (0, 1) }, "{name}");
        }
    }

    /// A PC file gone since the manifest is not newer here: nothing is left to keep, so the box's copy is installed.
    #[test]
    fn a_pc_file_deleted_during_the_run_is_not_kept_as_newer() {
        let later = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN + 100);
        let (folder, root, manifest, items) = one_file_case("newer-deleted", Wrote::Earlier, Some(later));
        fs::remove_file(root.join("bin").join("a.dll")).expect("the PC's file goes");
        let mut skipped = Vec::new();

        let going = newer_here(
            (&folder.join("stage"), &root),
            items,
            &manifest,
            Some(&InstalledRecord::new(0)),
            &mut skipped,
        )
        .expect("the staged file reads");

        assert_eq!((skipped.len(), going.len()), (0, 1), "{skipped:?}");
    }

    #[test]
    fn a_kept_member_still_serves_the_copy_listed_from_it() {
        let folder = scratch("newer-copied-from");
        let root = folder.join("pc");
        let later = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN + 1);
        set_written(&put(&root, "bin/a.dll", b"pc!"), later);
        let manifest = manifest_hashed(&root, &["bin/a.dll"]);
        let (sha256, size) = sha256_of(&b"box"[..]).expect("bytes hash");
        let mut archive = Vec::new();
        let mut packer = Packer::new(&mut archive, WINDOW_LOG_MAX).expect("a packer");
        packer.add("bin/a.dll", size, BOX_WRITTEN, &b"box"[..], Wrote::Earlier).expect("a packs");
        packer
            .copy("bin/b.dll", size, BOX_WRITTEN, &sha256, Wrote::Earlier)
            .expect("the copy is listed");
        packer.finish().expect("the archive ends");
        let items = unpacked_from(&archive[..], &folder.join("stage"), &root, &manifest).expect("the archive unpacks");

        let (kept, moves) = moved_but_the_newer(&folder, &root, &manifest, items);

        assert_eq!(kept, ["bin/a.dll"]);
        assert_eq!(moves.moved.len(), 1, "{moves:?}");
        assert_eq!(fs::read(root.join("bin").join("a.dll")).expect("the PC's file"), b"pc!");
        assert_eq!(fs::read(root.join("bin").join("b.dll")).expect("the copy"), b"box");
    }

    /// The last write a file the run did not write is listed or packed with, in seconds since 1970: well before any
    /// snapshot a test takes.
    pub(super) const BOX_WRITTEN: u64 = 1_700_000_000;

    #[test]
    fn a_listed_copy_the_run_did_not_write_keeps_its_listed_time() {
        let folder = scratch("unwritten-copy");
        let root = folder.join("pc");
        fs::create_dir_all(&root).expect("the root can be made");
        let (sha256, size) = sha256_of(&b"same"[..]).expect("bytes hash");
        let mut archive = Vec::new();
        let mut packer = Packer::new(&mut archive, WINDOW_LOG_MAX).expect("a packer");
        packer
            .add("bin/a.dll", size, BOX_WRITTEN - 100, &b"same"[..], Wrote::ThisRun)
            .expect("a packs");
        packer
            .copy("bin/b.dll", size, BOX_WRITTEN, &sha256, Wrote::Earlier)
            .expect("the copy is listed");
        packer.finish().expect("the archive ends");
        let snapshot = an_hour_ago();

        let moves = installed_from(&archive, &folder.join("stage"), &root, snapshot);

        assert_eq!(moves.moved.len(), 2, "{moves:?}");
        assert_eq!(modified(&root.join("bin").join("a.dll")), snapshot, "the member the run wrote");
        assert_eq!(
            modified(&root.join("bin").join("b.dll")),
            UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN),
            "the copy the run did not write keeps its listed last write"
        );
    }

    #[test]
    fn an_archive_without_unwritten_marks_installs_every_file_with_the_snapshot_time() {
        let folder = scratch("unmarked-archive");
        let (source, root) = (folder.join("box"), folder.join("pc"));
        for path in ["bin/a.dll", "bin/b.dll"] {
            let full = put(&source, path, path.as_bytes());
            File::options()
                .write(true)
                .open(&full)
                .and_then(|file| file.set_modified(UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN)))
                .expect("the last write can be set");
        }
        fs::create_dir_all(&root).expect("the root can be made");
        let found = walk(&source, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the walk");
        let chosen: Vec<Chosen<'_>> = found.iter().map(|file| Chosen::new(file, Wrote::ThisRun)).collect();
        let mut archive = Vec::new();
        pack(&mut archive, &source, &chosen, &HeldBy::new()).expect("the files pack");
        let tar = zstd::decode_all(&archive[..]).expect("the archive decompresses");
        assert!(!tar.windows(9).any(|bytes| bytes == b"unwritten"), "the list marks no file");
        let snapshot = an_hour_ago();

        let moves = installed_from(&archive, &folder.join("stage"), &root, snapshot);

        assert_eq!(moves.moved.len(), 2, "{moves:?}");
        for path in ["a.dll", "b.dll"] {
            assert_eq!(modified(&root.join("bin").join(path)), snapshot, "{path}");
        }
    }

    /// A manifest holding each of `paths` below `root` with its stamp and its SHA-256 now.
    pub(super) fn manifest_hashed(root: &Path, paths: &[&str]) -> Manifest {
        let mut manifest = Manifest::default();
        for path in paths {
            let full = super::below(root, path);
            let held = Held {
                stamp: stamp(&full),
                sha256: file_sha256(&full).expect("the file hashes"),
            };
            manifest.insert((*path).to_owned(), held);
        }
        manifest
    }

    /// The archive the box packs of every file below `source` against the PC's `manifest`, each file hashed before the
    /// pack: a content an earlier file or the manifest holds is listed as a copy.
    pub(super) fn deduplicated(source: &Path, manifest: &Manifest) -> Vec<u8> {
        let found = walk(source, &Globs::new(&["**".to_owned()]).expect("a glob")).expect("the walk");
        let chosen: Vec<Chosen<'_>> = found
            .iter()
            .map(|file| Chosen {
                file,
                sha256: Some(file_sha256(&file.full).expect("the file hashes")),
                wrote: Wrote::ThisRun,
            })
            .collect();
        let mut archive = Vec::new();
        pack(&mut archive, source, &chosen, &manifest.by_hash(&[])).expect("the files pack");
        archive
    }

    #[test]
    fn a_copy_from_a_pc_file_installs_with_that_content() {
        let folder = scratch("copy-from-pc");
        let root = folder.join("pc");
        put(&root, "bin/held.dll", b"kept");
        let manifest = manifest_hashed(&root, &["bin/held.dll"]);
        let source = folder.join("box");
        put(&source, "bin/new.dll", b"kept");
        put(&source, "bin/other.dll", b"fresh");
        let archive = deduplicated(&source, &manifest);
        let stage = folder.join("stage");

        let items = unpacked_from(&archive[..], &stage, &root, &manifest).expect("the archive unpacks");

        let paths: Vec<&str> = items.iter().map(|item| item.entry.path.as_str()).collect();
        assert_eq!(paths, ["bin/new.dll", "bin/other.dll"], "the copy is listed with the member");
        moved((&stage, &root), &items, &manifest, an_hour_ago(), |_| true).expect("the files move");
        assert_eq!(fs::read(root.join("bin").join("new.dll")).expect("the copy is installed"), b"kept");
        assert_eq!(fs::read(root.join("bin").join("other.dll")).expect("the member is installed"), b"fresh");
        assert_eq!(fs::read(root.join("bin").join("held.dll")).expect("the source stays"), b"kept");
    }

    #[test]
    fn a_copy_whose_pc_source_changed_content_is_refused_when_no_other_holds_it() {
        let folder = scratch("copy-source-changed");
        let root = folder.join("pc");
        put(&root, "bin/held.dll", b"kept");
        let manifest = manifest_hashed(&root, &["bin/held.dll"]);
        let source = folder.join("box");
        put(&source, "bin/new.dll", b"kept");
        let archive = deduplicated(&source, &manifest);
        put(&root, "bin/held.dll", b"knot");
        let stage = folder.join("stage");

        let error = unpacked_from(&archive[..], &stage, &root, &manifest).expect_err("the copy is refused");

        assert!(!error.members(), "a refetch may clear it: {error}");
        let (sha256, _) = sha256_of(&b"kept"[..]).expect("bytes hash");
        assert_eq!(
            error.to_string(),
            format!("no PC file still holds the content of bin/new.dll, SHA-256 {sha256}: tried bin/held.dll (other content)")
        );
        assert!(!stage.exists(), "the stage is removed");
    }

    #[test]
    fn a_copy_falls_back_to_another_pc_path_holding_the_same_content() {
        let folder = scratch("copy-source-fallback");
        let root = folder.join("pc");
        put(&root, "bin/a.dll", b"kept");
        put(&root, "bin/b.dll", b"kept");
        let manifest = manifest_hashed(&root, &["bin/a.dll", "bin/b.dll"]);
        let source = folder.join("box");
        put(&source, "bin/new.dll", b"kept");
        let archive = deduplicated(&source, &manifest);
        put(&root, "bin/a.dll", b"knot");
        let stage = folder.join("stage");

        let items = unpacked_from(&archive[..], &stage, &root, &manifest).expect("the second path holds the content");

        assert_eq!(items.len(), 1);
        assert_eq!(fs::read(stage.join("bin").join("new.dll")).expect("the copy was made"), b"kept");
    }

    #[test]
    fn a_copy_whose_pc_source_was_touched_with_the_same_bytes_installs() {
        let folder = scratch("copy-source-touched");
        let root = folder.join("pc");
        let held = put(&root, "bin/held.dll", b"kept");
        let manifest = manifest_hashed(&root, &["bin/held.dll"]);
        let source = folder.join("box");
        put(&source, "bin/new.dll", b"kept");
        let archive = deduplicated(&source, &manifest);
        File::options()
            .write(true)
            .open(&held)
            .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_hours(1)))
            .expect("the last write can be set");
        assert_ne!(stamp(&held), manifest.get("bin/held.dll").expect("held").stamp, "the source was touched");
        let stage = folder.join("stage");

        let items = unpacked_from(&archive[..], &stage, &root, &manifest).expect("the same bytes are a source");

        moved((&stage, &root), &items, &manifest, an_hour_ago(), |_| true).expect("the copy moves");
        assert_eq!(fs::read(root.join("bin").join("new.dll")).expect("the copy is installed"), b"kept");
    }

    #[test]
    fn a_copy_that_records_the_box_root_is_rewritten_on_its_own() {
        let folder = scratch("copy-rewritten");
        let source = folder.join("box");
        let recorded = |root: &str| format!(r#"{{"ContentRoot":"{}\\src"}}"#, root.replace('\\', r"\\"));
        put(&source, "a/bin/MvcTestingAppManifest.json", recorded(BOX_WORK).as_bytes());
        put(&source, "b/bin/MvcTestingAppManifest.json", recorded(BOX_WORK).as_bytes());
        let archive = deduplicated(&source, &Manifest::default());
        let stage = folder.join("stage");
        let items = unpacked_from(&archive[..], &stage, &folder, &Manifest::default()).expect("the archive unpacks");
        let read = |path: &str| fs::read_to_string(super::below(&stage, path)).expect("the staged file is there");

        let skipped = rewritten(&stage, &items[1..], &one_tree());

        assert_eq!(skipped, Ok(Vec::new()));
        assert_eq!(read("b/bin/MvcTestingAppManifest.json"), recorded(PC_ROOT), "the copy is rewritten");
        assert_eq!(
            read("a/bin/MvcTestingAppManifest.json"),
            recorded(BOX_WORK),
            "the member it was copied from is a file of its own"
        );
        assert_eq!(rewritten(&stage, &items[..1], &one_tree()), Ok(Vec::new()));
        assert_eq!(read("a/bin/MvcTestingAppManifest.json"), recorded(PC_ROOT));
    }
}
