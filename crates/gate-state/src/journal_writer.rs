//! The journal's writer: the v1 line of each event, and the append of one line to `<root>\events.jsonl` under the
//! journal lock. Before an append, a journal at or above [`JOURNAL_CAP_BYTES`] is moved over `events.1.jsonl` and the
//! moved file's `release` lines are archived ([`archive_rolled_journal`]) within the same lock hold; a torn last line
//! gets a line feed before the next. The lock comes in through [`JournalLock`], so the binary supplies the named mutex
//! and the tests their own.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gate_router::balance::{Balanced, BalancedEntry};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::{Map, Value};

use crate::archive::archive_rolled_journal;
use crate::duration_shards::sweep_old_stores;
use crate::state::iso_utc;
use crate::verdict::Verdict;

/// The size at which an append first moves the journal over `events.1.jsonl`: 5 MiB.
pub const JOURNAL_CAP_BYTES: u64 = 5_242_880;
/// How long an append waits for the journal lock.
pub const JOURNAL_WAIT: Duration = Duration::from_secs(2);
/// The journal's file name under the state root.
pub const JOURNAL_FILE: &str = "events.jsonl";
/// The file name a rollover moves the journal to.
pub const ROLLED_JOURNAL_FILE: &str = "events.1.jsonl";
/// The format version every line the writer builds carries.
const VERSION: u64 = 1;

/// The lock every append of every gate under one state root holds: the journal mutex in the binary.
pub trait JournalLock {
    /// What holds the lock until it is dropped.
    type Guard<'a>
    where
        Self: 'a;

    /// The lock's kernel object name, which a line appended under an abandoned acquisition lists in `abandoned`.
    fn name(&self) -> &str;

    /// Takes the lock, waiting at most `timeout`.
    ///
    /// # Errors
    ///
    /// Why the lock was not taken, such as that it was not free in time.
    fn acquire(&self, timeout: Duration) -> Result<Held<Self::Guard<'_>>, LockError>;
}

/// A taken journal lock.
#[derive(Debug)]
pub struct Held<G> {
    /// Holds the lock until dropped.
    pub guard: G,
    /// True when the lock was taken abandoned: its last holder was killed while it held it.
    pub abandoned: bool,
}

/// Why the journal lock was not taken, as the problem line says it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LockError(pub String);

/// What every line of one gate starts with after `v`, `time` and `event`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalIdentity {
    /// The gate's process id.
    pub pid: u32,
    /// The gate process's start time.
    pub process_start: Timestamp,
    /// The slot kind the gate asked for: `heavy`, `light`, `critical` or `none`.
    pub kind: String,
    /// The gate's working directory.
    pub cwd: String,
    /// The gated command as one line.
    pub command: String,
    /// Whether the gate runs a commit run, a `git commit` on the heavy or light slot it asked for (light for
    /// `--slot none`): its `queue`, `take` and `release` lines then carry `commit: true` after the event's own fields.
    pub commit: bool,
}

/// One journal event with its own fields.
#[derive(Clone, Debug, PartialEq)]
pub enum JournalEvent {
    /// The gate queued for its slot.
    Queue {
        /// The log's full path.
        log: String,
        /// Why a gate that could have been routed was kept on this machine, such as `--local`; `None` writes no
        /// `notRouted` field.
        not_routed: Option<String>,
        /// The free text the run gave `--reason`, written after `notRouted`; `None` writes no field.
        reason: Option<String>,
        /// Whether the run was pinned to one builder with `--builder`, written after `reason` as `pinned: true`;
        /// `false` writes no field.
        pinned: bool,
        /// The words the run's patterns were asked about, joined as they were matched, written after `pinned` as
        /// `sentWords`; `None` writes no field.
        sent_words: Option<String>,
        /// Whether the run's command runs here on a hidden desktop, written after `sentWords` as `desktop: "hidden"`;
        /// `false` writes no field.
        desktop_hidden: bool,
    },
    /// The gate took its slot.
    Take {
        /// The names of the slots' mutexes.
        slots: Vec<String>,
        /// How long the gate waited, in seconds.
        waited_seconds: f64,
        /// The slot mutexes this gate took from a gate that died holding them; empty when it took none.
        abandoned: Vec<String>,
        /// What a critical gate found as it took the machine; `None` for any other gate.
        machine: Option<MachineSnapshot>,
        /// The pid of the parent gate whose slot did not cover this one, so it took its own; `None` for a gate under no
        /// parent.
        parent_pid: Option<u32>,
    },
    /// The gate is letting its slot go.
    Release {
        /// The names of the slots' mutexes.
        slots: Vec<String>,
        /// How long the gate held its slot, in seconds.
        held_seconds: f64,
        /// The gate's exit status, or `None` when it failed before its command had one.
        status: Option<i64>,
        /// The run's facts, or `None` when the gate ended before its command had a verdict.
        facts: Option<RunFacts>,
        /// Where the run's time went, written after the verdict and before `cold`; an empty trace writes nothing.
        trace: Box<RunTrace>,
        /// Whether the run was routed to a work tree the builder's preflight found new, so its ceiling was raised:
        /// written as `cold: true`, after the trace, and left out when false.
        cold: bool,
        /// Tailscale's path to the builder of a routed run's call, read once the call returned: `direct`,
        /// `derp:{region}`, `peer-relay` or `none`, written after `cold`; left out when unknown, and for a run that
        /// made no builder call.
        path: Option<String>,
        /// The run's routing facts, which its `queue`, `fallback` and `take` lines and its routing decision said,
        /// written after `path`; `None` when the run has none of them, so the line gains no key of theirs.
        routing: Option<Box<RoutingFacts>>,
    },
    /// The gate left the queue without taking a slot.
    Abandon {
        /// How long the gate waited, in seconds.
        waited_seconds: f64,
    },
    /// The gate gave up its remote attempt and runs the command on this machine.
    Fallback {
        /// Why.
        reason: FallbackReason,
        /// What the builder was found to lack, written as `missing` after `reason`, one `{"need", "has", "repo"}` object
        /// each ([`MissingNeed`]); an empty list writes no field.
        missing: Vec<MissingNeed>,
    },
    /// The gate runs under the slot of a parent gate that covers it, taking no slot of its own.
    Covered {
        /// The parent gate's process id.
        parent_pid: u32,
        /// The first routing pattern of its repo the gate's command matches, when it says it would route without its
        /// parent gate (`routable`, written after `parentPid` only when there is one).
        routable: Option<String>,
    },
    /// The gate runs on the slot of a parent gate that lends it while a critical request drains, taking no slot of its
    /// own.
    Parent {
        /// The parent gate's process id.
        parent_pid: u32,
    },
    /// The gate's run was refused before it queued, as its pin or its route-only option could not be met: the one line of
    /// such a gate. Its `--log` may hold an earlier run's file, so the line names no log.
    Refused {
        /// The option that asked for the route, with its value, such as `--os macos`; `None` writes no field.
        option: Option<String>,
        /// The `notRouted` value of what kept the run from routing, one a `queue` line writes, written after `option`;
        /// `None` writes no field.
        not_routed: Option<String>,
        /// The refusal's line without its leading `gate: `, written after `notRouted`.
        why: String,
        /// The words the run's patterns were asked about, as a `queue` line gives them, written after `why` as
        /// `sentWords`; `None` writes no field.
        sent_words: Option<String>,
    },
}

