//! Watching a started command to its end: the wait on its process, its output readers and the job it left.

use std::cell::RefCell;
use std::io;
use std::sync::Arc;

use gate_watchdog::Kill;
use gate_win32::{Job, Running};
use gate_wire::stamp::Tag;

use crate::boxside::ceiling::Ceiling;
use crate::boxside::forward::{DRAIN, Forwarders};
use crate::boxside::preflight;
use crate::boxside::run::{Beat, CLOSED_STATUS, FAILED_STATUS, Launched, Look, Of, StopSignal, WAIT_STEP, failed};
use crate::boxside::stamping;
use crate::boxside::stop::{Ending, STOPPED, end_for_kill, terminate_and_wait};
use crate::console::Console;
use crate::remote::{CpuUsed, cpu_line, peak_commit_line, status_line};
use crate::resolve::{self, Environment};
use crate::run::end_leftovers;

#[cfg(doc)]
use crate::boxside::forward::ClientGone;

#[cfg(doc)]
use crate::boxside::run::{One, ended_whole, not_started};

/// Forwards the running command's output, waits for its main process to exit, then drains the readers as
/// [`Forwarders::drain`] does — up to [`DRAIN`], and past it up to its hang guard for a reader that is only behind;
/// the command's exit code. A failed write to the box's own output means the client closed the connection,
/// whenever it is noticed: the command's job is stopped then, before the readers drain or after them, and
/// [`Ran::Gone`] answered for it instead. Should the box fail first, the job is terminated, so the command does
/// not outlive a run that no longer watches it. The heartbeat watches the job once the readers drain its pipes, so no
/// CPU read runs while the command's output is left unread, and stops watching it once the wait ends, however it ends.
/// Once the command has exited, what it left in its job but the processes of `keep` is ended ([`end_what_it_left`])
/// before the readers drain, so a leftover holding its output open costs no drain time, and before the outputs are
/// listed. Under the box's ceiling, a command that passes it has its job ended, the readers drain, then the ceiling
/// says the kill, and the run goes on as [`Ran::Killed`]; the ceiling's clock stops as the wait ends, and its adjusted
/// line is said once the readers drained, but for a client gone or a wait that failed. The failures the ceiling met while
/// it watched are said then too, first, but for a client gone ([`Ceiling::say_failures`]). A command that exited by itself
/// has its whole exit code said in the status line after that, under a ceiling or not ([`status_line`]). The most memory
/// the job had committed at once is said once the readers drained ([`say_peak_commit`]): right before the status line of
/// a command that exited, and before the kill is said of one that was killed. The looks for a kill write nothing and wait
/// for no output lock, and neither does anything between the look that finds one and the last end of the job, a second
/// after a first that failed included, so a client that takes no more output cannot keep the command from being ended.
/// That look hands over the ceiling with the kill, so a kill is always said by the ceiling that found it.
pub(super) fn watch(started: Started<'_, '_>, console: &mut Console) -> Result<Ran, u32> {
    watch_of(started, Of::Run, console)
}

