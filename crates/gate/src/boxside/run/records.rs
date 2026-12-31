//! The work folder's `.command` and `.ran` records, the interrupted-command record and the warm-up budgets.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::thread;
use std::time::{Duration, SystemTime};

use gate_router::escaped;
use gate_win32::{Job, Make, Share};
use gate_wire::PathForm;

use crate::boxside::boot;
use crate::boxside::preflight;
use crate::boxside::run::{
    Beat, COMMAND_SUFFIX, FAILED_STATUS, NotLaidOut, RAN_SUFFIX, RENEWING_SUFFIX, Ran, SHARING_VIOLATION, WARM_WRITE_WAIT, WARM_WRITE_WAITS,
    hold_folder, removed,
};

#[cfg(doc)]
use crate::boxside::run::WorkGit;
use crate::boxside::stamping;
use crate::boxside::stop::terminate_and_wait;
use crate::boxside::tools;
use crate::console::Console;

/// The seconds of a warm-up's budget a wait of `wall` time between two commands spends: a fifth of it, as a command
/// is charged at least ([`command_spent`]), so the whole warm-up's wall time stays near five budgets.
pub(super) fn gap_spent(wall: Duration) -> f64 {
    wall.as_secs_f64() / 5.0
}

/// Writes `text` as the whole of the warm record `record` ([`tools::write_record_file`], which shares it with no one),
/// trying again after `between` while another process has it open, as a preflight reading it may, at most
/// [`WARM_WRITE_WAITS`] times; else the last try's error.
pub(super) fn written_retrying(record: &str, text: &str, between: impl FnMut()) -> io::Result<()> {
    retried(|| tools::write_record_file(record, text), between)
}

/// What `step`, an open of a record beside the work folder, gave, tried again after `between` while another process
/// has the record open, as a preflight reading it may, at most [`WARM_WRITE_WAITS`] times; else the last try's error.
fn retried<T>(mut step: impl FnMut() -> io::Result<T>, mut between: impl FnMut()) -> io::Result<T> {
    let mut waits = 0;
    loop {
        match step() {
            Err(error) if error.raw_os_error() == Some(SHARING_VIOLATION) && waits < WARM_WRITE_WAITS => {
                between();
                waits += 1;
            }
            done => return done,
        }
    }
}

/// The interrupted-command record of the work folder `work`, `{work}.command`: `{UTC start} {job}`, written once a
/// command is in its job, still suspended, and removed only when it never ran ([`unstarted_record_removed`]) or once it
/// ended without its run being cut ([`removed_if_clean`]). So a record found by a later run is of a command that was
/// ended mid-run, or whose box died before it let it run, and that run clears what it left
/// ([`WorkGit::cleared_interrupted`]).
pub(in crate::boxside) fn command_record(work: &str) -> String {
    format!("{work}{COMMAND_SUFFIX}")
}

/// The ceiling reading of the work folder `work`, `{work}.ceiling`, beside it: the file a command under the box's
/// ceiling reads its ceiling and load-adjusted seconds from ([`CEILING_FILE_VARIABLE`]).
pub(super) fn ceiling_record(work: &Path) -> PathBuf {
    let mut record = work.as_os_str().to_owned();
    record.push(".ceiling");
    PathBuf::from(record)
}

/// Writes the interrupted-command record `record` for a command suspended in the job `job`, flushed to the disk, tried
/// again while another process holds it ([`retried`]).
pub(super) fn written_command_record(record: &str, job: &str) -> io::Result<()> {
    let text = format!("{} {job}", boot::round_trip(jiff::Timestamp::now()));
    retried(|| tools::write_record_synced(record, &text), || thread::sleep(WARM_WRITE_WAIT))
}

/// The ran record of the work folder `work`, `{work}.ran`: the UTC start, in RFC 3339, of the first command of a run or
/// a warm-up started in the folder since it was laid out, written just before the command is resumed ([`ran_written`]),
/// taken back when that resume fails, and removed with the warm record when a run lays the folder out again or a tree
/// in it is made anew ([`WorkGit::lay_out`], [`preflight::ready_tree`]). The preflight says the folder new while no
/// plain file is at its ran record, as no command has started there, so a folder a run laid out for a command that
/// never started stays new until a command starts in it.
pub(in crate::boxside) fn ran_record(work: &str) -> String {
    format!("{work}{RAN_SUFFIX}")
}

/// Writes the ran record of the work folder `work` ([`ran_record`]) for a command about to be resumed, unless a plain
/// file is there already, as the warm record is written ([`tools::write_record_file`]), tried again while another
/// process holds it ([`retried`]). A write that fails is said under the box's output lock and changes nothing else: the
/// command runs all the same, and the next preflight says the folder new once more. Whether this call made the record,
/// one a failed write left part way included, for the caller to remove when the command never runs.
pub(super) fn ran_written(work: &str, beat: &Beat<'_>, console: &mut Console) -> bool {
    let record = ran_record(work);
    let stands = || fs::symlink_metadata(&record).is_ok_and(|metadata| metadata.is_file());
    // Written once: a folder that has run keeps its record, so a warm folder's runs cost no write.
    if stands() {
        return false;
    }
    let start = boot::round_trip(jiff::Timestamp::now());
    let written = retried(|| tools::write_record_file(&record, &start), || thread::sleep(WARM_WRITE_WAIT));
    // Said when it fails; the command's run stands.
    let _ = record_step(written, "write", &record, beat, console);
    stands()
}

