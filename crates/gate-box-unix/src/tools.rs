//! The repo's dotnet local tools, restored before the command of a routed run, as the Windows box restores them: the
//! manifests `dotnet` would read for the place folder, hashed together and compared with the work folder's
//! `<work>.tools` record, so `dotnet tool restore` runs in the place folder only when a manifest changed. The restore
//! runs along the login shell's `PATH` as the leader of a process group of its own, recorded in `<work>.tools.pgid` so
//! `box stop` ends it, both its streams forwarded like the command's, with no deadline; a client gone ends it. A restore
//! that fails or cannot start refuses the run with status 75 and the `tools` tag, so the PC runs the command itself.
//!
//! No two tool restores of one builder overlap: each runs under the builder-wide lock [`RESTORE_LOCK`]
//! ([`run_lock::held`]), as two that fetch one new package at once collide in the box user's shared package folder. The
//! lock is taken only for a restore that is due and let go once the restore's group has ended; a lock that stays held
//! past its bound, or cannot be taken, refuses the run as a failed restore does.
//!
//! A run whose `PreRestore` restores a framework override then runs `dotnet` with those words in the place folder the
//! same way, under the same group record and job, with the caller's `Env` pairs and the run's build-server settings as
//! the command gets them; it refuses the same way when it fails or cannot start, with its own line after the tag.

use std::cell::Cell;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gate_wire::{Refusal, build_server_settings, pre_restore_line, refused_line, tools_line};
use sha2::{Digest, Sha256};

use crate::command::{signals_reset, stopped_line, stopped_why, with_folder};
use crate::console::{Forwarding, GAT, LineSink, Output, Stamp, Stream};
use crate::files::{self, HeldLock};
use crate::git::CLOSED_STATUS;
use crate::lines::{Along, FAILED_STATUS, NUGET_SCRATCH_VARIABLE};
use crate::process::{self, EndedBy, Ending, Forward, GroupRecord, NotRan, Ran, Watch, run_watched};
use crate::run::{REFUSED_STATUS, Request, Unready};
use crate::run_lock;

/// The manifest names `dotnet` reads in one folder, the one under `.config` first, as `dotnet` looks for them.
const MANIFEST_NAMES: [&str; 2] = [".config/dotnet-tools.json", "dotnet-tools.json"];
/// How long the restore's group has, once asked to end with `SIGTERM`, before `SIGKILL`: the command's grace.
const END_GRACE: Duration = Duration::from_secs(2);
/// The line said when a leftover process still holds the restore's output open once it ended, as the Windows box says
/// it.
const LEFTOVER: &str = "gate: remote the restore's output is still held open by a leftover process; stopped reading";
/// The builder-wide lock around every tool restore: its underscore keeps it from ever being a `--lock` name.
const RESTORE_LOCK: &str = "dotnet_tools";
/// How long a tool restore waits for [`RESTORE_LOCK`].
pub(crate) const RESTORE_LOCK_WAIT: Duration = Duration::from_secs(300);

/// The locks a tool restore runs under.
pub(crate) struct Locks<'l> {
    /// The run's work lock, held.
    pub(crate) work: &'l HeldLock,
    /// How long the restore waits for [`RESTORE_LOCK`], and how it beats meanwhile.
    pub(crate) restore: run_lock::Bound,
}

/// The manifests `dotnet` would read for `place`: from `place` up to the work folder `work`, never above it, each
/// folder's `.config/dotnet-tools.json` else its `dotnet-tools.json`, the folder itself first. `place` is at or below
/// `work`, both absolute.
fn manifests(work: &Path, place: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut here = Some(place);
    while let Some(folder) = here.filter(|folder| folder.starts_with(work)) {
        if let Some(found) = MANIFEST_NAMES.iter().map(|name| folder.join(name)).find(|path| path.is_file()) {
            paths.push(found);
        }
        if folder == work {
            break;
        }
        here = folder.parent();
    }
    paths
}