/// [`watch`] for a command of `of`, whose CPU only a run's command has said ([`say_cpu`]), right before its peak commit
/// line: a command that exited by itself has its whole exit code said in the status line once
/// its readers drained, after any adjusted line and right after its job's peak commit line; a killed one has its peak
/// commit line said by [`killed`], once its job was ended. A stage preparation's says no adjusted line, no CPU or peak commit
/// line, no status line and no kill line or tag, since the run has not started for the PC and goes on to its hooks or to a refusal ([`killed`]).
pub(super) fn watch_of(started: Started<'_, '_>, of: Of, console: &mut Console) -> Result<Ran, u32> {
    let for_the_run = of != Of::StagePrep;
    let Started {
        job,
        launched,
        keep,
        beat,
        mut ceiling,
        wsl,
        nonce,
    } = started;
    let told = Told { nonce, keep, of };
    let Launched { running, pipes } = launched;
    let forwarders = match Forwarders::start(
        pipes.stdout,
        pipes.stderr,
        crate::boxside::forward::Stamping::Tags(Tag::Out, Tag::Err),
        crate::boxside::forward::Sink::Own {
            lock: beat.lock,
            gone: beat.gone,
        },
    ) {
        Ok(forwarders) => forwarders,
        Err(error) => {
            let status = ended_and_failed(job, &format!("cannot start reading the command's output: {error}"), console);
            say_failures(ceiling.as_ref(), console);
            return Err(status);
        }
    };
    let watched = Watched {
        job,
        running: &running,
        forwarders,
        watching: Watching::Command,
        kept: RefCell::default(),
    };
    beat.watch(job, wsl);
    // No stop is looked for: a stop ends the command through its job, and the status it ends with passes.
    let waited = watched.wait(
        None,
        || {
            let kill = ceiling.as_mut()?.look()?;
            ceiling.take().map(|ceiling| (kill, ceiling))
        },
        console,
    );
    beat.unwatch();
    match waited {
        WaitEnd::Exited { code, .. } => {
            let ceiling = ceiling.map(Ceiling::closed);
            beat.adjusted.set(ceiling.as_ref().and_then(Ceiling::adjusted_seconds));
            end_what_it_left(job, keep, console);
            // A write that found the client gone while the readers drained: its line said, the command still started.
            let Ok(left) = watched.drained(console) else {
                return Ok(Ran::Gone);
            };
            Watched::say_kept(&left, console);
            if let Some(ceiling) = &ceiling {
                ceiling.ended(for_the_run, console);
            }
            // ssh passes on only the low byte of the box's exit, so the whole code goes to the client as a line.
            if for_the_run {
                say_used(job, beat, &told, console);
                beat.say_protocol(console, &status_line(nonce, code));
            }
            Ok(Ran::Exited(code))
        }
        WaitEnd::Killed((kill, ceiling)) => {
            let ceiling = ceiling.closed();
            beat.adjusted.set(ceiling.adjusted_seconds());
            Ok(killed(watched, kill, (&ceiling, for_the_run.then_some(&told)), beat, console))
        }
        WaitEnd::ClientGone => {
            watched.client_gone(console);
            Ok(Ran::Gone)
        }
        WaitEnd::Failed { status, .. } => {
            let status = watched.wait_failed(status, console);
            say_failures(ceiling.as_ref(), console);
            Err(status)
        }
    }
}

/// Says the failures `ceiling` kept ([`Ceiling::say_failures`]); nothing for a command under none.
fn say_failures(ceiling: Option<&Ceiling<'_>>, console: &mut Console) {
    if let Some(ceiling) = ceiling {
        ceiling.say_failures(console);
    }
}

/// What the client is told of an ended command's job ([`say_used`]): of the run of `nonce`, the processes `keep` that the
/// box itself put in the job, and what the command was for.
struct Told<'a> {
    nonce: &'a str,
    keep: &'a [u32],
    of: Of,
}

/// Says what the ended command of `job` used, as `told` says: a run's command's CPU ([`say_cpu`]), then its peak
/// committed memory ([`say_peak_commit`]).
fn say_used(job: &Job, beat: &Beat<'_>, told: &Told<'_>, console: &mut Console) {
    if told.of == Of::Run {
        say_cpu(job, beat, told, console);
    }
    say_peak_commit(job, beat, told.nonce, console);
}

/// Says the CPU the processes of `job` used and how many it ever held, those the box itself put in it not counted
/// ([`cpu_line`]), all from one read; nothing for a job that cannot be read, whose run then has no figure.
fn say_cpu(job: &Job, beat: &Beat<'_>, told: &Told<'_>, console: &mut Console) {
    if let Ok(accounting) = job.accounting() {
        let own = accounting
            .total_processes
            .saturating_sub(u32::try_from(told.keep.len()).unwrap_or(u32::MAX));
        let used = CpuUsed::of_ticks(accounting.user, accounting.system, own, false);
        beat.say_protocol(console, &cpu_line(told.nonce, &used));
    }
}

/// Says the most memory the processes of `job` had committed at once, under a ceiling or not, for the run of `nonce`
/// ([`peak_commit_line`]); nothing for a job that cannot be read, whose run's release then has no figure.
fn say_peak_commit(job: &Job, beat: &Beat<'_>, nonce: &str, console: &mut Console) {
    if let Ok(bytes) = job.peak_commit() {
        beat.say_protocol(console, &peak_commit_line(nonce, bytes));
    }
}

