//! The limits of a run's calls, and the watch each call is under.

use std::time::{Duration, Instant};

use super::heard::Raised;
use crate::remote::watchdog::{self, Cut, Kill};

/// The ceiling of each transfer, whatever `--timeout` says: the setup up to the end of the push, counted from the
/// attempt's start; the inputs' diff and put calls, and each fetch after the run call, the sync-back's and the
/// outputs', each counted from its own start.
pub(in crate::remote) const TRANSFER_CEILING: Duration = Duration::from_mins(30);

/// The least backstop of a critical run's run call: a minute past the 660 s after which the box counts its hold as over,
/// however short the run's own ceiling, as the checkout before its command counts too.
const CRITICAL_BACKSTOP: Duration = Duration::from_secs(gate_wire::slots::CRITICAL_LIMIT.as_secs() + 60 + 60);

/// The attempt's clock, which the setup's calls count on, and the limits the client's calls are watched by: the stall window; the
/// command's ceiling, `--timeout`, which the box counts in load-adjusted time and the backstop line names; the run
/// call's backstop, which only the run call is cut at; the transfer ceiling, which the setup's calls and each fetch
/// after the run call are cut at; and the bound of the bounded calls, the `stop` and the `boot`.
#[derive(Clone, Copy, Debug)]
pub(in crate::remote) struct Limits {
    pub(super) started: Instant,
    pub(super) stall: Duration,
    pub(super) command: Duration,
    pub(super) backstop: Duration,
    pub(super) transfer: Duration,
    pub(super) bound: Duration,
    /// Where a fetch's or a put's transfer ceiling counts from when not from its own start: the first attempt's start
    /// of a transfer after the command that is made again ([`Attempt::transfer_call`](super::Attempt::transfer_call)),
    /// whose attempts share one ceiling.
    pub(super) transfer_from: Option<Instant>,
}

impl Limits {
    /// The limits of an attempt starting now: the stall window `stall`, the command's ceiling of `timeout` seconds, the
    /// backstop of `backstop_ms` milliseconds when the client's seam gives one, else the ceiling's own, for a `critical` run
    /// no less than [`CRITICAL_BACKSTOP`], the transfer ceiling and the bounded calls' `bound`.
    pub(super) fn starting((timeout, critical): (u64, bool), stall: Duration, backstop_ms: Option<u64>, bound: Duration) -> Limits {
        let least = if critical { CRITICAL_BACKSTOP } else { Duration::ZERO };
        Limits {
            started: Instant::now(),
            stall,
            command: Duration::from_secs(timeout),
            backstop: backstop_ms.map_or_else(|| watchdog::backstop(timeout).max(least), Duration::from_millis),
            transfer: TRANSFER_CEILING,
            bound,
            transfer_from: None,
        }
    }

    /// Why a setup call watched by these limits is killed at `now`, nothing having come from it for `idle`: stalled
    /// once silent for the stall window, else cut at the transfer ceiling counted from [`Limits::started`]; `None`
    /// while it may run on.
    fn setup_cut(self, now: Instant, idle: Duration) -> Option<Cut> {
        let elapsed = now.saturating_duration_since(self.started);
        match watchdog::kill(idle, elapsed, self.stall, self.transfer)? {
            Kill::Stalled => Some(Cut::Watchdog(Kill::Stalled)),
            Kill::Backstop => Some(Cut::Ceiling(self.transfer)),
        }
    }
}

/// `--test-remote-watch-call`: the one call, `preflight`, `push`, `inputs-diff` (the inputs' diff call), `inputs` (the
/// inputs' put call), `run`, `ls-remote`, `fetch` or `outputs`, that the ceiling of `--test-remote-timeout-ms` applies
/// to, for any call but `run`, counted from its own start: its transfer ceiling. For `ls-remote`, which has a deadline
/// rather than a stall window, the ceiling is that deadline. Whether `--test-stall-ms` is its stall window too,
/// [`stall_seam`] says.
#[derive(Clone, Copy)]
pub(super) struct OneCall<'c> {
    pub(super) name: &'c str,
    pub(super) ceiling: Option<Duration>,
}

/// The stall window of `--test-stall-ms` when it is one call's alone: the call's name, and the window.
pub(super) type OneStall<'c> = (&'c str, Duration);

/// Where the window `stall_ms` of `--test-stall-ms` applies: the whole run's window, in milliseconds, or one call's,
/// which leaves every other call the run's own `--stall`. With `--test-remote-cut-from-line` given (`from_line`) it is
/// the run call's, whatever call is watched: only that call's clocks wait for the line, so a short window on any other
/// would cut it on a loaded machine. Without it, it is the call's that `--test-remote-watch-call` names, `one`, and the
/// whole run's when that names none.
pub(super) fn stall_seam(stall_ms: Option<u64>, one: Option<&str>, from_line: bool) -> (Option<u64>, Option<OneStall<'_>>) {
    match if from_line { Some("run") } else { one } {
        Some(name) => (None, stall_ms.map(|millis| (name, Duration::from_millis(millis)))),
        None => (stall_ms, None),
    }
}

