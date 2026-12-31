//! Starting the command on its console, in its job, with its stop event, and how a launch ended.

use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::{Arc, PoisonError, TryLockError};
use std::thread;
use std::time::Instant;

use gate_args::BoxSeams;
use gate_router::escaped;
use gate_win32::{Donor, Job, LaunchError, NamedEvent, PipedConsole, PipedLaunch, PipedSuspended, RestrictedToken, Running, Suspended, Utf8Console};

use crate::boxside::ceiling::{Ceiling, Spec};
use crate::boxside::forward::OutputLock;
use crate::boxside::run::{
    ACCESS_DENIED, Beat, ERROR_ACCESS_DENIED, FAILED_STATUS, FORCED, LFS_OWN_TOKEN, Of, One, PARK_LIMIT, PARK_STEP, Prepared, Ran, Request,
    STARTING_COMMAND, Started, StopSignal, box_run_job, ceiling_record, command_record, command_token, ended_whole, failed, not_started,
    own_token_line, prepared, ran_record, ran_written, record_failed, unstarted_record_removed, watch_of, written_command_record,
};
use crate::boxside::stamping::{self, ProcessLines};
use crate::boxside::stop::{Ending, STOPPED, stop_event_name, terminate_and_wait};
use crate::console::Console;
use crate::remote::started_line;
use crate::watch::CeilingReading;

#[cfg(doc)]
use crate::boxside::run::{command_variables, resolved_command, restricted_token, watch, with_event_log_off, with_safe_directory, with_unreal};

#[cfg(doc)]
use crate::environment::Variables;

/// Starts the command in its place and sees it to its end: `Ok` with its status (127 when it could not be started), or
/// `Err` with the status of a run that ends here, its line said: 2 for a batch word refused, 1 for the box's own
/// failure or a stop that came first, 255 for a client that closed the connection. The job's stop signal is looked at
/// just before the job is created ([`before_the_job`]), so a stop that came while the snapshot was checked out starts
/// nothing; the tool restore and the package install look at it the same way before they run, so such a stop runs neither
/// ([`crate::boxside::tools`], [`crate::boxside::packages`]). The command starts on a UTF-8 console when it can have one ([`start_command`]), whose
/// donor lives until the wait for the command is over, however it ends. The heartbeat watches the job while [`watch`]
/// waits for it. The command's environment is [`command_variables`]'s: the box's own, with the caller's `Env` pairs set
/// over it ([`Variables::with_caller`]) and then the build-server settings of its run
/// ([`Variables::with_build_servers`]), replacing any value the box inherited (the caller can give none of them): the
/// compiler server's pipe and `MSBuild`'s node handshake are named by the run id `gate-box-<Nonce>`, so no other run's
/// command, on the box or on the PC, uses the servers this one starts, and the `MSBuild` server, the compiler server and
/// node reuse are off. Git's `safe.directory` is set to `*` over that ([`with_safe_directory`]), and the Event Log
/// logging provider of a .NET host the command starts is turned off over that ([`with_event_log_off`]). The command runs
/// with a restricted copy of the box's token ([`restricted_token`]). The program and a run's `GODOT_PATH` are
/// [`resolved_command`]'s, and its `UE_ROOT` and `EngineEnv` names [`with_unreal`]'s, through [`prepared`].
pub(super) fn command(request: &Request<'_>, one: &One<'_>, beat: &Beat<'_>, console: &mut Console) -> Result<Ran, u32> {
    // Only a command under the box's ceiling has a reading to read.
    let ceiling_file = one.timeout.map(|_| ceiling_record(Path::new(request.work)));
    let Prepared {
        word,
        program,
        application,
        command_line,
        environment,
    } = match prepared(request, one, ceiling_file.as_deref(), console) {
        Ok(prepared) => prepared,
        Err(answer) => return answer,
    };
    let launch = PipedLaunch {
        application,
        command_line,
        directory: one.place.to_owned(),
        environment,
        console: PipedConsole::Hidden,
        token: command_token(request, console)?,
    };
    if one.of == Of::Run {
        beat.load_start(None, request.work, console);
    }
    if one.of != Of::StagePrep {
        beat.hold_lasts(console)?;
    }
    before_the_job(beat.stop.look(STARTING_COMMAND), request.job, beat.lock, console)?;
    let (job, mut process_lines) = create_job(request.job, beat, console)?;
    // Started right after the job and kept until the command's wait is over, so its console outlives the command.
    let donor = console_donor(&job, launch.token.as_ref(), beat.seams);
    if let Some(park) = beat.seams.park_launch.as_deref() {
        wait_for_path(park, console);
    }
    let record = command_record(request.work);
    let mut start = Start {
        launch,
        job: &job,
        stop: &beat.stop,
        word,
        program: &program,
        marker: (one.of == Of::Run).then_some(request.nonce),
        record: one.recorded.then_some(record.as_str()),
        work: request.work,
        refuse_token: beat.seams.refuse_token,
        keep_restricted: request.carries_lfs(),
    };
    // Written before the command starts, so the file its variable names is there from its first instruction, and
    // removed once its watch is over, however it ended.
    let reading = one
        .timeout
        .zip(ceiling_file)
        .map(|(timeout, path)| CeilingReading::written(path, timeout, |line| beat.say(console, line)));
    let launched = match start_command(&mut start, donor.as_ref().map_err(String::as_str), beat, console) {
        Ok(launched) => launched,
        Err(answer) => {
            reading_ended(reading, beat, console);
            return answer.map(Ran::NotStarted);
        }
    };
    let mut stopper = Stopper { job: &job, armed: true };
    let keep: Vec<u32> = donor.as_ref().map(Donor::pid).into_iter().collect();
    let spec = Spec {
        timeout: one.timeout,
        // A stage preparation has its own budget, and the command after it finds the hold over.
        hold_left: beat.hold_left().filter(|_| one.of != Of::StagePrep),
        host: escaped(request.host),
        spoken: escaped(&one.words.join(" ")),
        nonce: request.nonce,
    };
    let ceiling = Ceiling::begin(spec, &job, beat.lock, beat.seams).map(|ceiling| ceiling.rewriting(reading.as_ref()));
    let started = Started {
        job: &job,
        launched,
        keep: &keep,
        beat,
        ceiling,
        wsl: one.wsl(),
        nonce: request.nonce,
    };
    let watched = watch_of(started, one.of, console);
    reading_ended(reading, beat, console);
    stopper.armed = false;
    // Ended only now, so the command's console stays up for as long as the command may use it.
    drop(donor);
    process_lines.finish(&job);
    if one.of != Of::Run {
        ended_whole(&job, beat, console);
    }
    beat.load_end(&job, request.work, &watched, console);
    watched
}

