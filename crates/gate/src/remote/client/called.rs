//! How a call to the builder ended, and what it said and brought.

use std::time::Duration;

use gate_state::FallbackReason;

use super::RETRY_WRITTEN;
use super::heard::{Heard, Raised};
use crate::remote::channel;
use crate::remote::drain::Drain;
use crate::remote::launch::KILLED;
use crate::remote::outputs;
use crate::remote::retry::{self, Ended};
use crate::remote::watchdog::{self, Cut};
use crate::remote::{BoxKill, CpuUsed};

/// Where a call's lines go besides the log.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::remote) enum Echo {
    /// To the console stream each came on, as the command's output is.
    Console,
    /// Nowhere else: a preflight's lines. Only the box's word that it waits for the work folder is on the console too.
    LogOnly,
    /// Nowhere else, each line as its carriage-return updates leave it: a push's progress.
    Progress,
    /// Not even to the log: the lines are only kept for the call's failure line, as the sync-back's calls to the
    /// builder keep theirs.
    Unlogged,
}

/// One call's process as it ended: its exit status, 124 when the client killed it, and why it did; whether it wrote on
/// standard output, its first standard error line (a heartbeat included) and its last one (none), and the last lines
/// it wrote but heartbeats, each cut to the cap; for a run call, whether the box said the run's start marker and the
/// refusal its tag named; and, for a call the client killed, what else went wrong meanwhile.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact the call's streams said, read by name; no two form a state machine"
)]
pub(in crate::remote) struct Called {
    pub(in crate::remote) status: i32,
    pub(in crate::remote) cut: Option<Cut>,
    /// A reader's problem, or a failure to end the call, which a kill keeps as a note rather than as the run's failure.
    pub(in crate::remote) problem: Option<String>,
    pub(super) output_seen: bool,
    pub(super) first_error: Option<String>,
    pub(in crate::remote) last_error: Option<String>,
    pub(in crate::remote) lines: Vec<String>,
    /// Its last standard error line that is the box's outputs line, however many lines came after it, and the size
    /// line heard just before it.
    pub(in crate::remote) outputs: Option<outputs::OutputsLines>,
    /// Its last standard error line that is the box's back commits line, however many lines came after it.
    pub(super) back_commits: Option<String>,
    /// Whether it said on standard error, as this run's own unstamped protocol line ([`gate_wire::back_none_line`]),
    /// that the run's command left its tree as the snapshot had it.
    pub(super) back_commit_none: bool,
    /// Whether it said on standard error that the box skipped outputs for names this PC cannot take.
    pub(super) names_skipped: bool,
    /// Whether the box said on standard error, stamped as its own line, that the run's cross build brought no Windows
    /// outputs back ([`is_cross_not_brought_back`](gate_wire::is_cross_not_brought_back)).
    pub(super) cross_not_brought_back: bool,
    /// Whether the box said the run's start marker on standard error.
    pub(super) started: bool,
    /// What the box's refusal tag for the run named on standard error, the first when it said more than one.
    pub(super) refused: Option<Tagged>,
    /// What the box's `drain` refusal and the place and barrier lines after it said, once its tag was heard.
    pub(super) drain: Option<Drain>,
    /// The kill the box's kill tag for the run named on standard error, the last when it said more than one.
    pub(super) box_killed: Option<BoxKill>,
    /// The load-adjusted seconds the box's last adjusted line on standard error said; the status line said beside it is
    /// kept as [`Called::whole`].
    pub(super) adjusted: Option<f64>,
    /// The most memory the command's job had committed at once, in bytes: the largest the box's peak commit lines on
    /// standard error said, as a warm-up says one for each of its commands ([`gate_wire::peak_commit_line`]).
    pub(super) peak_commit: Option<u64>,
    /// The CPU the command used and how many processes it ran, as the box's last CPU line on standard error said them
    /// ([`gate_wire::cpu_line`]); `None` when it said none.
    pub(super) cpu: Option<CpuUsed>,
    /// The command's whole exit code the box's last status line on standard error said ([`gate_wire::status_line`]);
    /// `None` when it said none, as for a kill, or a box too old to say it. [`Called::status`] stays ssh's code, which
    /// keeps only the low byte of the box's exit; only [`status_end`](super::ends::status_end) reads this one, and only where the two agree.
    pub(super) whole: Option<u32>,
    /// The bytes its job had written at the last look, for a call whose watch caps them; `None` for any other call, or
    /// when no look succeeded.
    pub(super) written: Option<u64>,
    /// What its raw copy had written into its sink when the watch cut it, for a call with a raw copy the watch cut;
    /// `None` for any other.
    pub(in crate::remote) received: Option<Received>,
    /// How the data channel an outputs or put call asked for ended on the PC's side; `None` for a call that asked for
    /// none.
    pub(in crate::remote) channel: Option<channel::Dialled>,
    /// Its last standard error line saying what the box sent over a data channel ([`gate_wire::channel_sent_line`]).
    pub(in crate::remote) channel_sent: Option<String>,
}

