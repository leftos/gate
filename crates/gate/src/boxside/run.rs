//! `gate box run`: the work folder's lock taken, the subfolder checked, the snapshot checked out, the repo's dotnet tools
//! restored, the command started in the payload's job with its output forwarded, the tree it left committed back, the
//! outputs of a passed command packed ([`crate::boxside::outputs`]), and the command's status passed whole, as the
//! PowerShell wrapper's `Invoke-Run` does. git starts suspended in a kill-on-close job of its own and is waited for
//! within its step's bound, ended once the client is gone or a stop came unless it writes the shared bare repository
//! ([`preflight::run_git`]); what git writes is forwarded line by line under the box's output lock, as the command's
//! output is, so no heartbeat lands inside a line of git's. The command runs on a console whose code pages are UTF-8
//! ([`Utf8Console`]), or, when it cannot have one, on the box's default code page, which the box says and never fails
//! the run for.
//!
//! The payload is data: it is refused unless well formed, and runs nothing but its command and writes nothing but the
//! work folder's own files. The command, and whatever it writes into the work folder, `.git` included, is the user's
//! own code running as the user, and is trusted. The box's git runs with no hooks and no file-system monitor only so
//! that a repository's own hooks or monitor, such as one a build installed, do not run in it.

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gate_args::BoxSeams;
use gate_router::escaped;
use gate_watchdog::Kill;
use gate_win32::Job;
use gate_wire::Payload;

use crate::answer::USAGE_STATUS;
use crate::boxside::drain;
use crate::boxside::preflight::Failed;
use crate::boxside::slots;
use crate::boxside::stamping;
use crate::boxside::stop::STOPPED;
use crate::console::Console;
use crate::remote::{Refusal, refused_line};

mod asked;
mod back;
mod beat;
mod command_env;
pub(super) mod desktop_run;
mod flow;
mod launching;
mod layout;
mod records;
mod venv;
mod warm;
mod watching;
mod work_git;

use asked::{LOCK_REFUSED_LINE, Repo, repo_name_of, spared_below};
use back::{
    BackFailed, RunOutputs, back_commit_failed, back_commits_failed, back_commits_line, cut_status, ended_before, layout_refused, no_back_commits,
    outputs_packed, reports_brought_back, said,
};
use command_env::{
    ACCESS_DENIED, LFS_OWN_TOKEN, command_token, own_token_line, resolved_blender, resolved_command, resolved_engine, with_blender,
    with_git_bin_first, with_unreal,
};
use desktop_run::{DesktopEnd, DesktopTake};
use flow::{One, Prepared, in_work_folder, no_head, prepared};
use launching::{Launched, Pipes, command, create_stop_event, look, wait_for_path};
use layout::{
    NotLaidOut, clear_work, hold_folder, inputs_matched, layout_changed, layout_refused_alone, plain_tree, removed, sent_matched, swept,
    work_and_place, write_layout,
};
use records::{
    CLEAR_TRIES, CLEAR_WAIT, ceiling_record, command_spent, cut, ended_whole, gap_spent, interrupted, ran_written, record_step, remaining_budget,
    removed_if_clean, unopened_job_line, written_command_record, written_retrying,
};
use venv::venvs_cleared;
use warm::{WARM_WRITE_WAIT, WARM_WRITE_WAITS, ran_command, warm_up};
use watching::{Started, watch, watch_of};
use work_git::WorkStop;

pub(super) use asked::Request;
pub(super) use beat::{Beat, Folders, StopSignal};
pub(super) use command_env::{box_run_job, box_variables, command_base_variables, with_safe_directory};
pub(super) use flow::Of;
pub(super) use launching::{Look, Stopper, before_the_job, job_made, said_stopped, stopped_before_start};
pub(super) use layout::{HeldWorkLock, Laid, NotTaken, Stamp, full_path, lay_out_alone, refused_sent, take_lock, take_work_lock};
pub(super) use records::{Interrupted, command_record, ended_clean, ran_record, read_command_record, record_failed, unstarted_record_removed};
pub(super) use warm::{At, CommandLines, Commands, each_command, job_name_freed, stopped_status};
pub(super) use watching::{Ran, WaitEnd, Watched, Watching};
pub(super) use work_git::WorkGit;

#[cfg(test)]
use command_env::{GIT_CONFIG_COUNT, GODOT_PATH, PATH_VARIABLE, UE_ROOT, handed_job, with_path_first, without_engine};