/// Removes the command's ceiling reading `reading`, when it has one, as its ceiling clock ends; a removal that fails is
/// said under the box's output lock.
fn reading_ended(reading: Option<CeilingReading>, beat: &Beat<'_>, console: &mut Console) {
    if let Some(reading) = reading {
        reading.end(|line| beat.say(console, line));
    }
}
/// The command to start: its launch, its job and the job's stop signal, the word and program a start failure names,
/// the run's nonce its start marker names, `None` for a warm-up's command, whose marker was said before its first
/// command, the interrupted-command record written while it is still suspended, `None` for none ([`One::recorded`]), and
/// whether the token seam refuses its start with the restricted token.
struct Start<'a> {
    launch: PipedLaunch,
    record: Option<&'a str>,
    /// The work folder, whose ran record is written just before the command's resume.
    work: &'a str,
    job: &'a Job,
    stop: &'a StopSignal<'a>,
    word: &'a str,
    program: &'a Path,
    marker: Option<&'a str>,
    refuse_token: bool,
    /// Whether a refused start with the restricted token fails the start rather than falling back to the box's own
    /// token: a run with LFS content.
    keep_restricted: bool,
}

/// A command started in its job, and the read ends of its pipes.
pub(super) struct Launched {
    pub(super) running: Running,
    pub(super) pipes: Pipes,
}

/// The console's donor, put in `job` and run with the command's `token` when it has one, or why there is none: the
/// console seam forces that before any donor starts.
fn console_donor(job: &Job, token: Option<&RestrictedToken>, seams: &BoxSeams) -> Result<Donor, String> {
    if seams.fail_console {
        return Err(FORCED.to_owned());
    }
    Donor::start(job, token)
}