/// How a command came to its end: it exited with its status, the box's ceiling killed it, its client went, or it never
/// started.
pub(in crate::boxside) enum Ran {
    /// The command started and its client closed the connection before its end was told: its job is stopped and the
    /// closed connection said, and the run ends with [`CLOSED_STATUS`] once its failed run's set is packed.
    Gone,
    /// The command ran and exited with its status.
    Exited(u32),
    /// The command never started: its program was not found, no shell could run it, its variables could not be built,
    /// or the box could not create its process. `u32` is the start failure's status, as [`not_started`] gives it.
    NotStarted(u32),
    /// The box's ceiling or backstop killed the command, for the kill `Kill`: only a ceiling kill packs failure outputs.
    Killed(Kill),
}

/// The box's ceiling found the command of `watched` past a limit for `kill`: its job is ended, once more when it still
/// holds processes or could not be ended, and the readers drain ([`Watched::killed`]), a client gone meanwhile answered as
/// [`Ran::Gone`], with no kill said. Nothing is written before the last of those ends, so the command's end waits on no
/// client. Then the failures `ceiling` kept are said ([`Ceiling::say_failures`]) and, for a run, whose `told` is given,
/// what the job used, unless the job could not be ended ([`say_used`]), and the ceiling says the
/// kill, a note first when the job was still not ended: the client reads little past the kill tag, so what it used comes
/// before it. The run goes on as [`Ran::Killed`], a kill whatever the ending left. With no `told`, a stage preparation's
/// kill, only the kept failures are said here: [`ended_whole`] says what the ending left.
/// `--test-box-kill-leaves` stands in for what that last ending leaves.
fn killed(watched: Watched<'_>, kill: Kill, (ceiling, told): (&Ceiling<'_>, Option<&Told<'_>>), beat: &Beat<'_>, console: &mut Console) -> Ran {
    let job = watched.job;
    // The client went while the readers drained, before the kill was said: the closed connection is said instead.
    let Ok(ending) = watched.killed(console) else {
        return Ran::Gone;
    };
    let ending = match beat.seams.kill_leaves {
        Some(left) => Ok(Ending {
            left: usize::try_from(left).unwrap_or(usize::MAX),
            late: None,
        }),
        None => ending,
    };
    ceiling.say_failures(console);
    if let Some(told) = told {
        if ending.is_ok() {
            say_used(job, beat, told, console);
        }
        ceiling.killed(kill, &ending, console);
    }
    Ran::Killed(kill)
}

/// A command just started that [`watch`] sees to its end: its job, its main process and pipes, the processes of its
/// job that outlive it by design, the run's output lock and heartbeat, the box's ceiling on it, `None` for none, and
/// whether it is a WSL command ([`One::wsl`]), whose WSL VM's CPU the heartbeat counts too.
pub(super) struct Started<'s, 'b> {
    pub(super) job: &'s Arc<Job>,
    pub(super) launched: Launched,
    pub(super) keep: &'s [u32],
    pub(super) beat: &'s Beat<'b>,
    pub(super) ceiling: Option<Ceiling<'s>>,
    pub(super) wsl: bool,
    /// The run's nonce, which the CPU line ([`cpu_line`]), the peak commit line ([`peak_commit_line`]) and the status line of a command that exited
    /// ([`status_line`]) name.
    pub(super) nonce: &'s str,
}

/// Ends what the command that exited left in its `job` as a local run does ([`end_leftovers`]), its gates spared,
/// under the box's own state root, resolved as `gate run` resolves it with no `--state-dir`, and the processes of
/// `keep` spared too: the console's donor, which a spared gate may still be using, and which the box ends itself once
/// the wait for the command is over. A root that cannot be resolved is said in a fixed line, naming no path, and the
/// whole job terminated, so no build server outlives the run; the run's status stands.
fn end_what_it_left(job: &Job, keep: &[u32], console: &mut Console) {
    if let Ok(root) = resolve::root(None, &Environment::from_process()) {
        end_leftovers(job, &root.root, keep, console);
    } else {
        // Ended before anything is said, so a client that takes no more output cannot keep the job alive.
        let ended = job.terminate(STOPPED);
        stamping::err(
            console,
            "gate: cannot end the run's job: the box's state root cannot be resolved; ending the whole job",
        );
        if let Err(error) = ended {
            stamping::err(console, &unterminated(job, &error));
        }
    }
}

/// The line saying the job of a process could not be terminated, for `error`.
fn unterminated(job: &Job, error: &io::Error) -> String {
    format!("gate: and could not terminate the job {}: {error}", job.name())
}

