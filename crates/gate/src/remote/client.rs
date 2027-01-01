//! The Rust remote client, in the phases the PowerShell client runs: the snapshot; the run call built and checked
//! against the most cmd takes before anything is sent; the preflight and the builder's version; the push and the saved
//! ref; and the run call, its output passed through to the log and the console. A call that failed before the ssh
//! banner is made again up to three times, for as long as every call fails the same way, unless the box said the run's
//! start marker. A Ctrl+C ends the attempt between its calls, during the retry pause, and during any call; one during
//! the run call stops the command on the builder. Each call goes through the [`Transport`]; every process is created
//! suspended, put in an anonymous job of its own that ends its whole tree when it is killed, and only then let run.
//! The preflight, the push and the run call run under the run's watchdog, whose clock starts with the attempt: a call
//! that sends nothing for the stall window, or outlives the run's ceiling, is killed. A kill before the run call falls
//! back `unreachable`, as the command never started; a kill of the run call stops the command and ends the run 124. A
//! run call that exits 255 other than a failure before the banner lost its connection: nothing is synced back and the
//! command is stopped; then, when the preflight said the builder's boot time, the builder is asked for it again. One
//! that booted more than 30 s later restarted, and the run falls back `rebooted`; one that gives no boot time, or when
//! either value is no timestamp, falls back `unreachable`; else the run ends 255. No call holds more than 64 KiB of a
//! line in memory, nor keeps more than a call's last 1,000 lines, totalling at most 1 MiB: a longer line ends any call
//! but the run call, whose output is passed on whole. The run takes the work-folder key's lock ([`hold_key`], then
//! [`hold_key_waiting`] in slices from `run/key_wait.rs` up to its bound) before its remote slot.

use std::cell::Cell;
use std::fs::File;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gate_args::TestSeams;
use gate_state::{FallbackReason, LowDiskFacts, MissingNeed};
use gate_win32::OwnedMutexGuard;
use gate_wire::EngineKind;
use gate_wire::floor::{PruneStart, free_of_line};
use jiff::SignedDuration;

use super::drain::Drain;
#[cfg(all(test, feature = "test-seams"))]
use super::git;
use super::git::GitBounds;
use super::held::Held;
use super::inputs;
use super::lfs;
use super::outputs::{self, from};
use super::retry;
use super::say;
use super::snapshot::{Place, Snapshot};
use super::syncback;
use super::toolchain::Reported;
use super::transport::Transport;
use super::watchdog::{self, Kill};
use super::worktree_lock::Locked;
use super::{BoxKill, CpuUsed, KeyWait, RemoteCall, RemoteClient, RemoteOutcome, Sibling, Split, TRANSFER_FAILED, WarmEnd};
use crate::boxside::outputs::OUTPUTS_BUDGET;
use crate::commit::forward::Checked;

pub(super) use called::{Called, Received, Transferred};
pub(super) use feed::{RawSink, Sent};
pub(super) use limits::{Limits, Watch};
#[cfg(feature = "test-seams")]
pub(crate) use locks::local_transport;
pub(crate) use locks::{KEY_WAIT_SLICE, KeyHold, hold_mutex_waiting, hold_records};
#[cfg(test)]
pub(crate) use said::cold_line;
pub(super) use said::watchdog_line;
pub(crate) use said::{
    Warm, box_slots_cached, box_slots_of, created_of, local_sdk_listing, no_box, other_build, outside_worktree, reboot_pending, sdks_of, shell_said,
    their_version, unnamed, warm_of,
};
pub(super) use watched::Pull;

use limits::{OneCall, OneStall};
use locks::{found, hold_key, hold_key_waiting};
use phases::Phases;
use reader::PolledLines;
use said::dotnet_limit;

mod called;
mod calls;
mod ends;
mod feed;
mod heard;
mod limits;
mod locks;
mod needs;
mod phases;
mod preflight;
mod push;
mod reader;
mod repos;
mod run_call;
mod said;
mod started;
mod tree;
mod watched;

/// The most bytes a call's job may have written and still be made again after a failure before the banner: ssh's own
/// failure writes one line, and another fetch from a builder would start a fresh count against its cap.
const RETRY_WRITTEN: u64 = 1 << 20;
/// How often the retry pause looks at the console interrupt.
const PAUSE_STEP: Duration = Duration::from_millis(20);
/// The box's heartbeat, `gate-remote-heartbeat: <digits>` on standard error: progress, kept out of the log.
const HEARTBEAT: &str = "gate-remote-heartbeat: ";
/// The builder's boot time, which the preflight and the `boot` call say.
const BOOT: &str = "gate: remote boot ";
/// How far apart two boot times of one builder may be and still be one boot.
const BOOT_SLACK: SignedDuration = SignedDuration::from_secs(30);
/// The line said when `--test-remote-interrupt-at` is given but the console handler that would carry the interrupt
/// could not be installed.
const NO_HANDLER: &str = "gate: --test-remote-interrupt-at needs the console handler; it could not be installed";
/// The most of a call's standard output one read of a raw copy takes.
const RAW_CHUNK: usize = 64 * 1024;
/// How often an outputs pull says its progress while it runs, counted from the pull's start, before its first call,
/// across all its calls.
const OUTPUTS_PROGRESS: Duration = Duration::from_secs(30);
/// How long the outputs call after the PC's own cut of the run call asks the box to wait for the run's pack
/// (`CutWaitMs`): 120 s, the most the box waits ([`gate_wire::CUT_WAIT_CAP_MS`]).
const CUT_WAIT: Duration = Duration::from_millis(gate_wire::CUT_WAIT_CAP_MS);
/// How long the PC's check of a builder's work volume may run after a stalled call: past the box's own
/// 20 s window, whose stuck check then stays on its write, so the PC ends the call here, while a Ctrl+C still ends it.
const VOLUME_BOUND: Duration = Duration::from_secs(45);