/// Starts the command on `donor`'s UTF-8 console, or, when the console cannot be had (`donor` may say why none
/// started), on the plain hidden console, which is said and never fails the run. The command is created suspended and
/// put in its job ([`made`]), the box returns to its own console, and only then is the command let go ([`launch`]): a
/// stop signalled before that keeps it from starting, which stops the job and fails the run with status 1. Everything
/// the launch has to say is said while the command is still suspended, so a client that reads nothing holds up a
/// command that has not started, never one that runs unwatched. The start marker is said first, before the launch, so
/// the client hears it before any output of the command; a launch then refused or stopped has said it too, which only
/// keeps the client from making the call again. The command started, or the run's answer: `Ok(127)` for a command that
/// could not be started, `Err` with the status of the box's own failure, its line said.
fn start_command(start: &mut Start<'_>, donor: Result<&Donor, &str>, beat: &Beat<'_>, console: &mut Console) -> Result<Launched, Result<u32, u32>> {
    if let Some(nonce) = start.marker {
        beat.say_protocol(console, &started_line(nonce));
    }
    let made = match donor {
        Ok(donor) => on_utf8_console(start, donor, beat),
        Err(reason) => Made {
            fallback: Some(reason.to_owned()),
            ..made(start, PipedConsole::Hidden)
        },
    };
    match launch(start, made, beat, console) {
        LaunchEnd::Started(launched) => Ok(launched),
        LaunchEnd::Refused(error) => Err(start_refused(console, start, error)),
        LaunchEnd::Unrecorded(record, error) => {
            let status = record_failed("write", &record, &error, beat, console);
            // A write that failed part way may have left a record: the command never ran.
            unstarted_record_removed(&record, beat, console);
            Err(Err(status))
        }
        LaunchEnd::Stopped => Err(Err(stopped_before_start(start.job, beat.lock, console))),
    }
}

/// The command made on `donor`'s UTF-8 console, the box's own output held from just before the box leaves its console
/// until it is home again, since its standard handles may point at the donor's console meanwhile; on the plain hidden
/// console when the UTF-8 one cannot be had, as when the output's lock is not free within the console's wait. The box
/// is home again when this returns, the command still suspended; nothing is said here, a return that failed being among
/// the launch lines. The console's keeper runs with the command's token when it has one, as the donor does.
fn on_utf8_console(start: &mut Start<'_>, donor: &Donor, beat: &Beat<'_>) -> Made {
    let lock = beat.lock;
    let hold = || match lock.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    };
    match Utf8Console::enter(donor, start.launch.token.as_ref(), hold) {
        Ok(utf8) => {
            let made = made(start, PipedConsole::Attached);
            Made {
                not_home: utf8.leave().err().map(|problem| format!("gate: remote {problem}")),
                ..made
            }
        }
        Err(reason) => Made {
            fallback: Some(reason),
            ..made(start, PipedConsole::Hidden)
        },
    }
}

/// The command as [`made`] made it, still suspended, and what the box has to say of that before it lets it go.
struct Made {
    /// The command and whether it went in its job, or why it could not be created.
    created: Result<(PipedSuspended, Result<(), LaunchError>), LaunchError>,
    /// The line saying the box could not return to its own console, when it could not.
    not_home: Option<String>,
    /// Why the command could not have a UTF-8 console, when it was created on the plain hidden one.
    fallback: Option<String>,
    /// The line saying the command runs with the box's own token, when its start with the restricted one was refused;
    /// for a run with LFS content, the line saying it was not started instead.
    own_token: Option<String>,
}

/// How a launch ended.
enum LaunchEnd {
    /// The command runs in its job.
    Started(Launched),
    /// The command could not be created, put in its job or resumed.
    Refused(LaunchError),
    /// A stop was signalled before the command was resumed: the command never ran.
    Stopped,
    /// The interrupted-command record, this one, could not be written before the resume, for this error: the command
    /// never ran.
    Unrecorded(String, io::Error),
}

/// Creates the command suspended on the console `on` and puts it in its job. Nothing is said here, as the box may be
/// away on the donor's console, where the client does not hear it.
fn made(start: &mut Start<'_>, on: PipedConsole) -> Made {
    start.launch.console = on;
    let (created, own_token) = create_suspended(start);
    let created = created.map(|piped| {
        let assigned = piped.suspended.assign(start.job);
        (piped, assigned)
    });
    Made {
        created,
        not_home: None,
        fallback: None,
        own_token,
    }
}

