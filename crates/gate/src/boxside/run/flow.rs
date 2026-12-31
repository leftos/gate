//! The run order inside the work folder.

use std::cell::Cell;
use std::ffi::OsString;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::PoisonError;
use std::time::Instant;

use gate_args::BoxSeams;
use gate_router::{GATE_FOLDER_MARK, escaped};
use gate_watchdog::is_wsl_command;
use gate_win32::{EnvironmentBlock, NamedEvent};
use gate_wire::{CEILING_FILE_VARIABLE, checkout_done_line, checkout_start_line};

use crate::answer::USAGE_STATUS;
use crate::boxside::ceiling::KILLED;
use crate::boxside::forward::{ClientGone, DRAIN, OutputLock};
use crate::boxside::heartbeat;
use crate::boxside::lfs::{self, RunLfs};
use crate::boxside::msys;
use crate::boxside::packages;
use crate::boxside::run::{
    Beat, CLOSED_STATUS, Folders, NOT_STARTED, NotCheckedOut, NotLaidOut, REFUSED_STATUS, Ran, Repo, Request, RunOutputs, StopSignal, WorkGit,
    WorkStop, back_commit_failed, back_commits_failed, command_base_variables, command_record, cut, cut_status, ended_before, failed, inputs_matched,
    layout_refused, layout_refused_alone, no_back_commits, not_started, outputs_packed, pack_after_kill, ran_command, removed_if_clean,
    reports_brought_back, resolved_command, said, sent_matched, swept, venvs_cleared, wait_for_path, warm_up, with_blender, with_git_bin_first,
    with_unreal, work_and_place,
};
use crate::boxside::stage_prep;
use crate::boxside::stamping;
use crate::boxside::tools;
use crate::console::Console;
use crate::remote::{Refusal, refused_line};
use crate::run::{Written, written};

#[cfg(doc)]
use crate::boxside::run::{command, command_variables, ended_whole, missing_snapshot, watch_of};

/// The run once the lock is held, its verb started at `started` and, for a critical one, the builder got at
/// `admitted`: `Ok` with the status after the back commit, or `Err`
/// with the status of a run that ended before it, its lines said. The heartbeat starts once the subfolder is checked
/// and stops on every way out.
pub(super) fn in_work_folder(
    request: &Request<'_>,
    stop: &Rc<NamedEvent>,
    (seams, started, admitted): (&BoxSeams, Instant, Option<&str>),
    console: &mut Console,
) -> Result<u32, u32> {
    // Before the run's first git call, so no lock an earlier run's ended git left fails it.
    if let Err(why) = swept(&request.laid()) {
        return Err(layout_refused_alone(request.nonce, request.repo_name(), &why, console));
    }
    let lock = OutputLock::default();
    // Made with the lock, before the run's first git call, so git's forwarded output and the heartbeat share it.
    let gone = ClientGone::default();
    // One flag for the run, so a stop signal that cannot be read is said once, however many of its waits look.
    let unread_said = Rc::new(Cell::new(false));
    let work_stop = WorkStop {
        event: Rc::clone(stop),
        job: request.job.to_owned(),
        unread_said: Rc::clone(&unread_said),
    };
    let git = WorkGit::ready(request.lock, &lock, &gone, Some(work_stop));
    git.clear_back_refs(request, console).map_err(|failed| {
        let status = said(console, &failed);
        no_back_commits(request, console);
        status
    })?;
    // Refused before the checkout, so a payload naming a folder outside the work folder changes nothing there; the
    // earlier run's back ref goes, as the checkout's would, so the client finds none to fetch.
    let Some((work, place)) = work_and_place(request.tree(), request.subfolder) else {
        stamping::err(
            console,
            &format!(
                "gate: remote subfolder {} is not a folder inside the work folder",
                escaped(request.subfolder)
            ),
        );
        if request.siblings.is_empty() {
            git.clear_back_ref(request, &request.main, console)
                .map_err(|failed| said(console, &failed))?;
        }
        no_back_commits(request, console);
        return Err(u32::from(USAGE_STATUS));
    };
    // A heartbeat that cannot start ends the heartbeats, never the run.
    let pump = heartbeat::start(&lock, &gone, heartbeat::period(seams), heartbeat::touched_root(request.work))
        .inspect_err(|error| stamping::err(console, &gate_watchdog::start_failed_line(&error)))
        .ok();
    let beat = Beat {
        lock: &lock,
        gone: &gone,
        pump: pump.as_ref(),
        seams,
        stop: StopSignal::sharing(stop, request.job, &unread_said),
        adjusted: Cell::new(None),
        started,
        admitted,
        load_said: Cell::new(false),
    };
    // The MSYS keeper (`boxside::msys`): up once the heartbeat beats and before the checkout's first git call, held
    // until the run returns, so no MSYS start of the run can leave Git's shared section locked. A stop ends the wait
    // for it; a signal that cannot be read is no stop here, and the run's own look at it says so.
    let _keeper = msys::kept(&|| stop.is_set().unwrap_or(false))
        .inspect_err(|line| beat.say(console, line))
        .ok();
    // Read while the heartbeat beats and before the checkout, so the client can take its time hashing the PC's files.
    let mut outputs = request.outputs.as_ref().map(|asked| RunOutputs::read(asked, &beat, console));
    let folders = Folders { work: &work, place: &place };
    let ran = checked_out(request, &git, &folders, &beat, outputs.as_mut(), console);
    if let Some(pump) = pump {
        // Bounded, so a client that stopped reading cannot keep the work folder's lock held. Nothing is said for a
        // pump left stuck or one that panicked: the stuck stream is the one it would be said on, and a panicking pump
        // has already said so itself whenever it still could. The run's status stands either way.
        let _ = pump.stop_within(DRAIN);
    }
    ran
}

