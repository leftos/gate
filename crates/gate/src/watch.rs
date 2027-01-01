//! The watch of a running command: a sample of the system's and the job's CPU, the job's processes and the log's size
//! every sample period, the load-adjusted clock, the stall, the ceiling and the backstop they drive, the diagnostics a
//! kill gathers before it terminates the job, and the end of the wait: the command's exit, a kill as stalled, timed out
//! or past the backstop, or a Ctrl+C.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gate_args::{RunRequest, Slot};
use gate_state::{RunTrace, SlotKind};
use gate_watchdog::{
    Config, Cores, JOB_LINES, Kill, Machine, OUTSIDE_LINES, ProcessFacts, Report, SSH_STALL_LINE, Sample, SampleFacts, SampleHistory, SystemTimes,
    ThreadKey, Ticks, Watch, WslVm, failed_block, is_ssh_command, is_wsl_command, lines, wsl_unavailable_line,
};
use gate_win32::{Interrupt, Job, Priority, ProcessTimes, Running, Waited};
use jiff::Timestamp;
use proc_table::system_list::{self, Thread};
use proc_table::{ProcessInfo, ProcessTable, ProcessTree, Win32ProcessTable, filetime_to_timestamp};

use crate::boxside::forward::OutputBytes;
use crate::console::Console;
use crate::durations::{Usual, hang_hint};
use crate::escaped::{self, Departed, Look, Recorded};
use crate::late::Late;
use crate::nesting::Parent;
use crate::pause::PauseWatch;
use crate::resolve::ResolvedRoot;
use crate::run::CONTROL_C_EXIT;
use crate::slots::{Pool, Takes, ThisGate};
use crate::stall_capture::{self, Capture, PREK_IMAGE, STALL_CAPTURE_BUDGET_MS};
use crate::trace;

/// How long the watch waits for the command between two samples.
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);
/// How long a sample waits for its read of the pause markers: long enough for a healthy volume's answer to count in the
/// sample that asked, and short enough that a held one costs the kill check next to nothing.
const PAUSE_WAIT: Duration = Duration::from_secs(1);
/// The phase a local command's hang hint names.
const RUNNING_HERE: &str = "running here";
/// The failure every sample has under `--test-sampler-fail`.
const SAMPLER_FAIL: &str = "--test-sampler-fail makes every sample fail (test seam only)";
/// The delay a gathering of the kill's diagnostics may take before it is cut, as the PowerShell gate's budget is.
const DIAGNOSTICS_BUDGET_MS: u128 = 2000;
/// The failure every gathering of the kill's diagnostics has under `--test-diagnostics-fail`.
const DIAGNOSTICS_FAIL: &str = "--test-diagnostics-fail makes the diagnostics fail (test seam only)";
/// How long the gate waits for the interrupt to be raised on a command whose own status is `CONTROL_C_EXIT`: the
/// console handler runs on its own thread, so the command can end before the flag is up.
const INTERRUPT_GRACE: Duration = Duration::from_secs(1);

/// How the wait for a watched command ended.
pub(crate) enum Watched {
    /// The command exited with this code.
    Exited(u32),
    /// The command was killed as stalled, timed out or past the backstop: the line that says so, the line said right
    /// after it on stderr and in the log but kept out of the kill's journal text (the routing hint of a stalled ssh
    /// command), the processes its job held as the kill was found, the diagnostics block gathered for it, and for a
    /// stalled kill the stall capture gathered for it, or why it could not be.
    Killed {
        line: String,
        hint: Option<&'static str>,
        processes: u32,
        diagnostics: Vec<String>,
        capture: Option<Result<Capture, String>>,
    },
    /// The console was interrupted while the command ran.
    Interrupted,
}

/// What one run's watch reads and counts.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a once-said line or a seam this one watch reads, kept flat beside the facts they describe"
)]
pub(crate) struct Watcher<'a> {
    job: &'a Job,
    running: &'a Running,
    output: OutputBytes,
    /// The command's start as a `FILETIME`, read before it was created: a process of the job created before it is
    /// left out of the sample's processes.
    since: u64,
    started: Instant,
    period: Duration,
    interrupt: Option<Interrupt>,
    /// The command's words joined by spaces, as the kill line names it.
    spoken: String,
    /// The line a stalled kill says after its STALLED line: how to route an ssh command ([`is_ssh`]), `None` for any
    /// other command.
    stall_hint: Option<&'static str>,
    watch: Watch,
    /// The samples taken, as the diagnostics block lists them, oldest first.
    history: SampleHistory,
    /// The processes outside the job the last sample counted, by pid and start.
    counted_escaped: Vec<(u32, u64)>,
    /// The processes outside the job the samples have recorded, which the run's kill ends.
    recorded: &'a RefCell<Recorded>,
    sampler_works: bool,
    /// Why the job's memory of its ended members failed, once a sample has said so.
    memory_said: Option<String>,
    /// The flags the run's `--test-*` seams set ([`WatchSeams`]).
    seams: WatchSeams,
    /// The file each sampling pass appends its line to ([`Watcher::trace_pass`], `--test-sample-trace`); `None` unless the
    /// suite sets one.
    sample_trace: Option<PathBuf>,
    /// The image name the gate treats as prek (`--test-prek-image`), [`PREK_IMAGE`] unless the suite names another.
    prek_image: String,
    /// Whether the last sample found the job's prek waiting while another prek runs on this PC: kept over a sample
    /// whose process list could not be read, which says nothing either way.
    prek_waiting: bool,
    /// Whether the last sample whose process list was read found a job member that is a gate under this one: kept over
    /// a sample whose process list could not be read, which says nothing either way.
    nested_gate: bool,
    /// Whether a sample has said that the command's thread states could not be read, which a watch says once.
    runnable_said: bool,
    /// Whether a sample has said that a process's threads could not be decoded, which a watch says once.
    undecoded_said: bool,
    /// Whether a sample has said that this run's prek waits while another prek runs, which a watch says once.
    prek_held_said: bool,
    /// The milliseconds a gathering of the kill's diagnostics may take before it is cut
    /// (`--test-diagnostics-budget-ms`), the gate's own budget unless the suite sets one.
    diagnostics_budget_ms: u128,
    /// The samples `--test-interrupt-after-samples` counts: every one taken so far, or under
    /// `--test-interrupt-from-output` those from the first that saw the command's output on.
    samples: u64,
    /// After how many samples the gate raises the interrupt itself (`--test-interrupt-after-samples`).
    interrupt_after: Option<u64>,
    /// Whether the command is a wsl one, whose samples read the WSL VM's CPU.
    wsl: bool,
    /// Whether a sample has said that the WSL VM's CPU could not be read, which a watch says once.
    vm_said: bool,
    /// The job's processes created since the command started, as the last sample whose process list was read found them,
    /// each with its creation time in 100 ns ticks since 1601.
    members: BTreeMap<u32, u64>,
    /// The pause markers of the gates under this one: a gate under it waiting behind a critical request is the run's
    /// progress.
    pause: PauseWatch,
    /// The watch of the parent gate whose slot covers this one, and the slot it takes once that parent ends ([`Late`]);
    /// `None` for any other run.
    late: Option<Late<'a>>,
    /// When the last sample ended, or the watch began: the next sample comes a whole period after it, and while the late
    /// take waits for a slot, the watch wakes on its poll in between.
    sampled: Instant,
    /// The slot kind the command runs as ([`Watching::runs_as`]), and the gate's own kind, which it runs as once a late
    /// take gave it a slot of that kind.
    runs_as: Slot,
    kind: Slot,
    processors: usize,
    /// The hang hint of a run with a usual p90 ([`Watching::usual`]), which a run says once.
    hang: Option<HangHint>,
    /// The most processes the job held at one sample; `None` before the first.
    peak: Option<u32>,
    /// The priority class the command started in, read as the watch began; `None` when it could not be read.
    priority: Option<Priority>,
    /// The ceiling reading the command reads, rewritten after each sample ([`Watching::reading`]).
    reading: &'a CeilingReading,
}

/// The flags one run's watch takes from the request's `--test-*` seams, none of which an unflagged run sets.
#[derive(Clone, Copy, Debug)]
struct WatchSeams {
    /// Whether every sample fails (`--test-sampler-fail`).
    sampler_fail: bool,
    /// Whether gathering a kill's diagnostics fails (`--test-diagnostics-fail`).
    diagnostics_fail: bool,
    /// Whether the samples the interrupt counts still wait for the command's first output byte
    /// (`--test-interrupt-from-output`): cleared by the first sample that sees it.
    interrupt_awaits_output: bool,
}

/// The usual p90 a run's hang hint compares with, and whether the hint was said.
#[derive(Clone, Copy, Debug)]
struct HangHint {
    usual: Usual,
    said: bool,
}

/// The CPU time in 100 ns ticks of the processes outside the job under its members, by pid and start, as a sample
/// carries them.
type EscapedCpu = BTreeMap<(u32, u64), u64>;

/// The command's threads one read found waiting for a processor, with each process whose threads could not be decoded,
/// by pid, and why.
type Waiting = (BTreeSet<ThreadKey>, Vec<(u32, io::Error)>);

/// How the watch reads the WSL VM's cumulative CPU in 100 ns ticks, `None` when no VM runs, and whether it has said that a
/// read failed, which it says once a run.
struct VmReader<R> {
    read: R,
    said: bool,
}

impl<R: FnMut() -> io::Result<Option<u64>>> VmReader<R> {
    /// A reader that has said nothing yet.
    fn new(read: R) -> Self {
        VmReader { read, said: false }
    }

    /// The VM's CPU as the watch begins: a read that fails leaves no baseline and says nothing, since the first
    /// sample whose own read fails says it.
    fn baseline(&mut self) -> Option<u64> {
        (self.read)().ok().flatten()
    }

    /// One sample's read, and the line to say when it is the first of the run that failed; a failure never fails the
    /// sample, and the next sample reads again.
    fn sample(&mut self) -> (io::Result<Option<u64>>, Option<String>) {
        let read = (self.read)();
        let line = match &read {
            Err(error) if !self.said => {
                self.said = true;
                Some(wsl_unavailable_line(&error.to_string()))
            }
            _ => None,
        };
        (read, line)
    }
}

/// The file a local run's command reads its ceiling from ([`gate_wire::CEILING_FILE_VARIABLE`]): `<log>.ceiling.json`,
/// beside the run's absolute log path `log`.
pub(crate) fn ceiling_reading_path(log: &Path) -> PathBuf {
    let mut path = log.as_os_str().to_owned();
    path.push(".ceiling.json");
    PathBuf::from(path)
}

/// The ceiling reading file of one command's ceiling clock ([`gate_wire::ceiling_reading_text`]): written before the
/// command starts, rewritten at each sample, and removed when the clock ends. The rewrites are made by a writer thread
/// of the reading's own, started at the first one, which writes the latest one waiting: a write the volume holds costs
/// the command a reading that stays old until the volume lets go, and the reading's end a wait for that write, but
/// never the watch a sample; the end drops a rewrite still waiting. No write's failure changes the run: the first of a run is said, once, at the next rewrite
/// or the end, and the next sample tries again. [`CeilingReading::end`] removes the file and says a removal that failed;
/// a reading dropped without it, on a path that missed it, is removed without a word.
pub(crate) struct CeilingReading {
    /// The file; `None` once removed.
    path: Option<PathBuf>,
    /// The ceiling in whole seconds the kill compares the command's load-adjusted seconds against.
    ceiling: u64,
    /// Whether a failed write has been said.
    said: Cell<bool>,
    /// What the watch hands the writer thread, and the writer's failure back.
    desk: Arc<Desk>,
    /// The writer thread, unset before the first rewrite; `None` when it could not be started, each rewrite then made on
    /// the caller's thread.
    writer: OnceCell<Option<JoinHandle<()>>>,
}

/// One write of a text to the file at a path.
type WriteText = Box<dyn FnOnce(&Path, &str) -> io::Result<()> + Send>;

/// One rewrite of the ceiling reading: its text, how it is written, and whether its move over the file is retried.
struct Rewrite {
    text: String,
    write: WriteText,
    retried: bool,
}

/// What the watch and a reading's writer thread share. Its lock is never held over a write, a join or a line said.
#[derive(Default)]
struct Desk {
    state: Mutex<DeskState>,
    /// Told of each rewrite put and of the end.
    changed: Condvar,
}

/// What a [`Desk`] holds.
#[derive(Default)]
struct DeskState {
    /// The one rewrite waiting for the writer, the latest put.
    waiting: Option<Rewrite>,
    /// Whether the reading is ending: nothing waits from then on, and the writer ends.
    ending: bool,
    /// The writer's first failure not yet handed back.
    failed: Option<io::Error>,
}

impl Desk {
    /// The state, also after a panic elsewhere left the lock poisoned: every change to it is whole.
    fn state(&self) -> MutexGuard<'_, DeskState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leaves `rewrite` for the writer in place of one still waiting, and takes the failure the writer left, if any. A
    /// waiting rewrite that is retried stays so under the text of one tried once.
    fn put(&self, rewrite: Rewrite) -> Option<io::Error> {
        let mut state = self.state();
        match &mut state.waiting {
            Some(waiting) if waiting.retried && !rewrite.retried => waiting.text = rewrite.text,
            waiting => *waiting = Some(rewrite),
        }
        self.changed.notify_all();
        state.failed.take()
    }

    /// Drops the waiting rewrite and tells the writer to end: no write starts from here on.
    fn close(&self) {
        let mut state = self.state();
        state.waiting = None;
        state.ending = true;
        self.changed.notify_all();
    }