/// Lets the command `made` run, the box home again. Its interrupted-command record is written first ([`recorded`]), as
/// the launch lines said next may block for as long as the client reads nothing: a box killed meanwhile leaves the
/// suspended command behind, in a job the record names. The launch lines are said ([`say_launch`]) unless a stop had
/// come by the first look, so neither the fallback nor the own-token line comes before that stop's line; a command
/// that may not run has ended by then. The job's stop signal is looked at again after them, and a stop found there ends
/// the command and takes the record back. Then the command is resumed ([`resumed`]), and nothing is said once it runs:
/// a stop that comes after the last look terminates the job, the command in it.
fn launch(start: &Start<'_>, made: Made, beat: &Beat<'_>, console: &mut Console) -> LaunchEnd {
    let Made {
        created,
        not_home,
        fallback,
        own_token,
    } = made;
    let (ready, unread) = recorded(start, created);
    if matches!(ready, Err(LaunchEnd::Stopped)) {
        return LaunchEnd::Stopped;
    }
    say_launch(not_home.as_deref(), fallback.as_deref(), own_token.as_deref(), unread.as_deref(), console);
    let PipedSuspended { suspended, stdout, stderr } = match ready {
        Ok(piped) => piped,
        Err(end) => return end,
    };
    if start.stop.seen(STARTING_COMMAND, console) {
        // Ended before its record goes, so no suspended command is ever without one.
        drop(suspended);
        if let Some(record) = start.record {
            unstarted_record_removed(record, beat, console);
        }
        return LaunchEnd::Stopped;
    }
    match resumed(suspended, start.record, start.work, beat, console) {
        Ok(running) => LaunchEnd::Started(Launched {
            running,
            pipes: Pipes { stdout, stderr },
        }),
        Err(error) => LaunchEnd::Refused(error),
    }
}

/// The command `created`, still suspended, in its job and its interrupted-command record written when it has one, no
/// stop come by a look at the job's stop signal before the write; else how its launch ended, the command ended, as it
/// is dropped here. With either, the line saying the signal could not be read, unsaid.
fn recorded(
    start: &Start<'_>,
    created: Result<(PipedSuspended, Result<(), LaunchError>), LaunchError>,
) -> (Result<PipedSuspended, LaunchEnd>, Option<String>) {
    let (piped, assigned) = match created {
        Ok(created) => created,
        Err(error) => return (Err(LaunchEnd::Refused(error)), None),
    };
    // Looked at whether the command went in the job or the stopped job refused it.
    let unread = match start.stop.look(STARTING_COMMAND) {
        Look::Stopped => return (Err(LaunchEnd::Stopped), None),
        Look::Go(unread) => unread,
    };
    if let Err(error) = assigned {
        return (Err(LaunchEnd::Refused(error)), unread);
    }
    if let Some(record) = start.record
        && let Err(error) = written_command_record(record, start.job.name())
    {
        return (Err(LaunchEnd::Unrecorded(record.to_owned(), error)), unread);
    }
    (Ok(piped), unread)
}

/// Says the launch lines there are: that the box could not return to its own console, why the command has no UTF-8
/// console, that it runs with the box's own token or was not started for it, and that the stop signal could not be read.
fn say_launch(not_home: Option<&str>, fallback: Option<&str>, own_token: Option<&str>, unread: Option<&str>, console: &mut Console) {
    if let Some(line) = not_home {
        stamping::err(console, line);
    }
    if let Some(reason) = fallback {
        say_fallback(console, reason);
    }
    for line in own_token.into_iter().chain(unread) {
        stamping::err(console, line);
    }
}

/// Resumes the command `suspended`, whose interrupted-command record `record`, when it has one, is written by now, the ran
/// record of the work folder `work` written just before ([`ran_written`]): nothing is said once the command runs. A
/// resume that fails leaves neither the interrupted-command record nor a ran record this run wrote, as the command
/// never ran.
pub(super) fn resumed(
    suspended: Suspended,
    record: Option<&str>,
    work: &str,
    beat: &Beat<'_>,
    console: &mut Console,
) -> Result<Running, LaunchError> {
    let wrote = ran_written(work, beat, console);
    suspended.resume().inspect_err(|_| {
        if let Some(record) = record {
            unstarted_record_removed(record, beat, console);
        }
        if wrote {
            unstarted_record_removed(&ran_record(work), beat, console);
        }
    })
}