/// The run once the heartbeat beats: the snapshot checked out, the repo's dotnet tools restored, a pnpm, bun or npm
/// command's packages installed, the outputs listed, the command seen to its end in the place, the tree it left committed back
/// unless the box's ceiling killed it, and, after a passed command, its outputs packed, after a failed one its test
/// reports ([`reports_brought_back`]); the status as [`in_work_folder`] gives it, 1 for a passed command whose outputs
/// are not brought back, [`KILLED`] for a killed one.
fn checked_out(
    request: &Request<'_>,
    git: &WorkGit,
    folders: &Folders<'_>,
    beat: &Beat<'_>,
    outputs: Option<&mut RunOutputs<'_>>,
    console: &mut Console,
) -> Result<u32, u32> {
    let lfs = ready(request, git, folders, beat, console)?;
    let ended = commanded(request, git, folders, beat, (outputs, &lfs), console);
    lfs.close(console);
    ended
}

/// The run once its checkout is ready, as [`checked_out`] goes on with it, its LFS state `lfs` held throughout and
/// giving the back commit its pins ([`RunLfs::pins`]). A command the box killed makes no back commit and ends
/// [`KILLED`]: one its ceiling killed early enough has its test reports and failure outputs packed first as a failed
/// command's are ([`reports_brought_back`]), whatever the pack gives, and any other packs nothing ([`pack_after_kill`]).
fn commanded(
    request: &Request<'_>,
    git: &WorkGit,
    folders: &Folders<'_>,
    beat: &Beat<'_>,
    (mut outputs, lfs): (Option<&mut RunOutputs<'_>>, &RunLfs),
    console: &mut Console,
) -> Result<u32, u32> {
    if let Some(hash) = request.warm_hash {
        return warm_up(request, hash, folders.place, beat, console);
    }
    if let Some(outputs) = outputs.as_deref_mut() {
        outputs.list(folders.work, beat, console);
    }
    let outputs = (outputs.as_deref(), folders.work);
    let one = One {
        words: request.commands.first().map_or(&[][..], Vec::as_slice),
        place: folders.place,
        timeout: request.timeout,
        of: Of::Run,
        recorded: true,
    };
    let record = command_record(request.work);
    let ran = ran_command(request, &one, beat, console)?;
    removed_if_clean(&record, &ran, beat, console);
    let (status, started) = match before_back_commit(&ran, (request, git), outputs, beat, console) {
        ControlFlow::Continue(going) => going,
        ControlFlow::Break(end) => return end,
    };
    let commit = match git.back_commit(request, lfs, started, console) {
        Ok(commit) => commit,
        Err(failed) => return back_commit_failed((failed, status), (request, git), outputs, beat, console),
    };
    if let Some(park) = beat.seams.park_outputs.as_deref() {
        wait_for_path(park, console);
    }
    outputs_packed((status, commit.as_deref()), (request, git), outputs, beat, console)
}

/// How the command that `ran` leaves the run before its back commit: `Continue` with its status and whether it started,
/// for a run that goes on to its back commit; else `Break` with how the run ends, its back commits said failed and the
/// failed run's set of its `outputs`, if any, packed where it is due ([`reports_brought_back`]).
fn before_back_commit(
    ran: &Ran,
    (request, git): (&Request<'_>, &WorkGit),
    (outputs, work): (Option<&RunOutputs<'_>>, &Path),
    beat: &Beat<'_>,
    console: &mut Console,
) -> ControlFlow<Result<u32, u32>, (u32, bool)> {
    match *ran {
        // A command that never started left the tree as it found it: it says nothing of a back commit it did not make.
        Ran::NotStarted(status) => ControlFlow::Continue((status, false)),
        Ran::Exited(status) if !cut(beat) => ControlFlow::Continue((status, true)),
        // A command whose client went makes no back commit; its failed run's set is packed for a later `outputs` call,
        // and the run ends as a closed connection.
        Ran::Gone => {
            back_commits_failed(request, beat, console);
            reports_brought_back((request, git), (outputs, None), work, beat, console);
            ControlFlow::Break(Err(CLOSED_STATUS))
        }
        // A command a stop ended, or whose client went before its back commit, makes none: the PC applies nothing of
        // it. Its failed run's set is packed, and the run ends on its own status, a failure for one that passed.
        Ran::Exited(status) => {
            back_commits_failed(request, beat, console);
            reports_brought_back((request, git), (outputs, None), work, beat, console);
            ControlFlow::Break(Ok(cut_status(status, beat)))
        }
        // The PC applies nothing of a run the box killed, so it makes no back commit. A ceiling kill's failure outputs
        // are packed after its kill line and tag as a failed command's are, though a process its kill could not end
        // may still be writing; a backstop kill, or a ceiling kill too near the PC's own backstop of the run call,
        // packs nothing, as the pack could outlast that backstop. The run ends killed whatever the pack gives.
        Ran::Killed(kill) => {
            back_commits_failed(request, beat, console);
            let kept = outputs.filter(|_| pack_after_kill(kill, beat.started, request.timeout));
            reports_brought_back((request, git), (kept, None), work, beat, console);
            ControlFlow::Break(Ok(KILLED))
        }
    }
}

/// One command as [`command`] starts it: its words, its program first; its ceiling in whole seconds of load-adjusted
/// time, `None` for none; and what it is a command of ([`Of`]).
#[derive(Clone, Copy)]
pub(super) struct One<'w> {
    pub(super) words: &'w [String],
    /// The folder the command runs in.
    pub(super) place: &'w Path,
    pub(super) timeout: Option<u64>,
    pub(super) of: Of,
    /// Whether the interrupted-command record ([`command_record`]) is written once the command is in its job, before the
    /// box says anything of the launch, so a command left behind, suspended or running, has one.
    pub(super) recorded: bool,
}

impl One<'_> {
    /// Whether the command is a WSL one, by its first word as the local watch tells ([`is_wsl_command`]), so the PC
    /// and the box agree on it.
    pub(super) fn wsl(&self) -> bool {
        self.words.first().is_some_and(|word| is_wsl_command(word))
    }
}

/// What a command [`command`] starts is a command of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::boxside) enum Of {
    /// A run: the start marker is said just before its launch.
    Run,
    /// A warm-up, whose start marker was said before its first command: its job is ended whole once it is over
    /// ([`ended_whole`]), so the next command can take the job's name.
    WarmUp,
    /// A commit stage's preparation ([`stage_prep`]), which comes before the run's start marker, so a refusal after it
    /// still falls back: its job is ended whole as a warm-up's is, and the ceiling says nothing of it ([`watch_of`]).
    StagePrep,
}

