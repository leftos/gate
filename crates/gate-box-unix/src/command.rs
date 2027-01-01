//! `gate-box box run`'s command: the payload's words started directly, with no shell, in the run's place, found along
//! the login shell's `PATH`, as the leader of a process group of its own that the bounded runner watches
//! ([`run_watched`]), both its streams forwarded line by line. The start marker is said first, but for a run a `box stop`
//! marked, whose command never starts; the interrupted-command
//! record `<Work>.command` is written just before the start and removed only once the command ended clean. How the
//! command ended is given back ([`CommandEnd`]); the status the run ends on is derived from it in one place,
//! [`crate::lines::command_status`].

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "macos")]
use std::ffi::c_int;
use std::fs;
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gate_args::is_godot_console;
use gate_watchdog::{Config, CpuSource, Kill, Machine, Pump, Sample, SystemTimes, Ticks};
use gate_wire::slots::{Wall, critical_left, limit_ended_line, limit_passed_line};
use gate_wire::stamp::Tag;
use gate_wire::{BoxKill, CpuUsed, GATE_FOLDER_MARK, adjusted_line, cpu_line, escaped, killed_line, started_line};

use crate::console::{Forwarding, GAT, LineSink, Output, Stamp, Stream};
use crate::cpu::{GroupCpu, LoadTotals, host_cpu_load};
use crate::files::{self, HeldLock};
use crate::lines::{Along, CommandEnd, Godot, command_environment, command_status, round_trip, write_failure};
use crate::load;
use crate::process::{EndedBy, Ending, Forward, GroupRecord, Halt, NotRan, Ran, Watch, is_still_there, run_watched};
use crate::process_lines::ProcessLines;
use crate::run::{group_record, stop_marked};
use crate::slots;

/// How long the command's group has, once asked to end with `SIGTERM`, before `SIGKILL`: the git steps' grace.
const END_GRACE: Duration = Duration::from_secs(2);
/// The failing sampler's failure, as the Windows box's seam says it.
const SAMPLER_FAIL: &str = "--test-box-sampler-fail makes every sample fail (test seam only)";
/// The line said when a leftover process still holds the command's output open once the command ended, as the Windows
/// box says it.
const LEFTOVER: &str = "gate: remote command's output is still held open by a leftover process; stopped reading";

/// What the command of a run is started with.
pub struct Launch<'a> {
    /// The payload's words: the program, found along the command's `PATH`, then its arguments.
    pub words: &'a [String],
    /// The folder the command runs in.
    pub place: &'a Path,
    /// The work folder, `<root>/work/<key>`, beside which the run's records are.
    pub work: &'a str,
    /// The run's job name, written to the records and given to the command.
    pub job: &'a str,
    /// The run's nonce, which the start marker and the build-server run id name.
    pub nonce: &'a str,
    /// The payload's `Env` pairs.
    pub env: &'a [(String, String)],
    /// The login shell's `PATH`, `None` to keep the box's own.
    pub login_path: Option<&'a str>,
    /// The run's own temp folder with a trailing `/`, the command's `TMPDIR`; `None` to keep the box's own.
    pub tmp: Option<&'a str>,
    /// The builder-wide `NuGet` scratch folder ([`crate::lines::Along::nuget_scratch`]); `None` to keep the box's own.
    pub nuget_scratch: Option<&'a str>,
    /// The run's Godot: the program a Godot console word starts ([`started_program`]) and the command's `GODOT_PATH`.
    pub godot: Godot<'a>,
    /// The run's Blender: the program of the install of its chosen version, which each of [`Launch::blender_names`]
    /// names; `Ok(None)` for a run that chose none; `Err` with the line of a chosen version that did not resolve, which
    /// ends the run before its command ([`run_command`]).
    pub blender: Result<Option<&'a str>, &'a str>,
    /// The names `EngineEnv` sets to the run's Blender program ([`crate::lines::Along::blender_names`]).
    pub blender_names: &'a [String],
    /// The work lock, held: no record is written or removed once it is lost.
    pub lock: &'a HeldLock,
    /// The run's ceiling in whole seconds, of load-adjusted time or for a critical run of wall time, `None` for none.
    pub timeout: Option<u64>,
    /// A critical run's hold of the builder, which ends its command too; `None` for any other run.
    pub hold: Option<Hold<'a>>,
    /// The PC's name for the builder, empty when the payload gave none.
    pub host: &'a str,
    /// How often the box's ceiling samples the command.
    pub sample: Duration,
    /// Where the box's ceiling reads the machine's load from.
    pub sampler: Sampler,
    /// The heartbeat, which watches the command's group while it runs; `None` when it could not start.
    pub pump: Option<&'a Pump>,
}

impl Launch<'_> {
    /// Whether the run's sampler is the failing seam's.
    pub(crate) fn sampler_fails(&self) -> bool {
        self.sampler == Sampler::Failing
    }

    /// The end of a critical run's command started now ([`Wall`]); `None` for any other run.
    fn wall(&self) -> Option<Wall> {
        self.hold.map(|hold| Wall::of(self.timeout, hold.left()))
    }
}

/// A critical run's hold of the whole builder.
#[derive(Clone, Copy, Debug)]
pub struct Hold<'a> {
    /// When it got the builder, in UTC, as its claim says.
    pub since: &'a str,
    /// How long it may hold it.
    pub limit: Duration,
    /// The Unix second its age is read at (`--test-box-now`); `None` for the box's clock.
    pub test_now: Option<u64>,
    /// The box's root, whose slot claims the run's load windows say.
    pub root: &'a str,
    /// How long each load window of the run measures.
    pub window: Duration,
}

impl Hold<'_> {
    /// What is left of it, on the clock its claim was stamped by.
    pub(crate) fn left(self) -> Duration {
        critical_left(self.since, slots::now(self.test_now), self.limit)
    }
}

/// Where the box's ceiling reads the machine's load from: the machine's own counters, or a test seam's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampler {
    /// The machine's own CPU-load counters.
    Machine,
    /// None: every read fails (`--test-box-sampler-fail`).
    Failing,
    /// Others hold all of the machine but this whole percent of it, the command's own CPU counted on top of theirs
    /// (`--test-box-free-percent`).
    FreePercent(u32),
}

/// The box's ceiling on the command, looked at on the runner's waiting thread every poll, without the output lock:
/// gate-watchdog's watch, begun when the command started, sampled every period from the machine's CPU load and the
/// CPU of the command's group, and asked for its kill on every look. A read that fails is the sampler's failure: from
/// then on the watch goes by wall time alone, so only the backstop, five ceilings of wall time, can fire. The kill it
/// decides and the line of its sampler's failure are kept for the run's end, as this thread writes nothing. The command
/// reads the ceiling from its reading ([`ceiling_record`]), written before it starts, rewritten after each sample and
/// removed once the runner is done with it; the line of the first failed rewrite is kept for the run's end too, unless
/// the first write's failure was said. A critical run's command, which measures, is held to wall time instead ([`Wall`]),
/// which its watch, read for the seconds alone, never comes before.
struct Ceiling {
    /// The ceiling in seconds and the path of the command's ceiling reading ([`ceiling_record`]), `None` for no
    /// ceiling.
    limit: Option<(u64, String)>,
    /// The end of a critical run's command, looked at in place of the watch's own.
    wall: Option<Wall>,
    sample: Duration,
    sampler: Sampler,
    /// Whether a failed write of the reading was said, so no later one is.
    reading_said: Cell<bool>,
    watching: RefCell<Option<Watching>>,
    kill: Cell<Option<Kill>>,
}

/// A begun watch: since when, when it samples next, what its samples read, and the line of its sampler's failure once
/// one failed; and the line of the first rewrite of the ceiling reading that failed once one did, unless one failed
/// before. The reading itself is the [`Ceiling`]'s ([`ReadingAt`]).
struct Watching {
    watch: gate_watchdog::Watch,
    started: Instant,
    next: Duration,
    reads: Reads,
    failed: Option<String>,
    reading_failed: Option<String>,
}

/// The command's ceiling reading as a sample rewrites it: its path, its ceiling in seconds, and whether a failed write
/// of it was said, so no later one is.
#[derive(Clone, Copy)]
struct ReadingAt<'a> {
    path: &'a str,
    ceiling: u64,
    said: &'a Cell<bool>,
}

/// What a sample reads: the command's group's CPU, and the system's times from where the run's [`Sampler`] says, the
/// machine's counters as running totals or the seam's made-up times.
struct Reads {
    sampler: Sampler,
    cpu: Arc<dyn CpuSource>,
    totals: LoadTotals,
    synthetic: Synthetic,
}

impl Reads {
    /// The group's CPU, the time on `started`'s clock just after it was read, and the system's times; why not when one
    /// cannot be read, and before any read for the failing seam.
    fn read(&mut self, started: Instant) -> Result<(Ticks, Duration, SystemTimes), String> {
        let machine = match self.sampler {
            Sampler::Failing => return Err(SAMPLER_FAIL.to_owned()),
            Sampler::Machine => true,
            Sampler::FreePercent(_) => false,
        };
        let job_cpu = Ticks(self.cpu.job_reading()?.cpu_ticks);
        let at = started.elapsed();
        let system = if machine {
            self.totals.add(host_cpu_load()?)
        } else {
            self.synthetic.next(at, job_cpu)
        };
        Ok((job_cpu, at, system))
    }
}

/// System times made up sample by sample so others hold all of a machine of `cores` but `percent` of it, the command's
/// own CPU counted on top of theirs: the times last made, and the group's CPU and the watch's time they were made at.
struct Synthetic {
    percent: u64,
    cores: u64,
    times: SystemTimes,
    job_cpu: Ticks,
    at: Duration,
}

impl Synthetic {
    /// The times at `at`, the command's group at `job_cpu`.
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

/// What the run's end lines say of its command. The ceiling leaves the kill it decided, a critical run's wall-time end,
/// the lines of its sampler's failure and of the first failed rewrite of its reading, in that order, and the load-adjusted
/// seconds of its closed watch, `None` for no ceiling or once the sampler failed.
#[derive(Default)]
struct Verdict {
    kill: Option<Kill>,
    /// The end of a critical run's command.
    wall: Option<Wall>,
    failed: Vec<String>,
    adjusted: Option<f64>,
    /// What the run's command used, which its process lines know ([`ProcessLines::cpu`]), not the ceiling, said only of a
    /// command that exited by itself; `None` for a cross build.
    cpu: Option<CpuUsed>,
}

impl Ceiling {
    /// The ceiling of `timeout` seconds, `None` for none, sampled every `sample` from `sampler`, its reading beside the
    /// work folder `work` ([`ceiling_record`]); not begun, its reading not written.
    fn new(timeout: Option<u64>, sample: Duration, sampler: Sampler, work: &str) -> Ceiling {
        Ceiling {
            limit: timeout.map(|timeout| (timeout, ceiling_record(work))),
            wall: None,
            sample,
            sampler,
            reading_said: Cell::new(false),
            watching: RefCell::new(None),
            kill: Cell::new(None),
        }
    }

    /// This ceiling with the end `wall` of a critical run's command, `None` for any other run's.
    fn walled(self, wall: Option<Wall>) -> Ceiling {
        Ceiling { wall, ..self }
    }

    /// Writes the command's reading before it starts, no seconds counted yet; nothing for no ceiling. A write that
    /// fails is said, and the command starts all the same.
    fn reading_written<S: LineSink>(&self, output: &Output<S>) {
        let Some((timeout, path)) = &self.limit else {
            return;
        };
        if let Err(line) = reading_replaced(path, *timeout, Some(0.0)) {
            self.reading_said.set(true);
            // A client gone meanwhile has no one left to tell; the run goes on.
            let _ = output.say(Stream::Err, GAT, &line);
        }
    }

    /// Removes the command's reading once the runner is done with it, however the command ended; nothing for no
    /// ceiling. A removal that fails is said and changes nothing else. This run's work lock is held for the whole
    /// command, so no other run's reading can be at the name.
    fn reading_removed<S: LineSink>(&self, output: &Output<S>) {
        let Some((_, path)) = &self.limit else {
            return;
        };
        if let Err(error) = files::remove_if_there(Path::new(path)) {
            let line = format!(
                "gate: cannot remove the ceiling reading {}: {}",
                escaped(path),
                escaped(&error.to_string())
            );
            let _ = output.say(Stream::Err, GAT, &line);
        }
    }