/// The Rust client: over ssh, or over the local transport of `--test-remote-transport`.
pub(crate) struct RustClient {
    /// The way to the builder: `None` for the ssh transport until a routed attempt first needs it ([`found`]), so a
    /// run that never routes never looks for ssh.
    transport: Option<Box<dyn Transport>>,
    /// The bounds of each git call of the attempt, its limit and its readers' drain; the drain also bounds the readers
    /// of this PC's `dotnet --list-sdks` read.
    git: GitBounds,
    /// The pause before a retry.
    pause: Duration,
    /// The pauses before the first and the second retry of a transfer after the command.
    transfer_pauses: [Duration; retry::TRANSFER_RETRIES],
    /// How long a bounded call, the `stop` or the `boot`, may take.
    bound: Duration,
    /// `--test-stall-ms`: the stall window, given as it is, with no floor.
    stall_ms: Option<u64>,
    /// `--test-remote-timeout-ms`: with `--test-remote-watch-call` naming a call other than `run`, that call's transfer
    /// ceiling, or the `ls-remote` deadline, in milliseconds.
    timeout_ms: Option<u64>,
    /// `--test-remote-backstop-ms`: the run call's backstop, in milliseconds, in place of five ceilings and 60 s.
    backstop_ms: Option<u64>,
    /// How long the outputs call after the PC's own cut of the run call asks the box to wait for the run's pack:
    /// `--test-remote-cut-wait-ms`, else [`CUT_WAIT`].
    cut_wait: Duration,
    /// `--test-remote-cut-from-line`: the text of the logged line from which the run call's stall window and backstop
    /// count.
    cut_from_line: Option<String>,
    /// How far before the moment it is taken each attempt's snapshot time is put: `--test-remote-snapshot-age-ms`, else
    /// none.
    snapshot_age: Duration,
    /// `--test-remote-watch-call`: the one call `--test-stall-ms` applies to, when it is not the whole run's, and
    /// `--test-remote-timeout-ms` too, which names a call other than `run`; the backstop seam is the run call's alone.
    watch_call: Option<String>,
    /// `--test-remote-interrupt-at`: the call after whose first output byte the client raises the console interrupt.
    interrupt_at: Option<String>,
    /// `--test-remote-channel-fault`: the fault the PC's side of an outputs pull's or a put's data channel takes.
    channel_fault: Option<String>,
    /// `--test-remote-channel-send-buffer-bytes`: the send buffer the PC's connection of a put's data channel gets.
    channel_send_buffer: Option<u32>,
    /// `--test-local-sdks`: this PC's SDK list, read in place of `dotnet --list-sdks`.
    local_sdks: Option<String>,
    /// How long this PC's `dotnet --list-sdks` may take: `--test-dotnet-limit-ms`, else 30 s.
    dotnet_limit: Duration,
    /// The most bytes the job of the sync-back's fetch may write: `--test-remote-fetch-cap-bytes`, else 4 GiB.
    fetch_cap: u64,
    /// The most bytes the files a back commit writes into the worktree may total: `--test-remote-apply-cap-bytes`,
    /// else 4 GiB.
    apply_cap: u64,
    /// The box's outputs budget: `--test-remote-outputs-budget-bytes`, else 50 GiB. What the outputs fetch is capped
    /// at, and what the install unpacks its archive to.
    outputs_budget: u64,
    /// The most bytes one put of the inputs may total, decompressed: `--test-remote-inputs-budget-bytes`, else 4 GiB.
    inputs_budget: u64,
    /// The most bytes one put of LFS objects may total: `--test-remote-lfs-budget-bytes`, else 16 GiB.
    lfs_budget: u64,
    /// The most bytes of one call's output written to the gate's log: `--test-remote-log-cap-bytes`, else 256 MiB.
    log_cap: u64,
    /// `--test-own-start-fails`: this gate's start, which names the sync-back's quarantine, cannot be read.
    own_start_fails: bool,
    /// `--test-remote-hint-from-pull`: the hang hint is due only during the outputs pull, counted from its start.
    hint_from_pull: bool,
    /// How often an outputs pull says its progress: `--test-outputs-progress-ms`, else 30 s.
    outputs_progress: Duration,
    /// `--test-remote-tamper`: the change the client makes to its own folders at one point of the run.
    #[cfg(feature = "test-seams")]
    tamper: Option<String>,
    /// `--test-remote-park`: the point an attempt parks at, and the file it waits for there.
    #[cfg(feature = "test-seams")]
    park: Option<(String, PathBuf)>,
    /// What the drain polls and the drained attempts since the last attempt that was not drained learned of the work
    /// folder, which the next attempt's preflight then cannot ([`Carried`]).
    carried: Carried,
    /// What the drain polls since the last attempt logged, so each of their lines is in the log once.
    polled: Arc<PolledLines>,
}

