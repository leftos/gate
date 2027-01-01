//! The box's own ceiling on a routed run's command: the local gate's load-adjusted clock, counted on the builder's
//! machine from the command's start, with the local backstop of five ceilings of wall time behind it. The stall is the
//! client's, which watches the heartbeat, so the box never kills a command as stalled. A critical run's command, which
//! measures, is held to wall time instead: its timeout as given, and the end of its run's hold of the builder ([`Wall`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use gate_args::{BoxSeams, Slot};
use gate_watchdog::{Config, Kill, Sample, SystemTimes, Ticks, Watch};
use gate_win32::Job;
use gate_wire::slots::{Wall, limit_ended_line};

use crate::boxside::forward::OutputLock;
use crate::boxside::stamping;
use crate::boxside::stop::Ending;
use crate::console::Console;
use crate::remote::{BoxKill, adjusted_line, killed_line};
use crate::watch::CeilingReading;

/// How often the box samples its machine unless `--test-box-sample-ms` says otherwise: the local gate's period.
const SAMPLE_PERIOD: Duration = Duration::from_secs(5);
/// The status a run whose command the box killed ends with, as a local kill's.
pub(super) const KILLED: u32 = 124;
/// The sampler seam's failure.
const SAMPLER_FAIL: &str = "--test-box-sampler-fail makes every sample fail (test seam only)";

/// What the box's ceiling needs of the run: its ceiling in whole seconds, `None` for none; the PC's name for the
/// builder, empty when the payload gave none, and the command's words, both escaped for a line; and its nonce.
pub(super) struct Spec<'a> {
    pub(super) timeout: Option<u64>,
    /// What is left of the time a critical run may hold the builder; `None` for any other run.
    pub(super) hold_left: Option<Duration>,
    pub(super) host: String,
    pub(super) spoken: String,
    pub(super) nonce: &'a str,
}

/// The watch of one command under the box's ceiling: the pure watch, the job it reads, the lock its end lines take, and
/// when it samples next. While it watches it writes nothing and takes no output lock, so a client that takes no more
/// output cannot keep a look from finding the kill: a failure met meanwhile is kept, for [`Ceiling::say_failures`].
pub(super) struct Ceiling<'a> {
    watch: Watch,
    /// The end of a critical run's command, looked at before the watch's own.
    wall: Option<Wall>,
    job: &'a Job,
    lock: &'a OutputLock,
    started: Instant,
    period: Duration,
    next: Duration,
    sampler: Sampler,
    host: String,
    spoken: String,
    nonce: &'a str,
    /// The ceiling reading the command reads, rewritten after each sample; `None` when it is given none.
    reading: Option<&'a CeilingReading>,
    /// The lines of the failures met while watching, in order, not said yet.
    failures: Vec<String>,
}

/// Where a sample's system times come from.
enum Sampler {
    /// The machine's own times.
    Machine,
    /// None: every sample fails (`--test-box-sampler-fail`).
    Failing,
    /// Times made up so the machine is free by the seam's share (`--test-box-free-percent`).
    Synthetic(Synthetic),
}

/// System times made up sample by sample so others hold all of a machine of `cores` but `percent` of it, the command's
/// own CPU counted on top of theirs: the times last made, and the job's CPU and the watch's time they were made at.
struct Synthetic {
    percent: u64,
    cores: u64,
    times: SystemTimes,
    job_cpu: Ticks,
    at: Duration,
}

impl Synthetic {
    /// The times at `at`, the command's job at `job_cpu`.
    fn next(&mut self, at: Duration, job_cpu: Ticks) -> SystemTimes {
        let interval = u64::try_from(at.saturating_sub(self.at).as_nanos() / 100).unwrap_or(u64::MAX);
        let capacity = interval.saturating_mul(self.cores);
        let others = u64::try_from(u128::from(capacity) * u128::from(100 - self.percent) / 100).unwrap_or(u64::MAX);
        let busy = others.saturating_add(job_cpu.saturating_sub(self.job_cpu).0).min(capacity);
        let idle = capacity - busy;
        self.times = SystemTimes {
            idle: self.times.idle.saturating_add(idle),
            kernel: self.times.kernel.saturating_add(idle),
            user: self.times.user.saturating_add(busy),
        };
        self.job_cpu = job_cpu;
        self.at = at;
        self.times
    }
}