/// The work folder `work` and the manifests `dotnet` would read for `place`, both resolved first, every link on their
/// way followed: `dotnet` reads from its physical working folder up. Else why a folder could not be resolved.
fn walk(work: &Path, place: &Path) -> io::Result<(PathBuf, Vec<PathBuf>)> {
    let (work, place) = (fs::canonicalize(work)?, fs::canonicalize(place)?);
    let paths = manifests(&work, &place);
    Ok((work, paths))
}

/// The group record of the restore in the work folder `work`, `<work>.tools.pgid`, which `box stop` reads and the
/// next run looks at before its first git step.
pub(crate) fn tools_group_record(work: &str) -> String {
    format!("{work}.tools.pgid")
}

/// The job a restore of the run's job `job` is recorded under, `<job>-tools`.
fn tools_job(job: &str) -> String {
    format!("{job}-tools")
}

/// The one hash of a walk's manifests: each manifest's path relative to `work`, `/`-separated, and its bytes, in walk
/// order, each followed by a NUL byte, hashed with SHA-256 and written as lower-case hex. A change to any manifest, or
/// to which manifests the walk finds, changes it. The record is the box's own, so its text need not match the Windows
/// box's. Else the line saying which manifest could not be read.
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
        hasher.update(relative.as_os_str().as_bytes());
        hasher.update([0_u8]);
        let content = fs::read(path).map_err(|error| format!("gate: remote could not read the tool manifest {}: {error}", path.display()))?;
        hasher.update(&content);
        hasher.update([0_u8]);
    }
    Ok(hasher.finalize().iter().fold(String::with_capacity(64), |mut hex, byte| {
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
        hex
    }))
}

/// How running the restore ended.
enum Restored {
    /// It exited with this status.
    Exited(i32),
    /// A signal ended it, a `box stop`'s among them.
    Signalled(i32),
    /// It could not be started, for this.
    NotStarted(String),
    /// The run ends with this status, its lines said: the client is gone, a `box stop` had marked the run, so the restore
    /// never ran, or the box could not see the restore to its end.
    Ended(u8),
}

/// Restores the work folder's dotnet tools before the command runs, under the work lock `locks.work`: the manifests
/// `dotnet` would read for `place` ([`manifests`]), hashed ([`hash`]) and compared with the record `<work>.tools`, so nothing
/// runs when there is no manifest or the record already holds the hash; else `dotnet tool restore` runs in `place`,
/// along `along` and under the builder-wide lock ([`restored_alone`]), and its hash is written to the record
/// ([`files::replace_plain`]) once it exits 0. Its lines are said through `output`.
///
/// # Errors
///
/// How the run ends, its lines said: refused when the restore exited nonzero or could not start, after the failed
/// line, the `tools` tag and [`tools_line`], said together, or when the builder-wide lock was not taken
/// ([`restore_lock`]); status 1 when a manifest could not be read, the record
/// could not be written, a signal ended the restore, a `box stop` came before it started ([`stopped_line`]), or the box
/// could not see it to its end; 255 when the client
/// closed the connection during it or the wait for the lock.
pub(crate) fn update<S: LineSink + 'static>(
    request: &Request<'_>,
    place: &Path,
    locks: &Locks<'_>,
    along: Along<'_>,
    output: &Arc<Output<S>>,
) -> Result<(), Unready> {
    // Bounded by the main repo's tree: the work folder itself on a run of one repo, `<work>/<leaf>` on a pair run.
    let (work, paths) = walk(Path::new(request.tree()), place).map_err(|error| {
        let line = format!(
            "gate: remote could not resolve the work folder {} or the folder {}: {error}",
            request.tree(),
            place.display()
        );
        Unready::Ended(said(output, &[&line], FAILED_STATUS))
    })?;
    if paths.is_empty() {
        return Ok(());
    }
    let digest = hash(&paths, &work).map_err(|line| Unready::Ended(said(output, &[&line], FAILED_STATUS)))?;
    let record = format!("{}.tools", request.work);
    match files::read_plain(Path::new(&record), files::RECORD_LIMIT) {
        // The record holds this walk's hash: the tools are the ones the command will read, so nothing runs.
        Ok(text) if text == digest.as_bytes() => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            // A note: the restore runs, and its record is written anew.
            let _ = output.say(
                Stream::Err,
                GAT,
                &format!("gate: remote could not read {record}: {error}; restoring the tools"),
            );
        }
    }
    let status = match restored_alone(request, place, locks, &tool_restore(along), output)? {
        Restored::Exited(0) => return record_written(&record, &digest, locks.work, output).map_err(Unready::Ended),
        Restored::Exited(status) => status,
        Restored::Signalled(signal) => {
            let line = format!("gate: remote tool restore failed (signal {signal})");
            return Err(Unready::Ended(said(output, &[&line], FAILED_STATUS)));
        }
        Restored::NotStarted(why) => {
            let line = format!("gate: remote could not start the dotnet tool restore: {why}");
            let _ = output.say(Stream::Err, GAT, &line);
            i32::from(FAILED_STATUS)
        }
        Restored::Ended(status) => return Err(Unready::Ended(status)),
    };
    let _ = output.say(Stream::Err, GAT, &format!("gate: remote tool restore failed (status {status})"));
    Err(refused_tools(request, &tools_line(request.key), output))
}