    /// Begins the watch now, the command started, on every core of the builder, with a first read of `cpu`, the
    /// command's group's CPU, and of the machine's times; nothing for a run with no ceiling, which a critical run
    /// always has. A first read that fails is the sampler's failure, its line kept, and its reading rewritten at once from the watch's state.
    fn begin(&self, cpu: Arc<dyn CpuSource>) {
        let given = self.limit.as_ref().map(|(timeout, _)| *timeout);
        let Some(timeout) = self.wall.map(Wall::seconds).or(given) else {
            return;
        };
        let cores = thread::available_parallelism().map_or(1, |cores| u32::try_from(cores.get()).unwrap_or(u32::MAX));
        let config = Config {
            timeout,
            stall: Duration::MAX,
            stall_from_output: false,
            wsl: false,
        };
        let none = SystemTimes { idle: 0, kernel: 0, user: 0 };
        let percent = match self.sampler {
            Sampler::FreePercent(percent) => percent.min(100),
            Sampler::Machine | Sampler::Failing => 100,
        };
        let mut reads = Reads {
            sampler: self.sampler,
            cpu,
            totals: LoadTotals::default(),
            synthetic: Synthetic {
                percent: u64::from(percent),
                cores: u64::from(cores),
                times: none,
                job_cpu: Ticks(0),
                at: Duration::ZERO,
            },
        };
        let started = Instant::now();
        let first = reads.read(started);
        let (job_cpu, system) = first.as_ref().map_or((Ticks(0), none), |&(job_cpu, _, system)| (job_cpu, system));
        let mut watch = gate_watchdog::Watch::new(config, Machine::new(cores, cores, false), system, job_cpu, None);
        let failed = first.err().map(|why| watch.sampler_failed(&why));
        let mut watching = Watching {
            watch,
            started,
            next: self.sample,
            reads,
            failed,
            reading_failed: None,
        };
        // A first read that failed has the reading say so at once, its seconds `null`, rather than a period later; a
        // sampler that reads leaves the `0.0` written before the start.
        if watching.watch.sampler_has_failed() {
            watching.reading_rewritten(self.reading_at());
        }
        *self.watching.borrow_mut() = Some(watching);
    }

    /// The path of the command's reading, the one its variable names; `None` for no ceiling.
    fn reading_path(&self) -> Option<&str> {
        self.limit.as_ref().map(|(_, path)| path.as_str())
    }

    /// The command's reading as a sample rewrites it; `None` for no ceiling.
    fn reading_at(&self) -> Option<ReadingAt<'_>> {
        self.limit.as_ref().map(|(ceiling, path)| ReadingAt {
            path,
            ceiling: *ceiling,
            said: &self.reading_said,
        })
    }

    /// One look: a sample once its period has passed, then the kill that holds now, kept and given as the halt that
    /// ends the group; `None` before the watch began, for no ceiling, and while no kill holds.
    fn check(&self) -> Option<Halt> {
        let mut watching = self.watching.borrow_mut();
        let watching = watching.as_mut()?;
        let began = watching.started.elapsed();
        if began >= watching.next {
            watching.next = began + self.sample;
            watching.take_sample(began, self.reading_at());
        }
        let ran = watching.started.elapsed();
        let kill = match self.wall {
            Some(wall) if ran < wall.limit => return None,
            Some(wall) => Kill::TimedOut {
                timeout: wall.seconds(),
                wall: ran,
                free_percent: watching.watch.free_percent(),
            },
            None => watching.watch.kill_check(ran)?,
        };
        self.kill.set(Some(kill));
        Some(Halt(kill.note_word().to_owned()))
    }

    /// The watch is over, the runner having stopped watching the leader: the stretch since the last sample is counted,
    /// so the load-adjusted seconds stop here.
    fn close(&self) {
        if let Some(watching) = self.watching.borrow_mut().as_mut() {
            let now = watching.started.elapsed();
            watching.watch.exited(now);
        }
    }

    /// What the run's end lines say of the ceiling.
    fn verdict(&self) -> Verdict {
        let watching = self.watching.borrow();
        let watching = watching.as_ref();
        Verdict {
            kill: self.kill.get(),
            wall: self.wall,
            failed: watching
                .into_iter()
                .flat_map(|watching| watching.failed.iter().chain(&watching.reading_failed).cloned())
                .collect(),
            adjusted: watching
                .filter(|watching| !watching.watch.sampler_has_failed())
                .map(|watching| watching.watch.adjusted_seconds()),
            cpu: None,
        }
    }
}

impl Watching {
    /// Takes the sample whose reads begin at `began`, or, once the sampler has failed, brings the watch's wall time up
    /// to it; a sample that fails is the sampler's failure, its line kept. The command's `reading` is then rewritten
    /// with the seconds the clock reached, `null` once the sampler has failed; the line of the run's first failed write
    /// is kept.
    fn take_sample(&mut self, began: Duration, reading: Option<ReadingAt<'_>>) {
        self.sample_once(began);
        self.reading_rewritten(reading);
    }

    /// Rewrites `reading`, when there is one, with the seconds the clock has reached, `null` once the sampler has
    /// failed; the line of the run's first failed write is kept.
    fn reading_rewritten(&mut self, reading: Option<ReadingAt<'_>>) {
        let Some(ReadingAt { path, ceiling, said }) = reading else {
            return;
        };
        // Both figures of the reading come from the watch's state now: the sample just taken, or the failed first read
        // at begin.
        let adjusted = (!self.watch.sampler_has_failed()).then(|| self.watch.adjusted_seconds());
        if let Err(line) = reading_replaced(path, ceiling, adjusted)
            && !said.replace(true)
        {
            self.reading_failed = Some(line);
        }
    }

    /// The pass of [`Watching::take_sample`] that moves the clock.
    fn sample_once(&mut self, began: Duration) {
        if self.watch.sampler_has_failed() {
            self.watch.wall_only(began, false);
            return;
        }
        match self.read(began) {
            Ok(sample) => self.watch.sample(&sample),
            Err(why) => {
                self.failed = Some(self.watch.sampler_failed(&why));
                self.watch.wall_only(began, false);
            }
        }
    }

    /// The sample whose reads begin at `began`: the group's CPU, then the system's times, stamped with the watch's time.
    fn read(&mut self, began: Duration) -> Result<Sample, String> {
        let (job_cpu, at, system) = self.reads.read(self.started)?;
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

/// The interrupted-command record of the work folder `work`: `<work>.command`.
#[must_use]
pub fn command_record(work: &str) -> String {
    format!("{work}.command")
}

/// The ran record of the work folder `work`, `<work>.ran`: the UTC start of the first command started in the folder
/// since it was laid out, written once it started and removed when a run clears the folder for another layout or a
/// tree in it is made anew ([`ran_removed`]). The preflight says the folder new unless a plain file is there, so a
/// folder `inputs` laid out for a run that never came stays new until a command starts in it.
#[must_use]
pub fn ran_record(work: &str) -> String {
    format!("{work}.ran")
}

/// The ceiling reading of the work folder `work`, `<work>.ceiling`, beside it as the Windows box's: the file a command
/// under the box's ceiling reads its ceiling and load-adjusted seconds from ([`gate_wire::CEILING_FILE_VARIABLE`]),
/// written before the command starts, rewritten at each sample and removed when its ceiling clock ends.
#[must_use]
pub fn ceiling_record(work: &str) -> String {
    format!("{work}.ceiling")
}

/// Puts the reading of a ceiling of `ceiling` seconds with `adjusted` load-adjusted seconds counted, `None` once the
/// sampler has failed, at `path` ([`gate_wire::ceiling_reading_text`]), so a reader sees a whole text; nothing is synced
/// to the disk ([`files::replace_unsynced`]), as the reading is short-lived and a sync would hold up the thread that
/// makes the kill check. The line that says a write that failed.
fn reading_replaced(path: &str, ceiling: u64, adjusted: Option<f64>) -> Result<(), String> {
    files::replace_unsynced(Path::new(path), gate_wire::ceiling_reading_text(ceiling, adjusted).as_bytes()).map_err(|error| {
        format!(
            "gate: cannot write the ceiling reading {}: {}",
            escaped(path),
            escaped(&error.to_string())
        )
    })
}

/// Whether a plain file is at the ran record of the work folder `work` ([`ran_record`]), looked at as itself: a folder,
/// a link or a name that cannot be looked at is no record.
#[must_use]
pub fn has_run(work: &str) -> bool {
    fs::symlink_metadata(ran_record(work)).is_ok_and(|metadata| metadata.is_file())
}

/// Removes whatever is at the ran record of the work folder `work` ([`ran_record`]) as itself, as the Windows box
/// removes one: a folder with all it holds, anything else, a link included, never followed; nothing when nothing is
/// there.
///
/// # Errors
///
/// The look or the removal.
pub fn ran_removed(work: &str) -> io::Result<()> {
    let record = ran_record(work);
    match fs::symlink_metadata(&record) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&record),
        Ok(_) => files::remove_if_there(Path::new(&record)),
    }
}

/// Runs the run's command as `launch` says, saying its lines through `output`, and gives how it ended, whose status
/// ([`crate::lines::command_status`]) the run ends on: a command that exits 127 itself is [`CommandEnd::Exited`], one
/// that never started [`CommandEnd::NotStarted`], both status 127.
///
/// A run a `box stop` marked says the line of a command stopped before it started and ends [`CommandEnd::Failed`],
/// nothing else said or written ([`stopped_already`]); one marked later, before the program runs, says that line after
/// the start marker and leaves no record.
///
/// A critical run whose hold of the builder is over by now ends [`CommandEnd::Failed`] the same way, its line said
/// ([`hold_passed`]).
///
/// The start marker is said first otherwise; the client is probed, and a run whose chosen Blender did not resolve
/// ([`Launch::blender`]) says that line and ends [`CommandEnd::NotStarted`], nothing written; the interrupted-command record written
/// (`{UTC start} {job}`, [`files::replace_plain`]), and the client probed again, so a client gone at either probe
/// ends the run as [`CommandEnd::Gone`] and nothing started; then the command runs ([`run_watched`]) with standard input
/// null, its group written to `<work>.pgid` from the child, ended `SIGTERM` first on a gone client. The record is kept
/// unless the command exited of itself, the client still there and no leftover holding its output; it is removed for a
/// command that never started, for one whose setup failed and for one the stop marker refused, no program reached.
/// Every removal looks first that the work lock is still held. Once the command started, its ran record is written unless
/// a plain file is there already
/// ([`ran_record`]), the command left to run on a failure, which is said once it has ended.
///
/// Once the command's readers start, the heartbeat watches its group's CPU ([`GroupCpu`]) and the box's ceiling begins
/// ([`Ceiling`]), reading the same source; the heartbeat stops watching, and the ceiling's clock stops, once the runner
/// stops watching the leader, before the group is ended. A command the ceiling ends is [`CommandEnd::Killed`] after
/// the kill line, the kill tag and its load-adjusted seconds, its records kept
/// ([`killed`]); a command that exited or was ended by a signal is followed by its load-adjusted seconds ([`ended`]).
pub fn run_command<S: LineSink + 'static>(launch: &Launch<'_>, output: &Arc<Output<S>>) -> CommandEnd {
    let beat = Beat {
        cpu_of: &|group| Arc::new(GroupCpu::new(group)) as Arc<dyn CpuSource>,
        unwatched: &|| {},
    };
    run_with(launch, output, &beat)
}

/// How [`run_with`] has the heartbeat watch the command.
struct Beat<'a> {
    /// The CPU source of the command's group.
    cpu_of: &'a dyn Fn(i32) -> Arc<dyn CpuSource>,
    /// Called once the heartbeat stopped watching the group, in the runner's leader-exit hook.
    unwatched: &'a dyn Fn(),
}

