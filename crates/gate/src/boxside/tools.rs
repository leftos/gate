//! The repo's dotnet local tools, restored before the command of a routed run: the manifests `dotnet` would read for
//! the place folder, hashed together and compared with the work folder's `<work>.tools` record, so `dotnet tool
//! restore` runs in the place folder only when a manifest changed. The restore runs in a job of its own that ends every
//! process in it when the box's handle to it closes, so a box that dies or is killed takes the restore with it; its
//! two streams are forwarded like the command's. It ends when it ends, when a stop sets the run's stop signal, or when
//! a write to the box's own output fails, the client's connection gone; its job is terminated however it ends. A
//! restore that fails refuses the run with status 75, as the PowerShell wrapper's `Update-ToolRestore` does, so the
//! gate falls back to a local run.
//!
//! One tool restore runs at a time on a builder: two that fetch one new package at once collide in the builder user's
//! shared package folder. Each holds the builder's `tools.lock` from before it starts until its job holds no process
//! ([`restore_lock`]), and one whose lock cannot be had in time refuses the run rather than run without it.
//!
//! A run of a sent build also restores each project of that build the work folder holds, the same way but in a job of its
//! own ([`sent_restore_job_name`]) and with the command's token and environment, as it evaluates the repo's `MSBuild`:
//! the restore files a send leaves in a cold folder name the PC's package folder, so `dotnet test` would find no test
//! project ([`update_sent`]). It runs on every such run, `NuGet`'s own no-op check being the test of whether it has work
//! to do. One that fails refuses the run `sent` instead, so the PC runs it again without its `--no-build`.
//!
//! A run whose `PreRestore` restores a framework override runs those words the same way, in the sent restore's job
//! ([`update_pre`]); one that fails refuses the run `tools`, so the PC runs the command itself.

use std::cell::RefCell;
use std::convert::Infallible;
use std::ffi::OsString;
use std::fs;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use gate_router::{build_settings, escaped};
use gate_win32::{Job, PipedConsole, PipedLaunch, PipedSuspended, RestrictedToken};
use gate_wire::{PathForm, ordinal_upper, work_root};

use crate::boxside::forward::{DRAIN, Forwarders, OutputLock};
use crate::boxside::heartbeat;
use crate::boxside::inputs;
use crate::boxside::preflight::{Turn, Waited, locate, lock_waited};
use crate::boxside::run::{
    Beat, CLOSED_STATUS, FAILED_STATUS, FILE_FLAG_OPEN_REPARSE_POINT, HeldWorkLock, REFUSED_STATUS, Request, Stamp, Stopper, WaitEnd, Watched,
    Watching, before_the_job, box_variables, command_base_variables, end_job, refused_sent, said_stopped, take_lock,
};
use crate::boxside::stamping;
use crate::boxside::stop::{restore_job_name, sent_restore_job_name, terminate_and_wait};
use crate::console::Console;
use crate::environment::Variables;
use crate::remote::{Refusal, refused_line};
use crate::run::{ERROR_FILE_NOT_FOUND, Written, written};

/// The manifest names `dotnet` reads in one folder, the one under `.config` first, as `dotnet` looks for them.
const MANIFEST_NAMES: [&str; 2] = [r".config\dotnet-tools.json", "dotnet-tools.json"];
/// The words of the tool restore the box runs, after the `dotnet` it found.
const RESTORE_WORDS: [&str; 2] = ["tool", "restore"];
/// What the line after a tool restore calls it.
const TOOL_RESTORE: &str = "dotnet tool restore";
/// The hex digit of each hash byte's high nibble, the low nibble reading from the same table.
const HEX: &[u8; 16] = b"0123456789abcdef";
/// What follows the work folder's path in its tools record's, `{Work}.tools`; the interrupted-command clear removes the
/// record by it too.
pub(super) const TOOLS_SUFFIX: &str = ".tools";
/// What the box does instead when it cannot read the stop signal just before it starts the restore.
const STARTING_RESTORE: &str = "starting the restore";
/// The builder's dotnet tool restore lock, a file in its work root that is never deleted ([`restore_lock`]).
const RESTORE_LOCK_FILE: &str = "tools.lock";
/// What the box's lines call that lock.
const RESTORE_LOCK: &str = "dotnet tool restore lock";
/// How often a run opens the restore lock again while another run holds it.
const RESTORE_LOCK_POLL: Duration = Duration::from_millis(100);
/// How long a run waits for the restore lock another run holds before it is refused.
const RESTORE_LOCK_WAIT: Duration = Duration::from_mins(5);

use gate_router::GATE_FOLDER_MARK;
use gate_wire::pre_restore_line;
pub(crate) use gate_wire::tools_line;