/// [`restored`] under the builder-wide lock [`RESTORE_LOCK`], taken first ([`restore_lock`]) and let go as soon as it
/// returns, its group ended; a group that outlives its kill keeps the lock's holder record, so the next taker waits on.
///
/// # Errors
///
/// How the run ends when the lock was not taken, its lines said and nothing started.
fn restored_alone<S: LineSink + 'static>(
    request: &Request<'_>,
    place: &Path,
    locks: &Locks<'_>,
    restoring: &Restoring<'_>,
    output: &Arc<Output<S>>,
) -> Result<Restored, Unready> {
    let held = restore_lock(request, locks.restore, output)?;
    let ran = restored(request, place, locks.work, restoring, output);
    drop(held);
    Ok(ran)
}

/// The builder-wide lock [`RESTORE_LOCK`], waited for within `bound` ([`run_lock::held`]). Its holder record names the
/// restore's job `<job>-tools` and `<work>.tools`, whose `.pgid` is the restore's group record
/// ([`tools_group_record`]), so a taker after this box died waits until the restore's group has ended.
///
/// # Errors
///
/// How the run ends, its lines said: 255 when the client went during the wait; refused when the lock stayed held past
/// `bound` or could not be taken, after the line saying so, the `tools` tag and [`tools_line`].
fn restore_lock<S: LineSink>(request: &Request<'_>, bound: run_lock::Bound, output: &Output<S>) -> Result<run_lock::RunLock, Unready> {
    let asked = run_lock::Asked {
        name: RESTORE_LOCK,
        root: Path::new(&request.root),
        own: run_lock::HolderRecord {
            job: tools_job(request.job),
            work: format!("{}.tools", request.work),
            repo: request.repo.to_owned(),
            pc: request.pc.to_owned(),
            pid: std::process::id(),
            started_ms: 0,
        },
        live: run_lock::group_live,
    };
    let line = match run_lock::held(&asked, output, bound) {
        run_lock::Waited::Took(held) => return Ok(held),
        run_lock::Waited::Gone => return Err(Unready::Ended(CLOSED_STATUS)),
        run_lock::Waited::RanOut => run_lock::ran_out_line(RESTORE_LOCK, bound.total),
        run_lock::Waited::Failed(why) => run_lock::failed_line(RESTORE_LOCK, &why),
    };
    let _ = output.say(Stream::Err, GAT, &line);
    Err(refused_tools(request, &tools_line(request.key), output))
}

/// Refuses the run with the `tools` tag, so the PC runs the command itself: the tag and `line`, the line saying what
/// the work folder could not restore ([`tools_line`], [`pre_restore_line`]), said together so no heartbeat lands
/// between the tag and the line it tags; [`Unready::Refused`].
fn refused_tools<S: LineSink>(request: &Request<'_>, line: &str, output: &Output<S>) -> Unready {
    let tag = refused_line(request.nonce, Refusal::Tools);
    said_as(output, &[(Stamp::Bare, &tag), (GAT, line)], REFUSED_STATUS);
    Unready::Refused
}

