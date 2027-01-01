//! What a call's readers heard: the builder's protocol lines, and the progress they mark.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gate_state::FallbackReason;
use gate_win32::Interrupt;
use gate_wire::stamp::{self, Tag};
use gate_wire::{back_none_line, channel_prefix, checkout_prefix};
use regex::Regex;

use super::called::Tagged;
use super::reader::{adjusted_seconds, is_heartbeat, peak_commit_bytes, whole_code};
use crate::boxside::outputs::NAMES_SKIPPED;
use crate::remote::drain::{Drain, DrainLine};
use crate::remote::outputs;
use crate::remote::syncback;
use crate::remote::watchdog::{self, Cut, Kept};
use crate::remote::{
    BoxKill, CpuUsed, Refusal, adjusted_prefix, cpu_prefix, cpu_used, killed_line, peak_commit_prefix, refused_line, started_line, status_prefix,
};

/// What one call's two streams said so far, kept for the call's end, each line cut to the cap: whether it wrote on
/// standard output, its first and last standard error lines, its last standard error lines that are the box's outputs
/// line and its back commits line, whether a standard error line was the box's no-back-commit protocol line for the
/// run, whether a standard error line said the box skipped outputs for names
/// ([`NAMES_SKIPPED`]), whether the box said the run's start marker and the refusal its first tag named, its last
/// lines, and the first problem reading them.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact the call's streams said, read by name; no two form a state machine"
)]
pub(super) struct Heard {
    pub(super) kept: Kept,
    pub(super) output_seen: bool,
    pub(super) first_error: Option<String>,
    pub(super) last_error: Option<String>,
    pub(super) outputs: Option<outputs::OutputsLines>,
    pub(super) back_commits: Option<String>,
    pub(super) back_commit_none: bool,
    pub(super) names_skipped: bool,
    pub(super) cross_not_brought_back: bool,
    pub(super) started: bool,
    pub(super) refused: Option<Tagged>,
    pub(super) drain: Option<Drain>,
    pub(super) box_killed: Option<BoxKill>,
    pub(super) adjusted: Option<f64>,
    /// The largest figure the box's peak commit lines said, in bytes.
    pub(super) peak_commit: Option<u64>,
    /// The figure the box's last CPU line said.
    pub(super) cpu: Option<CpuUsed>,
    /// The whole exit code the box's last status line said.
    pub(super) whole: Option<u32>,
    /// The port the box's data channel line for the call named, the first when it said more than one.
    pub(super) channel_port: Option<u16>,
    /// Its last standard error line saying what the box sent over a data channel.
    pub(super) channel_sent: Option<String>,
    pub(super) problem: Option<String>,
    /// `--test-remote-interrupt-at kill-tag`: the console interrupt raised once, as the run call's first kill tag is
    /// heard; `None` for every other call, and once raised.
    pub(super) raise_at_kill: Option<Interrupt>,
}

impl Heard {
    /// Keeps one `line` of standard error when `error`, else of standard output, cut to the cap: a heartbeat, and the
    /// box's start marker, refusal tag, kill tag, adjusted line, peak commit line, CPU line, status line or no-back-commit line its
    /// reader read the line as, `protocol`, only mark the first error line, the latter marking the run started, refused,
    /// killed by the box, its load-adjusted seconds, its peak committed memory, its CPU, its whole exit code, or that its command
    /// left the tree as the snapshot had it ([`Heard::marked`]).
    pub(super) fn record(&mut self, line: &str, error: bool, protocol: Option<Protocol>) {
        let line = watchdog::truncated(line);
        if error {
            self.first_error.get_or_insert_with(|| line.to_owned());
        } else {
            self.output_seen = true;
        }
        if let Some(protocol) = protocol {
            self.marked(protocol);
            return;
        }
        if error && is_heartbeat(line) {
            return;
        }
        if error && line.contains(CHANNEL_SENT) {
            self.channel_sent = Some(line.to_owned());
        }
        self.kept_line(line, error);
    }