/// The routing facts of a run, which its `release` line copies from its `queue`, `fallback` and `take` lines and, for
/// `balanced`, from its routing decision, so that the archive, which keeps only release lines, keeps them too.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoutingFacts {
    /// Why a gate that could have been routed was kept on this machine, such as `--local`, as the run's `queue` line
    /// says it: written as `notRouted`, and left out when `None`.
    pub not_routed: Option<String>,
    /// The free text the run gave `--reason`, as its `queue` line says it: written as `reason`, after `notRouted`, and
    /// left out when `None`.
    pub reason: Option<String>,
    /// Why the run gave up each remote attempt, in the order it did, as its `fallback` lines say them: written as
    /// `fellBack`, one reason per attempt, after `reason`, and left out when empty.
    pub fell_back: Vec<FallbackReason>,
    /// What each attempt of `fell_back` found its builder to lack, for the attempts that know it: written as
    /// `fellBackMissing`, after `fellBack`, one `{"attempt", "missing"}` object each, and left out when empty.
    pub fell_back_missing: Vec<FellBackMissing>,
    /// Every builder the run's routing decision scored when it scored two or more from the figures this PC read, the
    /// pick first, then every other in rank order, those with room before the full ones, each in score order, as its
    /// `balanced to` line says them: written as `balanced`, after `fellBackMissing`, one
    /// `{"builder", "expectedSeconds", "free", "cold"}` object each, `expectedSeconds` the score to one decimal or `null`
    /// when the scores include no duration, and left out when `None`.
    pub balanced: Option<Balanced>,
    /// The pid of the parent gate whose slot did not cover the run, as its `take` line says it: written as
    /// `parentPid`, after `balanced`, and left out when `None`.
    pub parent_pid: Option<u32>,
    /// The words the run's patterns were asked about, joined as they were matched, as its `queue` line says them:
    /// written as `sentWords`, after `parentPid`, and left out when `None`.
    pub sent_words: Option<String>,
    /// How a commit's pre-commit stage on a builder went: written as `stage`, after `sentWords`, and left out when
    /// `None`, as for every run that is no commit with a stage.
    pub stage: Option<StageFacts>,
    /// The last builder of the run whose preflight found its work drive under the free-space floor's low mark and said
    /// what it did about its age prune: written as `lowDisk`, after `stage`, `{"builder", "freeGiB", "prune"}`, and
    /// left out when `None`, as for every run no builder said so to.
    pub low_disk: Option<LowDiskFacts>,
}

/// One thing a refused attempt's builder lacked, as a journal line's `missing` entry writes it: `{"need", "has",
/// "repo"}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingNeed {
    /// What the run needs, in words.
    pub need: String,
    /// What the builder has of it, in words.
    pub has: String,
    /// The repository that needs it, for a pair's sibling; `None`, as for the main repository, writes no field.
    pub repo: Option<String>,
}

/// What one attempt of `fellBack` found missing, as a release line's `fellBackMissing` entry writes it: `{"attempt",
/// "missing"}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FellBackMissing {
    /// The attempt's index in `fellBack`.
    pub attempt: usize,
    pub missing: Vec<MissingNeed>,
}

/// A builder low on disk, as a release line's `lowDisk` object has it: `{"builder", "freeGiB", "prune"}`, the builder's
/// alias, the whole GiB free on its work drive, and what its preflight did about the age prune.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LowDiskFacts {
    pub builder: String,
    pub free_gib: u64,
    pub prune: LowDiskPrune,
}

