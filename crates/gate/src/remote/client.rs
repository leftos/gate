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
use std::fs::{File, OpenOptions};
use std::io;
use std::net::Ipv4Addr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use gate_args::BoxVerb;
use gate_args::TestSeams;
use gate_args::is_godot_console;
use gate_inputs::lfs::{Blob, Listed, Small, is_attributes, is_small_blob};
use gate_state::v1::{self, WarmFailure};
use gate_state::{FallbackReason, LowDiskFacts, LowDiskPrune, MissingNeed};
use gate_win32::{Interrupt, Job, OwnedMutexGuard, Share};
use gate_wire::floor::{PruneStart, free_of_line};
use gate_wire::{EngineKind, GIB, build_version};
use jiff::{SignedDuration, Timestamp};

use gate_router::{BuilderOs, Config, DROPPED_NO_BUILD_LINE, SendPlan, UsedTool, build_settings, escaped, repo_name};
use gate_wire::{PairRefused, Payload, VOLUME_ANSWERS, VOLUME_STUCK, warm_line};

use super::channel;
use super::drain::Drain;
use super::env_paths;
use super::git::{self, Git, GitBounds, GitError};
use super::held::{Held, sibling_who};
use super::inputs;
use super::launch::{KILL_WAIT, KILLED, call_job, launched, piped_launch};
use super::lfs;
use super::outputs::{self, Unbuilt, from};
use super::parity;
use super::payload::{self, Location, RunCall, WarmCall};
use super::retry::{self, GIT_SSH_FAILED, SSH_FAILED};
use super::say;
use super::snapshot::{self, Bounded, Place, Snapshot};
use super::syncback;
#[cfg(feature = "test-seams")]
use super::tamper;
use super::toolchain::{self, GodotChoice, GodotRefusal, Manifest, NoChosenGodot, Pin, Reported, Version};
use super::transport::{Profile, Transport, Wire};
use super::watchdog::{self, Cut, Kill};
use super::worktree_lock::{self, Folder, Locked, Wait};
use super::{
    BoxKill, FAILED, FAILED_RUN, INSTALL_UNTRUSTED, KeyWait, REFUSED, RemoteCall, RemoteClient, RemoteOutcome, Split, WarmEnd, Warmth, install_why,
    root_busy_why, root_why,
};
use crate::boxside::outputs::OUTPUTS_BUDGET;
use crate::commit::forward::Checked;
use crate::durations::routed_usual;
use crate::environment::Variables;
use crate::no_build;
use crate::outputs::archive::sent_limit;
use crate::route::{self, open_followed};
use crate::run::CONTROL_C_EXIT;
use crate::user_tool;

pub(super) use called::{Called, Received, Transferred};
pub(super) use feed::{RawSink, Sent};
pub(super) use limits::{Limits, Watch};
#[cfg(feature = "test-seams")]
pub(crate) use locks::local_transport;
pub(crate) use locks::{KEY_WAIT_SLICE, KeyHold, hold_mutex_waiting, hold_records};
pub(super) use said::watchdog_line;
pub(crate) use said::{
    Warm, box_slots_cached, box_slots_of, cold_line, created_of, local_sdk_listing, no_box, other_build, outside_worktree, reboot_pending, sdks_of,
    shell_said, their_version, unnamed, warm_of,
};
pub(super) use watched::Pull;

use called::{CallEnd, Echo, Unfinished, bounded_line, called_of, channel_why};
use feed::{Archived, CallOnly, Fed, Feeder, Input, PutDial, console_of, fed};
use heard::{Progress, ProtocolLines, push_size, seconds};
use limits::{OneCall, OneStall, stall_seam};
#[cfg(feature = "test-seams")]
use locks::PARK_HANG_GUARD;
use locks::{call_command, found, hold_key, hold_key_waiting};
use reader::{PolledLines, Reader, Reading, Shared, first_logged, held, out_relayed, relayed, say_on};
use said::{Loss, after_loss, boot_time, box_slots_kept, dotnet_limit, new_work_tree, said_created, user_tools_of};
use watched::{Feeding, HangPhase, Looks, PullWatch, RunHang, Watched, Watching};

mod called;
mod feed;
mod heard;
mod limits;
mod locks;
mod reader;
mod said;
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

/// What one attempt of the client makes: every phase of the run, or the preflight alone of a drain poll.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phases {
    All,
    DrainPoll,
}

/// Why `transport` starts nothing for `call`: its program lies inside one of the call's worktrees, which are known only
/// once the call is made.
fn judged_outside(transport: &mut dyn Transport, call: &RemoteCall<'_>) -> Result<(), String> {
    std::iter::once(call.root)
        .chain(call.siblings.iter().map(super::Sibling::root))
        .try_for_each(|root| transport.judge(Path::new(root)))
}

impl RustClient {
    /// One attempt of `call` with fresh limits, making `phases`, and its outcome. A drain poll says neither the raised
    /// stall line nor the missing handler's, which the run's own attempts say.
    fn attempted(&mut self, call: &RemoteCall<'_>, phases: Phases) -> RemoteOutcome {
        let transport = match found(&mut self.transport) {
            Ok(transport) => transport,
            Err(why) => return RemoteOutcome::not_started(why),
        };
        if let Err(why) = judged_outside(transport, call) {
            return RemoteOutcome::not_started(why);
        }
        let one = self.watch_call.as_deref();
        let (stall_ms, one_stall) = stall_seam(self.stall_ms, one, self.cut_from_line.is_some());
        let (stall, raised) = watchdog::stall_window(call.stall, stall_ms);
        let mut attempt = Attempt {
            call,
            transport: &*transport,
            git: self.git,
            lock_wait: call.lane.map_or(self.git.limit, |lane| lane.worktree_wait),
            pause: self.pause,
            transfer_pauses: self.transfer_pauses,
            transfer_failed: false,
            limits: Limits::starting((call.timeout, call.critical), stall, self.backstop_ms, self.bound),
            one_call: one.map(|name| OneCall {
                name,
                ceiling: self.timeout_ms.map(Duration::from_millis),
            }),
            one_stall,
            interrupt_at: self.interrupt_at.as_deref(),
            channel_fault: self.channel_fault.as_deref(),
            channel_send_buffer: self.channel_send_buffer,
            local_sdks: self.local_sdks.as_deref(),
            dotnet_limit: self.dotnet_limit,
            fetch_cap: self.fetch_cap,
            apply_cap: self.apply_cap,
            outputs_budget: self.outputs_budget,
            inputs_budget: self.inputs_budget,
            lfs_budget: self.lfs_budget,
            log_cap: self.log_cap,
            own_start_fails: self.own_start_fails,
            hint_from_pull: self.hint_from_pull,
            #[cfg(feature = "test-seams")]
            tamper: self.tamper.as_deref(),
            #[cfg(feature = "test-seams")]
            park: self.park.as_ref(),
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
            snapshot_age: self.snapshot_age,
            outputs_progress: self.outputs_progress,
            pulling: None,
            pull_periods_said: Cell::new(0),
            pulled_bytes: 0,
            pulled_last: None,
            adjusted: None,
            peak_commit: None,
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
            staged: None,
            checked: None,
            raised: None,
            backstop_seam: self.backstop_ms.map(Duration::from_millis),
            cut_wait: self.cut_wait,
            cut_from_line: self.cut_from_line.as_deref(),
            carried: carried_for(&mut self.carried, phases, call.host()),
            polled: polled_for(&mut self.polled, phases),
        };
        if phases == Phases::DrainPoll {
            let (end, polled) = attempt.drain_polled();
            if let Some(prepared) = polled {
                self.carried.add(call.host(), prepared.new_tree, &prepared.created);
            }
            return attempt.outcome(end);
        }
        if let Some(line) = raised {
            attempt.say(line);
        }
        if attempt.interrupt_at.is_some() && call.interrupt.is_none() {
            attempt.told(NO_HANDLER);
        }
        let (Ok(end) | Err(end)) = attempt.phases();
        // An attempt the drain refused, before its run call or at it, never used the work folder its preflight found:
        // the next attempt takes it on.
        if matches!(end, End::Draining(_)) {
            self.carried = std::mem::take(&mut attempt.carried);
        }
        attempt.outcome(end)
    }
}

/// What an attempt making `phases` on the builder `host` takes over of `carried`: a whole attempt, all of it that is for
/// that builder ([`Carried::taken_for`]), leaving none; a drain poll, nothing.
fn carried_for(carried: &mut Carried, phases: Phases, host: &str) -> Carried {
    match phases {
        Phases::All => std::mem::take(carried).taken_for(host),
        Phases::DrainPoll => Carried::default(),
    }
}

/// What an attempt making `phases` logs its lines past, by `polled`, what the polls since the last whole attempt logged:
/// that for a drain poll, and nothing for a whole attempt, which logs all of its own and ends the wait those polls were
/// of.
fn polled_for(polled: &mut Arc<PolledLines>, phases: Phases) -> Option<Arc<PolledLines>> {
    match phases {
        Phases::All => {
            *polled = Arc::default();
            None
        }
        Phases::DrainPoll => Some(Arc::clone(polled)),
    }
}

/// What the line of a run that stays here for one of its pair's repositories starts with.
const NOT_ROUTED: &str = "gate: not routed: ";
/// Why a worktree whose lock another run holds past the lock wait keeps the run here: the holder may be another routed
/// run's snapshot, push or sync-back.
const BUSY: &str = "is busy with another routed run";
/// Why a pair's repository keeps the run here when git finds it elsewhere after its save than at its check.
const MOVED_GIT: &str = "changed its git location while it was held";

/// The status of an attempt that ended `status`, the warm-up having ended as `warm`: a warm-up that failed never hands
/// back a passing status, as one the box did not confirm ends 0.
fn warm_status(status: i64, warm: Option<&WarmEnd>) -> i64 {
    if status == 0 && matches!(warm, Some(WarmEnd::Failed { .. })) {
        FAILED
    } else {
        status
    }
}

/// What `attempt`'s run call carries of its outputs ([`outputs::sent`]): nothing for a warm-up, which reads, saves and
/// marks no outputs state whatever output globs its call holds.
fn outputs_sent<'a>(attempt: &mut Attempt<'_, 'a>) -> Result<outputs::Sent<'a>, End> {
    match attempt.call.warmth {
        Warmth::WarmUp { .. } => Ok(outputs::Sent::nothing()),
        Warmth::Unasked | Warmth::Consented(_) => outputs::sent(attempt),
    }
}

/// The end of a run that stays here for its repository said as `who`, the main one's folder name or `sibling {name}`,
/// for `why`: `gate: not routed: {who} {why}`.
fn not_routed(who: &str, why: impl std::fmt::Display) -> End {
    End::NotRouted(format!("{NOT_ROUTED}{who} {why}"))
}

/// How the run's repository `name` at `at` in its order is said in a refusal: the main one, first, by its folder name;
/// a sibling as `sibling {name}`.
fn who(at: usize, name: &str) -> String {
    if at == 0 { name.to_owned() } else { sibling_who(name) }
}

/// The end of a run whose worktree `name`'s lock another routed run holds past the wait, the main one's, named
/// `leaf`, or a sibling's.
fn busy(leaf: &str, name: &str) -> End {
    let who = if name == leaf { name.to_owned() } else { sibling_who(name) };
    not_routed(&who, BUSY)
}

/// `end`, a failure of the pair's sibling `name`, as the run staying here naming it; any other end as it is.
fn sibling_end(name: &str, end: End) -> End {
    match end {
        End::Failed(why) => not_routed(&sibling_who(name), format_args!("cannot be sent: {why}")),
        end => end,
    }
}

/// `end` of the pair's repository at `at` in the run's order, named `name`: the main one's, first, as it is; a
/// sibling's as [`sibling_end`] has it.
fn repo_end(at: usize, name: &str, end: End) -> End {
    if at == 0 { end } else { sibling_end(name, end) }
}

/// Whether the paths `a` and `b` name one folder as git spells them: equal but for `\` against `/` and ASCII case.
fn same_path(a: &str, b: &str) -> bool {
    a.replace('\\', "/").eq_ignore_ascii_case(&b.replace('\\', "/"))
}

/// The single repository's root `call` names, opened following links without delete sharing, so it cannot be moved
/// or replaced while the handle is open; one whose id cannot be read, or is not the one the route was decided for,
/// keeps the run here naming it, as a pair's root does ([`Held::hold`]).
fn root_checked(call: &RemoteCall<'_>) -> Result<File, End> {
    let cannot = |error: io::Error| not_routed(call.leaf, format_args!("cannot be checked: {error}"));
    let folder = open_followed(Path::new(call.root), Share::NoDelete).map_err(cannot)?;
    let (volume, file) = gate_win32::file_id(&folder).map_err(cannot)?;
    if (gate_router::FolderId { volume, file }) != call.root_id {
        return Err(not_routed(call.leaf, "is not the folder the route was decided for"));
    }
    Ok(folder)
}

/// The pair's repository `repo` as its git calls ask about it, bounded at the pair's parent folder `ceiling`.
fn bounded<'b>(repo: &'b Repo, ceiling: &'b Path) -> Bounded<'b> {
    Bounded {
        root: Path::new(&repo.root),
        ceiling,
        place: None,
    }
}

/// The line of a snapshot listing that cannot be read, for `why`: the main repository's, `of` `None`, skips the
/// toolchain check; the sibling `of`'s skips its SDK check.
fn skipped_listing(of: Option<&str>, why: &str) -> String {
    match of {
        None => format!("gate: cannot list the snapshot's files: {why}; skipping the toolchain check"),
        Some(name) => format!("gate: cannot list the snapshot's files of {name}: {why}; skipping its SDK check"),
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
/// out, and whether it said the work folder's tree is new ([`new_work_tree`]); then each user tool path it was sent,
/// with the fingerprint the builder's copy records, `None` for one it said is missing or said nothing of
/// ([`user_tools_of`]).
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

/// What the snapshot's tree gives the parity check, read before the preflight: the git that listed it, the worktree it
/// was asked in, the names of its files and submodules, and its `.gate/toolchain.toml`, `None` when it has none or is
/// a sibling's, which is not read, `Err` with why when it cannot be read or is no regular file, and the Godot versions
/// its project files pin, with a line per file left unread. A sibling's tree gives no manifest and no pins: only the
/// main repository's say what the run needs.
struct Tree {
    git: Git,
    folder: PathBuf,
    names: Vec<String>,
    /// The manifest; for a main repository whose tree has none, its copy in the declarations folder this PC's routing
    /// file names, if any ([`Attempt::declared_manifest`]).
    manifest: Option<Result<Manifest, String>>,
    /// The full path of the manifest when it is that copy; `None` for the tree's own.
    manifest_file: Option<String>,
    /// The `Godot.NET.Sdk` versions its `*.csproj` files name, each version once, in the order the tree lists them.
    godot_pins: Vec<Pin>,
    /// One line per project file whose pin could not be read, in the same order.
    godot_skips: Vec<String>,
    /// The rust version the main repository's own toolchain file pins ([`Attempt::rust_pin`]); `None` for a sibling's.
    rust_pin: Option<Version>,
    /// The main repository's blobs the LFS listing reads, from the same listing; none for a sibling's.
    small: Small,
    /// The `/`-separated paths of the main repository's `.gitattributes` files, at any depth, from the same listing;
    /// none for a sibling's.
    attributes: Vec<String>,
}

/// The repo's toolchain manifest, as its path at the repo root is spelled.
const MANIFEST_PATH: &str = ".gate/toolchain.toml";
/// The manifest's name in a declarations folder.
const MANIFEST_NAME: &str = "toolchain.toml";

/// One entry of the snapshot's tree as `git ls-tree -l -z` lists one: the mode, the object type (`blob`, `tree` or
/// `commit`), the object id, the size of a blob (`None` for any other entry, which git gives `-`) and the path.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    mode: String,
    kind: String,
    oid: String,
    size: Option<u64>,
    path: String,
}

/// The entries of a `git ls-tree -l -z` listing, each `<mode> <type> <oid> <size>\t<path>` ended by a NUL, the size
/// padded with spaces and `-` for an entry that is no blob; `None` when an entry is not of that form.
fn entries_of(listing: &str) -> Option<Vec<Entry>> {
    listing
        .split('\0')
        .filter(|record| !record.is_empty())
        .map(|record| {
            let (meta, path) = record.split_once('\t')?;
            let mut parts = meta.split_ascii_whitespace();
            let (mode, kind, oid, size) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            let size = match size {
                "-" => None,
                size => Some(size.parse().ok()?),
            };
            parts.next().is_none().then(|| Entry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                oid: oid.to_owned(),
                size,
                path: path.to_owned(),
            })
        })
        .collect()
}

/// The blobs of the snapshot's tree `entries` the LFS listing reads ([`is_small_blob`]), and whether the tree
/// holds a `.gitattributes` file at any depth.
fn small_blobs_of(entries: &[Entry]) -> Small {
    let blobs = entries
        .iter()
        .filter(|entry| entry.size.is_some_and(|size| is_small_blob(&entry.mode, &entry.kind, size)))
        .map(|entry| Blob {
            path: entry.path.clone(),
            id: entry.oid.clone(),
        })
        .collect();
    let attributes = entries.iter().any(|entry| entry.kind == "blob" && is_attributes(&entry.path));
    Small { blobs, attributes }
}

/// The entry among `entries` that is the repo's manifest, its path matched ignoring ASCII case: the one spelled exactly
/// when it is a regular file, else the only match when it is one. `Err` with why for a match that is a submodule, a
/// symbolic link, a folder or another kind of entry, and for two matches that differ only in letter case. `None`
/// when nothing matches.
fn manifest_entry(entries: &[Entry]) -> Option<Result<&Entry, String>> {
    let matches: Vec<&Entry> = entries.iter().filter(|entry| entry.path.eq_ignore_ascii_case(MANIFEST_PATH)).collect();
    if let Some(exact) = matches
        .iter()
        .copied()
        .find(|entry| entry.path == MANIFEST_PATH && regular(entry).is_ok())
    {
        return Some(Ok(exact));
    }
    match matches.as_slice() {
        [] => None,
        [only] => Some(regular(only)),
        [first, second, ..] => Some(Err(format!("{} and {} differ only in letter case", first.path, second.path))),
    }
}

/// This PC's routing file, through which the declarations folder is found: `None` when there is none, and when it
/// cannot be used, the line saying why pushed onto `lines`.
fn declarations_config(lines: &mut Vec<String>) -> Option<Config> {
    match route::remote_json_path(std::env::var_os("LOCALAPPDATA").as_deref()).map(|path| route::read_remote_json(&path)) {
        None => None,
        Some(Ok(config)) => config,
        Some(Err(problem)) => {
            lines.push(format!(
                "gate: ignored {}: {}; reading no declarations folder",
                problem.path.display(),
                escaped(&problem.reason)
            ));
            None
        }
    }
}

/// Whether the snapshot's `entries` hold a `.gate` (in any letter case) that is not a folder: the repo's own answer
/// that it has no manifest, so no declarations folder is read for one.
fn gate_is_no_folder(entries: &[Entry]) -> bool {
    entries
        .iter()
        .any(|entry| entry.path.eq_ignore_ascii_case(".gate") && entry.kind != "tree")
}

/// `entry` when it is a regular file, a blob of mode 100644 or 100755; else `Err` with what it is.
fn regular(entry: &Entry) -> Result<&Entry, String> {
    let path = &entry.path;
    match (entry.mode.as_str(), entry.kind.as_str()) {
        ("100644" | "100755", "blob") => Ok(entry),
        ("160000", _) => Err(format!("{path} is a submodule, not a file")),
        ("120000", _) => Err(format!("{path} is a symbolic link, not a file")),
        (_, "tree") => Err(format!("{path} is a folder, not a file")),
        (mode, _) => Err(format!("{path} is not a regular file (mode {mode})")),
    }
}

/// The most project files a tree's Godot pins are read from: files past it are not read, and one line names how many
/// were left.
const CSPROJ_FILES: usize = 64;

/// The most bytes of one project file read for its Godot pin.
const CSPROJ_BYTES: usize = 256 * 1024;

/// The most bytes one project file's frame takes in a `git cat-file --batch` answer beside its own text: the object id,
/// the type, the size and the line ends, with room to spare.
const CSPROJ_FRAME: usize = 128;

/// The most bytes one `git cat-file --batch` read of the project files can write: [`CSPROJ_FILES`] files of at most
/// [`CSPROJ_BYTES`] each, every frame within [`CSPROJ_FRAME`].
const CSPROJ_READ: usize = CSPROJ_FILES * (CSPROJ_BYTES + CSPROJ_FRAME);

/// The most bytes one `git cat-file --batch-check` answer for the project files can write: [`CSPROJ_FILES`] lines of an
/// object size and a line end, with room to spare.
const CSPROJ_SIZES: usize = CSPROJ_FILES * 64;

/// What the name of a project file ends in.
const CSPROJ_SUFFIX: &str = ".csproj";

/// Whether `path` names a project file: its last characters [`CSPROJ_SUFFIX`], in any ASCII letter case, at whatever
/// depth of the tree it lies.
fn is_csproj(path: &str) -> bool {
    path.get(path.len().saturating_sub(CSPROJ_SUFFIX.len())..)
        .is_some_and(|tail| tail.eq_ignore_ascii_case(CSPROJ_SUFFIX))
}

/// The project files among a tree's `entries` whose Godot pins are read, with the line naming the files left past
/// [`CSPROJ_FILES`], `None` when none were left: the first [`CSPROJ_FILES`] entries whose path ends in `.csproj`, in
/// the listing's order, a folder named like a project file left out as no file at all.
fn csproj_files(entries: &[Entry]) -> (Vec<&Entry>, Option<String>) {
    let mut files: Vec<&Entry> = entries.iter().filter(|entry| entry.kind != "tree" && is_csproj(&entry.path)).collect();
    let left = files.len().saturating_sub(CSPROJ_FILES);
    files.truncate(CSPROJ_FILES);
    let line = (left > 0).then(|| format!("gate: {left} more project files not read for a Godot pin; not checking them"));
    (files, line)
}

/// Why the project file `entry` is no file the run can read, worded as [`regular`] words the same kinds without the
/// path the skip line names already; `None` when it is a regular file.
fn unreadable_csproj(entry: &Entry) -> Option<String> {
    match (entry.mode.as_str(), entry.kind.as_str()) {
        ("100644" | "100755", "blob") => None,
        ("160000", _) => Some("it is a submodule, not a file".to_owned()),
        ("120000", _) => Some("it is a symbolic link, not a file".to_owned()),
        (_, "tree") => Some("it is a folder, not a file".to_owned()),
        (mode, _) => Some(format!("it is not a regular file (mode {mode})")),
    }
}