/// The manifests `dotnet` would read for `place`: from `place` up to the work folder's root, never above it, each
/// folder's `.config\dotnet-tools.json` else its `dotnet-tools.json`, the folder itself first. Both are full paths and
/// `place` is at or below `work`, as the wrapper's `Get-ToolManifestPath` leaves them.
fn manifests(work: &Path, place: &Path) -> Vec<PathBuf> {
    let work_text = ordinal_upper(&work.to_string_lossy());
    let below = format!("{work_text}\\");
    let mut here = place.to_owned();
    let mut paths = Vec::new();
    loop {
        let here_text = ordinal_upper(&here.to_string_lossy());
        if here_text != work_text && !here_text.starts_with(&below) {
            break;
        }
        for name in MANIFEST_NAMES {
            let path = here.join(name);
            if path.is_file() {
                paths.push(path);
                break;
            }
        }
        if here_text == work_text {
            break;
        }
        here = match here.parent() {
            Some(parent) => parent.to_owned(),
            None => break,
        };
    }
    paths
}

/// The one hash of a walk's manifests, as the wrapper's `Get-ToolManifestHash` computes it: each manifest's path
/// relative to `work` — backslashes, the case of `place`'s spelling — and its bytes, in walk order, each followed by a
/// NUL byte, hashed with SHA-256 and written as lower-case hex. A change to any manifest, or to which manifests the
/// walk finds, changes it.
fn hash(paths: &[PathBuf], work: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    for path in paths {
        let relative = path.strip_prefix(work).map_err(|_| {
            format!(
                "gate: remote could not place the tool manifest {} under the work folder {}",
                path.display(),
                work.display()
            )
        })?;
        hasher.update(relative.to_string_lossy().as_bytes());
        hasher.update([0_u8]);
        let content = fs::read(path).map_err(|error| format!("gate: remote could not read the tool manifest {}: {error}", path.display()))?;
        hasher.update(&content);
        hasher.update([0_u8]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for &byte in &digest {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(hex)
}

/// The text of the record `record` beside the work folder, `<Work>.tools` or `<Work>.layout`, `Ok(None)` when there is
/// none: opened without following a link there and checked a plain file, as the work folder's lock is opened, so a
/// record that is a link, a folder or a file with more than one name is not read.
pub(super) fn read_record(record: &str) -> io::Result<Option<String>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(record)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    gate_win32::check_plain_file(&file)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(Some(text))
}

/// Writes `digest` at the record `<Work>.tools`; a failure is said and fails the run with status 1.
fn write_record(record: &str, digest: &str, console: &mut Console) -> Result<(), u32> {
    if let Err(error) = write_record_file(record, digest) {
        stamping::err(console, &format!("gate: remote could not write {record}: {error}"));
        return Err(FAILED_STATUS);
    }
    Ok(())
}

/// Writes `text` as the whole of `record`, without following a link there and only into a plain file, as the work
/// folder's lock is opened. The file is opened without truncating it and emptied only once it is checked, so a record
/// that is another file's second name is refused with that file's bytes untouched.
pub(super) fn write_record_file(record: &str, text: &str) -> io::Result<()> {
    written_record(record, text).map(drop)
}

/// [`write_record_file`], then the record flushed to the disk, so a box that dies right after finds it written.
pub(super) fn write_record_synced(record: &str, text: &str) -> io::Result<()> {
    written_record(record, text)?.sync_all()
}

/// The record `record`, written with `text` as [`write_record_file`] says, still open.
fn written_record(record: &str, text: &str) -> io::Result<fs::File> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(record)?;
    gate_win32::check_plain_file(&file)?;
    file.set_len(0)?;
    file.write_all(text.as_bytes())?;
    Ok(file)
}

/// How running the restore ended.
enum Restored {
    /// The restore ran to its end with this status.
    Status(i32),
    /// The run ended while the restore ran — a stop before or during it, or a client that closed the connection — with
    /// the status to answer, its line already said. No record is written.
    Ended(u32),
    /// The restore of a [`OneRestore`] that is `emptied` left processes in its job that could not be ended, its line
    /// already said. The run is refused whatever the restore's status was, and no record is written. Holds the message of
    /// a restore that could not be started, `None` for one that ran.
    Left(Option<String>),
}

/// How the restore's `dotnet`, once started, ended ([`ran`]).
enum Ran {
    /// It exited with `code` after `took`, its output drained. `kept` are the line of a leftover process that held its
    /// output open ([`Watched::drained`]), then the lines its wait had to say ([`Watched::kept`]), all unsaid: its job is
    /// ended first, and an `emptied` restore's is [`restore`]'s to end.
    Exited { code: u32, took: Duration, kept: Vec<String> },
    /// The box could not wait for it: the status to answer, its line already said.
    Unwatched(u32),
    /// A stop or a client that closed the connection ended it, its job ended and waited for: the status to answer, its
    /// line already said.
    Ended(u32),
}

/// The context a restore starts in.
#[derive(Clone, Copy)]
enum RestoreContext {
    /// The box's own token and environment, as a run's processes get it, for the tool restore.
    OfTheBox,
    /// The restricted token and the environment the command gets, for a restore that evaluates the repo's `MSBuild`.
    OfTheCommand,
}

/// One restore [`restore`] runs.
struct OneRestore<'a> {
    /// The words after the `dotnet` the box found.
    words: &'a [OsString],
    /// What the line after it calls it.
    called: &'a str,
    /// The name of the job of its own it runs in.
    job: String,
    /// The context it starts in.
    context: RestoreContext,
    /// Whether it is over only once its job holds no process, as the tool restore is, whose lock is let go then.
    emptied: bool,
}