/// Which process the box watches, as its lines name it.
#[derive(Clone, Copy)]
pub(in crate::boxside) enum Watching {
    Command,
    Restore,
    Packages,
    /// A git step of the box's own ([`preflight::run_git`]), whose failed wait its step's own line says.
    Git,
}

impl Watching {
    /// Its name in the line of a wait that failed.
    fn what(self) -> &'static str {
        match self {
            Watching::Command => "the command",
            Watching::Restore => "the restore",
            Watching::Packages => "the package restore",
            Watching::Git => "git",
        }
    }

    /// What the box does instead when it cannot read the stop signal while it waits.
    pub(in crate::boxside) fn while_waiting(self) -> &'static str {
        match self {
            Watching::Command => "watching the command",
            Watching::Restore => "watching the restore",
            Watching::Packages => "watching the package restore",
            Watching::Git => "watching git",
        }
    }

    /// The line said when a leftover process still holds its output open once its main process exited.
    pub(in crate::boxside) fn leftover(self) -> &'static str {
        match self {
            Watching::Command => "gate: remote command's output is still held open by a leftover process; stopped reading",
            Watching::Restore => "gate: remote the restore's output is still held open by a leftover process; stopped reading",
            Watching::Packages => "gate: remote the package restore's output is still held open by a leftover process; stopped reading",
            Watching::Git => preflight::GIT_LEFTOVER,
        }
    }
}

/// A started process the box watches to its end: its job, its main process, the readers forwarding its output, and
/// which process it is.
pub(in crate::boxside) struct Watched<'a> {
    pub(in crate::boxside) job: &'a Job,
    pub(in crate::boxside) running: &'a Running,
    pub(in crate::boxside) forwarders: Forwarders,
    pub(in crate::boxside) watching: Watching,
    /// The lines the wait had to say, unsaid: each ending says them ([`Watched::say_kept`]) once the job is ended and its
    /// output drained.
    pub(in crate::boxside) kept: RefCell<Vec<String>>,
}

/// How the wait for a watched process's main process ended, a look for a kill finding a `K`.
pub(in crate::boxside) enum WaitEnd<K> {
    /// It exited with `code`; `stopped` when a stop set the run's signal, looked at only when a signal was given.
    Exited { code: u32, stopped: bool },
    /// The look for a kill found this one first; the process still runs.
    Killed(K),
    /// The run's [`ClientGone`] was set first, by a forwarded line or a heartbeat line or probe whose write to the box's
    /// own output found its reader gone: the client closed the connection.
    ClientGone,
    /// The box could not wait for it, for `why`: the status 1, its job terminated and its line said, but for git, whose
    /// step says `why` in its own failure line.
    Failed { status: u32, why: String },
}