/// The line said for a project file whose Godot pin cannot be read, the file and why both escaped as other lines escape
/// theirs.
fn godot_skip_line(file: &str, why: &str) -> String {
    format!("gate: cannot read the Godot pin of {}: {}; not checking it", escaped(file), escaped(why))
}

/// Why a project file is left unread: its text is past [`CSPROJ_BYTES`].
fn oversized_reason() -> String {
    format!("its text is more than {} KiB", CSPROJ_BYTES / 1024)
}

/// The run's failure for a git answer no project file's pin can be read from, `why` naming what it answered.
fn csproj_end(why: &str) -> End {
    End::Failed(format!("gate: cannot read the Godot pin of the project files: {}", escaped(why)))
}

/// The size of each blob of `files`, from the `git cat-file --batch-check=%(objectsize)` answer `answer`, one line for
/// each in their order; `Err` with what it answered when it names no size for one of them.
fn sizes_of(answer: &[u8], files: &[&Entry]) -> Result<Vec<u64>, String> {
    let answer = String::from_utf8_lossy(answer);
    let lines: Vec<&str> = answer.lines().collect();
    if lines.len() != files.len() {
        return Err(format!("it answered {} line(s) for {} project file(s)", lines.len(), files.len()));
    }
    lines
        .iter()
        .zip(files)
        .map(|(line, file)| {
            line.trim()
                .parse::<u64>()
                .map_err(|_| format!("it answered '{}' for {}", line.trim(), file.path))
        })
        .collect()
}

/// The text of each blob of `files`, from the `git cat-file --batch` answer `answer`, one for each in their order: each
/// object's header line, then its bytes, then the line end after them; `Err` with what it answered when the answer is
/// not shaped so.
fn texts_of(answer: &[u8], files: &[&Entry]) -> Result<Vec<Vec<u8>>, String> {
    let mut texts = Vec::with_capacity(files.len());
    let mut rest = answer;
    for file in files {
        let Some(end) = rest.iter().position(|byte| *byte == b'\n') else {
            return Err(format!("it gave no header for {}", file.path));
        };
        let header = String::from_utf8_lossy(&rest[..end]);
        let Some(size) = header.rsplit(' ').next().and_then(|size| size.trim().parse::<usize>().ok()) else {
            return Err(format!("it named no size for {}: '{}'", file.path, header));
        };
        let body = &rest[end + 1..];
        if body.len() < size + 1 {
            return Err(format!("it gave {} byte(s) for {}", body.len(), file.path));
        }
        texts.push(body[..size].to_vec());
        rest = &body[size + 1..];
    }
    Ok(texts)
}

/// The project files of `files` whose blobs are read, and the line for each file no file at all, in the order of
/// `files`.
fn readable_files<'a>(files: &[&'a Entry]) -> (Vec<&'a Entry>, Vec<String>) {
    let mut readable = Vec::new();
    let mut skips = Vec::new();
    for file in files {
        match unreadable_csproj(file) {
            Some(why) => skips.push(godot_skip_line(&file.path, &why)),
            None => readable.push(*file),
        }
    }
    (readable, skips)
}

/// The project files of `files` within [`CSPROJ_BYTES`], as the sizes `sizes` gives them one for one, and the line for
/// each file left past it; `Err` when the sizes do not answer for `files` one for one.
fn within_cap<'a>(files: &[&'a Entry], sizes: Vec<u64>) -> Result<(Vec<&'a Entry>, Vec<String>), End> {
    if sizes.len() != files.len() {
        return Err(csproj_end(&format!(
            "it named the size of {} of {} project file(s)",
            sizes.len(),
            files.len()
        )));
    }
    let mut kept = Vec::new();
    let mut skips = Vec::new();
    for (file, size) in files.iter().zip(sizes) {
        if size > CSPROJ_BYTES as u64 {
            skips.push(godot_skip_line(&file.path, &oversized_reason()));
        } else {
            kept.push(*file);
        }
    }
    Ok((kept, skips))
}

/// The pins the project file texts `texts` give, one for each of `files`, and the line for each whose bytes are not
/// UTF-8; `Err` when the texts do not answer for `files` one for one.
fn pins_of(files: &[&Entry], texts: Vec<Vec<u8>>) -> Result<(Vec<Pin>, Vec<String>), End> {
    if texts.len() != files.len() {
        return Err(csproj_end(&format!("it read {} of {} project file(s)", texts.len(), files.len())));
    }
    let mut pins: Vec<Pin> = Vec::new();
    let mut skips = Vec::new();
    for (file, bytes) in files.iter().zip(texts) {
        let Ok(text) = std::str::from_utf8(&bytes) else {
            skips.push(godot_skip_line(&file.path, "not valid UTF-8"));
            continue;
        };
        for pin in toolchain::godot_sdk_pins(text) {
            if !pins.contains(&pin) {
                pins.push(pin);
            }
        }
    }
    Ok((pins, skips))
}

/// The `Godot.NET.Sdk` versions the project files among a tree's `entries` pin ([`toolchain::godot_sdk_pins`]), and the
/// line for each file left out: the files [`csproj_files`] names, `size` asked for their sizes as one
/// `cat-file --batch-check` answers them and `read` handed the ones within [`CSPROJ_BYTES`] as one `cat-file --batch`
/// reads them, so a file past that cap is left unread. The skips come in this order: a file that is no file at all,
/// then a file past [`CSPROJ_BYTES`], then a file whose text is not UTF-8, each in the tree's order, then the count of
/// the files left past [`CSPROJ_FILES`]. The same version pinned twice is one pin.
fn csproj_pins(
    entries: &[Entry],
    size: impl FnOnce(&[&Entry]) -> Result<Vec<u64>, End>,
    read: impl FnOnce(&[&Entry]) -> Result<Vec<Vec<u8>>, End>,
) -> Result<(Vec<Pin>, Vec<String>), End> {
    let (files, capped) = csproj_files(entries);
    let (readable, mut skips) = readable_files(&files);
    let sizes = if readable.is_empty() { Vec::new() } else { size(&readable)? };
    let (kept, over) = within_cap(&readable, sizes)?;
    skips.extend(over);
    let texts = if kept.is_empty() { Vec::new() } else { read(&kept)? };
    let (pins, unread) = pins_of(&kept, texts)?;
    skips.extend(unread);
    skips.extend(capped);
    Ok((pins, skips))
}

impl Tree {
    /// The `Needs` the preflight sends for the tree ([`toolchain::routed_needs`]): the tools its manifest declares, and
    /// the exact versions its project files pin of godot when the manifest does not name godot itself; a Godot command
    /// (`godot_command`) has the builder list its installs even when the repo requires no version, and the version `named`
    /// by `--godot` is the one sent when there is one.
    fn needs(&self, named: Option<Pin>, godot_command: bool) -> Vec<(String, String)> {
        toolchain::routed_needs(self.manifest.as_ref(), &self.godot_pins, named, godot_command)
    }

    /// Whether the repo's Godot pins were read ([`toolchain::godot_pins_read`]): its manifest reads or is absent, and
    /// every project file's pin was read.
    fn godot_pins_read(&self) -> bool {
        toolchain::godot_pins_read(self.manifest.as_ref(), &self.godot_skips)
    }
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
    /// dialled the box ([`channel::Fault`]).
    channel_fault: Option<&'c str>,
    /// `--test-remote-channel-send-buffer-bytes`: the send buffer the PC's connection of a put's data channel gets in
    /// place of [`channel::SEND_BUFFER`].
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
    /// `--test-remote-tamper`: the change made to the run's own folders at one point of it ([`tamper::at`]).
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
    /// given ([`Bounded::variables`]) while the pair is held; empty for a run of one repository and once let go.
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

impl Attempt<'_, '_> {
    /// The profile of the call's builder over the transport ([`super::transport::Transport::profile`]).
    pub(super) fn profile(&self) -> Profile {
        self.transport.profile(self.call.builder)
    }

    /// The drain poll's one phase, the preflight with no needs at the run's place, which makes the same word the run's
    /// own preflight does: its end, [`End::Status`] 0 once the builder admits the run, and what the preflight found,
    /// the work tree new and the bares created, which the box makes only for a poll it admits.
    fn drain_polled(&mut self) -> (End, Option<Prepared>) {
        let mut repos = self.repos();
        let polled = self.location(&mut repos).and_then(|location| self.preflight(&location, &[], &[]));
        match polled {
            Ok(prepared) => (End::Status(0), Some(prepared)),
            Err(end) => (end, None),
        }
    }

    /// The `--env` pairs the run call sends: [`env_paths::translated`] moves each value naming a path in one of the
    /// builder's work folder trees to its place there, and the variables whose value moved are said once, naming none of
    /// their values.
    fn run_env(&mut self, location: &Location) -> Vec<(String, String)> {
        let (main, siblings) = outputs::box_trees(location, self.call);
        let mut trees: Vec<(String, &str)> = Vec::with_capacity(1 + siblings.len());
        trees.push((main, self.call.root));
        trees.extend(siblings);
        let (env, translated) = env_paths::translated_env(self.call.env, &trees, location.form);
        if !translated.is_empty() {
            self.say(format!(
                "gate: remote: --env {} named a path in the worktree and was sent as its place in the builder's work folder",
                translated.join(", ")
            ));
        }
        env
    }

    /// The phases in order; `Err` for an end before the run call.
    fn phases(&mut self) -> Result<End, End> {
        #[cfg(feature = "test-seams")]
        tamper::at(self.tamper, tamper::BEFORE_HOLD, self.call)?;
        self.hold_run()?;
        let begun = Instant::now();
        let mut repos = self.repos();
        let snapshots = self.snapshots(&repos)?;
        let location = self.location(&mut repos)?;
        let nonce = payload::run_nonce();
        let mut sent = outputs_sent(self)?;
        let mut inputs = inputs::sent(self)?;
        let Some((snapshot, siblings)) = snapshots.split_first() else {
            return Err(End::Failed("the snapshot made no commit".to_owned()));
        };
        let (sibling_snapshots, sibling_bases) = sibling_fields(&repos, siblings);
        let trees = self.trees(&repos, &snapshots)?;
        let lfs = self.lfs_sending(&repos, &snapshots, &trees)?;
        let mut needs = self.preflight_needs(&trees);
        let git_lfs = self.git_lfs_needed(!lfs.is_empty(), &repos, &trees, &mut needs)?;
        // What follows until the run call reads commits and tool folders, never a worktree's files, and may take as long
        // as the builder does to answer.
        self.let_locks_go();
        let prepared = self.preflighted(&location, &needs, begun)?;
        let chosen = self.parity(&repos, &snapshots, &trees, &prepared, git_lfs)?;
        let raised = self.cold_ceiling(self.carried.new_tree);
        let created = self.carried.created.clone();
        self.pushes(&repos, &snapshots, &created)?;
        // The pair's folders are let go before the run call, which never runs while they are held.
        self.release_run()?;
        // After the push, so a route refused before it sends no input, and before the marker, so one the inputs refuse
        // leaves none.
        let inputs_landed = self.sent_contents(&location, &nonce, &mut inputs, &lfs)?;
        let (sent_digest, withheld) = self
            .sent_build(&location, &mut sent)?
            .map_or((None, None), |landed| (Some(landed.digest), landed.withheld));
        // After the push: a run refused before it, at the preflight or by the parity check, leaves no marker.
        outputs::marked(&sent)?;
        if let Some(raised) = raised {
            self.raise_ceiling(raised);
        }
        // A commit stage sends the PC's HEAD its snapshot read, which the box soft-resets to; a stage without one cannot
        // run, before anything ran.
        let stage_head = match (self.call.commit_stage, snapshot.head.as_deref()) {
            (false, _) => None,
            (true, Some(head)) => Some(head),
            (true, None) => return Err(End::Failed("a commit stage needs the commit of the PC's HEAD".to_owned())),
        };
        let (lfs_digest, sibling_lfs_digests) = lfs_digests(&lfs);
        let env = self.run_env(&location);
        // After the preflight, whose installs the Godot and Unreal Engine versions are chosen from, and after the send,
        // whose landing keeps `--no-build`.
        let run = RunCall {
            words: run_words(self.call, sent_digest.is_some()),
            subfolder: self.call.subfolder,
            nonce: &nonce,
            snapshot: &snapshot.commit,
            outputs: sent.globs,
            failure_outputs: sent.failure_globs,
            full: sent.full,
            timeout: raised.unwrap_or(self.call.timeout),
            host: self.call.host(),
            sibling_snapshots: &sibling_snapshots,
            inputs_digest: inputs.as_ref().filter(|_| inputs_landed).map(|built| built.digest.as_str()),
            lfs_digest,
            sibling_lfs_digests: &sibling_lfs_digests,
            sent_digest: sent_digest.as_deref(),
            env: &env,
            godot_version: chosen.godot.as_deref(),
            unreal_version: chosen.unreal.as_deref(),
            blender_version: chosen.blender.as_deref(),
            engine_env: &chosen.engine_env,
            lock: self.call.lock,
            desktop: self.call.desktop,
            cross_build: self.call.cross_build,
            pre_restore: self.call.pre_restore,
            base: snapshot.base.as_ref().map(|base| base.name.as_str()),
            sibling_bases: &sibling_bases,
            commit_stage_head: stage_head,
            critical: self.call.critical,
        };
        self.run_call_started = true;
        let (called, nonce) = self.run_called(&location, &run, &mut sent, withheld)?;
        // A warm-up brings nothing back: its end is classed, and neither the sync-back nor the outputs step follows.
        if self.warm_ran(&called) {
            return Ok(self.warm_ended(called, &location, prepared.boot.as_deref()));
        }
        // The sync-back runs after a run call that ended with the command's own status; a refusal, an interrupt, a
        // kill, a lost connection or a failed call ended the attempt before it, so a box refusal's 75 never syncs back.
        // A command the box's ceiling killed, said so, has its narrowed set brought back when its run call exited 124 of
        // its own, with no sync-back, and stays killed however the call ended; one the PC's own watchdog cut has it
        // fetched by name after the stop, unless a stall's check finds the builder's work volume stuck, with no
        // sync-back, and stays killed too. A run call whose connection was lost
        // after the command's start, before the box said its own end, has it fetched by name the same way once the
        // loss is ruled a lost connection, and stays lost. The pending marker stays on every end but a passing run
        // whose box packed nothing.
        match called.end {
            End::Status(status) => {
                let back_commits = called.back_commits.as_deref().and_then(syncback::back_commits);
                let synced = match syncback::targets(self.call, snapshot, siblings) {
                    Some(targets) => syncback::sync_back(self, &targets, back_commits.as_deref(), status, called.back_commit_none),
                    None => Ok(syncback::unmatched(self, status)),
                };
                let end = synced.map(|synced| {
                    let (ran, brought) = self.outputs_ran(&location, &nonce, status, &called);
                    outputs::ended(self, &sent, &ran, synced, brought.as_ref())
                });
                self.transferred(status, end)
            }
            End::Killed if self.box_killed.is_some() => Ok(self.box_killed_end(&location, &nonce, &sent, &called)),
            End::Killed if self.pc_cut.is_some() => Ok(self.pc_cut_end(&location, &nonce, &sent, &called)),
            End::Lost(ref output) => match self.connection_lost(&location, prepared.boot.as_deref(), output.clone()) {
                End::Lost(output) => {
                    self.lost_fetched(&location, &nonce, &sent, &called);
                    Ok(End::Lost(output))
                }
                other => Ok(other),
            },
            end => Ok(self.refused_end(end, called.last_error.as_deref())),
        }
    }

    /// After a run call `called` to `location` whose connection was lost, ruled a lost connection rather than a restart
    /// or an unreachable builder ([`Attempt::connection_lost`]): the disconnected run's narrowed set the box packed for
    /// the outputs `nonce` once it found its client gone, fetched by name once the box's run ended and installed
    /// ([`outputs::cut_end`], a transfer that failed said naming the lost connection). Only for a call that heard the
    /// command's start marker and none of the box's own end, its back commit line or its outputs line: a box that said
    /// those reached its end with the client there, and packed against a back commit the PC never applied, so nothing
    /// is fetched, as for a Ctrl+C. The run's end is the loss's whatever this gives.
    fn lost_fetched(&mut self, location: &Location, nonce: &str, sent: &outputs::Sent<'_>, called: &RunEnd) {
        if !lost_fetches(called) || self.go_on().is_err() {
            return;
        }
        let (ran, _) = self.outputs_ran(location, nonce, i64::from(SSH_FAILED), called);
        outputs::cut_end(self, sent, &ran, (outputs::Cause::Disconnected, outputs::CONNECTION_LOST));
    }

    /// The end of a run call `called` to `location` whose command the box killed at its ceiling or backstop and said
    /// so: the killed run's narrowed set the box packed for the outputs `nonce`, which only a ceiling kill packs,
    /// fetched and installed ([`outputs::killed_end`], a transfer that failed every attempt said naming the
    /// kill), then [`End::Killed`] whatever that gave, through [`Attempt::refused_end`] as any other kill. Only a run
    /// call that exited 124 of its own pulls ([`Attempt::box_kill_heard`]); after any other end of it, and after a
    /// Ctrl+C, nothing is fetched and nothing said.
    fn box_killed_end(&mut self, location: &Location, nonce: &str, sent: &outputs::Sent<'_>, called: &RunEnd) -> End {
        // A call that did not exit 124 of its own, or a Ctrl+C before the pull, brings nothing back and says nothing:
        // the run still ends killed.
        if !self.box_kill_pulls || self.go_on().is_err() {
            return self.refused_end(End::Killed, called.last_error.as_deref());
        }
        let (ran, brought) = self.outputs_ran(location, nonce, i64::from(KILLED), called);
        let end = outputs::killed_end(self, sent, &ran, brought.as_ref());
        self.refused_end(end, called.last_error.as_deref())
    }

    /// The end of a run call `called` to `location` that the PC's own watchdog cut for a stall or its backstop
    /// ([`Attempt::pc_cut`]), the command stopped already: the killed run's narrowed set the box packed for the outputs
    /// `nonce` after the cut, fetched by name once the box's run ended and installed ([`outputs::cut_end`], a transfer
    /// that failed said naming the PC's stop), then [`End::Killed`] whatever that gave, through
    /// [`Attempt::refused_end`] as any other kill. After a stall, the builder's work volume is checked first
    /// ([`Attempt::builder_stuck`]): one that is stuck fetches nothing, as the fetch reads that volume. What the cut
    /// call said of the outputs is never read. A call cut before the box said the command's start marker, during its
    /// checkout or its LFS fetch, and a Ctrl+C, before the check or during it, fetch nothing and say nothing of the
    /// outputs; a stop that failed fetches all the same, as the box's outputs call waits for the run.
    fn pc_cut_end(&mut self, location: &Location, nonce: &str, sent: &outputs::Sent<'_>, called: &RunEnd) -> End {
        let checked = if self.pc_cut == Some(Kill::Stalled) {
            self.builder_stuck()
        } else {
            Ok(false)
        };
        if !matches!(checked, Ok(false)) || !called.started || self.go_on().is_err() {
            return self.refused_end(End::Killed, called.last_error.as_deref());
        }
        // The box's outputs line of a cut call is never read: the fetch goes by the archive's name alone.
        let (ran, _) = self.outputs_ran(location, nonce, i64::from(KILLED), called);
        outputs::cut_end(self, sent, &ran, (outputs::Cause::Killed, outputs::PC_STOPPED));
        self.refused_end(End::Killed, called.last_error.as_deref())
    }

    /// The run the outputs step reads of the run call `called` to `location` for the outputs `nonce`, whose command
    /// ended with `status`, and what the call's box said it packed ([`outputs::accepted`]).
    fn outputs_ran<'r>(&self, location: &'r Location, nonce: &'r str, status: i64, called: &RunEnd) -> (outputs::Ran<'r>, Option<outputs::Brought>) {
        let brought = outputs::accepted(called.outputs.as_ref(), self.call.key, nonce);
        let ran = outputs::Ran {
            location,
            nonce,
            status,
            names_skipped: called.names_skipped,
            cross_not_brought_back: called.cross_not_brought_back,
        };
        (ran, brought)
    }

    /// The end of a run whose command exited `status` once its transfers after it ended at `end`. A transfer that failed
    /// every attempt says the TRANSFER FAILED line with the command's exit and its reason, and ends the run as
    /// [`super::TRANSFER_FAILED`] after a command that exited 0, else as the command's own status; any other end stands.
    fn transferred(&mut self, status: i64, end: Result<End, End>) -> Result<End, End> {
        let why = match end {
            Ok(End::TransferFailed(why)) | Err(End::TransferFailed(why)) => why,
            end => return end,
        };
        self.say_transfer_failed(&format!("the command exited {status}"), &why);
        self.transfer_failed = status == 0;
        Ok(End::Status(if status == 0 { super::TRANSFER_FAILED } else { status }))
    }

    /// Says the TRANSFER FAILED line of a transfer after a command that ended as `ended` says (`the command exited <n>`,
    /// [`outputs::KILLED_AT_ITS_CEILING`], [`outputs::PC_STOPPED`] or [`outputs::CONNECTION_LOST`]) on the builder, which
    /// failed every attempt for `why`.
    pub(super) fn say_transfer_failed(&mut self, ended: &str, why: &str) {
        let host = self.call.host();
        self.say(format!("gate: TRANSFER FAILED: {ended} on {host}; {why}"));
    }

    /// Whether the run needs git-lfs of the builder, its need then added to `needs` ([`toolchain::with_git_lfs`]): when
    /// it sends LFS content (`sending`), or when any of `repos`, whose trees `trees` holds, uses the LFS filter
    /// ([`Attempt::lfs_filtered`]), as the box's checkout then runs git-lfs. A listing git fails refuses the route `lfs`;
    /// a Ctrl+C ends the run.
    fn git_lfs_needed(&mut self, sending: bool, repos: &[Repo], trees: &[Option<Tree>], needs: &mut Vec<(String, String)>) -> Result<bool, End> {
        let git_lfs = sending || self.lfs_filtered(repos, trees)?;
        if git_lfs {
            toolchain::with_git_lfs(needs);
        }
        Ok(git_lfs)
    }

    /// The run's inputs `inputs` and each repository's LFS content `lfs` sent to `location` for the run of `nonce`, each
    /// when the run has some ([`inputs::send`], [`lfs::send`]), the inputs first: whether the inputs landed, so the run
    /// call carries their digest, which a run with none never does; else the end a send ended the attempt on. `inputs`
    /// then holds the build that was sent, a later one than given when a file changed under the first.
    fn sent_contents(&mut self, location: &Location, nonce: &str, inputs: &mut Option<inputs::Built>, lfs: &[lfs::Sending]) -> Result<bool, End> {
        let landed = inputs::send(self, location, nonce, inputs)?;
        lfs::send(self, location, nonce, lfs)?;
        Ok(landed)
    }

