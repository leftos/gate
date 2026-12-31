//! The watch over a running call: its clocks, its hang hint, its progress lines and its end.

use std::cell::Cell;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use gate_win32::{Interrupt, Job, Running};

use super::called::{CallEnd, Received};
use super::heard::Progress;
use super::limits::Watch;
use super::{End, PAUSE_STEP};
use crate::durations::{Usual, hang_hint};
use crate::remote::launch::{DRAIN, KILL_WAIT, KILLED};
use crate::remote::outputs;

/// What watching a call came to: how it ended, with what the looks at the bytes its job wrote found, or why it could not
/// be watched; and the run call's hang hint once said, or why it could not be said, which stands either way.
pub(super) struct Watching {
    pub(super) ended: Result<(CallEnd, Looks), End>,
    pub(super) hinted: Option<Result<String, String>>,
}

/// The hang hint a routed run says once its command has run 3x its usual p90: that p90, the log the hint is written to
/// beside stderr, the phase the call watched is, and the builder's alias the phase names.
#[derive(Clone, Copy)]
pub(super) struct RunHang<'w> {
    pub(super) usual: Usual,
    pub(super) log: &'w Path,
    pub(super) phase: HangPhase,
    pub(super) builder: &'w str,
}

/// The phase of a routed run a call's hang hint names: the run call, whose command counts from the box's start marker
/// it hears, or the outputs pull, whose run counts from `counted_from`, the start marker the run call heard then (the
/// pull's start under `--test-remote-hint-from-pull`), and whose own time counts from the pull's start,
/// `pull_started`, however many times its call was made, and whose words name what it brings (`bringing`).
#[derive(Clone, Copy)]
pub(super) enum HangPhase {
    Running,
    Pulling {
        counted_from: Instant,
        pull_started: Instant,
        bringing: outputs::Bringing,
    },
}

impl HangPhase {
    /// How long, now, the run has run and the phase has, with the words naming the phase, for the call whose `progress`
    /// the watch reads: the run call's command and phase both since the box's start marker, `None` before it came; the
    /// outputs pull's run since `counted_from` and its phase since `pull_started`, both from one look at the clock, never
    /// since the call's own start.
    pub(super) fn times(self, progress: &Progress) -> Option<(Duration, String, Duration)> {
        match self {
            HangPhase::Running => {
                let running = progress.since_started()?;
                Some((running, "running on".to_owned(), running))
            }
            HangPhase::Pulling {
                counted_from,
                pull_started,
                bringing,
            } => {
                let now = Instant::now();
                Some((
                    now.saturating_duration_since(counted_from),
                    bringing.pulling_from(),
                    now.saturating_duration_since(pull_started),
                ))
            }
        }
    }
}

/// The outputs pull an outputs call is: the archive's size in bytes, when the box said it, and when the pull started,
/// which its end line and the hang hint's phase both count from; and what it brings, which its progress line names.
#[derive(Clone, Copy)]
pub(in crate::remote) struct Pull {
    pub(in crate::remote) total: Option<u64>,
    pub(in crate::remote) started: Instant,
    pub(in crate::remote) bringing: outputs::Bringing,
    /// For a fetch after the PC's own cut of the run call, how long its outputs call asks the box to wait for the run's
    /// pack (`CutWaitMs`); such a call never asks for a data channel. `None` for every other pull.
    pub(in crate::remote) cut_wait: Option<Duration>,
}

/// The progress an outputs call's watch says of its pull, whose size, start and what it brings it carries ([`Pull`]):
/// how often it says it, the log it is written to beside stderr, and the pull's one count of the periods said, which
/// every call of the pull reads and advances.
#[derive(Clone, Copy)]
pub(super) struct PullWatch<'w> {
    pub(super) total: Option<u64>,
    pub(super) started: Instant,
    pub(super) bringing: outputs::Bringing,
    pub(super) every: Duration,
    pub(super) log: &'w Path,
    pub(super) periods_said: &'w Cell<u128>,
}

impl PullWatch<'_> {
    /// Whether a progress line is due `elapsed` after the pull's start: a whole period has passed that the pull's count
    /// does not hold yet, which it then holds, so a tick that comes late past more than one finds one line due, and a call
    /// made again finds none due of the periods an earlier call of the pull said.
    pub(super) fn due(&self, elapsed: Duration) -> bool {
        let periods = elapsed.as_nanos() / self.every.as_nanos().max(1);
        if periods <= self.periods_said.get() {
            return false;
        }
        self.periods_said.set(periods);
        true
    }
}

/// What the looks at the bytes a capped call's job wrote found: the count at the last look that succeeded, and the
/// line saying the first look that failed; for a call the watch cut, what a raw copy of its output had written into its
/// sink by then; and why the first progress line of an outputs pull could not be said.
#[derive(Default)]
pub(super) struct Looks {
    pub(super) written: Option<u64>,
    pub(super) unread: Option<String>,
    pub(super) received: Option<Received>,
    pub(super) unsaid: Option<String>,
}

