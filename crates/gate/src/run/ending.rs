//! Ending the command's job: its leftovers, the processes that escaped it, the gates it spares, and the `Stopper` and
//! `Ends` that stop it.

use std::cell::RefCell;
use std::collections::HashSet;
use std::io;
use std::time::{Duration, Instant};

use gate_state::{KernelObject, StateRoot};
use gate_win32::{Job, OpenedJob, Running, StoppableProcess};
use jiff::Timestamp;
use proc_table::{ProcessTree, Win32ProcessTable};

use crate::boxside::forward::OutputBytes;
use crate::console::Console;
use crate::escaped::{self, Found, Reach, Reached, Recorded};
use crate::stopping::failure;
use crate::watch::Watched;

use super::key_wait::Figures;
use super::{CONSOLE_HOST_IMAGE, CONTROL_C_EXIT, END_PASSES, Run, STOP_WAIT, STOPPED};

impl Run<'_> {
    /// What a kill of the command in `job` reaches: the job, and the state root that names a gate's job.
    fn reach<'s>(&'s self, job: &'s Job) -> Reach<'s> {
        Reach { job, root: &self.root.root }
    }

    /// What ends the command `running` in `job`: the job with what its kill reaches outside it, and the command.
    pub(super) fn ender<'s>(&'s self, job: &'s Job, running: &'s Running) -> Ender<'s> {
        Ender {
            reach: self.reach(job),
            running,
        }
    }
}

/// Terminates the job, and ends the processes that left it, when dropped armed: on a return or a panic the run did not
/// plan for after the command started.
pub(super) struct Stopper<'a, E: Ends> {
    /// The job and what its stop reaches outside it.
    pub(super) ends: E,
    /// The processes outside the job the watch recorded, which the stop ends too.
    pub(super) recorded: &'a RefCell<Recorded>,
    pub(super) armed: bool,
}

impl<E: Ends> Drop for Stopper<'_, E> {
    fn drop(&mut self) {
        if self.armed {
            // The run is already leaving on a failure, with nowhere left to report a failed terminate to.
            let _ = self.ends.terminate(STOPPED, STOP_WAIT, earlier(Some(self.recorded)));
        }
    }
}

/// What the ends of a run stop: the command's job with the processes that left it, and the command itself.
pub(super) trait Ends {
    /// What `earlier` found with what a look now finds outside the job ([`Reach::look`]).
    fn look(&self, earlier: Found) -> Found;
    /// Terminates the job with `status` and ends the processes outside it, `earlier`'s with those a look finds now
    /// ([`Reach::terminate`]).
    fn terminate(&self, status: u32, wait: Duration, earlier: Found) -> io::Result<Reached>;
    /// Waits at most `timeout` for the command; its exit code once it has exited, `None` while it still runs.
    fn wait(&self, timeout: Duration) -> io::Result<Option<u32>>;
}

/// The command's job, what its stop reaches outside it, and the command's process.
pub(super) struct Ender<'a> {
    pub(super) reach: Reach<'a>,
    pub(super) running: &'a Running,
}

impl Ends for Ender<'_> {
    fn look(&self, earlier: Found) -> Found {
        self.reach.look(earlier)
    }

    fn terminate(&self, status: u32, wait: Duration, earlier: Found) -> io::Result<Reached> {
        self.reach.terminate(status, wait, earlier)
    }

    fn wait(&self, timeout: Duration) -> io::Result<Option<u32>> {
        self.running.wait(timeout)
    }
}

/// The command's started job and process, the processes outside the job its watch records, which every end of the run
/// but the command's own exit ends: `None` once the command has exited; and the figures it runs under.
#[derive(Clone, Copy)]
pub(super) struct Started<'a> {
    pub(super) job: &'a Job,
    pub(super) running: &'a Running,
    pub(super) recorded: Option<&'a RefCell<Recorded>>,
    /// The bytes the command's readers have read, which the watch's stall counts.
    pub(super) output: &'a OutputBytes,
    pub(super) figures: Figures,
}

/// The processes outside the job the watch `recorded` that an end of the run after `watched` reaches: none after the
/// command's own exit, which leaves what it left running outside its job.
pub(super) fn records_after<'a>(watched: &Watched, recorded: Option<&'a RefCell<Recorded>>) -> Option<&'a RefCell<Recorded>> {
    match watched {
        Watched::Exited(_) => None,
        Watched::Killed { .. } | Watched::Interrupted => recorded,
    }
}