/// Whether the command whose wait just ended with an exit ended clean: the run's stop signal unset when read now, as a
/// stop ends the command with an exit of its own, and the client still there. A signal that cannot be read is no clean
/// end.
pub(in crate::boxside) fn ended_clean(beat: &Beat<'_>) -> bool {
    !beat.client_gone() && matches!(beat.stop.event.is_set(), Ok(false))
}

/// Whether the run was cut ([`is_cut`]): its client went, or its stop signal reads as set now. Every failed-set pack
/// after a cut reads it.
pub(super) fn cut(beat: &Beat<'_>) -> bool {
    is_cut(beat.client_gone(), beat.stop.event.is_set())
}

/// Whether a run whose client went when `gone` and whose stop signal read `stop` was cut: a gone client or a stop read
/// as set cuts it; a signal that cannot be read is no stop.
pub(super) fn is_cut(gone: bool, stop: io::Result<bool>) -> bool {
    gone || stop.is_ok_and(|set| set)
}

/// Removes the interrupted-command record `record` once the command that `ran` ended without its run being cut
/// ([`cut`]), so a signal that cannot be read counts here as it does for the packs; a removal that fails is said under
/// the box's output lock and changes nothing else.
pub(super) fn removed_if_clean(record: &str, ran: &Ran, beat: &Beat<'_>, console: &mut Console) {
    if matches!(ran, Ran::Exited(_) | Ran::NotStarted(_)) && !cut(beat) {
        // Said when it fails; the run's status stands.
        let _ = record_step(preflight::remove_entry(Path::new(record)), "remove", record, beat, console);
    }
}

/// How much earlier than the recorded start a file may have been written and still count as an interrupted command's:
/// the slack for a clock stepped back and for times a file system keeps coarsely.
pub(super) const INTERRUPTED_SLACK: Duration = Duration::from_secs(60);
/// How many times the clear tries a file another process holds without delete sharing, and how long it waits between.
pub(super) const CLEAR_TRIES: u32 = 5;
pub(super) const CLEAR_WAIT: Duration = Duration::from_millis(500);

/// What an interrupted-command record says: the time from which a file counts as the command's, `None` to count every
/// file, and the job to end first, `None` for none.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::boxside) struct Interrupted {
    pub(super) since: Option<SystemTime>,
    pub(in crate::boxside) job: Option<String>,
}

impl Interrupted {
    /// Reads the record `text` of the work folder whose key is `key` at `now`: `{start} {job}`, the start a UTC time and
    /// the job one of the work folder's job names, the key in any case ([`gate_wire::is_recorded_job_name`]); a file
    /// counts from the earlier of the start and `now`, less [`INTERRUPTED_SLACK`]. A record of any other form, an empty
    /// one included, counts every file and names no job.
    pub(in crate::boxside) fn read(text: &str, key: &str, now: SystemTime) -> Interrupted {
        let parsed = text.split_once(' ').and_then(|(start, job)| {
            let start: jiff::Timestamp = start.parse().ok()?;
            gate_wire::is_recorded_job_name(job, key, PathForm::Windows).then(|| (SystemTime::from(start), job.to_owned()))
        });
        match parsed {
            Some((start, job)) => Interrupted {
                since: start.min(now).checked_sub(INTERRUPTED_SLACK),
                job: Some(job),
            },
            None => Interrupted { since: None, job: None },
        }
    }
}

/// What the interrupted-command record of the work folder `work`, whose payload's key is `key`, says
/// ([`Interrupted::read`]); `None` when there is none. The record is read as the tools record is, tried again while
/// another process holds it ([`retried`]). One that is not UTF-8 is of no form; one that cannot be read otherwise (a link, a
/// folder, a file of more than one name) is replaced by an empty record ([`renewed_empty`]), so it is of no form too
/// and a clear cut short still finds it: neither ends a job, and the clear takes every file. Else why the record could
/// not be read, removed or written.
pub(super) fn interrupted(work: &str, key: &str) -> Result<Option<Interrupted>, NotLaidOut> {
    let record = command_record(work);
    let text = match read_command_record(&record) {
        Ok(None) => return Ok(None),
        Ok(Some(text)) => text,
        Err(error) if error.raw_os_error() == Some(SHARING_VIOLATION) => {
            return Err(NotLaidOut::Refused(format!("cannot read {record}: {error}")));
        }
        Err(_) => {
            renewed_empty(&record)?;
            String::new()
        }
    };
    Ok(Some(Interrupted::read(&text, key, SystemTime::now())))
}