    /// Keeps the PC's line `said` for a checkout line of the box's standard error, stamped with the box's own moment: the
    /// error lines read its text, the lines kept for the log the whole of it, so a run here after a fallback logs it on
    /// the box's clock.
    pub(super) fn record_checkout(&mut self, said: &str) {
        let text = stamp::unstamped(said).text;
        self.first_error.get_or_insert_with(|| text.to_owned());
        self.last_error = Some(text.to_owned());
        self.kept.push(said);
    }

    /// Marks what the box's line read as `protocol` says: the run started, its first refusal, its last kill tag, its last
    /// load-adjusted seconds, its largest peak committed memory, its last CPU figure, its last whole exit code. The first
    /// kill tag raises the interrupt [`Heard::raise_at_kill`] holds.
    fn marked(&mut self, protocol: Protocol) {
        match protocol {
            Protocol::Started => self.started = true,
            Protocol::Refused(reason) => {
                self.refused.get_or_insert(Tagged::Fallback(reason));
            }
            Protocol::SentRefused => {
                self.refused.get_or_insert(Tagged::Sent);
            }
            Protocol::Drain => {
                self.refused.get_or_insert(Tagged::Drain);
                self.drain.get_or_insert_with(Drain::default);
            }
            Protocol::DrainLine(line) => {
                if let Some(drain) = &mut self.drain {
                    *drain = drain.with(line);
                }
            }
            Protocol::Killed(kill) => {
                self.box_killed = Some(kill);
                if let Some(interrupt) = self.raise_at_kill.take() {
                    interrupt.raise();
                }
            }
            Protocol::Adjusted(seconds) => self.adjusted = Some(seconds),
            Protocol::PeakCommit(bytes) => self.peak_commit = self.peak_commit.max(Some(bytes)),
            Protocol::Cpu(used) => self.cpu = Some(used),
            Protocol::Status(code) => self.whole = Some(code),
            Protocol::BackNone => self.back_commit_none = true,
            Protocol::Channel(port) => {
                self.channel_port.get_or_insert(port);
            }
            Protocol::ChannelRefused => {
                self.refused.get_or_insert(Tagged::Channel);
            }
        }
    }

    /// Keeps `line`, already cut, of standard error when `error`: the last error line, the outputs line and the size line
    /// heard just before it, the back commits line and the skipped names it may be, and the line among those kept for the log.
    fn kept_line(&mut self, line: &str, error: bool) {
        let previous = if error { self.last_error.replace(line.to_owned()) } else { None };
        outputs::keep_outputs_lines(&mut self.outputs, previous.as_deref(), line, error);
        syncback::keep_back_commits_line(&mut self.back_commits, line, error);
        self.names_skipped |= error && line.starts_with(NAMES_SKIPPED);
        self.kept.push(line);
    }

    /// Keeps `problem` unless one came first.
    pub(super) fn failed(&mut self, problem: String) {
        self.problem.get_or_insert(problem);
    }
}

/// When a call's streams last sent a byte, whether they sent any, whether a capped one sent a line past the cap, and
/// the cap a raw copy of its standard output passed: what the watcher reads, with no lock and no wait on a reader's
/// writes.
pub(super) struct Progress {
    pub(super) begun: Instant,
    /// Milliseconds from `begun` to the last byte.
    pub(super) last_byte: AtomicU64,
    any: AtomicBool,
    too_long: AtomicBool,
    /// The cap a raw copy of the call's standard output passed, 0 until one did: every cap is above 0.
    passed: AtomicU64,
    /// The bytes a raw copy of the call's standard output has written into its sink.
    received: AtomicU64,
    /// Milliseconds from `begun` to the last byte a raw copy wrote into its sink, [`NOT_STARTED`] until one did.
    last_received: AtomicU64,
    /// Milliseconds from `begun` to the box's start marker of the run, [`NOT_STARTED`] until it came.
    started: AtomicU64,
    /// `--test-remote-cut-from-line`: the text of the line the call's clocks wait for; `None` without the seam, and for
    /// every call but the run call.
    pub(super) cut_from: Option<String>,
    /// Milliseconds from `begun` to the moment that line was in the log, [`NOT_STARTED`] until it was.
    cut_line: AtomicU64,
}