/// The environment and the token a restore of `context` starts with, in the job named `job`; else why they cannot be made.
/// The token of [`RestoreContext::OfTheCommand`] has no fallback to the box's own, as a run with LFS content never runs
/// with that.
fn restore_context(context: RestoreContext, request: &Request<'_>, job: &str) -> Result<(Variables, Option<RestrictedToken>), String> {
    match context {
        RestoreContext::OfTheBox => Ok((box_variables(&request.engine_env), None)),
        RestoreContext::OfTheCommand => {
            let token = RestrictedToken::of_this_process().map_err(|error| format!("cannot make its restricted token: {error}"))?;
            Ok((command_base_variables(request, job)?, Some(token)))
        }
    }
}

/// The launch of `one`'s `dotnet` in `place`, the `dotnet` found on the box's `PATH`, in its context
/// ([`restore_context`]); else why it cannot be launched.
fn restore_launch(request: &Request<'_>, place: &Path, one: &OneRestore<'_>) -> Result<PipedLaunch, String> {
    let dotnet = locate("dotnet")?.ok_or_else(|| gate_win32::win32_message(ERROR_FILE_NOT_FOUND))?;
    let (variables, token) = restore_context(one.context, request, &one.job)?;
    let environment = variables.block().map_err(|error| format!("cannot build its environment: {error}"))?;
    match written(&dotnet, one.words, &variables) {
        Written::Line(application, command_line) => Ok(PipedLaunch {
            application,
            command_line,
            directory: place.to_owned(),
            environment,
            console: PipedConsole::Hidden,
            token,
        }),
        Written::Refused(line) | Written::NoShell(line) => Err(line),
    }
}

/// Runs `one`'s `dotnet` in `place`, in the job of its own it names, its two streams forwarded through the box's output
/// lock as the command's are, and sees it to its end: [`Restored::Status`] with the status it exited with, after a line
/// saying how long it ran, or [`Restored::Ended`] when a stop set the run's signal before or while it ran, when the box
/// could not wait for it, or when a write to the box's own output failed, the client's connection gone. `Err` carries the
/// message of a restore that could not be started. Its job kills on close, so a box that dies or is killed ends it, and
/// is terminated on every way out of here, so nothing dotnet started outlives the restore. One that is `emptied` also
/// has its job waited for, and is [`Restored::Left`] when that still holds a process, whether or not it could be started.
fn restore(request: &Request<'_>, place: &Path, one: &OneRestore<'_>, beat: &Beat<'_>, console: &mut Console) -> Result<Restored, String> {
    // A stop that came while the snapshot was checked out ends the run here, before dotnet is even looked for.
    if let Err(status) = before_the_job(beat.stop.look(STARTING_RESTORE), request.job, beat.lock, console) {
        return Ok(Restored::Ended(status));
    }
    let launch = restore_launch(request, place, one)?;
    let name = &one.job;
    let job = Job::create_kill_on_close(name).map_err(|error| format!("cannot create its job {name}: {error}"))?;
    let _stopper = Stopper { job: &job, armed: true };
    let ran = ran(&launch, one, &job, beat, console);
    let left = one.emptied && !matches!(ran, Ok(Ran::Ended(_))) && !emptied(&job, beat, console);
    if let Ok(Ran::Exited { took, kept, .. }) = &ran {
        // The job is ended by now, so a client that takes no more output cannot keep what dotnet left in it alive.
        Watched::say_kept(kept, console);
        // Said after the restore's own output and before any line saying it failed.
        stamping::err(console, &format!("gate: {} took {:.1} s", one.called, took.as_secs_f64()));
    }
    if left {
        return Ok(Restored::Left(ran.err()));
    }
    Ok(match ran? {
        Ran::Exited { code, .. } => Restored::Status(code.cast_signed()),
        Ran::Unwatched(status) | Ran::Ended(status) => Restored::Ended(status),
    })
}