/// What a drain poll, or an attempt the builder's drain refused, learned of the work folder of one builder that the
/// next attempt's own preflight cannot, the box having made it by then: whether the box laid out the work tree new,
/// which counts the next attempt's tree as new ([`Attempt::cold_ceiling`]), and the bare repositories it created, which
/// the next attempt pushes as created ([`Attempt::pushes`]). Carried to each attempt until one is not drained.
#[derive(Default)]
struct Carried {
    /// The builder whose work folder this is.
    host: String,
    new_tree: bool,
    created: Vec<String>,
}

impl Carried {
    /// Takes in what the preflight of an attempt or poll to `host` found: a `new_tree`, and the `created` bares.
    fn add(&mut self, host: &str, new_tree: bool, created: &[String]) {
        if self.host != host {
            *self = Carried {
                host: host.to_owned(),
                ..Carried::default()
            };
        }
        self.new_tree |= new_tree;
        for bare in created {
            if !self.created.contains(bare) {
                self.created.push(bare.clone());
            }
        }
    }

    /// What this carries to an attempt to `host`: all of it for the builder it was learned of, nothing for another.
    fn taken_for(self, host: &str) -> Carried {
        if self.host == host { self } else { Carried::default() }
    }
}

impl RustClient {
    /// The client over `ssh.exe`, whose builder root is the builder layout's, with the run's `seams`. ssh is looked for
    /// along the gate's own `PATH` only once a routed attempt needs it ([`found`]).
    pub(crate) fn ssh(seams: &TestSeams) -> RustClient {
        RustClient::over(None, seams)
    }

    /// The client of the local transport `transport` names, with the request's seams; else the line saying why the
    /// transport cannot be used, or why the stand-in `--test-remote-ssh` names cannot be found.
    #[cfg(feature = "test-seams")]
    pub(crate) fn local(seams: &TestSeams, transport: &str) -> Result<RustClient, String> {
        let local = local_transport(transport, seams.remote_ssh.as_deref())?;
        Ok(RustClient::over(Some(Box::new(local)), seams))
    }

    /// The client over `transport`, the ssh one looked for later when `None`, each limit its constant unless `seams`
    /// gives one in its place, as only a gate built with the test seams can.
    fn over(transport: Option<Box<dyn Transport>>, seams: &TestSeams) -> RustClient {
        RustClient {
            transport,
            git: GitBounds::of(seams),
            pause: retry::pause(seams),
            transfer_pauses: retry::transfer_pauses(seams),
            bound: retry::bound(seams),
            stall_ms: seams.stall_ms,
            timeout_ms: seams.remote_timeout_ms,
            backstop_ms: seams.remote_backstop_ms,
            cut_wait: seams.remote_cut_wait_ms.map_or(CUT_WAIT, Duration::from_millis),
            cut_from_line: seams.remote_cut_from_line.clone(),
            snapshot_age: seams.remote_snapshot_age_ms.map_or(Duration::ZERO, Duration::from_millis),
            watch_call: seams.remote_watch_call.clone(),
            interrupt_at: seams.remote_interrupt_at.clone(),
            channel_fault: seams.remote_channel_fault.clone(),
            channel_send_buffer: seams.remote_channel_send_buffer_bytes,
            local_sdks: seams.local_sdks.clone(),
            dotnet_limit: dotnet_limit(seams),
            fetch_cap: seams.remote_fetch_cap_bytes.unwrap_or(watchdog::FETCH_CAP),
            apply_cap: seams.remote_apply_cap_bytes.unwrap_or(watchdog::APPLY_CAP),
            outputs_budget: seams.remote_outputs_budget_bytes.unwrap_or(OUTPUTS_BUDGET),
            inputs_budget: seams.remote_inputs_budget_bytes.unwrap_or(inputs::INPUTS_BUDGET),
            lfs_budget: seams.remote_lfs_budget_bytes.unwrap_or(gate_inputs::lfs::LFS_BUDGET),
            log_cap: seams.remote_log_cap_bytes.unwrap_or(watchdog::LOG_CAP),
            own_start_fails: seams.own_start_fails,
            hint_from_pull: seams.remote_hint_from_pull,
            outputs_progress: seams.outputs_progress_ms.map_or(OUTPUTS_PROGRESS, Duration::from_millis),
            #[cfg(feature = "test-seams")]
            tamper: seams.remote_tamper.clone(),
            #[cfg(feature = "test-seams")]
            park: seams.remote_park.clone(),
            carried: Carried::default(),
            polled: Arc::default(),
        }
    }
}