/// What the looks at the bytes a call's feeder wrote to its standard input found: the count at the last look, and
/// when a look last found it grown, the call's start before any did. The put's stall counts its silence: its archive
/// goes out on that input, and nothing says whether ssh's socket sends count among its job's writes.
pub(super) struct Sending {
    count: u64,
    moved: Instant,
}

impl Sending {
    /// No byte seen yet, the call having `begun` then.
    pub(super) fn new(begun: Instant) -> Sending {
        Sending { count: 0, moved: begun }
    }

    /// How long, at `now`, the feeder has written nothing, `count` bytes being written so far.
    pub(super) fn quiet(&mut self, count: u64, now: Instant) -> Duration {
        if count > self.count {
            self.count = count;
            self.moved = now;
        }
        now.saturating_duration_since(self.moved)
    }

    /// How long, at `now`, the put has been silent: while its feeder still writes, `count` bytes written so far, the
    /// shorter of the feeder's silence and its output's, `heard` ago; once the feeder has `finished`, never, since the
    /// box installs the archive without a word and the transfer ceiling alone watches it then.
    pub(super) fn idle(&mut self, count: u64, finished: bool, heard: Duration, now: Instant) -> Duration {
        let quiet = self.quiet(count, now);
        if finished { Duration::ZERO } else { quiet.min(heard) }
    }
}

/// What a call's feeder has done, shared with its watch: the bytes it has written to the call's standard input, and
/// whether it has finished writing and closed it.
#[derive(Default)]
pub(super) struct Feeding {
    pub(super) sent: AtomicU64,
    pub(super) finished: AtomicBool,
}

/// A started call the client watches: its process and job, when its streams last sent a byte, how many bytes its feeder
/// wrote to its standard input, the channel each of its two readers says its end on, its program as shown, the routed
/// run's hang hint while it is still to be said, and, for an outputs call, the pull's progress it says.
pub(super) struct Watched<'w> {
    pub(super) running: &'w Running,
    pub(super) job: &'w Job,
    pub(super) progress: &'w Progress,
    pub(super) feeding: &'w Feeding,
    pub(super) readers: &'w Receiver<()>,
    pub(super) shown: &'w str,
    pub(super) hang: Option<RunHang<'w>>,
    pub(super) pull: Option<PullWatch<'w>>,
}