/// What [`Progress`] holds for a start marker, or any other moment it keeps, that has not come.
const NOT_STARTED: u64 = u64::MAX;

/// Where the clocks that cut a call, its stall window and its ceiling, count from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Opens {
    /// The call's own start: every call without `--test-remote-cut-from-line`.
    AtStart,
    /// The line the seam names is not in the log yet: no clock runs.
    NotYet,
    /// That line was in the log at this moment.
    At(Instant),
}

impl Opens {
    /// What [`Watch::cut`](super::limits::Watch::cut) is given at `now` for a call started at `begun` and silent for `idle`: the moment its
    /// ceiling counts from, and its idle time. Before the seam's line both clocks read zero, so neither can cut, while
    /// what the readers raised still does.
    pub(super) fn clocks(self, now: Instant, begun: Instant, idle: Duration) -> (Instant, Duration) {
        match self {
            Opens::AtStart => (begun, idle),
            Opens::NotYet => (now, Duration::ZERO),
            Opens::At(line) => (line, idle),
        }
    }
}

/// What a call's readers have raised that cuts it: a line past the line cap, and the cap a raw copy of its standard
/// output passed, `None` until one did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Raised {
    pub(super) too_long: bool,
    pub(super) passed: Option<u64>,
}

impl Raised {
    /// The cut a raised flag calls for, a line past the line cap first: `None` while neither was raised.
    pub(super) fn cut(self) -> Option<Cut> {
        if self.too_long {
            return Some(Cut::TooLong);
        }
        self.passed.map(Cut::ArchiveTooBig)
    }
}

impl Progress {
    pub(super) fn new() -> Progress {
        Progress {
            begun: Instant::now(),
            last_byte: AtomicU64::new(0),
            any: AtomicBool::new(false),
            too_long: AtomicBool::new(false),
            passed: AtomicU64::new(0),
            received: AtomicU64::new(0),
            last_received: AtomicU64::new(NOT_STARTED),
            started: AtomicU64::new(NOT_STARTED),
            cut_from: None,
            cut_line: AtomicU64::new(NOT_STARTED),
        }
    }

    /// Marks that a line whose text is `text` is in the log now, when it is the first one the call's clocks wait for
    /// ([`Progress::cut_from`]). The mark is stored with `Release`, so whoever sees it through [`Progress::opens`]'s
    /// `Acquire` sees the mark of the line's own byte too.
    pub(super) fn mark_logged(&self, text: &str) {
        if self.cut_from.as_deref() != Some(text) {
            return;
        }
        let millis = u64::try_from(self.begun.elapsed().as_millis()).unwrap_or(NOT_STARTED - 1);
        // An exchange that fails found an earlier such line, from which the clocks already count.
        let _ = self.cut_line.compare_exchange(NOT_STARTED, millis, Ordering::Release, Ordering::Relaxed);
    }

    /// Where the call's clocks count from by now.
    pub(super) fn opens(&self) -> Opens {
        if self.cut_from.is_none() {
            return Opens::AtStart;
        }
        match self.cut_line.load(Ordering::Acquire) {
            NOT_STARTED => Opens::NotYet,
            millis => Opens::At(self.begun + Duration::from_millis(millis)),
        }
    }