impl RemoteClient for RustClient {
    fn hold_key(&self, call: &RemoteCall<'_>) -> Result<Option<OwnedMutexGuard>, Option<String>> {
        hold_key(call).map(Some)
    }

    fn hold_key_waiting(&self, call: &RemoteCall<'_>, wait: Duration) -> Result<KeyWait, String> {
        Ok(match hold_key_waiting(call, wait)? {
            KeyHold::Held(held) => KeyWait::Held(Some(held)),
            KeyHold::Busy => KeyWait::Busy,
            KeyHold::Interrupted => KeyWait::Interrupted,
        })
    }

    /// Looks for ssh on the routed attempt's first need of it, so a run that cannot find it falls back `client` before
    /// it takes a key lock, a ticket or a remote slot.
    fn ready(&mut self) -> Result<(), String> {
        found(&mut self.transport).map(drop)
    }

    fn run(&mut self, call: &RemoteCall<'_>) -> RemoteOutcome {
        self.attempted(call, Phases::All)
    }

    fn poll_drain(&mut self, call: &RemoteCall<'_>) -> RemoteOutcome {
        self.attempted(call, Phases::DrainPoll)
    }
}

/// A repository the run sends: its name in the run's lines, the main one's folder name or a sibling's; its worktree's
/// root; the name its bare repository on the builder is asked for by; and that bare repository as the box names it.
struct Repo {
    name: String,
    root: String,
    on_builder: String,
    bare: String,
}

/// What a run holds from before its snapshots until its last save: a pair's folders ([`Held`]), `None` for a run of one
/// repository; the worktree locks of its root and its siblings, until its last read of a worktree's files, so no other
/// run's sync-back or outputs install writes one of them while it is snapshotted; and, once those locks are let go
/// ([`Attempt::let_locks_go`]), the folders they were of, still open, so none is moved or replaced before its push is done.
struct RunHold {
    held: Option<Held>,
    locks: Vec<Locked>,
    folders: Vec<File>,
}

/// One repository's push: the repository, at `at` in the run's order, its snapshot, and whether the preflight created
/// its bare repository just now.
struct Push<'r> {
    at: usize,
    repo: &'r Repo,
    snapshot: &'r Snapshot,
    created: bool,
}

/// How the attempt ended.
#[derive(Debug)]
pub(super) enum End {
    /// The run call ended with this status, the command's own.
    Status(i64),
    /// The builder cannot take the run, for this reason: status 75, and the run falls back here.
    Refused(FallbackReason),
    /// This PC's own preflight compare refused the builder for running another gate build, its version as the builder
    /// said it, `None` when it said none: ends as [`End::Refused`] for [`FallbackReason::Version`] does, carrying the
    /// builder's version into [`RemoteOutcome::other_build`].
    OtherBuild(Option<String>),
    /// The snapshot push failed other than as a connection fails: ends as [`End::Refused`] for
    /// [`FallbackReason::Push`] does, carrying whether git said `promisor remote`, so the fallback's line adds the
    /// partial-clone hint ([`PROMISOR_HINT`]) through [`RemoteOutcome::detail`].
    PushFailed { promisor: bool },
    /// The builder's work folder does not hold the PC's build the run's `SentDigest` names: the box's `sent` tag, which
    /// no fallback answers, as the client runs the call once more with `--no-build` dropped ([`Attempt::run_called`]).
    SentRefused,
    /// The client failed, for this reason: status 1, with no fallback.
    Failed(String),
    /// The console interrupt ended it.
    Interrupted,
    /// The watchdog killed the run call, and the command was stopped, or it killed a fetch after it, the sync-back's or
    /// the outputs call, at its transfer ceiling or, the outputs call, for its silence: status 124.
    Killed,
    /// The run call's connection was lost: it exited 255, ssh's own failure status, other than before the banner. The
    /// run call returns it before anything is stopped, with where the run call's own lines are among the attempt's, so
    /// a fallback can leave them out. Nothing is synced back: status 255.
    Lost(Range<usize>),
    /// One of a sibling pair's repositories cannot be sent as the route decided, for the reason this line, `gate: not
    /// routed: sibling {name} {why}`, says: the run falls back `client` before the run call.
    NotRouted(String),
    /// A transfer after the command, the sync-back's or the outputs call, failed as a connection fails on every attempt,
    /// for this reason: [`Attempt::transferred`] turns it into the TRANSFER FAILED line and the run's status.
    TransferFailed(String),
    /// The builder's drain refused a preflight, inputs, LFS or run call with its `drain` tag, which no fallback
    /// answers: status 75 with no reason, and the run waits behind the drain.
    Draining(Drain),
}