    /// The send of the PC's build the route plans ([`inputs::sent_build`]), after the inputs and the LFS content. Once it
    /// landed, the builder keeps `--no-build` and builds nothing: the withheld-outputs marker is taken out of `sent`, so
    /// none is written, but a run declared to bring nothing back keeps its own ([`outputs::sent`]), and the run's outcome
    /// no longer counts `--no-build` dropped. `None` with no send planned, and for
    /// a send that did not land or was not made while the last build's outputs are not back ([`Attempt::outputs_not_back`]),
    /// or while another run held the worktree past the lock wait, the dropped line then said; else the end a Ctrl+C or an
    /// `install` refusal ended it on. The worktree's lock is held from that check until the PC's files are hashed, and again
    /// while the send packs them, never while the builder answers the diff between the two: the pack refuses a file an
    /// install replaced meanwhile.
    fn sent_build(&mut self, location: &Location, sent: &mut outputs::Sent<'_>) -> Result<Option<Landed>, End> {
        let Some(plan) = self.call.send else {
            return Ok(None);
        };
        let locks = match self.main_held(self.lock_wait) {
            Ok(locks) => locks,
            Err(End::Failed(why)) => return self.build_kept_here(plan, &why),
            Err(end) => return Err(end),
        };
        if let Some(why) = self.outputs_not_back(plan) {
            drop(locks);
            return self.build_kept_here(plan, &why);
        }
        let Some(digest) = inputs::sent_build(self, location, &plan.bin, locks)? else {
            self.takes_the_drop(plan.dropped_line())?;
            return Ok(None);
        };
        self.dropped_no_build = false;
        Ok(Some(Landed {
            digest,
            withheld: sent.take_withheld(),
        }))
    }

    /// The end of `plan`'s send that is not made for `why`: the reason kept for the log, and the drop taken and said.
    fn build_kept_here(&mut self, plan: &SendPlan, why: &str) -> Result<Option<Landed>, End> {
        self.logged_kept(inputs::build_not_sent(why));
        self.takes_the_drop(plan.dropped_line())?;
        Ok(None)
    }

    /// Leaves the worktree's nothing-back record as the run's end will ([`no_build::nothing_back_step`]), for an install
    /// that holds the worktree's lock and its records lock and knows whether its run `brought_back` everything: a send that
    /// takes the worktree's lock next then finds the record. A run whose send of the PC's build landed is judged by the
    /// words the builder ran, which keep `--no-build` ([`run_words`]). A record to clear is left to the run's end. Whether
    /// a record then stands for the run, and the lines saying what could not be done.
    pub(super) fn leave_nothing_back_held(&self, brought_back: bool) -> (bool, Vec<String>) {
        let call = self.call;
        let words = run_words(call, !self.dropped_no_build);
        let command = no_build::RoutedCommand {
            state: call.state,
            state_dir: call.state_dir,
            base: call.base_key(),
            host: &call.builder.alias,
            words,
        };
        command.leave_nothing_back_held(no_build::nothing_back_step(self.dropped_no_build, brought_back, words))
    }

    /// Whether the run's send of the PC's build landed, so the builder ran words that keep `--no-build` and built nothing.
    pub(super) fn send_landed(&self) -> bool {
        self.call.send.is_some() && !self.dropped_no_build
    }

    /// The lock of the run's main worktree, waited for up to `limit` while another run holds it, which is said once
    /// ([`worktree_lock::held`]); else the interrupt, or the failure saying why it is not held. The mutex is recursive on
    /// its thread, so it keeps out other runs alone, and it is never asked for while the records lock is held.
    pub(super) fn main_held(&mut self, limit: Duration) -> Result<Vec<Locked>, End> {
        let call = self.call;
        let main = Folder {
            name: call.leaf,
            root: call.root,
            id: call.root_id,
        };
        worktree_lock::held(call.state, &[main], limit, call.interrupt, |line| self.say(line))
    }