/// The text of the interrupted-command record `record`, `None` when there is none: read as the tools record is, never
/// through a link, tried again while another process holds it ([`retried`]); one that is not UTF-8 reads as empty, a
/// record of no form. Else why it could not be read.
pub(in crate::boxside) fn read_command_record(record: &str) -> io::Result<Option<String>> {
    match retried(|| tools::read_record(record), || thread::sleep(WARM_WRITE_WAIT)) {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(Some(String::new())),
        read => read,
    }
}

/// Puts an empty interrupted-command record, flushed to the disk, at `record` in place of one that cannot be read:
/// made new beside it in its folder, held as itself ([`hold_folder`]), and renamed over it by handle
/// ([`gate_win32::rename_beneath`]), so some record stands at the name at every instant and a clear cut short still
/// finds one. A folder or a link at the name is removed first, as itself, never followed. Else why not.
pub(super) fn renewed_empty(record: &str) -> Result<(), NotLaidOut> {
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_WRITE};
    let path = Path::new(record);
    let not_written = |error: &dyn std::fmt::Display| NotLaidOut::Refused(format!("cannot write {record}: {error}"));
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(OsStr::to_str)) else {
        return Err(not_written(&"it has no folder or no name"));
    };
    if fs::symlink_metadata(path).is_ok_and(|entry| entry.is_dir() || entry.file_type().is_symlink()) {
        removed(path)?;
    }
    let folder = hold_folder(&parent.to_string_lossy()).map_err(NotLaidOut::Refused)?;
    let beside = format!("{name}{RENEWING_SUFFIX}");
    // One a box that died mid-renewal left is no record: it goes first.
    removed(&parent.join(&beside))?;
    let made = gate_win32::open_beneath_as(&folder, &beside, FILE_GENERIC_WRITE | DELETE, Share::NoDelete, Make::NewFile)
        .and_then(|file| file.sync_all().map(|()| file))
        .and_then(|file| gate_win32::rename_beneath(&file, &folder, name));
    made.map_err(|error| not_written(&error))
}

/// The line the clear says when the job its record names exists but cannot be opened, `job` escaped.
pub(super) fn unopened_job_line(job: &str) -> String {
    format!(
        "gate: remote: the recorded job {} could not be opened (access denied); the clear goes on without ending it",
        escaped(job)
    )
}

/// What a step that removes or writes (`what`) the warm record `record` did: on a failure, the line saying it could
/// not, said under the box's output lock, and `Err` with status 1.
pub(super) fn record_step(done: io::Result<()>, what: &str, record: &str, beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    done.map_err(|error| record_failed(what, record, &error, beat, console))
}

/// A step that removes or writes (`what`) a record `record` beside the work folder failed with `error`: the line
/// saying so, said under the box's output lock; status 1.
pub(in crate::boxside) fn record_failed(what: &str, record: &str, error: &io::Error, beat: &Beat<'_>, console: &mut Console) -> u32 {
    let line = format!("gate: remote could not {what} {}: {}", escaped(record), escaped(&error.to_string()));
    beat.say(console, &line);
    FAILED_STATUS
}

/// Removes the record `record` of a command that never ran, its interrupted-command record, so no later run takes it
/// for one ended mid-run, or the ran record its run wrote; a removal that fails is said
/// ([`record_failed`]) and changes nothing else.
pub(in crate::boxside) fn unstarted_record_removed(record: &str, beat: &Beat<'_>, console: &mut Console) {
    if let Err(error) = preflight::remove_entry(Path::new(record)) {
        // Said; the run's own failure is its answer.
        let _ = record_failed("remove", record, &error, beat, console);
    }
}

/// Ends every process a warm-up's command left in its `job` and waits until it holds none ([`terminate_and_wait`]),
/// so the next command's job, which takes the same name, finds none of that name still alive; what the job still
/// holds, or why it could not be ended, is said under the box's output lock.
pub(super) fn ended_whole(job: &Job, beat: &Beat<'_>, console: &mut Console) {
    let ending = terminate_and_wait(job);
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    match ending {
        Ok(ending) => ending.say(job.name(), console),
        Err(error) => stamping::err(console, &format!("gate: remote could not end job {}: {error}", job.name())),
    }
}

/// The whole seconds of a warm-up's `budget` left once its commands have spent `spent` seconds of it, rounded up and
/// at least 1; `None` once nothing is left.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the payload bounds the budget to 2^31 - 1, which an f64 holds exactly, and what is left is positive and at most the budget"
)]
pub(super) fn remaining_budget(budget: u64, spent: f64) -> Option<u64> {
    let left = budget as f64 - spent;
    // A positive amount rounded up is at least 1.
    (left > 0.0).then(|| left.ceil() as u64)
}

/// The seconds of a warm-up's budget one command spent: the load-adjusted seconds its ceiling counted, but at least a
/// fifth of its `wall` time, so the whole warm-up's wall time stays near five budgets as each command's backstop
/// keeps one command's; its wall time when there are none because the sampler failed and the clock stopped.
pub(super) fn command_spent(adjusted: Option<f64>, wall: Duration) -> f64 {
    let wall = wall.as_secs_f64();
    adjusted.map_or(wall, |adjusted| adjusted.max(wall / 5.0))
}