/// What the watch `recorded` outside the job, as a kill's earlier look: its processes, parents first; nothing when
/// there is no record. A record the watch is still writing, which no end of the run reads while a sample runs, is
/// nothing, so the stop on a panic never panics itself.
pub(super) fn earlier(recorded: Option<&RefCell<Recorded>>) -> Found {
    recorded
        .and_then(|recorded| recorded.try_borrow().ok())
        .map_or_else(Found::default, |recorded| Found::recorded(&recorded))
}

/// Terminates the job `ends` names after a failure of the gate's own, ends the processes that left it, those the watch
/// `recorded` with them, and gives the command a moment to end.
pub(super) fn stop(ends: &impl Ends, recorded: Option<&RefCell<Recorded>>, console: &mut Console) {
    match ends.terminate(STOPPED, STOP_WAIT, earlier(recorded)) {
        Ok(reached) => say_problems(&reached, console),
        Err(error) => {
            console.err(&format!("gate: and could not terminate the command's job: {error}"));
            return;
        }
    }
    await_stopped(ends, console);
}

/// Terminates the job `ends` names of a killed command, which held `processes` processes, ends the processes that left
/// it, those the watch `recorded` with them, and gives the command a moment to end.
pub(super) fn kill(ends: &impl Ends, recorded: Option<&RefCell<Recorded>>, processes: u32, console: &mut Console) {
    match ends.terminate(STOPPED, STOP_WAIT, earlier(recorded)) {
        Ok(reached) => {
            console.err(&escaped::terminated_line(processes, &reached.ended));
            say_problems(&reached, console);
        }
        Err(error) => {
            console.err(&format!("gate: could not terminate the command's job: {error}"));
            return;
        }
    }
    await_stopped(ends, console);
}

/// Looks for the processes that left the command's job as soon as the interrupt arrives, while the in-job process that
/// started them may still run, then waits up to [`STOP_WAIT`] for the command, which had the Ctrl+C too, to end on its
/// own; its own status, with whatever it left in its job terminated and the processes that left it ended: those that
/// first look found and those a second look at the terminate finds. One still running then has its job terminated and
/// those processes ended the same way, and the status is `STATUS_CONTROL_C_EXIT`. The processes the watch `recorded`
/// outside the job are ended with those the first look found.
pub(super) fn interrupted(ends: &impl Ends, recorded: Option<&RefCell<Recorded>>, console: &mut Console) -> i64 {
    console.err("gate: interrupted; stopping the command");
    let early = ends.look(earlier(recorded));
    match ends.wait(STOP_WAIT) {
        Ok(Some(code)) => {
            // What the command left running in its job, or outside it, does not outlive the gate after a Ctrl+C.
            match ends.terminate(CONTROL_C_EXIT, STOP_WAIT, early) {
                Ok(reached) => say_problems(&reached, console),
                Err(error) => console.err(&format!("gate: could not terminate the command's job: {error}")),
            }
            return i64::from(code.cast_signed());
        }
        Ok(None) => console.err("gate: the command was still running 5 s after the interrupt; terminating its job"),
        Err(error) => console.err(&format!(
            "gate: cannot wait for the command after the interrupt: {error}; terminating its job"
        )),
    }
    match ends.terminate(CONTROL_C_EXIT, STOP_WAIT, early) {
        Ok(reached) => {
            say_problems(&reached, console);
            await_stopped(ends, console);
        }
        Err(error) => console.err(&format!("gate: could not terminate the command's job: {error}")),
    }
    i64::from(CONTROL_C_EXIT.cast_signed())
}