/// What the lines about the restore for a framework override call it ([`update_pre`]).
const PRE_RESTORE: &str = "restore for the framework override";

/// Restores the run's framework override before its command, when it has a `PreRestore`: the box's own `dotnet` run
/// with those words, their folder mark as `place`, in `place`, along `along` and with the caller's `Env` pairs and the
/// build-server settings of the command's run `gate-box-<nonce>` ([`restored`]), after the tool restore and under its
/// group record and job, as the two run one after the other. The command then keeps its `--no-restore`, as `dotnet`'s implicit restore would not
/// restore a framework a property sets. `Ok` when there is none or it exited 0.
///
/// # Errors
///
/// How the run ends, its lines said: refused when the restore exited nonzero or could not start, after the failed or
/// could-not-start line, the `tools` tag and [`pre_restore_line`], said together, so the PC runs the command itself,
/// whose own restore ran there; status 1 when a signal ended the restore, a `box stop` came before it started
/// ([`stopped_line`]) or the box could not see it to its end; 255
/// when the client closed the connection during it.
pub(crate) fn update_pre<S: LineSink + 'static>(
    request: &Request<'_>,
    place: &Path,
    lock: &HeldLock,
    along: Along<'_>,
    output: &Arc<Output<S>>,
) -> Result<(), Unready> {
    let Some(words) = &request.pre_restore else {
        return Ok(());
    };
    let words = with_folder(words, place);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let run = format!("gate-box-{}", request.nonce);
    let restoring = Restoring {
        words: &words,
        called: PRE_RESTORE,
        env: &request.env,
        run: Some(&run),
        along,
    };
    match restored(request, place, lock, &restoring, output) {
        Restored::Exited(0) => return Ok(()),
        Restored::Exited(status) => {
            let _ = output.say(Stream::Err, GAT, &format!("gate: remote {PRE_RESTORE} failed (status {status})"));
        }
        Restored::Signalled(signal) => {
            let line = format!("gate: remote {PRE_RESTORE} failed (signal {signal})");
            return Err(Unready::Ended(said(output, &[&line], FAILED_STATUS)));
        }
        Restored::NotStarted(why) => {
            let _ = output.say(Stream::Err, GAT, &format!("gate: remote could not start the {PRE_RESTORE}: {why}"));
        }
        Restored::Ended(status) => return Err(Unready::Ended(status)),
    }
    Err(refused_tools(request, &pre_restore_line(request.key), output))
}

/// Writes `digest` as the whole of the record `record` while the work lock `lock` is held; a failure is said and
/// fails the run with status 1.
fn record_written<S: LineSink>(record: &str, digest: &str, lock: &HeldLock, output: &Output<S>) -> Result<(), u8> {
    let written = match lock.still_held() {
        Ok(true) => files::replace_plain(Path::new(record), digest.as_bytes()).map_err(|failure| failure.to_string()),
        Ok(false) => Err(format!("the work folder lock {} is no longer held", lock.path().display())),
        Err(error) => Err(format!("the work folder lock {} could not be looked at: {error}", lock.path().display())),
    };
    written.map_err(|why| said(output, &[&format!("gate: remote could not write {record}: {why}")], FAILED_STATUS))
}

/// One restore [`restored`] runs.
struct Restoring<'r> {
    /// The words after `dotnet`.
    words: &'r [&'r str],
    /// What its lines call it: `<called> took`, `could not see the <called> to its end`.
    called: &'r str,
    /// The caller's pairs it is given, set last as the command's are; none for the tool restore.
    env: &'r [(String, String)],
    /// The run whose build-server settings it is given after the caller's pairs, as the command is
    /// ([`build_server_settings`]); `None` for the tool restore, which is given none.
    run: Option<&'r str>,
    /// What it is found along: the login shell's `PATH`, the run's `TMPDIR`, the builder's `NuGet` scratch folder and the
    /// blender names it never inherits.
    along: Along<'r>,
}