/// Starts `launch`, the `dotnet` of `one`, in `job` and sees it to its end; `Err` as [`restore`] says. A process it left
/// in `job` when it exited is ended here, before anything says it held the output, unless `one` is `emptied`, whose
/// job [`restore`] ends and waits for.
fn ran(launch: &PipedLaunch, one: &OneRestore<'_>, job: &Job, beat: &Beat<'_>, console: &mut Console) -> Result<Ran, String> {
    let started = Instant::now();
    let PipedSuspended { suspended, stdout, stderr } = launch.start_suspended(job).map_err(|error| error.to_string())?;
    suspended.assign(job).map_err(|error| error.to_string())?;
    let running = suspended.resume().map_err(|error| error.to_string())?;
    let sink = crate::boxside::forward::Sink::Own {
        lock: beat.lock,
        gone: beat.gone,
    };
    let forwarders = Forwarders::start(stdout, stderr, stamping::forwarded(), sink).map_err(|error| {
        end_unless_emptied(one, job, console);
        format!("cannot read its output: {error}")
    })?;
    let watched = Watched {
        job,
        running: &running,
        forwarders,
        watching: Watching::Restore,
        kept: RefCell::default(),
    };
    // No ceiling watches the restore, so no kill ends its wait.
    Ok(match watched.wait(Some(&beat.stop), || None::<Infallible>, console) {
        WaitEnd::Failed { status, .. } => {
            Watched::say_kept(&watched.kept.take(), console);
            Ran::Unwatched(status)
        }
        WaitEnd::ClientGone => Ran::Ended(watched.client_gone(console)),
        WaitEnd::Exited { stopped: true, .. } => Ran::Ended(stopped(watched, beat.lock, console)),
        WaitEnd::Exited { code, stopped: false } => {
            let took = started.elapsed();
            let kept = watched.kept.take();
            let drained = watched.drained(console);
            end_unless_emptied(one, job, console);
            match drained {
                Ok(mut left) => {
                    left.extend(kept);
                    Ran::Exited { code, took, kept: left }
                }
                Err(status) => {
                    Watched::say_kept(&kept, console);
                    Ran::Ended(status)
                }
            }
        }
    })
}

/// Terminates the job of `one`, saying a terminate that failed, unless `one` is `emptied`, whose job [`emptied`] ends.
fn end_unless_emptied(one: &OneRestore<'_>, job: &Job, console: &mut Console) {
    if !one.emptied {
        end_job(job, console);
    }
}

/// Ends every process of `job` and waits until it holds none ([`terminate_and_wait`]); whether it holds none. One that
/// still holds a process, or that could not be ended, is said.
fn emptied(job: &Job, beat: &Beat<'_>, console: &mut Console) -> bool {
    match terminate_and_wait(job).map(|ending| beat.restore_ending(ending)) {
        Ok(ending) if ending.left == 0 => true,
        Ok(ending) => {
            let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
            ending.say(job.name(), console);
            false
        }
        Err(error) => {
            beat.say(console, &format!("gate: remote could not stop job {}: {error}", job.name()));
            false
        }
    }
}

/// Ends a restore a stop came during: its job terminated and waited for, then its readers drained and stopped, so no
/// line of the restore comes after the stop line, which is said last; status 1.
fn stopped(watched: Watched<'_>, lock: &OutputLock, console: &mut Console) -> u32 {
    let ending = terminate_and_wait(watched.job);
    watched.forwarders.drain(DRAIN);
    Watched::say_kept(&watched.kept.into_inner(), console);
    said_stopped(watched.job, ending, lock, console)
}

/// Restores the work folder's dotnet tools before the command runs: the manifests `dotnet` would read for `place`,
/// hashed and compared with the work folder's `<work>.tools` record, so nothing runs when there is no manifest or the
/// record already holds the hash, and `dotnet tool restore` runs in `place` when it must, one at a time on the builder
/// ([`restored_alone`]). `Ok` when nothing ran, the restore passed, or the record skipped it; else `Err` with the status
/// the run ends on, its lines already said: 75 when the restore failed, could not start, left a process that could not
/// be ended, or could not have its lock; 1 when a manifest could not be read, the record could not be written, a stop
/// came before or during the restore or the wait for its lock, or the box could not wait for the restore; 255 when the
/// client closed the connection during either.
pub(crate) fn update(request: &Request<'_>, work: &Path, place: &Path, beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    let paths = manifests(work, place);
    if paths.is_empty() {
        return Ok(());
    }
    let digest = match hash(&paths, work) {
        Ok(digest) => digest,
        Err(line) => {
            stamping::err(console, &line);
            return Err(FAILED_STATUS);
        }
    };
    let record = format!("{}{TOOLS_SUFFIX}", request.work);
    match read_record(&record) {
        // The record holds this walk's hash: the tools are the ones the command will read, so nothing runs.
        Ok(Some(text)) if text == digest => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => stamping::err(console, &format!("gate: remote could not read {record}: {error}; restoring the tools")),
    }
    restored_alone(request, place, beat, console)?;
    write_record(&record, &digest, console)
}