/// Ends what a command that exited left in its `job`, before its verdict is reached: every process in it but the gates
/// it holds, with the processes each one started and those in its job under `root`, since each such gate ends what its
/// own command leaves when that command exits; but the console hosts, which end with their last client; and but the
/// processes of `keep`, which the caller ends itself. It goes over the job in passes ([`in_passes`], [`end_pass`]), so
/// what a leftover starts while one pass ends it is ended by the next. A process a pass terminated is not terminated
/// again nor counted as left, but the passes go on while it is still going, up to the last ([`end_found`]). A run that
/// left nothing says nothing; a failure, or processes left after the last pass, is said once, on stderr and in the log,
/// and the run's status stands.
pub(crate) fn end_leftovers(job: &Job, root: &StateRoot, keep: &[u32], console: &mut Console) {
    let mut terminated = Vec::new();
    if let Some(problem) = in_passes(|ending| end_pass(job, root, keep, &mut terminated, ending)) {
        console.err(&format!("gate: cannot end the run's job: {problem}"));
    }
}

/// What one pass over the run's job found: how many of its processes it would end, and ended when it was let, and what
/// it could not open, judge or end.
pub(super) struct EndPass {
    pub(super) left: usize,
    /// Whether the job listed a process an earlier pass terminated that no wait had seen end by then.
    pub(super) going: bool,
    pub(super) problems: Vec<String>,
}

/// Runs `pass` over the run's job, ending what it finds (`pass(true)`), until a pass finds nothing left to end and no
/// terminated process still going, at most [`END_PASSES`] times; one more pass then only counts (`pass(false)`). What
/// to say: why a pass could not run; when the passes left processes, how many, with the first problem of the last pass
/// that ended processes or, after it, of the counting pass, so a terminate refused up to the cap is said; else the
/// first problem of the pass that found nothing left, or `None` when it met none. A problem of an earlier pass is not
/// said once a pass finds nothing left, since the process it was about had gone by then, or was met again.
pub(super) fn in_passes(mut pass: impl FnMut(bool) -> Result<EndPass, String>) -> Option<String> {
    let mut ending_problems = Vec::new();
    for _ in 0..END_PASSES {
        let found = match pass(true) {
            Ok(found) => found,
            Err(problem) => return Some(problem),
        };
        if found.left == 0 && !found.going {
            return found.problems.into_iter().next();
        }
        ending_problems = found.problems;
    }
    let counted = match pass(false) {
        Ok(counted) => counted,
        Err(problem) => return Some(problem),
    };
    if counted.left == 0 {
        return counted.problems.into_iter().next();
    }
    let count = format!("{} of its processes still ran after {END_PASSES} passes", counted.left);
    Some(match ending_problems.into_iter().chain(counted.problems).next() {
        Some(first) => format!("{count}; first: {first}"),
        None => count,
    })
}

/// One pass of the run's end over `job`, ending what it finds when `ending`: the job's processes are listed, then the
/// machine's in a snapshot, the gates among them spared with what runs under them and the console hosts
/// ([`spared_gates`]), and the processes of `keep`, and every other one ended that its own handle shows in the job still
/// and still running ([`opened_members`]), a member whose own handle shows it ended not counted, and with the start and
/// the parent the snapshot lists for its pid ([`by_start`]), so a pid freed and taken by a new process since the
/// snapshot, a spared gate's command's child included, is passed over, and left to the next pass to look at again. The
/// processes ended, and those earlier passes `terminated` that are still going, are given [`TERMINATE_CHECK`] together to
/// end before the next pass lists the job ([`end_and_wait`]). Those earlier passes terminated are not judged or ended
/// again, and those this one terminates are added to them ([`end_found`]).
///
/// # Errors
///
/// The job's processes or the process snapshot cannot be read: nothing is ended.
fn end_pass(
    job: &Job,
    root: &StateRoot,
    keep: &[u32],
    terminated: &mut Vec<TerminatedProcess<StoppableProcess>>,
    ending: bool,
) -> Result<EndPass, String> {
    let members = job.process_ids().map_err(|error| failure("QueryInformationJobObject", &error))?;
    end_found(&members, terminated, ending, |unended, problems| {
        let tree = ProcessTree::new(Win32ProcessTable.snapshot_without_command_lines());
        let mut spared = spared_gates(&members, &tree, |gate| gate_job(root, gate), problems)?;
        spared.extend(keep);
        let opened = opened_members(job, unended.iter().copied().filter(|pid| !spared.contains(pid)), problems);
        Ok(by_start(started(opened, problems), &tree))
    })
}

/// A process a pass terminated, the call accepted. Its handle stays open while the passes run, which keeps its pid from
/// being given to another process, so a member listed with that pid is this process.
pub(super) struct TerminatedProcess<P> {
    pid: u32,
    process: P,
    /// Whether a wait has seen it end; one not seen to end may still be finishing the start of a child.
    ended: bool,
}