/// The free bytes and the volume's size of a preflight's last free-space line and what its last prune line says
/// ([`gate_wire::floor::PruneStart`]); `None` when it said either line not, as an older box, a volume over its low mark
/// or a free space the box could not read leaves it.
fn low_disk_of(lines: &[String]) -> Option<(u64, u64, PruneStart)> {
    let (free, total) = lines.iter().rev().find_map(|line| free_of_line(line))?;
    let prune = lines.iter().rev().find_map(|line| PruneStart::of_line(line))?;
    Some((free, total, prune))
}

/// What the preflight found: the bare repositories it created just now, as its `gate: remote created {bare}` lines name
/// them, the builder's boot time, `None` when it said none, the SDKs it lists, `None` when it said no SDK line, the
/// tools its `Needs` named, and what the builder said of each of them, in that order, a tool it said nothing of left
/// out, and whether it said the work folder's tree is new ([`new_work_tree`](said::new_work_tree)); then each user tool path it was sent,
/// with the fingerprint the builder's copy records, `None` for one it said is missing or said nothing of
/// ([`user_tools_of`](said::user_tools_of)).
struct Prepared {
    created: Vec<String>,
    new_tree: bool,
    boot: Option<String>,
    sdks: Option<Vec<String>>,
    sent: Vec<String>,
    tools: Vec<(String, Reported)>,
    user_tools: Vec<(String, Option<String>)>,
}

/// The versions, `major.minor.patch`, of the builder's installs a routed run uses, as the parity step chose them after
/// the preflight: its Godot install, its Unreal Engine install and its Blender install, each `None` when none is chosen;
/// and the names the main repo's manifest `[env]` sets to an engine install, each with its kind, sent whether or not
/// one is chosen.
struct Chosen {
    godot: Option<String>,
    unreal: Option<String>,
    blender: Option<String>,
    engine_env: Vec<(String, EngineKind)>,
}

/// What the fallback line of a snapshot push whose git said `promisor remote` adds, in parentheses: a partial clone
/// lacked objects the push needs.
const PROMISOR_HINT: &str = "a partial clone lacks objects the push needs; git backfill fetches them";

/// The words `call`'s run call sends: its send's, which keep `--no-build`, once that send landed (`landed`); else its own.
fn run_words<'a>(call: &RemoteCall<'a>, landed: bool) -> &'a [String] {
    match call.send {
        Some(plan) if landed => &plan.words,
        _ => call.words,
    }
}