impl Watched<'_> {
    /// Says the lines a wait kept ([`Watched::kept`]), once its process's job is ended and its output drained.
    pub(in crate::boxside) fn say_kept(kept: &[String], console: &mut Console) {
        for line in kept {
            stamping::err(console, line);
        }
    }

    /// Waits for the main process to exit, looking every [`WAIT_STEP`] whether the client is still there and, when
    /// `stop` is given, whether a stop came: a stop terminates the job, so the main process exits and the wait sees it,
    /// and is looked at once more as it exits, so a stop that ended the job before the box looked counts too. Each look
    /// while the process runs also asks `look` for a kill, which ends the wait. Nothing is written between two looks,
    /// so a client that takes no more output cannot hold back a kill: what the wait has to say is kept
    /// ([`Watched::kept`]). Only a wait that failed, its job already ended, says its line on `console`.
    pub(in crate::boxside) fn wait<K>(
        &self,
        stop: Option<&StopSignal<'_>>,
        mut look: impl FnMut() -> Option<K>,
        console: &mut Console,
    ) -> WaitEnd<K> {
        let mut stopped = false;
        loop {
            if let Some(end) = self.step(stopped, stop, &mut look, console) {
                return end;
            }
            if !stopped && self.stop_seen(stop) {
                stopped = true;
                if let Err(error) = end_for_kill(self.job) {
                    self.kept.borrow_mut().push(unterminated(self.job, &error));
                }
            }
        }
    }

    /// One step of [`Watched::wait`]: its end when the main process exited, the client went, `look` found a kill or the
    /// wait failed; `None` while the process runs on. `stopped` is whether a stop was already seen.
    fn step<K>(
        &self,
        stopped: bool,
        stop: Option<&StopSignal<'_>>,
        look: &mut impl FnMut() -> Option<K>,
        console: &mut Console,
    ) -> Option<WaitEnd<K>> {
        match self.running.wait(WAIT_STEP) {
            // git's job is its own, which `gate box stop` cannot reach: a git that exited was stopped only when this
            // wait ended its job.
            Ok(Some(code)) => Some(WaitEnd::Exited {
                code,
                stopped: stopped || (!matches!(self.watching, Watching::Git) && self.stop_seen(stop)),
            }),
            Ok(None) if self.forwarders.client_gone() => Some(WaitEnd::ClientGone),
            Ok(None) => look().map(WaitEnd::Killed),
            Err(error) => {
                let why = format!("cannot wait for {}: {error}", self.watching.what());
                // git's step ends its own job and says a terminate that failed with its own line.
                let status = match self.watching {
                    Watching::Git => FAILED_STATUS,
                    Watching::Command | Watching::Restore | Watching::Packages => ended_and_failed(self.job, &why, console),
                };
                Some(WaitEnd::Failed { status, why })
            }
        }
    }

    /// Whether `stop`, when given, says a stop came, the line saying it cannot be read kept the first time.
    fn stop_seen(&self, stop: Option<&StopSignal<'_>>) -> bool {
        match stop.map(|stop| stop.look(self.watching.while_waiting())) {
            Some(Look::Stopped) => true,
            Some(Look::Go(unread)) => {
                self.kept.borrow_mut().extend(unread);
                false
            }
            None => false,
        }
    }

    /// Once the main process exited: drains the readers as [`Forwarders::drain`] does — up to [`DRAIN`], and past it
    /// up to its hang guard for a reader that is only behind. A write to the box's own output that failed meanwhile
    /// stops the job and answers [`CLOSED_STATUS`]. Else nothing is said, and the answer holds the line of a leftover
    /// process still holding the output open, empty when none does: the caller says it once the job is ended.
    pub(in crate::boxside) fn drained(self, console: &mut Console) -> Result<Vec<String>, u32> {
        let drained = self.forwarders.drain(DRAIN);
        if drained.client_gone {
            return Err(closed_connection(self.job, end_for_kill(self.job), console));
        }
        Ok(if drained.all_ended {
            Vec::new()
        } else {
            vec![self.watching.leftover().to_owned()]
        })
    }

    /// The box's ceiling found the process past a limit: its job is ended first, and once more at once when it still
    /// holds processes or could not be ended ([`end_for_kill`]). Then the readers drain as [`Forwarders::drain`] does — up
    /// to [`DRAIN`], and past it up to its hang guard for a reader that is only behind; how the last ending went, which the
    /// ceiling says. A write to the box's own output that failed meanwhile answers [`CLOSED_STATUS`], and a leftover
    /// process still holding the output open is said, the job's endings being over by then.
    pub(in crate::boxside) fn killed(self, console: &mut Console) -> Result<io::Result<Ending>, u32> {
        let ending = end_for_kill(self.job);
        let drained = self.forwarders.drain(DRAIN);
        if drained.client_gone {
            return Err(closed_connection(self.job, ending, console));
        }
        if !drained.all_ended {
            stamping::err(console, self.watching.leftover());
        }
        Ok(ending)
    }

    /// The client closed the connection: the job is ended first ([`end_for_kill`]), then the readers drain as
    /// [`Forwarders::drain`] does — up to [`DRAIN`], and past it up to its hang guard for a reader that is only behind;
    /// the closed connection is said, then what the wait kept; [`CLOSED_STATUS`].
    pub(in crate::boxside) fn client_gone(self, console: &mut Console) -> u32 {
        let ending = end_for_kill(self.job);
        self.forwarders.drain(DRAIN);
        let status = closed_connection(self.job, ending, console);
        Watched::say_kept(&self.kept.into_inner(), console);
        status
    }

    /// The wait for the main process failed, its line said: the job is ended and waited for, then the readers drain
    /// as [`Forwarders::drain`] does — up to [`DRAIN`], and past it up to its hang guard for a reader that is only
    /// behind — so no line of the process is forwarded after the box's next line; then what the ending left is said.
    /// `status`, the wait's own.
    pub(in crate::boxside) fn wait_failed(self, status: u32, console: &mut Console) -> u32 {
        let ending = terminate_and_wait(self.job);
        self.forwarders.drain(DRAIN);
        match ending {
            Ok(ending) => ending.say(self.job.name(), console),
            Err(error) => stamping::err(console, &format!("gate: remote could not stop job {}: {error}", self.job.name())),
        }
        status
    }
}