/// Creates the command suspended: with its restricted token when it has one, and when `CreateProcessAsUserW` refuses
/// that, or the token seam says it does, once more with the box's own token, which it keeps from then on. Only a
/// failure of that second start is the launch's. The command created, or why not, and the line saying it runs with the
/// box's own token when the restricted start was refused and the second one created it. A run with LFS content
/// (`keep_restricted`) never takes the second start: the restricted start's refusal is the launch's, with the line
/// saying why the command was not started on the box's own token.
fn create_suspended(start: &mut Start<'_>) -> (Result<PipedSuspended, LaunchError>, Option<String>) {
    if start.launch.token.is_none() {
        return (start.launch.start_suspended(start.job), None);
    }
    let restricted = if start.refuse_token {
        Err(LaunchError::CreateProcess {
            code: ACCESS_DENIED,
            message: gate_win32::win32_message(ACCESS_DENIED),
        })
    } else {
        start.launch.start_suspended(start.job)
    };
    match restricted {
        Err(error @ LaunchError::CreateProcess { .. }) if start.keep_restricted => {
            let line = format!("gate: remote could not start the command with its restricted token, and {LFS_OWN_TOKEN}");
            (Err(error), Some(line))
        }
        Err(error @ LaunchError::CreateProcess { .. }) => {
            start.launch.token = None;
            let created = start.launch.start_suspended(start.job);
            // A second start refused too was not refused for the token, as of a program that is missing: only its
            // own failure is said.
            let line = created.is_ok().then(|| own_token_line(&error));
            (created, line)
        }
        created => (created, None),
    }
}

/// What a look at a job's stop signal found.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::boxside) enum Look {
    /// It is set: a stop came.
    Stopped,
    /// It is unset, or it could not be read, with the line saying so: no stop came.
    Go(Option<String>),
}

/// What `check` reads of the stop signal of the job `job`: set is a stop, unset none. A signal that cannot be read is
/// no stop, and the box goes on, doing what `then` says; the line saying so is returned, not said, for the caller to
/// say where the client hears it.
pub(super) fn look(check: impl FnOnce() -> io::Result<bool>, job: &str, then: &str) -> Look {
    match check() {
        Ok(true) => Look::Stopped,
        Ok(false) => Look::Go(None),
        Err(error) => Look::Go(Some(format!("gate: remote cannot read the stop signal of job {job}: {error}; {then}"))),
    }
}

/// Ends the run before a job is created when a stop came already, as `seen` found the stop signal of the run's job
/// `job`: the stop line said, status 1, and nothing started. A signal that could not be read is said, and the run goes
/// on. Either line is said holding the box's output `lock`, as the heartbeat writes under it.
pub(in crate::boxside) fn before_the_job(seen: Look, job: &str, lock: &OutputLock, console: &mut Console) -> Result<(), u32> {
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    match seen {
        Look::Stopped => Err(stopped_first(console, job)),
        Look::Go(unread) => {
            if let Some(line) = unread {
                stamping::err(console, &line);
            }
            Ok(())
        }
    }
}

/// Says the run failed for a stop that came before the command of the job `job` started; status 1.
fn stopped_first(console: &mut Console, job: &str) -> u32 {
    failed(console, &format!("the job {job} was stopped before the command started"))
}

/// Stops the job of a command a stop came before, then says the run failed for it ([`said_stopped`]); status 1.
pub(in crate::boxside) fn stopped_before_start(job: &Job, lock: &OutputLock, console: &mut Console) -> u32 {
    let ending = terminate_and_wait(job);
    said_stopped(job, ending, lock, console)
}

/// Says the run failed for a stop that came before the command started, naming `job`, whose `ending` is already
/// decided; status 1. What the job still holds after the stop and a later terminate that failed ([`Ending::say`]), or
/// why it could not be stopped, is said after. Every line is said holding the box's output `lock`, as the heartbeat
/// writes under it.
pub(in crate::boxside) fn said_stopped(job: &Job, ending: io::Result<Ending>, lock: &OutputLock, console: &mut Console) -> u32 {
    let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
    let status = stopped_first(console, job.name());
    match ending {
        Ok(ending) => ending.say(job.name(), console),
        Err(error) => stamping::err(console, &format!("gate: and could not terminate the job {}: {error}", job.name())),
    }
    status
}

/// Says why the command did not start: its start failure, or the box's own failure; the run's answer.
fn start_refused(console: &mut Console, start: &Start<'_>, error: LaunchError) -> Result<u32, u32> {
    match error {
        LaunchError::CreateProcess { code, message } => start_failed(console, start.word, start.program, code, &message),
        error @ LaunchError::Setup { .. } => Err(failed(console, &error.to_string())),
    }
}