/// One run of the client: the call, the way to the builder, the limits, every line the attempt wrote to the log, and
/// the first line that could not be written.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact of the attempt, read by name; no two form a state machine"
)]
pub(super) struct Attempt<'c, 'a> {
    pub(super) call: &'c RemoteCall<'a>,
    pub(super) transport: &'c dyn Transport,
    /// The bounds of each git call of the attempt, its limit and its readers' drain; the drain also bounds the readers
    /// of this PC's `dotnet --list-sdks` read.
    pub(super) git: GitBounds,
    /// How long the snapshot, the send of the PC's build and the sync-back each wait for a worktree's lock another run
    /// holds: a lane-eligible run's own key-wait bound, else the git limit, which the sync-back's tests shorten without
    /// shortening its git calls. The outputs install waits by a limit of its own.
    pub(super) lock_wait: Duration,
    pause: Duration,
    /// The pauses before the first and the second retry of a transfer after the command ([`Attempt::transfer_call`]).
    transfer_pauses: [Duration; retry::TRANSFER_RETRIES],
    /// Whether the command exited 0 but a transfer after it failed every attempt ([`Attempt::transferred`]).
    transfer_failed: bool,
    pub(super) limits: Limits,
    one_call: Option<OneCall<'c>>,
    one_stall: Option<OneStall<'c>>,
    /// The call, `preflight`, `run` or `outputs`, after whose first output byte the console interrupt is raised, as a
    /// Ctrl+C would; or `install`, once the install has moved its first file and before it moves a second, so its line
    /// reads `1 of {m}`: an install of a single file ends before the seam is reached; or `stop`, as `run` and then once
    /// more while the stop call that Ctrl+C leads to runs; or `apply`, once a pair's sync-back has checked every patch
    /// and before it applies the first; or `lfs`, at the start of the LFS phase, before its first call.
    pub(super) interrupt_at: Option<&'c str>,
    /// `--test-remote-channel-fault`: the fault the PC's side of an outputs pull's or a put's data channel takes once it
    /// dialled the box ([`channel::Fault`](crate::remote::channel::Fault)).
    channel_fault: Option<&'c str>,
    /// `--test-remote-channel-send-buffer-bytes`: the send buffer the PC's connection of a put's data channel gets in
    /// place of [`channel::SEND_BUFFER`](crate::remote::channel::SEND_BUFFER).
    channel_send_buffer: Option<u32>,
    /// `--test-local-sdks`: this PC's SDK list, read in place of `dotnet --list-sdks`.
    local_sdks: Option<&'c str>,
    /// How long this PC's `dotnet --list-sdks` may take before it is killed and its list counts as unreadable.
    dotnet_limit: Duration,
    /// The most bytes the job of the sync-back's fetch may write.
    pub(super) fetch_cap: u64,
    /// The most bytes the files a back commit writes into the worktree may total.
    pub(super) apply_cap: u64,
    /// The box's outputs budget: the outputs fetch is capped at zstd's worst case for it, and the install unpacks its
    /// archive to it.
    pub(super) outputs_budget: u64,
    /// The most bytes one put of the inputs may total, decompressed: a set past it is not sent.
    pub(super) inputs_budget: u64,
    /// The most bytes one put of LFS objects may total: a set past it is not sent.
    pub(super) lfs_budget: u64,
    /// The most bytes of one call's output, its two streams counted together, written to the gate's log.
    log_cap: u64,
    /// `--test-own-start-fails`: this gate's start, which names the sync-back's quarantine, cannot be read.
    pub(super) own_start_fails: bool,
    /// `--test-remote-hint-from-pull`: the hang hint is not due before the outputs pull starts, and counts from the
    /// pull's start instead of the box's start marker.
    hint_from_pull: bool,
    /// `--test-remote-tamper`: the change made to the run's own folders at one point of it ([`tamper::at`](crate::remote::tamper::at)).
    #[cfg(feature = "test-seams")]
    tamper: Option<&'c str>,
    /// `--test-remote-park`: the point the attempt parks at, and the file it waits for there ([`Attempt::park_at`]).
    #[cfg(feature = "test-seams")]
    park: Option<&'c (String, PathBuf)>,
    /// Whether the run's outputs were brought back, as its outputs step ended ([`outputs::ended`]); `None` for a run
    /// that never reached it.
    pub(super) brought_back: Option<bool>,
    /// Whether the builder was sent the words with `--no-build` dropped ([`RemoteOutcome::dropped_no_build`]).
    dropped_no_build: bool,
    /// The builder low on disk the last preflight of the attempt that said a prune line found
    /// ([`RemoteOutcome::low_disk`]).
    low_disk: Option<LowDiskFacts>,
    /// What the toolchain check found the builder to lack ([`RemoteOutcome::missing`]).
    missing: Vec<MissingNeed>,
    /// How long the run call and each transfer took, as far as the attempt got: `phases` holds every part the run
    /// reached; the passed line leaves out the short ones.
    pub(super) split: Split,
    lines: Vec<String>,
    problem: Option<String>,
    /// Whether the run call or the outputs pull said the hang hint, which an attempt says once.
    hang_said: bool,
    /// When the box's start marker of the run came, which the hang hint counts the run from through the outputs pull
    /// too; `None` until a run call heard it.
    command_started: Option<Instant>,
    /// The moment the attempt began making its snapshot, by this PC's clock ([`Attempt::snapshots`]), less the
    /// `--test-remote-snapshot-age-ms` age when a test gives one: the last write each file its outputs install moves into
    /// place takes; `None` until it began.
    pub(super) snapshot_taken: Option<std::time::SystemTime>,
    /// What the run read of the record of the worktree's outputs before its manifest ([`from::at_manifest`]); `None`
    /// when it read none, and it then claims nothing.
    pub(super) outputs_read: Option<from::Read>,
    /// How far before the moment the snapshot begins its time is put: none but under `--test-remote-snapshot-age-ms`.
    snapshot_age: Duration,
    /// How often an outputs pull says its progress while it runs.
    outputs_progress: Duration,
    /// The outputs pull the call being made is, while the outputs call is made; `None` for every other call.
    pulling: Option<Pull>,
    /// The progress periods the outputs pull being made has said, one count across all its calls, so a call made again
    /// says no period an earlier call of the pull said; 0 as each pull starts.
    pull_periods_said: Cell<u128>,
    /// The bytes the last call with a raw copy had written into its sink by its end: what the outputs pull received,
    /// which for a pull whose call was made again is the last call's alone, each call writing its archive anew.
    pub(super) pulled_bytes: u64,
    /// When that call's raw copy wrote its last byte, `None` when it wrote none: the outputs archive's last byte, which
    /// for a pull whose call was made again is the last call's too.
    pub(super) pulled_last: Option<Instant>,
    /// The load-adjusted seconds the box said it counted for the command, `None` until the run call that counts said
    /// them.
    adjusted: Option<f64>,
    /// The most memory the box said the command's job had committed at once, in bytes, `None` until the run call that
    /// counts said it.
    peak_commit: Option<u64>,
    /// The CPU the box said the command used and how many processes it ran, `None` until the run call that counts said
    /// them.
    cpu: Option<CpuUsed>,
    /// The kill the box's kill tag named, set once the run call that counts heard it, which then ends as the box's own
    /// kill however the call ended.
    box_killed: Option<BoxKill>,
    /// Whether the killed run's narrowed set is pulled after the box's kill: only after a run call that exited 124 of
    /// its own, with no cut and no Ctrl+C raised by then ([`Attempt::box_kill_heard`]).
    box_kill_pulls: bool,
    /// The PC's own watchdog cut of the run call, its stall or its backstop, set as it cuts the call; `None` for any other
    /// end, a box kill included. The run's verdict comes from it, never from a later kill line of a fetch after the cut.
    pc_cut: Option<Kill>,
    /// The kill the box's kill tag named on the last run call made, as its readers heard it whatever the call's end, a
    /// call a Ctrl+C cut or the client failed included; `None` before a run call, and after one that heard no kill tag.
    run_kill_heard: Option<BoxKill>,
    /// The run's folders and locks, held from before its snapshots until its last save; `None` before and once let go.
    held_run: Option<RunHold>,
    /// The folder every git call about a pair's repository stops its search at, the pair's parent folder; `None` for a
    /// run of one repository.
    ceiling: Option<PathBuf>,
    /// Where git found each of a pair's repositories at its check, by its root, which every later git call about it is
    /// given ([`Bounded::variables`](crate::remote::snapshot::Bounded::variables)) while the pair is held; empty for a run of one repository and
    /// once let go.
    places: Vec<(String, Place)>,
    /// This PC's newest .NET SDK major once [`Attempt::local_major`] has read it, so one run lists the SDKs once
    /// however many of its repositories need it; `None` before.
    local_major: Option<u64>,
    /// How a warm-up's run call ended, once it has ([`Attempt::warm_ran`]); `None` before, and for a call that is no
    /// warm-up.
    warm: Option<WarmEnd>,
    /// Whether a call of the attempt said the box's start marker, however the call ended, a failure included.
    marker_seen: bool,
    /// Whether the attempt began its box run call: its preflight passed and its snapshot was pushed.
    run_call_started: bool,
    /// Whether the run call's connection was lost after the start marker and the attempt fell back after it
    /// ([`Attempt::falls_back_after_loss`]): the command may have run on the builder.
    lost_mid_run: bool,
    /// Whether the attempt ended on a preflight or push the client cut ([`Attempt::not_started_if_killed`]).
    setup_cut: bool,
    /// How a commit stage's sync-back ended, once it has; `None` before, and for a call that is no stage.
    pub(super) staged: Option<syncback::Staged>,
    /// What a commit stage whose hooks passed checked, its fixes applied: the `HEAD` it sent and the checked tree, or why
    /// they could not be read; `None` before, and for every other end ([`syncback::Staged`]).
    pub(super) checked: Option<Result<Checked, String>>,
    /// The run call's ceiling, in whole seconds, once it was raised for a work tree the preflight found new
    /// ([`Attempt::raise_ceiling`]); `None` while it is the call's own.
    raised: Option<u64>,
    /// `--test-remote-backstop-ms`: the run call's backstop, which a raised ceiling leaves as it is; `None` without the
    /// seam.
    backstop_seam: Option<Duration>,
    /// How long the outputs call after the PC's own cut of the run call asks the box to wait for the run's pack
    /// (`CutWaitMs`): [`CUT_WAIT`], or `--test-remote-cut-wait-ms`.
    pub(super) cut_wait: Duration,
    /// `--test-remote-cut-from-line`: the text of the line the run call's stall window and backstop count from once its
    /// reader has written it to the log; `None` without the seam, whose clocks count from the call's start.
    cut_from_line: Option<&'c str>,
    /// What the drain polls and drained attempts before this attempt learned of the work folder, with what this
    /// attempt's own preflight found taken in ([`Carried`]).
    carried: Carried,
    /// For a drain poll alone, what the polls of its wait logged. A poll's own lines go to the log alone
    /// ([`Attempt::say`]), as the console of a run waiting behind the drain gets only the drain's lines, and a line an
    /// earlier poll logged is not logged again.
    polled: Option<Arc<PolledLines>>,
}

