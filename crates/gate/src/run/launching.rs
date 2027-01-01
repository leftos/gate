//! Starting, streaming, watching and ending the command here.

use std::cell::RefCell;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use gate_wire::stamp::{self, Tag};

use gate_args::TestSeams;
use gate_state::{KernelObject, Verdict};
use gate_win32::{HiddenDesktop, Interrupt, Job, JobEvent, Launch, LaunchError, Running, Suspended};
use proc_table::Win32ProcessTable;

use crate::boxside::forward::{DRAIN, Forwarders, OutputBytes, Sink, Stamping};
use crate::console::Console;
use crate::escaped::{Reach, Recorded};
use crate::journal;
use crate::late::{Late, LateOf};
use crate::load::When;
use crate::log_writer::LogWriter;
use crate::programs::Programs;
use crate::slots::Takes;
use crate::stall_capture;
use crate::trace;
use crate::watch::{self, CeilingReading, Start, Watched, Watcher, Watching};

use super::ending::{Ender, Started, Stopper, end_leftovers, interrupted, kill, records_after};
use super::key_wait::Figures;
use super::program::Plan;
use super::{CONTROL_C_EXIT, Ended, NOT_STARTED, Outcome, Pass, Passing, Run, STOPPED, Streams, Timing, run_facts};

/// How long the run's end waits for the members of the command's job still running to end, so each gets its exit
/// line: the rest get a `left` line, but for those a kill took off the job, which are waited for until they end (the
/// job's hang guard bounds it).
const EVENTS_WAIT: Duration = Duration::from_secs(2);

/// Starts the thread that writes each of `events` to `writer` as a process line, until the job drops its sender, then
/// gives their tally by program.
fn spawn_consumer(writer: Arc<LogWriter>, events: Receiver<JobEvent>) -> io::Result<JoinHandle<Programs>> {
    thread::Builder::new().name("job-events".to_owned()).spawn(move || {
        let mut programs = Programs::default();
        for event in events {
            programs.add(&event);
            let mut line = event_line(event);
            line.push('\n');
            writer.command(line.as_bytes());
        }
        programs
    })
}

/// `event` as the log's process line: a spawn stamped at the process's kernel create time, an exit at its kernel exit
/// time when known, every other line now.
fn event_line(event: JobEvent) -> String {
    let (at, text) = match event {
        JobEvent::Spawned { pid, ppid, image, at } => (stamp::local(at), stamp::spawn_text(pid, ppid, image.as_deref())),
        JobEvent::Exited { pid, code, at, ran, cpu } => {
            let ended = code.map_or(stamp::Ended::Unknown, |code| stamp::Ended::Code(i64::from(code)));
            (at.map_or_else(stamp::now, stamp::local), stamp::exit_text(pid, ended, ran, cpu))
        }
        JobEvent::Missed { pid, why } => (stamp::now(), stamp::missed_text(pid, &why)),
        JobEvent::Left { pid } => (stamp::now(), stamp::left_text(pid)),
        JobEvent::Stopped { why } => (stamp::now(), stamp::stopped_text(&why)),
    };
    stamp::stamped(&at, Tag::Gat, &text)
}

/// The pid of the process that started this gate, as the system's process table names it.
fn gate_parent_pid() -> Option<u32> {
    let me = std::process::id();
    Win32ProcessTable
        .snapshot_without_command_lines()
        .into_iter()
        .find(|process| process.pid == me)
        .map(|process| process.parent_pid)
}