/// What a pass over the job's `members` comes to. Those no earlier pass `terminated` are given to `find`, which judges
/// which of them to end and adds what it cannot judge to the problems; those it finds are counted as left and, when
/// `ending`, ended, each whose terminate was accepted added to `terminated`. Those an earlier pass terminated are
/// neither counted nor terminated again, but each that no wait had seen end before this listing makes the pass one with
/// processes still `going`, and is waited for with the new ones when `ending` ([`end_and_wait`]): it can stay in the
/// job for many seconds on a machine that gives it no CPU, and a start of a child it was in when it was terminated can
/// still finish, so only a listing after its end shows all it started. With no member left to judge, `find` is not
/// called.
///
/// # Errors
///
/// The failure of `find`: nothing is ended.
pub(super) fn end_found<P: Endable>(
    members: &[u32],
    terminated: &mut Vec<TerminatedProcess<P>>,
    ending: bool,
    find: impl FnOnce(&[u32], &mut Vec<String>) -> Result<ByStart<(u32, P)>, String>,
) -> Result<EndPass, String> {
    let (ours, unended): (Vec<u32>, Vec<u32>) = members
        .iter()
        .partition(|&&member| terminated.iter().any(|earlier| earlier.pid == member));
    let mut problems = Vec::new();
    let mut left = 0;
    let mut doomed = Vec::new();
    if !unended.is_empty() {
        let found = find(&unended, &mut problems)?;
        left = found.left();
        doomed = found.ended;
    }
    let still: Vec<_> = terminated
        .iter_mut()
        .filter(|earlier| !earlier.ended && ours.contains(&earlier.pid))
        .collect();
    let going = !still.is_empty();
    if ending {
        let accepted = end_and_wait(doomed, still, &mut problems);
        terminated.extend(accepted);
    }
    Ok(EndPass { left, going, problems })
}

/// Each of `members` that its own handle shows in `job` still, opened to be ended ([`opened_member`]); what cannot be
/// opened or judged is added to `problems`.
fn opened_members(job: &Job, members: impl Iterator<Item = u32>, problems: &mut Vec<String>) -> Vec<(u32, StoppableProcess)> {
    let mut opened = Vec::new();
    for pid in members {
        match opened_member(job, pid) {
            Ok(Some(process)) => opened.push((pid, process)),
            Ok(None) => {}
            Err(problem) => problems.push(problem),
        }
    }
    opened
}

/// A member's start and the id of the process that started it, as its own handle reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Origin {
    pub(super) start: Timestamp,
    pub(super) parent: u32,
}

/// Each of `opened` with its [`Origin`]; one whose start or parent cannot be read is left out, the failure added to
/// `problems`.
fn started(opened: Vec<(u32, StoppableProcess)>, problems: &mut Vec<String>) -> Vec<((u32, StoppableProcess), Origin)> {
    let mut started = Vec::new();
    for (pid, process) in opened {
        let start = match process.created() {
            Ok(start) => start,
            Err(error) => {
                problems.push(failure(&format!("GetProcessTimes({pid})"), &error));
                continue;
            }
        };
        match process.parent_pid() {
            Ok(parent) => started.push(((pid, process), Origin { start, parent })),
            Err(error) => problems.push(failure(&format!("reading the parent of {pid}"), &error)),
        }
    }
    started
}

/// What a pass found among the members it opened: those it ends, and how many it passed over as not the process the
/// snapshot listed under their pid.
pub(super) struct ByStart<T> {
    pub(super) ended: Vec<T>,
    pub(super) passed_over: usize,
}

impl<T> ByStart<T> {
    /// How many members make another pass needed: those it ends, which may have started others before they ended or
    /// refuse the terminate, and those it passed over, which the next pass's snapshot lists.
    pub(super) fn left(&self) -> usize {
        self.ended.len() + self.passed_over
    }
}