    /// Marks a byte that came now. The mark is stored with `Release`, so whoever sees it through [`Progress::heard_any`]'s
    /// `Acquire` sees every count [`Progress::took`] made before it.
    pub(super) fn mark(&self) {
        let millis = u64::try_from(self.begun.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_byte.store(millis, Ordering::Relaxed);
        self.any.store(true, Ordering::Release);
    }

    /// Marks the box's start marker of the run, which came now.
    pub(super) fn mark_started(&self) {
        let millis = u64::try_from(self.begun.elapsed().as_millis()).unwrap_or(NOT_STARTED - 1);
        self.started.store(millis, Ordering::Relaxed);
    }

    /// When the box's start marker of the run came, `None` before it did.
    pub(super) fn started_at(&self) -> Option<Instant> {
        match self.started.load(Ordering::Relaxed) {
            NOT_STARTED => None,
            millis => Some(self.begun + Duration::from_millis(millis)),
        }
    }

    /// How long since the box's start marker of the run came, `None` before it did.
    pub(super) fn since_started(&self) -> Option<Duration> {
        match self.started.load(Ordering::Relaxed) {
            NOT_STARTED => None,
            millis => Some(self.begun.elapsed().saturating_sub(Duration::from_millis(millis))),
        }
    }

    /// How long nothing has come, or since the call started when nothing came yet.
    pub(super) fn idle(&self) -> Duration {
        let last = Duration::from_millis(self.last_byte.load(Ordering::Relaxed));
        self.begun.elapsed().saturating_sub(last)
    }

    pub(super) fn heard_any(&self) -> bool {
        self.any.load(Ordering::Acquire)
    }

    pub(super) fn too_long(&self) -> bool {
        self.too_long.load(Ordering::Relaxed)
    }

    pub(super) fn cut_too_long(&self) {
        self.too_long.store(true, Ordering::Relaxed);
    }

    /// The cap a raw copy of the call's standard output passed, `None` until one did.
    pub(super) fn passed(&self) -> Option<u64> {
        match self.passed.load(Ordering::Relaxed) {
            0 => None,
            cap => Some(cap),
        }
    }

    /// Raises the flag for a raw copy that passed `cap` bytes.
    pub(super) fn cap_passed(&self, cap: u64) {
        self.passed.store(cap, Ordering::Relaxed);
    }

    /// Counts `bytes` more that a raw copy of the call's standard output wrote into its sink, now. The count is added with
    /// `Release`, so a mark made after it and seen through `Acquire` publishes it too ([`Progress::mark`]).
    pub(super) fn took(&self, bytes: u64) {
        self.received.fetch_add(bytes, Ordering::Release);
        let millis = u64::try_from(self.begun.elapsed().as_millis()).unwrap_or(NOT_STARTED - 1);
        self.last_received.store(millis, Ordering::Relaxed);
    }

    /// When a raw copy of the call's standard output last wrote into its sink, `None` before it first did.
    pub(super) fn last_received(&self) -> Option<Instant> {
        match self.last_received.load(Ordering::Relaxed) {
            NOT_STARTED => None,
            millis => Some(self.begun + Duration::from_millis(millis)),
        }
    }

    /// The bytes a raw copy of the call's standard output has written into its sink so far.
    pub(super) fn received(&self) -> u64 {
        self.received.load(Ordering::Acquire)
    }

    /// What the call's readers have raised by now.
    pub(super) fn raised(&self) -> Raised {
        Raised {
            too_long: self.too_long(),
            passed: self.passed(),
        }
    }
}

/// A line the box says on a run call's standard error for the client alone, besides its heartbeat: the start marker
/// said just before the command starts, a refusal tag and the fallback reason it names, the `sent` refusal tag, a kill
/// tag and the kill it names, the adjusted line and the load-adjusted seconds it carries, the peak commit line and the
/// bytes it carries, the CPU line and the figure it carries, the status line and the command's whole exit code it
/// carries, or the no-back-commit line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Protocol {
    Started,
    Refused(FallbackReason),
    /// The box's refusal tag for a work folder that does not hold the PC's build the run's `SentDigest` names, which
    /// no fallback answers: the client runs the call again with `--no-build` dropped ([`End::SentRefused`](super::End::SentRefused)).
    SentRefused,
    /// The box's `drain` refusal tag, which no fallback answers ([`End::Draining`](super::End::Draining)).
    Drain,
    /// The place or barrier line the box says after its `drain` tag ([`drain::line_of`](crate::remote::drain::line_of)).
    DrainLine(DrainLine),
    /// The box's kill tag, said just after its kill line.
    Killed(BoxKill),
    /// The box's adjusted line, said once the command's readers drained.
    Adjusted(f64),
    /// The box's peak commit line, said as its watch of a command ended, and the most memory the command's job had
    /// committed at once, in bytes, it carries ([`gate_wire::peak_commit_line`]).
    PeakCommit(u64),
    /// The box's CPU line, said as its watch of a run's command ended, and the CPU and process count it carries
    /// ([`gate_wire::cpu_line`]).
    Cpu(CpuUsed),
    /// The box's status line, said once a command that exited by itself had its readers drained, and the command's
    /// whole exit code it carries ([`gate_wire::status_line`]).
    Status(u32),
    /// The box's no-back-commit line, said once a single-repository run's command left the tree as the snapshot had
    /// it and no back commit was made ([`gate_wire::back_none_line`]).
    BackNone,
    /// The box's data channel line for the call, and the port it names ([`gate_wire::channel_line`]).
    Channel(u16),
    /// The box's `channel` refusal tag: its data channel did not complete.
    ChannelRefused,
}