    /// The next rewrite, waited for; `None` once the reading is ending.
    fn next(&self) -> Option<Rewrite> {
        self.changed
            .wait_while(self.state(), |state| state.waiting.is_none() && !state.ending)
            .unwrap_or_else(PoisonError::into_inner)
            .waiting
            .take()
    }

    /// The writer thread: writes each rewrite put to `path`, one at a time, until the reading ends.
    fn write_all(&self, path: &Path) {
        while let Some(Rewrite { text, write, .. }) = self.next() {
            if let Err(error) = write(path, &text) {
                self.state().failed.get_or_insert(error);
            }
        }
    }
}

impl CeilingReading {
    /// The reading of a command under the ceiling `ceiling`, written at `path` with no seconds counted yet, before the
    /// command starts; a write that fails is said through `say`, and the command still starts.
    pub(crate) fn written(path: PathBuf, ceiling: u64, say: impl FnOnce(&str)) -> CeilingReading {
        let written = gate_state::write_text_replacing(&path, &gate_wire::ceiling_reading_text(ceiling, Some(0.0)));
        let reading = CeilingReading {
            path: Some(path),
            ceiling,
            said: Cell::new(false),
            desk: Arc::default(),
            writer: OnceCell::new(),
        };
        if let Err(error) = written {
            reading.failed(&error, say);
        }
        reading
    }

    /// Has the reading rewritten with the load-adjusted seconds `adjusted` of the sample just taken, `None` once the
    /// sampler has failed, without waiting for the write; tried once, so a reader holding the file costs this sample's
    /// write and no more.
    pub(crate) fn rewrite(&self, adjusted: Option<f64>, say: impl FnOnce(&str)) {
        self.rewritten_by(adjusted, gate_state::write_text_replacing_once, say);
    }

    /// Has the reading rewritten as [`CeilingReading::rewrite`] does, with the move over the file tried ten times: for a
    /// write the command may already be reading, which a reader holding the file must not cost.
    pub(crate) fn rewrite_retried(&self, adjusted: Option<f64>, say: impl FnOnce(&str)) {
        self.put(adjusted, (Box::new(gate_state::write_text_replacing), true), say);
    }

    /// Has the reading rewritten with the seconds `adjusted` through `write`, tried once.
    fn rewritten_by(&self, adjusted: Option<f64>, write: impl FnOnce(&Path, &str) -> io::Result<()> + Send + 'static, say: impl FnOnce(&str)) {
        self.put(adjusted, (Box::new(write), false), say);
    }

    /// Hands the writer thread the rewrite with the seconds `adjusted` through `write`, `retried` or not, and says the
    /// run's first failed write when the writer has left one. With no writer thread the rewrite is made here.
    fn put(&self, adjusted: Option<f64>, (write, retried): (WriteText, bool), say: impl FnOnce(&str)) {
        let Some(path) = &self.path else {
            return;
        };
        let text = gate_wire::ceiling_reading_text(self.ceiling, adjusted);
        let failed = if self.writer.get_or_init(|| self.writer_of(path)).is_some() {
            self.desk.put(Rewrite { text, write, retried })
        } else {
            write(path, &text).err()
        };
        if let Some(error) = failed {
            self.failed(&error, say);
        }
    }

    /// Starts the writer thread of the reading at `path`; `None` when it cannot be started.
    fn writer_of(&self, path: &Path) -> Option<JoinHandle<()>> {
        let desk = Arc::clone(&self.desk);
        let path = path.to_path_buf();
        thread::Builder::new()
            .name("ceiling-reading".to_owned())
            .spawn(move || desk.write_all(&path))
            .ok()
    }

    /// Drops the waiting rewrite, whose text nobody is left to read, and waits for the writer thread, when one was
    /// started, to finish its write in hand and end, so no write comes after; the failure it left, if any.
    fn finish_writes(&mut self) -> Option<io::Error> {
        let writer = self.writer.take().flatten()?;
        self.desk.close();
        // A writer that panicked has ended too, and its panic was reported as it happened.
        let _ = writer.join();
        self.desk.state().failed.take()
    }

    /// Says the run's first failed write through `say`; a later one says nothing.
    fn failed(&self, error: &io::Error, say: impl FnOnce(&str)) {
        if let Some(path) = &self.path
            && !self.said.replace(true)
        {
            say(&format!("gate: cannot write the ceiling reading {}: {error}", path.display()));
        }
    }

    /// Removes the reading as the command's ceiling clock ends, once the write in hand is over, saying through
    /// `say` a failed write not yet said and a removal that failed; a rewrite still waiting is not made.
    pub(crate) fn end(mut self, mut say: impl FnMut(&str)) {
        if let Some(error) = self.finish_writes() {
            self.failed(&error, &mut say);
        }
        if let Some(path) = self.path.take()
            && let Err(error) = crate::slots::delete(&path)
        {
            say(&format!("gate: cannot remove the ceiling reading {}: {error}", path.display()));
        }
    }
}

impl Drop for CeilingReading {
    fn drop(&mut self) {
        // There is no console left to say a failure on.
        let _ = self.finish_writes();
        if let Some(path) = self.path.take() {
            // A reading not ended through `end` is removed on the way out.
            let _ = crate::slots::delete(&path);
        }
    }
}

/// The facts a watch begins from, read as the command starts: when it began, by both clocks.
pub(crate) struct Start {
    pub since: u64,
    pub started: Instant,
}

impl Start {
    /// Now, read just before the command is created.
    pub(crate) fn now() -> Start {
        Start {
            since: gate_win32::file_time_now(),
            started: Instant::now(),
        }
    }
}

/// The command's run, as the watch is told it: what it watches and how.
pub(crate) struct Watching<'a> {
    pub job: &'a Job,
    pub running: &'a Running,
    /// The bytes the command's readers have read from its stdout and stderr: the only output the stall counts.
    pub output: OutputBytes,
    /// The run's ceiling in whole seconds, as its take resolved it.
    pub ceiling: u64,
    /// The usual p90 of the run's take, past 3x which the watch says its hang hint once; `None` without history.
    pub usual: Option<Usual>,
    pub interrupt: Option<Interrupt>,
    /// The slot kind the command runs as, whose machine the watch measures it on: critical under a critical parent's
    /// slot, else the gate's own.
    pub runs_as: Slot,
    /// The state root whose pause markers name the gates waiting under this one.
    pub root: &'a ResolvedRoot,
    /// This gate, whose name the pause markers of the gates under it carry.
    pub gate: &'a ThisGate,
    /// The parent whose marker this gate hands its command, when that parent's slot covers it: the gates under that
    /// command name their pause markers after the parent.
    pub hands_on: Option<&'a Parent>,
    /// Where the samples record the processes outside the job, which the run's kill reads.
    pub recorded: &'a RefCell<Recorded>,
    /// The watch of the parent gate whose slot covers a heavy or light run, which takes a slot of the run's kind once
    /// that parent ends; `None` for any other run.
    pub late: Option<Late<'a>>,
    /// The ceiling reading the command reads, which each sample rewrites.
    pub reading: &'a CeilingReading,
}

/// One sample pass's gathered facts: the sample itself, the bytes of the command's stdout and stderr, the two kept apart
/// for the diagnostics block, and whether the pass's WSL VM read failed, which that block reports.
struct Gathered {
    sample: Sample,
    out_bytes: u64,
    err_bytes: u64,
    vm_failed: bool,
}

/// One read of the system's process list, which every view a sample takes of the machine's processes comes from: they all
/// show the same instant.
struct Listing {
    /// The list, or why it could not be read or walked.
    list: Result<Vec<u64>, String>,
    /// The machine's processes; none when the list could not be read, so the job's own reads still judge the sample.
    tree: ProcessTree,
    /// Each process's creation time and CPU, by pid.
    times: HashMap<u32, ProcessTimes>,
}

impl Listing {
    /// The views of the list `read` gave.
    fn of(read: io::Result<Vec<u64>>) -> Listing {
        let walked = read.and_then(|list| {
            let processes = system_list::processes(&list)?;
            let times = listed_times(&list)?;
            Ok((list, processes, times))
        });
        let (list, processes, times) = match walked {
            Ok((list, processes, times)) => (Ok(list), processes, times),
            Err(error) => (Err(error.to_string()), Vec::new(), HashMap::new()),
        };
        Listing {
            list,
            tree: ProcessTree::new(processes),
            times,
        }
    }

    /// Whether the machine's processes could be read.
    fn listed(&self) -> bool {
        self.list.is_ok()
    }

    /// The list itself.
    ///
    /// # Errors
    ///
    /// Why it could not be read or walked.
    fn list(&self) -> io::Result<&[u64]> {
        self.list.as_deref().map_err(|error| io::Error::other(error.clone()))
    }

    /// The threads of the command's processes, `wanted` by pid and start (the job's members and the processes outside it
    /// the watch recorded), that wait for a processor; with each process whose threads could not be decoded, skipped, and
    /// why. A process whose pid a newer process took is not read; nor is any process outside `wanted`.
    ///
    /// # Errors
    ///
    /// The list's error when it could not be read or walked.
    fn waiting_threads(&self, wanted: &HashSet<(u32, Timestamp)>) -> io::Result<Waiting> {
        let entries = system_list::walk(system_list::as_bytes(self.list()?), |entry| {
            u32::try_from(entry.pid)
                .ok()
                .zip(filetime_to_timestamp(entry.create))
                .is_some_and(|key| wanted.contains(&key))
        })?;
        Ok(waiting_of(entries.iter().filter_map(|entry| {
            let pid = u32::try_from(entry.pid).ok()?;
            let created = u64::try_from(entry.create).ok()?;
            Some((pid, created, entry.threads()))
        })))
    }
}

/// The creation time and the CPU time of each process of the process list `list`, by pid; one whose times the list gives
/// as negative is left out.
///
/// # Errors
///
/// The error of a list that cannot be walked.
fn listed_times(list: &[u64]) -> io::Result<HashMap<u32, ProcessTimes>> {
    let entries = system_list::walk(system_list::as_bytes(list), |_| true)?;
    Ok(entries
        .iter()
        .filter_map(|entry| {
            let created = u64::try_from(entry.create).ok()?;
            let cpu = u64::try_from(entry.kernel).ok()?.checked_add(u64::try_from(entry.user).ok()?)?;
            Some((u32::try_from(entry.pid).ok()?, ProcessTimes { created, cpu }))
        })
        .collect())
}

/// The processes one sample reads: the job's, on both sides of the read of the machine's, and the machine's.
struct ProcessReads {
    /// When the look began, before any of the reads.
    looked: Timestamp,
    /// The job's processes read before the machine's, and after them.
    before: Vec<u32>,
    after: Vec<u32>,
    /// The ended members the job remembers.
    departed: Vec<Departed>,
    /// The members created since the command started, each with its creation time in 100 ns ticks since 1601; when the
    /// machine's processes could not be read, the members the job still holds and any new one read by its own times.
    started: BTreeMap<u32, u64>,
    /// The machine's processes.
    listing: Listing,
}

impl ProcessReads {
    /// Every process either read of the job listed.
    fn members(&self) -> HashSet<u32> {
        self.before.iter().chain(&self.after).copied().collect()
    }

    /// The processes whose threads a sample reads, by pid and start as the list gives them, so a pid a newer process
    /// took lends nothing: the job's members, and those `recorded` outside it.
    fn wanted(&self, recorded: &Recorded) -> HashSet<(u32, Timestamp)> {
        let members = self.members();
        members
            .iter()
            .filter_map(|&pid| self.listing.tree.get(pid))
            .chain(recorded.processes(&self.listing.tree))
            .filter_map(|info| info.created.map(|created| (info.pid, created)))
            .collect()
    }
}