/// What a low builder's preflight did about its age prune, as `lowDisk`'s `prune` spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LowDiskPrune {
    /// `started`: it started the prune.
    Started,
    /// `recent`: another preflight started it a short while ago, so it started none.
    Recent,
    /// `failed`: its start failed.
    Failed,
}

impl RoutingFacts {
    /// Whether the run carries none of the nine facts, so its release line gains no key of theirs.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.not_routed.is_none()
            && self.reason.is_none()
            && self.fell_back.is_empty()
            && self.fell_back_missing.is_empty()
            && self.balanced.is_none()
            && self.parent_pid.is_none()
            && self.sent_words.is_none()
            && self.stage.is_none()
            && self.low_disk.is_none()
    }
}

/// A commit's pre-commit stage, as its release line's `stage` object has it: `{"host", "key", "status", "outcome",
/// "seconds"}`, the builder's alias, the work-folder key, prek's status (`null` when none came back), how the stage
/// ended and how long it took, in seconds to three decimals.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct StageFacts {
    pub host: String,
    pub key: String,
    pub status: Option<i64>,
    pub outcome: StageOutcome,
    pub seconds: f64,
}

/// How a commit's pre-commit stage ended, as its `outcome` spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StageOutcome {
    /// The hooks passed and their fixes were staged.
    Applied,
    /// The hooks passed and changed nothing.
    Clean,
    /// The hooks ran but the commit was refused: a check or the apply failed, or their result could not be brought
    /// back.
    Refused,
    /// The hooks failed.
    HooksFailed,
    /// The stage fell back before its command ran, and the commit ran its hooks here.
    FellBack,
}

/// What a critical gate found as it took the machine, which its `take` line carries after `waitedSeconds`: the counts
/// of the pass that took it, the slots other gates hold within them, and the other gates' live claims or why they could
/// not be read.
///
/// It serializes as the line has it, `{"counts", "otherHeld", "otherClaims"}` or `{"counts", "otherHeld",
/// "snapshotError"}`, and reads back only from an object holding exactly one of the last two.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineSnapshot {
    /// The heavy and light counts, as `counts`.
    pub counts: HeavyLight,
    /// The heavy and light slots within the counts whose mutex another gate has open, as `otherHeld`.
    pub other_held: HeavyLight,
    /// The live claims of other gates, the remote pool's left out, as `otherClaims`; else the reason they could not be
    /// read, as `snapshotError`.
    pub other_claims: Result<Vec<OtherClaim>, String>,
}

/// A [`MachineSnapshot`]'s JSON fields: `otherClaims` and `snapshotError` both optional, so reading one checks that
/// exactly one is there.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotFields {
    counts: HeavyLight,
    other_held: HeavyLight,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    other_claims: Option<Vec<OtherClaim>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot_error: Option<String>,
}

impl Serialize for MachineSnapshot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (other_claims, snapshot_error) = match &self.other_claims {
            Ok(claims) => (Some(claims.clone()), None),
            Err(reason) => (None, Some(reason.clone())),
        };
        SnapshotFields {
            counts: self.counts,
            other_held: self.other_held,
            other_claims,
            snapshot_error,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MachineSnapshot {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let fields = SnapshotFields::deserialize(deserializer)?;
        let other_claims = match (fields.other_claims, fields.snapshot_error) {
            (Some(claims), None) => Ok(claims),
            (None, Some(reason)) => Err(reason),
            _ => return Err(de::Error::custom("a machine snapshot has exactly one of otherClaims and snapshotError")),
        };
        Ok(Self {
            counts: fields.counts,
            other_held: fields.other_held,
            other_claims,
        })
    }
}

/// A number for each local pool, written as `{"heavy": <n>, "light": <n>}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeavyLight {
    pub heavy: u32,
    pub light: u32,
}

/// Another gate's live claim as a critical gate's `take` lists it, written as `{pid, kind, index, command, file}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtherClaim {
    /// The claiming gate's pid.
    pub pid: u32,
    /// The claim's kind: `heavy`, `light` or `critical`.
    pub kind: String,
    /// The slot's index.
    pub index: u32,
    /// The claiming gate's command.
    pub command: String,
    /// The claim's file name in the claims folder.
    pub file: String,
}

/// Why a routed run gave up its remote attempt: the remote pool stayed full, the builder refused the run, or the
/// remote client could not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FallbackReason {
    /// No remote slot came free within the wait's limit.
    Full,
    /// The builder was busy.
    Busy,
    /// The builder could not be reached.
    Unreachable,
    /// The builder's toolchain lacks what the caller's tree needs.
    Parity,
    /// The builder rebooted during the run.
    Rebooted,
    /// The builder lacks a tool the command needs.
    Tools,
    /// The builder could not clear or lay out the work folder for the run's repos.
    Layout,
    /// The builder's gate is of another version.
    Version,
    /// The remote client could not start.
    Client,
    /// The run's ignored inputs could not be sent to the builder, or its work folder no longer held them at the run.
    Inputs,
    /// The builder's work folder was not warm for the run's warm-up file. No run falls back for it; it is kept so
    /// journal lines that name it still read.
    Cold,
    /// The builder could not give the run its desktop.
    Desktop,
    /// The builder's desktop helper ran another build than its box, as when a push replaced the box's gate while it
    /// waited for the desktop: the builder is tried once more.
    Replaced,
    /// The builder's gate is not installed where only administrators can change it.
    Install,
    /// The run's Git LFS content could not be sent to the builder, or the builder's store did not hold it at the run.
    Lfs,
    /// The builder's work root is not locked down, or another process holds it open.
    Root,
    /// The snapshot push to a builder that answered its preflight failed.
    Push,
    /// The builder could not give the run the `--lock` it holds.
    Lock,
    /// The builder answers, but its work volume does not.
    Wedged,
    /// Another run holds the builder alone, as a critical run given `--builder` or `--os` does.
    Critical,
    /// A critical run waits for the builder's other work to end.
    Going,
    /// The builder has no readable slot count, which a critical run needs.
    Uncounted,
}