/// What a transfer after the command came to ([`Attempt::transfer_call`](super::Attempt::transfer_call)): the call that counts, whether it failed as
/// a connection fails with no retry left, and the reason of the first call that failed so, when one was made again.
pub(in crate::remote) struct Transferred {
    pub(in crate::remote) called: Called,
    pub(in crate::remote) exhausted: bool,
    pub(in crate::remote) first: Option<String>,
}

/// What a call's raw copy had written into its sink when the watch cut the call: the bytes, and how long the call had
/// run by then, counted from its own start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::remote) struct Received {
    pub(in crate::remote) bytes: u64,
    pub(in crate::remote) after: Duration,
}

impl Called {
    /// Whether the call's job wrote more than [`RETRY_WRITTEN`]: more than a failure before the banner writes, so a call
    /// that reached a builder, which is not made again.
    pub(super) fn wrote_much(&self) -> bool {
        self.written.is_some_and(|bytes| bytes > RETRY_WRITTEN)
    }

    /// Whether the call, a transfer after the command by a program that exits `fail_status` when ssh failed, failed as a
    /// connection fails, so it is made again ([`retry::transfer_failed`]).
    pub(in crate::remote) fn transfer_failed(&self, fail_status: i32) -> bool {
        retry::transfer_failed(&self.ended(fail_status))
    }

    /// Whether the call failed before the banner, for a program that exits `fail_status` when ssh failed.
    pub(super) fn before_the_banner(&self, fail_status: i32) -> bool {
        retry::before_the_banner(&self.ended(fail_status))
    }