#[cfg(test)]
use records::{INTERRUPTED_SLACK, is_cut};

#[cfg(test)]
use work_git::BackGit;

#[cfg(any(doc, test))]
use command_env::command_variables;

#[cfg(doc)]
use crate::boxside::preflight;

#[cfg(doc)]
use command_env::{restricted_token, with_event_log_off};

#[cfg(doc)]
use records::renewed_empty;

/// The status of a run refused: another run still holds the work folder after a wait, the work folder's dotnet tools
/// could not be restored, or the run asked for the builder's desktop and could not have it.
pub(super) const REFUSED_STATUS: u32 = 75;
/// The status of a run the box failed on its own, and of a passed command whose tree could not be committed back.
pub(super) const FAILED_STATUS: u32 = 1;
/// The status of a command that could not be started.
const NOT_STARTED: u32 = 127;
/// The status of a run whose client closed the connection: the box stopped the job and exits as a lost connection does.
pub(super) const CLOSED_STATUS: u32 = 255;

/// The git step that deletes a repo's back ref ([`WorkGit::clear_back_ref`]).
const BACK_REF_RESET: &str = "back ref reset";
/// The most a listing of a tree's changed paths may print ([`WorkGit::tree_changes`]).
const TREE_LISTING: usize = 1024 * 1024;

/// Why a run's checkout did not end with its snapshot checked out.
enum NotCheckedOut {
    /// A git step failed, or the client went, as the line says.
    Failed(Failed),
    /// The run's LFS content is not what its snapshot needs, for this reason: refused `lfs`, so the PC runs it.
    Refused(String),
    /// The run's LFS scratch folder could not be made, for this reason: refused `lfs`, so the PC runs it.
    NoScratch(String),
    /// A commit stage's `Head` commit is not in its repo after the fetch, as this line says ([`no_head`]): refused
    /// `layout`, so the PC runs the stage's hooks itself.
    NoHead(String),
}

impl From<Failed> for NotCheckedOut {
    fn from(failed: Failed) -> NotCheckedOut {
        NotCheckedOut::Failed(failed)
    }
}
/// How long one wait for a watched process's exit lasts before the box looks again whether the client is still there
/// and, for the restore, whether a stop came.
pub(super) const WAIT_STEP: Duration = Duration::from_millis(100);
/// What the box does instead when it cannot read the stop signal just before it starts the command.
const STARTING_COMMAND: &str = "starting the command";
/// How often the park seam looks for its path, and how long it looks before the launch goes on.
const PARK_STEP: Duration = Duration::from_millis(20);
const PARK_LIMIT: Duration = Duration::from_secs(600);
/// The reason the console seam gives for the failure it forces.
const FORCED: &str = "the test seam --test-box-console forced the failure";
/// The Win32 errors of an open refused because another process has the file open.
pub(super) const SHARING_VIOLATION: i32 = 32;
pub(super) const LOCK_VIOLATION: i32 = 33;
/// The Win32 error `CreateProcessW` gives when the box's own job refuses breakaway, among other refusals.
const ERROR_ACCESS_DENIED: u32 = 5;
/// `FILE_FLAG_OPEN_REPARSE_POINT`: opens a link or junction itself, never its target.
pub(super) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
/// `FILE_FLAG_BACKUP_SEMANTICS`: lets a folder be opened.
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
/// `FILE_SHARE_READ | FILE_SHARE_WRITE`: the work folder is held sharing everything but deletion, so it cannot be
/// removed, renamed or replaced while held.
const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
/// The warm record of the work folder `work`, `{work}.warm`: the hash of the warm-up file whose commands last passed
/// in it, written once they all did and removed whenever the folder's state changes under it.
pub(super) fn warm_record(work: &str) -> String {
    format!("{work}{WARM_SUFFIX}")
}

/// What follows the work folder's path in its warm record's ([`warm_record`]).
const WARM_SUFFIX: &str = ".warm";
/// What follows the work folder's path in its interrupted-command record's ([`command_record`]).
const COMMAND_SUFFIX: &str = ".command";
/// What follows the work folder's path in its ran record's ([`ran_record`]).
const RAN_SUFFIX: &str = ".ran";
/// What follows the interrupted-command record's name in the empty record made beside it to replace one that cannot
/// be read ([`renewed_empty`]).
const RENEWING_SUFFIX: &str = ".new";
/// The SID of the Administrators group, which owns what an elevated box makes.
const ADMINISTRATORS_SID: &str = "S-1-5-32-544";