/// The members of `started`, each a pid with its [`Origin`] as its own handle reads it, that a pass ends: every one the
/// snapshot `tree` lists under its pid with that same start and parent, as [`crate::stopping::judged`] compares them.
/// The others are passed over and counted: a pid the snapshot lacks, or lists with another start or parent, has been
/// taken by a process that started since the snapshot, or since the snapshot read the name and parent of the one
/// before it there, and one whose start the snapshot could not read cannot be judged.
pub(super) fn by_start<T>(started: Vec<((u32, T), Origin)>, tree: &ProcessTree) -> ByStart<(u32, T)> {
    let listed = |pid: u32| {
        tree.get(pid).and_then(|process| {
            Some(Origin {
                start: process.created?,
                parent: process.parent_pid,
            })
        })
    };
    let (ended, passed_over): (Vec<_>, Vec<_>) = started.into_iter().partition(|((pid, _), origin)| listed(*pid) == Some(*origin));
    ByStart {
        ended: ended.into_iter().map(|(member, _)| member).collect(),
        passed_over: passed_over.len(),
    }
}

/// How long a pass gives the processes it terminated, and those earlier passes terminated that are still going, to end,
/// all together.
const TERMINATE_CHECK: Duration = Duration::from_secs(1);

/// Terminates every one of `doomed`, then gives them and those `still` going after an earlier pass's terminate
/// [`TERMINATE_CHECK`] together, from the first wait, to end before the next pass lists the job, each wait taking what
/// is left of that time ([`escaped::wait_left`]), `doomed` first. A process that was ending already counts as
/// terminated; one that refused the terminate is added to `problems` only when its wait has not seen it end. Returns
/// those of `doomed` whose terminate was accepted, and marks each process its wait saw end; a failed wait saw nothing.
pub(super) fn end_and_wait<P: Endable>(
    doomed: Vec<(u32, P)>,
    still: Vec<&mut TerminatedProcess<P>>,
    problems: &mut Vec<String>,
) -> Vec<TerminatedProcess<P>> {
    let refusals: Vec<Option<io::Error>> = doomed.iter().map(|(_, process)| process.terminate(STOPPED).err()).collect();
    let mut deadline = None;
    let mut seen_to_end = |process: &P| {
        let (end, left) = escaped::wait_left(deadline, TERMINATE_CHECK, Instant::now());
        deadline = Some(end);
        matches!(process.wait(left), Ok(true))
    };
    let mut accepted = Vec::new();
    for ((pid, process), refused) in doomed.into_iter().zip(refusals) {
        let ended = seen_to_end(&process);
        match refused {
            None => accepted.push(TerminatedProcess { pid, process, ended }),
            Some(error) if !ended => problems.push(failure(&format!("TerminateProcess({pid})"), &error)),
            Some(_) => {}
        }
    }
    for earlier in still {
        earlier.ended = seen_to_end(&earlier.process);
    }
    accepted
}

/// A process the run's end ends: terminated, then waited for.
pub(super) trait Endable {
    /// Terminates it with `status`.
    fn terminate(&self, status: u32) -> io::Result<()>;
    /// Waits up to `timeout` for it to end; whether it has.
    fn wait(&self, timeout: Duration) -> io::Result<bool>;
}

impl Endable for StoppableProcess {
    fn terminate(&self, status: u32) -> io::Result<()> {
        // A process found ending already counts as terminated.
        StoppableProcess::terminate(self, status).map(|_| ())
    }

    fn wait(&self, timeout: Duration) -> io::Result<bool> {
        StoppableProcess::wait(self, timeout)
    }
}

/// The processes in the job of the gate `gate`, those in the jobs nested inside it included, looked for under `root`,
/// then under the default root ([`job_under_roots`]); `None` when no job has its name, as for a gate whose command has
/// not started.
fn gate_job(root: &StateRoot, gate: u32) -> io::Result<Option<Vec<u32>>> {
    job_under_roots(root, gate, |name| {
        OpenedJob::open_to_list(name).and_then(|opened| opened.map(|opened| opened.process_ids()).transpose())
    })
}

/// What `list` gives for the name of the job of the gate `gate` under `root`, or, when no job has that name and `root`
/// is not the default root, for its name under the default root, where a gate given no `--state-dir` or
/// `GATE_STATE_DIR` names its job. A failure under `root` is returned as it is, and the default root is not looked at.
pub(super) fn job_under_roots(root: &StateRoot, gate: u32, list: impl Fn(&str) -> io::Result<Option<Vec<u32>>>) -> io::Result<Option<Vec<u32>>> {
    let job = KernelObject::Job { gate_pid: gate };
    let own = list(&root.object_name(job))?;
    if own.is_some() || root.is_default() {
        return Ok(own);
    }
    // A root judged against itself is the default root, whose object names no root path enters.
    let default = StateRoot::new(root.normalized(), Some(root.normalized()));
    list(&default.object_name(job))
}