/// The tool restore along `along`: `dotnet tool restore`, given no caller's pairs and no build-server settings.
fn tool_restore(along: Along<'_>) -> Restoring<'_> {
    Restoring {
        words: &["tool", "restore"],
        called: "dotnet tool restore",
        env: &[],
        run: None,
        along,
    }
}

/// The `dotnet` of `restoring` run in `place`, its `PWD`: its words, found along `along.path`, its `TMPDIR` `along.tmp` and its
/// [`NUGET_SCRATCH_VARIABLE`] `along.nuget_scratch` when given, each of `along.blender_names` removed from the
/// environment it inherits, then `restoring.env` set, then the build-server settings of `restoring.run` when there is one,
/// each first removing every inherited or given name that
/// differs from it only in ASCII case, as the command's environment does.
fn restore_command(place: &Path, restoring: &Restoring<'_>) -> Command {
    let along = restoring.along;
    let mut command = Command::new("dotnet");
    command.args(restoring.words).current_dir(place);
    process::with_path(&mut command, along.path);
    if let Some(tmp) = along.tmp {
        command.env("TMPDIR", tmp);
    }
    command.env("PWD", place);
    if let Some(scratch) = along.nuget_scratch {
        command.env(NUGET_SCRATCH_VARIABLE, scratch);
    }
    // No Blender for a restore: the box's own value of a blender name never reaches it.
    for name in along.blender_names {
        command.env_remove(name);
    }
    // The caller's pairs last, as the command gets them, so a caller's pair for a blender name is kept.
    for (name, value) in restoring.env {
        command.env(name, value);
    }
    for (name, value) in restoring.run.map(build_server_settings).into_iter().flatten() {
        let given = restoring.env.iter().map(|(set, _)| OsString::from(set));
        for set in std::env::vars_os().map(|(set, _)| set).chain(given) {
            if set.to_str().is_some_and(|set| set.eq_ignore_ascii_case(name)) {
                command.env_remove(&set);
            }
        }
        command.env(name, value);
    }
    command
}

/// Runs `dotnet` as [`restore_command`] gives it for `restoring` in `place`, as the leader of a process group of its
/// own recorded in `<work>.tools.pgid` under the job `<job>-tools`, which `box stop` reads; both its streams forwarded
/// through `output`, no deadline, and a client gone ending its group. A restore that exited or was ended by a signal is
/// followed by the line of a leftover still holding its output open when one did, then a line saying how long it ran.
fn restored<S: LineSink + 'static>(
    request: &Request<'_>,
    place: &Path,
    lock: &HeldLock,
    restoring: &Restoring<'_>,
    output: &Arc<Output<S>>,
) -> Restored {
    let record =
        GroupRecord::new(PathBuf::from(tools_group_record(request.work)), &tools_job(request.job), lock).stoppable(request.work, request.job);
    let called = restoring.called;
    let mut command = restore_command(place, restoring);
    // SAFETY: the closure runs in the child between fork and exec and only resets the umask, signal dispositions and the
    // mask with async-signal-safe calls ([`signals_reset`]), as the command's does.
    unsafe {
        command.pre_exec(signals_reset);
    }
    // Set once the restore's readers started: a failure before it, its group record not readied included, means the
    // restore never ran, which falls back as a start that failed does.
    let ran_at_all = Cell::new(false);
    let on_started = |_group: i32| ran_at_all.set(true);
    let watch = Watch {
        cap: 0,
        deadline: None,
        ending: Ending::TermThenKill(END_GRACE),
        output: Some(Arc::clone(output) as Arc<dyn Forwarding>),
        forward: Forward::Both(GAT, GAT),
        ends_on_gone: true,
        record: Some(&record),
        check: None,
        on_started: Some(&on_started),
        on_leader_exit: None,
        processes: None,
    };
    let started = Instant::now();
    let ran = match run_watched(command, &watch) {
        Ok(ran) => ran,
        Err(NotRan::Start(error)) => return Restored::NotStarted(error.to_string()),
        Err(NotRan::Setup(why) | NotRan::Failed(why)) if !ran_at_all.get() && !output.client_gone() => {
            return Restored::NotStarted(why);
        }
        Err(not) if output.client_gone() => {
            drop(not);
            return Restored::Ended(CLOSED_STATUS);
        }
        Err(NotRan::Stopped { job }) => return Restored::Ended(said(output, &[&stopped_line(&job)], FAILED_STATUS)),
        Err(not) => {
            let line = format!("gate: remote could not see the {called} to its end: {}", unran(not));
            return Restored::Ended(said(output, &[&line], FAILED_STATUS));
        }
    };
    if output.client_gone() || ran.ended_by == Some(EndedBy::Gone) {
        return Restored::Ended(CLOSED_STATUS);
    }
    ended_said(&ran, called, started.elapsed(), output);
    match (ran.status.code(), ran.status.signal()) {
        (Some(code), _) => Restored::Exited(code),
        (None, Some(signal)) => Restored::Signalled(signal),
        (None, None) => Restored::Ended(said(
            output,
            &[&format!("gate: remote could not see the {called} to its end: it gave no status")],
            FAILED_STATUS,
        )),
    }
}