impl Run<'_> {
    /// Closes the log's writer ([`Run::close_log`]), then appends the notes held since, as the run's last lines.
    pub(super) fn finish_log(&mut self, console: &mut Console) {
        self.close_log(console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!("gate: cannot write to {}: {error}", self.log.path().display()));
        }
    }

    /// Opens the log's writer, writes the gate's own process line to it first, then attaches the console, which
    /// writes the notes it held and every later one; once a run. A log that cannot be opened is said, and the
    /// command then does not start ([`Run::command`]).
    pub(super) fn open_log(&mut self, console: &mut Console) {
        if self.writer.is_some() {
            return;
        }
        match LogWriter::open(self.log.path()) {
            Ok(writer) => {
                let root = stamp::root_text(self.gate.pid, gate_parent_pid());
                writer.gate_now(&[&root]);
                console.attach(&writer);
                self.writer = Some(writer);
            }
            Err(error) => console.err(&format!("gate: cannot open the log {}: {error}", self.log.path().display())),
        }
    }

    /// Detaches the console and closes the log's writer, so no handle to the log outlives the run's hold on it; a
    /// write to it that failed is said, held for [`Log::finish`](crate::log::Log::finish).
    pub(super) fn close_log(&mut self, console: &mut Console) {
        console.detach();
        if let Some(writer) = self.writer.take()
            && let Some(error) = writer.close()
        {
            console.err(&format!("gate: cannot write to {}: {error}", self.log.path().display()));
        }
    }

    /// Wires the command `suspended` to the log before it runs: the job's events to a consumer that writes them as
    /// process lines, and the command's two pipes to readers that write each line stamped and tagged as its stream's;
    /// what they read is counted in the bytes returned. What was started is kept in [`Run::streams`] even when a later
    /// part fails, so [`Run::end_streams`] ends it.
    fn start_streams(&mut self, job: &mut Job, suspended: &mut Suspended) -> Result<OutputBytes, String> {
        let writer = self.writer.clone().ok_or_else(|| "the log is not open".to_owned())?;
        let (stdout, stderr) = suspended
            .take_output()
            .ok_or_else(|| "the command's output pipes were not made".to_owned())?;
        let (events, received) = mpsc::channel();
        job.remember(Some(events))
            .map_err(|error| format!("cannot remember the processes of the command's job: {error}"))?;
        let consumer =
            spawn_consumer(Arc::clone(&writer), received).map_err(|error| format!("cannot start writing the job's process lines: {error}"))?;
        let streams = self.streams.insert(Streams { forwarders: None, consumer });
        let bytes = OutputBytes::default();
        let sink = Sink::Log {
            writer: &writer,
            bytes: &bytes,
        };
        let forwarders = Forwarders::start(stdout, stderr, Stamping::Tags(Tag::Out, Tag::Err), sink)
            .map_err(|error| format!("cannot start reading the command's output: {error}"))?;
        streams.forwarders = Some(forwarders);
        Ok(bytes)
    }

    /// Ends what writes the command's lines to the log, then seals it: the readers get [`DRAIN`] to reach the end of
    /// their pipes, longer while one is only behind; the job's members still running get [`EVENTS_WAIT`] to end, so
    /// their exit lines are written (`job`, `None` once the job is gone), and those a kill took off the job but which
    /// have not run their end yet are noted and waited for until they end; the consumer is joined, its tally by
    /// program kept in [`Run::programs`]. After the seal no line of the command and no process line reaches the log.
    /// Nothing is waited for twice.
    pub(super) fn end_streams(&mut self, job: Option<&Job>, console: &mut Console) {
        if let Some(Streams { forwarders, consumer }) = self.streams.take() {
            if let Some(forwarders) = forwarders
                && !forwarders.drain(DRAIN).all_ended
            {
                console.note(&format!(
                    "gate: the command's output readers did not finish within {} s; their last lines may be missing",
                    DRAIN.as_secs()
                ));
            }
            if let Some(job) = job {
                job.finish_events(EVENTS_WAIT, |pids| {
                    let pids: Vec<String> = pids.iter().map(u32::to_string).collect();
                    console.note(&format!(
                        "gate: waiting for {} ending process(es) of the command's job: {}",
                        pids.len(),
                        pids.join(", ")
                    ));
                });
            }
            match consumer.join() {
                Ok(programs) => self.programs = programs,
                Err(_) => console.err("gate: the thread writing the job's process lines failed"),
            }
        }
        if let Some(writer) = &self.writer {
            writer.seal();
        }
    }

    /// Starts the command in the gate's job and sees it to its end under `figures`; a `--desktop hidden` run's on a
    /// hidden desktop of its own, or not at all when that cannot be made, never on this gate's desktop. The gate keeps
    /// the desktop until the command's run is over, so a process the command starts late still finds it.
    pub(super) fn command(&mut self, plan: Plan, figures: Figures, console: &mut Console) -> Ended {
        let Plan { word, resolved, launch, .. } = plan;
        let launch = match launch {
            Ok(launch) => launch,
            Err(message) => return self.not_started(&word, resolved.as_deref(), &message, console),
        };
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return self.interrupted_before_start(console);
        }
        let hidden = self.request.desktop_hidden;
        let desktop = match hidden.then(|| hidden_desktop(&self.request.test_seams)).transpose() {
            Ok(desktop) => desktop,
            Err(error) => return self.gate_failed(&format!("cannot create the hidden desktop: {error}"), None, console),
        };
        let name = self.root.root.object_name(KernelObject::Job { gate_pid: self.gate.pid });
        let job = match command_job(&name, hidden, self.request.test_seams.job_breakaway) {
            Ok(job) => job,
            Err(error) => return self.gate_failed(&format!("cannot create the job {name}: {error}"), None, console),
        };
        // Written before the command starts, so the file its variable names is there from its first instruction, and
        // removed once its watch is over, however the run ended.
        let path = watch::ceiling_reading_path(self.log.path());
        let reading = CeilingReading::written(path, figures.ceiling, |line| console.err(line));
        let on = (&launch, desktop.as_ref());
        let ended = self.launched((word.as_str(), resolved.as_deref()), on, job, (figures, &reading), console);
        reading.end(|line| console.err(line));
        ended
    }

    /// Starts the command whose first word is `word`, found as `resolved`, by `launch` in `job`, on the hidden desktop
    /// `desktop` when there is one, and sees it to its end under `figures`, its ceiling reading `reading` rewritten at
    /// each sample.
    fn launched(
        &mut self,
        (word, resolved): (&str, Option<&str>),
        (launch, desktop): (&Launch, Option<&HiddenDesktop>),
        mut job: Job,
        (figures, reading): (Figures, &CeilingReading),
        console: &mut Console,
    ) -> Ended {
        let start = Start::now();
        let mut suspended = match suspended(launch, desktop, console) {
            Ok(suspended) => suspended,
            Err(LaunchError::CreateProcess { message, .. }) => return self.not_started(word, resolved, &message, console),
            Err(error) => return self.gate_failed(&error.to_string(), None, console),
        };
        // The job remembers every process put in it from the command on, so a kill still reaches what one that has
        // ended started outside it, and tells each one's coming and going to the log.
        let bytes = match self.start_streams(&mut job, &mut suspended) {
            Ok(bytes) => bytes,
            Err(problem) => {
                drop(suspended);
                self.end_streams(Some(&job), console);
                return self.gate_failed(&problem, None, console);
            }
        };
        match suspended.assign_and_resume(&job) {
            Ok(running) => self.watched(&job, &running, &start, &bytes, (figures, reading), console),
            Err(error) => {
                self.end_streams(Some(&job), console);
                self.gate_failed(&error.to_string(), None, console)
            }
        }
    }

    /// Says that a Ctrl+C came before the command started, which then never starts, and completes the log; the status
    /// is `STATUS_CONTROL_C_EXIT`, with no verdict.
    pub(super) fn interrupted_before_start(&mut self, console: &mut Console) -> Ended {
        console.err("gate: interrupted before the command started");
        self.log_owed_end_load(None, console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!("gate: could not write to {}: {error}", self.log.path().display()));
        }
        Ended {
            status: i64::from(CONTROL_C_EXIT.cast_signed()),
            facts: None,
        }
    }

    /// Watches the started command to its exit, a kill or a Ctrl+C, then reaches the verdict. Should the gate fail
    /// or panic first, the job is terminated, so the command does not outlive the run. The command runs under `figures`,
    /// its ceiling reading `reading` rewritten at each sample.
    fn watched(
        &mut self,
        job: &Job,
        running: &Running,
        start: &Start,
        output: &OutputBytes,
        (figures, reading): (Figures, &CeilingReading),
        console: &mut Console,
    ) -> Ended {
        // A copy of the run's own reference, so the stopper holds no borrow of the run while it is watched.
        let root = self.root;
        let recorded = RefCell::new(Recorded::default());
        let started = Started {
            job,
            running,
            recorded: Some(&recorded),
            output,
            figures,
        };
        let mut stopper = Stopper {
            ends: Ender {
                reach: Reach { job, root: &root.root },
                running,
            },
            recorded: &recorded,
            armed: true,
        };
        let ended = match self.watch(started, (&recorded, reading), start, console) {
            Ok((watched, timing)) => self.after_watch(watched, timing, started, console),
            Err(problem) => self.gate_failed(&problem, Some(started), console),
        };
        stopper.armed = false;
        ended
    }

    /// Watches the command until it exits, is killed or the console is interrupted; how it ended and how long it ran,
    /// with the cores it kept busy, else the gate's problem. The watch's samples write what they find outside the job to
    /// `recorded`. A heavy or light run a parent's slot covers watches that parent too, and takes a slot of its own kind
    /// into [`Run::late`] when the parent ends first ([`Late`]), its covered marker in hand. Each sample rewrites the
    /// ceiling reading `reading`.
    fn watch(
        &mut self,
        started: Started<'_>,
        (recorded, reading): (&RefCell<Recorded>, &CeilingReading),
        start: &Start,
        console: &mut Console,
    ) -> Result<(Watched, Timing), String> {
        let (nesting, host, arrived) = (self.nesting, self.host, self.arrived);
        let Figures { ceiling, usual } = started.figures;
        let covering = nesting.covering();
        let (taker, held, covered) = self.late_taker(covering.map(|parent| parent.pid), ceiling);
        let (root, gate, request) = (taker.root, taker.gate, taker.request);
        let late = match (covering, Takes::of(request.slot), covered) {
            (Some(parent), Takes::Pool(pool), Some(covered)) => {
                let of = LateOf {
                    parent: parent.clone(),
                    pool,
                    processors: host.processors,
                    arrived,
                    taker,
                    held,
                    covered,
                };
                Late::watch(of, console)
            }
            _ => None,
        };
        let watching = Watching {
            job: started.job,
            running: started.running,
            output: started.output.clone(),
            ceiling,
            usual,
            interrupt: host.interrupt,
            runs_as: nesting.runs_as(request.slot),
            root,
            gate,
            hands_on: covering,
            recorded,
            late,
            reading,
        };
        let mut watcher =
            Watcher::begin(request, watching, start, host.processors).map_err(|error| format!("cannot begin to watch the command: {error}"))?;
        let watched = watcher.until_end(console).map_err(|error| format!("cannot watch the command: {error}"))?;
        let timing = Timing {
            wall: start.started.elapsed(),
            adjusted: watcher.adjusted_seconds(),
            paused: watcher.paused_time(),
            cores: watcher.cores(),
            nested_took_slot: false,
        };
        let trace = watcher.trace();
        drop(watcher);
        self.trace = trace;
        Ok((watched, timing))
    }

    /// Ends the run as the watch ended it: a command that exited has what it left in its job ended but the gates there
    /// ([`end_leftovers`]), then its verdict, so a leftover's last output is in the log the verdict scans and a failure
    /// to end one is said before the verdict line; one killed as stalled, timed out or past the backstop has its
    /// diagnostics written to the log, its kill line said, its job terminated, a stalled one's stall capture written
    /// beside the log and said ([`stall_capture::save`]), the pointer to the diagnostics said, and the verdict of status
    /// 124; an interrupted one is given 5 s to end before its job is stopped, and has the verdict of its own status,
    /// neither scanned for markers. A gate failure after a command's own exit ends its job, not what it left
    /// running outside it.
    fn after_watch(&mut self, watched: Watched, timing: Timing, started: Started<'_>, console: &mut Console) -> Ended {
        let started = Started {
            recorded: records_after(&watched, started.recorded),
            ..started
        };
        let Started { job, running, recorded, .. } = started;
        match watched {
            Watched::Exited(code) => {
                end_leftovers(job, &self.root.root, &[], console);
                let exited = i64::from(code.cast_signed());
                self.ended(&Outcome { exited, timing, kill: None }, false, &[], started, console)
            }
            Watched::Killed {
                line,
                hint,
                processes,
                diagnostics,
                capture,
            } => {
                console.note_block(&diagnostics);
                console.err(&line);
                if let Some(hint) = hint {
                    console.err(hint);
                }
                kill(&self.ender(job, running), recorded, processes, console);
                if let Some(capture) = capture {
                    stall_capture::save(capture, self.log.path(), console);
                }
                console.err(&format!("gate: diagnostics written to {}", self.log.path().display()));
                let exited = i64::from(STOPPED);
                self.ended(
                    &Outcome {
                        exited,
                        timing,
                        kill: Some(&line),
                    },
                    true,
                    &diagnostics,
                    started,
                    console,
                )
            }
            Watched::Interrupted => {
                let exited = interrupted(&self.ender(job, running), recorded, console);
                self.ended(&Outcome { exited, timing, kill: None }, true, &[], started, console)
            }
        }
    }

    /// Reaches the verdict of `outcome`, its markers not scanned when `unscanned`, and the facts its release carries.
    /// `diagnostics` is the block a kill wrote to the log, whose lines the verdict's tail leaves out.
    fn ended(&mut self, outcome: &Outcome<'_>, unscanned: bool, diagnostics: &[String], started: Started<'_>, console: &mut Console) -> Ended {
        self.end_streams(Some(started.job), console);
        self.log_load(When::End, Some(started.job), console);
        let exited = self.check_commit(outcome.exited, console);
        let timing = self.without_nested_cores(outcome.timing, console);
        self.say_cpu(started.job, console);
        let passing = Passing {
            pass: Pass::Here(timing),
            ceiling: started.figures.ceiling,
            stale: &[],
        };
        match self.verdict(exited, Some(passing), unscanned, diagnostics, console) {
            Ok(status) => Ended {
                status,
                facts: Some(run_facts(timing, Verdict::of(outcome.kill, exited, status))),
            },
            Err(problem) => self.gate_failed(&problem, Some(started), console),
        }
    }

    /// Writes to the log alone, as its last lines before the verdict, the CPU by program and the CPU and processes of
    /// `job`, the ended command's, and puts the latter in the run's trace. The accounting is read once, so the log and the
    /// journal say the same; one that cannot be read leaves out the total line and the trace's figures.
    fn say_cpu(&mut self, job: &Job, console: &mut Console) {
        if let Some(line) = self.programs.text() {
            console.note(&line);
        }
        let Ok(accounting) = job.accounting() else {
            return;
        };
        self.trace.cpu_seconds = Some(trace::ticks_as_seconds(accounting.cpu()));
        self.trace.cpu_user_seconds = Some(trace::ticks_as_seconds(accounting.user));
        self.trace.cpu_system_seconds = Some(trace::ticks_as_seconds(accounting.system));
        self.trace.processes = Some(accounting.total_processes);
        console.note(&stamp::cpu_text(
            accounting.user_time(),
            accounting.system_time(),
            accounting.total_processes,
        ));
    }

    /// `timing` with its cores dropped when a gate under this run took a slot of its own during it, whose CPU the job
    /// counted as this run's ([`journal::nested_took_slot`]), or when the journal that tells cannot be read, which is
    /// noted in the log. A run whose cores are unknown reads nothing.
    fn without_nested_cores(&self, mut timing: Timing, console: &mut Console) -> Timing {
        if timing.cores.is_none() {
            return timing;
        }
        match journal::nested_took_slot(&self.root.path, self.gate.pid, self.gate.start) {
            Ok(false) => {}
            Ok(true) => {
                timing.nested_took_slot = true;
                timing.cores = None;
            }
            Err(error) => {
                console.note(&format!(
                    "gate: cannot tell whether a gate under this one took a slot of its own: {error}; its cores are unknown"
                ));
                timing.cores = None;
            }
        }
        timing
    }

    /// Says the start failure of `word`, found as `resolved`, with the system's `message`, and ends with status 127.
    fn not_started(&mut self, word: &str, resolved: Option<&str>, message: &str, console: &mut Console) -> Ended {
        let line = match resolved.filter(|resolved| *resolved != word) {
            Some(resolved) => format!("gate: could not start {word} ({resolved}): {message}"),
            None => format!("gate: could not start {word}: {message}"),
        };
        console.err(&line);
        self.log_owed_end_load(None, console);
        match self.verdict(NOT_STARTED, None, false, &[], console) {
            Ok(status) => Ended { status, facts: None },
            Err(problem) => self.gate_failed(&problem, None, console),
        }
    }
}