impl FallbackReason {
    /// The word the journal's `fallback` line and the fallback line give.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            FallbackReason::Full => "full",
            FallbackReason::Busy => "busy",
            FallbackReason::Unreachable => "unreachable",
            FallbackReason::Parity => "parity",
            FallbackReason::Rebooted => "rebooted",
            FallbackReason::Tools => "tools",
            FallbackReason::Layout => "layout",
            FallbackReason::Version => "version",
            FallbackReason::Client => "client",
            FallbackReason::Inputs => "inputs",
            FallbackReason::Cold => "cold",
            FallbackReason::Desktop => "desktop",
            FallbackReason::Replaced => "replaced",
            FallbackReason::Install => "install",
            FallbackReason::Lfs => "lfs",
            FallbackReason::Root => "root",
            FallbackReason::Push => "push",
            FallbackReason::Lock => "lock",
            FallbackReason::Wedged => "wedged",
            FallbackReason::Critical => "critical",
            FallbackReason::Going => "going",
            FallbackReason::Uncounted => "uncounted",
        }
    }
}

/// The remote fields of a routed run's lines up to its fallback: `remote: true`, `host` and `key`, and, when a critical
/// request's barrier sent a light run to the builder, the optional `routedFor` and `criticalPid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTag {
    /// The builder the run was routed to, by its alias in the routing file.
    pub host: String,
    /// The run's key on the build box.
    pub key: String,
    /// The gate of the critical request whose barrier held this light run back and sent it to the builder; `None` for
    /// every other routed run.
    pub critical_pid: Option<u32>,
}

/// What a `release` line says of the run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RunFacts {
    /// The command's wall time in seconds.
    pub wall_seconds: f64,
    /// The load-adjusted seconds, or `None` when there are none.
    pub adjusted_seconds: Option<f64>,
    /// The command's average busy cores, or `None` when no sample measured them.
    pub avg_cores: Option<f64>,
    /// The command's peak busy cores over one sampler interval, or `None` when no sample measured them.
    pub peak_cores: Option<f64>,
    /// The cores other processes left free on average, or `None` when no sample measured them.
    pub free_cores: Option<f64>,
    /// How the command ended.
    pub verdict: Verdict,
}

/// Where a run's time went, as its `release` line says it: each field is left out of the line when it is `None` or
/// empty, so a run that measured none of them writes none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunTrace {
    /// The user and kernel CPU every process of the command's job used, in seconds (`cpuSeconds`, one decimal).
    pub cpu_seconds: Option<f64>,
    /// The user part of that CPU, in seconds (`cpuUserSeconds`, one decimal).
    pub cpu_user_seconds: Option<f64>,
    /// The kernel part of that CPU, in seconds (`cpuSystemSeconds`, one decimal).
    pub cpu_system_seconds: Option<f64>,
    /// The processes the job ever held (`processes`).
    pub processes: Option<u32>,
    /// The most processes the job held at one sample (`peakProcesses`).
    pub peak_processes: Option<u32>,
    /// The most memory the job's processes had committed at once, in bytes (`peakCommitMiB`, the nearest whole MiB).
    pub peak_commit_bytes: Option<u64>,
    /// The priority class the command started in, as `belowNormal` and the like (`priority`).
    pub priority: Option<&'static str>,
    /// The share of the machine free on average over the run, as the load-adjusted clock counted it (`loadFreeShare`,
    /// two decimals).
    pub load_free_share: Option<f64>,
    /// The job's processes that used the most CPU among those worth naming, most CPU first (`children`).
    pub children: Vec<TracedChild>,
    /// How long a routed run's parts took, by their journal names (`phases`, seconds to three decimals): the
    /// command and the push first, then every other part the run reached, in the order they ran; the passed line leaves
    /// out the short ones.
    pub phases: Vec<(&'static str, f64)>,
}

/// One process of a run's `children`.
#[derive(Clone, Debug, PartialEq)]
pub struct TracedChild {
    /// Its command line, redacted, its control and direction characters spaces, and cut to 200 characters, or its
    /// program's file name when the line could not be read (`cmd`). The process reports the line itself and can rewrite
    /// it, so it says what the process claims to run.
    pub cmd: String,
    /// The full path of its program, as the system gives it (`image`, after `cmd`); `None`, and left out, when it could
    /// not be read.
    pub image: Option<String>,
    /// When it started, in seconds after the command started (`start`, one decimal).
    pub start: f64,
    /// When it exited, in the same seconds; `None` for one still running at the release (`end`, `null`).
    pub end: Option<f64>,
    /// The CPU it used, in seconds (`cpu`, one decimal).
    pub cpu: f64,
}

/// What an append did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Appended {
    /// True once the line is in the journal.
    pub written: bool,
    /// True when the journal lock was taken abandoned.
    pub abandoned: bool,
    /// What went wrong, or what the archive has to say, in the order it happened.
    pub notes: Vec<JournalNote>,
}