/// Says the line of a leftover process still holding the restore's output open when `ran` says one did and the client
/// is there, then the line saying `called` took `took` s, as the Windows box does: the leftover line before the took
/// line, both after the restore's own output and before any line saying it failed.
fn ended_said<S: LineSink>(ran: &Ran, called: &str, took: Duration, output: &Output<S>) {
    if ran.leftover && !output.client_gone() {
        let _ = output.say(Stream::Err, GAT, LEFTOVER);
    }
    let line = format!("gate: {called} took {:.1} s", took.as_secs_f64());
    let _ = output.say(Stream::Err, GAT, &line);
}

/// Why the runner gave no exit for the restore, `not`.
fn unran(not: NotRan) -> String {
    match not {
        NotRan::Setup(why) | NotRan::Failed(why) => why,
        NotRan::Stopped { job } => stopped_why(&job),
        NotRan::Start(error) => error.to_string(),
        NotRan::TimedOut { group } => format!("its process group {group} ran past its deadline"),
        NotRan::OverCap => "it printed more than the box keeps".to_owned(),
    }
}

/// Says `lines` on stderr together, stamped `gat`, unless the client is gone; `status`.
fn said<S: LineSink>(output: &Output<S>, lines: &[&str], status: u8) -> u8 {
    let lines: Vec<(Stamp, &str)> = lines.iter().map(|line| (GAT, *line)).collect();
    said_as(output, &lines, status)
}