/// What the run call's readers say the PC's checkout lines with: the prefix of the box's checkout lines of the run, and
/// the builder's name the PC's lines give.
pub(super) struct CheckoutSaid {
    prefix: String,
    builder: String,
}

impl CheckoutSaid {
    /// The PC's line, stamped as the box stamped its own and tagged `gat`, for the box's checkout line of the run that
    /// `line` is: a line stamped and tagged `gat`, its whole text compared. It names the builder:
    /// `gate: checking out on {builder}` for its start line ([`gate_wire::checkout_start_line`]),
    /// `gate: checked out on {builder} in {s.s} s` for its done line ([`gate_wire::checkout_done_line`]), whose seconds are
    /// read as [`adjusted_seconds`] reads them; `None` for any other line: one bare or tagged otherwise, a malformed one
    /// or another run's.
    pub(super) fn said(&self, line: &str) -> Option<String> {
        let read = stamp::unstamped(line);
        let (Some(at), Some(Tag::Gat)) = (read.stamp, read.tag) else {
            return None;
        };
        let said = read.text.strip_prefix(self.prefix.as_str())?;
        let text = if said == "start" {
            format!("gate: checking out on {}", self.builder)
        } else {
            let seconds = said.strip_prefix("done ").and_then(adjusted_seconds)?;
            format!("gate: checked out on {} in {seconds:.1} s", self.builder)
        };
        Some(format!("{at} {} {text}", Tag::Gat.word()))
    }
}

/// What starts the box's line saying what it sent over a data channel ([`gate_wire::channel_sent_line`]).
const CHANNEL_SENT: &str = "gate: data channel sent ";

/// The start marker, the refusal tags, the two kill tags, the prefixes of the adjusted line, the peak commit
/// line, the CPU line and the status line, and the no-back-commit line of one call, made once for its readers, and the run call's checkout lines.
pub(super) struct ProtocolLines {
    drain: String,
    started: String,
    busy: String,
    tools: String,
    layout: String,
    inputs: String,
    sent: String,
    desktop: String,
    replaced: String,
    install: String,
    lfs: String,
    full: String,
    critical: String,
    going: String,
    uncounted: String,
    wedged: String,
    lock: String,
    timed_out: String,
    backstop: String,
    adjusted: String,
    /// The prefix of the box's peak commit line, its bytes after it ([`gate_wire::peak_commit_prefix`]).
    peak_commit: String,
    /// The prefix of the box's CPU line, its figure after it ([`gate_wire::cpu_prefix`]).
    cpu: String,
    /// The prefix of the box's status line, the command's whole exit code after it ([`gate_wire::status_prefix`]).
    status: String,
    /// The box's no-back-commit line for this run ([`gate_wire::back_none_line`]).
    back_none: String,
    channel: String,
    channel_refused: String,
    /// The run call's checkout lines and how its readers say the PC's for them; `None` for every other call.
    pub(super) checkout: Option<CheckoutSaid>,
}