/// [`run_command`], the heartbeat watching the command as `beat` says.
fn run_with<S: LineSink + 'static>(launch: &Launch<'_>, output: &Arc<Output<S>>, beat: &Beat<'_>) -> CommandEnd {
    let Some((program, rest)) = launch.words.split_first() else {
        let _ = output.say(Stream::Err, GAT, &failed_line("the run has no command"));
        return CommandEnd::Failed;
    };
    let measured = load::started(launch, output);
    if hold_passed(launch, output) || stopped_already(launch, output) {
        return CommandEnd::Failed;
    }
    // A client that has gone has no one left to tell; the probe below ends the run.
    let _ = output.say(Stream::Err, Stamp::Bare, &started_line(launch.nonce));
    if output.client_gone_probe() {
        return CommandEnd::Gone;
    }
    // A chosen Blender that did not resolve starts nothing, as a program that is not there does.
    if let Err(line) = launch.blender {
        let _ = output.say(Stream::Err, GAT, line);
        return CommandEnd::NotStarted;
    }
    let record = command_record(launch.work);
    if let Err(failure) = files::replace_plain(Path::new(&record), record_text(launch.job).as_bytes()) {
        // The plain write failure, for an unsynced record too: it is removed below.
        let (files::ReplaceFailure::NotWritten(error) | files::ReplaceFailure::Unsynced(error)) = &failure;
        let _ = output.say(Stream::Err, GAT, &write_failure(&record, &error.to_string()));
        // A record put in place but not synced is still at the name: the command never ran.
        removed_if_held(&record, launch.lock, output);
        return CommandEnd::Failed;
    }
    if output.client_gone_probe() {
        removed_if_held(&record, launch.lock, output);
        return CommandEnd::Gone;
    }
    let group = GroupRecord::new(PathBuf::from(group_record(launch.work)), launch.job, launch.lock).stoppable(launch.work, launch.job);
    let forwarding: Arc<dyn Forwarding> = Arc::clone(output) as Arc<dyn Forwarding>;
    let processes = ProcessLines::new(Arc::clone(&forwarding));
    let ceiling = Ceiling::new(launch.timeout, launch.sample, launch.sampler, launch.work).walled(launch.wall());
    let ran = ran_record(launch.work);
    let unwritten = Cell::new(None);
    let started = |group: i32| {
        let cpu = (beat.cpu_of)(group);
        ceiling.begin(Arc::clone(&cpu));
        if let Some(pump) = launch.pump {
            pump.watch(cpu);
        }
        // Written once: a folder that has run keeps its record, so a warm folder's runs cost no write.
        if !has_run(launch.work) {
            unwritten.set(ran_written(&ran));
        }
    };
    let leader_exited = || {
        ceiling.close();
        if let Some(pump) = launch.pump {
            pump.unwatch();
        }
        (beat.unwatched)();
    };
    let check = || ceiling.check();
    let watch = Watch {
        cap: 0,
        deadline: None,
        ending: Ending::TermThenKill(END_GRACE),
        output: Some(forwarding),
        forward: Forward::Both(Stamp::Now(Tag::Out), Stamp::Now(Tag::Err)),
        ends_on_gone: true,
        record: Some(&group),
        check: Some(&check),
        on_started: Some(&started),
        on_leader_exit: Some(&leader_exited),
        processes: Some(&processes),
    };
    // Written before the command starts, so the file its variable names is there from its first instruction.
    ceiling.reading_written(output);
    let ran = match started_program(launch.godot, program) {
        Ok(program) => {
            processes.root();
            let ran = run_watched(command_of(launch, program, rest, ceiling.reading_path()), &watch);
            processes.finish();
            ran
        }
        Err(error) => Err(NotRan::Start(error)),
    };
    unwritten_said(output, unwritten.take());
    ceiling.reading_removed(output);
    let verdict = Verdict {
        cpu: processes.cpu(),
        ..ceiling.verdict()
    };
    let end = ended(launch, &record, ran, &verdict, output);
    load::ended(measured, launch, end, output);
    end
}

/// Whether the hold of the builder of the critical run `launch` is of is over before its command starts, its line said
/// ([`limit_passed_line`]); never for any other run.
fn hold_passed<S: LineSink>(launch: &Launch<'_>, output: &Output<S>) -> bool {
    let passed = launch.hold.is_some_and(|hold| hold.left().is_zero());
    if passed {
        // A client that has gone has no one left to tell; the run's own next look finds it gone.
        let _ = output.say(Stream::Err, GAT, &limit_passed_line());
    }
    passed
}

/// Whether a `box stop` marked the run `launch` is of before its command started, its line said ([`stopped_line`]). A
/// marker that cannot be read is said and counts as none, so the command starts.
fn stopped_already<S: LineSink>(launch: &Launch<'_>, output: &Output<S>) -> bool {
    let (stopped, line) = match stop_marked(launch.work, launch.job) {
        Ok(false) => return false,
        Ok(true) => (true, stopped_line(launch.job)),
        Err(error) => {
            let job = launch.job;
            let line = format!("gate: remote cannot read the stop signal of job {job}: {error}; starting the command");
            (false, line)
        }
    };
    // A client that has gone has no one left to tell; the run's own next look finds it gone.
    let _ = output.say(Stream::Err, GAT, &line);
    stopped
}

/// How a run's cross build ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrossEnd {
    /// It exited 0, after this long.
    Passed(Duration),
    /// It exited with this other code of its own, 143 included.
    Failed(u8),
    /// A signal the box did not send ended it, a `box stop`'s `SIGTERM` among them, or it could not be started, a
    /// `box stop` having marked the run among the reasons, or the
    /// box could not see it to its end: the status a command that ended so gives ([`command_status`]).
    Ended(u8),
    /// The box killed it for its ceiling or its backstop, its kill line and tag said ([`killed`]).
    Killed,
    /// Its client is gone.
    Gone,
}

/// Runs a passing command's cross build, `words`, as `launch` started the command: in its place, with its
/// environment, its group written to `<work>.pgid` from the child so `box stop` ends it, its streams forwarded as the
/// command's, ended `SIGTERM` first on a gone client; under a ceiling of its own of the payload's `Timeout`
/// ([`Ceiling`]), a critical run's within what is left of its hold of the builder and not started once that is over
/// ([`hold_passed`]), and watched by the heartbeat while it runs. No interrupted-command record, kill tag or load-adjusted
/// line is said or written for it: the run's are the command's. Its own start line is the caller's
/// ([`gate_wire::CROSS_STEP_START`]), said before this is called.
pub fn run_cross<S: LineSink + 'static>(launch: &Launch<'_>, words: &[String], output: &Arc<Output<S>>) -> CrossEnd {
    let Some((program, rest)) = words.split_first() else {
        return CrossEnd::Ended(command_status(CommandEnd::NotStarted));
    };
    if hold_passed(launch, output) {
        return CrossEnd::Ended(command_status(CommandEnd::Failed));
    }
    let group = GroupRecord::new(PathBuf::from(group_record(launch.work)), launch.job, launch.lock).stoppable(launch.work, launch.job);
    let ceiling = Ceiling::new(launch.timeout, launch.sample, launch.sampler, launch.work).walled(launch.wall());
    let started = |group: i32| {
        let cpu: Arc<dyn CpuSource> = Arc::new(GroupCpu::new(group));
        ceiling.begin(Arc::clone(&cpu));
        if let Some(pump) = launch.pump {
            pump.watch(cpu);
        }
    };
    let leader_exited = || {
        ceiling.close();
        if let Some(pump) = launch.pump {
            pump.unwatch();
        }
    };
    let check = || ceiling.check();
    let watch = Watch {
        cap: 0,
        deadline: None,
        ending: Ending::TermThenKill(END_GRACE),
        output: Some(Arc::clone(output) as Arc<dyn Forwarding>),
        forward: Forward::Both(Stamp::Now(Tag::Out), Stamp::Now(Tag::Err)),
        ends_on_gone: true,
        record: Some(&group),
        check: Some(&check),
        on_started: Some(&started),
        on_leader_exit: Some(&leader_exited),
        processes: None,
    };
    // The command's reading was removed when it ended: the cross build's is its own, at the same name.
    ceiling.reading_written(output);
    let began = Instant::now();
    let ran = run_watched(command_of(launch, program, rest, ceiling.reading_path()), &watch);
    let took = began.elapsed();
    ceiling.reading_removed(output);
    cross_of(cross_end(launch, program, ran, &ceiling.verdict(), output), took)
}

/// How a cross build that ended as `end` after `took` ends the run: its exit of 0 passed; its own other exit failed,
/// keeping the command's status; the box's kill as the box's kill of the command; a signal, a failed start or the
/// box's own failure ended it otherwise; gone with its client.
fn cross_of(end: CommandEnd, took: Duration) -> CrossEnd {
    match end {
        CommandEnd::Exited(0) => CrossEnd::Passed(took),
        CommandEnd::Exited(_) => CrossEnd::Failed(command_status(end)),
        CommandEnd::Killed(_) => CrossEnd::Killed,
        CommandEnd::Gone | CommandEnd::Cut => CrossEnd::Gone,
        CommandEnd::Signalled(_) | CommandEnd::NotStarted | CommandEnd::Failed => CrossEnd::Ended(command_status(end)),
    }
}

/// How the cross build of `program`, run as `launch` started the command, that ran as `ran` ended, the ceiling's
/// `verdict` on it: gone once the client is; the box's kill said as the box's kill of the command is ([`killed`]),
/// naming the command; else the line of its ceiling's sampler's failure said when there is one, then the line of a
/// leftover still holding its output open when one did, then the line of a start that failed or of the box's own
/// failure.
fn cross_end<S: LineSink>(launch: &Launch<'_>, program: &str, ran: Result<Ran, NotRan>, verdict: &Verdict, output: &Output<S>) -> CommandEnd {
    if output.client_gone() {
        return CommandEnd::Gone;
    }
    let failed = verdict.failed.iter().map(|line| (GAT, line.clone()));
    match (verdict.kill, ran) {
        (Some(kill), ran) => killed(launch, kill, ran, verdict, output),
        (None, Ok(ran)) => {
            let lines: Vec<(Stamp, String)> = failed.chain(leftover_line(ran.leftover)).collect();
            said_together(output, &lines);
            end_of(&ran, false)
        }
        (None, Err(NotRan::Start(error))) => {
            let line = format!("gate: remote could not start {}: {}", escaped(program), escaped(&error.to_string()));
            said_together(output, &failed.chain([(GAT, line)]).collect::<Vec<_>>());
            CommandEnd::NotStarted
        }
        (None, Err(not)) => {
            said_together(output, &failed.chain([(GAT, failed_line(&unran(not)))]).collect::<Vec<_>>());
            CommandEnd::Failed
        }
    }
}

/// The program the command's first word `word` starts for a run whose Godot is `godot`: for a Godot console word
/// ([`is_godot_console`]) of a run with a chosen version, the install of that version and nothing else, failing to
/// start as a program that is not there does when there is none, never looked for along the `PATH`; any other word,
/// and every word of a run with no chosen version, as written.
///
/// # Errors
///
/// `ENOENT` for a Godot console word whose run's version has no install.
fn started_program<'a>(godot: Godot<'a>, word: &'a str) -> io::Result<&'a str> {
    match godot {
        Godot::Installed(program) if is_godot_console(word) => Ok(program),
        Godot::Missing if is_godot_console(word) => Err(io::Error::from_raw_os_error(libc::ENOENT)),
        Godot::Unchosen | Godot::Installed(_) | Godot::Missing => Ok(word),
    }
}

/// How the run's command, `launch`'s words, ended, having run as `ran`, its record `record` removed when the command
/// ended clean, never started, failed its setup, or was refused by the run's stop marker, and the line of a start that
/// failed or of the box's own failure said, after the line of the ceiling's sampler's failure when `verdict` holds one; a
/// command that ran is followed by
/// the ceiling's end lines ([`said_end_lines`]). For a command the box killed, what [`killed`] gives. A client gone
/// once the runner failed is [`CommandEnd::Gone`], never cut: the group may still be there or the lock lost, so
/// nothing is packed; only a command that ran to an end is cut ([`end_of`]).
fn ended<S: LineSink>(launch: &Launch<'_>, record: &str, ran: Result<Ran, NotRan>, verdict: &Verdict, output: &Output<S>) -> CommandEnd {
    if let Some(kill) = verdict.kill {
        return killed(launch, kill, ran, verdict, output);
    }
    let ran = match ran {
        Ok(ran) => ran,
        Err(NotRan::Start(error)) => {
            removed_if_held(record, launch.lock, output);
            let program = launch.words.first().map_or("", String::as_str);
            let line = format!("gate: remote could not start {}: {}", escaped(program), escaped(&error.to_string()));
            let _ = output.say(Stream::Err, GAT, &line);
            return CommandEnd::NotStarted;
        }
        // No program was reached.
        Err(not @ (NotRan::Setup(_) | NotRan::Stopped { .. })) => {
            removed_if_held(record, launch.lock, output);
            return not_ran_end(verdict, not, output);
        }
        Err(not) => {
            // The records stay: the group may still be there, or the lock is lost.
            return not_ran_end(verdict, not, output);
        }
    };
    let end = end_of(&ran, output.client_gone());
    if matches!(end, CommandEnd::Exited(_)) && ran.ended_by.is_none() && !ran.leftover {
        removed_if_held(record, launch.lock, output);
    }
    said_end_lines(launch, verdict, end, ran.leftover, output);
    end
}

/// Why the runner gave no exit, `not`: a gone client gives [`CommandEnd::Gone`], nothing said; else `verdict`'s
/// sampler failures are said when it holds any, then the line of the box's own failure for `not` ([`failed_line`]), and
/// [`CommandEnd::Failed`].
fn not_ran_end<S: LineSink>(verdict: &Verdict, not: NotRan, output: &Output<S>) -> CommandEnd {
    if output.client_gone() {
        return CommandEnd::Gone;
    }
    let lines: Vec<(Stamp, String)> = verdict
        .failed
        .iter()
        .cloned()
        .chain([failed_line(&unran(not))])
        .map(|line| (GAT, line))
        .collect();
    said_together(output, &lines);
    CommandEnd::Failed
}

