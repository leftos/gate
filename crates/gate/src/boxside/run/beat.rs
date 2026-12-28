//! The run's output lock, heartbeat pump, stop signal and folders: what the run shares while it runs.

use std::cell::Cell;
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use gate_args::BoxSeams;
use gate_watchdog::Pump;
use gate_win32::{Job, NamedEvent};
use gate_wire::load::builder_claim_lines;
use gate_wire::slots::{CRITICAL_LIMIT, critical_left, limit_passed_line};

use crate::boxside::forward::{ClientGone, OutputLock};
use crate::boxside::heartbeat;
use crate::boxside::run::{FAILED_STATUS, Look, Ran, STARTING_COMMAND, look};
use crate::boxside::slots;
use crate::boxside::stamping;
use crate::boxside::stop::Ending;
use crate::console::Console;
use crate::load::{self, Measuring, When};

#[cfg(doc)]
use crate::boxside::run::{pack_after_kill, started_at};

/// What the run goes on doing when the stop signal cannot be read before its end window.
const MEASURING_LOAD: &str = "measuring the load";

/// What the run writes besides its console lines: the lock every line on the box's own output takes, and the
/// heartbeat pump writing under it, `None` when it could not be started; the seams that may make the command's
/// console fail; and the job's stop signal, made once the work folder's lock is held.
pub(in crate::boxside) struct Beat<'a> {
    pub(in crate::boxside) lock: &'a OutputLock,
    /// The run's client-gone flag, which the heartbeat and every forwarded output of the run set and every wait reads.
    pub(in crate::boxside) gone: &'a ClientGone,
    pub(super) pump: Option<&'a Pump>,
    pub(super) seams: &'a BoxSeams,
    pub(in crate::boxside) stop: StopSignal<'a>,
    /// The load-adjusted seconds the box's ceiling counted for the last command it watched, set as that ceiling ends;
    /// `None` before any, for a command under no ceiling, and once the sampler failed.
    pub(super) adjusted: Cell<Option<f64>>,
    /// When the run verb started ([`started_at`]), which the pack after a kill measures the PC's backstop from
    /// ([`pack_after_kill`]).
    pub(super) started: Instant,
    /// When a critical run got the builder, in UTC, as its claim says; `None` for any other run.
    pub(super) admitted: Option<&'a str>,
    /// Whether the run's start load window was said, so an end window follows ([`Beat::load_end`]).
    pub(super) load_said: Cell<bool>,
}

impl Beat<'_> {
    /// What is left of the time a critical run may hold the builder ([`CRITICAL_LIMIT`], `--test-box-critical-limit-ms`),
    /// on the clock its claim was stamped by; `None` for any other run.
    pub(super) fn hold_left(&self) -> Option<Duration> {
        let limit = self.seams.critical_limit_ms.map_or(CRITICAL_LIMIT, Duration::from_millis);
        self.admitted.map(|admitted| critical_left(admitted, slots::now(self.seams), limit))
    }

    /// Says the load window of a critical run's start, just before its command starts: the machine's load over a window
    /// ([`load::WINDOW`], `--test-box-load-window-ms`) and the builder's other slot claims. Nothing for any other run,
    /// and nothing when less than the window's length is left of the hold or the run is stopped, which the existing
    /// checks then decide. `job` is the command's once it has one, `work` the run's work folder.
    pub(super) fn load_start(&self, job: Option<&Job>, work: &str, console: &mut Console) {
        if self.hold_left().is_some_and(|left| left >= self.window()) && !self.stopped(STARTING_COMMAND, console) {
            self.say_load(When::Start, job, work, console);
            self.load_said.set(true);
        }
    }

    /// Says the load window of a run's end as `watched` found it, for a run that said its start window, ran its
    /// command, was not stopped and whose client is still there.
    pub(super) fn load_end<E>(&self, job: &Job, work: &str, watched: &Result<Ran, E>, console: &mut Console) {
        if self.load_said.replace(false) && !matches!(watched, Ok(Ran::Gone)) && !self.client_gone() && !self.stopped(MEASURING_LOAD, console) {
            self.say_load(When::End, Some(job), work, console);
        }
    }

    /// Whether a stop came, the line saying the signal cannot be read, ending with `then`, said the first time under
    /// the output lock.
    fn stopped(&self, then: &str, console: &mut Console) -> bool {
        match self.stop.look(then) {
            Look::Stopped => true,
            Look::Go(unread) => {
                if let Some(line) = unread {
                    self.say(console, &line);
                }
                false
            }
        }
    }

    /// The length of each load window.
    fn window(&self) -> Duration {
        self.seams.load_window_ms.map_or(load::WINDOW, Duration::from_millis)
    }

    /// Measures the window `when` and says its lines in one hold of the output lock, measured outside it, so the
    /// heartbeat keeps beating meanwhile.
    fn say_load(&self, when: When, job: Option<&Job>, work: &str, console: &mut Console) {
        let processors = {
            let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
            crate::wait::processors(console)
        };
        let measuring = Measuring {
            pid: std::process::id(),
            start_ms: 0,
            root: Path::new(work),
            job,
            window: self.window(),
            interrupt: None,
        };
        let (mut lines, problems) = load::machine_block(when, &measuring, processors, self.seams.sampler_fail);
        lines.extend(builder_claim_lines(when, slots::claims_above(Path::new(work))));
        lines.extend(problems);
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        for line in &lines {
            stamping::err(console, line);
        }
    }

    /// Ends a critical run whose hold of the builder reached its limit before its command started: its line said, and
    /// [`FAILED_STATUS`].
    pub(super) fn hold_lasts(&self, console: &mut Console) -> Result<(), u32> {
        if self.hold_left().is_some_and(|left| left.is_zero()) {
            self.say(console, &limit_passed_line());
            return Err(FAILED_STATUS);
        }
        Ok(())
    }
}