/// Something an append has to say, each a line the gate prints after `gate: `.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalNote {
    /// The line was not written.
    NotWritten {
        /// The journal's path.
        journal: PathBuf,
        /// Why.
        reason: String,
    },
    /// The journal was at the cap but could not be moved, so the line was appended to it as it is.
    RollFailed {
        /// The journal's path.
        journal: PathBuf,
        /// The rolled journal's path.
        rolled: PathBuf,
        /// Why.
        reason: String,
    },
    /// What a rollover's steps said: lines the archive skipped, why it could not archive or prune, or an old durations store
    /// that could not be removed.
    Archive(String),
}

impl fmt::Display for JournalNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JournalNote::NotWritten { journal, reason } => write!(f, "could not write the journal {} ({reason})", journal.display()),
            JournalNote::RollFailed { journal, rolled, reason } => write!(
                f,
                "could not move {} over {}: {reason}; appended to it as it is",
                journal.display(),
                rolled.display()
            ),
            JournalNote::Archive(text) => f.write_str(text),
        }
    }
}

/// The v1 journal line of `event`, written by the gate `identity` at `time`: `v`, `time`, `event`, `pid`,
/// `processStart`, `kind`, `cwd` and `command`, then the event's own fields, then `commit: true` on a commit run's
/// `queue`, `take` and `release`, times as ISO 8601 UTC with seven fractional digits and seconds rounded to three
/// decimals. A `release` without facts writes null times and the verdict
/// `unknown`.
///
/// A `release` also carries the run's routing facts, `notRouted`, `reason`, `fellBack`, `fellBackMissing`, `balanced`,
/// `parentPid`, `sentWords`, `stage` and `lowDisk`, as the run's `queue`, `fallback` and `take` lines said them (`stage`
/// and `lowDisk` as its builder calls found them) and, for `balanced`, as its routing decision scored its builders, so that the
/// archive keeps them once the journal rolls: each field is left out when the run has none of it.
///
/// `remote` is the tag of a routed run up to its fallback: when it is `Some`, the event's own fields are followed by
/// `remote: true`, `host` and `key`, and, when the tag names a critical request, `routedFor: critical` and `criticalPid`;
/// when it is `None`, the line has none of them.
///
/// `lock_abandoned` is the journal lock's name when it was taken abandoned. When it is `Some`, the line carries
/// `abandoned` as its last field: a `take`'s own names followed by the lock's, any other event's just the lock's.
/// Without it, only a `take` that took a slot abandoned writes the field.
#[must_use]
pub fn journal_line(
    identity: &JournalIdentity,
    time: Timestamp,
    event: &JournalEvent,
    remote: Option<&RemoteTag>,
    lock_abandoned: Option<&str>,
) -> String {
    let mut line = Map::new();
    line.insert("v".to_owned(), Value::from(VERSION));
    line.insert("time".to_owned(), Value::from(iso_utc(time)));
    line.insert("event".to_owned(), Value::from(event_name(event)));
    line.insert("pid".to_owned(), Value::from(identity.pid));
    line.insert("processStart".to_owned(), Value::from(iso_utc(identity.process_start)));
    line.insert("kind".to_owned(), Value::from(identity.kind.as_str()));
    line.insert("cwd".to_owned(), Value::from(identity.cwd.as_str()));
    line.insert("command".to_owned(), Value::from(identity.command.as_str()));
    insert_own_fields(&mut line, event);
    let slot_event = matches!(
        event,
        JournalEvent::Queue { .. } | JournalEvent::Take { .. } | JournalEvent::Release { .. }
    );
    if identity.commit && slot_event {
        line.insert("commit".to_owned(), Value::Bool(true));
    }
    if let Some(tag) = remote {
        line.insert("remote".to_owned(), Value::Bool(true));
        line.insert("host".to_owned(), Value::from(tag.host.as_str()));
        line.insert("key".to_owned(), Value::from(tag.key.as_str()));
        if let Some(critical_pid) = tag.critical_pid {
            line.insert("routedFor".to_owned(), Value::from("critical"));
            line.insert("criticalPid".to_owned(), Value::from(critical_pid));
        }
    }
    let mut abandoned: Vec<Value> = match event {
        JournalEvent::Take { abandoned, .. } => abandoned.iter().map(|name| Value::from(name.as_str())).collect(),
        _ => Vec::new(),
    };
    abandoned.extend(lock_abandoned.map(Value::from));
    if !abandoned.is_empty() {
        line.insert("abandoned".to_owned(), Value::Array(abandoned));
    }
    Value::Object(line).to_string()
}