/// Says the ceiling's end lines after a command that ran and ended as `end`, nothing once the client is gone: the line
/// of its sampler's failure when `verdict` holds one, then the line of a leftover still holding its output open when
/// `leftover`, then, after an exit or a signal, its load-adjusted seconds when `verdict` has them, then, after an exit
/// alone, the CPU it used ([`cpu_line`]) when `verdict` has it: a signal may end the whole group at once, the leader
/// before it reaped its children, whose CPU its figure then misses.
fn said_end_lines<S: LineSink>(launch: &Launch<'_>, verdict: &Verdict, end: CommandEnd, leftover: bool, output: &Output<S>) {
    if matches!(end, CommandEnd::Gone | CommandEnd::Cut) {
        return;
    }
    let adjusted = verdict
        .adjusted
        .filter(|_| matches!(end, CommandEnd::Exited(_) | CommandEnd::Signalled(_)))
        .map(|seconds| (Stamp::Bare, adjusted_line(launch.nonce, seconds)));
    let cpu = verdict
        .cpu
        .filter(|_| matches!(end, CommandEnd::Exited(_)))
        .map(|used| (Stamp::Bare, cpu_line(launch.nonce, &used)));
    let lines: Vec<(Stamp, String)> = verdict
        .failed
        .iter()
        .map(|line| (GAT, line.clone()))
        .chain(leftover_line(leftover))
        .chain(adjusted)
        .chain(cpu)
        .collect();
    said_together(output, &lines);
}

/// The line saying a leftover process still holds the command's output open once the command ended, as the Windows box
/// says it, when `leftover`; `None` otherwise.
fn leftover_line(leftover: bool) -> Option<(Stamp, String)> {
    leftover.then(|| (GAT, LEFTOVER.to_owned()))
}

/// Says `lines` on standard error together, each as its stamp says, nothing for none; a client gone meanwhile hears
/// nothing, and the run's status stands.
fn said_together<S: LineSink>(output: &Output<S>, lines: &[(Stamp, String)]) {
    if lines.is_empty() {
        return;
    }
    let lines: Vec<(Stream, Stamp, &str)> = lines.iter().map(|(stamp, line)| (Stream::Err, *stamp, line.as_str())).collect();
    let _ = output.say_together(&lines);
}

/// How the run whose command the box killed for `kill` ended, its group's ending as `ran` says, every record kept:
/// [`CommandEnd::Gone`] and nothing said once the client is gone; else, said together, the line of the
/// ceiling's sampler's failure when `verdict` holds one, the line of a leftover still holding the output open when one
/// did, a note when the ending failed (that the group could not be ended when it was still there after `SIGKILL`, else
/// what failed after the kill), for a critical run whose hold of the builder ended it the line saying so, the kill line,
/// a critical run's naming no load-adjusted time ([`Wall::kill_line`]), the kill tag and the load-adjusted seconds when
/// `verdict` has them, then [`CommandEnd::Killed`], as the run is a kill whatever its ending left. The CPU the command
/// used is not said, as the kill may have ended the leader before it reaped its children.
fn killed<S: LineSink>(launch: &Launch<'_>, kill: Kill, ran: Result<Ran, NotRan>, verdict: &Verdict, output: &Output<S>) -> CommandEnd {
    if output.client_gone() {
        return CommandEnd::Gone;
    }
    let tag = BoxKill::of(kill.is_backstop());
    let what = kill.note_word();
    let leftover = leftover_line(ran.as_ref().is_ok_and(|ran| ran.leftover));
    let note = ran.err().map(|not| match not {
        NotRan::Failed(why) if is_still_there(&why) => format!("gate: note: the box's {what} kill could not end job {}: {why}", launch.job),
        not => format!("gate: note: after the box's {what} kill: {}", unran(not)),
    });
    let spoken = escaped(&launch.words.join(" "));
    let host = escaped(launch.host);
    let line = match (verdict.wall, kill) {
        (Some(wall), Kill::TimedOut { wall: ran, free_percent, .. }) => wall.kill_line(ran, free_percent, &spoken, &host),
        _ => kill.line_for(&spoken, &host),
    };
    let of_hold = verdict.wall.is_some_and(|wall| wall.of_hold).then(|| (GAT, limit_ended_line()));
    let tagged = killed_line(launch.nonce, tag);
    let adjusted = verdict.adjusted.map(|seconds| (Stamp::Bare, adjusted_line(launch.nonce, seconds)));
    let lines: Vec<(Stamp, String)> = verdict
        .failed
        .iter()
        .cloned()
        .map(|line| (GAT, line))
        .chain(leftover)
        .chain(note.map(|note| (GAT, note)))
        .chain(of_hold)
        .chain([(GAT, line)])
        .chain([(Stamp::Bare, tagged)])
        .chain(adjusted)
        .collect();
    said_together(output, &lines);
    CommandEnd::Killed(tag)
}

/// How the command that ran as `ran` ended, its client gone when `gone`: a command that ran and whose client went is
/// cut ([`CommandEnd::Cut`]), whatever its exit; one that exits 255 of itself is that exit.
fn end_of(ran: &Ran, gone: bool) -> CommandEnd {
    if gone || ran.ended_by == Some(EndedBy::Gone) {
        return CommandEnd::Cut;
    }
    match (ran.status.code(), ran.status.signal()) {
        (Some(code), _) => CommandEnd::Exited(code),
        (None, Some(signal)) => CommandEnd::Signalled(signal),
        (None, None) => CommandEnd::Failed,
    }
}

/// Why the runner gave no exit for the command, `not`.
fn unran(not: NotRan) -> String {
    match not {
        NotRan::Setup(why) | NotRan::Failed(why) => why,
        NotRan::Stopped { job } => stopped_why(&job),
        NotRan::Start(error) => error.to_string(),
        NotRan::TimedOut { group } => format!("its process group {group} ran past its deadline"),
        NotRan::OverCap => "it printed more than the box keeps".to_owned(),
    }
}

/// Why the program of the job `job` never ran: a `box stop` came first.
pub(crate) fn stopped_why(job: &str) -> String {
    format!("the job {job} was stopped before the command started")
}

/// The line of a command, a cross build or a restore of the job `job` that a `box stop` kept from starting, as the
/// Windows box says it.
pub(crate) fn stopped_line(job: &str) -> String {
    failed_line(&stopped_why(job))
}

/// The line of the box's own failure while it ran the command, as the Windows box says it.
fn failed_line(problem: &str) -> String {
    format!("gate: the gate failed while running the command: {problem}")
}

/// The interrupted-command record's text for a command of the job `job` starting now: `{UTC start} {job}`, the start in
/// .NET's round-trip format.
fn record_text(job: &str) -> String {
    format!("{} {job}", now_round_trip())
}

/// Now, UTC, in .NET's round-trip format, an RFC 3339 time.
fn now_round_trip() -> String {
    // A clock before 1970 writes 1970: a later run reads any start as the command's own, as the clear only needs the job.
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    round_trip(seconds, i64::from(since.subsec_nanos() / 100))
}

/// Writes the ran record `record` ([`ran_record`]) for a command that just started, holding its UTC start
/// ([`files::replace_plain`]). A write that fails changes nothing else, and its line is returned rather than said, as the
/// command is not watched yet: the command runs on, and the next preflight says the folder new once more.
fn ran_written(record: &str) -> Option<String> {
    let failure = files::replace_plain(Path::new(record), now_round_trip().as_bytes()).err()?;
    let (files::ReplaceFailure::NotWritten(error) | files::ReplaceFailure::Unsynced(error)) = &failure;
    Some(write_failure(record, &error.to_string()))
}

/// Says the line [`ran_written`] kept, when it kept one, once the command has ended.
fn unwritten_said<S: LineSink>(output: &Output<S>, line: Option<String>) {
    if let Some(line) = line {
        // A client gone meanwhile has no one left to tell; the command's own end says it.
        let _ = output.say(Stream::Err, GAT, &line);
    }
}

/// Removes the record `record` and syncs its folder while the work lock `lock` is still held, so a record another run
/// put at the name once this one's lock was lost is left; a removal that fails is said and changes nothing else. The
/// lock is looked at just before the unlink, not with it: a lock lost in the gap between the two is accepted.
pub(crate) fn removed_if_held<S: LineSink>(record: &str, lock: &HeldLock, output: &Output<S>) {
    if !matches!(lock.still_held(), Ok(true)) {
        return;
    }
    let path = Path::new(record);
    if let Err(error) = files::remove_if_there(path).and_then(|()| files::folder_synced(path)) {
        let line = format!("gate: remote could not remove {}: {}", escaped(record), escaped(&error.to_string()));
        // Said; the run's status stands.
        let _ = output.say(Stream::Err, GAT, &line);
    }
}

/// `words` with [`GATE_FOLDER_MARK`] replaced by `folder`, the folder their `dotnet` or command runs in.
pub(crate) fn with_folder(words: &[String], folder: &Path) -> Vec<String> {
    let folder = folder.to_string_lossy();
    words.iter().map(|word| word.replace(GATE_FOLDER_MARK, &folder)).collect()
}

/// The command `program` with the arguments `rest`, run in `launch`'s place with the environment
/// [`command_environment`] composes, the build servers named by the run id `gate-box-<nonce>`, told its ceiling reading
/// `ceiling`, the [`Ceiling`]'s, `None` for no ceiling.
fn command_of(launch: &Launch<'_>, program: &str, rest: &[String], ceiling: Option<&str>) -> Command {
    let run = format!("gate-box-{}", launch.nonce);
    let along = Along {
        folder: launch.place,
        path: launch.login_path,
        tmp: launch.tmp,
        nuget_scratch: launch.nuget_scratch,
        godot: launch.godot,
        blender: launch.blender.ok().flatten(),
        blender_names: launch.blender_names,
        ceiling,
    };
    let environment = command_environment(std::env::vars_os().collect(), along, launch.env, &run, launch.job);
    let mut command = Command::new(program);
    command
        .args(with_folder(rest, launch.place))
        .current_dir(launch.place)
        .env_clear()
        .envs(environment);
    // SAFETY: the closure runs in the child between fork and exec, and calls only `umask`, `sigaction`, `sigemptyset` and
    // `sigprocmask`, which are async-signal-safe, on values on its own stack; it allocates nothing and takes no lock.
    unsafe {
        command.pre_exec(signals_reset);
    }
    command
}

/// The number of the last signal [`signals_defaulted`] resets, Linux's last; macOS has fewer.
const LAST_SIGNAL: i32 = 64;

/// Sets the umask to 022 in place of the box's private 077, so a build or test makes the files it would on the PC, then
/// puts the signals back ([`signals_defaulted`]), in the child before its exec.
pub(crate) fn signals_reset() -> io::Result<()> {
    // SAFETY: `umask` only sets the process's mask and returns the old one; it is async-signal-safe.
    unsafe {
        libc::umask(0o022);
    }
    signals_defaulted()
}