/// The run up to its command: the snapshot laid out and checked out, the subfolder found, the repo's dotnet tools
/// restored, a sent build's projects and a framework override restored ([`tools::update_pre`]) and, for a pnpm, bun
/// or npm command, its packages installed ([`packages::update`]); else `Err` with the status the run ends on, its lines
/// said. A refusal is said as such; any other end is followed, on a pair run, by the box's
/// `gate: remote back commits: failed` line ([`ended_before`]). The run's LFS state, held: the LFS content of each repo
/// that carries an LFS digest, its scratch folder alone, or nothing, otherwise ([`WorkGit::checkout`]); a refusal of it is said as such
/// ([`lfs_refused`]).
fn ready(request: &Request<'_>, git: &WorkGit, folders: &Folders<'_>, beat: &Beat<'_>, console: &mut Console) -> Result<RunLfs, u32> {
    let held = match git.lay_out(&request.laid(), console).map_err(NotLaidOut::refusal) {
        Ok(held) => held,
        Err(Ok(why)) => return Err(layout_refused(request, &why, beat, console)),
        Err(Err(failed)) => return Err(ended_before(said(console, &failed), request, beat, console)),
    };
    inputs_matched(request, &held, beat, console)?;
    sent_matched(request, &held, beat, console)?;
    beat.say(console, &checkout_start_line(request.nonce));
    let checking_out = Instant::now();
    let lfs = match git.checkout(request, console) {
        Ok(lfs) => {
            beat.say(console, &checkout_done_line(request.nonce, checking_out.elapsed().as_secs_f64()));
            lfs
        }
        Err(NotCheckedOut::Failed(failed)) => return Err(ended_before(said(console, &failed), request, beat, console)),
        Err(NotCheckedOut::Refused(why)) => return Err(lfs_refused(request, &lfs::not_the_snapshots(request.key, &why), beat, console)),
        Err(NotCheckedOut::NoScratch(why)) => return Err(lfs_refused(request, &lfs::no_scratch_line(&why), beat, console)),
        Err(NotCheckedOut::NoHead(line)) => return Err(head_refused(request, &line, beat, console)),
    };
    // Released before the command, which may change the work folder as it likes.
    drop(held);
    match restored(request, (git, &lfs), folders, beat, console) {
        Ok(()) => Ok(lfs),
        Err(status) => {
            lfs.close(console);
            Err(status)
        }
    }
}