/// Runs `dotnet tool restore` in `place` holding the builder's restore lock ([`restore_lock`]), let go once the restore's
/// job holds no process. `Ok` when it passed; else `Err` with the status the run ends on, its lines already said, as
/// [`update`] says.
fn restored_alone(request: &Request<'_>, place: &Path, beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    let lock = restore_lock(request, beat, console)?;
    let words: Vec<OsString> = RESTORE_WORDS.into_iter().map(OsString::from).collect();
    let one = OneRestore {
        words: &words,
        called: TOOL_RESTORE,
        job: restore_job_name(request.job),
        context: RestoreContext::OfTheBox,
        emptied: true,
    };
    let restored = restore(request, place, &one, beat, console);
    drop(lock);
    let status = match restored {
        Ok(Restored::Status(0)) => return Ok(()),
        Ok(Restored::Status(status)) => status,
        Ok(Restored::Ended(status)) => return Err(status),
        Ok(Restored::Left(unstarted)) => {
            if let Some(message) = unstarted {
                stamping::err(console, &unstarted_line(&message));
            }
            return Err(refused_tools(request, &tools_line(request.key), beat, console));
        }
        Err(message) => {
            stamping::err(console, &unstarted_line(&message));
            FAILED_STATUS.cast_signed()
        }
    };
    stamping::err(console, &format!("gate: remote tool restore failed (status {status})"));
    Err(refused_tools(request, &tools_line(request.key), beat, console))
}

/// The line saying the tool restore could not be started, for the reason `message`.
fn unstarted_line(message: &str) -> String {
    format!("gate: remote could not start the dotnet tool restore: {message}")
}

/// Takes the builder's dotnet tool restore lock, `{root}\tools.lock` ([`take_lock`]), waiting up to [`RESTORE_LOCK_WAIT`]
/// while another run's restore holds it; a box that dies lets it go. `Err` with the status the run ends on, its lines
/// already said: as [`ended_waiting`] says when a stop or a gone client ended the wait, else 75 with the `tools` tag, as
/// the restore never runs without the lock.
fn restore_lock(request: &Request<'_>, beat: &Beat<'_>, console: &mut Console) -> Result<HeldWorkLock, u32> {
    let why = match work_root(request.work, PathForm::Windows) {
        None => format!("gate: remote could not tell the builder's root of {}", escaped(request.work)),
        Some(root) => {
            let path = Path::new(&root).join(RESTORE_LOCK_FILE);
            let bound = beat.lock_wait(RESTORE_LOCK_WAIT);
            let mut said = false;
            let turn = || lock_turn(&path.to_string_lossy(), request.job, (beat, &mut said), console);
            match lock_waited(turn, bound, RESTORE_LOCK_POLL) {
                Ok(Waited::Held(lock)) => return Ok(lock),
                Ok(Waited::Ended(status)) => return Err(status),
                Ok(Waited::RanOut) => format!("gate: remote the {RESTORE_LOCK} stayed held past {} s; nothing ran", bound.as_secs()),
                Err(line) => line,
            }
        }
    };
    beat.say(console, &why);
    Err(refused_tools(request, &tools_line(request.key), beat, console))
}