    /// How the call, by a program that exits `fail_status` when ssh failed, ended, as both retry rules read it.
    fn ended(&self, fail_status: i32) -> Ended<'_> {
        Ended {
            status: self.status,
            fail_status,
            output_seen: self.output_seen,
            first_error: self.first_error.as_deref(),
            started: self.started,
            cut: self.cut,
            said: self.said().collect(),
        }
    }

    /// Every line of the call it kept: its first and its last standard error lines, and its last lines but heartbeats.
    pub(in crate::remote) fn said(&self) -> impl Iterator<Item = &str> {
        self.first_error.iter().chain(&self.last_error).chain(&self.lines).map(String::as_str)
    }

    /// The box's refusal of the run, from its tag; none once the box said the start marker, which no refusal follows.
    ///
    /// The nonce in the tag and the marker only tells runs apart: it is no secret, as it is on the box's and ssh's
    /// command lines. That a command cannot forge a refusal rests on the box saying the marker before it creates the
    /// command's process, and on this ignoring every tag once the marker was seen, whatever order the two came in.
    pub(super) fn refusal(&self) -> Option<FallbackReason> {
        match self.refused.filter(|_| !self.started) {
            Some(Tagged::Fallback(reason)) => Some(reason),
            Some(Tagged::Sent | Tagged::Drain | Tagged::Channel) | None => None,
        }
    }

    /// Whether the box refused the call's data channel by its `channel` tag, read as [`Called::refusal`] reads a tag:
    /// the channel did not complete and nothing was installed, the outputs archive kept or the put's stage removed, so
    /// the pull or the put goes again over ssh.
    pub(in crate::remote) fn channel_refused(&self) -> bool {
        self.refused == Some(Tagged::Channel) && !self.started
    }

    /// What the box's drain said when it refused the call by its `drain` tag, read as [`Called::refusal`] reads a tag;
    /// `None` for any other call.
    pub(super) fn draining(&self) -> Option<Drain> {
        self.drain.filter(|_| self.refused == Some(Tagged::Drain) && !self.started)
    }

    /// Whether the box refused the run for the PC's build its `SentDigest` names, by its `sent` tag, read as
    /// [`Called::refusal`] reads a tag.
    pub(super) fn sent_refusal(&self) -> bool {
        self.refused == Some(Tagged::Sent) && !self.started
    }

    /// A call that exited with `status`, said nothing, and asked for no data channel, for a test to fill in.
    #[cfg(test)]
    pub(in crate::remote) fn exited_for_tests(status: i32) -> Called {
        Called {
            status,
            cut: None,
            problem: None,
            output_seen: false,
            first_error: None,
            last_error: None,
            lines: Vec::new(),
            outputs: None,
            back_commits: None,
            back_commit_none: false,
            names_skipped: false,
            cross_not_brought_back: false,
            started: false,
            refused: None,
            drain: None,
            box_killed: None,
            adjusted: None,
            peak_commit: None,
            cpu: None,
            whole: None,
            written: None,
            received: None,
            channel: None,
            channel_sent: None,
        }
    }
}

/// What a box's refusal tag names: the fallback reason of the run's refusal, or `sent`, the PC's build the run's
/// `SentDigest` names, which no fallback answers ([`End::SentRefused`](super::End::SentRefused)), or `drain`, the builder's drain, which no
/// fallback answers either ([`End::Draining`](super::End::Draining)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tagged {
    Fallback(FallbackReason),
    Sent,
    Drain,
    /// The box's `channel` refusal of an outputs or put call's data channel, which the pull or put over ssh answers.
    Channel,
}

/// What the box's line says after its `channel` refusal tag, before why ([`gate_wire::channel_not_completed_line`]).
const NOT_COMPLETED: &str = "gate: data channel not completed: ";

/// Why the outputs or put call that ended as `called`, refused by the box's `channel` tag, did not complete its data channel:
/// the PC's own reason when it had one, else that the box said no size, else the box's from its line, else that the
/// PC's channel did not end within the call's drain, else that the box did not complete it. A PC side that gave up
/// because the call ended has no reason of its own.
pub(super) fn channel_why(called: &Called) -> String {
    match &called.channel {
        Some(channel::Dialled::Failed(why)) => return why.clone(),
        Some(channel::Dialled::NoSize) => return "the box said no archive size".to_owned(),
        _ => {}
    }
    let box_why = called
        .said()
        .find_map(|line| line.find(NOT_COMPLETED).map(|at| line[at + NOT_COMPLETED.len()..].to_owned()));
    match (box_why, &called.channel) {
        (Some(why), _) => why,
        (None, Some(channel::Dialled::NotEnded)) => "the channel did not end".to_owned(),
        (None, _) => "the box did not complete it".to_owned(),
    }
}

/// How a watched call ended: it exited with its status; it exited, but the look after its exit found it past a cap; the
/// client cut it; or a Ctrl+C ended it. With what went wrong ending it.
#[derive(Debug)]
pub(super) enum CallEnd {
    Exited(i32),
    ExitedOver(Cut),
    Cut(Cut, Option<String>),
    Interrupted(Option<String>),
}