impl<'a> Watcher<'a> {
    /// Begins the watch of `run`, which `request` started at `start` on a machine of `processors` logical processors,
    /// from the system's and the job's CPU times read now, and the WSL VM's for a wsl command.
    ///
    /// # Errors
    ///
    /// The system's error when those times cannot be read.
    pub(crate) fn begin(request: &RunRequest, run: Watching<'a>, start: &Start, processors: usize) -> io::Result<Watcher<'a>> {
        let Watching {
            job,
            running,
            output,
            ceiling,
            usual,
            interrupt,
            runs_as,
            root,
            gate,
            hands_on,
            recorded,
            late,
            reading,
        } = run;
        let system = system_times()?;
        let job_cpu = Ticks(job.accounting()?.cpu());
        let config = config(request, ceiling);
        let wsl = config.wsl;
        let vm_cpu = if wsl { VmReader::new(gate_win32::wsl_vm_cpu).baseline() } else { None };
        let spoken: Vec<String> = request.command.iter().map(|word| word.to_string_lossy().into_owned()).collect();
        Ok(Watcher {
            job,
            running,
            output,
            since: start.since,
            started: start.started,
            period: request.test_seams.sample_ms.map_or(SAMPLE_PERIOD, Duration::from_millis),
            interrupt,
            spoken: spoken.join(" "),
            stall_hint: is_ssh(request).then_some(SSH_STALL_LINE),
            watch: Watch::new(config, machine(runs_as, processors), system, job_cpu, vm_cpu),
            history: SampleHistory::default(),
            counted_escaped: Vec::new(),
            recorded,
            sampler_works: true,
            memory_said: None,
            seams: WatchSeams {
                sampler_fail: request.test_seams.sampler_fail,
                diagnostics_fail: request.test_seams.diagnostics_fail,
                interrupt_awaits_output: request.test_seams.interrupt_from_output,
            },
            sample_trace: request.test_seams.sample_trace.clone(),
            prek_image: request.test_seams.prek_image.clone().unwrap_or_else(|| PREK_IMAGE.to_owned()),
            prek_waiting: false,
            nested_gate: false,
            runnable_said: false,
            undecoded_said: false,
            prek_held_said: false,
            diagnostics_budget_ms: request.test_seams.diagnostics_budget_ms.map_or(DIAGNOSTICS_BUDGET_MS, u128::from),
            samples: 0,
            interrupt_after: request.test_seams.interrupt_after_samples,
            wsl,
            vm_said: false,
            members: BTreeMap::new(),
            pause: PauseWatch::new(root, gate, hands_on, PAUSE_WAIT),
            late,
            sampled: Instant::now(),
            runs_as,
            kind: request.slot,
            processors,
            hang: usual.map(|usual| HangHint { usual, said: false }),
            peak: None,
            // A class the handle cannot read, or one Windows never answers with, is not said.
            priority: running.priority().ok().flatten(),
            reading,
        })
    }

    /// Where the run's time went, read now: the most processes the job held at one sample, the most memory it had
    /// committed at once (left out when it cannot be read), the class the command started in, the machine's mean free
    /// share once an unpaused sample counted one, and the processes the job remembers that are worth naming
    /// ([`trace::children`]). The job's CPU and the processes it ever held are left out: the run's end reads them, after
    /// what the command left running has ended.
    pub(crate) fn trace(&self) -> RunTrace {
        RunTrace {
            cpu_seconds: None,
            cpu_user_seconds: None,
            cpu_system_seconds: None,
            processes: None,
            peak_processes: self.peak,
            peak_commit_bytes: self.job.peak_commit().ok(),
            priority: self.priority.map(priority_name),
            load_free_share: self.watch.free_share(),
            children: trace::children(self.job.traced(), self.since, gate_win32::file_time_now()),
            phases: Vec::new(),
        }
    }

    /// Waits for the command to exit, sampling it every period, until it exits, is killed or the console is
    /// interrupted. A sample that fails is said once, and the watch goes on by wall time alone. Each wake also looks at
    /// the covering parent gate, or takes a pass of the wait for a slot once it has ended ([`Late::step`]); while that
    /// wait goes on, the watch wakes on its poll, and a wait still going when the watch ends ends with it. A read of the
    /// pause markers that failed since the last sample is said as the watch ends, however it ends.
    ///
    /// # Errors
    ///
    /// The system's error when the wait fails, or when the job's processes cannot be counted for a kill.
    pub(crate) fn until_end(&mut self, console: &mut Console) -> io::Result<Watched> {
        let watched = self.watch_to_end(console);
        self.pause.last_line(|line| console.err(line));
        if let Some(late) = &mut self.late {
            late.end(console);
        }
        watched
    }

    /// The loop of [`Watcher::until_end`].
    fn watch_to_end(&mut self, console: &mut Console) -> io::Result<Watched> {
        loop {
            let polling = self.late.as_ref().and_then(Late::polling);
            match self.wait(slice(self.period, self.sampled.elapsed(), polling))? {
                Waited::Exited(code) => return Ok(self.ended_exited(code, console)),
                Waited::Interrupted => {
                    self.end(console);
                    return Ok(Watched::Interrupted);
                }
                Waited::Running => {}
            }
            if self.late.as_mut().is_some_and(|late| late.step(console)) {
                self.after_late_take(console);
            }
            if !sample_due(self.period, self.sampled.elapsed(), polling.is_some()) {
                continue;
            }
            self.take_sample(console);
            self.sampled = Instant::now();
            if !self.seams.interrupt_awaits_output {
                self.samples += 1;
            }
            if let Some(interrupt) = self.interrupt.filter(|_| self.interrupt_after == Some(self.samples)) {
                interrupt.raise();
            }
            self.hint_if_hung(console);
            if let Some(watched) = self.kill(console)? {
                return Ok(watched);
            }
        }
    }

    /// The answer for a command that exited with `code`: [`Watched::Interrupted`] when the console was interrupted as
    /// it ended ([`ended_as_interrupted`]), else [`Watched::Exited`], with the watch brought to its end.
    fn ended_exited(&mut self, code: u32, console: &mut Console) -> Watched {
        let interrupted = ended_as_interrupted(
            code,
            || self.interrupt.is_some_and(Interrupt::is_raised),
            || self.raised_within_grace(console),
        );
        self.end(console);
        if interrupted { Watched::Interrupted } else { Watched::Exited(code) }
    }

    /// Whether the interrupt is raised, waiting for it up to [`INTERRUPT_GRACE`] since a command that died of a Ctrl+C
    /// can end before the console handler's thread raises the flag; `false` with no interrupt installed, and a wait
    /// that fails is said on the console and counts as not raised.
    fn raised_within_grace(&self, console: &mut Console) -> bool {
        let Some(interrupt) = self.interrupt else {
            return false;
        };
        match interrupt.wait(INTERRUPT_GRACE) {
            Ok(raised) => raised,
            Err(error) => {
                console.err(&format!("gate: cannot wait for the interrupt: {error}"));
                false
            }
        }
    }

    /// Runs the command as the gate's own kind once a late take gave it a slot of that kind, or a heavy or light gate
    /// stands in for its ended parent, when a critical parent's slot had it run as critical ([`own_kind_after_take`]):
    /// the watch measures it on the machine of its own kind from the next sample on, and its processes still at High
    /// are lowered to below normal, as a command of its kind starts. A process that cannot be lowered is said.
    fn after_late_take(&mut self, console: &mut Console) {
        let Some(kind) = own_kind_after_take(self.runs_as, self.kind) else {
            return;
        };
        self.runs_as = kind;
        self.watch.run_on(machine(kind, self.processors));
        let pids = match self.job.process_ids() {
            Ok(pids) => pids,
            Err(error) => {
                console.err(&format!("gate: cannot list the command's processes to lower them from High: {error}"));
                return;
            }
        };
        for (pid, error) in lowered(&pids, gate_win32::priority_of, gate_win32::set_priority) {
            console.err(&format!("gate: could not lower the command's process {pid} from High: {error}"));
        }
    }

    /// The load-adjusted seconds the watch counted, unrounded; `None` once the sampler has failed, as they are unknown.
    pub(crate) fn adjusted_seconds(&self) -> Option<f64> {
        self.sampler_works.then(|| self.watch.adjusted_seconds())
    }

    /// Says the hang hint once, on the first sample at which the run has been running 3x its usual p90: the wall time
    /// since the command started less the time paused, as the backstop counts it, which is also how long its phase,
    /// [`RUNNING_HERE`], has run. It kills nothing.
    fn hint_if_hung(&mut self, console: &mut Console) {
        let running = self.started.elapsed().saturating_sub(self.watch.paused_time());
        let Some(hang) = self.hang.as_mut().filter(|hang| !hang.said) else {
            return;
        };
        let running = running.as_secs_f64();
        if let Some(hint) = hang_hint(running, hang.usual, RUNNING_HERE, running) {
            hang.said = true;
            console.err(&hint);
        }
    }

    /// The wall time the watch counted as paused, while a gate under this one waited behind a critical request.
    pub(crate) fn paused_time(&self) -> Duration {
        self.watch.paused_time()
    }

    /// The command's average, peak and free cores ([`Watch::cores`]); `None` before an unpaused sample, once the
    /// sampler has failed, and when its CPU could not be read at its end.
    pub(crate) fn cores(&self) -> Option<Cores> {
        self.watch.cores()
    }

    /// Brings the watch to the command's end: the job's accounting and the CPU of the processes outside the job the last
    /// sample counted are read once more, so the CPU since the last sample counts toward the cores, and the stretch
    /// since that sample is counted at the share it found. A job accounting read that fails leaves the cores unknown and
    /// is noted in the log only, since the run's verdict does not depend on it.
    fn end(&mut self, console: &mut Console) {
        if self.sampler_works {
            match self.final_read() {
                Ok((job_cpu, escaped)) => {
                    self.watch.final_cpu(job_cpu, &escaped);
                }
                Err(error) => {
                    self.watch.cores_unread();
                    console.note(&format!("gate: cannot read the command's CPU at its end: {error}; its cores are unknown"));
                }
            }
        }
        self.watch.exited(self.started.elapsed());
    }

    /// The job's total CPU now, and that of the processes outside the job the last sample counted that still run
    /// ([`escaped_cpu`]); only the job's accounting failing fails the read.
    fn final_read(&self) -> io::Result<(Ticks, EscapedCpu)> {
        let job_cpu = Ticks(self.job.accounting()?.cpu());
        let escaped = escaped_cpu(&self.counted_escaped, gate_win32::process_times);
        Ok((job_cpu, escaped))
    }

    /// Waits at most `timeout` for the command's exit, or for the interrupt when it was installed.
    fn wait(&self, timeout: Duration) -> io::Result<Waited> {
        match self.interrupt {
            Some(interrupt) => self.running.wait_or_interrupt(timeout, interrupt),
            None => Ok(self.running.wait(timeout)?.map_or(Waited::Running, Waited::Exited)),
        }
    }

    /// Takes one sample, or moves the clock by wall time once the sampler has failed. The sample is stamped twice:
    /// `began` before any of its reads, so the stall does not count the time its own reads took as the command's quiet
    /// time, and `at` with the system times and the job's accounting, so the interval covers the stretch those two
    /// measure. The ceiling reading is then rewritten with the seconds the clock reached.
    fn take_sample(&mut self, console: &mut Console) {
        self.sample_once(console);
        // Both figures of the reading come from the sample just taken.
        self.reading.rewrite(self.adjusted_seconds(), |line| console.err(line));
    }

    /// The pass of [`Watcher::take_sample`] that moves the clock.
    fn sample_once(&mut self, console: &mut Console) {
        let began = self.started.elapsed();
        // A gate under this one waiting behind a critical request is progress, and the wall-only path counts it too.
        let paused = self.paused(console);
        if !self.sampler_works {
            self.wall_only(console, paused);
            return;
        }
        match self.sample(console, began, paused) {
            Ok(Gathered {
                sample,
                out_bytes,
                err_bytes,
                vm_failed,
            }) => {
                // Only a sample that came back whole becomes the one the command's end reads again; one that failed
                // part way leaves the last good sample's processes in place.
                self.counted_escaped = sample.escaped.keys().copied().collect();
                if sample.output_size > 0 {
                    self.seams.interrupt_awaits_output = false;
                }
                self.watch.sample(&sample);
                self.trace_pass(console, sample.at);
                self.record(&sample, out_bytes, err_bytes, vm_failed);
            }
            Err(error) => {
                self.sampler_works = false;
                console.err(&self.watch.sampler_failed(&error.to_string()));
                // The pause read this pass answers for the stretch the failed sample would have measured.
                self.wall_only(console, paused);
            }
        }
    }

    /// Moves the clock by wall time alone, `paused` or not: a failed pass reads nothing, so the stretch it answers for is
    /// stamped once, at its own end.
    fn wall_only(&mut self, console: &mut Console, paused: bool) {
        let at = self.started.elapsed();
        self.watch.wall_only(at, paused);
        self.trace_pass(console, at);
    }

    /// Appends the line of the pass the watch has just taken at `at` to the sample-trace test seam's file, when it is set:
    /// `<at_ms> starved=<0|1> quiet_cpu_us=<n> quiet_ms=<n> paused_ms=<n>`, whether the sample counted as starved
    /// ([`Watch::last_sample_starved`]), the command's CPU since the last progress in microseconds, the quiet time the
    /// stall would judge, the starved and held intervals left out ([`Watch::quiet_time`]), in milliseconds, and the wall
    /// time the watch has booked as paused so far ([`Watch::paused_time`]), this pass's stretch included, in
    /// milliseconds. A pass by wall time alone measured none of the first three and has `-` for each. A file that cannot
    /// be written is said.
    fn trace_pass(&self, console: &mut Console, at: Duration) {
        let Some(path) = self.sample_trace.as_deref() else {
            return;
        };
        let measured = if self.sampler_works {
            let starved = u8::from(self.watch.last_sample_starved());
            let quiet_cpu = self.watch.quiet_cpu().as_micros();
            format!(
                "starved={starved} quiet_cpu_us={quiet_cpu} quiet_ms={}",
                self.watch.quiet_time(at).as_millis()
            )
        } else {
            "starved=- quiet_cpu_us=- quiet_ms=-".to_owned()
        };
        let line = format!("{} {measured} paused_ms={}\n", at.as_millis(), self.watch.paused_time().as_millis());
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        if let Err(error) = appended {
            console.err(&format!("gate: cannot write {}: {error}", path.display()));
        }
    }

    /// Keeps one sample for the diagnostics block a kill writes: the sample's own figures, the WSL VM's CPU the watch
    /// found for a wsl command (`vm_failed` when this sample could not read it).
    fn record(&mut self, sample: &Sample, out_bytes: u64, err_bytes: u64, vm_failed: bool) {
        let wsl_vm = match (self.watch.last_vm_percent(), vm_failed) {
            (None, _) => WslVm::NotWatched,
            (Some(_), true) => WslVm::Unavailable,
            (Some(percent), false) => WslVm::Percent(percent),
        };
        // The sample just taken leaves the share it found, so this is `Some`; 100 is the watch's answer while nothing has
        // been counted.
        let figures = (self.watch.adjusted_seconds(), self.watch.last_free_percent().unwrap_or(100));
        self.history.push(sample_facts(sample, figures, (out_bytes, err_bytes), wsl_vm));
    }

    /// The kill due now, as stalled, timed out or past the backstop, or `None`; a command that exited as the kill was
    /// found keeps its own status, checked again once the diagnostics, and for a stalled kill the stall capture, are
    /// gathered. While the stall is held off for this run's prek waiting on another prek no kill is due, and the line
    /// saying so is said once ([`Watcher::say_prek_held`]).
    fn kill(&mut self, console: &mut Console) -> io::Result<Option<Watched>> {
        let now = self.started.elapsed();
        let Some(kill) = self.watch.kill_check(now) else {
            self.say_prek_held(console, now);
            return Ok(None);
        };
        if let Some(exited) = self.exit_if_ended(console)? {
            return Ok(Some(exited));
        }
        let diagnostics = self.diagnostics();
        let capture = match &kill {
            Kill::Stalled { quiet, .. } => Some(match std::env::current_dir() {
                Ok(folder) => stall_capture::capture(
                    &|| self.job.process_ids(),
                    *quiet,
                    STALL_CAPTURE_BUDGET_MS,
                    stall_capture::PrekLook {
                        folder: &folder,
                        image: &self.prek_image,
                    },
                ),
                Err(error) => Err(format!("cannot read the working directory: {error}")),
            }),
            _ => None,
        };
        if let Some(exited) = self.exit_if_ended(console)? {
            return Ok(Some(exited));
        }
        let processes = self.job.accounting()?.active_processes;
        let stalled = matches!(kill, Kill::Stalled { .. });
        Ok(Some(Watched::Killed {
            line: kill.line(&self.spoken),
            hint: self.stall_hint.filter(|_| stalled),
            processes,
            diagnostics,
            capture,
        }))
    }

    /// Says the line that this run's prek waits while another prek runs on this PC, the first time the stall is held off
    /// after it was not, and clears the flag whenever a check finds it not held, so a later hold is said again.
    fn say_prek_held(&mut self, console: &mut Console, now: Duration) {
        if !self.watch.stall_held(now) {
            self.prek_held_said = false;
            return;
        }
        if self.prek_held_said {
            return;
        }
        self.prek_held_said = true;
        let quiet = self.watch.unheld_quiet(now);
        console.err(&format!(
            "gate: no progress for {} s, but this run's prek is waiting while another prek runs on this PC \
             (most likely on prek's shared store lock); not judged stalled while one runs",
            quiet.as_secs()
        ));
    }

    /// The command's own status once it has exited, or `None` while it still runs; the watch is brought to its end, and
    /// a failing status with the interrupt raised ends as interrupted ([`Watcher::ended_exited`]).
    fn exit_if_ended(&mut self, console: &mut Console) -> io::Result<Option<Watched>> {
        match self.running.wait(Duration::ZERO)? {
            Some(code) => Ok(Some(self.ended_exited(code, console))),
            None => Ok(None),
        }
    }

    /// The diagnostics block for the kill found now: the facts gathered within the budget, or the heading and the
    /// failed line when the gathering failed.
    fn diagnostics(&self) -> Vec<String> {
        self.gather().map_or_else(|message| failed_block(&message), |report| lines(&report))
    }

    /// Everything the block shows, gathered now, or the message the block ends with when it failed.
    fn gather(&self) -> Result<Report, String> {
        if self.seams.diagnostics_fail {
            return Err(DIAGNOSTICS_FAIL.to_owned());
        }
        let started = Instant::now();
        let before = self.job.process_ids().map_err(|error| error.to_string())?;
        let tree = ProcessTree::new(Win32ProcessTable.snapshot());
        // The snapshot can take a while: a process that joined the job meanwhile is a member of it like any other.
        let after = self.job.process_ids().map_err(|error| error.to_string())?;
        let ids: Vec<u32> = before.into_iter().chain(after).collect();
        // A member whose children the memory may lack is said by the samples and the kill's look, not by the block.
        let (departed, _) = escaped::departed(self.job);
        let (job, job_unread) = job_facts(&tree, &ids, started, self.diagnostics_budget_ms);
        let (outside, outside_unread) = self.outside_facts(&tree, &ids, &departed, started);
        let cut = out_of_time(started, self.diagnostics_budget_ms);
        Ok(Report {
            job,
            job_unread,
            outside,
            outside_unread,
            samples: self.history.to_vec(),
            cut_at_ms: if cut { Some(cut_at(started)) } else { None },
        })
    }

    /// The live descendants of the job's members and of the command that are not members themselves, breadth first,
    /// then the children of each `departed` member, none of them, as [`escaped::departed_children`] finds them, with
    /// their descendants, then each process outside the job the samples recorded that `tree` still lists as itself,
    /// with its descendants, as the kill ends them though the process that started it has ended; read up to the
    /// block's cap, with the number the cap or the budget left unread.
    fn outside_facts(&self, tree: &ProcessTree, ids: &[u32], departed: &[Departed], started: Instant) -> (Vec<ProcessFacts>, usize) {
        let children = tree.children();
        let mut seen: HashSet<u32> = ids.iter().copied().collect();
        let mut found: Vec<&ProcessInfo> = Vec::new();
        let roots = ids.iter().copied().chain(std::iter::once(self.running.pid()));
        for root in roots {
            found.extend(
                children
                    .descendants(root)
                    .into_iter()
                    .filter(|info| seen.insert(info.pid) && self.after_start(info)),
            );
        }
        for child in escaped::departed_children(tree, departed) {
            let under = std::iter::once(child).chain(children.descendants(child.pid));
            found.extend(under.filter(|info| seen.insert(info.pid) && self.after_start(info)));
        }
        for recorded in self.recorded.borrow().processes(tree) {
            let under = std::iter::once(recorded).chain(children.descendants(recorded.pid));
            found.extend(under.filter(|info| seen.insert(info.pid) && self.after_start(info)));
        }
        let mut facts = Vec::new();
        for (index, info) in found.iter().enumerate() {
            if index >= OUTSIDE_LINES || out_of_time(started, self.diagnostics_budget_ms) {
                return (facts, found.len() - index);
            }
            facts.push(process_facts(info.pid, info));
        }
        (facts, 0)
    }

    /// Whether `info` started at or after the command did.
    fn after_start(&self, info: &ProcessInfo) -> bool {
        start_instant(self.since).is_some_and(|since| info.created.is_some_and(|created| created >= since))
    }

    /// Whether a gate under this one waits behind a critical request now ([`PauseWatch::sample`]), read off this thread so
    /// that a pause folder the volume holds stops neither the samples nor the kill; a read that fails counts as not
    /// paused, and the first of the watch is said, as the WSL VM's unreadable line is.
    fn paused(&mut self, console: &mut Console) -> bool {
        let job = self.job;
        self.pause.sample(Instant::now(), || job.process_ids(), |line| console.err(line))
    }

    /// The facts of one sample that began at `began`: the bytes the command wrote to its stdout and its stderr, the
    /// two kept apart for the diagnostics block and no gate line among them, the job's processes created since the
    /// command started, the processes outside the job under its members and their CPU, the WSL VM's CPU for a wsl
    /// command (its unreadable line said once, when it first fails), the threads of the job's members and of the
    /// recorded processes outside it, each by pid and start, that wait for a processor (an unreadable list and an
    /// undecodable process each said once; a failed read leaves them unread, and an undecodable process is skipped),
    /// and last the system's times and the job's accounting, stamped with the watch's end time: the interval the watch
    /// counts them over is exactly the stretch the end stamp closes. Under `--test-sampler-fail` every sample fails.
    fn sample(&mut self, console: &mut Console, began: Duration, paused: bool) -> io::Result<Gathered> {
        if self.seams.sampler_fail {
            return Err(io::Error::other(SAMPLER_FAIL));
        }
        let (out_bytes, err_bytes) = self.output.read();
        let reads = self.read_processes(console)?;
        let nested_gate = self.nested_gate_holds(&reads);
        let prek_waiting = self.prek_waits(&reads);
        let escaped = self.record_escaped(&reads);
        let vm = self.vm_cpu(&reads.listing, console);
        let waiting = self.waiting(&reads, console);
        let system = system_times()?;
        let accounting = self.job.accounting()?;
        let job_cpu = Ticks(accounting.cpu());
        let at = self.started.elapsed();
        let active = accounting.active_processes;
        self.peak = Some(self.peak.map_or(active, |peak| peak.max(active)));
        let sample = Sample {
            began,
            at,
            system,
            job_cpu,
            output_size: out_bytes + err_bytes,
            pids: reads.started.into_keys().collect(),
            paused,
            nested_gate,
            prek_waiting,
            escaped,
            vm_cpu: vm.as_ref().ok().copied().flatten(),
            waiting,
        };
        Ok(Gathered {
            sample,
            out_bytes,
            err_bytes,
            vm_failed: vm.is_err(),
        })
    }

    /// Reads the job's members and the machine's processes for one sample. The list takes a while to read, so the job is
    /// read on both sides of it: a process that joined the job meanwhile is a member, not one that left it. A failure of the
    /// job's memory of its ended members is said once for each reason.
    ///
    /// # Errors
    ///
    /// The error of a clock outside a timestamp's range, or of a read of the job's processes.
    fn read_processes(&mut self, console: &mut Console) -> io::Result<ProcessReads> {
        let looked = escaped::now().ok_or_else(|| io::Error::other(escaped::NO_CLOCK))?;
        let job = self.job;
        let since = self.since;
        let (before, listing, after) = read_views(&mut self.members, since, || job.process_ids(), system_list::process_list, own_times)?;
        let (departed, trouble) = escaped::departed(self.job);
        if let Some(line) = escaped::memory_line(&mut self.memory_said, trouble.as_deref()) {
            console.err(&line);
        }
        Ok(ProcessReads {
            looked,
            before,
            after,
            departed,
            started: self.members.clone(),
            listing,
        })
    }

    /// Whether the job's members hold a nested gate now ([`holds_nested_gate`]). A sample whose process list could not
    /// be read keeps the last one's answer, since an unread list says nothing about it.
    fn nested_gate_holds(&mut self, reads: &ProcessReads) -> bool {
        self.nested_gate = kept_over_unlisted(reads.listing.listed(), self.nested_gate, || {
            holds_nested_gate(&reads.listing.tree, &reads.started, std::process::id())
        });
        self.nested_gate
    }

    /// Whether the job's prek waits while another prek runs on this PC ([`holds_waiting_prek`]). A sample whose process
    /// list could not be read keeps the last one's answer, since an unread list says nothing about another prek.
    fn prek_waits(&mut self, reads: &ProcessReads) -> bool {
        let waiting = kept_over_unlisted(reads.listing.listed(), self.prek_waiting, || {
            let tree = &reads.listing.tree;
            let ancestors: HashSet<u32> = tree.ancestors(std::process::id()).map(|info| info.pid).collect();
            holds_waiting_prek(tree, &reads.started, &reads.members(), &self.prek_image, &ancestors)
        });
        self.prek_waiting = waiting;
        self.prek_waiting
    }

    /// Records the processes outside the job the sample's `reads` show, and gives their CPU.
    fn record_escaped(&self, reads: &ProcessReads) -> EscapedCpu {
        let look = Look {
            before: reads.before.clone(),
            after: reads.after.clone(),
            since: reads.looked,
            tree: &reads.listing.tree,
            departed: reads.departed.clone(),
        };
        let escaped = outside_the_job(&mut self.recorded.borrow_mut(), look, &reads.listing, own_times);
        // What the members that had ended before the look began started is recorded now, and they start nothing more;
        // a list that could not be read records nothing under them, so they are kept.
        if reads.listing.listed() {
            escaped::forget(self.job, &reads.departed, reads.looked, &reads.listing.tree);
        }
        escaped
    }

    /// The WSL VM's CPU for a wsl command, from the sample's `listing`, its unreadable line said once; `None` for any other
    /// command, whose samples read no VM.
    fn vm_cpu(&mut self, listing: &Listing, console: &mut Console) -> io::Result<Option<u64>> {
        if !self.wsl {
            return Ok(None);
        }
        let mut reader = VmReader {
            read: || listing.list().and_then(gate_win32::wsl_vm_cpu_in),
            said: self.vm_said,
        };
        let (read, line) = reader.sample();
        self.vm_said = reader.said;
        if let Some(line) = line {
            console.err(&line);
        }
        read
    }

    /// The threads of the job's members and of every recorded process outside it, whether or not its CPU could be read,
    /// that wait for a processor; `None` when they could not be read. That, and a process whose threads could not be
    /// decoded, is each said once.
    fn waiting(&mut self, reads: &ProcessReads, console: &mut Console) -> Option<BTreeSet<ThreadKey>> {
        let wanted = reads.wanted(&self.recorded.borrow());
        match reads.listing.waiting_threads(&wanted) {
            Ok((waiting, skipped)) => {
                if let Some((pid, error)) = skipped.first()
                    && !self.undecoded_said
                {
                    self.undecoded_said = true;
                    console.err(&threads_undecoded_line(*pid, &error.to_string()));
                }
                Some(waiting)
            }
            Err(error) => {
                if !self.runnable_said {
                    self.runnable_said = true;
                    console.err(&runnable_unavailable_line(&error.to_string()));
                }
                None
            }
        }
    }
}

/// The threads of `processes`, each by pid, start and its threads as decoded, that wait for a processor
/// ([`system_list::is_runnable`]); with each process whose threads could not be decoded, skipped, and why: the others
/// are still read.
fn waiting_of(processes: impl IntoIterator<Item = (u32, u64, io::Result<Vec<Thread>>)>) -> Waiting {
    let mut waiting = BTreeSet::new();
    let mut skipped = Vec::new();
    for (pid, created, threads) in processes {
        match threads {
            Ok(threads) => waiting.extend(
                threads
                    .iter()
                    .filter(|thread| system_list::is_runnable(thread.state))
                    .map(|thread| ThreadKey {
                        pid,
                        created,
                        tid: thread.tid,
                    }),
            ),
            Err(error) => skipped.push((pid, error)),
        }
    }
    (waiting, skipped)
}

/// The line the gate says once a sample cannot read the command's thread states: every later sample tries again, and
/// until one succeeds a command waiting for a processor counts as quiet.
fn runnable_unavailable_line(message: &str) -> String {
    format!(
        "gate: thread states unavailable ({message}); retrying each sample, and until a read succeeds a command waiting \
         for a processor counts as quiet"
    )
}

/// The line the gate says once a sample cannot decode the threads of the command's process `pid`: that process is left
/// out of the check for a thread waiting for a processor while its threads cannot be read, and the others are still
/// checked.
fn threads_undecoded_line(pid: u32, message: &str) -> String {
    format!(
        "gate: cannot read the thread states of process {pid} ({message}); it is left out of the check for a thread waiting \
         for a processor while they cannot be read, and the command's other processes are still checked"
    )
}

/// The process's creation time and CPU as its own handle gives them, `None` when it has ended or cannot be opened.
fn own_times(pid: u32) -> Option<ProcessTimes> {
    gate_win32::process_times(pid).ok().flatten()
}

/// What one sample finds outside the job at `look` and records in `recorded` ([`Recorded::record`]): the CPU of each
/// recorded process as `listing`'s times or, when the process list could not be read, `own_times` reads it. A sample
/// whose process list could not be read records nothing: it keeps the last record and reads each one's CPU again.
fn outside_the_job(recorded: &mut Recorded, look: Look<'_>, listing: &Listing, own_times: impl Fn(u32) -> Option<ProcessTimes>) -> EscapedCpu {
    if listing.listed() {
        recorded.record(look);
        return recorded.cpu(|pid| Ok(listing.times.get(&pid).copied()));
    }
    recorded.cpu(|pid| Ok(own_times(pid)))
}

/// The answer a sample keeps when the process list could not be read: `read`'s answer when `listed`, else `last`, since
/// an unread list says nothing about the processes it would list.
fn kept_over_unlisted<T: Copy>(listed: bool, last: T, read: impl FnOnce() -> T) -> T {
    if listed { read() } else { last }
}

/// Reads the job's processes on both sides of the machine's process list and the job's members since the command
/// started, each by its start in 100 ns ticks since 1601. The list takes a while to read, so the job is read on both
/// sides of it: a process that joined the job meanwhile is a member, not one that left it. When the list was read, each
/// member's start is the list's; when it could not be read, the members the job still holds are kept and a new one is
/// added by its own times, so the next sample does not take it for a new process, and one started before `since` is no
/// member.
fn read_views(
    members: &mut BTreeMap<u32, u64>,
    since: u64,
    mut job: impl FnMut() -> io::Result<Vec<u32>>,
    list: impl FnOnce() -> io::Result<Vec<u64>>,
    times: impl Fn(u32) -> Option<ProcessTimes>,
) -> io::Result<(Vec<u32>, Listing, Vec<u32>)> {
    let before = job()?;
    let listing = Listing::of(list());
    let after = job()?;
    if listing.listed() {
        *members = self::members(before.iter().copied(), since, |pid| listing.times.get(&pid).copied());
    } else {
        members.retain(|pid, _| before.contains(pid));
        let added: Vec<u32> = before.iter().copied().filter(|pid| !members.contains_key(pid)).collect();
        members.extend(self::members(added, since, &times));
    }
    Ok((before, listing, after))
}

/// The facts the diagnostics block keeps of `sample`: its own figures, the watch's load-adjusted seconds and the free
/// share it found (`figures`), the bytes of the command's stdout and stderr, and the WSL VM's CPU.
fn sample_facts(sample: &Sample, figures: (f64, u32), sizes: (u64, u64), wsl_vm: WslVm) -> SampleFacts {
    let ((adjusted_seconds, free_percent), (out_bytes, err_bytes)) = (figures, sizes);
    SampleFacts {
        wall_seconds: sample.at.as_secs_f64(),
        adjusted_seconds,
        free_percent,
        out_bytes,
        err_bytes,
        job_cpu: sample.job_cpu,
        wsl_vm,
        processes: u32::try_from(sample.pids.len()).unwrap_or(u32::MAX),
        escaped_cpu: Ticks(sample.escaped.values().copied().sum()),
    }
}

/// The CPU `times` reads now for each of the processes outside the job the last sample `counted`, by pid and start. One
/// that has exited, whose times cannot be read, or whose pid a process with another start has taken since is skipped.
fn escaped_cpu(counted: &[(u32, u64)], times: impl Fn(u32) -> io::Result<Option<ProcessTimes>>) -> EscapedCpu {
    let mut escaped = BTreeMap::new();
    for &(pid, created) in counted {
        if let Ok(Some(read)) = times(pid)
            && read.created == created
        {
            escaped.insert((pid, created), read.cpu);
        }
    }
    escaped
}

/// What a run of `request` is watched for: its `ceiling` in whole seconds as its take resolved it, its stall window, and
/// whether it runs through WSL, as a command whose first word names `wsl` does. The window is `--test-stall-ms` only
/// when that is the whole run's: with a remote call named for it, or the run call's from a line, it is `--stall`.
fn config(request: &RunRequest, ceiling: u64) -> Config {
    let seams = &request.test_seams;
    let one_call = seams.remote_watch_call.is_some() || seams.remote_cut_from_line.is_some();
    Config {
        timeout: ceiling,
        stall: seams
            .stall_ms
            .filter(|_| !one_call)
            .map_or(Duration::from_secs(request.stall), Duration::from_millis),
        stall_from_output: seams.stall_from_output,
        wsl: request.command.first().is_some_and(|word| is_wsl_command(&word.to_string_lossy())),
    }
}

/// Whether `request`'s command runs through ssh, as a command whose first word names `ssh` does: its work runs on the
/// other machine, whose CPU this watch cannot see.
fn is_ssh(request: &RunRequest) -> bool {
    request.command.first().is_some_and(|word| is_ssh_command(&word.to_string_lossy()))
}

/// How long the watch waits for the command on this pass, `since` the last sample ended: what is left of the sample
/// period, or while a late take waits for a slot (`polling`), its poll when that is shorter; rounded up to a whole
/// millisecond, the wait's own unit, so a wait that ends a fraction of a millisecond early is not followed by one of 0.
fn slice(period: Duration, since: Duration, polling: Option<Duration>) -> Duration {
    let left = period.saturating_sub(since);
    let slice = polling.map_or(left, |poll| poll.min(left));
    let millis = slice.as_nanos().div_ceil(1_000_000);
    Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
}

/// Whether a pass samples, `since` the last sample ended: every pass that waited the rest of the period, and while a
/// late take waits for a slot (`polling`), only the first pass once a whole period has passed.
fn sample_due(period: Duration, since: Duration, polling: bool) -> bool {
    !polling || since >= period
}

/// Whether a command that exited with `status` ended as the console was interrupted: its status is not 0 and the
/// interrupt is `raised`, or its status is `CONTROL_C_EXIT` alone and the interrupt `comes_within` the grace. Status 0
/// is never an interrupted end: the command finished its work and its log is still scanned for failure markers.
fn ended_as_interrupted(status: u32, raised: impl FnOnce() -> bool, comes_within: impl FnOnce() -> bool) -> bool {
    status != 0 && (raised() || (status == CONTROL_C_EXIT && comes_within()))
}

/// The kind a command run as `runs_as` runs as once a late take gave the gate `kind` a slot of its own kind: its own,
/// when a critical parent's slot had it run as critical; `None` when it ran as its own kind already.
fn own_kind_after_take(runs_as: Slot, kind: Slot) -> Option<Slot> {
    (runs_as != kind).then_some(kind)
}

/// Lowers each process of `pids` that `class_of` reads at High to below normal through `set`; the processes that
/// could not be read or lowered, with why. A process that has ended meanwhile is passed over.
fn lowered(
    pids: &[u32],
    class_of: impl Fn(u32) -> io::Result<Option<Priority>>,
    set: impl Fn(u32, Priority) -> io::Result<Option<()>>,
) -> Vec<(u32, io::Error)> {
    let mut failed = Vec::new();
    for &pid in pids {
        let lowered = match class_of(pid) {
            Ok(Some(Priority::High)) => set(pid, Priority::BelowNormal).map(|_| ()),
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = lowered {
            failed.push((pid, error));
        }
    }
    failed
}

/// Whether the gathering that began at `started` has used up its `budget_ms` milliseconds.
fn out_of_time(started: Instant, budget_ms: u128) -> bool {
    started.elapsed().as_millis() >= budget_ms
}

/// The milliseconds the gathering that began at `started` is cut at.
fn cut_at(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The command's start as a process's start time reads it, or `None` when it is outside a [`Timestamp`]'s range.
fn start_instant(since: u64) -> Option<Timestamp> {
    i64::try_from(since).ok().and_then(filetime_to_timestamp)
}

/// The job's processes of `ids` read in pid order, and the number the cap or the budget left unread: only the ones the
/// snapshot still has, since a pid it no longer lists has no facts to show.
fn job_facts(tree: &ProcessTree, ids: &[u32], started: Instant, budget_ms: u128) -> (Vec<ProcessFacts>, usize) {
    let mut sorted: Vec<u32> = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut facts = Vec::new();
    for (index, &pid) in sorted.iter().enumerate() {
        if index >= JOB_LINES || out_of_time(started, budget_ms) {
            return (facts, sorted[index..].iter().filter(|&&pid| tree.get(pid).is_some()).count());
        }
        // A pid the snapshot no longer lists has exited since the job listed it, so it has no facts to show.
        if let Some(info) = tree.get(pid) {
            facts.push(process_facts(pid, info));
        }
    }
    (facts, 0)
}

/// One process's facts for the diagnostics block, each part `None` when the block shows `?` for it: a process that
/// exited since the snapshot, or one this user may not read.
fn process_facts(pid: u32, info: &ProcessInfo) -> ProcessFacts {
    ProcessFacts {
        pid,
        parent: Some(info.parent_pid),
        name: info.name.clone(),
        cpu: gate_win32::process_times(pid).ok().flatten().map(|times| Ticks(times.cpu)),
        working_set_bytes: gate_win32::working_set(pid).ok().flatten(),
        command_line: info.command_line.clone(),
    }
}

/// Whether the job's `members`, each by its pid and the creation time the process list gave (100 ns ticks since 1601), hold
/// a gate other than the watching gate `own`: the snapshot `tree` lists the pid as `gate.exe`, in any case, with that
/// same start. Both the members and the snapshot come from one read of the list, so these checks are defensive: a member
/// the snapshot no longer lists is no gate, and a stranger that took a member's pid between the job read and the list
/// read counts for one sample. A nested gate is progress while it lives; a process outside the job counts for nothing
/// here.
fn holds_nested_gate(tree: &ProcessTree, members: &BTreeMap<u32, u64>, own: u32) -> bool {
    members.iter().filter(|&(&pid, _)| pid != own).any(|(&pid, &created)| {
        tree.get(pid)
            .is_some_and(|info| info.created.is_some() && info.created == start_instant(created) && escaped::is_gate(&info.name))
    })
}

/// Whether the job's prek waits while another prek runs on this PC. The job's prek is one of `members`, each by the
/// start `started` gave it, which the snapshot `tree` lists as a prek of that same start and which has started no
/// process of its own at or after that start: a prek that started a hook runs that hook, hung or not, and is never
/// held. The other prek is one the snapshot lists, in any case, whose pid is no member, no ancestor of this gate
/// (`ancestors`), and which no member started: another repo's prek, not this run's own, nor the one that started the
/// gate. Both are matched against the image name `image`; a pid the snapshot does not list, or whose start it cannot
/// read, counts for neither side.
fn holds_waiting_prek(tree: &ProcessTree, started: &BTreeMap<u32, u64>, members: &HashSet<u32>, image: &str, ancestors: &HashSet<u32>) -> bool {
    let waiting = started
        .iter()
        .any(|(&pid, &created)| is_started_prek(tree, pid, created, image) && !started_a_process(tree, pid, created));
    waiting && tree.iter().any(|info| is_other_prek(tree, info, members, image, ancestors))
}

/// Whether the snapshot `tree` lists `pid` as a prek, in any case, that started at `created` (100 ns ticks since 1601).
/// The members and the snapshot come from one read of the list, so these checks are defensive: a stranger that took a
/// member's pid between the job read and the list read counts for one sample.
fn is_started_prek(tree: &ProcessTree, pid: u32, created: u64, image: &str) -> bool {
    tree.get(pid)
        .is_some_and(|info| info.created.is_some() && info.created == start_instant(created) && escaped::is_image(&info.name, image))
}

/// Whether the snapshot `tree` lists a live process that started at or after the process `pid`, started at `created`,
/// and has it as its parent: the prek's hook, which it runs instead of waiting on prek's store lock.
fn started_a_process(tree: &ProcessTree, pid: u32, created: u64) -> bool {
    let Some(start) = start_instant(created) else {
        return false;
    };
    tree.iter()
        .any(|info| info.parent_pid == pid && info.created.is_some_and(|child| child >= start))
}

/// Whether `info` is another prek: a prek whose pid is no member (`members`), no ancestor of this gate (`ancestors`),
/// and which no member started, as a prek that escaped the job was.
fn is_other_prek(tree: &ProcessTree, info: &ProcessInfo, members: &HashSet<u32>, image: &str, ancestors: &HashSet<u32>) -> bool {
    !members.contains(&info.pid)
        && !ancestors.contains(&info.pid)
        && escaped::is_image(&info.name, image)
        && !tree.ancestors(info.pid).any(|parent| members.contains(&parent.pid))
}

/// Of the job's process `ids`, those `times` gives as created at or after `since`, each with that creation time in
/// 100 ns ticks since 1601. One `times` does not know has ended, and is no member.
fn members(ids: impl IntoIterator<Item = u32>, since: u64, times: impl Fn(u32) -> Option<ProcessTimes>) -> BTreeMap<u32, u64> {
    ids.into_iter()
        .filter_map(|pid| times(pid).map(|times| (pid, times.created)))
        .filter(|&(_, created)| created >= since)
        .collect()
}

/// The machine a command of `slot` runs on: a critical command is High priority, a light one is measured against the
/// light pool's threads where the machine has them, and a no-slot one against a single core.
pub(crate) fn machine(slot: Slot, processors: usize) -> Machine {
    let cores = u32::try_from(processors).unwrap_or(u32::MAX);
    let demand = match Takes::of(slot) {
        Takes::Pool(pool @ Pool::Local(SlotKind::Light)) => processors.min(pool.threads()),
        Takes::Nothing => 1,
        Takes::Pool(_) | Takes::Machine => processors,
    };
    Machine::new(cores, u32::try_from(demand).unwrap_or(u32::MAX), slot == Slot::Critical)
}

/// The word a release's `priority` gives `priority`.
fn priority_name(priority: Priority) -> &'static str {
    match priority {
        Priority::Idle => "idle",
        Priority::BelowNormal => "belowNormal",
        Priority::Normal => "normal",
        Priority::AboveNormal => "aboveNormal",
        Priority::High => "high",
        Priority::RealTime => "realTime",
    }
}

/// The system's CPU times, as the watchdog takes them.
pub(crate) fn system_times() -> io::Result<SystemTimes> {
    let times = gate_win32::system_times()?;
    Ok(SystemTimes {
        idle: times.idle,
        kernel: times.kernel,
        user: times.user,
    })
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a sample that cannot be read must fail the test loudly")]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
    use std::ffi::OsString;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use gate_args::{Ceiling, RunRequest, Slot, Spelling, TestSeams};
    use gate_watchdog::wsl_unavailable_line;
    use gate_win32::ProcessTimes;

    use crate::stall_capture::PREK_IMAGE;

    use gate_win32::Priority;

    use super::{
        CONTROL_C_EXIT, CeilingReading, Desk, Listing, Look, Recorded, Rewrite, Thread, ThreadKey, VmReader, config, ended_as_interrupted,
        holds_nested_gate, holds_waiting_prek, is_ssh, kept_over_unlisted, lowered, machine, members, outside_the_job, own_kind_after_take,
        read_views, sample_due, sample_facts, slice, waiting_of,
    };

    /// The test moment `second` seconds past 10:00 on the test day.
    fn at(second: u32) -> jiff::Timestamp {
        format!("2026-10-01T10:00:0{second}Z").parse().expect("a test timestamp parses")
    }

    /// The snapshot entry of `pid`, running `name` since second `second`.
    fn listed(pid: u32, name: &str, second: u32) -> proc_table::ProcessInfo {
        proc_table::ProcessInfo {
            pid,
            parent_pid: 1,
            name: name.to_owned(),
            command_line: None,
            created: Some(at(second)),
        }
    }

    /// The `FILETIME` ticks of the test moment `second`, as a process's own times give its start.
    fn filetime(second: u32) -> u64 {
        u64::try_from(at(second).as_microsecond() * 10 + 116_444_736_000_000_000).expect("a test moment is after 1601")
    }

    #[test]
    fn only_a_member_listed_as_a_gate_with_its_own_start_other_than_this_one_is_a_nested_gate() {
        // This gate is pid 9. Member 6 started at second 1, ended, and a newer gate took its pid at second 2, before the
        // snapshot; member 8's start the snapshot cannot read.
        let mut unknown = listed(8, "gate.exe", 1);
        unknown.created = None;
        let tree = proc_table::ProcessTree::new(vec![
            listed(2, "gate.exe", 1),
            listed(3, "GATE.EXE", 1),
            listed(4, "gate.exe", 1),
            listed(5, "pwsh.exe", 1),
            listed(6, "gate.exe", 2),
            unknown,
            listed(9, "gate.exe", 1),
        ]);
        let holds = |members: &[u32]| {
            let started = members.iter().map(|&pid| (pid, filetime(1))).collect();
            holds_nested_gate(&tree, &started, 9)
        };

        assert!(holds(&[2]), "a member gate");
        assert!(holds(&[3]), "its image named in any case");
        assert!(!holds(&[5]), "a member that is no gate");
        assert!(!holds(&[7]), "a member the snapshot does not list");
        assert!(!holds(&[6]), "a newer gate that took an ended member's pid");
        assert!(!holds(&[8]), "a member whose start the snapshot cannot read");
        assert!(!holds(&[9]), "this gate itself");
        assert!(!holds(&[]), "pid 4, a gate outside the job, is no member");
    }

    #[test]
    fn a_member_prek_beside_a_prek_outside_the_job_is_a_waiting_prek() {
        // Member 6 started at second 1, ended, and a newer prek took its pid at second 2, before the snapshot; pid 4 is
        // a prek outside the job.
        let tree = proc_table::ProcessTree::new(vec![listed(2, "prek.exe", 1), listed(4, "PREK.EXE", 1), listed(6, "prek.exe", 2)]);
        let holds = |pids: &[u32]| {
            let started = pids.iter().map(|&pid| (pid, filetime(1))).collect();
            let members = pids.iter().copied().collect();
            holds_waiting_prek(&tree, &started, &members, PREK_IMAGE, &HashSet::new())
        };

        assert!(holds(&[2]), "the member prek waits while pid 4's prek runs outside the job");
        assert!(!holds(&[2, 4, 6]), "no prek runs outside the job");
        assert!(!holds(&[5]), "the job holds no prek");
        assert!(!holds(&[6]), "a newer prek took an ended member's pid, whose start it no longer shares");
    }

    #[test]
    fn a_member_prek_that_started_a_hook_is_no_waiting_prek() {
        // Member 2 is a prek that started process 7 after its own start: it runs a hook, hung or not, so it is not
        // waiting on prek's store lock, though pid 4's prek runs outside the job.
        let mut hook = listed(7, "pwsh.exe", 2);
        hook.parent_pid = 2;
        let tree = proc_table::ProcessTree::new(vec![listed(2, "prek.exe", 1), listed(4, "prek.exe", 1), hook]);
        let started = BTreeMap::from([(2, filetime(1))]);
        let members = HashSet::from([2]);

        assert!(
            !holds_waiting_prek(&tree, &started, &members, PREK_IMAGE, &HashSet::new()),
            "a prek running a hook is never held"
        );
    }

    #[test]
    fn a_prek_this_gate_descends_from_or_a_member_started_is_no_waiting_prek() {
        let started = BTreeMap::from([(2, filetime(1))]);

        // Pid 3 is a prek outside the job that started this gate, and so is no other prek.
        let ancestor = proc_table::ProcessTree::new(vec![listed(2, "prek.exe", 1), listed(3, "prek.exe", 1)]);
        assert!(
            !holds_waiting_prek(&ancestor, &started, &HashSet::from([2]), PREK_IMAGE, &HashSet::from([3])),
            "a prek above this gate started it, so it is no other prek"
        );

        // Pid 4 is a prek outside the job that member 5 started and which left it: it escaped the job.
        let mut escaped = listed(4, "prek.exe", 2);
        escaped.parent_pid = 5;
        let escaped = proc_table::ProcessTree::new(vec![listed(2, "prek.exe", 1), listed(5, "pwsh.exe", 1), escaped]);
        assert!(
            !holds_waiting_prek(&escaped, &started, &HashSet::from([2, 5]), PREK_IMAGE, &HashSet::new()),
            "a prek a job member started escaped the job, so it is no other prek"
        );
    }

    #[test]
    fn a_sample_s_escaped_cpu_reaches_its_diagnostics_facts() {
        let sample = gate_watchdog::Sample {
            began: std::time::Duration::from_secs(9),
            at: std::time::Duration::from_secs(10),
            system: gate_watchdog::SystemTimes { idle: 0, kernel: 0, user: 0 },
            job_cpu: gate_watchdog::Ticks(1),
            output_size: 0,
            pids: BTreeSet::from([1]),
            paused: false,
            nested_gate: false,
            prek_waiting: false,
            escaped: std::collections::BTreeMap::from([((2, 10), 15_000_000), ((3, 20), 10_000_000)]),
            vm_cpu: None,
            waiting: None,
        };

        let facts = sample_facts(&sample, (4.0, 50), (0, 0), gate_watchdog::WslVm::NotWatched);

        assert_eq!(facts.escaped_cpu, gate_watchdog::Ticks(25_000_000), "both escapees' CPU");
    }

    /// A heavy run of `command`.
    fn request(command: &[&str]) -> RunRequest {
        RunRequest {
            slot: Slot::Heavy,
            timeout: Ceiling::Given(60),
            log: PathBuf::from("out.log"),
            stall: 60,
            tail: 0,
            no_markers: false,
            local: false,
            alone: false,
            builder: None,
            os: None,
            desktop_hidden: false,
            godot: None,
            reason: None,
            bring_tracked: Vec::new(),
            lock: None,
            env: Vec::new(),
            state_dir: None,
            cd: None,
            command: command.iter().map(OsString::from).collect(),
            test_seams: TestSeams::default(),
            print_request: false,
            spelling: Spelling::Cli,
        }
    }

    #[test]
    fn a_command_run_through_wsl_is_watched_as_a_wsl_one() {
        assert!(config(&request(&["wsl", "-e", "true"]), 60).wsl, "wsl by name");
        assert!(
            config(&request(&["C:\\Windows\\System32\\wsl.exe", "-e", "true"]), 60).wsl,
            "wsl.exe by path"
        );
        assert!(!config(&request(&["cargo", "test"]), 60).wsl, "any other command is not a wsl one");
    }

    #[test]
    fn the_run_here_takes_the_stall_seam_only_when_it_is_not_one_call_s_window() {
        let stall_of = |seams: TestSeams| {
            let mut request = request(&["cargo", "test"]);
            request.test_seams = seams;
            config(&request, 60).stall
        };
        let seam = || TestSeams {
            stall_ms: Some(300),
            ..TestSeams::default()
        };
        assert_eq!(stall_of(seam()), Duration::from_millis(300), "the seam alone is the whole run's window");
        let watched = TestSeams {
            remote_watch_call: Some("preflight".to_owned()),
            ..seam()
        };
        assert_eq!(stall_of(watched), Duration::from_secs(60), "the named call's window, so --stall here");
        let from_line = TestSeams {
            remote_cut_from_line: Some("ready".to_owned()),
            ..seam()
        };
        assert_eq!(
            stall_of(from_line),
            Duration::from_secs(60),
            "the builder's run call's window, so --stall here"
        );
        assert_eq!(stall_of(TestSeams::default()), Duration::from_secs(60), "no seam is --stall");
    }

    #[test]
    fn a_command_run_through_ssh_is_watched_as_an_ssh_one() {
        assert!(is_ssh(&request(&["ssh", "host", "make"])), "ssh by name");
        assert!(
            is_ssh(&request(&["C:\\Windows\\System32\\OpenSSH\\ssh.exe", "host", "make"])),
            "ssh.exe by path"
        );
        assert!(
            !is_ssh(&request(&["git", "fetch", "ssh"])),
            "a later word naming ssh is not an ssh command"
        );
        assert!(!is_ssh(&request(&["wsl", "ssh", "host"])), "a wsl command running ssh is a wsl one");
    }

    /// A VM reader that reads `reads` in turn, then no VM.
    fn scripted(reads: Vec<io::Result<Option<u64>>>) -> VmReader<impl FnMut() -> io::Result<Option<u64>>> {
        let mut reads = reads.into_iter();
        VmReader::new(move || reads.next().unwrap_or(Ok(None)))
    }

    #[test]
    fn the_vm_unavailable_line_is_said_once_at_the_first_failed_read() {
        let mut vm = scripted(vec![
            Err(io::Error::other("first")),
            Err(io::Error::other("second")),
            Ok(Some(5)),
            Err(io::Error::other("third")),
        ]);
        let samples: Vec<(bool, Option<String>)> = (0..4)
            .map(|_| {
                let (read, line) = vm.sample();
                (read.is_err(), line)
            })
            .collect();
        assert_eq!(
            samples,
            vec![(true, Some(wsl_unavailable_line("first"))), (true, None), (false, None), (true, None)],
            "every failure reads as one, and only the first is said"
        );
    }

    #[test]
    fn a_failed_baseline_followed_by_a_good_sample_says_nothing() {
        let mut vm = scripted(vec![Err(io::Error::other("begin")), Ok(Some(5))]);
        assert_eq!(vm.baseline(), None, "a failed read leaves no baseline");
        let (read, line) = vm.sample();
        assert_eq!(read.ok(), Some(Some(5)));
        assert_eq!(line, None, "the begin read's failure is not said once a sample reads");
    }

    #[test]
    fn a_light_command_asks_for_the_light_pool_s_threads_where_the_machine_has_them() {
        let light = machine(Slot::Light, 16);
        assert_eq!((light.cores, light.demand, light.high), (16, 2, false));
        let small = machine(Slot::Light, 1);
        assert_eq!((small.cores, small.demand, small.high), (1, 1, false));
    }

    #[test]
    fn a_heavy_command_asks_for_every_core_and_a_critical_one_is_high() {
        let heavy = machine(Slot::Heavy, 16);
        assert_eq!((heavy.cores, heavy.demand, heavy.high), (16, 16, false));
        let critical = machine(Slot::Critical, 16);
        assert_eq!((critical.cores, critical.demand, critical.high), (16, 16, true));
    }

    #[test]
    fn a_no_slot_command_asks_for_one_core() {
        let none = machine(Slot::None, 16);
        assert_eq!((none.cores, none.demand, none.high), (16, 1, false));
    }

    #[test]
    fn a_watch_wakes_on_the_late_take_s_poll_and_still_samples_once_a_period() {
        let period = Duration::from_secs(5);
        let poll = Duration::from_secs(2);
        assert_eq!(slice(period, Duration::ZERO, None), period, "no late wait: a whole period after a sample");
        assert_eq!(
            slice(period, Duration::from_secs(1), None),
            Duration::from_secs(4),
            "no late wait: what is left of the period, so a wait that took the slot does not stretch it"
        );
        assert!(sample_due(period, Duration::ZERO, false), "no late wait: every pass samples");
        assert_eq!(slice(period, Duration::ZERO, Some(poll)), poll, "the poll, while a period is ahead");
        assert_eq!(
            slice(period, Duration::from_secs(4), Some(poll)),
            Duration::from_secs(1),
            "cut to what is left of the period"
        );
        assert_eq!(slice(period, Duration::from_secs(6), Some(poll)), Duration::ZERO, "a sample already due");
        assert!(
            !sample_due(period, Duration::from_secs(4), true),
            "a pass inside the period does not sample"
        );
        assert!(sample_due(period, period, true), "the first pass a whole period on samples");
    }

    #[test]
    fn a_slice_is_rounded_up_to_a_whole_millisecond_so_no_wait_of_0_ms_repeats() {
        let period = Duration::from_secs(5);
        let poll = Duration::from_secs(2);
        let almost = Duration::from_micros(4_999_700);
        assert_eq!(slice(period, almost, Some(poll)), Duration::from_millis(1), "300 µs left waits 1 ms");
        assert_eq!(slice(period, almost, None), Duration::from_millis(1));
        let after = slice(period, almost, Some(poll));
        assert!(sample_due(period, almost + after, true), "the pass after that wait samples");
    }

    #[test]
    fn only_a_failing_status_with_the_interrupt_up_or_a_control_c_exit_ends_as_interrupted() {
        // status, flag up, raised within the grace, interrupted, bound asked, why
        let rows = [
            (0, true, false, false, false, "status 0 is a finished command, even with the flag up"),
            (1, true, false, true, false, "a failing status with the flag up is interrupted"),
            (
                1,
                false,
                true,
                false,
                false,
                "a failing status with the flag down is exited and the bound is not asked",
            ),
            (
                CONTROL_C_EXIT,
                true,
                false,
                true,
                false,
                "the control-c status with the flag up is interrupted",
            ),
            (
                CONTROL_C_EXIT,
                false,
                true,
                true,
                true,
                "the control-c status with the flag down is interrupted once the flag comes up within the grace",
            ),
            (
                CONTROL_C_EXIT,
                false,
                false,
                false,
                true,
                "the control-c status whose flag never comes up is exited",
            ),
        ];
        for (status, raised, within, interrupted, asked, why) in rows {
            let bound_asked = Cell::new(false);
            let answer = ended_as_interrupted(
                status,
                || raised,
                || {
                    bound_asked.set(true);
                    within
                },
            );
            assert_eq!(answer, interrupted, "{why}");
            assert_eq!(bound_asked.get(), asked, "the bound asked: {why}");
        }
    }

    #[test]
    fn only_a_command_run_as_critical_switches_to_its_own_kind_at_a_late_take() {
        assert_eq!(own_kind_after_take(Slot::Critical, Slot::Heavy), Some(Slot::Heavy));
        assert_eq!(own_kind_after_take(Slot::Critical, Slot::Light), Some(Slot::Light));
        assert_eq!(own_kind_after_take(Slot::Heavy, Slot::Heavy), None, "it ran as its own kind already");
        assert_eq!(own_kind_after_take(Slot::Light, Slot::Light), None);
    }

    #[test]
    fn only_the_command_s_processes_at_high_are_lowered_and_each_failure_is_kept() {
        let set_calls = std::cell::RefCell::new(Vec::new());
        let class_of = |pid: u32| match pid {
            1 | 4 => Ok(Some(Priority::High)),
            2 => Ok(Some(Priority::Normal)),
            3 => Ok(None),
            _ => Err(io::Error::other("cannot read")),
        };
        let set = |pid: u32, priority: Priority| {
            set_calls.borrow_mut().push((pid, priority));
            if pid == 4 { Err(io::Error::other("denied")) } else { Ok(Some(())) }
        };
        let failed: Vec<u32> = lowered(&[1, 2, 3, 4, 5], class_of, set).into_iter().map(|(pid, _)| pid).collect();
        assert_eq!(failed, [4, 5], "the one that could not be set and the one that could not be read");
        assert_eq!(
            set_calls.into_inner(),
            [(1, Priority::BelowNormal), (4, Priority::BelowNormal)],
            "only the processes at High are moved, to below normal"
        );
    }

    #[test]
    fn a_pid_the_list_lacks_or_gives_an_earlier_start_is_no_member() {
        let times = |pid: u32| match pid {
            1 => Some(ProcessTimes { created: 10, cpu: 0 }),
            2 => Some(ProcessTimes { created: 5, cpu: 0 }),
            _ => None,
        };

        assert_eq!(
            members([1, 2, 3], 10, times),
            BTreeMap::from([(1, 10)]),
            "listed, and created since the command started"
        );
    }

    #[test]
    fn a_failed_pass_keeps_the_recorded_escapees_and_the_next_good_pass_finds_none_new() {
        let tree = || proc_table::ProcessTree::new(vec![listed(1, "cmd.exe", 0), listed(2, "pwsh.exe", 1)]);
        let listing = |cpu: u64| Listing {
            list: Ok(Vec::new()),
            tree: tree(),
            times: HashMap::from([(2, ProcessTimes { created: filetime(1), cpu })]),
        };
        let own = |cpu: u64| move |pid: u32| (pid == 2).then_some(ProcessTimes { created: filetime(1), cpu });
        let mut recorded = Recorded::default();
        let first_tree = tree();
        let first_look = Look {
            before: vec![1],
            after: vec![1],
            since: at(9),
            tree: &first_tree,
            departed: Vec::new(),
        };
        let first = outside_the_job(&mut recorded, first_look, &listing(5_000), own(0));
        assert_eq!(first, BTreeMap::from([((2, filetime(1)), 5_000)]), "the escapee recorded with its CPU");

        let empty = proc_table::ProcessTree::new(Vec::new());
        let failed_look = Look {
            before: vec![1],
            after: vec![1],
            since: at(9),
            tree: &empty,
            departed: Vec::new(),
        };
        let unlisted = Listing::of(Err(io::Error::other("the list cannot be read")));
        let failed = outside_the_job(&mut recorded, failed_look, &unlisted, own(9_000));
        assert_eq!(
            failed,
            BTreeMap::from([((2, filetime(1)), 9_000)]),
            "a failed pass keeps the escapee and its CPU keeps counting"
        );
        let kept: Vec<u32> = recorded.processes(&first_tree).iter().map(|info| info.pid).collect();
        assert_eq!(kept, vec![2], "the escapee stays recorded, not dropped by a record over the empty tree");

        let next_tree = tree();
        let next_look = Look {
            before: vec![1],
            after: vec![1],
            since: at(9),
            tree: &next_tree,
            departed: Vec::new(),
        };
        let next = outside_the_job(&mut recorded, next_look, &listing(12_000), own(0));
        let moved = gate_watchdog::measure_cpu(&failed, &next);
        assert!(!moved.appeared, "the next good pass finds no new process");
        assert_eq!(moved.gained, 3_000, "only the CPU it gained since the failed pass read it");
    }

    #[test]
    fn a_failed_pass_adds_a_new_job_member_by_its_own_times_and_drops_one_the_job_no_longer_holds() {
        let since = filetime(5);
        let mut members = BTreeMap::from([(10, filetime(5)), (4, filetime(5))]);
        let reads = Cell::new(0);
        let job = || -> io::Result<Vec<u32>> { Ok(vec![10, 2, 3]) };
        let times = |pid: u32| match pid {
            2 => Some(ProcessTimes {
                created: filetime(6),
                cpu: 0,
            }),
            3 => Some(ProcessTimes {
                created: filetime(4),
                cpu: 0,
            }),
            _ => None,
        };
        let (before, listing, after) = read_views(
            &mut members,
            since,
            job,
            || {
                reads.set(reads.get() + 1);
                Err(io::Error::other("the list cannot be read"))
            },
            times,
        )
        .expect("the job reads on both sides");

        assert!(!listing.listed(), "the list could not be read");
        assert_eq!(reads.get(), 1, "one read of the list");
        assert_eq!(before, vec![10, 2, 3], "the job read before the list");
        assert_eq!(after, vec![10, 2, 3], "and after it");
        assert_eq!(
            members,
            BTreeMap::from([(10, filetime(5)), (2, filetime(6))]),
            "10 kept, 4 dropped, 2 added by its own start, 3 started before the command"
        );

        let list = process_list(&[(10, filetime(5)), (2, filetime(6)), (3, filetime(4))]);
        let (_, listing, _) = read_views(&mut members, since, job, || Ok(list), times).expect("the job reads");
        assert!(listing.listed(), "the list was read");
        assert_eq!(
            members,
            BTreeMap::from([(10, filetime(5)), (2, filetime(6))]),
            "a good pass after the failed one gives the same members, none counted twice"
        );
    }

    #[test]
    fn an_unlisted_pass_keeps_the_nested_gate_answer_of_the_last_listed_one() {
        let read = Cell::new(false);
        let kept = kept_over_unlisted(false, true, || {
            read.set(true);
            false
        });
        assert!(kept, "an unlisted pass keeps the last listed answer");
        assert!(!read.get(), "an unlisted pass does not read the tree");
        assert!(kept_over_unlisted(true, false, || true), "a listed pass takes the new answer");
        assert!(
            !kept_over_unlisted(true, true, || false),
            "a listed pass takes the new answer, kept or not"
        );
    }

    /// The process list of one process: `pid`, created at `created`, with one thread `tid` in state `state`. The
    /// offsets are the x64 ones of `SYSTEM_PROCESS_INFORMATION` and `SYSTEM_THREAD_INFORMATION`.
    fn one_process_list(pid: u64, created: u64, tid: u64, state: u32) -> Vec<u64> {
        const THREADS: usize = 256;
        let mut bytes = vec![0_u8; THREADS + 80];
        let mut put = |at: usize, value: &[u8]| bytes[at..at + value.len()].copy_from_slice(value);
        put(4, &1_u32.to_le_bytes());
        put(32, &created.to_le_bytes());
        put(80, &pid.to_le_bytes());
        put(THREADS + 48, &tid.to_le_bytes());
        put(THREADS + 68, &state.to_le_bytes());
        bytes.as_chunks::<8>().0.iter().map(|word| u64::from_le_bytes(*word)).collect()
    }

    /// The process list of `processes`, each `(pid, created)`, linked one to the next, with one running thread each.
    fn process_list(processes: &[(u64, u64)]) -> Vec<u64> {
        const THREADS: usize = 256;
        const ENTRY: usize = THREADS + 80;
        let mut bytes = vec![0_u8; ENTRY * processes.len()];
        for (index, &(pid, created)) in processes.iter().enumerate() {
            let at = index * ENTRY;
            let next = if index + 1 == processes.len() {
                0_u32
            } else {
                u32::try_from(ENTRY).expect("an entry fits its offset")
            };
            bytes[at..at + 4].copy_from_slice(&next.to_le_bytes());
            bytes[at + 4..at + 8].copy_from_slice(&1_u32.to_le_bytes());
            bytes[at + 32..at + 40].copy_from_slice(&created.to_le_bytes());
            bytes[at + 80..at + 88].copy_from_slice(&pid.to_le_bytes());
            bytes[at + THREADS + 48..at + THREADS + 56].copy_from_slice(&(pid + 100).to_le_bytes());
            bytes[at + THREADS + 68..at + THREADS + 72].copy_from_slice(&2_u32.to_le_bytes());
        }
        bytes.as_chunks::<8>().0.iter().map(|word| u64::from_le_bytes(*word)).collect()
    }

    #[test]
    fn one_read_of_the_list_gives_the_tree_and_the_waiting_threads() {
        // State 1 is Ready: the thread waits for a processor.
        let listing = Listing::of(Ok(one_process_list(7, filetime(1), 71, 1)));

        assert!(listing.listed(), "the list was read");
        let created = listing
            .tree
            .get(7)
            .and_then(|info| info.created)
            .expect("process 7 is in the tree with its start");
        assert_eq!(created, at(1), "its start is the list's");
        let (waiting, skipped) = listing.waiting_threads(&HashSet::from([(7, created)])).expect("the list walks");
        assert!(skipped.is_empty(), "its threads decode");
        assert_eq!(
            waiting,
            BTreeSet::from([ThreadKey {
                pid: 7,
                created: filetime(1),
                tid: 71
            }]),
            "the thread the same list holds"
        );
    }

    #[test]
    fn a_failed_read_of_the_list_gives_no_tree_and_no_thread_states() {
        let listing = Listing::of(Err(io::Error::other("the list cannot be read")));

        assert!(!listing.listed(), "the list was not read");
        assert_eq!(listing.tree.iter().count(), 0, "the tree is empty");
        let error = listing.waiting_threads(&HashSet::new()).expect_err("no thread states are read");
        assert_eq!(error.to_string(), "the list cannot be read", "why, as the read said it");
    }

    #[test]
    fn a_process_whose_threads_cannot_be_decoded_is_skipped_and_the_others_still_read() {
        // GATE-1092: one bad entry of the process list does not blind the check to the command's other processes.
        let thread = |tid: usize, state: u32| Thread {
            tid,
            state,
            wait_reason: 0,
            wait_time: 0,
            start_address: 0,
        };
        let processes = vec![
            (7, 70, Err(io::Error::other("process 7's 3 threads run past its entry"))),
            (8, 80, Ok(vec![thread(81, 5), thread(82, 1), thread(83, 2)])),
        ];

        let (waiting, skipped) = waiting_of(processes);

        assert_eq!(
            waiting,
            BTreeSet::from([ThreadKey {
                pid: 8,
                created: 80,
                tid: 82
            }]),
            "process 8's Ready thread, not its waiting or running ones"
        );
        assert_eq!(
            skipped.iter().map(|(pid, _)| *pid).collect::<Vec<_>>(),
            vec![7],
            "process 7 is skipped and named"
        );
    }

    #[test]
    fn a_reading_s_rewrite_is_never_made_on_the_watch_s_own_thread() {
        // A move over the reading that the volume held for 14 s held the watch with it: no sample was taken, the pause
        // of the gate under it was never seen, and the whole stretch was counted as the command's own.
        let reading = reading_of("thread");
        let (wrote, written) = channel();
        let noting = move |_: &Path, _: &str| wrote.send(std::thread::current().id()).map_err(io::Error::other);

        reading.rewritten_by(Some(1.0), noting, nothing_said);
        let wrote_on = written.recv_timeout(HANG_GUARD).expect("the rewrite is made");
        reading.end(nothing_said);

        assert_ne!(wrote_on, std::thread::current().id(), "a write the volume holds must not hold the watch");
    }

    /// The `say` of a reading none of whose writes fails.
    fn nothing_said(line: &str) {
        assert_eq!(line, "", "a write that succeeds says nothing");
    }

    /// How long a test waits for the writer thread before it fails as hung.
    const HANG_GUARD: Duration = Duration::from_mins(5);

    /// A reading of a 60 s ceiling in a folder of the test `test`'s own.
    fn reading_of(test: &str) -> CeilingReading {
        let folder = crate::test_support::temp_dir().join(format!("gate-reading-{}-{test}", std::process::id()));
        CeilingReading::written(folder.join("out.log.ceiling.json"), 60, nothing_said)
    }

    /// The reading's text at `seconds`.
    fn text_at(seconds: f64) -> String {
        gate_wire::ceiling_reading_text(60, Some(seconds))
    }

    /// What the writes of one test did, in order.
    #[derive(Clone, Default)]
    struct Notes(Arc<Mutex<Vec<String>>>);

    impl Notes {
        fn note(&self, note: String) {
            self.0.lock().expect("no write panicked").push(note);
        }

        fn all(&self) -> Vec<String> {
            self.0.lock().expect("no write panicked").clone()
        }

        /// A write that touches no file, noting its beginning, with its text, and its end, `during` run between them.
        fn write(
            &self,
            name: &'static str,
            during: impl FnOnce() -> io::Result<()> + Send + 'static,
        ) -> impl FnOnce(&Path, &str) -> io::Result<()> + Send + 'static {
            let notes = self.clone();
            move |_: &Path, text: &str| {
                notes.note(format!("{name} begins {text}"));
                let done = during();
                notes.note(format!("{name} ends"));
                done
            }
        }
    }

    /// A write's middle that the test holds: what the write runs, the word that it began, and the sender that lets it go.
    fn held() -> (impl FnOnce() -> io::Result<()> + Send + 'static, Receiver<()>, Sender<()>) {
        let (began, has_begun) = channel();
        let (let_go, released) = channel();
        let hold = move || {
            began.send(()).map_err(io::Error::other)?;
            released.recv_timeout(HANG_GUARD).map_err(io::Error::other)
        };
        (hold, has_begun, let_go)
    }

    /// A write's middle that ends at once with `done`, and the word that it began.
    fn begun(done: io::Result<()>) -> (impl FnOnce() -> io::Result<()> + Send + 'static, Receiver<()>) {
        let (began, has_begun) = channel();
        let during = move || {
            began.send(()).map_err(io::Error::other)?;
            done
        };
        (during, has_begun)
    }

    #[test]
    fn a_held_write_does_not_hold_the_next_rewrite() {
        let reading = reading_of("held");
        assert!(reading.writer.get().is_none(), "no thread before the first rewrite");
        let (hold, has_begun, let_go) = held();
        reading.rewritten_by(Some(1.0), Notes::default().write("held", hold), nothing_said);
        has_begun.recv_timeout(HANG_GUARD).expect("the held write begins");
        let writer = reading.writer.get().and_then(Option::as_ref).expect("the writer thread was started");
        assert_eq!(writer.thread().name(), Some("ceiling-reading"));

        // Each returns with the write still held: only the send below lets it go.
        reading.rewrite(Some(2.0), nothing_said);
        reading.rewrite_retried(Some(3.0), nothing_said);

        let_go.send(()).expect("the write is still held");
        reading.end(nothing_said);
    }

    #[test]
    fn only_the_latest_waiting_rewrite_is_written() {
        let reading = reading_of("latest");
        let notes = Notes::default();
        let (hold, has_begun, let_go) = held();
        reading.rewritten_by(Some(1.0), notes.write("held", hold), nothing_said);
        has_begun.recv_timeout(HANG_GUARD).expect("the held write begins");

        reading.rewritten_by(Some(2.0), notes.write("second", || Ok(())), nothing_said);
        let (third, third_began) = begun(Ok(()));
        reading.rewritten_by(Some(3.0), notes.write("third", third), nothing_said);
        let_go.send(()).expect("the write is still held");
        third_began.recv_timeout(HANG_GUARD).expect("the latest write begins");
        reading.end(nothing_said);

        let expected = [
            format!("held begins {}", text_at(1.0)),
            "held ends".to_owned(),
            format!("third begins {}", text_at(3.0)),
            "third ends".to_owned(),
        ];
        assert_eq!(notes.all(), expected, "one write at a time, the latest text last");
    }

    #[test]
    fn a_waiting_retried_rewrite_stays_retried_under_a_later_text() {
        let reading = reading_of("retried");
        let notes = Notes::default();
        let (hold, has_begun, let_go) = held();
        reading.rewritten_by(Some(1.0), notes.write("held", hold), nothing_said);
        has_begun.recv_timeout(HANG_GUARD).expect("the held write begins");

        let (retried, retried_began) = begun(Ok(()));
        reading.put(Some(2.0), (Box::new(notes.write("retried", retried)), true), nothing_said);
        reading.rewritten_by(Some(3.0), notes.write("once", || Ok(())), nothing_said);
        let_go.send(()).expect("the write is still held");
        retried_began.recv_timeout(HANG_GUARD).expect("the retried write begins");
        reading.end(nothing_said);

        assert_eq!(
            notes.all()[2..],
            [format!("retried begins {}", text_at(3.0)), "retried ends".to_owned()],
            "the retried write, with the later text"
        );
    }

    /// Ends the reading of the test `how`, dropped in place of ended when `dropped`, while its write in hand is held, a
    /// second one waiting when `waits`, and asserts that the waiting one is never written and that no file is left.
    fn ended_with_a_write_in_hand(how: &str, dropped: bool, waits: bool) {
        let reading = reading_of(how);
        let path = reading.path.clone().expect("the reading has its file");
        let desk = Arc::clone(&reading.desk);
        let notes = Notes::default();
        let (hold, has_begun, let_go) = held();
        let in_hand = move |path: &Path, text: &str| {
            hold()?;
            gate_state::write_text_replacing(path, text)
        };
        reading.rewritten_by(Some(1.0), in_hand, nothing_said);
        has_begun.recv_timeout(HANG_GUARD).expect("the held write begins");
        if waits {
            reading.rewritten_by(Some(2.0), notes.write("waiting", || Ok(())), nothing_said);
        }

        // An `end` drops the reading as it returns, so the first of the two also shows that a drop after it does nothing.
        let ending = std::thread::spawn(move || if dropped { drop(reading) } else { reading.end(nothing_said) });
        let (state, waited) = desk
            .changed
            .wait_timeout_while(desk.state(), HANG_GUARD, |state| !state.ending)
            .expect("no thread panicked");
        drop(state);
        assert!(!waited.timed_out(), "{how}: the end begins while the write is held");
        let_go.send(()).expect("the write is still held");
        ending.join().expect("the end neither panics nor deadlocks");

        assert!(notes.all().is_empty(), "{how}: no write starts once the end began: {:?}", notes.all());
        assert!(!path.exists(), "{how}: the write in hand does not leave its file");
    }

    #[test]
    fn a_reading_ended_while_a_write_waits_leaves_no_file() {
        ended_with_a_write_in_hand("ended-waiting", false, true);
        ended_with_a_write_in_hand("dropped-waiting", true, true);
    }

    #[test]
    fn a_reading_ended_with_only_a_write_in_hand_leaves_no_file() {
        ended_with_a_write_in_hand("ended-in-hand", false, false);
        ended_with_a_write_in_hand("dropped-in-hand", true, false);
    }

    #[test]
    fn a_reading_ended_with_no_write_left_leaves_no_file() {
        for (how, writes) in [("no-rewrite", false), ("idle-writer", true)] {
            let reading = reading_of(how);
            let path = reading.path.clone().expect("the reading has its file");
            assert!(path.exists(), "{how}: written before the command starts");
            if writes {
                // The writer thread runs with nothing ever put for it.
                reading.writer.set(reading.writer_of(&path)).expect("no rewrite has started a writer");
            }
            reading.end(nothing_said);
            assert!(!path.exists(), "{how}: the file is removed");
        }
    }

    #[test]
    fn a_waiting_rewrite_the_writer_has_not_taken_by_the_end_is_not_made() {
        let notes = Notes::default();
        let desk = Desk::default();
        let left = desk.put(Rewrite {
            text: text_at(1.0),
            write: Box::new(notes.write("waiting", || Ok(()))),
            retried: true,
        });
        assert!(left.is_none(), "no write has failed");
        desk.close();
        desk.write_all(Path::new("never-written"));
        assert!(notes.all().is_empty(), "the writer ends without it: {:?}", notes.all());
    }

    #[test]
    fn a_failed_write_is_said_once_at_the_next_rewrite_or_the_end() {
        let said = RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        let line = |path: &Path, why: &str| format!("gate: cannot write the ceiling reading {}: {why}", path.display());

        let reading = reading_of("said-at-a-rewrite");
        let path = reading.path.clone().expect("the reading has its file");
        let (first, first_began, let_first_go) = held();
        let failing = move || first().and(Err(io::Error::other("first")));
        reading.rewritten_by(Some(1.0), Notes::default().write("first", failing), say);
        first_began.recv_timeout(HANG_GUARD).expect("the first write begins");
        let (second, second_began, let_second_go) = held();
        reading.rewritten_by(Some(2.0), Notes::default().write("second", second), say);
        let_first_go.send(()).expect("the first write is still held");
        second_began
            .recv_timeout(HANG_GUARD)
            .expect("the second write begins once the first has failed");
        assert!(said.borrow().is_empty(), "nothing is said before the next rewrite");
        let (third, third_began) = begun(Err(io::Error::other("third")));
        reading.rewritten_by(Some(3.0), Notes::default().write("third", third), say);
        assert_eq!(*said.borrow(), [line(&path, "first")], "said at the next rewrite");
        let_second_go.send(()).expect("the second write is still held");
        third_began.recv_timeout(HANG_GUARD).expect("the third write begins");
        reading.end(say);
        assert_eq!(*said.borrow(), [line(&path, "first")], "a later failure says nothing");

        said.borrow_mut().clear();
        let reading = reading_of("said-at-the-end");
        let path = reading.path.clone().expect("the reading has its file");
        let (only, only_began) = begun(Err(io::Error::other("only")));
        reading.rewritten_by(Some(1.0), Notes::default().write("only", only), say);
        only_began.recv_timeout(HANG_GUARD).expect("the write begins");
        reading.end(say);
        assert_eq!(*said.borrow(), [line(&path, "only")], "said at the end");
    }

    #[test]
    fn a_first_write_that_failed_is_the_one_said() {
        let said = RefCell::new(Vec::new());
        let say = |line: &str| said.borrow_mut().push(line.to_owned());
        let file = crate::test_support::temp_dir().join(format!("gate-reading-{}-no-folder", std::process::id()));
        std::fs::write(&file, "").expect("the file can be made");

        // A file stands where the reading's folder would be, so the first write fails.
        let reading = CeilingReading::written(file.join("out.log.ceiling.json"), 60, say);
        assert_eq!(said.borrow().len(), 1, "said at once: {said:?}");
        let (later, later_began) = begun(Err(io::Error::other("later")));
        reading.rewritten_by(Some(1.0), Notes::default().write("later", later), say);
        later_began.recv_timeout(HANG_GUARD).expect("the later write begins");
        reading.end(say);
        std::fs::remove_file(&file).expect("the file can be removed");
        assert_eq!(said.borrow().len(), 1, "and never again: {said:?}");
    }

    #[test]
    fn a_reading_whose_writer_cannot_start_is_rewritten_on_the_caller_s_thread() {
        let reading = reading_of("no-writer");
        reading.writer.set(None).expect("no rewrite has started a writer");
        let (wrote, written) = channel();
        let noting = move |_: &Path, _: &str| wrote.send(std::thread::current().id()).map_err(io::Error::other);

        reading.rewritten_by(Some(1.0), noting, nothing_said);

        assert_eq!(written.try_recv(), Ok(std::thread::current().id()), "made before the rewrite returned");
        reading.end(nothing_said);
    }
}