    /// Parks the attempt at `point` when `--test-remote-park` names it: writes the arrival file `<file>.reached`, then
    /// waits until `<file>` exists. Else why the arrival cannot be written, or that the park hung.
    #[cfg(feature = "test-seams")]
    pub(super) fn park_at(&self, point: &str) -> Result<(), String> {
        let Some((_, go)) = self.park.filter(|park| park.0 == point) else {
            return Ok(());
        };
        let mut reached = go.as_os_str().to_owned();
        reached.push(".reached");
        std::fs::write(&reached, "").map_err(|error| format!("cannot write the seam's arrival at {point}: {error}"))?;
        let parked = Instant::now();
        while !go.exists() {
            if parked.elapsed() >= PARK_HANG_GUARD {
                return Err(format!("the seam's park at {point} hung: {} was never made", go.display()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// Why `plan`'s send is not made, the PC's `bin` maybe old or half installed: an outputs install of the configuration did not finish, or the
    /// nothing-back record ([`no_build::read_record`]) names no configuration or the run's own (the last folder of [`SendPlan::bin`], in any
    /// letter case) or cannot be read. `None` with neither, and for a send planned as the run's last build ran here
    /// ([`SendPlan::built_here`]) whose entry still stands ([`Attempt::built_here_stands`]), as every routed build removes it first.
    fn outputs_not_back(&self, plan: &SendPlan) -> Option<String> {
        if plan.built_here && self.built_here_stands(plan) {
            return None;
        }
        let configuration = plan.bin.rsplit('/').next().unwrap_or_default().to_lowercase();
        if let Some(why) = from::vetoed_in(self.call.state_dir, self.call.base_key(), Some(&configuration)) {
            return Some(why);
        }
        let path = v1::nothing_back_path(self.call.state_dir, self.call.base_key());
        let standing = || format!("the last build's outputs are not back: {} stands", path.display());
        match no_build::read_record(&path) {
            Ok(None) => None,
            Ok(Some(record)) => record
                .settings
                .configuration
                .is_none_or(|named| named.to_lowercase() == configuration)
                .then(standing),
            Err(error) => Some(format!("cannot read {}: {error}", path.display())),
        }
    }

    /// Whether the built-here entry `plan` was planned from still stands, read again under the key lock the run holds:
    /// the record's entry the route matched ([`SendPlan::project_key`]) under the settings [`SendPlan::words`] set
    /// ([`no_build::entry_stands`]). A routed build removes the record under that lock between the route and here.
    fn built_here_stands(&self, plan: &SendPlan) -> bool {
        let record = no_build::read_built_here(&v1::built_here_path(self.call.state_dir, self.call.base_key()));
        no_build::entry_stands(&record, &plan.project_key, &build_settings(&plan.words))
    }

    /// Says `line`, the dropped line of a send that is not made or did not land, as the builder is about to run the
    /// words whose `--no-build` the route dropped, which build there: the worktree's nothing-back record's `built` list is
    /// emptied and its built-here record removed first, under the key lock the run holds
    /// ([`no_build::clear_for_routed_build`]).
    ///
    /// # Errors
    ///
    /// A record that cannot be emptied or removed refuses the route `inputs`, as its projects would outlast the build
    /// there: the run goes on here, the line saying why said on stderr and kept for its log.
    fn takes_the_drop(&mut self, line: &'static str) -> Result<(), End> {
        let (state, base) = (self.call.state, self.call.base_key());
        let cleared = hold_records(state, base).and_then(|_records| no_build::clear_for_routed_build(self.call.state_dir, base));
        if let Err(cannot) = cleared {
            self.say(cannot);
            return Err(End::Refused(FallbackReason::Inputs));
        }
        self.say(line.to_owned());
        Ok(())
    }

    /// The run call of `run` to `location`, fed `sent`'s manifest line, and the nonce of the call that counts. A call
    /// the box refused for the PC's build its `SentDigest` names ([`End::SentRefused`]) is made once more, under a nonce
    /// new to it, with the words whose `--no-build` the route dropped and no `SentDigest`, as for a send that did not
    /// land: the dropped line said first, and the withheld-outputs marker the landed send took, `withheld`, written.
    fn run_called(
        &mut self,
        location: &Location,
        run: &RunCall<'_>,
        sent: &mut outputs::Sent<'_>,
        withheld: Option<PathBuf>,
    ) -> Result<(RunEnd, String), End> {
        let input = payload::input(&self.run_word(location, run), sent.manifest.as_deref());
        let called = self.run_call(location, &input, run.nonce)?;
        if !matches!(called.end, End::SentRefused) {
            return Ok((called, run.nonce.to_owned()));
        }
        self.dropped_no_build = true;
        let dropped = self.call.send.map_or(DROPPED_NO_BUILD_LINE, SendPlan::dropped_line);
        self.takes_the_drop(dropped)?;
        sent.withhold(withheld);
        outputs::marked(sent)?;
        let nonce = payload::run_nonce();
        let again = RunCall {
            words: self.call.words,
            nonce: &nonce,
            sent_digest: None,
            ..*run
        };
        let input = payload::input(&self.run_word(location, &again), sent.manifest.as_deref());
        let called = self.run_call(location, &input, &nonce)?;
        Ok((called, nonce))
    }

    /// The end of a run call that ended at `end`, its last error line `last_error`: a refusal of its inputs or of its
    /// LFS content said in the log ([`inputs::run_refused`], [`lfs::run_refused`]); any other end as it is.
    fn refused_end(&mut self, end: End, last_error: Option<&str>) -> End {
        match end {
            End::Refused(FallbackReason::Inputs) => inputs::run_refused(self),
            End::Refused(FallbackReason::Lfs) => lfs::run_refused(self, last_error),
            end => end,
        }
    }

    /// The Godot version `--godot` names for the run, which it uses in place of the versions the repo pins.
    fn named_godot(&self) -> Option<Pin> {
        self.call.godot.and_then(Pin::parse)
    }

    /// The `Needs` the preflight sends for the main repository, the first of `trees` ([`Tree::needs`]); for one that
    /// could not be listed, the version `--godot` names alone.
    fn preflight_needs(&self, trees: &[Option<Tree>]) -> Vec<(String, String)> {
        let named = self.named_godot();
        match trees.first().and_then(Option::as_ref) {
            Some(tree) => tree.needs(named, self.godot_command()),
            None => toolchain::routed_needs(None, &[], named, false),
        }
    }

    /// Whether the call runs a Godot console, which the preflight's Godot need and [`Attempt::parity`]'s Godot rule
    /// both read: a run's first word, or any of a warm-up's commands' first words, since a warm-up's call carries none
    /// of its own.
    fn godot_command(&self) -> bool {
        match self.call.warmth {
            Warmth::WarmUp { commands, .. } => commands.iter().any(|command| command.first().is_some_and(|word| is_godot_console(word))),
            Warmth::Unasked | Warmth::Consented(_) => self.call.words.first().is_some_and(|word| is_godot_console(word)),
        }
    }

    /// The payload word of the run call `run` to `location`: a warm-up's for a warm-up, else a run's.
    fn run_word(&self, location: &Location, run: &RunCall<'_>) -> String {
        match self.call.warmth {
            Warmth::WarmUp { commands, hash } => payload::warm_word(location, run, &WarmCall { commands, hash }),
            Warmth::Unasked | Warmth::Consented(_) => payload::run_word(location, run),
        }
    }

    /// The ceiling the run call sends a run whose work tree the preflight found new (`new_tree`), raised from the
    /// call's ([`watchdog::cold_ceiling`]); `None` for a tree that is not new, for a warm-up, whose tree is new by
    /// design, and for a critical run, which holds the builder for no longer than it asked.
    fn cold_ceiling(&self, new_tree: bool) -> Option<u64> {
        let warm_up = matches!(self.call.warmth, Warmth::WarmUp { .. });
        (new_tree && !warm_up && !self.call.critical).then(|| watchdog::cold_ceiling(self.call.timeout))
    }

    /// Gives the run call the `raised` ceiling, and the backstop it sets unless the backstop seam gives one, and says
    /// the cold note once ([`cold_line`]): `gate warm` for a run whose repo has warm-up consent and a warm-up file
    /// that parsed.
    fn raise_ceiling(&mut self, raised: u64) {
        self.raised = Some(raised);
        self.limits.command = Duration::from_secs(raised);
        self.limits.backstop = self.backstop_seam.unwrap_or_else(|| watchdog::backstop(raised));
        let warm_up = matches!(self.call.warmth, Warmth::Consented(_));
        self.say(cold_line(self.call.timeout, raised, warm_up));
    }

    /// The hang hint a call watches for until the attempt has said it: the run call's (`run_call`), or the outputs
    /// pull's once the run call heard the box's start marker, from the call's usual p90, which a run whose ceiling was
    /// raised for a new work tree has none of ([`routed_usual`]); `None` for any other call. With
    /// `--test-remote-hint-from-pull` the run call watches for none, and the pull's counts from the pull's start.
    fn run_hang(&self, run_call: bool) -> Option<RunHang<'_>> {
        let phase = if run_call {
            if self.hint_from_pull {
                return None;
            }
            HangPhase::Running
        } else {
            let pull = self.pulling?;
            let command_started = self.command_started?;
            HangPhase::Pulling {
                counted_from: if self.hint_from_pull { pull.started } else { command_started },
                pull_started: pull.started,
                bringing: pull.bringing,
            }
        };
        routed_usual(self.call.usual, self.raised.is_some())
            .filter(|_| !self.hang_said)
            .map(|usual| RunHang {
                usual,
                log: self.call.log,
                phase,
                builder: self.call.host(),
            })
    }

    /// The pull's progress the call being made says: the outputs pull's, against the attempt's one count of the periods
    /// the pull said; `None` for every call but an outputs call.
    fn pull_watch(&self) -> Option<PullWatch<'_>> {
        self.pulling.map(|pull| PullWatch {
            total: pull.total,
            started: pull.started,
            bringing: pull.bringing,
            every: self.outputs_progress,
            log: self.call.log,
            periods_said: &self.pull_periods_said,
        })
    }

    /// Whether the call is a warm-up, whose run call ended as `called`: its end is then classed and kept for the outcome.
    fn warm_ran(&mut self, called: &RunEnd) -> bool {
        let Warmth::WarmUp { hash, .. } = self.call.warmth else {
            return false;
        };
        self.warm = Some(warm_end(hash, called.started, &called.end, called.last_error.as_deref()));
        true
    }

    /// The end of a warm-up whose run call ended as `called`, which never reaches the sync-back or the outputs step: a
    /// lost connection is handled as a run's is, and an interrupt it ends on leaves no record; a refusal of its inputs
    /// or its LFS content is handled as a run's is; any other end is the attempt's as it is.
    fn warm_ended(&mut self, called: RunEnd, location: &Location, boot: Option<&str>) -> End {
        match called.end {
            End::Lost(output) => {
                let end = self.connection_lost(location, boot, output);
                if matches!(end, End::Interrupted) {
                    self.warm = Some(WarmEnd::Deleted);
                }
                end
            }
            end => self.refused_end(end, called.last_error.as_deref()),
        }
    }

    /// Goes on unless the console interrupt is raised, which ends the attempt as an interrupt.
    pub(super) fn go_on(&self) -> Result<(), End> {
        if self.call.interrupt.is_some_and(Interrupt::is_raised) {
            return Err(End::Interrupted);
        }
        Ok(())
    }

    /// What the snapshot of the repository at `at` in the run's order sends, and the builder that receives it, named by
    /// both kinds: a commit stage's main repository its staged tree, every other its worktree; each builds the bridge
    /// this builder is given.
    fn sent(&self, at: usize) -> snapshot::Sent<'_> {
        if self.call.commit_stage && at == 0 {
            snapshot::Sent::Staged(self.call.builder.id.as_deref())
        } else {
            snapshot::Sent::Worktree(self.call.builder.id.as_deref())
        }
    }

    /// The snapshot of the call's worktree.
    fn snapshot(&self) -> Result<Snapshot, End> {
        let roots = [PathBuf::from(self.call.root)];
        snapshot::take(&roots, self.call.key, self.sent(0), self.git, self.call.interrupt)
            .map_err(git_end)?
            .pop()
            .ok_or_else(|| End::Failed("the snapshot made no commit".to_owned()))
    }

    /// For a call that carries siblings, holds the pair's folders ([`Held::hold`]) and bounds every git call about the
    /// pair at the root's parent; for a run of one repository, checks its root ([`root_checked`]). Then, for every run,
    /// takes the worktree locks of the root and of each sibling, in the order of their ids, waiting for one another
    /// routed run holds until the lock wait has passed. A folder that cannot be held or checked, and a lock still held
    /// past the wait, keep the run here naming the repository.
    pub(super) fn hold_run(&mut self) -> Result<(), End> {
        self.go_on()?;
        let call = self.call;
        // A single repository's root stays open, so it cannot be moved or replaced, until its lock holds it.
        let (held, _root) = if call.siblings.is_empty() {
            (None, Some(root_checked(call)?))
        } else {
            let held = Held::hold(call.root, call.root_id, call.leaf, &call.siblings);
            (Some(held.map_err(|refused| End::NotRouted(refused.line()))?), None)
        };
        let main = Folder {
            name: call.leaf,
            root: call.root,
            id: call.root_id,
        };
        let siblings = call.siblings.iter().map(|sibling| Folder {
            name: sibling.name(),
            root: sibling.root(),
            id: sibling.id(),
        });
        let folders: Vec<Folder<'_>> = std::iter::once(main).chain(siblings).collect();
        let leaf = call.leaf.to_owned();
        let wait = Wait::until(self.lock_wait, call.interrupt, move |name, _| busy(&leaf, name));
        let locks = worktree_lock::held_or(call.state, &folders, &wait, |line| self.say(line))?;
        if held.is_some() {
            let Some(parent) = Path::new(call.root).parent() else {
                return Err(not_routed(call.leaf, "has no parent folder"));
            };
            self.ceiling = Some(parent.to_path_buf());
        }
        self.held_run = Some(RunHold {
            held,
            locks,
            folders: Vec::new(),
        });
        Ok(())
    }

    /// Lets the run's worktree locks go, so another run of a worktree goes on; its folders stay open, and a pair's held,
    /// until [`Attempt::release_run`].
    fn let_locks_go(&mut self) {
        if let Some(run) = &mut self.held_run {
            run.folders.extend(run.locks.drain(..).map(Locked::into_folder));
        }
    }

    /// Reads every held folder of a pair again ([`Held::recheck`]): one that moved keeps the run here naming it.
    fn recheck_pair(&self) -> Result<(), End> {
        match self.held_pair() {
            Some(held) => held.recheck().map_err(|refused| End::NotRouted(refused.line())),
            None => Ok(()),
        }
    }

    /// The pair's folders while they are held; `None` for a run of one repository and once let go.
    fn held_pair(&self) -> Option<&Held> {
        self.held_run.as_ref().and_then(|run| run.held.as_ref())
    }

    /// Lets the run's folders go, and any lock it still has, once every repository is pushed and saved, after reading
    /// every held folder's path again ([`Attempt::recheck_pair`]).
    pub(super) fn release_run(&mut self) -> Result<(), End> {
        let rechecked = self.recheck_pair();
        self.places.clear();
        self.held_run = None;
        rechecked
    }

    /// Holds the git folder and the common folder git named at `place` for the repository said as `who`
    /// ([`Held::hold_git`]); the common folder's id.
    fn hold_git(&mut self, who: &str, place: &Place) -> Result<gate_router::FolderId, End> {
        let Some(held) = self.held_run.as_mut().and_then(|run| run.held.as_mut()) else {
            return Err(End::Failed(format!("the folders of {who} are not held")));
        };
        held.hold_git(who, &place.git_dir, &place.common)
            .map_err(|refused| End::NotRouted(refused.line()))
    }

    /// Where git found the pair's repository whose root is `folder` at its check; else, for a root spelled other than
    /// the one recorded then, why it has none.
    fn place_at(&self, folder: &Path) -> Result<&Place, String> {
        self.places
            .iter()
            .find(|(root, _)| Path::new(root) == folder)
            .map(|(_, place)| place)
            .ok_or_else(|| format!("the git location of {} was not recorded at its check", folder.display()))
    }

    /// The pair's repository whose root is `folder` as its git calls ask about it: while the pair is held, at the place
    /// git found it at its check ([`Attempt::place_at`]), one with none recorded failing; once let go, bounded at the
    /// pair's parent alone; `None` for a run of one repository.
    fn bound_at<'b>(&'b self, folder: &'b Path) -> Result<Option<Bounded<'b>>, String> {
        let Some(ceiling) = self.ceiling.as_deref() else {
            return Ok(None);
        };
        let place = if self.held_pair().is_some() {
            Some(self.place_at(folder)?)
        } else {
            None
        };
        Ok(Some(Bounded {
            root: folder,
            ceiling,
            place,
        }))
    }

    /// The repositories the run sends: the main one, named by its folder name, then each sibling in declared order.
    fn repos(&self) -> Vec<Repo> {
        let call = self.call;
        let main = Repo {
            name: call.leaf.to_owned(),
            root: call.root.to_owned(),
            on_builder: call.repo.to_owned(),
            bare: String::new(),
        };
        let siblings = call.siblings.iter().map(|sibling| Repo {
            name: sibling.name().to_owned(),
            root: sibling.root().to_owned(),
            on_builder: repo_name(sibling.name()),
            bare: String::new(),
        });
        std::iter::once(main).chain(siblings).collect()
    }

    /// The snapshot of each of `repos`, in order. A pair's repositories are each asked first, git bounded at the
    /// pair's parent, where git finds them: one whose top folder is not its root, one whose git folders cannot be held
    /// ([`Held::hold_git`]), and two that share a common folder, keep the run here, as a sibling's git failure does;
    /// the main one's git failure ends the run. Each is then snapshotted at the place git found it, and the pair's
    /// folders read again after each snapshot.
    fn snapshots(&mut self, repos: &[Repo]) -> Result<Vec<Snapshot>, End> {
        let now = std::time::SystemTime::now();
        // A seam's age past the clock's start takes the start, so no age can panic.
        self.snapshot_taken = Some(now.checked_sub(self.snapshot_age).unwrap_or(std::time::SystemTime::UNIX_EPOCH));
        let Some(ceiling) = self.ceiling.clone() else {
            return self.snapshot().map(|snapshot| vec![snapshot]);
        };
        let mut commons: Vec<(&str, gate_router::FolderId)> = Vec::with_capacity(repos.len());
        for (at, repo) in repos.iter().enumerate() {
            self.go_on()?;
            let place = snapshot::place_of(bounded(repo, &ceiling), self.git, self.call.interrupt)
                .map_err(|error| repo_end(at, &repo.name, git_end(error)))?;
            let who = who(at, &repo.name);
            if !same_path(&place.top, &repo.root) {
                return Err(not_routed(
                    &who,
                    format_args!("is not the top folder of its git repository: git names {}", place.top),
                ));
            }
            let common = self.hold_git(&who, &place)?;
            if let Some((other, _)) = commons.iter().find(|(_, seen)| *seen == common) {
                return Err(not_routed(&who, format_args!("shares its git repository with {other}")));
            }
            commons.push((&repo.name, common));
            self.places.push((repo.root.clone(), place));
        }
        let mut snapshots = Vec::with_capacity(repos.len());
        for (at, repo) in repos.iter().enumerate() {
            let root = Path::new(&repo.root);
            let bound = Bounded {
                place: Some(self.place_at(root).map_err(End::Failed)?),
                ..bounded(repo, &ceiling)
            };
            let taken = snapshot::take_bounded(bound, self.call.key, self.sent(at), self.git, self.call.interrupt);
            snapshots.push(taken.map_err(|error| repo_end(at, &repo.name, git_end(error)))?);
            #[cfg(feature = "test-seams")]
            if at == 0 {
                tamper::at(self.tamper, tamper::AFTER_FIRST_SNAPSHOT, self.call)?;
            }
            self.recheck_pair()?;
        }
        Ok(snapshots)
    }

    /// The run's place on the builder, with the pair of `repos` when it has siblings, read back with the box's own
    /// reader before anything is sent, which names each sibling's bare repository; each of `repos` is given its bare. A
    /// pair the box would refuse keeps the run here naming the sibling.
    fn location(&mut self, repos: &mut [Repo]) -> Result<Location, End> {
        let warm_up = matches!(self.call.warmth, Warmth::WarmUp { .. });
        let location =
            Location::under(&self.profile(), self.call.repo, self.call.key, &payload::job_nonce()).with_session(self.call.session, warm_up);
        let location = location.with_spare(self.call.spare_folders);
        let Some((main, siblings)) = repos.split_first_mut() else {
            return Ok(location);
        };
        main.bare.clone_from(&location.bare);
        if siblings.is_empty() {
            return Ok(location);
        }
        let names: Vec<String> = siblings.iter().map(|repo| repo.name.clone()).collect();
        let location = location.with_pair(self.call.leaf, &names);
        let decoded = Payload::decode(&payload::location_word(&location), location.form).map_err(PairRefused::from);
        let pair = match decoded.and_then(|payload| payload.laid_out()) {
            Ok(Some(pair)) => pair,
            Ok(None) => return Err(End::Failed("the run's payload carries no Pair".to_owned())),
            Err(refused) => {
                let why = refused.line.strip_prefix("gate: ").unwrap_or(&refused.line);
                // A refusal of no one sibling is of the pair as a whole, which the main repository's place carries.
                let who = refused.sibling.as_deref().map_or_else(|| self.call.leaf.to_owned(), sibling_who);
                return Err(not_routed(&who, format_args!("cannot be laid out on the builder: {why}")));
            }
        };
        for (repo, sibling) in siblings.iter_mut().zip(pair.siblings()) {
            sibling.bare().clone_into(&mut repo.bare);
        }
        Ok(location)
    }

    /// The tree the parity check reads of each of `repos`' `snapshots`: the main one's as [`Attempt::tree`] reads it, a
    /// sibling's names alone; a sibling's git failure keeps the run here naming it.
    fn trees(&mut self, repos: &[Repo], snapshots: &[Snapshot]) -> Result<Vec<Option<Tree>>, End> {
        let mut trees = Vec::with_capacity(snapshots.len());
        for (at, (repo, snapshot)) in repos.iter().zip(snapshots).enumerate() {
            let tree = if at == 0 {
                self.tree(snapshot)?
            } else {
                self.sibling_tree(repo, snapshot).map_err(|end| sibling_end(&repo.name, end))?
            };
            trees.push(tree);
        }
        Ok(trees)
    }

    /// The LFS content the run sends ([`lfs::sending`]): one per repository whose snapshot holds pointers, the objects
    /// they name, the main repository first, then the siblings in the pair's order; empty when none holds any. The main
    /// repository's blobs come from its tree's listing (`trees`), and a sibling's from a listing of its own
    /// ([`Attempt::lfs_listed`]). Content that cannot be listed refuses the route `lfs`, naming the repository in a
    /// pair; a Ctrl+C ends the run.
    fn lfs_sending(&mut self, repos: &[Repo], snapshots: &[Snapshot], trees: &[Option<Tree>]) -> Result<Vec<lfs::Sending>, End> {
        let mut sending = Vec::new();
        let paired = repos.len() > 1;
        let main_small = trees.first().and_then(Option::as_ref).map(|tree| &tree.small);
        for (at, (repo, snapshot)) in repos.iter().zip(snapshots).enumerate() {
            self.go_on()?;
            // A tree that could not be listed is a sibling's here (the main's has no LFS phase): its check runs.
            let attributes = match trees.get(at).and_then(Option::as_ref) {
                Some(tree) if at == 0 => tree.small.attributes,
                Some(tree) => tree.names.iter().any(|name| is_attributes(name)),
                None => true,
            };
            let named = paired.then_some(repo.name.as_str());
            let Some(listed) = self.lfs_listed(repo, snapshot, (at == 0).then_some(main_small), (attributes, named))? else {
                continue;
            };
            if listed.pointers.is_empty() {
                continue;
            }
            let repo_sending = lfs::sending(listed, &repo.name, Path::new(&repo.root), at, paired);
            sending.push(repo_sending.map_err(|why| lfs::refused(self, &why))?);
        }
        Ok(sending)
    }

    /// The pointers of `repo`'s `snapshot`: for the main repository (`main` given), those among the blobs of its tree's
    /// listing ([`lfs::listed_among`]), `None` when its tree could not be listed (past the git output cap, not UTF-8,
    /// not of `ls-tree`'s form), which has no LFS phase, as before LFS content was sent; for a sibling (`main` not
    /// given), those of a listing of its own ([`lfs::listed`]). A repository whose tree holds a `.gitattributes`
    /// (`attributes`) and whose `info/attributes` is not empty is refused `lfs` first ([`lfs::unseen_attributes`]) when
    /// it uses LFS at all ([`lfs::tracks_lfs_filter`]), the line naming it as `named` in a pair, and so is a listing git
    /// fails; a Ctrl+C ends the run.
    #[expect(clippy::option_option, reason = "the main repository's listing, given, may be one that could not be made")]
    fn lfs_listed(
        &mut self,
        repo: &Repo,
        snapshot: &Snapshot,
        main: Option<Option<&Small>>,
        (attributes, named): (bool, Option<&str>),
    ) -> Result<Option<Listed>, End> {
        let root = Path::new(&repo.root);
        let (bounds, interrupt) = (self.git, self.call.interrupt);
        let small = match main {
            Some(None) => return Ok(None),
            Some(Some(small)) => Some(small),
            None => None,
        };
        if attributes {
            let unseen = self.lfs_bound(root).map_err(Unbuilt::Failed);
            let unseen = unseen.and_then(|bound| lfs::unseen_attributes(bound, bounds, interrupt));
            if let Some(why) = self.lfs_unbuilt(repo, unseen)? {
                let uses = lfs::tracks_lfs_filter(root, bounds, interrupt).map_err(lfs::unbuilt);
                if self.lfs_unbuilt(repo, uses)? {
                    let why = match named {
                        Some(name) => lfs::of_repo(name, true, &why),
                        None => why,
                    };
                    return Err(lfs::refused(self, &why));
                }
            }
        }
        let listed = match (self.lfs_bound(root), small) {
            (Ok(bound), Some(small)) => lfs::listed_among(bound, &snapshot.commit, small, bounds, interrupt),
            (Ok(bound), None) => lfs::listed(bound, &snapshot.commit, bounds, interrupt),
            (Err(why), _) => Err(Unbuilt::Failed(why)),
        };
        self.lfs_unbuilt(repo, listed).map(Some)
    }

    /// Whether any of `repos` uses LFS at all, so the builder's checkout runs git-lfs for its files whether or not its
    /// snapshot holds a pointer: for the main repository whose tree `trees` holds, a `.gitattributes` file of that
    /// listing names the LFS filter as it is on disk, which is what the snapshot sent ([`lfs::names_lfs_filter_among`]);
    /// for a sibling, or a main tree that could not be listed, as [`lfs::tracks_lfs_filter`] reads it. A listing git
    /// fails refuses the route `lfs`, naming the repository; a Ctrl+C ends the run.
    fn lfs_filtered(&mut self, repos: &[Repo], trees: &[Option<Tree>]) -> Result<bool, End> {
        let (bounds, interrupt) = (self.git, self.call.interrupt);
        for (at, repo) in repos.iter().enumerate() {
            let root = Path::new(&repo.root);
            let uses = match trees.first().and_then(Option::as_ref) {
                Some(tree) if at == 0 => Ok(lfs::names_lfs_filter_among(root, &tree.attributes)),
                _ => lfs::tracks_lfs_filter(root, bounds, interrupt).map_err(lfs::unbuilt),
            };
            if self.lfs_unbuilt(repo, uses)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// What an LFS listing step of `repo` gave: the interrupt ends the run, and a failure refuses the route `lfs`,
    /// naming the repository ([`lfs::unlisted`]).
    fn lfs_unbuilt<T>(&mut self, repo: &Repo, result: Result<T, Unbuilt>) -> Result<T, End> {
        match result {
            Ok(value) => Ok(value),
            Err(Unbuilt::Interrupted) => Err(End::Interrupted),
            Err(Unbuilt::Failed(why)) => Err(lfs::refused(self, &lfs::unlisted(&repo.name, &why))),
        }
    }

    /// The repository whose root is `root` as the LFS listing asks git about it: a pair's as [`Attempt::bound_at`]
    /// gives it; the run's one repository bounded at its root's parent folder.
    pub(super) fn lfs_bound<'b>(&'b self, root: &'b Path) -> Result<Bounded<'b>, String> {
        let alone = Bounded {
            root,
            ceiling: root.parent().unwrap_or(root),
            place: None,
        };
        Ok(self.bound_at(root)?.unwrap_or(alone))
    }

    /// The names of the files of the sibling `repo`'s `snapshot`, which its SDK check reads; its toolchain manifest is
    /// not read, as only the main repository's says what the run needs.
    fn sibling_tree(&mut self, repo: &Repo, snapshot: &Snapshot) -> Result<Option<Tree>, End> {
        self.go_on()?;
        let folder = PathBuf::from(&repo.root);
        let git = Git::find(&folder).map_err(End::Failed)?;
        let names = self.file_names(&folder, &git, &snapshot.commit, &repo.name)?;
        Ok(names.map(|names| Tree {
            git,
            folder,
            names,
            manifest: None,
            manifest_file: None,
            godot_pins: Vec::new(),
            godot_skips: Vec::new(),
            rust_pin: None,
            small: Small::default(),
            attributes: Vec::new(),
        }))
    }

    /// The preflight: readies the work folder, asks the builder to probe the tools of `needs`, and checks the builder
    /// runs this gate's version. Whether it created the bare repository just now, the builder's boot time, its SDKs and
    /// what it said of each tool sent. A builder with no `gate box` that takes the run is not routed, as one of another
    /// version is not. Says its start, and once it passed how long it took across every attempt; a refused one says its
    /// refusal alone, and no end line. A log-only call, the drain's and the slot wait's poll, says neither line.
    fn preflight(&mut self, location: &Location, needs: &[(String, String)], user_tools: &[String]) -> Result<Prepared, End> {
        self.go_on()?;
        let said = self.polled.is_none();
        if said {
            self.say(format!("gate: preflighting {}", self.call.host()));
        }
        let started = Instant::now();
        let nonce: Arc<str> = Arc::from(payload::run_nonce());
        let input = payload::input(&payload::preflight_word(location, needs, user_tools, &nonce, self.call.critical), None);
        let sent: Vec<String> = needs.iter().map(|(name, _)| name.clone()).collect();
        let watch = Watch::Setup(self.limits_for("preflight"));
        let raise = self.raises_at("preflight");
        let (mut called, _) = self.with_retry(SSH_FAILED, |attempt| {
            let only = CallOnly {
                tag_nonce: Some(Arc::clone(&nonce)),
                ..CallOnly::plain(Arc::clone(&input))
            };
            attempt.ssh(BoxVerb::Preflight, Echo::LogOnly, watch, raise, only)
        })?;
        let at = Timestamp::now();
        let new_tree = new_work_tree(&called.lines);
        let created = created_of(&called.lines).map(str::to_owned).collect();
        let boot = boot_time(&called.lines).map(str::to_owned);
        let sdks = sdks_of(&called.lines);
        let tools = toolchain::reported(&called.lines, &sent);
        let user_tools = user_tools_of(&called.lines, user_tools);
        let low_disk = low_disk_of(&called.lines);
        let ended = preflight_ended(self.call.host(), self.profile().root(), &called);
        let cache = v1::box_slots_path(self.call.state_dir, self.call.builder.id.as_deref());
        let unkept = box_slots_kept(&called.lines, &ended, &cache, at);
        self.lines.append(&mut called.lines);
        // The cache is ops-tower's, not the run's: its problems go to the log alone.
        for problem in unkept {
            self.logged_kept(format!("gate: {problem}"));
        }
        self.not_started_if_killed("the preflight", &called)?;
        if let Err((line, end)) = ended {
            if let Some(line) = line {
                self.say(line);
            }
            return Err(end);
        }
        if said {
            self.say(format!(
                "gate: preflighted {} in {:.1} s",
                self.call.host(),
                started.elapsed().as_secs_f64()
            ));
        }
        self.low_disk_said(low_disk, said);
        Ok(Prepared {
            created,
            new_tree,
            boot,
            sdks,
            sent,
            tools,
            user_tools,
        })
    }

    /// Says, unless `said` is false, that the builder is low on disk and what its preflight did about its age prune,
    /// as `low_disk` has it ([`low_disk_of`]), and keeps it for the release's `lowDisk` fact; nothing for `None`, as for
    /// an older box, which says neither line.
    fn low_disk_said(&mut self, low_disk: Option<(u64, u64, PruneStart)>, said: bool) {
        let Some((free, total, prune)) = low_disk else {
            return;
        };
        let host = self.call.host().to_owned();
        let (free_gib, total_gib) = (free / GIB, total / GIB);
        let (doing, kept) = match prune {
            PruneStart::Started => ("the builder is pruning".to_owned(), LowDiskPrune::Started),
            PruneStart::Recent(_) => ("the builder is pruning".to_owned(), LowDiskPrune::Recent),
            PruneStart::Failed(why) => (format!("its prune did not start: {why}"), LowDiskPrune::Failed),
        };
        if said {
            self.say(format!(
                "gate: remote {host} is low on disk: {free_gib} GiB free of {total_gib} GiB; {doing}"
            ));
        }
        self.low_disk = Some(LowDiskFacts {
            builder: host,
            free_gib,
            prune: kept,
        });
    }

    /// The run's preflight ([`Attempt::preflight`]), sent the user tools the route matched, the bare repositories it
    /// created kept; before it, this PC's fingerprint of each of those tools ([`Attempt::user_tool_prints`]), and after
    /// it the check that the builder's copy of each is this PC's ([`Attempt::user_tools_current`]). The time from
    /// `begun` is the run's snapshot, and the preflight's own time is timed however it ends.
    fn preflighted(&mut self, location: &Location, needs: &[(String, String)], begun: Instant) -> Result<Prepared, End> {
        self.split.snapshot = Some(begun.elapsed());
        let started = Instant::now();
        let ended = self.preflight_step(location, needs);
        self.split.preflight = Some(started.elapsed());
        ended
    }

    /// The preflight [`Attempt::preflighted`] times, however it ends.
    fn preflight_step(&mut self, location: &Location, needs: &[(String, String)]) -> Result<Prepared, End> {
        let prints = self.user_tool_prints()?;
        let paths: Vec<String> = prints.iter().map(|(path, _)| path.clone()).collect();
        let prepared = self.preflight(location, needs, &paths)?;
        self.carried.add(self.call.host(), prepared.new_tree, &prepared.created);
        self.user_tools_current(&prints, &prepared)?;
        Ok(prepared)
    }

    /// This PC's fingerprint of each user tool the route matched for the command, with its path, in the route's order
    /// ([`user_tool::fingerprint`]); none when it matched none. A copy that cannot be read keeps the run here, saying why.
    fn user_tool_prints(&mut self) -> Result<Vec<(String, String)>, End> {
        let tools: &[UsedTool] = self.call.user_tools;
        let mut prints = Vec::with_capacity(tools.len());
        for tool in tools {
            match self.user_tool_print(tool) {
                Ok(fingerprint) => prints.push((tool.path.clone(), fingerprint)),
                Err(why) => {
                    // A copy this PC cannot read is the PC's own failure, which no other builder helps with.
                    self.say(format!("gate: not routed: cannot read this PC's {}: {why}", escaped(&tool.path)));
                    return Err(End::Refused(FallbackReason::Client));
                }
            }
        }
        Ok(prints)
    }

    /// The fingerprint of this PC's copy of the user tool `tool` by its kind ([`user_tool::fingerprint`]): a git
    /// folder's tracked files, as `git ls-files -z` run in its folder lists them, asked with no worktree's variables,
    /// or an installed folder's `VERSION` and `current`; else why it cannot be read.
    fn user_tool_print(&self, tool: &UsedTool) -> Result<String, String> {
        user_tool::fingerprint(tool, |folder| {
            Git::find(folder)?
                .output_bytes_within(&self.git_call(folder, &["ls-files", "-z"], &[], None), git::OUTPUT_CAP)
                .map_err(String::from)
        })
    }

    /// Keeps the run here when the builder's copy of a user tool of `prints`, this PC's fingerprints, is not this
    /// PC's: the first one it has no copy of, or whose copy records another fingerprint, says so. Nothing for copies
    /// that match.
    fn user_tools_current(&mut self, prints: &[(String, String)], prepared: &Prepared) -> Result<(), End> {
        let host = self.call.host();
        for (path, ours) in prints {
            let theirs = prepared
                .user_tools
                .iter()
                .find(|(sent, _)| sent == path)
                .and_then(|(_, recorded)| recorded.as_deref());
            let line = match theirs {
                None => missing_copy_line(host, path, self.call.builder.os),
                Some(theirs) if theirs != ours => {
                    format!(
                        "gate: not routed: {host}'s copy of {} differs from this PC's; run gate push",
                        escaped(path)
                    )
                }
                Some(_) => continue,
            };
            self.say(line);
            return Err(End::Refused(FallbackReason::Tools));
        }
        Ok(())
    }

    /// The snapshot's tree as the parity check reads it, listed before the preflight by one recursive listing that
    /// names its folders too ([`Attempt::tree_entries`]): the names of its files and submodules, and its
    /// `.gate/toolchain.toml` ([`Attempt::manifest`]), found among all its entries ([`manifest_entry`]), which name a
    /// folder at that path too. A listing past the git output cap, or one that is not UTF-8 or not of `ls-tree`'s form,
    /// is said and gives `None`, which skips the whole check.
    fn tree(&mut self, snapshot: &Snapshot) -> Result<Option<Tree>, End> {
        self.go_on()?;
        let folder = PathBuf::from(self.call.root);
        let git = Git::find(&folder).map_err(End::Failed)?;
        let Some(entries) = self.tree_entries(&git, &snapshot.commit)? else {
            return Ok(None);
        };
        let names = entries
            .iter()
            .filter(|entry| entry.kind != "tree")
            .map(|entry| entry.path.clone())
            .collect();
        let (manifest, manifest_file) = match self.manifest(&git, &entries)? {
            Some(read) => {
                self.note_shadowed_manifest();
                (Some(read), None)
            }
            None if gate_is_no_folder(&entries) => (None, None),
            None => self.declared_manifest(),
        };
        let rust_pin = self.rust_pin(&git, &entries, manifest.as_ref())?;
        // A version `--godot` names replaces the project files' pins, so none is read and no file is said left unread.
        let (godot_pins, godot_skips) = if self.call.godot.is_some() {
            (Vec::new(), Vec::new())
        } else {
            self.godot_pins(&git, &entries)?
        };
        Ok(Some(Tree {
            git,
            folder,
            names,
            manifest,
            manifest_file,
            godot_pins,
            godot_skips,
            rust_pin,
            small: small_blobs_of(&entries),
            attributes: entries
                .iter()
                .filter(|entry| entry.kind == "blob" && is_attributes(&entry.path))
                .map(|entry| entry.path.clone())
                .collect(),
        }))
    }

    /// The names of the files and submodules of the snapshot's tree `treeish`, asked in the worktree `folder`, as its
    /// listing spells them, one per NUL; `None`, with a line naming the sibling `of`, when that listing is past the git
    /// output cap or is not UTF-8.
    fn file_names(&mut self, folder: &Path, git: &Git, treeish: &str, of: &str) -> Result<Option<Vec<String>>, End> {
        let Some(listing) = self.listed(folder, git, &["ls-tree", "-r", "-z", "--name-only", treeish], Some(of))? else {
            return Ok(None);
        };
        Ok(Some(listing.split('\0').filter(|name| !name.is_empty()).map(str::to_owned).collect()))
    }

    /// The entries of `git ls-tree -r -t -l -z` over the tree `treeish` ([`entries_of`]), every file, submodule and
    /// folder at any depth, each with its mode, type, object id, blob size and path from the root; `None`, with a line,
    /// when that listing is past the git output cap, is not UTF-8 or is not of that form.
    fn tree_entries(&mut self, git: &Git, treeish: &str) -> Result<Option<Vec<Entry>>, End> {
        let Some(listing) = self.listed(Path::new(self.call.root), git, &["ls-tree", "-r", "-t", "-l", "-z", treeish], None)? else {
            return Ok(None);
        };
        let Some(entries) = entries_of(&listing) else {
            self.say("gate: cannot list the snapshot's files: an entry is not of git ls-tree's form; skipping the toolchain check".to_owned());
            return Ok(None);
        };
        Ok(Some(entries))
    }

    /// What one listing of `args` in the worktree `folder` answered as text; `None`, with a line, when it is past the
    /// git output cap or is not UTF-8, either of which skips the whole toolchain check, or for the sibling `of` its SDK
    /// check alone. Any other git failure ends the run.
    fn listed(&mut self, folder: &Path, git: &Git, args: &[&str], of: Option<&str>) -> Result<Option<String>, End> {
        self.go_on()?;
        let listing = match self.git_bytes_in(folder, git, args) {
            Ok(listing) => listing,
            Err(GitError::OverCap(why)) => {
                self.say(skipped_listing(of, &why));
                return Ok(None);
            }
            Err(error) => return Err(git_end(error)),
        };
        let Ok(listing) = String::from_utf8(listing) else {
            self.say(skipped_listing(of, "a path is not valid UTF-8"));
            return Ok(None);
        };
        Ok(Some(listing))
    }

    /// The snapshot's `.gate/toolchain.toml` among the candidate `entries` ([`manifest_entry`]), read by its object id;
    /// `None` when it has none, `Err` with why when it is no regular file, is past the git output cap or does not read.
    /// Any other git failure ends the run. `--test-remote-interrupt-at manifest` raises the console interrupt just
    /// before the read.
    fn manifest(&mut self, git: &Git, entries: &[Entry]) -> Result<Option<Result<Manifest, String>>, End> {
        let entry = match manifest_entry(entries) {
            None => return Ok(None),
            Some(Err(why)) => return Ok(Some(Err(why))),
            Some(Ok(entry)) => entry,
        };
        if let Some(interrupt) = self.call.interrupt.filter(|_| self.raises_at("manifest")) {
            interrupt.raise();
        }
        self.go_on()?;
        let read = match self.git_bytes(git, &["cat-file", "blob", &entry.oid]) {
            Ok(bytes) => toolchain::read_bytes(&bytes),
            Err(GitError::OverCap(why)) => Err(why),
            Err(error) => return Err(git_end(error)),
        };
        self.go_on()?;
        Ok(Some(read))
    }

    /// The rust version the snapshot's own toolchain file among `entries` pins ([`toolchain::rust_channel`]), read by its
    /// object id: the root's `rust-toolchain`, else its `rust-toolchain.toml`, as rustup prefers them. `None` when
    /// `manifest` names no rust with a minimum, and for a file that is not there, is no regular file, is past the git
    /// output cap or pins no plain version. Any other git failure ends the run.
    fn rust_pin(&mut self, git: &Git, entries: &[Entry], manifest: Option<&Result<Manifest, String>>) -> Result<Option<Version>, End> {
        if !manifest.is_some_and(|read| read.as_ref().is_ok_and(toolchain::wants_rust_pin)) {
            return Ok(None);
        }
        let named = |name: &str| entries.iter().find(|entry| entry.path == name);
        let (entry, legacy) = match named(toolchain::RUST_TOOLCHAIN) {
            Some(entry) => (Some(entry), true),
            None => (named(toolchain::RUST_TOOLCHAIN_TOML), false),
        };
        let Some(entry) = entry.filter(|entry| regular(entry).is_ok()) else {
            return Ok(None);
        };
        self.go_on()?;
        let pin = match self.git_bytes(git, &["cat-file", "blob", &entry.oid]) {
            Ok(bytes) => toolchain::rust_channel(&bytes, legacy),
            Err(GitError::OverCap(_)) => None,
            Err(error) => return Err(git_end(error)),
        };
        self.go_on()?;
        Ok(pin)
    }

    /// The repo's copy of its manifest in the declarations folder this PC's routing file names, read for a snapshot
    /// whose tree has none ([`route::read_declarations_copy`]): as it reads, `Err` with why when it cannot be read, with
    /// its full path; `None` when there is none. Why the folder cannot be used, and where a copy was read from, go to
    /// the log alone.
    fn declared_manifest(&mut self) -> (Option<Result<Manifest, String>>, Option<String>) {
        let mut lines = Vec::new();
        let config = declarations_config(&mut lines);
        let (read, source) = route::read_declarations_copy(self.call.repo, config.as_ref(), MANIFEST_NAME);
        lines.extend(source.log_lines(self.call.repo, MANIFEST_NAME));
        for line in route::unsaid(lines) {
            self.logged_kept(line);
        }
        let read = match read {
            Ok(None) => return (None, None),
            Ok(Some(bytes)) => toolchain::read_bytes(&bytes),
            Err(why) => Err(why),
        };
        (Some(read), Some(source.said(MANIFEST_NAME)))
    }

    /// Logs that the snapshot's own manifest shadows its copy in the declarations folder this PC's routing file names,
    /// when anything is there by that name ([`route::declared_copy`]): the log alone, once a run, as routing notes the
    /// files it reads.
    fn note_shadowed_manifest(&mut self) {
        let mut lines = Vec::new();
        let config = declarations_config(&mut lines);
        if let Some(path) = route::declared_copy(self.call.repo, config.as_ref(), MANIFEST_NAME) {
            lines.push(route::shadows_line(MANIFEST_NAME, &path));
        }
        for line in route::unsaid(lines) {
            self.logged_kept(line);
        }
    }

    /// The `Godot.NET.Sdk` versions the snapshot's project files pin ([`csproj_pins`]), read in two git calls whatever
    /// their count — one `cat-file --batch-check` for their sizes, so a file past [`CSPROJ_BYTES`] is left unread, then
    /// one `cat-file --batch`, bounded by [`CSPROJ_READ`], for the rest — and the line for each file left out. A tree
    /// holding no project file asks git nothing. Any git failure ends the run.
    fn godot_pins(&mut self, git: &Git, entries: &[Entry]) -> Result<(Vec<Pin>, Vec<String>), End> {
        self.go_on()?;
        let attempt = &*self;
        let pins = csproj_pins(
            entries,
            |files| {
                let answer = attempt.blobs(git, &["cat-file", "--batch-check=%(objectsize)"], files, CSPROJ_SIZES)?;
                sizes_of(&answer, files).map_err(|why| csproj_end(&why))
            },
            |files| {
                let answer = attempt.blobs(git, &["cat-file", "--batch"], files, CSPROJ_READ)?;
                texts_of(&answer, files).map_err(|why| csproj_end(&why))
            },
        )?;
        self.go_on()?;
        Ok(pins)
    }

    /// What git writes for `args` in the worktree, its standard input fed the object ids of `files`, one to a line, and
    /// its standard output read up to `cap` bytes, as one `cat-file` call; a Ctrl+C, a failure and an answer past the
    /// cap each end the run.
    fn blobs(&self, git: &Git, args: &[&str], files: &[&Entry], cap: usize) -> Result<Vec<u8>, End> {
        let ids: String = files.iter().flat_map(|file| [file.oid.as_str(), "\n"]).collect();
        self.git_bytes_within(Path::new(self.call.root), git, args, Some(ids.as_bytes()), cap)
            .map_err(git_end)
    }

    /// The toolchain parity check, made after the preflight and before the push, so a refusal costs no transfer, over
    /// the snapshot's `tree`, which `None` skips: the builder must have the SDK [`Attempt::sdk_needs`] reads and the
    /// tools the manifest declares, as [`toolchain::judge`] weighs what the `prepared` preflight said of them. The SDK
    /// step's own lines come first, its "cannot read this PC's SDK list" among them; then each manifest problem and
    /// tool not checked, in order; then a builder that lacks any of it says one mismatch line per need, the SDK's
    /// before the tools', and is refused `parity` once. A pair's repositories are each checked so, in order, a sibling
    /// for its own SDK alone, as its own `global.json` pins it, its lines naming it; the tools are the main one's, and
    /// git-lfs when the run sends LFS content (`lfs`).
    ///
    /// `Ok` with the version of the builder's Godot install the run uses ([`toolchain::godot_choice`]), `None` when none
    /// is chosen; a main repo pinning several Godot versions chooses none, and a call that runs a Godot console
    /// ([`Attempt::godot_command`]) then says why after the mismatch lines and is refused `parity`. A repo pinning no Godot
    /// version, or taking any, chooses none too, and such a run uses the newest install the builder listed
    /// ([`toolchain::no_chosen_godot`]), warning when the repo pins none, said before the run starts and only when the
    /// run is not refused; it stays here, refused `parity`, when the builder lists no install, did not list its
    /// installs, or the repo's pins could not be read. A pin no listed install meets is refused as the parity mismatch it
    /// is.
    ///
    /// The version `--godot` names is the one version the run requires, in place of all the repo's pins, judged even for
    /// a `tree` that is `None`, and the run says it uses it where the warning would be said
    /// ([`toolchain::named_godot_line`]).
    ///
    /// The Unreal Engine version is chosen beside it ([`toolchain::unreal_choice`]): the highest the builder listed that
    /// meets the main repo's manifest `unreal` pin, none for no pin or any version, and the Blender version the same way
    /// from its `blender` pin ([`toolchain::blender_choice`]); the manifest's `[env]` names are carried beside them
    /// ([`toolchain::engine_env`]).
    fn parity(&mut self, repos: &[Repo], snapshots: &[Snapshot], trees: &[Option<Tree>], prepared: &Prepared, lfs: bool) -> Result<Chosen, End> {
        let main = trees.first().and_then(Option::as_ref);
        let manifest = main.and_then(|tree| tree.manifest.as_ref());
        let pins = main.map_or(&[][..], |tree| tree.godot_pins.as_slice());
        let required = toolchain::named_or_required(self.named_godot(), manifest, pins);
        let mut missing = self.any_lacking(repos, snapshots, trees, prepared, (required.as_deref(), lfs))?;
        let pins_read = main.is_some_and(Tree::godot_pins_read);
        let (godot, said) = match self.godot_used(required.as_deref(), pins_read, prepared) {
            Ok(used) => used,
            Err(refusal) => {
                self.say(refusal.line);
                parity::record(&mut missing, refusal.lacked);
                (None, None)
            }
        };
        if !missing.is_empty() {
            self.missing = missing;
            return Err(End::Refused(FallbackReason::Parity));
        }
        // Said here, on the run's `Ok` path alone, so a refused run is not told which version it would have used; still
        // before the push and the run start.
        if let Some(line) = said {
            self.say(line);
        }
        let unreal = toolchain::unreal_required(manifest);
        let blender = toolchain::blender_required(manifest);
        Ok(Chosen {
            godot,
            unreal: toolchain::unreal_choice(unreal.as_deref(), &prepared.tools),
            blender: toolchain::blender_choice(blender.as_deref(), &prepared.tools),
            engine_env: toolchain::engine_env(manifest),
        })
    }

    /// What the builder lacks of what the repositories of `repos` need, empty when it lacks nothing, as the journal records
    /// it ([`parity::record_needs`]), a sibling's entries naming it: each repository is checked in order against its snapshot
    /// and tree, one mismatch line said per need: its SDK ([`Attempt::repo_needs`]) and, for the main one, the tools and the
    /// `godot` versions the run requires, with git-lfs when `lfs` ([`Attempt::tool_needs`]).
    fn any_lacking(
        &mut self,
        repos: &[Repo],
        snapshots: &[Snapshot],
        trees: &[Option<Tree>],
        prepared: &Prepared,
        (godot, lfs): (Option<&[Pin]>, bool),
    ) -> Result<Vec<MissingNeed>, End> {
        let mut missing = Vec::new();
        for (at, ((repo, snapshot), tree)) in repos.iter().zip(snapshots).zip(trees).enumerate() {
            let mut needs = match tree {
                Some(tree) => self.repo_needs(at, repo, snapshot, tree, prepared)?,
                None => Vec::new(),
            };
            if at == 0 {
                needs.extend(self.tool_needs(tree.as_ref(), prepared, godot, lfs));
            }
            if needs.is_empty() {
                continue;
            }
            let sdks = prepared.sdks.as_deref().unwrap_or_default();
            for line in parity::lines(&repo.on_builder, &needs, self.call.host(), sdks) {
                self.say(line);
            }
            parity::record_needs(&mut missing, (at > 0).then_some(repo.on_builder.as_str()), &needs, sdks);
        }
        Ok(missing)
    }

    /// The builder's Godot install the run uses, `None` when none is chosen, and the line to say of it, if any, given
    /// the versions `required` ([`toolchain::named_or_required`]), whether the repo's pins were `pins_read` and what the
    /// `prepared` preflight listed; `Err` with why a Godot console run no version can be chosen for is refused.
    fn godot_used(&self, required: Option<&[Pin]>, pins_read: bool, prepared: &Prepared) -> Result<(Option<String>, Option<String>), GodotRefusal> {
        let host = self.call.host();
        let godot_command = self.godot_command();
        match toolchain::godot_choice(required, &prepared.tools) {
            GodotChoice::Version(version) => {
                let said = self.call.godot.map(|_| toolchain::named_godot_line(&version, host));
                Ok((Some(version), said))
            }
            GodotChoice::Several(list) if godot_command => Err(GodotRefusal::several(&list)),
            GodotChoice::Several(_) => Ok((None, None)),
            GodotChoice::None => match toolchain::no_chosen_godot(required, pins_read, godot_command, &prepared.tools, host) {
                NoChosenGodot::None => Ok((None, None)),
                NoChosenGodot::Newest { version, warning } => Ok((Some(version), warning)),
                NoChosenGodot::Refuse(refusal) => Err(refusal),
            },
        }
    }

    /// What the builder lacks for the repository `repo`, at `at` in the run's order, whose `snapshot` has the tree
    /// `tree`: its SDK, the SDK step's own lines said; the main one's tools are [`Attempt::tool_needs`]'. A sibling's git
    /// failure keeps the run here naming it.
    fn repo_needs(&mut self, at: usize, repo: &Repo, snapshot: &Snapshot, tree: &Tree, prepared: &Prepared) -> Result<Vec<parity::Need>, End> {
        self.go_on()?;
        let needs = self.sdk_needs(snapshot, tree, prepared.sdks.as_deref());
        needs.map_err(|end| repo_end(at, &repo.name, end))
    }

    /// What the builder lacks of the tools the main repository's tree `tree` declares and of the Godot versions `godot`
    /// the run requires ([`toolchain::named_or_required`]), those versions alone for a tree that could not be listed, as
    /// the `prepared` preflight said of them, each manifest problem, tool
    /// not checked and project file left unread said; with `lfs`, a snapshot holding LFS pointers or a repository whose
    /// tracked attributes name the LFS filter ([`Attempt::lfs_filtered`]), git-lfs at 3.1.3 or later, or the manifest's
    /// own minimum when higher, too ([`toolchain::judge_with_git_lfs`]). A rust the repo's own toolchain file pins above
    /// the builder's is weighed at that pin ([`toolchain::with_rust_pin`]).
    fn tool_needs(&mut self, tree: Option<&Tree>, prepared: &Prepared, godot: Option<&[Pin]>, lfs: bool) -> Vec<parity::Need> {
        let host = self.call.host();
        let Some(tree) = tree else {
            return toolchain::judge(None, godot, &prepared.sent, &prepared.tools, host).needs;
        };
        let file = tree.manifest_file.as_deref().unwrap_or(toolchain::MANIFEST_SAID);
        let manifest = tree.manifest.as_ref().map(|read| (read, file));
        let judge = if lfs { toolchain::judge_with_git_lfs } else { toolchain::judge };
        let mut tools = prepared.tools.clone();
        if let Some((_, rust)) = tools.iter_mut().find(|(name, _)| name == toolchain::RUST) {
            *rust = toolchain::with_rust_pin(rust.clone(), tree.rust_pin);
        }
        let judged = judge(manifest, godot, &prepared.sent, &tools, host);
        for line in judged.skips {
            self.say(line);
        }
        for line in &tree.godot_skips {
            self.say(line.clone());
        }
        judged.needs
    }

    /// The SDK needs of the snapshot whose `tree` the builder whose preflight listed the SDKs `sdks` lacks, as
    /// [`parity::need`] reads them from the snapshot's root `global.json`, whatever the letter case of its name, and,
    /// with no pin, this PC's newest SDK major. None when the builder listed no SDK line or the tree is no .NET tree.
    fn sdk_needs(&mut self, snapshot: &Snapshot, tree: &Tree, sdks: Option<&[String]>) -> Result<Vec<parity::Need>, End> {
        let Some(sdks) = sdks else {
            return Ok(Vec::new());
        };
        if !parity::is_dotnet_tree(tree.names.iter().map(String::as_str)) {
            return Ok(Vec::new());
        }
        // dotnet reads a root `global.json` whatever the letter case of its name, as Windows opens it.
        let global_json = tree.names.iter().find(|name| name.eq_ignore_ascii_case("global.json"));
        let pin = match global_json {
            Some(name) => match self.git_bytes_in(&tree.folder, &tree.git, &["show", &format!("{}:{name}", snapshot.commit)]) {
                Ok(bytes) => parity::pin_of(Some(&String::from_utf8_lossy(&bytes))),
                // A `global.json` past the cap could not be read whole, so it holds no readable pin.
                Err(GitError::OverCap(_)) => parity::Pin::unreadable(),
                Err(error) => return Err(git_end(error)),
            },
            None => parity::pin_of(None),
        };
        if pin.found && pin.version.is_none() {
            self.say(parity::NO_READABLE_PIN.to_owned());
        }
        let needs = parity::need(&pin, sdks, || self.local_major());
        // A Ctrl+C while this PC's SDK list was read ends the run here, as an interrupt, before the push.
        self.go_on()?;
        Ok(needs)
    }

    /// What git writes on standard output for `args` in the worktree, as the bytes it wrote, a call the console
    /// interrupt ends; a failure is the run's to tell apart.
    pub(super) fn git_bytes(&self, git: &Git, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.git_bytes_in(Path::new(self.call.root), git, args)
    }

    /// What git writes on standard output for `args` in the worktree `folder`, as [`Attempt::git_bytes`] asks it, a pair's
    /// repository asked at the place git found it at its check ([`Attempt::bound_at`]).
    fn git_bytes_in(&self, folder: &Path, git: &Git, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.git_bytes_within(folder, git, args, None, git::OUTPUT_CAP)
    }

    /// [`Attempt::git_bytes_in`] with the bytes `stdin` fed on git's standard input and its standard output read up to
    /// `cap` bytes, for a call git answers from what it is fed and a caller whose own cap bounds the answer.
    fn git_bytes_within(&self, folder: &Path, git: &Git, args: &[&str], stdin: Option<&[u8]>, cap: usize) -> Result<Vec<u8>, GitError> {
        // A run of one repository gives git no variable of its own.
        let set = self.bound_at(folder).map_err(GitError::Failed)?.map_or_default(|bound| bound.variables());
        git.output_bytes_within(&self.git_call(folder, args, &set, stdin), cap)
    }

    /// The attempt's git call in `folder` with `args`, given the variables `set` and fed `stdin`: under the attempt's
    /// git bounds, and ended by the call's console interrupt.
    fn git_call<'b>(
        &self,
        folder: &'b Path,
        args: &'b [&'b str],
        set: &'b [(&'b str, &'b std::ffi::OsStr)],
        stdin: Option<&'b [u8]>,
    ) -> git::Call<'b> {
        git::Call {
            set,
            interrupt: self.call.interrupt,
            stdin,
            ..git::Call::bounded(folder, args, self.git)
        }
    }

    /// This PC's newest .NET SDK major, from `--test-local-sdks` when given, else from `dotnet --list-sdks`, read once
    /// a run with the folders of every worktree it sends, a pair's siblings' among them, kept from dotnet's search
    /// ([`local_sdk_listing`]); 0 when no dotnet is found or it lists no SDK. A list that cannot be read is said, and
    /// checks no major; one whose read failed while the console interrupt is raised says nothing and checks no major,
    /// and [`Attempt::parity`] then ends the run as an interrupt. `--test-remote-interrupt-at sdks` raises the interrupt
    /// just before the read.
    fn local_major(&mut self) -> u64 {
        if let Some(major) = self.local_major {
            return major;
        }
        let major = self.read_local_major();
        self.local_major = Some(major);
        major
    }

    /// This PC's newest .NET SDK major as [`Attempt::local_major`] reads it, read now.
    fn read_local_major(&mut self) -> u64 {
        if let Some(listing) = self.local_sdks {
            return parity::newest_major(parity::listed(listing).iter().map(String::as_str));
        }
        if let Some(interrupt) = self.call.interrupt.filter(|_| self.raises_at("sdks")) {
            interrupt.raise();
        }
        let call = self.call;
        let worktrees: Vec<&Path> = std::iter::once(Path::new(call.root))
            .chain(call.siblings.iter().map(|sibling| Path::new(sibling.root())))
            .collect();
        match local_sdk_listing(Variables::from_process(), &worktrees, self.dotnet_limit, self.git.drain, call.interrupt) {
            Ok(listing) => parity::newest_major(gate_wire::sdk_versions(&listing)),
            Err(_) if self.call.interrupt.is_some_and(Interrupt::is_raised) => 0,
            Err(error) => {
                let why = String::from(error);
                self.say(format!("gate: cannot read this PC's SDK list: {why}; checking no SDK major"));
                0
            }
        }
    }

    /// Pushes each of `repos`' `snapshots` in order, the main one first, each then saved, under one transfer clock;
    /// the preflight `created` the bare repositories it names just now. The run's push time is the pushes' sum.
    fn pushes(&mut self, repos: &[Repo], snapshots: &[Snapshot], created: &[String]) -> Result<(), End> {
        self.each_push(repos, snapshots, created, Self::push)
    }

    /// Makes each push of `repos`' `snapshots` in order through `push`, every one watched by the one transfer clock
    /// started before the first.
    fn each_push(
        &mut self,
        repos: &[Repo],
        snapshots: &[Snapshot],
        created: &[String],
        mut push_one: impl FnMut(&mut Self, &Push<'_>, Watch) -> Result<(), End>,
    ) -> Result<(), End> {
        let watch = Watch::Setup(self.limits_for("push"));
        for (at, (repo, snapshot)) in repos.iter().zip(snapshots).enumerate() {
            let push = Push {
                at,
                repo,
                snapshot,
                created: said_created(created, &repo.bare),
            };
            push_one(self, &push, watch)?;
        }
        Ok(())
    }

    /// Asks git again, given no place, where the pair's repository `repo`, at `at` in the run's order, is, once it is
    /// saved: a place other than `bound`'s, the one checked, keeps the run here naming it, as a `core.worktree`, a
    /// `commondir` or a `gitdir:` written while it was held would.
    fn kept_its_place(&self, at: usize, repo: &Repo, bound: Bounded<'_>) -> Result<(), End> {
        let unplaced = Bounded { place: None, ..bound };
        let again = snapshot::place_of(unplaced, self.git, self.call.interrupt);
        let again = again.map_err(|error| repo_end(at, &repo.name, git_end(error)))?;
        if bound.place == Some(&again) {
            Ok(())
        } else {
            Err(not_routed(&who(at, &repo.name), MOVED_GIT))
        }
    }

    /// Pushes one repository's snapshot, its bridge unless its bare repository was created just now, and the PC's
    /// `HEAD` and default branch as `refs/gate-head/<key>` and `refs/gate-base/<key>` when it has them, with no hooks
    /// and no submodules, then saves the local ref and says the push: `gate: pushed snapshot …` for a run of one
    /// repository, `gate: remote pushed snapshot {name} …` for each of a pair's. The run's first push says it as it
    /// starts, `gate: pushing snapshot {8} to {host}`, or `gate: pushing snapshots to {host}` for a pair's. A push that
    /// fails as a connection fails, or that the client killed, is `unreachable`, or `wedged` when the client killed it
    /// stalled and the check of the builder's work volume finds its write stuck; one that fails otherwise is
    /// [`End::PushFailed`], `push`; a sibling's save that fails keeps the run here naming it, the main one's ends the run.
    fn push(&mut self, push: &Push<'_>, watch: Watch) -> Result<(), End> {
        self.go_on()?;
        let Push { at, repo, snapshot, created } = *push;
        let (root, key, pair) = (Path::new(&repo.root), self.call.key, !self.call.siblings.is_empty());
        let target = self.transport.push_target(&self.profile(), &repo.on_builder);
        let target = target.map_err(|why| repo_end(at, &repo.name, End::Failed(why)))?;
        // Only the transport's own protocol may carry the push, so no `pushInsteadOf` a repository's config names can
        // turn it into a protocol helper: ssh to a builder, a local path for the test transport's bare repositories.
        // git reads `GIT_ALLOW_PROTOCOL` in place of every `protocol.*.allow`, a repository's own config's among them.
        let protocol = if target.ssh_command.is_some() { "ssh" } else { "file" };
        let mut args: Vec<String> = ["push", "--no-verify", "--no-recurse-submodules", "--progress"].map(str::to_owned).into();
        args.extend(target.receive_pack.iter().map(|pack| format!("--receive-pack={pack}")));
        args.extend(["--".to_owned(), target.url.clone(), format!("+{}:refs/gate/{key}", snapshot.commit)]);
        let bridge = snapshot.bridge.as_deref().filter(|_| !created);
        args.extend(bridge.map(|bridge| format!("+{bridge}:refs/gate-bridge/{key}")));
        if let Some(head) = &snapshot.head {
            args.push(format!("+{head}:refs/gate-head/{key}"));
        }
        if let Some(base) = &snapshot.base {
            args.push(format!("+{}:refs/gate-base/{key}", base.commit));
        }
        let git = Git::find(root).map_err(|why| repo_end(at, &repo.name, End::Failed(why)))?;
        let started = Instant::now();
        let ceiling = self.ceiling.clone();
        let place = self.bound_at(root).map_err(End::Failed)?.and_then(|bound| bound.place).cloned();
        let bound = ceiling.as_deref().map(|ceiling| Bounded {
            root,
            ceiling,
            place: place.as_ref(),
        });
        // A run of one repository gives git no variable of its own.
        let variables = bound.map_or_default(|bound| bound.variables());
        let ssh_command = target.ssh_command.as_deref().map(|ssh| ("GIT_SSH_COMMAND", std::ffi::OsStr::new(ssh)));
        let allowed = ("GIT_ALLOW_PROTOCOL", std::ffi::OsStr::new(protocol));
        let set: Vec<(&str, &std::ffi::OsStr)> = ssh_command.into_iter().chain([allowed]).chain(variables.iter().copied()).collect();
        // Said once, before the run's first push call: a pair's two pushes say one line between them.
        if at == 0 {
            let line = if pair {
                format!("gate: pushing snapshots to {}", self.call.host())
            } else {
                format!("gate: pushing snapshot {} to {}", short_commit(&snapshot.commit), self.call.host())
            };
            self.say(line);
        }
        let (mut called, _) = self.with_retry(GIT_SSH_FAILED, |attempt| {
            attempt.git_started(git.command(root), &args, &set, Echo::Progress, watch)
        })?;
        let size = push_size(&called.lines);
        // Read before the call's lines join the attempt's: a push that failed as a connection fails, by the rules a
        // transfer or a call before the banner is retried on, is `unreachable`, worth another builder; any other
        // failure is the push's own, carrying whether git said its promisor remote could not give an object.
        let failed = (called.status != 0).then(|| {
            if called.transfer_failed(GIT_SSH_FAILED) || called.before_the_banner(GIT_SSH_FAILED) {
                End::Refused(FallbackReason::Unreachable)
            } else {
                End::PushFailed {
                    promisor: called.said().any(|line| line.contains("promisor remote")),
                }
            }
        });
        self.lines.append(&mut called.lines);
        self.not_started_if_killed("the push", &called)?;
        if let Some(end) = failed {
            let of = if pair { format!(" of {}", repo.name) } else { String::new() };
            self.say(format!(
                "gate: pushing the snapshot{of} to {} failed (status {})",
                target.url, called.status
            ));
            return Err(end);
        }
        // A commit stage's staged tree is never saved: no later run's bridge builds on it.
        if !matches!(self.sent(at), snapshot::Sent::Staged(_)) {
            let reference = snapshot::snapshot_ref(key, self.call.builder.id.as_deref());
            let saved = snapshot::save(root, &variables, &reference, &snapshot.commit, self.git);
            saved.map_err(|error| repo_end(at, &repo.name, git_end(error)))?;
        }
        // The push is timed to its save; the check of where git finds the repository is not part of it.
        let took = started.elapsed();
        if let Some(bound) = bound {
            self.kept_its_place(at, repo, bound)?;
        }
        self.pushed(repo, &snapshot.commit, &size, took);
        Ok(())
    }

    /// Adds `took`, the time of the push of `repo`'s `commit` of `size`, to the run's push time, the pushes' sum, and
    /// says the push.
    fn pushed(&mut self, repo: &Repo, commit: &str, size: &str, took: Duration) {
        self.split.push += took;
        let short = short_commit(commit);
        let line = if self.call.siblings.is_empty() {
            format!("gate: pushed snapshot {short} in {} s ({size})", seconds(took))
        } else {
            format!("gate: remote pushed snapshot {} {short} in {} s ({size})", repo.name, seconds(took))
        };
        self.say(line);
    }

    /// Ends the call `what`, a preflight or a push, that the client killed as the fallback `unreachable`, or `wedged`
    /// when the kill came from a stall and a check of the builder's work volume finds its write stuck: the command
    /// never started, so nothing is stopped. Its line names the builder unreachable, not the kill: the run goes on here
    /// with the same log, whose verdict would read a kill line as its own. The check says so when the volume answers,
    /// and no evidence keeps the line as it was.
    fn not_started_if_killed(&mut self, what: &str, called: &Called) -> Result<(), End> {
        let Some(cut) = called.cut else {
            return Ok(());
        };
        let volume = if matches!(cut, Cut::Watchdog(Kill::Stalled)) {
            self.volume_judged()?
        } else {
            Volume::Unknown
        };
        let line = volume_line(self.call.host(), what, cut, volume);
        self.say(line);
        self.noted(called);
        let reason = if volume == Volume::Stuck {
            FallbackReason::Wedged
        } else {
            FallbackReason::Unreachable
        };
        Err(End::Refused(reason))
    }

    /// Whether one check of the builder's work volume ([`Attempt::volume_judged`]), made after the run call or an outputs
    /// fetch was cut for a stall, finds its write stuck, which is said so the cut is not read as the command's
    /// ([`builder_stuck_line`]); a volume that answers and no evidence say nothing. `Err` only for the interrupt.
    pub(super) fn builder_stuck(&mut self) -> Result<bool, End> {
        let stuck = self.volume_judged()? == Volume::Stuck;
        if stuck {
            self.say(builder_stuck_line(self.call.host()));
        }
        Ok(stuck)
    }

    /// One check of the builder's work volume, `gate box volume`, made after a call to it stalled: a write the
    /// box has said stuck stays on its write past the box's own window, so the call is cut at [`VOLUME_BOUND`], which a
    /// Ctrl+C still ends. Its lines join the attempt's and its problem is noted; the call is never made again. `Err`
    /// only for the interrupt; a failed call says why on the log alone and is no evidence either way.
    fn volume_judged(&mut self) -> Result<Volume, End> {
        self.go_on()?;
        let root = self.profile().root().to_owned();
        let input = payload::input(&payload::volume_word(&root), None);
        let watch = Watch::Deadline(VOLUME_BOUND);
        let raise = self.raises_at("volume");
        match self.ssh(BoxVerb::Volume, Echo::LogOnly, watch, raise, CallOnly::plain(input)) {
            Ok(mut called) => {
                let volume = volume_said(&called);
                self.lines.append(&mut called.lines);
                self.noted(&called);
                Ok(volume)
            }
            Err(End::Failed(why)) => {
                self.logged(&format!("gate: the check of the builder's work volume was not made: {why}"));
                Ok(Volume::Unknown)
            }
            Err(End::Interrupted) => Err(End::Interrupted),
            Err(_) => Ok(Volume::Unknown),
        }
    }

    /// Says what else went wrong around a call the client killed, which the kill's own end keeps: a reader's problem,
    /// or a failure to end the call.
    pub(super) fn noted(&mut self, called: &Called) {
        if let Some(problem) = &called.problem {
            self.say(format!("gate: {problem}"));
        }
    }

    /// The limits the call `name` is watched by: the attempt's, whose clock the setup's calls count on; the run call and
    /// the fetches count from their own start ([`Watch`]). For the one call the stall seam applies to ([`stall_seam`]),
    /// its stall window; for the one call `--test-remote-watch-call` names, when it is not `run`, whose backstop has a
    /// seam of its own, its transfer ceiling, counted from now.
    pub(super) fn limits_for(&self, name: &str) -> Limits {
        let mut limits = self.limits;
        if let Some((_, stall)) = self.one_stall.filter(|(one, _)| *one == name) {
            limits.stall = stall;
        }
        if let Some(ceiling) = self.one_call.filter(|one| one.name == name).and_then(|one| one.ceiling) {
            limits.started = Instant::now();
            limits.transfer = ceiling;
        }
        limits
    }

    /// The deadline of the call `name`: `limit`, or the ceiling of `--test-remote-timeout-ms` when
    /// `--test-remote-watch-call` names the call.
    pub(super) fn deadline_for(&self, name: &str, limit: Duration) -> Duration {
        match self.one_call {
            Some(OneCall {
                name: one,
                ceiling: Some(ceiling),
                ..
            }) if one == name => ceiling,
            _ => limit,
        }
    }

    /// The run call to the builder at `location`: the command's own status; `unreachable` when the call and each of its
    /// retries failed before the banner, as the command never started; a refusal when its 75 comes with the box's refusal
    /// tag for the run whose nonce is `nonce` and no start marker; a lost connection when it exited 255 otherwise. A
    /// watchdog kill says
    /// its line, stops the command and ends the run killed; a Ctrl+C stops the command too. A call that heard the box's
    /// kill tag ends killed as the box's kill however it ended, with nothing stopped. Each call made is fed
    /// `input` on its standard input ([`payload::input`]). With the end, what the call that counts said of the outputs
    /// ([`RunEnd`]).
    fn run_call(&mut self, location: &Location, input: &Arc<str>, nonce: &str) -> Result<RunEnd, End> {
        self.go_on()?;
        let limits = self.limits_for("run");
        // `stop` raises the interrupt during the run call too, so the stop it leads to can be interrupted again.
        let raise = self.raises_at("run") || self.raises_at("stop");
        let nonce: Arc<str> = Arc::from(nonce);
        let mut heard = None;
        let mut back_commits = None;
        let mut back_commit_none = false;
        let mut names_skipped = false;
        let mut cross_not_brought_back = false;
        let mut adjusted = None;
        let mut peak_commit = None;
        let mut started = false;
        let mut last_error = None;
        // The command's time counts from the start of the call that counts, as its backstop does.
        let mut begun = None;
        let made = self.run_call_made(location, limits, |attempt| {
            begun = Some(Instant::now());
            let run = CallOnly {
                input: Input::Text(Arc::clone(input)),
                nonce: Some(Arc::clone(&nonce)),
                tag_nonce: None,
                sink: None,
                wire: Wire::Compressed,
                channel: None,
                put: None,
            };
            let called = attempt.ssh(BoxVerb::Run, Echo::Console, Watch::Run(limits), raise, run)?;
            heard.clone_from(&called.outputs);
            back_commits.clone_from(&called.back_commits);
            back_commit_none = called.back_commit_none;
            names_skipped = called.names_skipped;
            cross_not_brought_back = called.cross_not_brought_back;
            adjusted = called.adjusted;
            peak_commit = called.peak_commit;
            started = called.started;
            last_error.clone_from(&called.last_error);
            Ok(called)
        });
        self.split.command = begun.map_or(Duration::ZERO, |begun| begun.elapsed());
        self.adjusted = adjusted;
        self.peak_commit = peak_commit;
        let end = made?;
        // `--test-remote-interrupt-at after-run`: the console interrupt raised once the run call has returned.
        if let Some(interrupt) = self.call.interrupt.filter(|_| self.raises_at("after-run")) {
            interrupt.raise();
        }
        Ok(RunEnd {
            end,
            outputs: heard,
            back_commits,
            back_commit_none,
            names_skipped,
            cross_not_brought_back,
            started,
            last_error,
        })
    }

    /// The run call as `make` makes it, watched by `limits`, as [`Attempt::run_call`] says. Once the call heard the
    /// box's kill tag, the box's kill is the run's end however the call then ended, and nothing is stopped
    /// ([`Attempt::box_kill_heard`]). A cut of the PC's own watchdog is kept as [`Attempt::pc_cut`], which the run's
    /// verdict and its fetch after the stop read. Else the command is stopped only when it may have started: after a
    /// kill, after a Ctrl+C that ended a call still running, and after one raised by the time a call ended with a
    /// status; never after a Ctrl+C in the retry pause or after a call that failed before the banner.
    fn run_call_made(&mut self, location: &Location, limits: Limits, mut make: impl FnMut(&mut Self) -> Result<Called, End>) -> Result<End, End> {
        let mut running = false;
        let mut made = self.with_retry(SSH_FAILED, |attempt| {
            attempt.run_kill_heard = None;
            let made = make(attempt);
            running = matches!(made, Err(End::Interrupted));
            made
        });
        if let Some(killed) = self.box_kill_heard(&mut made, running) {
            return Ok(killed);
        }
        let (mut called, again) = match made {
            Ok(made) => made,
            Err(End::Interrupted) if running => {
                self.stop_after_ctrl_c(location);
                return Err(End::Interrupted);
            }
            Err(end) => return Err(end),
        };
        let not_installed = run_install_refused(self.call.host(), &called);
        // The run call's refusal tag for its install is followed by the box's install line, which the client turns into
        // the same `gate check --builder` line the preflight and inputs paths say. Read before the call's lines are kept.
        let tagged = install_tag_refusal(self.call.host(), called.lines.iter().chain(&called.last_error).map(String::as_str));
        let kept = self.lines.len();
        self.lines.append(&mut called.lines);
        let output = kept..self.lines.len();
        if let Some(Cut::Watchdog(kill)) = called.cut {
            self.pc_cut = Some(kill);
            self.say(watchdog::kill_line(
                kill,
                limits.stall,
                limits.backstop,
                limits.command.as_secs(),
                self.call.host(),
            ));
            self.noted(&called);
            self.stop(location);
            return Ok(End::Killed);
        }
        if again {
            return Ok(End::Refused(FallbackReason::Unreachable));
        }
        if self.go_on().is_err() {
            // A refused install started nothing, and the stop call would be refused by the same tripwire.
            if not_installed.is_none() {
                self.stop_after_ctrl_c(location);
            }
            return Err(End::Interrupted);
        }
        // The box refused before it read the run's request, so there is nothing to stop.
        if let Some(line) = not_installed {
            self.say(line);
            return Ok(End::Refused(FallbackReason::Install));
        }
        let end = status_end(&called, output);
        // The box refused the run for its install with its `install` tag instead: say the same line the call's plain
        // refusal says, so `gate check --builder` is pointed at on both paths.
        if matches!(end, End::Refused(FallbackReason::Install))
            && let Some(line) = tagged
        {
            self.say(line);
        }
        Ok(end)
    }

    /// The run's end once the run call that counts, `made`, heard the box's kill tag: the box killed the command itself
    /// and said so, its job is already ended, and its kill is the run's end however the call then ended, a call a
    /// Ctrl+C cut while it ran (`running`) and one the client failed included: [`End::Killed`], with nothing stopped
    /// and no kill line of the PC's. A call that came back has its lines kept and its note said, and the killed run's
    /// set is pulled after it only when it exited 124 of its own, with no cut and no Ctrl+C raised by then; a failed
    /// call's reason is said as a killed call's note is. `None` when no kill tag was heard, and for a Ctrl+C that came
    /// in the retry pause.
    fn box_kill_heard(&mut self, made: &mut Result<(Called, bool), End>, running: bool) -> Option<End> {
        let kill = match made {
            Ok((called, _)) => called.box_killed,
            Err(End::Interrupted) if running => self.run_kill_heard,
            Err(End::Failed(_)) => self.run_kill_heard,
            Err(_) => None,
        }?;
        self.box_killed = Some(kill);
        match made {
            Ok((called, _)) => {
                self.box_kill_pulls = called.status == KILLED && called.cut.is_none() && self.go_on().is_ok();
                self.lines.append(&mut called.lines);
                self.noted(called);
            }
            Err(End::Failed(why)) => self.say(format!("gate: {why}")),
            Err(_) => {}
        }
        Some(End::Killed)
    }

    /// Makes a call with `make` and, when it failed before the banner and its job did not write more than 1 MiB, says
    /// so, pauses and makes it again, up to [`retry::PRE_BANNER_RETRIES`] more times for as long as every call fails
    /// the same way; a Ctrl+C before a retry or during its pause ends the attempt instead. The call that counts, its
    /// lines not yet kept, and whether that call failed before the banner too.
    pub(super) fn with_retry(&mut self, fail_status: i32, mut make: impl FnMut(&mut Self) -> Result<Called, End>) -> Result<(Called, bool), End> {
        let mut called = make(self)?;
        for retry in 1..=retry::PRE_BANNER_RETRIES {
            if !called.before_the_banner(fail_status) || called.wrote_much() {
                return Ok((called, false));
            }
            self.lines.append(&mut called.lines);
            self.go_on()?;
            self.say(retry::retry_line(self.call.host(), retry, retry::PRE_BANNER_RETRIES));
            paused(self.pause, self.call.interrupt)?;
            self.go_on()?;
            called = make(self)?;
        }
        let again = called.before_the_banner(fail_status);
        Ok((called, again))
    }

    /// A transfer after the command, each attempt made with `make` under `watch` by a program that exits `fail_status`
    /// when ssh failed. A call that failed as a connection fails ([`Called::transfer_failed`]) has its problem noted
    /// and is said with the reason `reason` gives it, then made again after its pause, up to
    /// [`retry::TRANSFER_RETRIES`] times; a Ctrl+C before a retry or during its pause ends the attempt instead. Every
    /// attempt of a fetch shares one transfer ceiling, counted from the first one's start: with less than the pause
    /// left of it, the call is not made again but ends as one cut at the ceiling. What the transfer came to, or why a
    /// call could not be made.
    pub(super) fn transfer_call(
        &mut self,
        fail_status: i32,
        watch: Watch,
        mut make: impl FnMut(&mut Self, Watch) -> Result<Called, End>,
        reason: impl Fn(&Called) -> String,
    ) -> Result<Transferred, End> {
        let begun = Instant::now();
        let watch = watch.counted_from(begun);
        let mut first = None;
        let mut retries = (1..).zip(self.transfer_pauses);
        loop {
            let mut called = make(self, watch)?;
            if !called.transfer_failed(fail_status) {
                return Ok(Transferred {
                    called,
                    exhausted: false,
                    first,
                });
            }
            let Some((retry, pause)) = retries.next() else {
                return Ok(Transferred {
                    called,
                    exhausted: true,
                    first,
                });
            };
            if let Some(ceiling) = watch.transfer_ceiling()
                && ceiling.saturating_sub(begun.elapsed()) < pause
            {
                called.cut = Some(Cut::Ceiling(ceiling));
                return Ok(Transferred {
                    called,
                    exhausted: false,
                    first,
                });
            }
            self.noted(&called);
            let why = reason(&called);
            self.go_on()?;
            self.say(retry::transfer_retry_line(self.call.host(), &why, retry));
            paused(pause, self.call.interrupt)?;
            self.go_on()?;
            first.get_or_insert(why);
        }
    }

    /// After the run call's connection to the builder at `location` was lost: stops the command, then, when the
    /// preflight said the builder's boot time, `before`, asks for it again, as [`after_loss`] reads the two. A restart
    /// falls back `rebooted`, and no boot time to compare by `unreachable`; either leaves the run call's own lines,
    /// `output` among the attempt's, out of the run that falls back. Else the connection was lost, and a Ctrl+C that
    /// came meanwhile ends the run as an interrupt; one that came by the end of the stop ends it there, with no boot
    /// call.
    fn connection_lost(&mut self, location: &Location, before: Option<&str>, output: Range<usize>) -> End {
        let host = self.call.host();
        self.stop(location);
        if self.go_on().is_err() {
            self.say(format!("gate: lost the connection to {host}"));
            return End::Interrupted;
        }
        let now = before.and_then(|_| self.boot_now(location));
        match after_loss(before, now.as_deref()) {
            Loss::Lost => {
                self.say(format!("gate: lost the connection to {host}"));
                if self.go_on().is_err() { End::Interrupted } else { End::Lost(output) }
            }
            Loss::Restarted(booted) => {
                let shown = escaped(git::first_bytes(booted, git::FAILURE_BYTES));
                let line = format!("gate: {host} restarted during the run (booted {shown}); the run did not finish there");
                self.falls_back_after_loss(output, line, FallbackReason::Rebooted)
            }
            Loss::Unreachable => {
                let line = format!("gate: {host} unreachable after the connection was lost; the run did not finish there");
                self.falls_back_after_loss(output, line, FallbackReason::Unreachable)
            }
        }
    }

    /// Falls back for `reason` after a lost connection, saying `line`: the run call's own lines, `output` among the
    /// attempt's, are left out, so the run that falls back reads none of the builder's output as its own.
    fn falls_back_after_loss(&mut self, output: Range<usize>, line: String, reason: FallbackReason) -> End {
        self.lines.drain(output);
        self.say(line);
        // Only a loss after the start marker leaves a command that may have run there.
        self.lost_mid_run = self.marker_seen;
        End::Refused(reason)
    }

    /// The builder's boot time now, from the `boot` call to `location`, a bounded call; `None` when the call failed,
    /// did not finish or said none.
    fn boot_now(&mut self, location: &Location) -> Option<String> {
        let what = format!("asking {} for its boot time", self.call.host());
        let called = self.bounded(BoxVerb::Boot, location, &what)?;
        (called.status == 0 && called.cut.is_none())
            .then(|| boot_time(&called.lines).map(str::to_owned))
            .flatten()
    }

    /// Stops the command the run call started on the builder at `location`, with the `stop` call, a bounded call; the
    /// run's end is the caller's however it went.
    fn stop(&mut self, location: &Location) {
        let what = format!("stopping the command on {}", self.call.host());
        self.bounded(BoxVerb::Stop, location, &what);
    }

    /// [`Attempt::stop`] after a Ctrl+C, saying first how long the stop may take, its bound in whole seconds, so the
    /// wait that follows the Ctrl+C is explained. A Ctrl+C during the stop does not end it and says nothing more.
    fn stop_after_ctrl_c(&mut self, location: &Location) {
        let bound = watchdog::whole_seconds(self.limits.bound);
        self.say(format!("gate: stopping the command on {} (up to {bound} s)", self.call.host()));
        self.stop(location);
    }

    /// The bounded call `verb` to the builder at `location`, which the bound limits and a Ctrl+C does not end; it is
    /// made once more after a failure before the banner while 5 s of the bound would be left. Keeps the lines of the
    /// call that counts, says when it did not finish or failed, `what` it does named, and gives it back; `None` when it
    /// could not be made. With `--test-remote-interrupt-at` naming `verb`, its first call raises the console interrupt
    /// as soon as it runs.
    fn bounded(&mut self, verb: BoxVerb, location: &Location, what: &str) -> Option<Called> {
        let input = payload::input(&payload::location_word(location), None);
        let bound = self.limits.bound;
        let begun = Instant::now();
        let raise = self.raises_at(verb.as_str());
        let mut made = self.ssh(verb, Echo::LogOnly, Watch::Bounded(bound), raise, CallOnly::plain(Arc::clone(&input)));
        let again = matches!(&made, Ok(first) if first.before_the_banner(SSH_FAILED)) && retry::retry_allowed(bound, begun.elapsed(), self.pause);
        if again {
            if let Ok(first) = &mut made {
                self.lines.append(&mut first.lines);
            }
            self.say(retry::retry_line(self.call.host(), 1, 1));
            thread::sleep(self.pause);
            made = self.ssh(
                verb,
                Echo::LogOnly,
                Watch::Bounded(bound.saturating_sub(begun.elapsed())),
                false,
                CallOnly::plain(input),
            );
        }
        match made {
            Ok(called) => {
                self.lines.extend_from_slice(&called.lines);
                if let Some(said) = bounded_line(what, &called, bound) {
                    self.say(said);
                }
                self.noted(&called);
                Some(called)
            }
            Err(End::Failed(why)) => {
                self.say(format!("gate: {what} failed: {why}"));
                None
            }
            Err(end) => {
                self.say(format!("gate: {what} failed: {end:?}"));
                None
            }
        }
    }

    /// Whether the console interrupt is raised after the first output byte of the call `verb`:
    /// `--test-remote-interrupt-at`.
    pub(super) fn raises_at(&self, verb: &str) -> bool {
        self.interrupt_at == Some(verb)
    }

    /// Says `line` on stderr alone; the first failure to is kept.
    fn told(&mut self, line: &str) {
        if let Err(error) = say_on(io::stderr().lock(), &format!("{line}\n")) {
            self.problem.get_or_insert_with(|| format!("cannot say a line: {error}"));
        }
    }

    /// One call of `gate box` on the builder for `verb`, its line [`Profile::line`], fed its request on its standard
    /// input; watched as `watch` says; the console interrupt raised after its first output byte when `raise`; what only
    /// this call gives it, `only`.
    fn ssh(&mut self, verb: BoxVerb, echo: Echo, watch: Watch, raise: bool, only: CallOnly) -> Result<Called, End> {
        let system = gate_win32::system_directory().map_err(|error| End::Failed(format!("cannot read the system folder: {error}")))?;
        let command = call_command(self.transport.call(self.call.host(), &self.profile().line(verb), only.wire), &system);
        let starts = Starts {
            breakaway: self.transport.box_runs_here(),
            raise,
            input: Some(Fed { verb, input: only.input }),
            nonce: only.nonce,
            tag_nonce: only.tag_nonce,
            sink: only.sink,
            channel: only.channel,
            put: only.put,
        };
        self.started(&command, echo, watch, starts)
    }

    /// The outputs call to the builder at `location` for the archive `name`: `gate box outputs`, made again when it
    /// failed before the banner, watched as `watch` says, a fetch's, and the console interrupt raised after its first
    /// output byte with `--test-remote-interrupt-at outputs`. Each attempt writes its standard output raw to the file
    /// `archive` makes new for it; its standard error lines go to the log. Each attempt is watched as the outputs pull
    /// `pull`, whose progress it says against the archive's size when the box said it. What the pull received is
    /// counted from nothing before the call, so a Ctrl+C that ends it before it starts leaves no earlier call's figures.
    /// The call that counts, its lines kept and still on it; else why the file or the call could not be made, or the
    /// interrupt.
    pub(super) fn outputs_call(
        &mut self,
        location: &Location,
        name: &str,
        archive: &mut outputs::Archive,
        watch: Watch,
        pull: Pull,
    ) -> Result<Called, End> {
        self.pulled_bytes = 0;
        self.pulled_last = None;
        self.go_on()?;
        let input = payload::input(&payload::outputs_word(location, name, None, pull.cut_wait), None);
        let raise = self.raises_at("outputs");
        self.pull_periods_said.set(0);
        self.pulling = Some(pull);
        // A fetch after the PC's cut knows no size to dial with, so it takes the plain call.
        let towards = if pull.cut_wait.is_some() { None } else { self.channel_towards() };
        // Why the proofs could not be drawn, said once for the call when its last attempt could not draw them either.
        let mut undrawn = None;
        let retried = self.with_retry(SSH_FAILED, |attempt| {
            let cap = sent_limit(attempt.outputs_budget);
            let sink = Some(archive.create(cap).map_err(End::Failed)?);
            let only = match towards.map(|(data, local)| channel::Asked::drawn(data, local)) {
                Some(Ok(asked)) => {
                    undrawn = None;
                    // A nonce of the attempt's own, so only this attempt's reader takes its box's port line.
                    let nonce = payload::run_nonce();
                    let word = payload::outputs_word(location, name, Some((&asked, &nonce)), None);
                    CallOnly {
                        input: Input::Text(payload::input(&word, None)),
                        nonce: None,
                        tag_nonce: Some(Arc::from(nonce)),
                        sink,
                        wire: Wire::Plain,
                        channel: Some(channel::Dial {
                            asked,
                            size: pull.total,
                            fault: attempt.channel_fault.and_then(channel::Fault::named),
                        }),
                        put: None,
                    }
                }
                drawn => {
                    if let Some(Err(why)) = drawn {
                        undrawn = Some(why);
                    }
                    CallOnly {
                        sink,
                        ..CallOnly::plain(Arc::clone(&input))
                    }
                }
            };
            attempt.ssh(BoxVerb::Outputs, Echo::LogOnly, watch, raise, only)
        });
        if let Some(why) = undrawn {
            self.logged(&channel::not_used_line(&why));
        }
        let retried = match retried {
            Ok((called, _)) if called.channel_refused() => {
                self.logged(&channel::not_used_line(&channel_why(&called)));
                self.lines.extend_from_slice(&called.lines);
                self.counted_with_channel(|attempt| {
                    attempt.with_retry(SSH_FAILED, |attempt| {
                        let only = CallOnly {
                            sink: Some(archive.create(sent_limit(attempt.outputs_budget)).map_err(End::Failed)?),
                            ..CallOnly::plain(Arc::clone(&input))
                        };
                        attempt.ssh(BoxVerb::Outputs, Echo::LogOnly, watch, raise, only)
                    })
                })
            }
            other => other,
        };
        self.pulling = None;
        let (called, _) = retried?;
        self.lines.extend_from_slice(&called.lines);
        Ok(called)
    }

    /// Makes `fallback`, the pull over ssh after the box refused the data channel, counting what came over the channel
    /// before it, the pull's figure as the channel's call left it, into the pull's total once, however the fallback
    /// ends: before its watch ran, or after it, which sets the figure to the ssh call's own.
    fn counted_with_channel<T>(&mut self, fallback: impl FnOnce(&mut Self) -> T) -> T {
        let over_channel = self.pulled_bytes;
        self.pulled_bytes = 0;
        let ended = fallback(self);
        self.pulled_bytes += over_channel;
        ended
    }

    /// The builder's `data` address and this PC's own address toward it, when an outputs pull or a put goes over a data channel
    /// ([`channel::planned`]); `None` when it goes over ssh, the line saying why logged when the builder has `data`.
    fn channel_towards(&mut self) -> Option<(Ipv4Addr, Ipv4Addr)> {
        let towards = channel::planned(self.call.builder).and_then(|data| match data {
            Some(data) => channel::local_toward(data).map(|local| Some((data, local))),
            None => Ok(None),
        });
        match towards {
            Ok(towards) => towards,
            Err(why) => {
                self.logged(&channel::not_used_line(&why));
                None
            }
        }
    }

    /// One inputs call, `gate box inputs`, made again when it failed before the banner, watched as `watch` says,
    /// and the console interrupt raised after its first output byte with `--test-remote-interrupt-at inputs`. Each
    /// attempt is fed the head `head` makes for it, then, when an archive is given, the open file's first bytes up to
    /// its packed length, read from its start at a position of its own, on its standard input or, for a put whose
    /// builder has a data channel, over that channel; its standard output goes raw into the sink `sink` makes anew
    /// when one is given, else to the log with its standard error. The call that counts, its lines kept; else why the
    /// archive, the sink or the call could not be made, or the interrupt.
    pub(super) fn inputs_call(
        &mut self,
        head: Head<'_>,
        archive: Option<Sent<'_>>,
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        let raise = self.raises_at("inputs");
        self.archive_call(BoxVerb::Inputs, raise, (head, archive), sink, watch)
    }

    /// One LFS call, `gate box lfs`, made as [`Attempt::inputs_call`] makes an inputs call but for the verb and the
    /// console interrupt, which `--test-remote-interrupt-at lfs` raises at the LFS phase's start instead: each attempt
    /// is fed the head `head` makes for it and, when an archive is given, its bytes on standard input or, for a put
    /// whose builder has a data channel, over that channel.
    pub(super) fn lfs_call(
        &mut self,
        head: Head<'_>,
        archive: Option<Sent<'_>>,
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        self.archive_call(BoxVerb::Lfs, false, (head, archive), sink, watch)
    }

    /// One call of `gate box <verb>` fed the head `head` makes for each attempt and, when given, an archive
    /// ([`Attempt::inputs_call`]), the console interrupt raised after its first output byte when `raise`. A put whose
    /// archive carries its SHA-256 asks for the builder's data channel when the builder has one, each attempt with
    /// proofs of its own; when the box refused that channel by its `channel` tag, the put is made again over ssh with
    /// a head of its own, its nonce new, the line saying why logged. A call the builder's install refused, or its
    /// drain by its tag for the attempt's nonce, ends the attempt, judged before the channel's tag.
    fn archive_call(
        &mut self,
        verb: BoxVerb,
        raise: bool,
        (head, archive): (Head<'_>, Option<Sent<'_>>),
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        self.go_on()?;
        let towards = if archive.is_some_and(|sent| sent.sha256.is_some()) {
            self.channel_towards()
        } else {
            None
        };
        // Why the proofs could not be drawn, said once for the call when its last attempt could not draw them either.
        let mut undrawn = None;
        let retried = self.with_retry(SSH_FAILED, |attempt| {
            let asked = match towards.map(|(data, local)| channel::Asked::drawn(data, local)) {
                Some(Ok(asked)) => {
                    undrawn = None;
                    Some(asked)
                }
                Some(Err(why)) => {
                    undrawn = Some(why);
                    None
                }
                None => None,
            };
            attempt.archive_attempt(verb, raise, (head, archive, asked), sink, watch)
        });
        if let Some(why) = undrawn {
            self.logged(&channel::not_used_line(&why));
        }
        let (called, _) = retried?;
        let called = self.archive_judged(called)?;
        if !called.channel_refused() {
            if let Some(channel::Dialled::Pushed { bytes, took }) = &called.channel {
                self.logged(&channel::put_line(*bytes, *took));
            }
            return Ok(called);
        }
        self.logged(&channel::not_used_line(&channel_why(&called)));
        let (called, _) = self.with_retry(SSH_FAILED, |attempt| {
            attempt.archive_attempt(verb, raise, (head, archive, None), sink, watch)
        })?;
        self.archive_judged(called)
    }

    /// One attempt of an archive call ([`Attempt::archive_call`]): its nonce and head made anew, with the data channel
    /// `asked` when given, which the archive then goes over instead of the call's standard input.
    fn archive_attempt(
        &mut self,
        verb: BoxVerb,
        raise: bool,
        (head, archive, asked): (Head<'_>, Option<Sent<'_>>, Option<channel::Asked>),
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        let (nonce, text) = head(asked.as_ref());
        let (input, put) = match archive {
            Some(sent) => {
                let file = sent
                    .file
                    .try_clone()
                    .map_err(|error| End::Failed(format!("cannot read the archive sent: {error}")))?;
                let archived = Archived::new(file, sent.length);
                match (asked, sent.sha256) {
                    (Some(asked), Some(sha256)) => {
                        let put = channel::Put {
                            asked,
                            length: sent.length,
                            sha256: *sha256,
                            send_buffer: self.channel_send_buffer.map_or(channel::SEND_BUFFER, u32::cast_signed),
                            fault: self.channel_fault.and_then(channel::Fault::named),
                        };
                        (Input::Text(text), Some(PutDial { put, archive: archived }))
                    }
                    _ => (Input::Streamed(text, archived), None),
                }
            }
            None => (Input::Text(text), None),
        };
        let sink = sink.map(|make| make()).transpose().map_err(End::Failed)?;
        let only = CallOnly {
            input,
            nonce: None,
            tag_nonce: Some(Arc::from(nonce)),
            sink,
            wire: Wire::Plain,
            channel: None,
            put,
        };
        self.ssh(verb, Echo::LogOnly, watch, raise, only)
    }

    /// The archive call's attempt that ended as `called`, its lines kept: ended [`End::Refused`] when the builder's
    /// install refused it, and [`End::Draining`] when its drain did by its tag; else the call.
    fn archive_judged(&mut self, called: Called) -> Result<Called, End> {
        self.lines.extend(called.lines.iter().cloned());
        if let Some(line) = install_refused(self.call.host(), &called) {
            self.say(line);
            return Err(End::Refused(FallbackReason::Install));
        }
        if let Some(drain) = called.draining() {
            return Err(End::Draining(drain));
        }
        Ok(called)
    }

    /// git with `args` in the worktree at `folder`, a pair's sibling's among them, made as [`Attempt::git_started`]
    /// makes its call, its lines kept out of the log.
    pub(super) fn git_in(
        &mut self,
        folder: &Path,
        git: &Git,
        args: &[String],
        set: &[(&str, &std::ffi::OsStr)],
        watch: Watch,
    ) -> Result<Called, End> {
        self.git_started(git.command(folder), args, set, Echo::Unlogged, watch)
    }

    /// The git `command` with `args`, given the variables `set` beside the ones every call is given, among them the ssh
    /// it runs as `GIT_SSH_COMMAND` when there is one, its lines going where `echo` says, watched as `watch` says.
    fn git_started(
        &mut self,
        mut command: Command,
        args: &[String],
        set: &[(&str, &std::ffi::OsStr)],
        echo: Echo,
        watch: Watch,
    ) -> Result<Called, End> {
        command.args(args).envs(set.iter().copied());
        let starts = Starts {
            breakaway: false,
            raise: false,
            input: None,
            nonce: None,
            tag_nonce: None,
            sink: None,
            channel: None,
            put: None,
        };
        self.started(&command, echo, watch, starts)
    }

    /// Starts `command` with no standard input, or one fed what `starts` gives on a thread of its own and then closed,
    /// created suspended and put in an anonymous job of its own before it runs, and reads its two streams line by line
    /// into the log, and onto the console as `echo` says, its standard output instead copied raw into the sink
    /// `starts` gives when it gives one, until both end and it has exited, watched as `watch` says meanwhile. Every
    /// call's line is capped at 64 KiB but the run call's, whose longer lines are passed on in pieces. A call the watch
    /// cuts has its whole job ended, and its readers are given [`DRAIN`](super::launch::DRAIN) to end; a Ctrl+C ends a call a bound does not
    /// limit the same way, as the attempt's interrupt.
    fn started(&mut self, command: &Command, echo: Echo, watch: Watch, starts: Starts) -> Result<Called, End> {
        let shown = Path::new(command.get_program()).display().to_string();
        let shown_log = self.call.log.display();
        let cannot_log = |error: io::Error| End::Failed(format!("cannot write to {shown_log}: {error}"));
        let log = OpenOptions::new().append(true).create(true).open(self.call.log).map_err(cannot_log)?;
        let (out_log, err_log) = if echo == Echo::Unlogged {
            (None, None)
        } else {
            (Some(log.try_clone().map_err(cannot_log)?), Some(log))
        };
        let job = call_job(starts.breakaway).map_err(|error| End::Failed(format!("cannot make a job for {shown}: {error}")))?;
        let cannot_start = |error: String| End::Failed(format!("cannot start {shown}: {error}"));
        let launch = piped_launch(command, console_of(watch)).map_err(|error| cannot_start(error.to_string()))?;
        let (suspended, stdout, stderr, stdin) = launched(&launch, &job, starts.input.is_some()).map_err(|error| cannot_start(error.to_string()))?;
        let running = suspended.assign_and_resume(&job).map_err(|error| cannot_start(error.to_string()))?;
        let feeding = Arc::new(Feeding::default());
        // A put over a data channel is fed by its channel, whose thread says when the archive's last byte is written:
        // the feeder of its head counts its bytes, but its close of standard input after the head is no end of the put.
        let finishes = starts.put.is_none();
        let feeder = stdin
            .zip(starts.input)
            .map(|(stdin, input)| fed(stdin, input, (Arc::clone(&feeding), finishes)));
        // Only the run call carries the run's nonce.
        let run_call = starts.nonce.is_some();
        let shared = Arc::new(Shared::cut_from(self.cut_from_line.filter(|_| run_call)));
        // `--test-remote-interrupt-at kill-tag`: the console interrupt raised as the run call hears the box's kill tag.
        held(&shared.heard).raise_at_kill = self.call.interrupt.filter(|_| run_call && self.raises_at("kill-tag"));
        let (done, readers) = mpsc::channel();
        let reading = Reading {
            echo,
            capped: echo != Echo::Console,
            lines: match (starts.nonce.as_deref(), starts.tag_nonce.as_deref()) {
                (Some(nonce), _) => Some(Arc::new(ProtocolLines::new(nonce, self.call.host()))),
                (None, Some(nonce)) => Some(Arc::new(ProtocolLines::tags(nonce))),
                (None, None) => None,
            },
            log_cap: self.log_cap,
        };
        let copied = starts.sink.is_some();
        let asked_channel = starts.channel.is_some() || starts.put.is_some();
        let raw = out_relayed(
            stdout,
            (starts.sink, starts.channel, starts.put),
            Reader::new(false, reading.clone(), out_log).past(self.polled.clone()),
            (&shared, &feeding),
            &done,
        );
        relayed(stderr, Reader::new(true, reading, err_log).past(self.polled.clone()), &shared, done);
        let watched = Watched {
            running: &running,
            job: &job,
            progress: &shared.progress,
            feeding: &feeding,
            readers: &readers,
            shown: &shown,
            hang: self.run_hang(run_call),
            pull: self.pull_watch(),
        };
        let raise = self.call.interrupt.filter(|_| starts.raise);
        let watching = watched.watch(watch, self.call.interrupt, raise);
        let mut dialled = None;
        if let Some(raw) = raw {
            // The call's end has come: the copy writes nothing more into an archive the fetch is about to remove, and a
            // data channel's thread, which no drain waits on, gets the whole drain to close its sink and socket, which
            // it does within a slice of the stop, before it is joined.
            shared.stop();
            let drained = watching.ended.as_ref().is_ok_and(|(ended, _)| ended.drained());
            let joined = if finishes {
                "the outputs call's raw copy"
            } else {
                "the put's data channel thread"
            };
            dialled = self.ended_raw((raw, joined), drained && !asked_channel);
        }
        // A channel asked for whose thread gave no end, as one that did not end within the drain, counts as failed.
        let dialled = asked_channel.then(|| dialled.unwrap_or(channel::Dialled::NotEnded));
        let cut = watching.ended.as_ref().ok().and_then(|(_, looks)| looks.received);
        self.kept_from_watch(&shared.progress, copied, run_call, cut);
        let watched = self.watched_out(watching);
        // Kept whatever the call's end, so a warm-up that fails after the marker counts its commands as run.
        self.marker_seen |= held(&shared.heard).started;
        // So is the run call's kill tag, so a call a Ctrl+C cut after it still ends as the box's kill.
        if run_call {
            self.run_kill_heard = held(&shared.heard).box_killed;
        }
        let (ended, looks) = watched?;
        if let Some(line) = &looks.unread {
            self.logged(line);
        }
        if let Some(why) = &looks.unsaid {
            self.problem.get_or_insert_with(|| why.clone());
        }
        if watch.byte_cap().is_some() && !matches!(ended, CallEnd::Exited(0)) {
            self.emptied(&job, &shown);
        }
        let heard = std::mem::take(&mut *held(&shared.heard));
        let called = self.call_result(called_of(ended, shared.progress.raised(), heard), feeder, &looks, copied);
        called.map(|called| Called { channel: dialled, ..called })
    }

    /// The watched call's result from what it came to, `ended`: a call that finished, its feeder's end checked when
    /// `feeder` fed it, with the bytes its job wrote and, for a call with a raw copy (`copied`), what that copy had
    /// received at a cut, as `looks` found; else why it failed, or the interrupt, its note said first.
    fn call_result(&mut self, ended: Result<Called, Unfinished>, feeder: Option<Feeder>, looks: &Looks, copied: bool) -> Result<Called, End> {
        match ended {
            Ok(called) => {
                if let Some(feeder) = feeder {
                    self.fed_out(feeder, &called);
                }
                Ok(Called {
                    written: looks.written,
                    received: looks.received.filter(|_| copied),
                    ..called
                })
            }
            Err(Unfinished::Failed(why)) => Err(End::Failed(why)),
            Err(Unfinished::Interrupted(note)) => {
                // The interrupt stays the run's end, whose caller stops a command the call may have started.
                if let Some(note) = note {
                    self.say(format!("gate: {note}"));
                }
                Err(End::Interrupted)
            }
        }
    }

    /// Keeps what a watched call's `progress` says the attempt reads after it, once its raw copy has stopped: for a call
    /// with a raw copy (`copied`), the bytes it received and when the last of them came, or, for a call the watch cut,
    /// the bytes at the cut, `cut`, and the cut's moment, the figure the watchdog's line says; and for the run call
    /// (`run_call`), when the box's start marker came, once it did.
    fn kept_from_watch(&mut self, progress: &Progress, copied: bool, run_call: bool, cut: Option<Received>) {
        if copied {
            (self.pulled_bytes, self.pulled_last) = match cut {
                Some(Received { bytes, after }) => (bytes, Some(progress.begun + after)),
                None => (progress.received(), progress.last_received()),
            };
        }
        if run_call && let Some(started) = progress.started_at() {
            self.command_started = Some(started);
        }
    }

    /// How the watched call ended, as `watching` says, once the attempt has kept the run call's hang hint: the line said
    /// among its lines, or why it could not be said as its problem, and either way the hint as said, so the attempt never
    /// says it again; also when the watch itself failed after the hint was said.
    fn watched_out(&mut self, watching: Watching) -> Result<(CallEnd, Looks), End> {
        let Watching { ended, hinted } = watching;
        match hinted {
            Some(Ok(line)) => {
                self.hang_said = true;
                self.lines.push(line);
            }
            Some(Err(why)) => {
                self.hang_said = true;
                self.problem.get_or_insert(why);
            }
            None => {}
        }
        ended
    }

    /// Appends the gate's own `line` to the log alone and keeps it among the attempt's lines, so the log of a run here
    /// after a fallback, which starts without what the attempt wrote, says it again; the first failure to is kept.
    pub(super) fn logged_kept(&mut self, line: String) {
        self.logged(&line);
        self.lines.push(line);
    }

    /// Appends the gate's own `line` to the log and says it on stderr, or to the log alone for a drain poll; the first
    /// failure to is kept.
    pub(super) fn say(&mut self, line: String) {
        if self.polled.is_some() {
            self.logged(&line);
        } else if let Err(why) = super::say(self.call.log, &[&line], io::stderr().lock()) {
            self.problem.get_or_insert(why);
        }
        self.lines.push(line);
    }

    /// Ends every process of `job`, the job of the capped call `shown` that did not exit cleanly, and waits at most
    /// [`KILL_WAIT`] for them to be gone, so the files they hold open are let go before the sync-back removes what they
    /// left: a process that outlived the call's own exit is ended at once rather than waited for. Logs why it could
    /// not end them, or stopped waiting before they were gone.
    fn emptied(&mut self, job: &Job, shown: &str) {
        if let Err(error) = job.terminate(KILLED.cast_unsigned()) {
            self.logged(&format!("gate: cannot end {shown}: {error}"));
        }
        let deadline = Instant::now() + KILL_WAIT;
        loop {
            match job.accounting() {
                Ok(held) if held.active_processes == 0 => return,
                Ok(_) if Instant::now() >= deadline => {
                    self.logged(&format!("gate: the processes of {shown} did not end within {} s", KILL_WAIT.as_secs()));
                    return;
                }
                Ok(_) => thread::sleep(PAUSE_STEP),
                Err(error) => {
                    self.logged(&format!("gate: cannot read the processes of {shown}: {error}"));
                    return;
                }
            }
        }
    }

    /// Appends the gate's own `line` to the log alone, but one an earlier poll of a drain poll's wait logged; the first
    /// failure to is kept.
    pub(super) fn logged(&mut self, line: &str) {
        if !first_logged(self.polled.as_deref(), line) {
            return;
        }
        if let Err(why) = super::say(self.call.log, &[line], io::sink()) {
            self.problem.get_or_insert(why);
        }
    }

    /// The outcome of an attempt that ended at `end`; a line that could not be written fails the run.
    fn outcome(mut self, end: End) -> RemoteOutcome {
        let killed = matches!(end, End::Killed);
        let warm = self.warm_outcome(&end);
        let mut detail = None;
        let mut draining = None;
        let mut other_build = None;
        let (status, reason) = match end {
            End::Draining(drain) => {
                draining = Some(drain);
                (REFUSED, None)
            }
            End::NotRouted(line) => {
                detail = Some(line.strip_prefix(NOT_ROUTED).unwrap_or(&line).to_owned());
                self.say(line);
                (REFUSED, Some(FallbackReason::Client))
            }
            End::Status(status) => (status, None),
            End::Refused(reason) => (REFUSED, Some(reason)),
            End::PushFailed { promisor } => {
                detail = promisor.then(|| PROMISOR_HINT.to_owned());
                (REFUSED, Some(FallbackReason::Push))
            }
            End::OtherBuild(theirs) => {
                other_build = theirs;
                (REFUSED, Some(FallbackReason::Version))
            }
            // Only a run call carrying a `SentDigest` is refused so, and the one run again carries none.
            End::SentRefused => {
                self.say(format!("{FAILED_RUN}: the builder refused the PC's build of a run that sent none"));
                (FAILED, None)
            }
            End::Interrupted => (i64::from(CONTROL_C_EXIT.cast_signed()), None),
            End::Killed => (i64::from(KILLED), None),
            End::Lost(_) => (i64::from(SSH_FAILED), None),
            // A transfer's failure is turned into the run's end once the command's exit is known; one that is not
            // fails the run as any client failure does.
            End::Failed(why) | End::TransferFailed(why) => {
                self.say(format!("{FAILED_RUN}: {why}"));
                (FAILED, None)
            }
        };
        // A line that could not be written fails the run, unless the watchdog killed it: the kill stays the run's end.
        let (status, reason, killed, transfer_failed) = match (&self.problem, killed) {
            (Some(_), false) => (FAILED, None, false, false),
            _ => (status, reason, killed, self.transfer_failed),
        };
        let status = warm_status(status, warm.as_ref());
        let missing = if reason == Some(FallbackReason::Parity) {
            self.missing
        } else {
            Vec::new()
        };
        RemoteOutcome {
            status,
            reason,
            killed,
            lines: self.lines,
            detail: self.problem.or(detail),
            brought_back: self.brought_back,
            dropped_no_build: self.dropped_no_build,
            low_disk: self.low_disk,
            missing,
            split: self.split,
            adjusted: self.adjusted,
            peak_commit: self.peak_commit,
            box_killed: self.box_killed,
            pc_cut: self.pc_cut,
            transfer_failed,
            warm,
            raised: self.raised,
            draining,
            run_called: self.run_call_started,
            lost_mid_run: self.lost_mid_run,
            command_started: self.marker_seen,
            staged: self.staged,
            checked: self.checked,
            other_build,
        }
    }

    /// How a warm-up that ended at `end` ended: as its run call was classed, or, its run call having ended it or never
    /// been made, as `end` is, after the start marker when a call said it; `None` for a call that is no warm-up.
    fn warm_outcome(&mut self, end: &End) -> Option<WarmEnd> {
        let Warmth::WarmUp { hash, .. } = self.call.warmth else {
            return None;
        };
        let started = self.marker_seen;
        Some(self.warm.take().unwrap_or_else(|| warm_end(hash, started, end, None)))
    }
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

/// How a call starts: whether its job lets a process in it start one outside it, which only the ssh of a transport
/// whose `gate box` runs on this machine needs; and whether the console interrupt is raised after its first output
/// byte; and what is fed on its standard input, `None` for none, as git's calls are; and the run's nonce its readers
/// match the box's start marker and refusal tags by, `None` for every call but the run call; the nonce of a preflight,
/// inputs or LFS call its readers match the box's refusal tags by, which makes it no run call; and the sink its
/// standard output is copied to raw, `None` for every call but the outputs call.
struct Starts {
    breakaway: bool,
    raise: bool,
    input: Option<Fed>,
    nonce: Option<Arc<str>>,
    tag_nonce: Option<Arc<str>>,
    sink: Option<RawSink>,
    /// The data channel the sink is filled from instead of the call's standard output, for an outputs call asking one.
    channel: Option<channel::Dial>,
    /// The data channel a put's archive is sent over instead of the call's standard input, for a put asking one.
    put: Option<PutDial>,
}

/// What makes one attempt of an archive call its request: given the data channel the attempt asks for, when it asks
/// one, a nonce new to the attempt, which its word carries and the box's refusal tags name, and the head fed on the
/// call's standard input.
pub(super) type Head<'h> = &'h dyn Fn(Option<&channel::Asked>) -> (String, Arc<str>);

/// Waits out `pause` in short steps, ending it when the console `interrupt` is raised.
fn paused(pause: Duration, interrupt: Option<Interrupt>) -> Result<(), End> {
    let deadline = Instant::now() + pause;
    loop {
        if interrupt.is_some_and(Interrupt::is_raised) {
            return Err(End::Interrupted);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        thread::sleep(left.min(PAUSE_STEP));
    }
}

/// A git failure as the attempt's end: an interrupt is the run's interrupt, any other a client failure.
fn git_end(error: GitError) -> End {
    match error {
        GitError::Interrupted => End::Interrupted,
        GitError::Failed(why) | GitError::OverCap(why) => End::Failed(why),
    }
}

/// How a run call that ended as `called`, its own lines at `output` among the attempt's, ends the run when neither a
/// kill nor an interrupt ended it: a lost connection when it exited 255; a refusal when its 75 comes with the box's
/// refusal tag and no start marker, its `sent` tag among them ([`End::SentRefused`]); else the command's own status
/// ([`command_status`]).
fn status_end(called: &Called, output: Range<usize>) -> End {
    if called.status == SSH_FAILED {
        return End::Lost(output);
    }
    let status = i64::from(called.status);
    match (called.refusal(), called.draining()) {
        (Some(reason), _) if status == REFUSED => End::Refused(reason),
        (None, Some(drain)) if status == REFUSED => End::Draining(drain),
        (None, None) if status == REFUSED && called.sent_refusal() => End::SentRefused,
        _ => End::Status(command_status(called)),
    }
}

/// The command's own status of a run call that ended as `called`: the whole code the box's status line said, read as a
/// local run reads an exit code, when its low byte is ssh's code, which keeps only that byte, and neither the PC cut the
/// call nor the box killed the command; else ssh's code, as from a box too old to say the line.
fn command_status(called: &Called) -> i64 {
    let ssh = u32::try_from(called.status).ok();
    match called.whole {
        Some(whole) if Some(whole & 0xFF) == ssh && called.cut.is_none() && called.box_killed.is_none() => i64::from(whole.cast_signed()),
        _ => i64::from(called.status),
    }
}

/// Why a warm-up the box ran to status 0 is still not warm.
const UNCONFIRMED: &str = "the box did not confirm the warm hash";

/// How the warm-up sent `hash` ended at `end`, its run call having said the start marker when `started`, its last
/// standard error line that is neither a heartbeat nor a protocol line being `last_error`: warm only on status 0 after
/// the marker with that line exactly `gate: remote warm {hash}`; deleted on an interrupt; else failed, refused for a
/// refusal or any end before the marker, as no command ran, and the commands' failure for any end after it.
fn warm_end(hash: &str, started: bool, end: &End, last_error: Option<&str>) -> WarmEnd {
    let failure = match end {
        End::Interrupted => return WarmEnd::Deleted,
        End::Status(0) if started && last_error == Some(warm_line(Some(hash)).as_str()) => return WarmEnd::Warm,
        End::Refused(_) | End::OtherBuild(_) | End::PushFailed { .. } | End::NotRouted(_) => WarmFailure::Refused,
        _ if started => WarmFailure::Commands,
        _ => WarmFailure::Refused,
    };
    WarmEnd::Failed {
        failure,
        reason: warm_reason(end, started),
    }
}

/// Why a warm-up that ended at `end`, after the start marker when `started`, failed: built from the end alone, never
/// from a line the builder or the commands said.
fn warm_reason(end: &End, started: bool) -> String {
    match end {
        End::Status(0) if started => UNCONFIRMED.to_owned(),
        End::Status(status) if started => format!("command stopped with status {status}"),
        End::Status(status) => format!("the builder ended the warm-up before its commands with status {status}"),
        End::Refused(reason) => format!("the builder refused: {}", reason.as_str()),
        End::OtherBuild(_) => format!("the builder refused: {}", FallbackReason::Version.as_str()),
        End::PushFailed { .. } => "the snapshot push failed".to_owned(),
        End::SentRefused => "the builder refused: sent".to_owned(),
        End::Draining(_) => "the builder refused: drain".to_owned(),
        End::Killed => "the warm-up was killed: it ran out of its budget or went silent".to_owned(),
        End::Lost(_) => "the connection to the builder was lost".to_owned(),
        End::NotRouted(_) => "the client could not send the warm-up".to_owned(),
        End::Failed(_) | End::TransferFailed(_) => "the client failed".to_owned(),
        End::Interrupted => "the warm-up was interrupted".to_owned(),
    }
}

/// The line refusing the builder `host`, of the system `os`, that has no copy of the user tool at `path`: a macOS
/// builder, which `gate push` gives no user tools, is told so; a Windows builder is told to run `gate push`.
fn missing_copy_line(host: &str, path: &str, os: BuilderOs) -> String {
    match os {
        BuilderOs::Macos => format!("gate: not routed: {host} is a macOS builder, which gets no user tools from gate push"),
        BuilderOs::Windows => format!("gate: not routed: {host} has no copy of {}; run gate push", escaped(path)),
    }
}

/// The line refusing a builder `host` whose version, `theirs`, is not `ours`; `None` when they are the same. A
/// builder that said no version runs one unknown; one that did is shown by its first 4 KiB, escaped.
fn version_refusal(host: &str, theirs: Option<&str>, ours: &str) -> Option<String> {
    other_build(theirs, ours).map(|shown| format!("gate: not routed: {host} runs gate {shown}, this PC {ours}; run gate push"))
}

/// The line refusing a builder `host` whose box refused its install in the call `called`: one that exited 1 having
/// said [`INSTALL_UNTRUSTED`] before any start marker ([`install_refusal`]); `None` for any other call, and for one
/// past the start marker, which a command's own output may have said.
fn install_refused(host: &str, called: &Called) -> Option<String> {
    if called.started {
        return None;
    }
    install_refusal(host, called.status, called.lines.iter().chain(&called.last_error).map(String::as_str))
}

/// What the PC's check of a builder's work volume found: a write to the work volume that has not returned, a volume
/// that answered a write, or no evidence either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Volume {
    Stuck,
    Answers,
    Unknown,
}

/// What the volume check's call `called` said, read from its lines whatever its cut or status: a line equal to
/// [`gate_wire::VOLUME_STUCK`] is a stuck write, and a line starting with [`gate_wire::VOLUME_ANSWERS`] an answer;
/// anything else is no evidence.
fn volume_said(called: &Called) -> Volume {
    if called.lines.iter().any(|line| line == VOLUME_STUCK) {
        Volume::Stuck
    } else if called.lines.iter().any(|line| line.starts_with(VOLUME_ANSWERS)) {
        Volume::Answers
    } else {
        Volume::Unknown
    }
}

/// The line naming `host` as what a run call or an outputs fetch cut for a stall was stuck on, its work volume not
/// answering a write.
fn builder_stuck_line(host: &str) -> String {
    format!("gate: {host} answers, but its work volume has not answered a write for 20 s: the builder is stuck, not the command")
}

/// The line saying the call `what`, a preflight or a push, to `host` was cut at `cut`, worded with what the volume
/// check found, `volume`: a stuck volume names the builder wedged, an answering one is added to the unreachable line,
/// and no evidence leaves the line as it was.
fn volume_line(host: &str, what: &str, cut: Cut, volume: Volume) -> String {
    match volume {
        Volume::Stuck => format!(
            "gate: remote {host} wedged: {} and a write to its work volume has not returned",
            cut.reason(what)
        ),
        Volume::Answers => format!("gate: remote {host} unreachable: {}; its work volume answers", cut.reason(what)),
        Volume::Unknown => format!("gate: remote {host} unreachable: {}", cut.reason(what)),
    }
}

/// How the preflight call `called` to the builder `host` under `root` ends the attempt, a kill ruled out first by its
/// caller: the drain's refusal, read before anything else the box said, its version line included; then a refusal
/// tag with the refusal's status, `full` a builder whose own slots are all held; then a refusal of its install or work
/// root; then the ends [`preflight_status_ended`] gives for its status (a failed connection, a builder with no
/// `gate box`, or another failure line); and then the version compare, a builder that stated another version refused,
/// which also reads a status 75 with an unreadable refusal tag of another build. `Ok` for a preflight that passed.
fn preflight_ended(host: &str, root: &str, called: &Called) -> Result<(), (Option<String>, End)> {
    if let Some(drain) = called.draining() {
        return Err((None, End::Draining(drain)));
    }
    // A refusal tag, read as the run call reads one: the box said its own line after it.
    if let Some(reason) = called.refusal()
        && i64::from(called.status) == REFUSED
    {
        return Err((None, End::Refused(reason)));
    }
    if let Some((line, reason)) = preflight_refusal(host, called) {
        return Err((Some(line), End::Refused(reason)));
    }
    if let Some(ended) = preflight_status_ended(host, root, called) {
        return Err(ended);
    }
    // The builder's whole text must be this build's, so another build of the same package version is refused too.
    let theirs = their_version(&called.lines);
    match version_refusal(host, theirs, &build_version()) {
        Some(line) => Err((Some(line), End::OtherBuild(theirs.map(str::to_owned)))),
        None => Ok(()),
    }
}

/// The end the preflight call `called` to the builder `host` under `root` takes for its status alone: a failed
/// connection, a builder with no `gate box`, or any other status with its failure line; `None` for a status 0, and for
/// a status 75 with no refusal tag this build reads and a stated builder version other than this build's, which
/// [`preflight_ended`] reads as another build's refusal.
fn preflight_status_ended(host: &str, root: &str, called: &Called) -> Option<(Option<String>, End)> {
    match called.status {
        0 => None,
        SSH_FAILED => {
            let last = git::failure_text(&[called.last_error.as_deref().unwrap_or_default()]);
            let line = format!("gate: remote {host} unreachable: {last}");
            Some((Some(line), End::Refused(FallbackReason::Unreachable)))
        }
        status if no_box(status, &called.lines, called.last_error.as_deref()) => {
            let said = shell_said(status, called.last_error.as_deref());
            let line = format!("gate: not routed: {host} has no gate box that takes this run (preflight status {status}){said}");
            Some((Some(line), End::Refused(FallbackReason::Version)))
        }
        // Status 75 with no refusal this build reads and a stated version other than this build's, newer or older:
        // the version compare reads it as another build's refusal.
        _ if unreadable_refusal_for_other_build(called) => None,
        status => {
            let line = format!("gate: preparing {root} on {host} failed (status {status})");
            Some((Some(line), End::Status(i64::from(status))))
        }
    }
}

/// Whether the preflight call `called` ended with status 75 and no refusal tag this build reads, with a stated builder
/// version other than this build's, newer or older: another build's refusal, which the version compare reads.
fn unreadable_refusal_for_other_build(called: &Called) -> bool {
    i64::from(called.status) == REFUSED && called.refusal().is_none() && their_version(&called.lines).is_some_and(|theirs| theirs != build_version())
}

/// The line refusing a builder `host` whose box refused the preflight call `called`, and the reason the run falls back
/// for: its install, read first ([`install_refused`]), then its work root ([`root_refused`]); `None` for any other call.
fn preflight_refusal(host: &str, called: &Called) -> Option<(String, FallbackReason)> {
    install_refused(host, called)
        .map(|line| (line, FallbackReason::Install))
        .or_else(|| root_refused(host, called).map(|line| (line, FallbackReason::Root)))
}

/// The line refusing a builder `host` whose box refused its work root in the preflight call `called`: one that exited
/// [`super::ROOT_STATUS`] having said, before any start marker, that the root is not locked down ([`root_why`]),
/// which names the installer step that locks it, or that another process holds it open ([`root_busy_why`]), which
/// names none. `None` for any other call, and for an older box, which says neither.
fn root_refused(host: &str, called: &Called) -> Option<String> {
    if called.started {
        return None;
    }
    let said = || called.lines.iter().chain(&called.last_error).map(String::as_str);
    if let Some(why) = root_why(called.status, said()) {
        return Some(format!("gate: not routed: {host}'s work root is not locked down: {}", escaped(why)));
    }
    root_busy_why(called.status, said()).map(|why| format!("gate: not routed: {host}'s work root is busy: {}", escaped(why)))
}

/// [`install_refused`] for the run call, whose lines before the start marker relay the work folder's checkout, restore
/// and hooks: the plain line counts only as the call's one line, as the box says it when it refuses before reading the
/// run's request. Once it has read it, the box refuses for its install with the run's `install` refusal tag instead.
fn run_install_refused(host: &str, called: &Called) -> Option<String> {
    if called.lines.len() != 1 {
        return None;
    }
    install_refused(host, called)
}

/// The line refusing a builder `host` whose box refused its install: its call exited [`INSTALL_STATUS`] with one of
/// `said`, the lines it wrote, starting [`INSTALL_UNTRUSTED`] ([`install_why`]); `None` for any other call. The box's
/// why is shown escaped.
fn install_refusal<'a>(host: &str, status: i32, said: impl IntoIterator<Item = &'a str>) -> Option<String> {
    Some(install_refusal_line(host, install_why(status, said)?))
}

/// The line refusing a builder `host` whose gate install is not trusted, for `why`; the line the preflight's plain
/// refusal and the run call's `install` tag both end in ([`install_refusal`], [`install_tag_refusal`]).
fn install_refusal_line(host: &str, why: &str) -> String {
    format!(
        "gate: not routed: {host}'s gate is not installed where only administrators can change it ({}); run gate check --builder",
        escaped(why)
    )
}

/// The line refusing a builder `host` whose run call was refused with the run's `install` tag: the box's
/// [`INSTALL_UNTRUSTED`] line said after the tag, shown escaped; `None` when the box said none. The call ends at 75, not
/// [`INSTALL_STATUS`], so [`install_refusal`] does not read it.
fn install_tag_refusal<'a>(host: &str, said: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let why = said.into_iter().find_map(|line| line.strip_prefix(INSTALL_UNTRUSTED))?;
    Some(install_refusal_line(host, git::first_bytes(why, git::FAILURE_BYTES)))
}

#[cfg(all(test, feature = "test-seams"))]
#[expect(clippy::expect_used, reason = "a test whose interrupt or transport cannot be made must fail loudly")]
mod tests;