/// Inserts `event`'s own fields after the identity's.
fn insert_own_fields(line: &mut Map<String, Value>, event: &JournalEvent) {
    match event {
        JournalEvent::Queue {
            log,
            not_routed,
            reason,
            pinned,
            sent_words,
            desktop_hidden,
        } => {
            line.insert("log".to_owned(), Value::from(log.as_str()));
            insert_text(line, "notRouted", not_routed.as_deref());
            insert_text(line, "reason", reason.as_deref());
            if *pinned {
                line.insert("pinned".to_owned(), Value::Bool(true));
            }
            insert_text(line, "sentWords", sent_words.as_deref());
            if *desktop_hidden {
                line.insert("desktop".to_owned(), Value::from("hidden"));
            }
        }
        JournalEvent::Take {
            slots,
            waited_seconds,
            machine,
            parent_pid,
            ..
        } => {
            line.insert("slots".to_owned(), Value::from(slots.clone()));
            line.insert("waitedSeconds".to_owned(), seconds(*waited_seconds));
            if let Some(machine) = machine {
                insert_machine(line, machine);
            }
            if let Some(parent_pid) = parent_pid {
                line.insert("parentPid".to_owned(), Value::from(*parent_pid));
            }
        }
        JournalEvent::Release {
            slots,
            held_seconds,
            status,
            facts,
            trace,
            cold,
            path,
            routing,
        } => {
            line.insert("slots".to_owned(), Value::from(slots.clone()));
            line.insert("heldSeconds".to_owned(), seconds(*held_seconds));
            line.insert("status".to_owned(), Value::from(*status));
            line.insert("wallSeconds".to_owned(), facts.map_or(Value::Null, |facts| seconds(facts.wall_seconds)));
            let adjusted = facts.and_then(|facts| facts.adjusted_seconds).map_or(Value::Null, seconds);
            line.insert("adjustedSeconds".to_owned(), adjusted);
            if let Some(facts) = facts {
                let cores = [
                    ("avgCores", facts.avg_cores),
                    ("peakCores", facts.peak_cores),
                    ("freeCores", facts.free_cores),
                ];
                for (key, value) in cores {
                    if let Some(value) = value {
                        line.insert(key.to_owned(), tenths(value));
                    }
                }
            }
            let verdict = facts.map_or(Verdict::Unknown, |facts| facts.verdict);
            line.insert("verdict".to_owned(), Value::from(verdict.as_str()));
            insert_trace(line, trace);
            if *cold {
                line.insert("cold".to_owned(), Value::Bool(true));
            }
            insert_text(line, "path", path.as_deref());
            if let Some(routing) = routing {
                insert_routing(line, routing);
            }
        }
        JournalEvent::Abandon { waited_seconds } => {
            line.insert("waitedSeconds".to_owned(), seconds(*waited_seconds));
        }
        JournalEvent::Fallback { reason, missing } => insert_fallback(line, *reason, missing),
        JournalEvent::Covered { parent_pid, routable } => {
            line.insert("parentPid".to_owned(), Value::from(*parent_pid));
            insert_text(line, "routable", routable.as_deref());
        }
        JournalEvent::Parent { parent_pid } => {
            line.insert("parentPid".to_owned(), Value::from(*parent_pid));
        }
        JournalEvent::Refused {
            option,
            not_routed,
            why,
            sent_words,
        } => {
            insert_text(line, "option", option.as_deref());
            insert_text(line, "notRouted", not_routed.as_deref());
            insert_text(line, "why", Some(why));
            insert_text(line, "sentWords", sent_words.as_deref());
        }
    }
}

/// Inserts `value` as `key`; `None` inserts nothing.
fn insert_text(line: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        line.insert(key.to_owned(), Value::from(value));
    }
}

/// The bytes of one MiB.
const MIB: u64 = 1024 * 1024;

/// Inserts the fields of `trace` a release has: `cpuSeconds`, `cpuUserSeconds`, `cpuSystemSeconds`, `processes`,
/// `peakProcesses`, `peakCommitMiB`, `priority`, `loadFreeShare`, `children` and `phases`, in that order.
fn insert_trace(line: &mut Map<String, Value>, trace: &RunTrace) {
    if let Some(cpu) = trace.cpu_seconds {
        line.insert("cpuSeconds".to_owned(), tenths(cpu));
    }
    if let Some(user) = trace.cpu_user_seconds {
        line.insert("cpuUserSeconds".to_owned(), tenths(user));
    }
    if let Some(system) = trace.cpu_system_seconds {
        line.insert("cpuSystemSeconds".to_owned(), tenths(system));
    }
    if let Some(processes) = trace.processes {
        line.insert("processes".to_owned(), Value::from(processes));
    }
    if let Some(peak) = trace.peak_processes {
        line.insert("peakProcesses".to_owned(), Value::from(peak));
    }
    if let Some(bytes) = trace.peak_commit_bytes {
        let mib = bytes / MIB + u64::from(bytes % MIB >= MIB / 2);
        line.insert("peakCommitMiB".to_owned(), Value::from(mib));
    }
    if let Some(priority) = trace.priority {
        line.insert("priority".to_owned(), Value::from(priority));
    }
    if let Some(share) = trace.load_free_share {
        line.insert("loadFreeShare".to_owned(), Value::from((share * 100.0).round_ties_even() / 100.0));
    }
    if !trace.children.is_empty() {
        line.insert("children".to_owned(), Value::Array(trace.children.iter().map(child_value).collect()));
    }
    if !trace.phases.is_empty() {
        let phases = trace.phases.iter().map(|(name, value)| ((*name).to_owned(), seconds(*value)));
        line.insert("phases".to_owned(), Value::Object(phases.collect()));
    }
}

/// `child` as a release's `children` entry: `cmd`, `image` when it was read, `start`, `end` (null while it runs) and
/// `cpu`, in that order.
fn child_value(child: &TracedChild) -> Value {
    let mut fields = Map::new();
    fields.insert("cmd".to_owned(), Value::from(child.cmd.as_str()));
    if let Some(image) = &child.image {
        fields.insert("image".to_owned(), Value::from(image.as_str()));
    }
    fields.insert("start".to_owned(), tenths(child.start));
    fields.insert("end".to_owned(), child.end.map_or(Value::Null, tenths));
    fields.insert("cpu".to_owned(), tenths(child.cpu));
    Value::Object(fields)
}

/// Inserts a critical take's snapshot: `counts`, `otherHeld`, then `otherClaims` or `snapshotError`.
fn insert_machine(line: &mut Map<String, Value>, machine: &MachineSnapshot) {
    // The snapshot is numbers, strings and arrays of objects with string keys, which always serialize to an object.
    if let Ok(Value::Object(fields)) = serde_json::to_value(machine) {
        line.extend(fields);
    }
}