/// Puts every signal back to its default action and clears the signal mask, in a child of the box before its exec: an
/// ignored signal stays ignored across `exec`, so a program whose ssh session ignored `SIGTERM` would wait out every
/// ending's grace; std resets only `SIGPIPE`. The umask is left as it is, so git's private steps keep the box's. Calls
/// only `sigaction`, `sigemptyset` and `sigprocmask`, which are async-signal-safe, and allocates nothing.
pub(crate) fn signals_defaulted() -> io::Result<()> {
    for signal in 1..=LAST_SIGNAL {
        // SAFETY: an all-zero `sigaction` is a valid value: no flags and an empty mask; its handler is set below.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = libc::SIG_DFL;
        // SAFETY: `action` lives across the call, which only reads it; no old action is asked for.
        if unsafe { libc::sigaction(signal, &raw const action, std::ptr::null_mut()) } != 0 {
            let error = io::Error::last_os_error();
            // `KILL` and `STOP`, which are always at their default, and a number the system has no signal for.
            if error.raw_os_error() != Some(libc::EINVAL) {
                return Err(error);
            }
        }
    }
    // SAFETY: an all-zero `sigset_t` is a valid value, emptied by `sigemptyset` below.
    let mut empty: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: `empty` lives across both calls; `sigemptyset` writes only into it and `sigprocmask` only reads it.
    let cleared = unsafe {
        libc::sigemptyset(&raw mut empty);
        libc::sigprocmask(libc::SIG_SETMASK, &raw const empty, std::ptr::null_mut())
    };
    if cleared != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The box's `sysctl.proc_translated`: 1 under Rosetta, 0 native; no such name on an Intel Mac.
///
/// # Errors
///
/// Why it could not be read.
#[cfg(target_os = "macos")]
pub fn proc_translated() -> io::Result<i32> {
    let mut value: c_int = 0;
    let mut size = std::mem::size_of::<c_int>();
    // SAFETY: the name is a NUL-terminated string, and `value` and `size` live across the call, which fills `value` no
    // further than `size` bytes; no new value is given.
    let read = unsafe {
        libc::sysctlbyname(
            c"sysctl.proc_translated".as_ptr(),
            (&raw mut value).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read == 0 { Ok(value) } else { Err(io::Error::last_os_error()) }
}

/// Rosetta is macOS's alone: elsewhere the name is missing, which reads as native.
///
/// # Errors
///
/// Always [`io::ErrorKind::NotFound`].
#[cfg(not(target_os = "macos"))]
pub fn proc_translated() -> io::Result<i32> {
    Err(io::Error::from(io::ErrorKind::NotFound))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose folder cannot be made must fail loudly")]
mod started_tests;

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose folder or lock cannot be made must fail loudly")]
mod tests {
    use std::fs;
    use std::io;
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::process::{Command, ExitStatus};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread;
    use std::time::{Duration, Instant};

    use gate_watchdog::{CpuSource, JobReading, Kill, Pump};
    use gate_wire::slots::limit_ended_line;
    use gate_wire::stamp::{is_process_line, unstamped};
    use gate_wire::{BoxKill, CpuUsed, adjusted_line, adjusted_prefix, cpu_line, cpu_prefix, killed_line, started_line};

    use super::{
        Beat, Ceiling, CrossEnd, Hold, LEFTOVER, Launch, Sampler, Verdict, command_record, cross_end, cross_of, end_of, ended, removed_if_held,
        run_command, run_cross, run_with, with_folder,
    };
    use crate::console::{Forwarding, HungUpSink, LineSink, Output, RecordingSink, Stamp, Stream};
    use crate::files::{HeldLock, held_for_test};
    use crate::heartbeat;
    use crate::lines::{CommandEnd, Godot, command_status};
    use crate::process::{EndedBy, Halt, NotRan, Ran, still_there_why};

    #[test]
    fn a_word_s_folder_mark_becomes_the_run_s_folder() {
        let words = ["-p:A={gate-folder}/.tmp/a;B={gate-folder}/.tmp/b".to_owned(), "plain".to_owned()];
        assert_eq!(
            with_folder(&words, std::path::Path::new("/work/k")),
            ["-p:A=/work/k/.tmp/a;B=/work/k/.tmp/b", "plain"]
        );
    }

    const NONCE: &str = "0123456789ab";
    const JOB: &str = "gate-remote-k-0123456789ab";

    /// A work folder `k` in a temp folder private to this process, its lock held, removed when the case ends.
    pub(super) struct Case {
        base: PathBuf,
        pub(super) place: PathBuf,
        pub(super) work: String,
        lock_path: PathBuf,
        lock: HeldLock,
    }

    impl Case {
        pub(super) fn new(name: &str) -> Case {
            let base = std::env::temp_dir().join(format!("gate-box-unix-command-{}-{name}", std::process::id()));
            if base.exists() {
                fs::remove_dir_all(&base).expect("a stale case folder is removed");
            }
            let place = base.join("k");
            fs::create_dir_all(&place).expect("the work folder is made");
            let lock_path = base.join("k.lock");
            let lock = held_for_test(&lock_path);
            Case {
                work: place.display().to_string(),
                base,
                place,
                lock_path,
                lock,
            }
        }

        fn record(&self) -> PathBuf {
            PathBuf::from(command_record(&self.work))
        }

        pub(super) fn run<S: LineSink + 'static>(
            &self,
            words: &[&str],
            env: &[(String, String)],
            login_path: Option<&str>,
            output: &Arc<Output<S>>,
        ) -> u8 {
            let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
            let launch = Launch {
                env,
                login_path,
                ..self.launch(&words, &unwatched())
            };
            command_status(run_command(&launch, output))
        }

        /// Runs `words` watched as `watched` says, the heartbeat watching as `beat` says.
        fn watched<S: LineSink + 'static>(&self, words: &[&str], watched: &Watched<'_>, beat: &Beat<'_>, output: &Arc<Output<S>>) -> u8 {
            let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
            command_status(run_with(&self.launch(&words, watched), output, beat))
        }

        /// The launch of `words` in this case's work folder, watched as `watched` says.
        fn launch<'a>(&'a self, words: &'a [String], watched: &Watched<'a>) -> Launch<'a> {
            Launch {
                words,
                place: &self.place,
                work: &self.work,
                job: JOB,
                nonce: NONCE,
                env: &[],
                login_path: None,
                tmp: None,
                nuget_scratch: None,
                godot: Godot::Unchosen,
                blender: Ok(None),
                blender_names: &[],
                lock: &self.lock,
                timeout: watched.timeout,
                hold: None,
                host: watched.host,
                sample: watched.sample,
                sampler: watched.sampler,
                pump: watched.pump,
            }
        }

        fn group_record(&self) -> PathBuf {
            PathBuf::from(format!("{}.pgid", self.work))
        }
    }

    /// How a case's command is watched.
    struct Watched<'a> {
        timeout: Option<u64>,
        host: &'a str,
        sample: Duration,
        sampler: Sampler,
        pump: Option<&'a Pump>,
    }

    /// No ceiling and no heartbeat.
    fn unwatched() -> Watched<'static> {
        Watched {
            timeout: None,
            host: "",
            sample: Duration::from_secs(5),
            sampler: Sampler::Machine,
            pump: None,
        }
    }

    /// The line the box says once the failing sampler's first read failed.
    const SAMPLER_FAILED: &str = "gate: sampler failed: --test-box-sampler-fail makes every sample fail (test seam only); watching by wall time only";

    /// The seconds of `line` when it is this run's adjusted line.
    fn adjusted_of(line: &str) -> Option<f64> {
        line.strip_prefix(&adjusted_prefix(NONCE)).and_then(|seconds| seconds.parse().ok())
    }

    /// A CPU source that has used nothing.
    fn idle_cpu(_group: i32) -> Arc<dyn CpuSource> {
        Arc::new(CountingCpu::default())
    }

    /// The heartbeat watching an idle source, nothing told of the unwatch.
    fn idle_beat() -> Beat<'static> {
        Beat {
            cpu_of: &idle_cpu,
            unwatched: &|| {},
        }
    }

    /// A CPU source that counts its reads, and those made once `unwatched` was set; each read gives `step` more ticks
    /// than the last.
    #[derive(Default)]
    struct CountingCpu {
        unwatched: AtomicBool,
        step: u64,
        reads: AtomicUsize,
        after_unwatch: AtomicUsize,
    }

    impl CpuSource for CountingCpu {
        fn job_reading(&self) -> Result<JobReading, String> {
            let reads = self.reads.fetch_add(1, Ordering::SeqCst);
            if self.unwatched.load(Ordering::SeqCst) {
                self.after_unwatch.fetch_add(1, Ordering::SeqCst);
            }
            Ok(JobReading {
                cpu_ticks: self.step.saturating_mul(u64::try_from(reads).unwrap_or(u64::MAX)),
                started: 0,
            })
        }

        fn vm_cpu_ticks(&self) -> Result<Option<u64>, String> {
            Ok(None)
        }
    }

    /// When a [`BeatSink`] with a hold blocks its first heartbeat.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum HoldFrom {
        /// The first heartbeat it is given.
        First,
        /// The first heartbeat after the start marker.
        Started,
    }

    /// A sink that keeps every line and reports each heartbeat on a channel; with a hold, the first heartbeat its
    /// `from` names makes `marker`, when given, and blocks until the case lets it go.
    struct BeatSink {
        lines: Mutex<Vec<(Stream, String)>>,
        beats: Mutex<Sender<()>>,
        hold: Option<(Mutex<Receiver<()>>, HoldFrom, Option<PathBuf>)>,
        armed: AtomicBool,
        held: AtomicBool,
    }

    impl BeatSink {
        fn new(beats: Sender<()>) -> BeatSink {
            BeatSink {
                lines: Mutex::new(Vec::new()),
                beats: Mutex::new(beats),
                hold: None,
                armed: AtomicBool::new(false),
                held: AtomicBool::new(false),
            }
        }

        fn holding(beats: Sender<()>, hold: Receiver<()>, from: HoldFrom, marker: Option<PathBuf>) -> BeatSink {
            BeatSink {
                hold: Some((Mutex::new(hold), from, marker)),
                armed: AtomicBool::new(from == HoldFrom::First),
                ..BeatSink::new(beats)
            }
        }

        fn lines(&self) -> Vec<(Stream, String)> {
            self.lines.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }
    }

    impl LineSink for BeatSink {
        fn write_line(&self, stream: Stream, line: &str) -> io::Result<()> {
            if line.starts_with("gate-remote-started:") {
                self.armed.store(true, Ordering::SeqCst);
            }
            if line.starts_with("gate-remote-heartbeat:") {
                let _ = self.beats.lock().unwrap_or_else(PoisonError::into_inner).send(());
                if let Some((hold, _, marker)) = &self.hold
                    && self.armed.load(Ordering::SeqCst)
                    && !self.held.swap(true, Ordering::SeqCst)
                {
                    if let Some(marker) = marker {
                        fs::write(marker, "")?;
                    }
                    let _ = hold.lock().unwrap_or_else(PoisonError::into_inner).recv();
                }
            }
            self.lines.lock().unwrap_or_else(PoisonError::into_inner).push((stream, line.to_owned()));
            Ok(())
        }
    }

    /// How long a case waits for an event before it calls the case hung: a hang guard only.
    const GUARD: Duration = Duration::from_secs(120);

    /// Whether any process of the group `group` is left, waited for to go within the hang guard.
    fn group_gone_soon(group: i32) -> bool {
        let guard = Instant::now() + GUARD;
        loop {
            // SAFETY: signal 0 only asks whether the group exists; it touches no memory.
            let gone = unsafe { libc::killpg(group, 0) } != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if gone || Instant::now() >= guard {
                return gone;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// A command that ran and exited 0, a leftover holding its output open.
    fn leftover_ran() -> Ran {
        Ran {
            status: ExitStatus::from_raw(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
            leftover: true,
            ended_by: None,
        }
    }

    /// A backstop kill of a 1 s ceiling.
    fn backstop() -> Kill {
        Kill::Backstop {
            timeout: 1,
            wall: Duration::from_secs(5),
            adjusted: 0.0,
            free_percent: None,
        }
    }

    /// The ceiling's verdict of a [`backstop`] kill, with no sampler failure and no adjusted seconds.
    fn backstop_verdict() -> Verdict {
        Verdict {
            kill: Some(backstop()),
            ..Verdict::default()
        }
    }

    #[test]
    fn the_pump_is_unwatched_before_the_group_is_ended() {
        let case = Case::new("unwatched");
        let (beats, _beaten) = channel();
        let output = Arc::new(Output::new(BeatSink::new(beats)));
        let pump = heartbeat::start(Arc::clone(&output) as Arc<dyn Forwarding>, Duration::from_millis(1)).expect("the pump starts");
        let source = Arc::new(CountingCpu::default());
        let cpu_of = |_: i32| Arc::clone(&source) as Arc<dyn CpuSource>;
        let unwatched_seen = || source.unwatched.store(true, Ordering::SeqCst);
        let beat = Beat {
            cpu_of: &cpu_of,
            unwatched: &unwatched_seen,
        };
        let watched = Watched {
            pump: Some(&pump),
            ..unwatched()
        };
        // The subshell ignores TERM, so the runner's ending waits its whole grace before SIGKILL: a pump still watching
        // through it reads the source many times over.
        let script = "(trap '' TERM; while :; do sleep 0.05; done) & sleep 0.2; exit 0";
        let status = case.watched(&["/bin/sh", "-c", script], &watched, &beat, &output);
        heartbeat::stop(pump);
        assert_eq!(status, 0, "{:?}", output.sink().lines());
        assert!(source.reads.load(Ordering::SeqCst) >= 1, "the watch read the group once at least");
        assert_eq!(
            source.after_unwatch.load(Ordering::SeqCst),
            0,
            "no read once the leader-exit hook unwatched the pump"
        );
    }

    #[test]
    fn the_main_thread_is_not_held_by_a_pump_stuck_in_a_write() {
        let case = Case::new("stuck-pump");
        let (beats, _beaten) = channel();
        let (release, hold) = channel();
        let (marker, pid_file) = (case.base.join("held"), case.base.join("pid"));
        let sink = BeatSink::holding(beats, hold, HoldFrom::Started, Some(marker.clone()));
        let output = Arc::new(Output::bounded(sink, Duration::from_millis(200)));
        let pump = heartbeat::start(Arc::clone(&output) as Arc<dyn Forwarding>, Duration::from_millis(1)).expect("the pump starts");
        // Each read a second more: the watched pump beats on every tick.
        let source = Arc::new(CountingCpu {
            step: 10_000_000,
            ..CountingCpu::default()
        });
        let cpu_of = |_: i32| Arc::clone(&source) as Arc<dyn CpuSource>;
        let beat = Beat {
            cpu_of: &cpu_of,
            unwatched: &|| {},
        };
        let watched = Watched {
            timeout: Some(1),
            sample: Duration::from_millis(50),
            sampler: Sampler::FreePercent(100),
            pump: Some(&pump),
            ..unwatched()
        };
        // The command runs once the pump is stuck in a beat after the start marker, and the box's ceiling ends it; its
        // end-of-run lines are the says that wait on the stuck pump. Nothing is forwarded, so no reader waits on it.
        let script = format!(
            "echo $$ > '{pid}'; i=0; while [ ! -e '{held}' ] && [ $i -lt 1200 ]; do sleep 0.1; i=$((i+1)); done; sleep 600",
            pid = pid_file.display(),
            held = marker.display()
        );
        // A main thread that waited for the stuck write would never return: the write is let go only after this.
        let status = case.watched(&["/bin/sh", "-c", &script], &watched, &beat, &output);
        let gone = output.client_gone();
        let _ = release.send(());
        heartbeat::stop(pump);
        assert!(marker.exists(), "the pump was stuck in its write while the command ran");
        assert!(gone, "the client is marked gone");
        assert_eq!(status, 124, "{:?}", output.sink().lines());
        let group: i32 = fs::read_to_string(&pid_file)
            .expect("the command wrote its pid")
            .trim()
            .parse()
            .expect("a pid");
        assert!(group_gone_soon(group), "the command's group is ended");
    }

    #[test]
    fn a_backstop_kill_gives_124_the_kill_line_and_the_tag_and_keeps_the_record() {
        let case = Case::new("backstop");
        let output = recording();
        let watched = Watched {
            timeout: Some(1),
            host: "mac-mini",
            sample: Duration::from_millis(50),
            sampler: Sampler::Failing,
            ..unwatched()
        };
        let status = case.watched(&["/bin/sh", "-c", "echo $$; sleep 600"], &watched, &idle_beat(), &output);
        assert_eq!(status, 124, "{:?}", output.sink().lines());
        let out = said(&output, Stream::Out);
        let group: i32 = out.first().and_then(|line| line.parse().ok()).expect("the command said its pid");
        let err = said(&output, Stream::Err);
        assert!(err.len() >= 3, "the sampler's failure, the kill line and the tag: {err:?}");
        assert_eq!(err[err.len() - 3], SAMPLER_FAILED, "the sampler's failure is said with the end lines");
        assert!(err.iter().all(|line| adjusted_of(line).is_none()), "no adjusted line: {err:?}");
        let (line, tag) = (&err[err.len() - 2], &err[err.len() - 1]);
        assert!(
            line.starts_with("gate: BACKSTOP on mac-mini: ")
                && line.contains("(5 x 1 s ceiling, machine load unknown: the sampler failed)")
                && line.ends_with("and its children"),
            "{line}"
        );
        assert_eq!(*tag, killed_line(NONCE, BoxKill::Backstop), "the tag right after the kill line");
        assert!(case.record().exists(), "the command's record is kept");
        assert!(!case.group_record().exists(), "the group record is removed");
        assert!(group_gone_soon(group), "the command's group is ended");
    }

    #[test]
    fn an_ordinary_end_with_a_leftover_says_its_line_before_the_adjusted_line() {
        let case = Case::new("leftover-end");
        let output = recording();
        fs::write(case.record(), "ours").expect("the record is written");
        let words = ["/bin/sh".to_owned()];
        let record = command_record(&case.work);
        let verdict = Verdict {
            adjusted: Some(1.5),
            ..Verdict::default()
        };
        let end = ended(&case.launch(&words, &unwatched()), &record, Ok(leftover_ran()), &verdict, &output);
        assert_eq!(command_status(end), 0, "{:?}", output.sink().lines());
        assert_eq!(said(&output, Stream::Err), [LEFTOVER.to_owned(), adjusted_line(NONCE, 1.5)]);
        assert!(case.record().exists(), "a leftover keeps the record");

        let output = recording();
        let verdict = Verdict {
            failed: vec!["gate: sampler failed".to_owned()],
            ..Verdict::default()
        };
        let end = cross_end(&case.launch(&words, &unwatched()), "dotnet", Ok(leftover_ran()), &verdict, &output);
        assert_eq!(end, CommandEnd::Exited(0));
        assert_eq!(
            said(&output, Stream::Err),
            ["gate: sampler failed".to_owned(), LEFTOVER.to_owned()],
            "the cross build says the same line after the sampler's failure"
        );
    }

    /// What a case's command used.
    const USED: CpuUsed = CpuUsed {
        user: 1_500_000,
        system: 250_000,
        processes: 3,
        at_least: true,
    };

    #[test]
    fn a_command_that_exits_says_its_cpu_after_its_adjusted_seconds_and_one_signalled_or_cut_says_none() {
        let case = Case::new("cpu-end");
        let words = ["/bin/sh".to_owned()];
        let record = command_record(&case.work);
        let verdict = Verdict {
            adjusted: Some(1.5),
            cpu: Some(USED),
            ..Verdict::default()
        };
        let end_lines = |status: i32, gone: bool| {
            let output = recording();
            if gone {
                output.mark_gone();
            }
            let ran = Ran {
                status: ExitStatus::from_raw(status),
                leftover: false,
                ..leftover_ran()
            };
            ended(&case.launch(&words, &unwatched()), &record, Ok(ran), &verdict, &output);
            output.sink().lines()
        };
        let wanted = [adjusted_line(NONCE, 1.5), cpu_line(NONCE, &USED)].map(|line| (Stream::Err, line));
        for status in [0, 3 << 8] {
            assert_eq!(end_lines(status, false), wanted, "wait status {status}");
        }
        // The signal may have ended the whole group, the leader before it reaped its children.
        assert_eq!(end_lines(libc::SIGTERM, false), wanted[..1], "the adjusted line alone");
        assert!(end_lines(0, true).is_empty(), "nothing is said to a gone client");
    }

    #[test]
    fn a_kill_says_no_cpu_line() {
        let case = Case::new("cpu-kill");
        let output = recording();
        let words = ["/bin/sh".to_owned()];
        let record = command_record(&case.work);
        let ran = Ran {
            status: ExitStatus::from_raw(libc::SIGKILL),
            leftover: false,
            ended_by: Some(EndedBy::Halted(Halt("backstop".to_owned()))),
            ..leftover_ran()
        };
        let verdict = Verdict {
            cpu: Some(USED),
            ..backstop_verdict()
        };
        ended(&case.launch(&words, &unwatched()), &record, Ok(ran), &verdict, &output);
        let lines: Vec<String> = output.sink().lines().iter().map(|(_, line)| unstamped(line).text.to_owned()).collect();
        assert_eq!(lines, [backstop().line("/bin/sh"), killed_line(NONCE, BoxKill::Backstop)]);
    }

    #[test]
    fn a_backstop_kill_with_a_leftover_says_its_line_before_the_kill_line_and_the_tag() {
        let case = Case::new("leftover-kill");
        let output = recording();
        fs::write(case.record(), "ours").expect("the record is written");
        let words = ["/bin/sh".to_owned()];
        let record = command_record(&case.work);
        let ran = Ran {
            status: ExitStatus::from_raw(libc::SIGKILL),
            ended_by: Some(EndedBy::Halted(Halt("backstop".to_owned()))),
            ..leftover_ran()
        };
        let status = command_status(ended(&case.launch(&words, &unwatched()), &record, Ok(ran), &backstop_verdict(), &output));
        assert_eq!(status, 124, "{:?}", output.sink().lines());
        assert_eq!(
            said(&output, Stream::Err),
            [LEFTOVER.to_owned(), backstop().line("/bin/sh"), killed_line(NONCE, BoxKill::Backstop)]
        );
        assert!(case.record().exists(), "the record is kept");
    }

    #[test]
    fn a_leftover_with_the_client_gone_says_nothing() {
        let case = Case::new("leftover-gone");
        let words = ["/bin/sh".to_owned()];
        let record = command_record(&case.work);
        let killed = Ran {
            status: ExitStatus::from_raw(libc::SIGKILL),
            ended_by: Some(EndedBy::Halted(Halt("backstop".to_owned()))),
            ..leftover_ran()
        };
        for (ran, verdict) in [(leftover_ran(), Verdict::default()), (killed, backstop_verdict())] {
            let output = recording();
            output.mark_gone();
            fs::write(case.record(), "ours").expect("the record is written");
            let status = command_status(ended(&case.launch(&words, &unwatched()), &record, Ok(ran), &verdict, &output));
            assert_eq!(status, 255, "{:?}", output.sink().lines());
            assert!(
                output.sink().lines().is_empty(),
                "nothing is said to a gone client: {:?}",
                output.sink().lines()
            );
            assert!(case.record().exists(), "the record is kept");
        }
    }

    #[test]
    fn a_command_that_leaves_a_holder_of_its_output_says_the_leftover_line_and_keeps_its_status() {
        let case = Case::new("leftover-real");
        let marker = case.base.join("escaped");
        let output = recording();
        let script = format!(
            "perl -e 'use POSIX; POSIX::setsid(); open(F, \">\", $ARGV[0]); close F; sleep 60' '{0}' & \
             while [ ! -e '{0}' ]; do sleep 0.05; done; echo $!; exit 4",
            marker.display()
        );
        let status = case.run(&["/bin/sh", "-c", script.as_str()], &[], None, &output);
        let escaped: i32 = said(&output, Stream::Out)
            .first()
            .and_then(|line| line.trim().parse().ok())
            .expect("the command said the escaped process's pid");
        // SAFETY: `escaped` is the perl this case started; the kill only ends it.
        unsafe {
            libc::kill(escaped, libc::SIGKILL);
        }
        let _ = fs::remove_file(&marker);
        assert_eq!(status, 4, "{:?}", output.sink().lines());
        assert_eq!(said(&output, Stream::Err), [started_line(NONCE), LEFTOVER.to_owned()]);
        assert!(case.record().exists(), "a leftover keeps the record");
    }

    #[test]
    fn each_end_of_a_cross_build_maps_to_how_it_ends_the_run() {
        let took = Duration::from_secs(1);
        let not_started = command_status(CommandEnd::NotStarted);
        let failed = command_status(CommandEnd::Failed);
        for (end, crossed) in [
            (CommandEnd::Exited(0), CrossEnd::Passed(took)),
            (CommandEnd::Exited(3), CrossEnd::Failed(3)),
            (CommandEnd::Exited(143), CrossEnd::Failed(143)),
            (CommandEnd::Signalled(libc::SIGTERM), CrossEnd::Ended(143)),
            (CommandEnd::NotStarted, CrossEnd::Ended(not_started)),
            (CommandEnd::Failed, CrossEnd::Ended(failed)),
            (CommandEnd::Killed(BoxKill::TimedOut), CrossEnd::Killed),
            (CommandEnd::Killed(BoxKill::Backstop), CrossEnd::Killed),
            (CommandEnd::Gone, CrossEnd::Gone),
            (CommandEnd::Cut, CrossEnd::Gone),
        ] {
            assert_eq!(cross_of(end, took), crossed, "{end:?}");
        }
    }

    #[test]
    fn a_command_whose_client_went_after_it_ran_is_cut_and_255_and_one_that_exits_255_itself_is_its_exit() {
        let ran = |status: i32, ended_by: Option<EndedBy>| Ran {
            status: ExitStatus::from_raw(status),
            stdout: Vec::new(),
            stderr: Vec::new(),
            leftover: false,
            ended_by,
        };
        assert_eq!(command_status(CommandEnd::Cut), 255);
        assert_eq!(end_of(&ran(255 << 8, None), false), CommandEnd::Exited(255), "its own 255 is no cut");
        assert_eq!(command_status(end_of(&ran(255 << 8, None), false)), 255);
        assert_eq!(end_of(&ran(1 << 8, None), true), CommandEnd::Cut, "a client gone once it ran");
        assert_eq!(end_of(&ran(0, None), true), CommandEnd::Cut, "a passing command whose client went");
        assert_eq!(
            end_of(&ran(libc::SIGTERM, Some(EndedBy::Gone)), false),
            CommandEnd::Cut,
            "ended for its gone client"
        );
    }

    #[test]
    fn a_cross_build_the_box_kills_says_the_kill_line_and_tag_as_the_command_s_kill() {
        let case = Case::new("cross-kill");
        let output = recording();
        let words = ["/bin/sh".to_owned()];
        let ran = Ran {
            status: ExitStatus::from_raw(libc::SIGKILL),
            stdout: Vec::new(),
            stderr: Vec::new(),
            leftover: false,
            ended_by: Some(EndedBy::Halted(Halt("backstop".to_owned()))),
        };
        let end = cross_end(&case.launch(&words, &unwatched()), "dotnet", Ok(ran), &backstop_verdict(), &output);
        assert_eq!(end, CommandEnd::Killed(BoxKill::Backstop));
        let lines = output.sink().lines();
        assert_eq!(
            lines.last().map(|(_, line)| line.clone()),
            Some(killed_line(NONCE, BoxKill::Backstop)),
            "{lines:?}"
        );
    }

    #[test]
    fn a_kill_with_the_client_gone_gives_255_and_says_no_kill_line() {
        let case = Case::new("kill-gone");
        let output = recording();
        output.mark_gone();
        fs::write(case.record(), "ours").expect("the record is written");
        let words = ["/bin/sh".to_owned()];
        let ran = Ran {
            status: ExitStatus::from_raw(libc::SIGTERM),
            stdout: Vec::new(),
            stderr: Vec::new(),
            leftover: false,
            ended_by: Some(EndedBy::Halted(Halt("backstop".to_owned()))),
        };
        let record = command_record(&case.work);
        let status = command_status(ended(&case.launch(&words, &unwatched()), &record, Ok(ran), &backstop_verdict(), &output));
        assert_eq!(status, 255);
        assert!(output.sink().lines().is_empty(), "{:?}", output.sink().lines());
        assert!(case.record().exists(), "the record is kept");
    }

    #[test]
    fn a_kill_whose_ending_failed_says_a_note_the_kill_line_and_the_tag_and_gives_124() {
        let still_there = still_there_why(77, Duration::from_secs(10));
        let unrecorded = "its group record could not be removed: denied";
        for (why, note) in [
            (
                still_there.as_str(),
                format!("gate: note: the box's backstop kill could not end job {JOB}: {still_there}"),
            ),
            (unrecorded, format!("gate: note: after the box's backstop kill: {unrecorded}")),
        ] {
            let case = Case::new("kill-unended");
            let output = recording();
            fs::write(case.record(), "ours").expect("the record is written");
            let words = ["/bin/sh".to_owned()];
            let record = command_record(&case.work);
            let status = command_status(ended(
                &case.launch(&words, &unwatched()),
                &record,
                Err(NotRan::Failed(why.to_owned())),
                &backstop_verdict(),
                &output,
            ));
            assert_eq!(status, 124, "{why}");
            assert_eq!(
                said(&output, Stream::Err),
                [note, backstop().line("/bin/sh"), killed_line(NONCE, BoxKill::Backstop)]
            );
            assert!(case.record().exists(), "the record is kept: {why}");
        }
    }

    #[test]
    fn a_ceiling_check_never_takes_the_output_lock() {
        let (beats, beaten) = channel();
        let (release, hold) = channel();
        let output = Output::new(BeatSink::holding(beats, hold, HoldFrom::First, None));
        // A work folder in a folder that is not there: each sample's rewrite of the reading fails, kept, not said.
        let work = std::env::temp_dir()
            .join(format!("gate-box-unix-no-folder-{}", std::process::id()))
            .join("k");
        let work = work.to_string_lossy();
        thread::scope(|scope| {
            let stuck = scope.spawn(|| output.say(Stream::Err, Stamp::Bare, "gate-remote-heartbeat: 0"));
            assert!(beaten.recv_timeout(GUARD).is_ok(), "the other thread holds the output lock in its write");
            // A check that took the lock would wait for the stuck write, which is let go only after it.
            // The failing sampler leaves the backstop the only kill, and its failure is kept, not said.
            let ceiling = Ceiling::new(Some(0), Duration::from_millis(1), Sampler::Failing, &work);
            ceiling.begin(idle_cpu(0));
            let halt = ceiling.check();
            // A sampler that reads: its first read and a sample, at once, then the ceiling.
            let reading = Ceiling::new(Some(0), Duration::ZERO, Sampler::FreePercent(100), &work);
            reading.begin(idle_cpu(0));
            let timed_out = reading.check();
            let _ = release.send(());
            assert!(stuck.join().is_ok_and(|said| said.is_ok()));
            assert_eq!(halt, Some(Halt("backstop".to_owned())), "a 0 s ceiling's backstop holds at once");
            assert!(matches!(ceiling.kill.get(), Some(Kill::Backstop { .. })), "the kill is kept");
            assert_eq!(timed_out, Some(Halt("ceiling".to_owned())), "a 0 s ceiling holds at once");
            assert!(matches!(reading.kill.get(), Some(Kill::TimedOut { .. })), "the kill is kept");
        });
        let none = Ceiling::new(None, Duration::from_millis(1), Sampler::Machine, &work);
        none.begin(idle_cpu(0));
        assert_eq!(none.check(), None, "no ceiling, no kill");
    }

    #[test]
    fn a_command_past_its_load_adjusted_ceiling_is_timed_out_with_the_tag_then_its_adjusted_seconds() {
        let case = Case::new("timed-out");
        let output = recording();
        // The whole machine free, so the clock runs with wall time however loaded the machine is.
        let watched = Watched {
            timeout: Some(1),
            host: "builder",
            sample: Duration::from_millis(20),
            sampler: Sampler::FreePercent(100),
            ..unwatched()
        };
        let status = case.watched(&["/bin/sh", "-c", "echo $$; sleep 600"], &watched, &idle_beat(), &output);
        assert_eq!(status, 124, "{:?}", output.sink().lines());
        let group: i32 = said(&output, Stream::Out)
            .first()
            .and_then(|line| line.parse().ok())
            .expect("the command said its pid");
        let err = said(&output, Stream::Err);
        assert!(err.len() >= 3, "the kill line, the tag and the adjusted line: {err:?}");
        let (line, tag, adjusted) = (&err[err.len() - 3], &err[err.len() - 2], &err[err.len() - 1]);
        assert!(
            line.starts_with("gate: TIMED OUT on builder after 1 s of load-adjusted time (wall ")
                && line.contains("machine free 100% on average")
                && line.ends_with("and its children"),
            "{line}"
        );
        assert_eq!(*tag, killed_line(NONCE, BoxKill::TimedOut), "the tag right after the kill line");
        let seconds = adjusted_of(adjusted).expect("this run's adjusted line, last");
        assert!(seconds >= 1.0, "the clock reached the ceiling: {seconds}");
        assert!(case.record().exists(), "a killed command's record is kept");
        assert!(!case.group_record().exists(), "the group record is removed");
        assert!(group_gone_soon(group), "the command's group is ended");
    }

    /// A hold of the builder that began at the Unix second 1800000000 and has `left` seconds left of its 600.
    fn hold_with(left: u64) -> Hold<'static> {
        Hold {
            since: "2027-01-15T08:00:00Z",
            limit: Duration::from_mins(10),
            test_now: Some(1_800_000_600 - left),
            root: "",
            window: Duration::from_secs(1),
        }
    }

    #[test]
    fn a_critical_run_s_cross_build_is_not_started_once_its_hold_is_over_and_runs_before() {
        let case = Case::new("cross-hold");
        let made = case.base.join("made");
        let words = ["/usr/bin/touch".to_owned(), made.display().to_string()];
        let crossed = |left| {
            let output = recording();
            let launch = Launch {
                hold: Some(hold_with(left)),
                ..case.launch(&words, &unwatched())
            };
            let end = run_cross(&launch, &words, &output);
            (end, said(&output, Stream::Err), made.exists())
        };

        let over = crossed(0);
        let (within, _, started) = crossed(600);

        let line = "gate: a critical run may hold a builder for 600 s; they passed before the command started";
        assert_eq!(over, (CrossEnd::Ended(1), vec![line.to_owned()], false));
        assert!(matches!(within, CrossEnd::Passed(_)), "{within:?}");
        assert!(started, "within its hold it runs");
    }

    #[test]
    fn a_critical_run_s_cross_build_is_ended_when_its_hold_runs_out() {
        let case = Case::new("cross-hold-ends");
        // Long enough to be ended, and short enough that a build the hold did not end passes rather than hangs.
        let words = ["/bin/sh".to_owned(), "-c".to_owned(), "sleep 30".to_owned()];
        let output = recording();
        let launch = Launch {
            hold: Some(hold_with(1)),
            ..case.launch(&words, &unwatched())
        };

        let end = run_cross(&launch, &words, &output);

        let err = said(&output, Stream::Err);
        assert_eq!(end, CrossEnd::Killed, "{err:?}");
        assert!(err.contains(&limit_ended_line()), "{err:?}");
        assert!(err.contains(&killed_line(NONCE, BoxKill::TimedOut)), "{err:?}");
    }

    #[test]
    fn a_command_that_ends_by_itself_says_its_adjusted_seconds_after_its_output() {
        let case = Case::new("ended-adjusted");
        let output = recording();
        let watched = Watched {
            timeout: Some(60),
            sample: Duration::from_millis(20),
            sampler: Sampler::FreePercent(100),
            ..unwatched()
        };
        let began = Instant::now();
        let status = case.watched(&["/bin/sh", "-c", "echo hi; echo there >&2; sleep 0.3"], &watched, &idle_beat(), &output);
        let wall = began.elapsed().as_secs_f64();
        assert_eq!(status, 0, "{:?}", output.sink().lines());
        let lines = output.sink().lines();
        let seconds = lines
            .iter()
            .rfind(|(_, line)| !line.starts_with(&cpu_prefix(NONCE)))
            .filter(|(stream, _)| *stream == Stream::Err)
            .and_then(|(_, line)| adjusted_of(line))
            .expect("the adjusted line on standard error, after every line of the command");
        // The clock runs inside the case's wall time at most at its pace, so any load only lowers it.
        assert!(
            (0.0..60.0).contains(&seconds) && seconds <= wall + 0.001,
            "under the 60 s ceiling and within the case's {wall} s: {seconds}"
        );
        let err = said(&output, Stream::Err);
        assert_eq!(err.first().map(String::as_str), Some(started_line(NONCE).as_str()), "{err:?}");
        assert_eq!(err.get(1).map(String::as_str), Some("there"), "{err:?}");
    }

    #[test]
    fn a_command_ended_by_a_signal_says_its_adjusted_seconds() {
        let case = Case::new("signalled-adjusted");
        let output = recording();
        let watched = Watched {
            timeout: Some(60),
            sample: Duration::from_millis(20),
            sampler: Sampler::FreePercent(100),
            ..unwatched()
        };
        let status = case.watched(&["/bin/sh", "-c", "kill -TERM $$"], &watched, &idle_beat(), &output);
        assert_eq!(status, 143, "{:?}", output.sink().lines());
        let err = said(&output, Stream::Err);
        assert!(
            err.last().and_then(|line| adjusted_of(line)).is_some_and(|seconds| seconds >= 0.0),
            "{err:?}"
        );
    }

    #[test]
    fn a_command_whose_sampler_failed_says_the_failure_with_its_end_lines_and_no_adjusted_seconds() {
        let case = Case::new("sampler-failed");
        let output = recording();
        let watched = Watched {
            timeout: Some(60),
            sample: Duration::from_millis(20),
            sampler: Sampler::Failing,
            ..unwatched()
        };
        let status = case.watched(&["/bin/sh", "-c", "echo hi; sleep 0.1"], &watched, &idle_beat(), &output);
        assert_eq!(status, 0, "{:?}", output.sink().lines());
        assert_eq!(said(&output, Stream::Err), [started_line(NONCE), SAMPLER_FAILED.to_owned()]);
    }

    impl Drop for Case {
        fn drop(&mut self) {
            // Best effort: a folder left behind is in the temp folder and named for this process.
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn recording() -> Arc<Output<RecordingSink>> {
        Arc::new(Output::new(RecordingSink::default()))
    }

    /// The lines `output` said on `stream`, unstamped, the process lines, their note and the CPU line, which only a system
    /// whose CPU figures can be read has, left out.
    fn said(output: &Output<RecordingSink>, stream: Stream) -> Vec<String> {
        output
            .sink()
            .lines()
            .into_iter()
            .filter(|(said, _)| *said == stream)
            .map(|(_, line)| unstamped(&line).text.to_owned())
            .filter(|text| !is_process_line(text) && !text.starts_with("process lines: "))
            .filter(|text| !text.starts_with(&cpu_prefix(NONCE)))
            .collect()
    }

    #[test]
    fn a_command_that_exits_3_gives_3_after_the_start_marker_and_leaves_no_record() {
        let case = Case::new("exit-3");
        let output = recording();
        let status = case.run(&["/bin/sh", "-c", "echo hi; echo there >&2; exit 3"], &[], None, &output);
        assert_eq!(status, 3);
        assert_eq!(said(&output, Stream::Out), ["hi".to_owned()]);
        assert_eq!(said(&output, Stream::Err), [started_line(NONCE), "there".to_owned()]);
        assert!(!case.record().exists(), "a clean end removes the record");
        assert!(!PathBuf::from(format!("{}.pgid", case.work)).exists(), "the group record is removed");
    }

    #[test]
    fn a_command_killed_by_sigkill_gives_137_and_keeps_its_record() {
        let case = Case::new("sigkill");
        let output = recording();
        let status = case.run(&["/bin/sh", "-c", "kill -KILL $$"], &[], None, &output);
        assert_eq!(status, 137);
        let text = fs::read_to_string(case.record()).expect("the record is kept");
        let (start, job) = text.split_once(' ').expect("the record holds a start and a job");
        assert_eq!(job, JOB);
        assert_eq!(start.len(), "2026-10-21T12:34:56.1234567Z".len(), "{start}");
        assert!(start.ends_with('Z') && start.as_bytes().get(10) == Some(&b'T'), "{start}");
    }

    #[test]
    fn a_command_whose_folder_is_gone_is_the_box_s_failure_and_leaves_no_record() {
        let case = Case::new("folder-gone");
        fs::remove_dir_all(&case.place).expect("the place folder is removed");
        let output = recording();
        let words = ["/bin/sh".to_owned(), "-c".to_owned(), "exit 0".to_owned()];
        let end = run_command(&case.launch(&words, &unwatched()), &output);
        assert_eq!(end, CommandEnd::Failed);
        assert_eq!(command_status(end), 1);
        assert!(!case.record().exists(), "no command ran, so the record is removed");
        let lines = said(&output, Stream::Err);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], started_line(NONCE));
        assert!(
            lines[1].starts_with("gate: the gate failed while running the command: could not start the child: "),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|line| line.contains("/bin/sh")), "no line names the program: {lines:?}");
    }

    #[test]
    fn a_command_whose_lock_was_lost_before_its_start_keeps_its_record() {
        let case = Case::new("setup-lock-lost");
        let output = recording();
        fs::write(case.record(), "ours").expect("the record is written");
        fs::remove_file(&case.lock_path).expect("the lock's name is freed");
        let words = ["/bin/sh".to_owned()];
        let record = command_record(&case.work);
        let why = format!("the work folder lock {} is no longer held", case.lock_path.display());
        let end = ended(
            &case.launch(&words, &unwatched()),
            &record,
            Err(NotRan::Setup(why.clone())),
            &Verdict::default(),
            &output,
        );
        assert_eq!(end, CommandEnd::Failed);
        assert_eq!(command_status(end), 1);
        assert!(case.record().exists(), "the record is kept once the lock is lost");
        let lines = said(&output, Stream::Err);
        assert_eq!(lines, [format!("gate: the gate failed while running the command: {why}")]);
    }

    /// The line of a command, or a cross build, a stop came before.
    fn stopped_before_start() -> String {
        format!("gate: the gate failed while running the command: the job {JOB} was stopped before the command started")
    }

    /// A sink that keeps every line and writes a stop marker once it is given the start marker, as a `box stop` that
    /// comes right after it does.
    struct StoppingSink {
        marker: PathBuf,
        lines: Mutex<Vec<String>>,
    }

    impl LineSink for StoppingSink {
        fn write_line(&self, _stream: Stream, line: &str) -> io::Result<()> {
            if line.starts_with("gate-remote-started:") {
                fs::write(&self.marker, format!("{JOB}\n"))?;
            }
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(unstamped(line).text.to_owned());
            Ok(())
        }
    }

    #[test]
    fn a_command_refused_by_the_marker_at_its_spawn_says_so_and_leaves_no_record() {
        let case = Case::new("stopped-spawn");
        let output = Arc::new(Output::new(StoppingSink {
            marker: PathBuf::from(format!("{}.stop", case.work)),
            lines: Mutex::default(),
        }));
        let status = case.run(&["/bin/sh", "-c", ": > ran"], &[], None, &output);
        assert_eq!(status, 1);
        let lines = output.sink().lines.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let said: Vec<&String> = lines
            .iter()
            .filter(|line| !is_process_line(line) && !line.starts_with("process lines: "))
            .collect();
        assert_eq!(said, [&started_line(NONCE), &stopped_before_start()]);
        assert!(!case.place.join("ran").exists(), "the command never ran");
        assert!(!case.record().exists() && !case.group_record().exists(), "no record is left");
    }

    #[test]
    fn a_marker_that_cannot_be_read_is_said_and_the_command_starts() {
        let case = Case::new("stopped-unread");
        fs::create_dir(format!("{}.stop", case.work)).expect("a folder takes the marker's name");
        let output = recording();
        assert_eq!(case.run(&["/bin/sh", "-c", ": > ran"], &[], None, &output), 0);
        let lines = said(&output, Stream::Err);
        let error = io::Error::from_raw_os_error(libc::EISDIR);
        let unread = format!("gate: remote cannot read the stop signal of job {JOB}: {error}; starting the command");
        assert_eq!(lines.first(), Some(&unread), "{lines:?}");
        assert_eq!(lines.get(1), Some(&started_line(NONCE)), "{lines:?}");
        assert!(case.place.join("ran").exists(), "the command ran");
    }

    #[test]
    fn a_program_that_does_not_exist_gives_127_and_leaves_no_record() {
        let case = Case::new("missing");
        let output = recording();
        let status = case.run(&["gate-box-no-such-program", "an-argument"], &[], None, &output);
        assert_eq!(status, 127);
        assert!(!case.record().exists(), "a command that never started leaves no record");
        let lines = said(&output, Stream::Err);
        assert!(
            lines.len() == 2 && lines[0] == started_line(NONCE) && lines[1].starts_with("gate: remote could not start gate-box-no-such-program: "),
            "{lines:?}"
        );
    }

    #[test]
    fn a_command_that_exits_127_itself_ended_of_itself_and_a_missing_program_never_started_both_status_127() {
        let case = Case::new("127-apart");
        let words = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect::<Vec<String>>();
        let exits = words(&["/bin/sh", "-c", "exit 127"]);
        let output = recording();
        let ran = run_command(&case.launch(&exits, &unwatched()), &output);
        assert_eq!(ran, CommandEnd::Exited(127), "{:?}", output.sink().lines());
        let missing = words(&["gate-box-no-such-program"]);
        let output = recording();
        let never = run_command(&case.launch(&missing, &unwatched()), &output);
        assert_eq!(never, CommandEnd::NotStarted, "{:?}", output.sink().lines());
        assert_eq!((command_status(ran), command_status(never)), (127, 127));
    }

    #[test]
    fn a_client_gone_before_the_spawn_gives_255_and_starts_nothing() {
        let case = Case::new("gone");
        let marker = case.base.join("ran");
        let output = Arc::new(Output::new(HungUpSink));
        let status = case.run(&["/usr/bin/touch", &marker.display().to_string()], &[], None, &output);
        assert_eq!(status, 255);
        assert!(!marker.exists(), "nothing started");
        assert!(!case.record().exists(), "no record");
    }

    #[test]
    fn a_removal_once_the_lock_name_was_replaced_leaves_the_other_run_s_record() {
        let case = Case::new("lock-replaced");
        fs::remove_file(&case.lock_path).expect("the lock's name is freed");
        fs::write(&case.lock_path, "").expect("another run's lock takes the name");
        fs::write(case.record(), "other").expect("the other run writes its record");
        let output = recording();
        removed_if_held(&command_record(&case.work), &case.lock, &output);
        assert_eq!(fs::read_to_string(case.record()).expect("the other run's record is kept"), "other");
        assert!(output.sink().lines().is_empty(), "nothing is said: {:?}", output.sink().lines());
    }

    #[test]
    fn a_removal_while_the_lock_is_held_removes_the_record() {
        let case = Case::new("lock-held");
        fs::write(case.record(), "ours").expect("the record is written");
        let output = recording();
        removed_if_held(&command_record(&case.work), &case.lock, &output);
        assert!(!case.record().exists(), "the record is removed");
        assert!(output.sink().lines().is_empty(), "nothing is said: {:?}", output.sink().lines());
    }

    /// Set in the child of [`a_command_whose_parent_ignores_term_still_dies_on_term_and_keeps_its_record`] that runs
    /// the case, so only that child ignores `SIGTERM`.
    const IGNORED_TERM: &str = "GATE_BOX_TEST_COMMAND_IGNORES_TERM";

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the spawn lock is the Windows gate's; this re-runs this test's own binary"
    )]
    fn a_command_whose_parent_ignores_term_still_dies_on_term_and_keeps_its_record() {
        if std::env::var_os(IGNORED_TERM).is_none() {
            let exe = std::env::current_exe().expect("the test binary's path is readable");
            let run = Command::new(exe)
                .args([
                    "--exact",
                    "command::tests::a_command_whose_parent_ignores_term_still_dies_on_term_and_keeps_its_record",
                ])
                .env(IGNORED_TERM, "1")
                .output()
                .expect("the test's own binary runs");
            let stdout = String::from_utf8_lossy(&run.stdout);
            assert!(
                run.status.success() && stdout.contains("1 passed"),
                "the child case did not run once and pass: {stdout}{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }
        let case = Case::new("term-ignored");
        let output = recording();
        // SAFETY: setting a disposition touches no memory; this process runs only this case, its parent having re-run
        // the binary for it.
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
        }
        let status = case.run(&["/bin/sh", "-c", "kill -TERM $$; exit 0"], &[], None, &output);
        assert_eq!(status, 143, "the command took TERM with its default action");
        assert!(case.record().exists(), "a signalled command keeps its record");
    }

    /// Set in the child of [`a_command_under_a_box_that_ignores_usr1_sees_it_at_its_default`] that runs the case, so
    /// only that child ignores `SIGUSR1`.
    const IGNORED_USR1: &str = "GATE_BOX_TEST_COMMAND_IGNORES_USR1";

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "the spawn lock is the Windows gate's; this re-runs this test's own binary"
    )]
    fn a_command_under_a_box_that_ignores_usr1_sees_it_at_its_default() {
        if std::env::var_os(IGNORED_USR1).is_none() {
            let exe = std::env::current_exe().expect("the test binary's path is readable");
            let run = Command::new(exe)
                .args([
                    "--exact",
                    "command::tests::a_command_under_a_box_that_ignores_usr1_sees_it_at_its_default",
                ])
                .env(IGNORED_USR1, "1")
                .output()
                .expect("the test's own binary runs");
            let stdout = String::from_utf8_lossy(&run.stdout);
            assert!(
                run.status.success() && stdout.contains("1 passed"),
                "the child case did not run once and pass: {stdout}{}",
                String::from_utf8_lossy(&run.stderr)
            );
            return;
        }
        let case = Case::new("usr1-ignored");
        let output = recording();
        // SAFETY: setting a disposition touches no memory; this process runs only this case, its parent having re-run
        // the binary for it.
        unsafe {
            libc::signal(libc::SIGUSR1, libc::SIG_IGN);
        }
        let status = case.run(&["/bin/sh", "-c", "kill -USR1 $$; exit 0"], &[], None, &output);
        assert_eq!(i32::from(status), 128 + libc::SIGUSR1, "the command took USR1 with its default action");
    }

    #[test]
    fn the_command_s_environment_has_the_login_path_the_payload_s_env_and_the_box_s_names_once() {
        let case = Case::new("environment");
        let output = recording();
        let env = [
            ("sharedcompilationid".to_owned(), "theirs".to_owned()),
            ("MY_VAR".to_owned(), "v".to_owned()),
        ];
        let words = ["/usr/bin/env".to_owned()];
        let launch = Launch {
            env: &env,
            login_path: Some("/login/first:/usr/bin:/bin"),
            tmp: Some("/tmp/gate.abcdefgh/"),
            ..case.launch(&words, &unwatched())
        };
        let status = command_status(run_command(&launch, &output));
        assert_eq!(status, 0);
        let lines = said(&output, Stream::Out);
        for wanted in [
            "PATH=/login/first:/usr/bin:/bin",
            "TMPDIR=/tmp/gate.abcdefgh/",
            "MY_VAR=v",
            "GATE_BOX_JOB=gate-remote-k-0123456789ab",
            "SharedCompilationId=gate-box-0123456789ab",
        ] {
            assert!(lines.iter().any(|line| line == wanted), "{wanted}: {lines:?}");
        }
        let named = lines
            .iter()
            .filter(|line| {
                line.split('=')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("SharedCompilationId"))
            })
            .count();
        assert_eq!(named, 1, "one name: {lines:?}");
    }

    #[test]
    fn a_program_on_the_login_path_is_found_there() {
        let case = Case::new("login-path");
        let bin = case.base.join("bin");
        fs::create_dir_all(&bin).expect("the tool folder is made");
        let tool = bin.join("gate-box-test-tool");
        fs::write(&tool, "#!/bin/sh\nexit 4\n").expect("the tool is written");
        fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the tool is made runnable");
        let output = recording();
        let login = format!("{}:/usr/bin:/bin", bin.display());
        let status = case.run(&["gate-box-test-tool"], &[], Some(&login), &output);
        assert_eq!(status, 4, "{:?}", output.sink().lines());
    }
}