impl<'a> Ceiling<'a> {
    /// The watch of the command just started in `job`, beginning now, or `None` for a run with no ceiling; a critical run
    /// always has one ([`Wall`]). Its machine
    /// is every core of the builder at normal priority, as a heavy local gate's. A first read that fails is the
    /// sampler's failure, kept with an unreadable processor count's: from then on only the backstop is read. The command
    /// is already running, so nothing is said here and `lock`, which the end lines take, is not taken.
    pub(super) fn begin(spec: Spec<'a>, job: &'a Job, lock: &'a OutputLock, seams: &BoxSeams) -> Option<Ceiling<'a>> {
        let wall = spec.hold_left.map(|left| Wall::of(spec.timeout, left));
        let timeout = wall.map(Wall::seconds).or(spec.timeout)?;
        let mut failures = Vec::new();
        let processors = processors(&mut failures);
        let machine = crate::watch::machine(Slot::Heavy, processors);
        let config = Config {
            timeout,
            stall: Duration::MAX,
            stall_from_output: false,
            wsl: false,
        };
        let sampler = if seams.sampler_fail {
            Sampler::Failing
        } else if let Some(percent) = seams.free_percent {
            Sampler::Synthetic(Synthetic {
                percent: u64::from(percent.min(100)),
                cores: u64::from(machine.cores),
                times: SystemTimes { idle: 0, kernel: 0, user: 0 },
                job_cpu: Ticks(0),
                at: Duration::ZERO,
            })
        } else {
            Sampler::Machine
        };
        let started = Instant::now();
        let first = first_read(&sampler, job);
        let (system, job_cpu) = first
            .as_ref()
            .map_or((SystemTimes { idle: 0, kernel: 0, user: 0 }, Ticks(0)), |read| *read);
        let mut ceiling = Ceiling {
            watch: Watch::new(config, machine, system, job_cpu, None),
            wall,
            job,
            lock,
            started,
            period: seams.sample_ms.map_or(SAMPLE_PERIOD, Duration::from_millis),
            next: Duration::ZERO,
            sampler,
            host: spec.host,
            spoken: spec.spoken,
            nonce: spec.nonce,
            reading: None,
            failures,
        };
        if let Sampler::Synthetic(synthetic) = &mut ceiling.sampler {
            synthetic.job_cpu = job_cpu;
        }
        ceiling.next = ceiling.period;
        if let Err(error) = first {
            let line = ceiling.watch.sampler_failed(&error.to_string());
            ceiling.failures.push(line);
        }
        Some(ceiling)
    }

    /// This watch, rewriting the command's ceiling reading `reading` after each sample, when it has one. A first read
    /// that already failed rewrites it at once, its seconds `null`, rather than a period later; the command, already
    /// running, may read `0.0` before this write. A watch whose sampler reads writes nothing here, its reading already
    /// saying `0.0`. A write that failed is kept.
    pub(super) fn rewriting(mut self, reading: Option<&'a CeilingReading>) -> Self {
        self.reading = reading;
        // The command is already running and may hold the file, so the move is retried.
        if let Some(reading) = reading.filter(|_| self.watch.sampler_has_failed()) {
            reading.rewrite_retried(None, |line| self.failures.push(line.to_owned()));
        }
        self
    }

    /// One look while the command runs: a sample once its period has passed, then the kill that holds now, if any.
    pub(super) fn look(&mut self) -> Option<Kill> {
        let began = self.started.elapsed();
        if began >= self.next {
            self.next = began + self.period;
            self.take_sample(began);
        }
        let ran = self.started.elapsed();
        match self.wall {
            // The load-adjusted clock never runs ahead of the wall, so the watch has no earlier ceiling to find.
            Some(wall) => (ran >= wall.limit).then(|| Kill::TimedOut {
                timeout: wall.seconds(),
                wall: ran,
                free_percent: self.watch.free_percent(),
            }),
            None => self.watch.kill_check(ran),
        }
    }

    /// The watch is over, the command having exited or been found past a limit: the stretch since the last sample is
    /// counted, so the load-adjusted seconds stop here, whenever they are said.
    pub(super) fn closed(mut self) -> Self {
        self.watch.exited(self.started.elapsed());
        self
    }

    /// The command was killed for `kill`, its job ended as `ending` says and its readers drained: says, in one hold of
    /// the box's output lock, a note naming what was left when the job still holds processes or could not be ended,
    /// then, for a critical run whose hold of the builder ended it, the line saying so, then the kill line, a
    /// critical run's naming no load-adjusted time ([`Wall::kill_line`]), and the kill
    /// tag, as the run is a kill however its ending went, then the load-adjusted seconds.
    pub(super) fn killed(&self, kill: Kill, ending: &io::Result<Ending>, console: &mut Console) {
        let name = self.job.name();
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let tag = BoxKill::of(kill.is_backstop());
        let what = kill.note_word();
        match ending {
            Ok(ending) if ending.left == 0 => ending.say_late(name, console),
            Ok(ending) => {
                ending.say_late(name, console);
                stamping::err(
                    console,
                    &format!("gate: note: the box's {what} kill left {} process(es) running in job {name}", ending.left),
                );
            }
            Err(error) => stamping::err(console, &format!("gate: note: the box's {what} kill could not end job {name}: {error}")),
        }
        if self.wall.is_some_and(|wall| wall.of_hold) {
            stamping::err(console, &limit_ended_line());
        }
        let line = match (self.wall, kill) {
            (Some(wall), Kill::TimedOut { wall: ran, free_percent, .. }) => wall.kill_line(ran, free_percent, &self.spoken, &self.host),
            _ => kill.line_for(&self.spoken, &self.host),
        };
        stamping::err(console, &line);
        stamping::protocol(console, &killed_line(self.nonce, tag));
        if let Some(line) = self.adjusted() {
            stamping::protocol(console, &line);
        }
    }

    /// The command exited and its readers drained: says the failures kept ([`Ceiling::say_failures`]), then, when it is
    /// the run's own command (`for_the_run`), the load-adjusted seconds under the box's output lock, unless the sampler
    /// failed.
    pub(super) fn ended(&self, for_the_run: bool, console: &mut Console) {
        self.say_failures(console);
        if let Some(line) = self.adjusted().filter(|_| for_the_run) {
            let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            stamping::protocol(console, &line);
        }
    }

    /// Says the failures met while watching, in one hold of the box's output lock, so no other line lands between them:
    /// called once the command's job is ended and its readers drained, before its end's own lines.
    pub(super) fn say_failures(&self, console: &mut Console) {
        if self.failures.is_empty() {
            return;
        }
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        for line in &self.failures {
            stamping::err(console, line);
        }
    }

    /// The load-adjusted seconds the watch has counted, `None` once the sampler failed, its clock stopped there: read on
    /// the open watch at each sample, and on the closed one at the run's end.
    pub(super) fn adjusted_seconds(&self) -> Option<f64> {
        (!self.watch.sampler_has_failed()).then(|| self.watch.adjusted_seconds())
    }

    /// The line saying the load-adjusted seconds of the closed watch, `None` once the sampler failed.
    fn adjusted(&self) -> Option<String> {
        self.adjusted_seconds().map(|seconds| adjusted_line(self.nonce, seconds))
    }

    /// Takes the sample whose reads begin at `began`, or, once the sampler has failed, brings the watch's wall time up
    /// to it; a sample that fails is the sampler's failure, kept. The ceiling reading is then rewritten with the seconds
    /// the clock reached, `null` once the sampler has failed, a write that failed kept too.
    fn take_sample(&mut self, began: Duration) {
        self.sample_once(began);
        if let Some(reading) = self.reading {
            // Both figures of the reading come from the sample just taken.
            reading.rewrite(self.adjusted_seconds(), |line| self.failures.push(line.to_owned()));
        }
    }

    /// The pass of [`Ceiling::take_sample`] that moves the clock.
    fn sample_once(&mut self, began: Duration) {
        if self.watch.sampler_has_failed() {
            self.watch.wall_only(began, false);
            return;
        }
        match self.read(began) {
            Ok(sample) => self.watch.sample(&sample),
            Err(error) => {
                let line = self.watch.sampler_failed(&error.to_string());
                self.failures.push(line);
                self.watch.wall_only(began, false);
            }
        }
    }

    /// The sample whose reads begin at `began`: the job's CPU, then the system's times, stamped with the watch's time.
    fn read(&mut self, began: Duration) -> io::Result<Sample> {
        if matches!(self.sampler, Sampler::Failing) {
            return Err(io::Error::other(SAMPLER_FAIL));
        }
        let job_cpu = Ticks(self.job.accounting()?.cpu());
        let at = self.started.elapsed();
        let system = match &mut self.sampler {
            Sampler::Synthetic(synthetic) => synthetic.next(at, job_cpu),
            Sampler::Machine | Sampler::Failing => crate::watch::system_times()?,
        };
        Ok(Sample {
            began,
            at,
            system,
            job_cpu,
            output_size: 0,
            pids: BTreeSet::new(),
            paused: false,
            nested_gate: false,
            prek_waiting: false,
            escaped: BTreeMap::new(),
            vm_cpu: None,
            waiting: None,
        })
    }
}

/// The machine's logical processors; a count that cannot be read is taken as 1, its line added to `failures`.
fn processors(failures: &mut Vec<String>) -> usize {
    std::thread::available_parallelism().map_or_else(
        |error| {
            failures.push(format!("gate: cannot read the processor count: {error}; counting 1"));
            1
        },
        std::num::NonZero::get,
    )
}

/// The system's times and the job's CPU at the command's start, as `sampler` reads them.
fn first_read(sampler: &Sampler, job: &Job) -> io::Result<(SystemTimes, Ticks)> {
    match sampler {
        Sampler::Failing => Err(io::Error::other(SAMPLER_FAIL)),
        Sampler::Synthetic(synthetic) => Ok((synthetic.times, Ticks(job.accounting()?.cpu()))),
        Sampler::Machine => {
            let job_cpu = Ticks(job.accounting()?.cpu());
            Ok((crate::watch::system_times()?, job_cpu))
        }
    }
}