/// A send of the PC's build that landed ([`Attempt::sent_build`]): the digest of its manifest line, the run call's
/// `SentDigest`, and the withheld-outputs marker it took out, which a run the box then refuses for that build writes.
struct Landed {
    digest: String,
    withheld: Option<PathBuf>,
}

/// Whether a run call `called` whose connection was lost has its disconnected run's narrowed set fetched
/// ([`Attempt::lost_fetched`]): only when it heard the command's start marker and none of the box's own end, its back
/// commit lines, its "no back commit" line or its outputs line.
fn lost_fetches(called: &RunEnd) -> bool {
    let box_end_heard = called.back_commits.is_some() || called.back_commit_none || called.outputs.is_some();
    called.started && !box_end_heard
}

/// How a run call ended ([`Attempt::run_call`]): its end, the last standard error lines of the call that counts that
/// are the box's outputs line, its outputs size line and its back commits line, whether that call said on standard
/// error that the run's command left its tree as the snapshot had it or that the box skipped outputs for names this PC
/// cannot take, whether the box said the run's start marker, and the call's last standard error line that is neither a
/// heartbeat nor one of the box's protocol lines.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact the call's streams said, read by name; no two form a state machine"
)]
struct RunEnd {
    end: End,
    outputs: Option<outputs::OutputsLines>,
    back_commits: Option<String>,
    back_commit_none: bool,
    names_skipped: bool,
    cross_not_brought_back: bool,
    started: bool,
    last_error: Option<String>,
}