/// One turn of the wait for the restore lock at `path`: ended when a stop or a gone client ends the run of the job `job`
/// ([`ended_waiting`]), looked at before the lock is opened and again once it is taken, so nothing starts after either;
/// else held or busy, the first busy turn, which sets `said`, saying the run waits.
fn lock_turn(path: &str, job: &str, (beat, said): (&Beat<'_>, &mut bool), console: &mut Console) -> Result<Turn<HeldWorkLock, u32>, String> {
    if let Some(status) = ended_waiting(job, beat, console) {
        return Ok(Turn::Ended(status));
    }
    let turn = Turn::of(take_lock(path, RESTORE_LOCK, Stamp::NoUse, console)?);
    if matches!(turn, Turn::Held(_))
        && let Some(status) = ended_waiting(job, beat, console)
    {
        return Ok(Turn::Ended(status));
    }
    if matches!(turn, Turn::Busy) && !std::mem::replace(said, true) {
        beat.say(console, &format!("gate: remote waiting for the {RESTORE_LOCK}"));
    }
    Ok(turn)
}

/// The status the run of the job `job` ends on while it waits for the restore lock, its line said: 1 when a stop came, 255
/// when a probe of the box's stderr, or any write before it, found the client gone; `None` when it goes on.
fn ended_waiting(job: &str, beat: &Beat<'_>, console: &mut Console) -> Option<u32> {
    if let Err(status) = before_the_job(beat.stop.look(STARTING_RESTORE), job, beat.lock, console) {
        return Some(status);
    }
    heartbeat::probe_stderr(beat.lock, beat.gone);
    beat.client_gone().then(|| {
        beat.say(
            console,
            &format!("gate: remote the client closed the connection while waiting for the {RESTORE_LOCK}"),
        );
        CLOSED_STATUS
    })
}

/// Refuses the run with the `tools` tag, so the PC runs the command itself: the tag, then `line`, the line saying what
/// the work folder could not restore ([`tools_line`], [`pre_restore_line`]), under the beat lock; 75.
fn refused_tools(request: &Request<'_>, line: &str, beat: &Beat<'_>, console: &mut Console) -> u32 {
    // Held across both lines, so no heartbeat lands between the tag and the line it tags.
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    stamping::protocol(console, &refused_line(request.nonce, Refusal::Tools));
    stamping::err(console, line);
    REFUSED_STATUS
}

/// What the line after the restore for a framework override calls it ([`update_pre`]).
const PRE_RESTORE: &str = "restore for the framework override";

/// Restores the run's framework override before its command, when it has a `PreRestore`: the box's own `dotnet` run with
/// those words, their folder mark as `place`, in `place`, in the job of the sent restore ([`sent_restore_job_name`], as
/// the two never run at once) and with the command's token and environment, as it evaluates the repo's `MSBuild`. The command then keeps its
/// `--no-restore`, as the builder's implicit restore would not restore a framework a property sets. `Ok` when there is
/// none or it passed; else `Err` with the status the run ends on, its lines already said: 75 with the `tools` tag and
/// [`pre_restore_line`] when it failed or could not start, so the PC runs the command itself, whose own restore already
/// ran there; 1 when a stop came before or during it or the box could not wait for it; 255 when the client closed the
/// connection during it.
pub(crate) fn update_pre(request: &Request<'_>, place: &Path, beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    let Some(words) = &request.pre_restore else {
        return Ok(());
    };
    let folder = place.to_string_lossy();
    let words: Vec<OsString> = words.iter().map(|word| OsString::from(word.replace(GATE_FOLDER_MARK, &folder))).collect();
    let one = OneRestore {
        words: &words,
        called: PRE_RESTORE,
        job: sent_restore_job_name(request.job),
        context: RestoreContext::OfTheCommand,
        emptied: false,
    };
    match restore(request, place, &one, beat, console) {
        Ok(Restored::Status(0)) => return Ok(()),
        Ok(Restored::Status(status)) => stamping::err(console, &format!("gate: remote {PRE_RESTORE} failed (status {status})")),
        Ok(Restored::Ended(status)) => return Err(status),
        // Only an `emptied` restore is left, its line said.
        Ok(Restored::Left(_)) => {}
        Err(message) => stamping::err(console, &format!("gate: remote could not start the {PRE_RESTORE}: {message}")),
    }
    Err(refused_tools(request, &pre_restore_line(request.key), beat, console))
}

/// Restores the projects of the run's sent build before its command, when it has a `SentDigest`: each project the
/// sent-build record names ([`inputs::sent_projects`]) that the work folder holds, with `dotnet restore <project file>` and
/// the run's own settings ([`project_restore_words`]) in `place`, whose `global.json` so picks the SDK the command's does.
/// A project file the folder does not hold is skipped
/// silently: the record takes every restore file of an `obj` folder, so a renamed project's stale props would otherwise
/// refuse every send of that folder, and a run naming an absent project fails loudly by itself. `Ok` when nothing ran or
/// every restore passed; else `Err` with the status the run ends on, its lines already said: 75 with the `sent` tag when a
/// restore failed or could not start or the record could not be read, so the PC runs it again without its `--no-build`;
/// 1 when a stop came before or during a restore or the box could not wait for it; 255 when the client closed the
/// connection during it.
pub(crate) fn update_sent(request: &Request<'_>, place: &Path, beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    let Some(sent) = request.sent_digest else {
        return Ok(());
    };
    let projects = match inputs::sent_projects(request.work, sent, &request.trees()) {
        Ok(projects) => projects,
        Err(why) => {
            stamping::err(console, &format!("gate: remote could not read the sent-build record: {}", escaped(&why)));
            let line = format!(
                "gate: remote build sent to work folder {} cannot run: its sent-build record cannot be read",
                request.key
            );
            return Err(refused_sent(request, &line, beat, console));
        }
    };
    for project in projects {
        // Below the work folder itself: on a pair the record's paths carry their tree.
        let file = Path::new(request.work).join(project.replace('/', "\\"));
        if file.is_file() {
            restore_project(request, place, (&project, &file), beat, console)?;
        }
    }
    Ok(())
}