impl Watched<'_> {
    /// Watches the call as `watch` says until both its readers ended and it exited: how it ended, and the line saying
    /// the first look at the bytes its job wrote that failed, which cuts nothing; the attempt's interrupt when the
    /// console `interrupt` ended it. A fetch with a cap has those bytes looked at on each tick and once more after its
    /// exit, so a fetch that ends between two ticks is found past its cap too. `raise`, when given, is raised once the
    /// call sent its first byte, as a Ctrl+C would be; at the first look for a call a Ctrl+C does not end, which has no
    /// output to wait for. The run call's hang hint, once said, is kept however the watch ends.
    pub(super) fn watch(self, watch: Watch, interrupt: Option<Interrupt>, raise: Option<Interrupt>) -> Watching {
        let mut hinted = None;
        let ended = self.until_ended(watch, interrupt, raise, &mut hinted);
        Watching { ended, hinted }
    }

    /// The watch's loop ([`Watched::watch`]), which keeps the run call's hang hint in `hinted` once it is said. The
    /// call's clocks count from where [`Progress::opens`] says.
    fn until_ended(
        &self,
        watch: Watch,
        interrupt: Option<Interrupt>,
        mut raise: Option<Interrupt>,
        hinted: &mut Option<Result<String, String>>,
    ) -> Result<(CallEnd, Looks), End> {
        let begun = Instant::now();
        let tick = watch.tick();
        let mut open = 2;
        let mut looks = Looks::default();
        let mut sending = Sending::new(begun);
        loop {
            if hinted.is_none() {
                *hinted = self.hint_if_hung();
            }
            self.say_progress(&mut looks);
            if open == 0
                && let Some(code) = self.running.wait(Duration::ZERO).map_err(|error| cannot_wait(self.shown, &error))?
            {
                let over = watch.over(self.written(watch, &mut looks));
                let ended = over.map_or(CallEnd::Exited(code.cast_signed()), CallEnd::ExitedOver);
                return Ok((ended, looks));
            }
            if self.interrupted(watch, interrupt, &mut raise) {
                let ended = CallEnd::Interrupted(self.end(open));
                return Ok((ended, looks));
            }
            let written = self.written(watch, &mut looks);
            // Read before the idle time, so a line found logged comes with its own byte's mark, never an older one.
            let opens = self.progress.opens();
            let now = Instant::now();
            let (from, idle) = opens.clocks(now, begun, self.idle(watch, &mut sending, now));
            if let Some(cut) = watch.cut(now, from, idle, self.progress.raised(), written) {
                looks.received = Some(Received {
                    bytes: self.progress.received(),
                    after: now.saturating_duration_since(self.progress.begun),
                });
                let ended = CallEnd::Cut(cut, self.end(open));
                return Ok((ended, looks));
            }
            open -= self.readers_ended(open, tick);
        }
    }

    /// Raises `raise` once, taking it, when the call has sent its first byte, or at once for a call a Ctrl+C does not
    /// end, which has no output to wait for; then whether the console `interrupt` has ended the call watched as `watch`.
    fn interrupted(&self, watch: Watch, interrupt: Option<Interrupt>, raise: &mut Option<Interrupt>) -> bool {
        if (self.progress.heard_any() || !watch.interruptible())
            && let Some(interrupt) = raise.take()
        {
            interrupt.raise();
        }
        watch.interruptible() && interrupt.is_some_and(Interrupt::is_raised)
    }

    /// How long, at `now`, the call watched as `watch` has been silent: a put as its feeder's [`Sending::idle`] says,
    /// since it sends; any other call since its output's last byte.
    fn idle(&self, watch: Watch, sending: &mut Sending, now: Instant) -> Duration {
        match watch {
            Watch::Put(_) => sending.idle(
                self.feeding.sent.load(Ordering::Relaxed),
                self.feeding.finished.load(Ordering::Acquire),
                self.progress.idle(),
                now,
            ),
            _ => self.progress.idle(),
        }
    }

    /// Says the routed run's hang hint, on stderr and in the log, once its command has been running 3x its usual p90,
    /// counted from the box's start marker, naming the phase the call is and how long it has run: the run call's
    /// `running on {builder}` since that marker, the outputs pull's `pulling outputs from {builder}` since the pull's
    /// start, before its first call. The line said, or why it could not be said; `None` before then, and for every other call.
    fn hint_if_hung(&self) -> Option<Result<String, String>> {
        let hang = self.hang?;
        let (running, phase, during) = hang.phase.times(self.progress)?;
        let phase = format!("{phase} {}", hang.builder);
        let line = hang_hint(running.as_secs_f64(), hang.usual, &phase, during.as_secs_f64())?;
        Some(super::say(hang.log, &[&line], io::stderr().lock()).map(|()| line))
    }

    /// Says an outputs pull's progress line ([`outputs::progress_line`]), on stderr and in the log, when one is due
    /// ([`PullWatch::due`]), its elapsed time and rate counted from the pull's start, before its first call, and every
    /// figure on it from one look at that time and one at the bytes received. Why the first line could not be said is kept
    /// in `looks`. Nothing for every other call.
    fn say_progress(&self, looks: &mut Looks) {
        let Some(pull) = self.pull else {
            return;
        };
        let elapsed = pull.started.elapsed();
        if !pull.due(elapsed) {
            return;
        }
        let line = outputs::progress_line(pull.bringing, self.progress.received(), pull.total, elapsed);
        if let Err(why) = super::say(pull.log, &[&line], io::stderr().lock()) {
            looks.unsaid.get_or_insert(why);
        }
    }

    /// The bytes the call's job has written, looked at only when `watch` caps them, and kept in `looks`; `None` when
    /// it does not, or when the look failed, whose first failure's line `looks` keeps.
    fn written(&self, watch: Watch, looks: &mut Looks) -> Option<u64> {
        watch.byte_cap()?;
        match self.job.written_bytes() {
            Ok(bytes) => {
                looks.written = Some(bytes);
                Some(bytes)
            }
            Err(error) => {
                looks
                    .unread
                    .get_or_insert_with(|| format!("gate: cannot read the bytes {} wrote: {error}", self.shown));
                None
            }
        }
    }

    /// Waits at most `tick` for one of the `open` readers to end: how many did.
    fn readers_ended(&self, open: usize, tick: Duration) -> usize {
        if open == 0 {
            thread::sleep(PAUSE_STEP.min(tick));
            return 0;
        }
        match self.readers.recv_timeout(tick) {
            Ok(()) => 1,
            Err(RecvTimeoutError::Timeout) => 0,
            Err(RecvTimeoutError::Disconnected) => open,
        }
    }

    /// Ends every process of the call's job and waits [`KILL_WAIT`] for its own, then gives its `open` readers [`DRAIN`]
    /// to end, and stops waiting on them: a process outside the job may still hold their pipes. What went wrong, if
    /// anything.
    fn end(&self, open: usize) -> Option<String> {
        let shown = self.shown;
        if let Err(error) = self.job.terminate(KILLED.cast_unsigned()) {
            return Some(format!("cannot end {shown}: {error}"));
        }
        match self.running.wait(KILL_WAIT) {
            Ok(Some(_)) => {}
            Ok(None) => return Some(format!("{shown} did not end within {} s of its kill", KILL_WAIT.as_secs())),
            Err(error) => return Some(format!("cannot wait for {shown}: {error}")),
        }
        let deadline = Instant::now() + DRAIN;
        let mut open = open;
        while open > 0 {
            match self.readers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(()) => open -= 1,
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        None
    }
}

fn cannot_wait(shown: &str, error: &io::Error) -> End {
    End::Failed(format!("cannot wait for {shown}: {error}"))
}