/// The eight hex digits of `commit` a push's lines name its snapshot by.
fn short_commit(commit: &str) -> &str {
    commit.get(..8).unwrap_or(commit)
}

/// Each sibling's name beside one of its values, as the run call's `SiblingSnapshots` and `SiblingBases` carry them.
type BySibling = Vec<(String, String)>;

/// What the run call says of a pair's siblings, `repos` past the main one, each beside its snapshot in `siblings`: each
/// sibling's name and its snapshot's commit (`SiblingSnapshots`), and each sibling's name and its default branch, for
/// the siblings that have one (`SiblingBases`).
fn sibling_fields(repos: &[Repo], siblings: &[Snapshot]) -> (BySibling, BySibling) {
    let pairs = || repos.iter().skip(1).zip(siblings);
    let snapshots = pairs().map(|(repo, sibling)| (repo.name.clone(), sibling.commit.clone())).collect();
    let bases = pairs()
        .filter_map(|(repo, sibling)| sibling.base.as_ref().map(|base| (repo.name.clone(), base.name.clone())))
        .collect();
    (snapshots, bases)
}

/// The run call's LFS digests of the content `lfs` sends: the main repository's `LfsDigest`, `None` when it sends none,
/// and each sibling's name and digest for the siblings that send some (`SiblingLfsDigests`).
fn lfs_digests(lfs: &[lfs::Sending]) -> (Option<&str>, BySibling) {
    let main = lfs.iter().find(|sending| sending.at == 0).map(|sending| sending.digest.as_str());
    let siblings = lfs
        .iter()
        .filter(|sending| sending.at > 0)
        .map(|sending| (sending.repo.clone(), sending.digest.clone()))
        .collect();
    (main, siblings)
}

#[cfg(all(test, feature = "test-seams"))]
impl<'c, 'a> Attempt<'c, 'a> {
    /// An attempt of `call` through `transport` with no pause before a retry, as the sync-back's tests drive one.
    pub(super) fn for_tests(call: &'c RemoteCall<'a>, transport: &'c dyn Transport) -> Attempt<'c, 'a> {
        Attempt {
            call,
            transport,
            git: git::GIT_BOUNDS,
            lock_wait: git::TEST_HANG_GUARD,
            pause: Duration::ZERO,
            transfer_pauses: [Duration::ZERO; crate::remote::retry::TRANSFER_RETRIES],
            transfer_failed: false,
            limits: Limits::for_tests(),
            one_call: None,
            one_stall: None,
            interrupt_at: None,
            channel_fault: None,
            channel_send_buffer: None,
            local_sdks: None,
            dotnet_limit: git::DOTNET_LIMIT,
            fetch_cap: watchdog::FETCH_CAP,
            apply_cap: watchdog::APPLY_CAP,
            outputs_budget: OUTPUTS_BUDGET,
            inputs_budget: inputs::INPUTS_BUDGET,
            lfs_budget: gate_inputs::lfs::LFS_BUDGET,
            log_cap: watchdog::LOG_CAP,
            own_start_fails: false,
            hint_from_pull: false,
            tamper: None,
            park: None,
            brought_back: None,
            dropped_no_build: call.dropped_no_build,
            low_disk: None,
            missing: Vec::new(),
            split: Split::default(),
            lines: Vec::new(),
            problem: None,
            hang_said: false,
            command_started: None,
            snapshot_taken: None,
            outputs_read: None,
            snapshot_age: Duration::ZERO,
            outputs_progress: OUTPUTS_PROGRESS,
            pulling: None,
            pull_periods_said: Cell::new(0),
            pulled_bytes: 0,
            pulled_last: None,
            adjusted: None,
            peak_commit: None,
            cpu: None,
            box_killed: None,
            box_kill_pulls: false,
            pc_cut: None,
            run_kill_heard: None,
            held_run: None,
            ceiling: None,
            places: Vec::new(),
            local_major: None,
            warm: None,
            marker_seen: false,
            run_call_started: false,
            lost_mid_run: false,
            setup_cut: false,
            staged: None,
            checked: None,
            raised: None,
            backstop_seam: None,
            cut_wait: crate::remote::client::CUT_WAIT,
            cut_from_line: None,
            carried: Carried::default(),
            polled: None,
        }
    }
}

#[cfg(all(test, feature = "test-seams"))]
#[expect(clippy::expect_used, reason = "a test whose interrupt or transport cannot be made must fail loudly")]
mod tests;