/// Ends the job of a process the box can no longer watch, once more at once when the first ending failed or left
/// processes ([`end_for_kill`]), then says the box's own failure `problem` and what the ending left: nothing is written
/// while the job may still run, so a client that takes no more output cannot keep it alive. Status 1.
fn ended_and_failed(job: &Job, problem: &str, console: &mut Console) -> u32 {
    let ending = end_for_kill(job);
    let status = failed(console, problem);
    match ending {
        Ok(ending) => ending.say(job.name(), console),
        Err(error) => stamping::err(console, &format!("gate: and could not terminate the job {}: {error}", job.name())),
    }
    status
}

/// The answer to a run whose client closed the connection, its job's `ending` already decided and its readers already
/// drained: says on stderr what became of the job — `stopped` with no process left, `stopping` before why it did not
/// stop — best effort, since the stream that failed may be the one it is said on. [`CLOSED_STATUS`], which the box
/// exits with.
fn closed_connection(job: &Job, ending: io::Result<Ending>, console: &mut Console) -> u32 {
    let said = if matches!(&ending, Ok(Ending { left: 0, .. })) {
        "stopped"
    } else {
        "stopping"
    };
    stamping::err(
        console,
        &format!("gate: remote the client closed the connection; {said} job {}", job.name()),
    );
    match ending {
        Ok(ending) => ending.say(job.name(), console),
        Err(error) => stamping::err(console, &format!("gate: remote could not stop job {}: {error}", job.name())),
    }
    CLOSED_STATUS
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs::File;
    use std::process::Command;
    use std::rc::Rc;
    use std::time::Duration;

    use gate_win32::{Job, NamedEvent, PipedConsole, Running, system_directory};

    use super::{WaitEnd, Watched, Watching};
    use crate::boxside::forward::{ClientGone, Forwarders, OutputLock, Sink};
    use crate::boxside::preflight::Git;
    use crate::boxside::run::StopSignal;
    use crate::boxside::stamping;
    use crate::console::Console;
    use crate::remote::launch;

    /// Starts git with `args` in a job of its own, its input held open and its output forwarded: its job, its process,
    /// the readers of its output and the write end of its input.
    #[expect(clippy::expect_used, reason = "a test whose git cannot be started must fail loudly")]
    fn started_git(args: &[&str]) -> (Job, Running, Forwarders, Option<File>) {
        let command = Git::find().command(args).expect("git is on PATH; the unit tests need it");
        let launch = launch::piped_launch(&command, PipedConsole::Attached).expect("git's launch is built");
        let job = launch::call_job(false).expect("git's job is made");
        let (suspended, stdout, stderr, stdin) = launch::launched(&launch, &job, true).expect("git is created");
        let running = suspended.assign_and_resume(&job).expect("git runs");
        let (lock, gone) = (OutputLock::default(), ClientGone::default());
        let sink = Sink::Own { lock: &lock, gone: &gone };
        let forwarders = Forwarders::start(stdout, stderr, stamping::forwarded(), sink).expect("git's output is read");
        (job, running, forwarders, stdin)
    }

    /// Runs git with `args` ([`started_git`]) and waits for it as a restore is waited for, against a stop signal that
    /// cannot be read; `exits` lets git end before the wait, else the look ends the wait on its second call. The wait's
    /// end, the notes it said and the lines it kept.
    #[expect(clippy::expect_used, reason = "a test whose git or event cannot be made must fail loudly")]
    fn waited_on_an_unread_stop(args: &[&str], exits: bool) -> (WaitEnd<()>, Vec<String>, Vec<String>) {
        let (job, running, forwarders, stdin) = started_git(args);
        if exits {
            assert!(running.wait(Duration::from_secs(600)).expect("git is waited for").is_some(), "git exits");
        }
        let name = format!(r"Local\gate-test-unread-stop-{}-{exits}", std::process::id());
        let _made = NamedEvent::create_new_manual(&name).expect("the event is made");
        // Opened to be set only, so a look cannot read it.
        let event = NamedEvent::open_to_set(&name).expect("the event opens").expect("the event is there");
        let signal = StopSignal::sharing(&event, "k", &Rc::default());
        let watched = Watched {
            job: &job,
            running: &running,
            forwarders,
            watching: Watching::Restore,
            kept: RefCell::default(),
        };
        let mut console = Console::new();
        let mut looks = 0;

        let end = watched.wait(
            Some(&signal),
            || {
                looks += 1;
                (looks > 1).then_some(())
            },
            &mut console,
        );

        drop(stdin);
        (end, console.take_notes(), watched.kept.take())
    }

    #[test]
    fn a_wait_on_a_running_process_keeps_the_line_of_an_unread_stop_signal() {
        let (end, notes, kept) = waited_on_an_unread_stop(&["hash-object", "--stdin"], false);

        assert!(matches!(end, WaitEnd::Killed(())), "the look ended the wait");
        assert_eq!(notes, Vec::<String>::new());
        assert_eq!(kept.len(), 1, "{kept:?}");
    }

    #[test]
    fn a_wait_on_an_exited_process_keeps_the_line_of_an_unread_stop_signal() {
        let (end, notes, kept) = waited_on_an_unread_stop(&["--version"], true);

        assert!(matches!(end, WaitEnd::Exited { stopped: false, .. }), "git ran to its end, unstopped");
        assert_eq!(notes, Vec::<String>::new());
        assert_eq!(kept.len(), 1, "{kept:?}");
    }

    /// Starts a `cmd.exe` in a job of its own that exits leaving a `ping` holding its output open: its job, whose close
    /// ends the `ping`, its process and the readers of its output.
    #[expect(clippy::expect_used, reason = "a test whose cmd cannot be started must fail loudly")]
    fn started_leaving_a_ping() -> (Job, Running, Forwarders) {
        let mut command = Command::new(system_directory().expect("the system folder is read").join("cmd.exe"));
        command.args(["/c", "start", "/b", "ping", "-n", "600", "127.0.0.1"]);
        let launch = launch::piped_launch(&command, PipedConsole::Hidden).expect("cmd's launch is built");
        let job = launch::call_job(false).expect("cmd's job is made");
        let (suspended, stdout, stderr, _) = launch::launched(&launch, &job, false).expect("cmd is created");
        let running = suspended.assign_and_resume(&job).expect("cmd runs");
        let (lock, gone) = (OutputLock::default(), ClientGone::default());
        let sink = Sink::Own { lock: &lock, gone: &gone };
        let forwarders = Forwarders::start(stdout, stderr, stamping::forwarded(), sink).expect("cmd's output is read");
        (job, running, forwarders)
    }

    #[test]
    #[expect(clippy::expect_used, reason = "a test whose cmd cannot be waited for must fail loudly")]
    fn a_drain_past_a_leftover_process_gives_its_line_back_unsaid() {
        let (job, running, forwarders) = started_leaving_a_ping();
        assert!(running.wait(Duration::from_secs(600)).expect("cmd is waited for").is_some(), "cmd exits");
        let watched = Watched {
            job: &job,
            running: &running,
            forwarders,
            watching: Watching::Restore,
            kept: RefCell::default(),
        };
        let mut console = Console::new();

        let drained = watched.drained(&mut console);

        assert_eq!(console.take_notes(), Vec::<String>::new());
        assert_eq!(drained, Ok(vec![Watching::Restore.leftover().to_owned()]));
    }

    #[test]
    fn a_client_gone_says_the_kept_lines_once_after_the_closed_connection() {
        let (job, running, forwarders, stdin) = started_git(&["hash-object", "--stdin"]);
        let watched = Watched {
            job: &job,
            running: &running,
            forwarders,
            watching: Watching::Restore,
            kept: RefCell::new(vec!["gate: a kept line".to_owned()]),
        };
        let mut console = Console::new();

        watched.client_gone(&mut console);

        drop(stdin);
        let notes = console.take_notes();
        let at = |line: &str| notes.iter().position(|note| note.starts_with(line));
        let closed = at("gate: remote the client closed the connection;");
        assert!(closed.is_some_and(|closed| at("gate: a kept line") > Some(closed)), "{notes:?}");
        assert_eq!(notes.last().map(String::as_str), Some("gate: a kept line"), "{notes:?}");
        assert_eq!(notes.iter().filter(|note| *note == "gate: a kept line").count(), 1, "{notes:?}");
    }
}