impl CallEnd {
    /// Whether the call's own end gave its readers their whole [`DRAIN`](crate::remote::launch::DRAIN): the watch heard both of them end, or the
    /// cut's [`Watched::end`](super::watched::Watched::end) waited the drain out. It gives up on them early, and says so in its problem, when it
    /// cannot end the call's job, when the call's own process outlives [`KILL_WAIT`](crate::remote::launch::KILL_WAIT), and when it cannot wait.
    pub(super) fn drained(&self) -> bool {
        match self {
            CallEnd::Exited(_) | CallEnd::ExitedOver(_) | CallEnd::Cut(_, None) | CallEnd::Interrupted(None) => true,
            CallEnd::Cut(_, Some(_)) | CallEnd::Interrupted(Some(_)) => false,
        }
    }
}

/// Why a watched call gave no result: the client failed it, or a Ctrl+C ended it, with what else went wrong meanwhile.
#[derive(Debug)]
pub(super) enum Unfinished {
    Failed(String),
    Interrupted(Option<String>),
}

/// The call that ended as `ended`, with what its readers have `raised` by its end, from what its streams said: a
/// reader's problem fails a call that ended on its own, and is kept as a note of one the client cut or a Ctrl+C
/// ended, whose end stands.
pub(super) fn called_of(ended: CallEnd, raised: Raised, mut heard: Heard) -> Result<Called, Unfinished> {
    let (status, cut, ending) = match ended {
        CallEnd::Interrupted(ending) => return Err(Unfinished::Interrupted(joined(heard.problem.take(), ending))),
        CallEnd::Cut(cut, ending) => (KILLED, Some(cut), ending),
        // A line past the line cap, or a raw copy past its archive cap, cuts the call even when it ended before the
        // watch saw either, and comes before bytes past a job's cap that the look after the exit found.
        CallEnd::Exited(_) | CallEnd::ExitedOver(_) if raised.cut().is_some() => (KILLED, raised.cut(), None),
        CallEnd::ExitedOver(cut) => (KILLED, Some(cut), None),
        CallEnd::Exited(status) => (status, None, None),
    };
    let problem = joined(heard.problem.take(), ending);
    if let (None, Some(problem)) = (cut, &problem) {
        return Err(Unfinished::Failed(problem.clone()));
    }
    Ok(Called {
        status,
        cut,
        problem,
        output_seen: heard.output_seen,
        first_error: heard.first_error,
        last_error: heard.last_error,
        lines: heard.kept.into_lines(),
        outputs: heard.outputs,
        back_commits: heard.back_commits,
        back_commit_none: heard.back_commit_none,
        names_skipped: heard.names_skipped,
        cross_not_brought_back: heard.cross_not_brought_back,
        started: heard.started,
        refused: heard.refused,
        drain: heard.drain,
        box_killed: heard.box_killed,
        adjusted: heard.adjusted,
        peak_commit: heard.peak_commit,
        cpu: heard.cpu,
        whole: heard.whole,
        written: None,
        received: None,
        channel: None,
        channel_sent: heard.channel_sent,
    })
}

/// A reader's problem and a failure to end the call, joined, or either alone.
fn joined(read: Option<String>, ending: Option<String>) -> Option<String> {
    match (read, ending) {
        (Some(read), Some(ending)) => Some(format!("{read}; {ending}")),
        (read, ending) => read.or(ending),
    }
}

/// What a bounded call, `what` it does, that ended as `called`, limited by `bound`, says: nothing when it exited 0.
pub(super) fn bounded_line(what: &str, called: &Called, bound: Duration) -> Option<String> {
    match (called.cut, called.status) {
        (Some(Cut::Late(_)), _) => Some(format!("gate: {what} did not finish in {} s", watchdog::whole_seconds(bound))),
        (Some(cut), _) => Some(format!("gate: {what} failed: {}", cut.reason("it"))),
        (None, 0) => None,
        (None, status) => Some(format!("gate: {what} failed (status {status})")),
    }
}