/// Runs the payload's command in its work folder and returns the status: the command's own whole 32-bit code, 127
/// when it could not be started, 75 when another run still holds the work folder once the wait for it is over
/// ([`take_work_lock`]), it could not be laid out for the run's repos, its dotnet tools could not be restored or the
/// run asked for the builder's desktop and could not have it
/// ([`desktop_run`]: the console's session is read before the checkout and again under the desktop lock), 2 for a
/// payload or a word refused, a failing git step's status, 1 when the box failed, the tree of a passed command could
/// not be committed back or a passed command's outputs are not brought back, or 255 when the client closed the
/// connection and the box stopped the job, or never started it. A warm-up's payload runs its commands in order instead
/// and brings nothing back ([`warm_up`]).
/// Once the subfolder is checked, a heartbeat goes to stderr every period, 5 s unless `seams` set it, until the run
/// ends; `seams` may also make the command's console fail, or park its launch.
pub(crate) fn run(payload: &Payload, seams: &BoxSeams, console: &mut Console) -> u32 {
    let started = started_at(seams);
    let _stamps = stamping::Stamps::begin();
    stamping::err(console, &stamping::root_line());
    let request = match Request::read(payload) {
        Ok(request) => request,
        Err(line) => {
            stamping::err(console, &line);
            return u32::from(USAGE_STATUS);
        }
    };
    // This box holds no `--lock` locks: a run holding one is refused rather than run without it, before it is admitted
    // or takes the work folder.
    if request.run_lock.is_some() {
        stamping::protocol(console, &refused_line(request.nonce, Refusal::Lock));
        stamping::err(console, LOCK_REFUSED_LINE);
        return REFUSED_STATUS;
    }
    // Held until the run returns, its command and back commit done, so a drain counts the run as going.
    let _admitted = match admitted(payload, &request, seams, console) {
        Ok(admitted) => admitted,
        Err(status) => {
            // A drain that could not be read or written fails the run as a lock that could not be taken does.
            if status == FAILED_STATUS {
                no_back_commits(&request, console);
            }
            return status;
        }
    };
    // A session whose slot lapsed and was taken takes a free one, else the run is refused as its preflight would be.
    let taken = match slots::run_taken(request.work, payload, (&run_command(&request), request.job), seams, console) {
        Ok(taken) => taken,
        Err(status) => {
            if status == FAILED_STATUS {
                no_back_commits(&request, console);
            }
            return status;
        }
    };
    // Held until the run returns; the command does not inherit it, so no process it leaves running keeps the work
    // folder busy.
    let _lock = match take_work_lock(request.lock, request.key, seams, console) {
        Ok(lock) => lock,
        Err(NotTaken::ClientGone) => return CLOSED_STATUS,
        Err(NotTaken::Busy) => {
            stamping::protocol(console, &refused_line(request.nonce, Refusal::Busy));
            stamping::err(console, &crate::remote::busy_line(request.key));
            return REFUSED_STATUS;
        }
        Err(NotTaken::Failed(line)) => {
            stamping::err(console, &line);
            no_back_commits(&request, console);
            return FAILED_STATUS;
        }
    };
    // Made once the lock is held and only when the session holds a claim, so a second call of the session refused busy
    // leaves the live run's slot alone, and dropped at every later end of the run, before its admission and so while
    // its session is held: the session's builder slot is let go.
    let _slot = taken.holds.then(|| slots::Release::at_end(request.work, payload));
    // A run the console cannot take is refused before the checkout; the stage before the command reads it again.
    if request.desktop.is_some()
        && let Err(status) = desktop_run::console_takes_it(&request, seams, console)
    {
        return status;
    }
    // Made as soon as the lock is held and kept for the run, so a stop that comes before the job exists, during the
    // checkout, is kept for the look just before the job is created.
    let stop = match create_stop_event(request.job, console) {
        // Shared with the run's git, whose waits look at it ([`WorkGit::shared`]).
        Ok(stop) => Rc::new(stop),
        Err(status) => {
            no_back_commits(&request, console);
            return status;
        }
    };
    match in_work_folder(&request, &stop, (seams, started, taken.admitted.as_deref()), console) {
        Ok(status) | Err(status) => status,
    }
}