/// Refuses the run `lfs`, its tag and then `line`, which says why, said under the box's output lock, so the PC runs the
/// command itself; 75.
fn lfs_refused(request: &Request<'_>, line: &str, beat: &Beat<'_>, console: &mut Console) -> u32 {
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    stamping::protocol(console, &lfs::refused_line(request.nonce));
    stamping::err(console, line);
    REFUSED_STATUS
}

/// Refuses a commit stage's run `layout` with `line`, its `Head` not sent ([`no_head`]): its refusal tag, then the line,
/// said together under the box's output lock, so the PC runs the stage's hooks itself; 75.
fn head_refused(request: &Request<'_>, line: &str, beat: &Beat<'_>, console: &mut Console) -> u32 {
    let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
    stamping::protocol(console, &refused_line(request.nonce, Refusal::Layout));
    stamping::err(console, line);
    REFUSED_STATUS
}

/// The line of a commit stage's `repo` whose PC's `HEAD` commit `head` is not in its repository after the fetch, the
/// commit shown by its first 8 digits, the repo named on a pair run as [`missing_snapshot`] names it.
pub(super) fn no_head(repo: &Repo<'_>, head: &str) -> String {
    let short = head.get(..8).unwrap_or(head);
    match &repo.name {
        None => format!("gate: remote commit stage: the PC's HEAD {short} was not sent"),
        Some(name) => format!("gate: remote commit stage: the PC's HEAD {short} of {name} was not sent"),
    }
}