/// The run's stop signal as the box looks at it ([`look`]): set is a stop, unset none, and one that cannot be read is
/// no stop, its line given only the first time in the run, however often the box looks.
pub(in crate::boxside) struct StopSignal<'a> {
    pub(super) event: &'a NamedEvent,
    /// The run's job, which the signal belongs to and its line names.
    pub(super) job: &'a str,
    /// Whether the line saying the signal cannot be read was said, shared by every look of the run at the signal.
    unread_said: Rc<Cell<bool>>,
}

impl<'a> StopSignal<'a> {
    /// The signal `event` of the job `job`, whose unreadable line is said once across every signal sharing
    /// `unread_said`: the run's own looks and each of its git waits.
    pub(in crate::boxside) fn sharing(event: &'a NamedEvent, job: &'a str, unread_said: &Rc<Cell<bool>>) -> StopSignal<'a> {
        StopSignal {
            event,
            job,
            unread_said: Rc::clone(unread_said),
        }
    }

    /// What a look at the signal finds, the line saying it cannot be read, ending with `then`, returned unsaid for the
    /// caller to say, and only the first time.
    pub(in crate::boxside) fn look(&self, then: &str) -> Look {
        self.looked(self.event.is_set(), then)
    }

    /// What a look that read `read` off the signal finds, as [`StopSignal::look`] says it.
    pub(super) fn looked(&self, read: io::Result<bool>, then: &str) -> Look {
        match look(|| read, self.job, then) {
            Look::Go(Some(_)) if self.unread_said.replace(true) => Look::Go(None),
            seen => seen,
        }
    }

    /// Whether a stop came, the line saying the signal cannot be read, ending with `then`, said the first time.
    pub(in crate::boxside) fn seen(&self, then: &str, console: &mut Console) -> bool {
        match self.look(then) {
            Look::Stopped => true,
            Look::Go(unread) => {
                if let Some(line) = unread {
                    stamping::err(console, &line);
                }
                false
            }
        }
    }
}

impl Beat<'_> {
    /// Whether the run's [`ClientGone`] is set: the client's connection is gone.
    pub(in crate::boxside) fn client_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// How long the run waits for the dotnet tool restore lock: `usual`, or what `--test-box-lock-wait-ms` says.
    pub(in crate::boxside) fn lock_wait(&self, usual: Duration) -> Duration {
        self.seams.lock_wait_ms.map_or(usual, Duration::from_millis)
    }

    /// `ending`, the dotnet tool restore's job's, with the processes `--test-box-kill-leaves` says it left when that is given.
    pub(in crate::boxside) fn restore_ending(&self, ending: Ending) -> Ending {
        match self.seams.kill_leaves {
            Some(left) => Ending {
                left: usize::try_from(left).unwrap_or(usize::MAX),
                ..ending
            },
            None => ending,
        }
    }

    /// Has the heartbeat count the CPU of `job` from now on, and the WSL VM's too for a `wsl` command.
    pub(super) fn watch(&self, job: &Arc<Job>, wsl: bool) {
        if let Some(pump) = self.pump {
            pump.watch(heartbeat::job_cpu(Arc::clone(job), wsl));
        }
    }

    /// Has the heartbeat write every period again.
    pub(super) fn unwatch(&self) {
        if let Some(pump) = self.pump {
            pump.unwatch();
        }
    }

    /// Says `line` on stderr holding the box's output lock, so it never lands inside a heartbeat or a forwarded line.
    pub(in crate::boxside) fn say(&self, console: &mut Console, line: &str) {
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        stamping::err(console, line);
    }

    /// Says the protocol `line` on stderr exactly as it is, holding the box's output lock as [`Beat::say`] does.
    pub(in crate::boxside) fn say_protocol(&self, console: &mut Console, line: &str) {
        let _held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        stamping::protocol(console, line);
    }
}

/// The work folder and the folder below it the command runs in, both full paths.
pub(in crate::boxside) struct Folders<'a> {
    pub(in crate::boxside) work: &'a Path,
    pub(in crate::boxside) place: &'a Path,
}