/// A new hidden desktop for a command that runs here, or the failure the `--test-hidden-desktop-fails` seam asks for.
fn hidden_desktop(seams: &TestSeams) -> io::Result<HiddenDesktop> {
    if seams.hidden_desktop_fails {
        return Err(io::Error::other("--test-hidden-desktop-fails makes the desktop fail (test seam only)"));
    }
    HiddenDesktop::create_fresh()
}

/// The command's job `name`. A `hidden` run's ends all it holds when this gate lets it go, however this gate ends:
/// nothing in it may live on, unseen, after its gate. A packaged app a descendant of the command starts runs outside the
/// job, as in any run. Any other run's ends nothing by itself, and allows breakaway only
/// for the `--test-job-breakaway` seam, `breakaway`.
fn command_job(name: &str, hidden: bool, breakaway: bool) -> io::Result<Job> {
    if hidden {
        Job::create_kill_on_close(name)
    } else if breakaway {
        Job::create_breakaway(name)
    } else {
        Job::create(name)
    }
}

/// The command of `launch`, created suspended on this gate's desktop, or on the hidden `desktop` when there is one,
/// whose name is said once the command exists.
fn suspended(launch: &Launch, desktop: Option<&HiddenDesktop>, console: &mut Console) -> Result<Suspended, LaunchError> {
    let Some(desktop) = desktop else {
        return launch.start_suspended();
    };
    let suspended = launch.start_suspended_on(desktop)?;
    console.err(&format!("gate: running here on the hidden desktop {}", desktop.name()));
    Ok(suspended)
}