/// The words after `dotnet` of the restore of the project at `file` for the run whose first command's words are
/// `command`: quiet, as a real restore's chatter would reach a caller's captured output on every sent run, and with the
/// command's configuration and runtime, as a bare restore evaluates as Debug and would lose a Release-conditional
/// package, and rewriting a warm folder's assets without the runtime target can break a later `--no-build -r <rid>`.
/// The framework is not passed, as a restore covers every target framework the project itself names; a framework
/// override a property sets is restored by the run's pre-restore instead ([`update_pre`]).
fn project_restore_words(file: &Path, command: &[String]) -> Vec<OsString> {
    let settings = build_settings(command);
    let mut words = vec![
        OsString::from("restore"),
        file.as_os_str().to_owned(),
        OsString::from("--verbosity"),
        OsString::from("quiet"),
    ];
    if let Some(configuration) = settings.configuration {
        words.push(OsString::from(format!("-p:Configuration={configuration}")));
    }
    if let Some(runtime) = settings.runtime {
        words.extend([OsString::from("-r"), OsString::from(runtime)]);
    }
    words
}

/// Restores the project at `file`, the `/`-separated `project` below the work folder, as [`update_sent`] says.
fn restore_project(request: &Request<'_>, place: &Path, (project, file): (&str, &Path), beat: &Beat<'_>, console: &mut Console) -> Result<(), u32> {
    let shown = escaped(project);
    stamping::err(console, &format!("gate: restoring {shown} on the builder for the sent build"));
    let command = request.commands.first().map_or(&[][..], Vec::as_slice);
    let words = project_restore_words(file, command);
    let one = OneRestore {
        words: &words,
        called: &format!("dotnet restore of {shown}"),
        job: sent_restore_job_name(request.job),
        context: RestoreContext::OfTheCommand,
        emptied: false,
    };
    match restore(request, place, &one, beat, console) {
        Ok(Restored::Status(0)) => return Ok(()),
        Ok(Restored::Status(status)) => stamping::err(console, &format!("gate: remote restore of {shown} failed (status {status})")),
        Ok(Restored::Ended(status)) => return Err(status),
        // Only an `emptied` restore is left, its line said.
        Ok(Restored::Left(_)) => {}
        Err(message) => stamping::err(console, &format!("gate: remote could not start the dotnet restore of {shown}: {message}")),
    }
    let line = format!(
        "gate: remote build sent to work folder {} cannot run: the builder could not restore {shown}",
        request.key
    );
    Err(refused_sent(request, &line, beat, console))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its folders or files must fail loudly")]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{hash, manifests, project_restore_words, tools_line};

    /// [`project_restore_words`] of the file `F` for a run of `command`, as text.
    fn words_for(command: &[&str]) -> Vec<String> {
        let command: Vec<String> = command.iter().map(|word| (*word).to_owned()).collect();
        project_restore_words(Path::new("F"), &command)
            .into_iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn project_restore_words_follow_the_run_s_configuration_and_runtime() {
        const QUIET: [&str; 4] = ["restore", "F", "--verbosity", "quiet"];
        const RELEASE: &str = "-p:Configuration=Release";
        let cases: [(&[&str], &[&str]); 8] = [
            (&["dotnet", "test", "F"], &[]),
            (&["dotnet", "test", "-c", "Release"], &[RELEASE]),
            (&["dotnet", "test", "--configuration=Release"], &[RELEASE]),
            (&["dotnet", "test", "-r", "win-x64"], &["-r", "win-x64"]),
            (&["dotnet", "test", "-c", "Release", "-r", "win-x64"], &[RELEASE, "-r", "win-x64"]),
            (&["dotnet", "test", "-f", "net10.0"], &[]),
            (&["fake-tool", "-c", "Release", "-r", "win-x64"], &[]),
            (&[], &[]),
        ];
        for (command, extra) in cases {
            let expected: Vec<&str> = QUIET.iter().chain(extra).copied().collect();
            assert_eq!(words_for(command), expected, "{command:?}");
        }
    }

    /// A folder for one test, removed when it ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let folder = crate::test_support::temp_dir().join(format!("gate-tools-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).expect("the scratch folder can be made");
            Scratch(folder)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Writes `content` at `path`, making its folder; the path.
    fn write(path: &Path, content: &str) -> PathBuf {
        fs::create_dir_all(path.parent().expect("a manifest has a folder")).expect("the manifest's folder can be made");
        fs::write(path, content).expect("the manifest can be written");
        path.to_owned()
    }

    #[test]
    fn walk_prefers_config_manifest_in_each_folder() {
        let scratch = Scratch::new("walk_prefers_config_manifest_in_each_folder");
        let work = scratch.0.join("work");
        let place = work.join("src");
        write(&place.join("dotnet-tools.json"), "other");
        let config = write(&place.join(".config").join("dotnet-tools.json"), "config");
        let root = write(&work.join(".config").join("dotnet-tools.json"), "root");

        assert_eq!(
            manifests(&work, &place),
            [config, root],
            "the folder itself first, `.config` beating its sibling"
        );
    }

    #[test]
    fn walk_goes_from_place_up_to_work_and_never_above() {
        let scratch = Scratch::new("walk_goes_from_place_up_to_work_and_never_above");
        let work = scratch.0.join("work");
        let place = work.join("src").join("app");
        write(&scratch.0.join("dotnet-tools.json"), "above");
        let root = write(&work.join("dotnet-tools.json"), "root");
        let leaf = write(&place.join("dotnet-tools.json"), "leaf");

        assert_eq!(manifests(&work, &place), [leaf, root], "the manifest above the work folder is never read");
    }

    /// What the hash case writes at the work folder's root.
    const ROOT_MANIFEST: &str = "{a:1}";
    /// What the hash case writes in the place folder.
    const LEAF_MANIFEST: &str = "{b:2}";
    /// The SHA-256 of the two manifests above, in walk order, each preceded by its path relative to the work folder
    /// and a NUL byte and followed by a NUL byte, as lower-case hex. Pinned byte for byte, so a change to the layout
    /// fails this test.
    const TWO_MANIFEST_HASH: &str = "d18ab9d11f29d935ae2bb8caa7b5905850752f40fc658848796577c4c812c158";

    #[test]
    fn hash_layout_is_relative_path_nul_bytes_nul() {
        let scratch = Scratch::new("hash_layout_is_relative_path_nul_bytes_nul");
        let work = scratch.0.join("work");
        let place = work.join("src");
        write(&work.join(".config").join("dotnet-tools.json"), ROOT_MANIFEST);
        write(&place.join("dotnet-tools.json"), LEAF_MANIFEST);
        let walk = manifests(&work, &place);

        assert_eq!(walk, [place.join("dotnet-tools.json"), work.join(".config").join("dotnet-tools.json")]);
        assert_eq!(hash(&walk, &work), Ok(TWO_MANIFEST_HASH.to_owned()), "the path, a NUL, the bytes, a NUL");
    }

    #[test]
    fn hash_reports_a_manifest_it_cannot_read() {
        let scratch = Scratch::new("hash_reports_a_manifest_it_cannot_read");
        let work = scratch.0.join("work");
        // A folder where a manifest's file is expected: `fs::read` refuses a folder, which the walk itself never adds.
        let folder = work.join("dotnet-tools.json");
        fs::create_dir_all(&folder).expect("the folder can be made");

        let refused = hash(std::slice::from_ref(&folder), &work);
        let said = refused.expect_err("a manifest that cannot be read is an error");
        assert!(
            said.starts_with(&format!("gate: remote could not read the tool manifest {}: ", folder.display())),
            "{said:?}"
        );
    }

    #[test]
    fn hash_reports_a_manifest_outside_the_work_folder() {
        let scratch = Scratch::new("hash_reports_a_manifest_outside_the_work_folder");
        let work = scratch.0.join("work");
        let elsewhere = write(&scratch.0.join("dotnet-tools.json"), ROOT_MANIFEST);

        let refused = hash(std::slice::from_ref(&elsewhere), &work);
        let said = refused.expect_err("a manifest outside the work folder is an error");
        assert_eq!(
            said,
            format!(
                "gate: remote could not place the tool manifest {} under the work folder {}",
                elsewhere.display(),
                work.display()
            )
        );
    }

    #[test]
    fn tools_line_text() {
        assert_eq!(
            tools_line("app-1a2b3c4d"),
            "gate: remote work folder app-1a2b3c4d could not restore its dotnet tools"
        );
    }
}