fn event_name(event: &JournalEvent) -> &'static str {
    match event {
        JournalEvent::Queue { .. } => "queue",
        JournalEvent::Take { .. } => "take",
        JournalEvent::Release { .. } => "release",
        JournalEvent::Abandon { .. } => "abandon",
        JournalEvent::Fallback { .. } => "fallback",
        JournalEvent::Covered { .. } => "covered",
        JournalEvent::Parent { .. } => "parent",
        JournalEvent::Refused { .. } => "refused",
    }
}

/// Seconds rounded to three decimals, a midpoint to the even digit, as .NET's `[math]::Round(x, 3)` gives them.
fn seconds(value: f64) -> Value {
    Value::from((value * 1000.0).round_ties_even() / 1000.0)
}

/// Cores rounded to one decimal, a midpoint to the even digit.
fn tenths(value: f64) -> Value {
    Value::from((value * 10.0).round_ties_even() / 10.0)
}

/// Inserts a release line's `routing` facts ([`RoutingFacts`]), each only when the run has it: `notRouted`, `reason`,
/// `fellBack`, `fellBackMissing`, `balanced`, `parentPid`, `sentWords`, `stage`, then `lowDisk`.
fn insert_routing(line: &mut Map<String, Value>, routing: &RoutingFacts) {
    let text = |value: &Option<String>| value.as_deref().map(Value::from);
    let fell_back =
        (!routing.fell_back.is_empty()).then(|| Value::Array(routing.fell_back.iter().map(|reason| Value::from(reason.as_str())).collect()));
    let fell_back_missing = (!routing.fell_back_missing.is_empty()).then(|| fell_back_missing_value(&routing.fell_back_missing));
    let facts = [
        ("notRouted", text(&routing.not_routed)),
        ("reason", text(&routing.reason)),
        ("fellBack", fell_back),
        ("fellBackMissing", fell_back_missing),
        ("balanced", routing.balanced.as_ref().map(balanced_value)),
        ("parentPid", routing.parent_pid.map(Value::from)),
        ("sentWords", text(&routing.sent_words)),
        ("stage", routing.stage.as_ref().map(stage_value)),
        ("lowDisk", routing.low_disk.as_ref().map(low_disk_value)),
    ];
    for (key, value) in facts {
        if let Some(value) = value {
            line.insert(key.to_owned(), value);
        }
    }
}

/// Inserts a fallback line's `reason`, then what the builder lacked as `missing`, left out when empty.
fn insert_fallback(line: &mut Map<String, Value>, reason: FallbackReason, missing: &[MissingNeed]) {
    line.insert("reason".to_owned(), Value::from(reason.as_str()));
    if !missing.is_empty() {
        line.insert("missing".to_owned(), missing_value(missing));
    }
}

/// What a refused attempt's builder lacked as a `missing` field writes it, each entry's keys in the order `need`, `has`,
/// `repo` ([`MissingNeed`]).
fn missing_value(missing: &[MissingNeed]) -> Value {
    let entry = |lacked: &MissingNeed| {
        let mut object = Map::new();
        object.insert("need".to_owned(), Value::from(lacked.need.as_str()));
        object.insert("has".to_owned(), Value::from(lacked.has.as_str()));
        insert_text(&mut object, "repo", lacked.repo.as_deref());
        Value::Object(object)
    };
    Value::Array(missing.iter().map(entry).collect())
}

/// What the attempts given up found missing as a release line's `fellBackMissing` field writes it ([`FellBackMissing`]).
fn fell_back_missing_value(attempts: &[FellBackMissing]) -> Value {
    let entry = |found: &FellBackMissing| {
        let mut object = Map::new();
        object.insert("attempt".to_owned(), Value::from(found.attempt));
        object.insert("missing".to_owned(), missing_value(&found.missing));
        Value::Object(object)
    };
    Value::Array(attempts.iter().map(entry).collect())
}

/// A routing decision's scored builders as a release line's `balanced` field writes them ([`balanced_entry`]).
fn balanced_value(balanced: &Balanced) -> Value {
    Value::Array(
        balanced
            .entries
            .iter()
            .map(|entry| balanced_entry(entry, balanced.has_duration))
            .collect(),
    )
}

/// A builder low on disk as a release line's `lowDisk` field writes it ([`LowDiskFacts`]).
fn low_disk_value(low_disk: &LowDiskFacts) -> Value {
    let prune = match low_disk.prune {
        LowDiskPrune::Started => "started",
        LowDiskPrune::Recent => "recent",
        LowDiskPrune::Failed => "failed",
    };
    let mut object = Map::new();
    object.insert("builder".to_owned(), Value::from(low_disk.builder.as_str()));
    object.insert("freeGiB".to_owned(), Value::from(low_disk.free_gib));
    object.insert("prune".to_owned(), Value::from(prune));
    Value::Object(object)
}

/// A commit stage as a release line's `stage` field writes it ([`StageFacts`]).
fn stage_value(stage: &StageFacts) -> Value {
    let mut object = Map::new();
    object.insert("host".to_owned(), Value::from(stage.host.as_str()));
    object.insert("key".to_owned(), Value::from(stage.key.as_str()));
    object.insert("status".to_owned(), Value::from(stage.status));
    let outcome = match stage.outcome {
        StageOutcome::Applied => "applied",
        StageOutcome::Clean => "clean",
        StageOutcome::Refused => "refused",
        StageOutcome::HooksFailed => "hooksFailed",
        StageOutcome::FellBack => "fellBack",
    };
    object.insert("outcome".to_owned(), Value::from(outcome));
    object.insert("seconds".to_owned(), seconds(stage.seconds));
    Value::Object(object)
}