/// How a call is watched while it runs.
#[derive(Clone, Copy, Debug)]
pub(in crate::remote) enum Watch {
    /// By the run's watchdog under these limits: killed once it sent nothing for the stall window, or it outlived the
    /// run call's backstop counted from its own start, so a call made again after one that failed before the banner,
    /// and the pause before it, count nothing against it: the run call.
    Run(Limits),
    /// Killed once it sent nothing for the stall window of these limits, or at the transfer ceiling counted from the
    /// attempt's start: the setup's calls, the preflight and the push.
    Setup(Limits),
    /// Killed once it sent nothing for the stall window of these limits, or at the transfer ceiling counted from its own
    /// start, or from its transfer's first attempt when it is made again ([`Watch::counted_from`]), or once its job
    /// wrote more bytes than the cap when it has one: the sync-back's fetch, the outputs call, and the inputs' diff
    /// call, which has no cap.
    Fetch(Limits, Option<u64>),
    /// Killed once, while its feeder still writes the archive, neither a byte was fed nor one of its output came for
    /// the stall window of these limits, or at the transfer ceiling counted from its own start, which alone watches it
    /// once the feeder has finished: the inputs' put call, whose archive goes the other way and whose box installs it
    /// without a word.
    Put(Limits),
    /// Killed once it ran for this long.
    Deadline(Duration),
    /// As [`Watch::Deadline`], but a Ctrl+C does not end it: the bounded calls, the `stop`, made after one, and the
    /// `boot`.
    Bounded(Duration),
}

impl Watch {
    /// Why a call watched so, started at `begun`, is killed at `now`, nothing having come from it for `idle`, with
    /// what its readers have `raised`, and the bytes its job has `written`, `None` when they were not read; `None`
    /// while it may run on. A raised line past the line cap comes first, then a raw copy past its archive cap, then a
    /// fetch's job bytes past its cap, then its clocks.
    pub(super) fn cut(self, now: Instant, begun: Instant, idle: Duration, raised: Raised, written: Option<u64>) -> Option<Cut> {
        if let Some(cut) = raised.cut() {
            return Some(cut);
        }
        if let Some(cut) = self.over(written) {
            return Some(cut);
        }
        match self {
            Watch::Run(limits) => {
                let elapsed = now.saturating_duration_since(begun);
                watchdog::kill(idle, elapsed, limits.stall, limits.backstop).map(Cut::Watchdog)
            }
            Watch::Setup(limits) => limits.setup_cut(now, idle),
            Watch::Fetch(limits, _) | Watch::Put(limits) if idle >= limits.stall => Some(Cut::Silent(limits.stall)),
            Watch::Fetch(limits, _) | Watch::Put(limits) => {
                let from = limits.transfer_from.unwrap_or(begun);
                (now.saturating_duration_since(from) >= limits.transfer).then_some(Cut::Ceiling(limits.transfer))
            }
            Watch::Deadline(limit) | Watch::Bounded(limit) => (now.saturating_duration_since(begun) >= limit).then_some(Cut::Late(limit)),
        }
    }

    /// The cut of a call watched so whose job has `written` bytes: [`Cut::TooBig`] once a fetch with a cap wrote more
    /// than it; `None` for any other call, and when the bytes were not read.
    pub(super) fn over(self, written: Option<u64>) -> Option<Cut> {
        match (self, written) {
            (Watch::Fetch(_, Some(cap)), Some(bytes)) if bytes > cap => Some(Cut::TooBig(cap)),
            _ => None,
        }
    }

    /// The most bytes the job of a call watched so may write: a fetch's cap; `None` for any other call.
    pub(super) fn byte_cap(self) -> Option<u64> {
        match self {
            Watch::Fetch(_, cap) => cap,
            Watch::Run(_) | Watch::Setup(_) | Watch::Put(_) | Watch::Deadline(_) | Watch::Bounded(_) => None,
        }
    }

    /// The watch of one attempt of a transfer after the command whose first attempt began at `first`: a fetch's
    /// transfer ceiling counts from then, so every attempt shares it; any other watch as it is.
    pub(super) fn counted_from(self, first: Instant) -> Watch {
        match self {
            Watch::Fetch(mut limits, cap) => {
                limits.transfer_from = Some(first);
                Watch::Fetch(limits, cap)
            }
            other => other,
        }
    }

    /// The transfer ceiling a call watched so is cut at: a fetch's; `None` for a call [`Attempt::transfer_call`](super::Attempt::transfer_call) makes
    /// with any other watch, a deadline's.
    pub(super) fn transfer_ceiling(self) -> Option<Duration> {
        match self {
            Watch::Fetch(limits, _) => Some(limits.transfer),
            Watch::Run(_) | Watch::Setup(_) | Watch::Put(_) | Watch::Deadline(_) | Watch::Bounded(_) => None,
        }
    }

    /// How long the client waits between two looks at a call watched so.
    pub(super) fn tick(self) -> Duration {
        match self {
            Watch::Run(limits) | Watch::Setup(limits) | Watch::Fetch(limits, _) | Watch::Put(limits) => watchdog::tick(limits.stall),
            Watch::Deadline(limit) | Watch::Bounded(limit) => watchdog::tick(limit),
        }
    }

    /// Whether a Ctrl+C ends the call: every call's but a bounded one's.
    pub(super) fn interruptible(self) -> bool {
        !matches!(self, Watch::Bounded(_))
    }
}

#[cfg(all(test, feature = "test-seams"))]
impl Limits {
    /// Limits no test reaches, the bounded calls' bound aside: an hour for the stall window and the ceiling.
    pub(super) fn for_tests() -> Limits {
        Limits {
            started: Instant::now(),
            stall: Duration::from_secs(3600),
            command: Duration::from_secs(3600),
            backstop: Duration::from_secs(3600),
            transfer: Duration::from_secs(3600),
            bound: Duration::from_secs(30),
            transfer_from: None,
        }
    }
}