impl ProtocolLines {
    /// The lines of the run call whose nonce is `nonce`, on the builder named `builder`.
    pub(super) fn new(nonce: &str, builder: &str) -> ProtocolLines {
        ProtocolLines {
            checkout: Some(CheckoutSaid {
                prefix: checkout_prefix(nonce),
                builder: builder.to_owned(),
            }),
            ..ProtocolLines::tags(nonce)
        }
    }

    /// The lines of the preflight, inputs or LFS call whose nonce is `nonce`, which is no run call.
    pub(super) fn tags(nonce: &str) -> ProtocolLines {
        ProtocolLines {
            drain: refused_line(nonce, Refusal::Drain),
            started: started_line(nonce),
            busy: refused_line(nonce, Refusal::Busy),
            tools: refused_line(nonce, Refusal::Tools),
            layout: refused_line(nonce, Refusal::Layout),
            inputs: refused_line(nonce, Refusal::Inputs),
            sent: refused_line(nonce, Refusal::Sent),
            desktop: refused_line(nonce, Refusal::Desktop),
            replaced: refused_line(nonce, Refusal::Replaced),
            install: refused_line(nonce, Refusal::Install),
            lfs: refused_line(nonce, Refusal::Lfs),
            full: refused_line(nonce, Refusal::Full),
            critical: refused_line(nonce, Refusal::Critical),
            going: refused_line(nonce, Refusal::Going),
            uncounted: refused_line(nonce, Refusal::Uncounted),
            wedged: refused_line(nonce, Refusal::Wedged),
            lock: refused_line(nonce, Refusal::Lock),
            timed_out: killed_line(nonce, BoxKill::TimedOut),
            backstop: killed_line(nonce, BoxKill::Backstop),
            adjusted: adjusted_prefix(nonce),
            peak_commit: peak_commit_prefix(nonce),
            cpu: cpu_prefix(nonce),
            status: status_prefix(nonce),
            back_none: back_none_line(nonce),
            channel: channel_prefix(nonce),
            channel_refused: refused_line(nonce, Refusal::Channel),
            checkout: None,
        }
    }

    /// Whether these are the run call's lines, whose readers mark its progress per line: only the run call's have
    /// checkout lines.
    pub(super) fn run_call(&self) -> bool {
        self.checkout.is_some()
    }