/// The processes among `members` that a run's end leaves running: each one the snapshot `tree` names as a gate, the
/// processes above it in the job up to the first that is not a member, which launched it and wait on it, the processes
/// under it, and those in its job, as `gate_job` lists them; and each one it names as a console host
/// ([`is_console_host`]), which ends by itself with its console's last client, and whose end would take the console
/// from a spared gate still on it. A gate whose job cannot be listed is spared with what the snapshot shows under it,
/// and the failure added to `problems`.
///
/// # Errors
///
/// A snapshot that listed no process, which says nothing of which members are gates.
pub(super) fn spared_gates(
    members: &[u32],
    tree: &ProcessTree,
    gate_job: impl Fn(u32) -> io::Result<Option<Vec<u32>>>,
    problems: &mut Vec<String>,
) -> Result<HashSet<u32>, String> {
    if tree.iter().next().is_none() {
        return Err(escaped::EMPTY_SNAPSHOT.to_owned());
    }
    let children = tree.children();
    let image = |pid: u32| tree.get(pid).map(|process| process.name.as_str());
    let mut spared: HashSet<u32> = members.iter().copied().filter(|&pid| image(pid).is_some_and(is_console_host)).collect();
    let gates = members.iter().filter(|&&pid| image(pid).is_some_and(escaped::is_gate));
    for &gate in gates {
        spared.insert(gate);
        let launchers = tree.ancestors(gate).take_while(|process| members.contains(&process.pid));
        spared.extend(launchers.map(|process| process.pid));
        spared.extend(children.descendants(gate).iter().map(|process| process.pid));
        match gate_job(gate) {
            Ok(inside) => spared.extend(inside.into_iter().flatten()),
            Err(error) => problems.push(failure(&format!("listing the job of gate {gate}"), &error)),
        }
    }
    Ok(spared)
}

/// Whether `image` is a console host's, `conhost.exe`, compared as a gate's image is ([`escaped::is_image`]).
fn is_console_host(image: &str) -> bool {
    escaped::is_image(image, CONSOLE_HOST_IMAGE)
}

/// The process `pid`, opened to be ended, when its own handle shows it in `job` and still running; `None` when no
/// process has that pid now, the one that has it is outside the job, or its own handle shows it ended, as the job's list
/// names a process for a while after it ended; the failure, when it cannot be opened or judged.
pub(super) fn opened_member(job: &Job, pid: u32) -> Result<Option<StoppableProcess>, String> {
    let process = match StoppableProcess::open(pid) {
        Ok(Some(process)) => process,
        Ok(None) => return Ok(None),
        Err(error) => return Err(failure(&format!("OpenProcess({pid})"), &error)),
    };
    match process.in_job(job) {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(error) => return Err(failure(&format!("IsProcessInJob({pid})"), &error)),
    }
    // The job's list still names a member for a while after its handle is signalled; one that has ended is not left.
    match process.wait(Duration::ZERO) {
        Ok(true) => Ok(None),
        Ok(false) => Ok(Some(process)),
        Err(error) => Err(failure(&format!("WaitForSingleObject({pid})"), &error)),
    }
}

/// Says each problem ending the processes that left the job.
fn say_problems(reached: &Reached, console: &mut Console) {
    for problem in &reached.problems {
        console.err(problem);
    }
}

/// Waits up to [`STOP_WAIT`] for the command `ends` names, whose job was terminated; its exit code, or `None`, said,
/// when it did not end or could not be waited for.
fn await_stopped(ends: &impl Ends, console: &mut Console) -> Option<u32> {
    match ends.wait(STOP_WAIT) {
        Ok(Some(code)) => Some(code),
        Ok(None) => {
            console.err("gate: the command was still running 5 s after its job was terminated");
            None
        }
        Err(error) => {
            console.err(&format!("gate: cannot wait for the command after terminating its job: {error}"));
            None
        }
    }
}