/// The run after its checkout and up to its command: the subfolder found, the repo's dotnet tools restored, a sent build's
/// projects restored ([`tools::update_sent`]), a framework override restored ([`tools::update_pre`]), for a pnpm or bun
/// command its packages installed and, for the runs that read one, the repo's stage preparation run; else `Err` with the status
/// the run ends on, its lines said, as [`ready`] gives it.
fn restored(
    request: &Request<'_>,
    (git, lfs): (&WorkGit, &RunLfs),
    folders: &Folders<'_>,
    beat: &Beat<'_>,
    console: &mut Console,
) -> Result<(), u32> {
    if !folders.place.is_dir() {
        stamping::err(
            console,
            &format!("gate: remote subfolder {} does not exist in the snapshot", escaped(request.subfolder)),
        );
        return Err(ended_before(u32::from(USAGE_STATUS), request, beat, console));
    }
    venvs_cleared(request, git, console);
    let restored = tools::update(request, folders.work, folders.place, beat, console)
        .and_then(|()| tools::update_sent(request, folders.place, beat, console))
        .and_then(|()| tools::update_pre(request, folders.place, beat, console))
        .and_then(|()| packages::update(request, git, folders, beat, console))
        .and_then(|()| stage_prep::update(request, (git, lfs), beat, console));
    match restored {
        // A refusal, its tag said, syncs nothing back: after the tools' the PC runs the command itself, after a `sent` one
        // it runs the command again on the builder without its `--no-build`.
        Err(REFUSED_STATUS) => Err(REFUSED_STATUS),
        Err(status) => Err(ended_before(status, request, beat, console)),
        Ok(()) => Ok(()),
    }
}

/// A command ready to start: its first word, the program that word resolved to, the application and command line it is
/// started with, and the environment it gets.
pub(super) struct Prepared<'w> {
    pub(super) word: &'w str,
    pub(super) program: PathBuf,
    pub(super) application: PathBuf,
    pub(super) command_line: Vec<u16>,
    pub(super) environment: EnvironmentBlock,
}

/// Resolves `one`'s program in its place and writes its command line, with the environment [`command_variables`]
/// composes, the program and a run's `GODOT_PATH` being [`resolved_command`]'s and its `UE_ROOT` and `EngineEnv` names
/// [`with_unreal`]'s, before anything holds a job or the builder's desktop for it, so a desktop run gets the same
/// program and environment as any run. `Err` with the run's answer when it cannot start: `Ok` with 127 for a chosen Unreal Engine that does not
/// resolve, a program not found or one with no shell to run it, its line said; `Err` with 2 for a batch word refused,
/// or 1 for the box's own failure, its line said. The command is told its ceiling reading `ceiling_file`
/// ([`CEILING_FILE_VARIABLE`]); with `None` that variable is removed, so neither the caller's pairs nor the box's own
/// environment hand it one.
pub(super) fn prepared<'w>(
    request: &Request<'_>,
    one: &One<'w>,
    ceiling_file: Option<&Path>,
    console: &mut Console,
) -> Result<Prepared<'w>, Result<Ran, u32>> {
    let Some((word, rest)) = one.words.split_first() else {
        return Err(Err(failed(console, "the run has no command")));
    };
    let variables = command_base_variables(request, request.job).map_err(|why| Err(failed(console, &why)))?;
    let variables = match ceiling_file {
        Some(path) => variables.with(CEILING_FILE_VARIABLE, &path.to_string_lossy()),
        None => variables.without(CEILING_FILE_VARIABLE),
    };
    let variables = with_git_bin_first(variables, &request.refused);
    let (variables, found) = resolved_command(request.godot, word, variables, one.place);
    let variables = match with_unreal(&request.engine, &request.engine_env, variables)
        .and_then(|variables| with_blender(&request.blender, &request.engine_env, variables))
    {
        Ok(variables) => variables,
        Err(line) => {
            stamping::err(console, &line);
            return Err(Ok(Ran::NotStarted(NOT_STARTED)));
        }
    };
    let environment = variables
        .block()
        .map_err(|error| Err(failed(console, &format!("cannot build the command's environment: {error}"))))?;
    let folder = one.place.to_string_lossy();
    let rest: Vec<OsString> = rest.iter().map(|word| OsString::from(word.replace(GATE_FOLDER_MARK, &folder))).collect();
    let program = match found {
        Ok(program) => program,
        Err(message) => return Err(Ok(Ran::NotStarted(not_started(console, word, None, &message)))),
    };
    match written(&program, &rest, &variables) {
        Written::Refused(line) => {
            stamping::err(console, &line);
            Err(Err(u32::from(USAGE_STATUS)))
        }
        Written::NoShell(message) => Err(Ok(Ran::NotStarted(not_started(console, word, Some(&program), &message)))),
        Written::Line(application, command_line) => Ok(Prepared {
            word,
            program,
            application,
            command_line,
            environment,
        }),
    }
}