/// Says that the command runs on the box's default code page, for `reason`.
fn say_fallback(console: &mut Console, reason: &str) {
    stamping::err(
        console,
        &format!("gate: remote could not give the command a UTF-8 console ({reason}); running it on the box's default code page"),
    );
}

/// The park seam's wait, before the box's output is locked: it creates the empty file `<path>.parked` as it starts, so
/// a case sees the box parked, then waits until `path` exists, for at most [`PARK_LIMIT`], so a box no case lets go
/// still ends.
pub(super) fn wait_for_path(path: &Path, console: &mut Console) {
    let mut parked = path.as_os_str().to_owned();
    parked.push(".parked");
    if let Err(error) = File::create(&parked) {
        stamping::err(
            console,
            &format!("gate: remote park seam cannot create {}: {error}", Path::new(&parked).display()),
        );
    }
    let started = Instant::now();
    while !path.exists() && started.elapsed() < PARK_LIMIT {
        thread::sleep(PARK_STEP);
    }
}

/// A `CreateProcessW` failure: the box's own when its job refuses breakaway (status 1), else the command's start
/// failure (127).
fn start_failed(console: &mut Console, word: &str, program: &Path, code: u32, message: &str) -> Result<u32, u32> {
    if code != ERROR_ACCESS_DENIED {
        return Ok(not_started(console, word, Some(program), message));
    }
    match gate_win32::breakaway_refused() {
        Ok(false) => Ok(not_started(console, word, Some(program), message)),
        Ok(true) => {
            stamping::err(console, &format!("gate: the box cannot start a command outside its own job: {message}"));
            Err(FAILED_STATUS)
        }
        Err(error) => Err(failed(
            console,
            &format!("cannot tell whether the box's own job refused the start ({message}): {error}"),
        )),
    }
}

/// Creates the stop signal of the run's job `name` ([`stop_event_name`]), unset; a name some event already has is
/// refused, so no earlier set reaches this run. Else the status 1, its line said, as for a job that cannot be created.
pub(super) fn create_stop_event(name: &str, console: &mut Console) -> Result<NamedEvent, u32> {
    let event = stop_event_name(name);
    NamedEvent::create_new_manual(&event).map_err(|error| failed(console, &format!("cannot create the event {event}: {error}")))
}

/// Creates the run's job `name` with a box run's job's security ([`box_run_job`]); a name some job already has is
/// refused, so a run never shares a job and a stop meant for an earlier run never reaches it; shared, so the
/// heartbeat's thread can read its CPU. Else the status 1, its line said.
fn create_job(name: &str, beat: &Beat<'_>, console: &mut Console) -> Result<(Arc<Job>, ProcessLines), u32> {
    job_made(box_run_job(name, false), name, beat, console)
}

/// The run's job `name` as `made` gave it, shared, as [`create_job`] gives it, remembering its processes before any
/// joins it, each written as a process line under the run's lock ([`ProcessLines`]); else the status 1, its line said,
/// a name some job already has said as such.
pub(in crate::boxside) fn job_made(
    made: io::Result<Job>,
    name: &str,
    beat: &Beat<'_>,
    console: &mut Console,
) -> Result<(Arc<Job>, ProcessLines), u32> {
    let mut job = made.map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            stamping::err(console, &format!("gate: the job {name} already exists; a run's job name must be new"));
            FAILED_STATUS
        } else {
            failed(console, &format!("cannot create the job {name}: {error}"))
        }
    })?;
    let lines = ProcessLines::start(&mut job, beat.lock, beat.gone).map_err(|why| failed(console, &why))?;
    Ok((Arc::new(job), lines))
}

/// Terminates the job when dropped armed: the command's on a panic after it was resumed, so the command does not
/// outlive the run; the restore's on every way out of it, a panic included, as a restore has nothing to keep warm.
pub(in crate::boxside) struct Stopper<'a> {
    pub(in crate::boxside) job: &'a Job,
    pub(in crate::boxside) armed: bool,
}

impl Drop for Stopper<'_> {
    fn drop(&mut self) {
        if self.armed {
            // The run is already leaving on a panic, with nowhere left to report a failed terminate to.
            let _ = self.job.terminate(STOPPED);
        }
    }
}

/// The read ends of the command's two pipes.
pub(super) struct Pipes {
    pub(super) stdout: File,
    pub(super) stderr: File,
}