/// Says `lines` on stderr together, each as its stamp says, unless the client is gone; `status`.
fn said_as<S: LineSink>(output: &Output<S>, lines: &[(Stamp, &str)], status: u8) -> u8 {
    if !output.client_gone() {
        let lines: Vec<(Stream, Stamp, &str)> = lines.iter().map(|(stamp, line)| (Stream::Err, *stamp, *line)).collect();
        let _ = output.say_together(&lines);
    }
    status
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its folders or files must fail loudly")]
mod tests {
    use std::fs;
    use std::os::unix::process::ExitStatusExt;
    use std::path::{Path, PathBuf};
    use std::process::ExitStatus;
    use std::sync::Arc;
    use std::time::Duration;

    use super::{LEFTOVER, ended_said, hash, manifests, walk};
    use crate::console::{Forwarding, Output, RecordingSink, Stream};
    use crate::process::Ran;

    /// A folder for one test, removed when it ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let folder = std::env::temp_dir().join(format!("gate-box-unix-tools-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).expect("the scratch folder can be made");
            Scratch(fs::canonicalize(&folder).expect("the scratch folder resolves"))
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

    #[test]
    fn walk_goes_up_from_the_physical_folder_of_a_linked_place() {
        let scratch = Scratch::new("walk_goes_up_from_the_physical_folder_of_a_linked_place");
        let work = scratch.0.join("work");
        let physical = work.join("a").join("b").join("sub");
        fs::create_dir_all(&physical).expect("the place's physical folder is made");
        std::os::unix::fs::symlink(&physical, work.join("link")).expect("the link is made");
        let between = write(&work.join("a").join("dotnet-tools.json"), "between");
        let root = write(&work.join("dotnet-tools.json"), "root");

        let (resolved, paths) = walk(&work, &work.join("link")).expect("the folders resolve");

        assert_eq!(resolved, work);
        assert_eq!(paths, [between, root], "the walk climbs the physical folders, as dotnet does");
    }

    /// What the hash case writes at the work folder's root.
    const ROOT_MANIFEST: &str = "{a:1}";
    /// What the hash case writes in the place folder.
    const LEAF_MANIFEST: &str = "{b:2}";
    /// The SHA-256 of the two manifests above, in walk order, each preceded by its `/`-separated path relative to the
    /// work folder and a NUL byte and followed by a NUL byte, as lower-case hex. Pinned byte for byte, so a change to
    /// the layout fails this test.
    const TWO_MANIFEST_HASH: &str = "0c781a7292327af9970c10d24fe75d73770bbe42c2f0a381d59f93d94909fa1a";

    #[test]
    fn hash_layout_is_relative_path_nul_bytes_nul() {
        let scratch = Scratch::new("hash_layout_is_relative_path_nul_bytes_nul");
        let work = scratch.0.join("work");
        let place = work.join("src");
        write(&work.join(".config").join("dotnet-tools.json"), ROOT_MANIFEST);
        write(&place.join("dotnet-tools.json"), LEAF_MANIFEST);
        let walked = manifests(&work, &place);

        assert_eq!(walked, [place.join("dotnet-tools.json"), work.join(".config").join("dotnet-tools.json")]);
        assert_eq!(
            hash(&walked, &work),
            Ok(TWO_MANIFEST_HASH.to_owned()),
            "the path, a NUL, the bytes, a NUL"
        );
    }

    #[test]
    fn hash_reports_a_manifest_it_cannot_read() {
        let scratch = Scratch::new("hash_reports_a_manifest_it_cannot_read");
        let work = scratch.0.join("work");
        // A folder where a manifest's file is expected: `fs::read` refuses a folder, which the walk itself never adds.
        let folder = work.join("dotnet-tools.json");
        fs::create_dir_all(&folder).expect("the folder can be made");

        let said = hash(std::slice::from_ref(&folder), &work).expect_err("a manifest that cannot be read is an error");
        assert!(
            said.starts_with(&format!("gate: remote could not read the tool manifest {}: ", folder.display())),
            "{said}"
        );
    }

    /// A restore that exited 0, a leftover holding its output open when `leftover`.
    fn ran(leftover: bool) -> Ran {
        Ran {
            status: ExitStatus::from_raw(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
            leftover,
            ended_by: None,
        }
    }

    #[test]
    fn a_leftover_restore_says_its_line_before_the_took_line_and_a_gone_client_hears_nothing() {
        let output = Arc::new(Output::new(RecordingSink::default()));
        ended_said(&ran(true), "dotnet tool restore", Duration::from_millis(1200), &output);
        assert_eq!(
            output.sink().said(),
            [
                (Stream::Err, LEFTOVER.to_owned()),
                (Stream::Err, "gate: dotnet tool restore took 1.2 s".to_owned()),
            ]
        );
        let output = Arc::new(Output::new(RecordingSink::default()));
        ended_said(&ran(false), "dotnet tool restore", Duration::from_millis(1200), &output);
        assert_eq!(
            output.sink().said(),
            [(Stream::Err, "gate: dotnet tool restore took 1.2 s".to_owned())],
            "no leftover, no line"
        );
        let output = Arc::new(Output::new(RecordingSink::default()));
        output.mark_gone();
        ended_said(&ran(true), "dotnet tool restore", Duration::from_millis(1200), &output);
        assert!(
            output.sink().lines().is_empty(),
            "a gone client hears nothing: {:?}",
            output.sink().lines()
        );
    }
}