    /// The port of the box's data channel line for this call that `line` is, compared as a whole line; `None` for any
    /// other line, another call's included.
    pub(super) fn channel_port(&self, line: &str) -> Option<u16> {
        let port = line.strip_prefix(self.channel.as_str())?;
        // The box writes the port as a number does, so no digit but a lone 0 starts with a 0.
        let digits = !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) && (port == "0" || !port.starts_with('0'));
        digits.then(|| port.parse().ok()).flatten()
    }

    /// What `line`, compared as a whole line, is of the run: its start marker, one of its refusal tags, one of its kill
    /// tags, its adjusted line with seconds the line may carry ([`adjusted_seconds`]), its peak commit line with bytes the
    /// line may carry ([`peak_commit_bytes`]), its CPU line with a figure the line may carry ([`cpu_used`]), its status
    /// line with a code the line may carry ([`whole_code`]) or its no-back-commit line; `None` for any other line, another
    /// run's marker, tag, adjusted, peak commit, CPU, status or no-back-commit line included, as for a command's own line.
    pub(super) fn of(&self, line: &str) -> Option<Protocol> {
        [
            (&self.started, Protocol::Started),
            (&self.busy, Protocol::Refused(FallbackReason::Busy)),
            (&self.tools, Protocol::Refused(FallbackReason::Tools)),
            (&self.layout, Protocol::Refused(FallbackReason::Layout)),
            (&self.inputs, Protocol::Refused(FallbackReason::Inputs)),
            (&self.sent, Protocol::SentRefused),
            (&self.desktop, Protocol::Refused(FallbackReason::Desktop)),
            (&self.replaced, Protocol::Refused(FallbackReason::Replaced)),
            (&self.install, Protocol::Refused(FallbackReason::Install)),
            (&self.lfs, Protocol::Refused(FallbackReason::Lfs)),
            (&self.full, Protocol::Refused(FallbackReason::Full)),
            (&self.critical, Protocol::Refused(FallbackReason::Critical)),
            (&self.going, Protocol::Refused(FallbackReason::Going)),
            (&self.uncounted, Protocol::Refused(FallbackReason::Uncounted)),
            (&self.wedged, Protocol::Refused(FallbackReason::Wedged)),
            (&self.lock, Protocol::Refused(FallbackReason::Lock)),
            (&self.drain, Protocol::Drain),
            (&self.timed_out, Protocol::Killed(BoxKill::TimedOut)),
            (&self.backstop, Protocol::Killed(BoxKill::Backstop)),
            (&self.channel_refused, Protocol::ChannelRefused),
            (&self.back_none, Protocol::BackNone),
        ]
        .into_iter()
        .find_map(|(tag, protocol)| (line == tag.as_str()).then_some(protocol))
        .or_else(|| self.channel_port(line).map(Protocol::Channel))
        .or_else(|| {
            line.strip_prefix(self.adjusted.as_str())
                .and_then(adjusted_seconds)
                .map(Protocol::Adjusted)
        })
        .or_else(|| {
            line.strip_prefix(self.peak_commit.as_str())
                .and_then(peak_commit_bytes)
                .map(Protocol::PeakCommit)
        })
        .or_else(|| line.strip_prefix(self.cpu.as_str()).and_then(cpu_used).map(Protocol::Cpu))
        .or_else(|| line.strip_prefix(self.status.as_str()).and_then(whole_code).map(Protocol::Status))
    }
}

/// The size git's push reports writing, from the last `Writing objects: 100% (…), <size>` it said; `up to date` when
/// it wrote nothing. A line the builder sent, `remote: …`, is passed over, and a value that is not a size, a number and
/// a unit, says nothing of the size.
pub(super) fn push_size(lines: &[String]) -> String {
    const WRITING: &str = "Writing objects: 100% (";
    lines
        .iter()
        .rev()
        .filter(|line| !line.starts_with("remote:"))
        .find_map(|line| {
            let rest = &line[line.rfind(WRITING)? + WRITING.len()..];
            let size = rest.split_once("), ")?.1.split(['|', ',', '\r']).next()?.trim();
            SIZE.is_match(size).then(|| size.to_owned())
        })
        .unwrap_or_else(|| "up to date".to_owned())
}

/// A size as git says one: a number, maybe with a fraction, then `byte`, `bytes` or a binary unit, maybe per second.
#[expect(clippy::expect_used, reason = "the pattern is a constant, compiled by the unit test of the push size")]
static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]+(\.[0-9]+)? ?([KMGT]?i?B|bytes?)(/s)?$").expect("the size pattern compiles"));

/// `elapsed` in seconds to one decimal, rounded half to even as PowerShell's `[math]::Round` rounds, with no `.0`.
pub(super) fn seconds(elapsed: Duration) -> String {
    let tenths = (elapsed.as_secs_f64() * 10.0).round_ties_even() / 10.0;
    format!("{tenths}")
}