/// When the run verb started, taken as it starts: shifted by `--test-box-start-shift-ms` when `seams` give it, earlier
/// for a positive shift and later for a negative one; a shift the clock cannot take, which the seam's parse refuses,
/// leaves the start as taken.
fn started_at(seams: &BoxSeams) -> Instant {
    let now = Instant::now();
    seams
        .start_shift_ms
        .and_then(|shift| {
            let by = Duration::from_millis(shift.unsigned_abs());
            if shift >= 0 { now.checked_sub(by) } else { now.checked_add(by) }
        })
        .unwrap_or(now)
}

/// Whether a command the box killed for `kill`, in a run whose verb started at `started` under the payload's ceiling
/// of `ceiling` seconds, has its failure outputs packed: only for a ceiling kill (tagged `timed-out`), and only while at
/// least the larger of 60 s and the ceiling remains before the box's estimate of the PC's backstop of the run call, five
/// ceilings and 60 s from `started`, so the PC's backstop never cuts the call during the pack.
fn pack_after_kill(kill: Kill, started: Instant, ceiling: Option<u64>) -> bool {
    let Some(ceiling) = ceiling.map(Duration::from_secs) else {
        return false;
    };
    let minute = Duration::from_secs(60);
    let backstop = ceiling.saturating_mul(5).saturating_add(minute);
    !kill.is_backstop() && started.elapsed().saturating_add(ceiling.max(minute)) <= backstop
}

/// The run of `request`, from `payload`, passed through the drain ([`drain::passed`]) as the session `payload` names,
/// its command text each command's words joined by spaces and a warm-up's commands by ` && `, its job the run's: the
/// guard to hold until the run returns, or the status to exit with, its lines said.
fn admitted(payload: &Payload, request: &Request<'_>, seams: &BoxSeams, console: &mut Console) -> Result<drain::Admitted, u32> {
    drain::passed(request.work, payload, Some((&run_command(request), request.job)), seams, console)
}

/// The run's command text as its drain session and builder slot record it: its commands' words, each command's joined
/// by spaces, the commands by ` && `.
fn run_command(request: &Request<'_>) -> String {
    request.commands.iter().map(|words| words.join(" ")).collect::<Vec<_>>().join(" && ")
}

/// Terminates the job of a process the box no longer watches, saying a terminate that failed.
pub(super) fn end_job(job: &Job, console: &mut Console) {
    if let Err(error) = job.terminate(STOPPED) {
        stamping::err(console, &format!("gate: and could not terminate the job {}: {error}", job.name()));
    }
}

/// Says the box's own failure; status 1.
pub(super) fn failed(console: &mut Console, problem: &str) -> u32 {
    stamping::err(console, &format!("gate: the gate failed while running the command: {problem}"));
    FAILED_STATUS
}

/// Says the start failure of `word`, found as `resolved`, with the system's `message`, as `gate run` says it; 127.
fn not_started(console: &mut Console, word: &str, resolved: Option<&Path>, message: &str) -> u32 {
    let resolved = resolved.map(|path| path.to_string_lossy().into_owned());
    match resolved.filter(|resolved| resolved != word) {
        Some(resolved) => stamping::err(
            console,
            &format!("gate: could not start {} ({}): {message}", escaped(word), escaped(&resolved)),
        ),
        None => stamping::err(console, &format!("gate: could not start {}: {message}", escaped(word))),
    }
    NOT_STARTED
}

/// The failure of a fetch that left the snapshot of `repo` out of its repository: the wrapper's line on a run of one
/// repo, and one naming the repo on a pair run; its status 1.
fn missing_snapshot(repo: &Repo<'_>) -> Failed {
    let sha = repo.snapshot;
    let line = match &repo.name {
        None => format!("gate: remote snapshot {sha} is not in the work folder's repository after the fetch"),
        Some(name) => format!("gate: remote snapshot {sha} is not in the repository of {name} after the fetch"),
    };
    Failed { line, status: FAILED_STATUS }
}

/// The failure of git `step` whose forwarded output found the client gone: the run ends as it ends when the command's
/// forwarded output finds it gone, with [`CLOSED_STATUS`], git having already ended. The line names git once, though a
/// tree-readying step's name starts with it.
pub(super) fn client_gone(step: &str) -> Failed {
    let step = step.strip_prefix("git ").unwrap_or(step);
    Failed {
        line: format!("gate: remote the client closed the connection during git {step}"),
        status: CLOSED_STATUS,
    }
}

#[cfg(test)]
mod interrupted_tests;

#[cfg(test)]
mod tests;