/// A scored builder as a release line's `balanced` field writes it: `{"builder", "expectedSeconds", "free", "cold"}`,
/// the score to the one decimal it keeps, or `null` when the decision's scores include no duration (`has_duration`),
/// then `"spared": true` for a builder the run passed over to spare its last free slots
/// ([`BalancedEntry::spared`]) or `"trial": true` for the one it goes to as a trial ([`BalancedEntry::trial`]), and
/// neither key for any other.
fn balanced_entry(entry: &BalancedEntry, has_duration: bool) -> Value {
    let mut object = Map::new();
    object.insert("builder".to_owned(), Value::from(entry.alias.as_str()));
    let expected = if has_duration { Value::from(entry.seconds()) } else { Value::Null };
    object.insert("expectedSeconds".to_owned(), expected);
    object.insert("free".to_owned(), Value::from(entry.free));
    object.insert("cold".to_owned(), Value::Bool(entry.cold));
    if entry.spared {
        object.insert("spared".to_owned(), Value::Bool(true));
    }
    if entry.trial {
        object.insert("trial".to_owned(), Value::Bool(true));
    }
    Value::Object(object)
}

/// Appends the line `build` returns and a line feed to `root`'s journal while holding `lock`, waiting [`JOURNAL_WAIT`]
/// for it. Under the one hold it creates the root when it is missing, moves a journal at or above the cap over
/// `events.1.jsonl` and archives the moved file's release lines at `now` ([`archive_rolled_journal`]), removes the
/// durations stores no gate of this build reads, then appends, a line feed first when the journal's last byte is not one.
/// A move that fails leaves the journal where it is and appends to it. A lock that is not taken, or
/// a write that fails, leaves the line unwritten and says why.
///
/// `build` is called once, with the lock's name when the lock was taken abandoned and `None` otherwise, so the line it
/// returns carries `abandoned`; [`Appended::abandoned`] reports the abandoned acquisition either way.
pub fn append_line<L: JournalLock>(root: &Path, lock: &L, build: impl FnOnce(Option<&str>) -> String, now: Timestamp) -> Appended {
    append_line_then(root, lock, build, now, || ()).0
}

/// [`append_line`], then `after` once the line is written and before the lock is let go, so what `after` writes is
/// written in the same hold as the line; returns what `after` returned, or `None` when the line was not written and
/// `after` did not run. `after` holds every other gate's append for as long as it runs, so it runs no git and parses no
/// journal.
pub fn append_line_then<L: JournalLock, T>(
    root: &Path,
    lock: &L,
    build: impl FnOnce(Option<&str>) -> String,
    now: Timestamp,
    after: impl FnOnce() -> T,
) -> (Appended, Option<T>) {
    let journal = root.join(JOURNAL_FILE);
    let held = match lock.acquire(JOURNAL_WAIT) {
        Ok(held) => held,
        Err(error) => {
            let appended = Appended {
                notes: vec![JournalNote::NotWritten {
                    journal,
                    reason: error.to_string(),
                }],
                ..Appended::default()
            };
            return (appended, None);
        }
    };
    let mut appended = Appended {
        abandoned: held.abandoned,
        ..Appended::default()
    };
    if let Err(error) = fs::create_dir_all(root) {
        appended.notes.push(JournalNote::NotWritten {
            journal,
            reason: error.to_string(),
        });
        return (appended, None);
    }
    roll(root, &journal, now, &mut appended.notes);
    let line = build(held.abandoned.then(|| lock.name()));
    let ran = match write_line(&journal, &line) {
        Ok(()) => {
            appended.written = true;
            Some(after())
        }
        Err(error) => {
            appended.notes.push(JournalNote::NotWritten {
                journal,
                reason: error.to_string(),
            });
            None
        }
    };
    drop(held);
    (appended, ran)
}

/// Moves a journal at or above the cap over `events.1.jsonl`, archives it and removes the old durations stores, or notes why it
/// could not be moved.
fn roll(root: &Path, journal: &Path, now: Timestamp, notes: &mut Vec<JournalNote>) {
    let rolled = root.join(ROLLED_JOURNAL_FILE);
    let moved = match fs::metadata(journal) {
        Ok(metadata) if metadata.len() >= JOURNAL_CAP_BYTES => fs::rename(journal, &rolled).map(|()| true),
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    };
    match moved {
        Ok(true) => {
            let said = archive_rolled_journal(root, now).into_iter().chain(sweep_old_stores(root, now));
            notes.extend(said.map(JournalNote::Archive));
        }
        Ok(false) => {}
        Err(error) => notes.push(JournalNote::RollFailed {
            journal: journal.to_path_buf(),
            rolled,
            reason: error.to_string(),
        }),
    }
}

/// Appends `line` and a line feed in one write, a line feed first when the file's last byte is not one.
fn write_line(journal: &Path, line: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).append(true).create(true).open(journal)?;
    let mut text = String::with_capacity(line.len() + 2);
    if ends_torn(&mut file)? {
        text.push('\n');
    }
    text.push_str(line);
    text.push('\n');
    file.write_all(text.as_bytes())
}

/// Whether the file is not empty and its last byte is not a line feed.
fn ends_torn(file: &mut File) -> io::Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0_u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}
