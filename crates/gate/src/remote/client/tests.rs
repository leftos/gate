//! The client's unit tests, by subject, and the fixtures they share.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use gate_args::TestSeams;
use gate_router::{BuilderOs, DROPPED_NO_BUILD_LINE, SendPlan, escaped};
use gate_state::v1::{self, WarmFailure};
use gate_state::{FallbackReason, StateRoot};
use gate_win32::{Interrupt, PipedConsole};
use gate_wire::slots::{BoxSlots, Claim, HoldClaim, Holder};
use gate_wire::stamp::{self, Tag};
use gate_wire::{
    ROOT_UNSAFE, VERSION_PREFIX, VOLUME_ANSWERS, VOLUME_STUCK, build_version, checkout_done_line, checkout_prefix, checkout_start_line, created_line,
    root_busy_line, root_unsafe_line,
};
use jiff::Timestamp;

use super::called::{CallEnd, Called, Echo, Received, Unfinished, called_of, channel_why};
use super::ends::{status_end, warm_end};
use super::feed::{Archived, Capped, Counted, Input, console_of, fed_with, feeder_writer};
use super::heard::{Heard, Opens, Progress, ProtocolLines, Raised, push_size, seconds};
use super::limits::{Limits, OneCall, Watch, stall_seam};
use super::locks::{KeyHold, call_command, found, hold_key, hold_key_waiting};
use super::phases::outputs_sent;
use super::preflight::{
    Volume, install_refusal, install_refused, install_tag_refusal, missing_copy_line, preflight_ended, preflight_refusal, root_refused,
    run_install_refused, version_refusal, volume_said,
};
use super::reader::{Reader, Reading, Shared, held, is_heartbeat, relay, relay_raw, relayed_raw};
use super::run_call::paused;
use super::said::{
    Loss, USAGE, Warm, after_loss, boot_time, box_slots_kept, cold_line, created_of, local_sdk_listing, new_work_tree, path_outside, reboot_pending,
    said_created, sdks_of, their_version, warm_of,
};
use super::tree::{CSPROJ_BYTES, CSPROJ_FILES, Entry, csproj_pins, entries_of, manifest_entry, small_blobs_of};
use super::watched::{HangPhase, Pull, Sending, Watching};
use super::{Attempt, Carried, End, Prepared, Push, Repo, RunEnd, RustClient, VOLUME_BOUND, lost_fetches};
use crate::boxside::WORK_ROOT_STEP;
use crate::boxside::outputs::OUTPUTS_BUDGET;
use crate::environment::Variables;
use crate::remote::channel;
use crate::remote::drain::Drain;
use crate::remote::git::{self, DOTNET_LIMIT, GIT_BOUNDS, Git, GitBounds, GitError, last_update};
use crate::remote::held::tests::{Pair, junction};
use crate::remote::inputs;
use crate::remote::launch::{DRAIN, KILLED};
use crate::remote::outputs;
use crate::remote::payload::{self, Location};
use crate::remote::retry::{GIT_SSH_FAILED, PRE_BANNER_RETRIES, SSH_FAILED};
use crate::remote::snapshot::Snapshot;
use crate::remote::toolchain::{Pin, Reported};
use crate::remote::transport::ssh::Ssh;
use crate::remote::transport::{Local, Profile, Transport};
use crate::remote::watchdog::{self, Cut, Kill, LINE_CAP, LOG_CAP};
use crate::remote::worktree_lock::tests::{held_elsewhere, lock_name};
use crate::remote::{
    BoxKill, CpuUsed, INSTALL_UNTRUSTED, Refusal, RemoteCall, RemoteClient, Sibling, Split, WarmEnd, Warmth, adjusted_line, busy_line, carried,
    cpu_line, install_untrusted_line, install_why, killed_line, peak_commit_line, refused_line, started_line, status_line,
};
use crate::run::CONTROL_C_EXIT;

mod copy;
mod ends;
mod lost;
mod pair;
mod preflight;
mod reading;
mod seams;
/// A run call's lines as a stamping box sends them: protocol lines matched as they came, and progress marked per
/// line, never for a process line.
mod stamped;
mod tree;
mod warm;

/// A state root no gate uses; no test here takes its key's lock.
static STATE: LazyLock<StateRoot> = LazyLock::new(|| StateRoot::new(r"C:\gate-client-tests", None));
/// A pause no test could wait out: one that ends, ends on the interrupt.
const LONG: Duration = Duration::from_secs(600);

/// The console interrupt, raised: it is never lowered, so every test here that reads it sees it raised.
fn raised() -> Interrupt {
    let interrupt = Interrupt::install().expect("the console handler is installed");
    interrupt.raise();
    interrupt
}

/// A call whose interrupt is raised, logging to `log`, which no test here writes.
fn call(log: &Path) -> RemoteCall<'_> {
    RemoteCall {
        commit_stage: false,
        critical: false,
        cross_build: None,
        builder: &crate::test_support::HOST,
        key: "app-1a2b3c4d",
        lane: None,
        session: "0123456789abcdef0123456789abcdef",
        root: r"C:\no-such-worktree",
        root_id: gate_router::FolderId { volume: 0, file: [0; 16] },
        leaf: "app",
        siblings: Vec::new(),
        repo: "app",
        subfolder: "",
        words: &[],
        outputs: &[],
        outputs_list: None,
        outputs_withheld: false,
        bins_withheld: false,
        given: &[],
        declared_no_outputs: false,
        pre_restore: None,
        failure_outputs: &[],
        dropped_no_build: false,
        send: None,
        desktop: None,
        inputs: &[],
        user_tools: &[],
        log,
        timeout: 60,
        usual: None,
        stall: 60,
        tail: 0,
        no_markers: false,
        bring_tracked: &[],
        lock: None,
        godot: None,
        env: &[],
        interrupt: Some(raised()),
        state: &STATE,
        state_dir: Path::new(r"C:\gate-client-tests-state"),
        spare_folders: &[],
        warmth: Warmth::Unasked,
    }
}

fn attempt<'c, 'a>(call: &'c RemoteCall<'a>, transport: &'c Local) -> Attempt<'c, 'a> {
    Attempt {
        call,
        transport,
        git: GIT_BOUNDS,
        lock_wait: git::TEST_HANG_GUARD,
        pause: LONG,
        transfer_pauses: [LONG; crate::remote::retry::TRANSFER_RETRIES],
        transfer_failed: false,
        limits: Limits::for_tests(),
        one_call: None,
        one_stall: None,
        interrupt_at: None,
        channel_fault: None,
        channel_send_buffer: None,
        local_sdks: None,
        dotnet_limit: DOTNET_LIMIT,
        fetch_cap: watchdog::FETCH_CAP,
        apply_cap: watchdog::APPLY_CAP,
        outputs_budget: OUTPUTS_BUDGET,
        log_cap: LOG_CAP,
        own_start_fails: false,
        hint_from_pull: false,
        tamper: None,
        park: None,
        inputs_budget: super::inputs::INPUTS_BUDGET,
        lfs_budget: gate_inputs::lfs::LFS_BUDGET,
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
        outputs_progress: super::OUTPUTS_PROGRESS,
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

/// The call of the routed pair run `run`, carrying `siblings` and logging to `log`, its interrupt not raised, so a
/// lock it waits for is waited out.
fn pair_call<'a>(run: &'a gate_router::RemoteRun, siblings: Vec<Sibling<'a>>, log: &'a Path) -> RemoteCall<'a> {
    RemoteCall {
        commit_stage: false,
        critical: false,
        root: &run.root,
        root_id: run.root_id,
        siblings,
        interrupt: None,
        ..call(log)
    }
}

/// A transport whose every call is made through a stand-in that does not exist, so a call made by mistake fails to
/// start rather than running anything.
fn nowhere() -> Local {
    Local::new(r"local:C:\builder", Some(Path::new(r"C:\gate-client-tests-no-such-folder\fake-ssh.exe"))).expect("a local transport")
}

/// The location of a run call no test makes.
fn location() -> Location {
    Location::under(
        &Profile::new("builder", BuilderOs::Windows, r"C:\builder"),
        "app",
        "app-1a2b3c4d",
        "0123456789ab",
    )
}

/// A call that ended with `status` and wrote `first_error`, its first and only line, on standard error.
fn ended_with(status: i32, first_error: &str) -> Called {
    Called {
        status,
        cut: None,
        problem: None,
        output_seen: false,
        first_error: Some(first_error.to_owned()),
        last_error: Some(first_error.to_owned()),
        lines: vec![first_error.to_owned()],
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

/// What a call's progress holds as its last byte's time once a test unmarked it: no mark leaves it so.
const UNMARKED: u64 = u64::MAX;

/// A stream that gives the chunks `left`, one a read, then its end; before each read it notes whether the call's progress was
/// marked since the read before and whether the call counts as having written on standard output, then unmarks it.
struct Chunks<'s> {
    left: VecDeque<Vec<u8>>,
    shared: &'s Shared,
    seen: Vec<(bool, bool)>,
}

impl Read for Chunks<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let marked = self.shared.progress.last_byte.load(Ordering::Relaxed) != UNMARKED;
        self.seen.push((marked, held(&self.shared.heard).output_seen));
        self.shared.progress.last_byte.store(UNMARKED, Ordering::Relaxed);
        let Some(chunk) = self.left.pop_front() else {
            return Ok(0);
        };
        buffer.get_mut(..chunk.len()).expect("one chunk fits one read").copy_from_slice(&chunk);
        Ok(chunk.len())
    }
}

/// Whether the attempt said it stopped, or tried to stop, the command.
fn stopped(attempt: &Attempt<'_, '_>) -> bool {
    attempt.lines.iter().any(|line| line.starts_with("gate: stopping the command on builder"))
}

/// The line of an outputs call cut for the archive it passed, at the cap a 256 KiB budget gives.
const CAPPED_LINE: &str = "gate: remote outputs not brought back: the archive passed 256.0 KiB";

/// An empty state folder of the test `name`'s own, which a cap hit writes its outputs cap record under.
fn fresh_state(name: &str) -> PathBuf {
    let folder = crate::test_support::temp_dir().join(format!("gate-client-state-{name}-{}", std::process::id()));
    if folder.exists() {
        fs::remove_dir_all(&folder).expect("a state folder left by an earlier run can be removed");
    }
    folder
}

/// The outputs cap record of the unit call's key under `state`.
fn capped_record(state: &Path) -> PathBuf {
    gate_state::v1::outputs_capped_path(state, None, "app-1a2b3c4d")
}

/// An outputs call cut for the archive it passed, judged for a passing run whose state folder is `state`: its end
/// and the lines it said.
fn cap_hit(state: &Path) -> (End, Vec<String>) {
    let log = unwritten_log();
    let mut call = call(&log);
    // No interrupt is raised: this cut is judged by the cap record, unlike the failed fetch a Ctrl+C ends.
    call.interrupt = None;
    call.state_dir = state;
    let transport = nowhere();
    let mut attempt = attempt(&call, &transport);
    let archive = outputs::Archive::new(
        Path::new(r"C:\gate-client-tests-no-such-folder"),
        PathBuf::from(r"C:\gate-client-tests-no-such-folder\app.tar.zst"),
    );
    let mut cut = ended_with(0, "");
    cut.cut = Some(Cut::ArchiveTooBig(262_144));
    let end = outputs::judged(&mut attempt, (&archive, outputs::Bringing::Outputs), (&cut, false), End::Status(0), false);
    (end, std::mem::take(&mut attempt.lines))
}

/// A worktree folder of the test `name`'s own, made empty, holding the output `bin/a.txt` when `held`.
fn outputs_worktree(name: &str, held: bool) -> PathBuf {
    let folder = crate::test_support::temp_dir().join(format!("gate-client-worktree-{name}-{}", std::process::id()));
    if folder.exists() {
        fs::remove_dir_all(&folder).expect("a worktree left by an earlier run can be removed");
    }
    fs::create_dir_all(folder.join("bin")).expect("the worktree can be made");
    if held {
        fs::write(folder.join("bin").join("a.txt"), "pc").expect("the output can be written");
    }
    folder
}

/// An outputs step as [`brought_back_after`] ends it: the worktree its manifest is built from, whether the run has
/// output globs, the run call's status and the one the sync-back left, what the box said it packed, whether it said
/// it skipped outputs for names and that the cross build brought nothing back, and whether the call sent one.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent fact of the step a case sets by name; no two form a state machine"
)]
struct Step<'s> {
    root: &'s Path,
    globs: bool,
    status: i64,
    synced: i64,
    brought: Option<outputs::Brought>,
    names_skipped: bool,
    cross_not_brought_back: bool,
    crossed: bool,
    bins_withheld: bool,
}

/// The outputs step of a passing run with output globs in `root` that sent no cross build, the box having said it
/// packed `brought` and, when `names_skipped`, that it skipped outputs for names.
fn passed(root: &Path, brought: Option<outputs::Brought>, names_skipped: bool) -> Step<'_> {
    Step {
        root,
        globs: true,
        status: 0,
        synced: 0,
        brought,
        names_skipped,
        cross_not_brought_back: false,
        crossed: false,
        bins_withheld: false,
    }
}

/// The end of an attempt's outputs step that ended as `step` says, whether its outputs are brought back, and the
/// lines the attempt said, through a transport whose every call fails to start, the state in a fresh folder of the
/// test `name`'s own; the call sends a cross build when `step.crossed`.
fn said_after(name: &str, step: &Step<'_>) -> (End, Option<bool>, Vec<String>) {
    let state = fresh_state(name);
    let log = unwritten_log();
    let globs = ["**/bin/**".to_owned()];
    let cross = gate_router::CrossBuild {
        rid: "win-x64".to_owned(),
        words: vec!["dotnet".to_owned(), "build".to_owned()],
    };
    let mut call = call(&log);
    call.interrupt = None;
    call.root = step.root.to_str().expect("a test worktree's path is Unicode");
    call.state_dir = &state;
    call.outputs = if step.globs { &globs[..] } else { &[] };
    call.cross_build = step.crossed.then_some(&cross);
    call.bins_withheld = step.bins_withheld;
    let transport = nowhere();
    let mut attempt = Attempt::for_tests(&call, &transport);
    // The attempt is past its snapshot, as one that reaches its outputs is, so a fetch is tried.
    attempt.snapshot_taken = Some(std::time::SystemTime::now());
    let sent = outputs::sent(&mut attempt).expect("no interrupt ends the manifest's build");
    let location = location();
    let ran = outputs::Ran {
        location: &location,
        nonce: "0123456789ab",
        status: step.status,
        names_skipped: step.names_skipped,
        cross_not_brought_back: step.cross_not_brought_back,
    };
    let synced = crate::remote::syncback::Synced {
        end: End::Status(step.synced),
        reason: None,
    };
    let end = outputs::ended(&mut attempt, &sent, &ran, synced, step.brought.as_ref());
    (end, attempt.brought_back, attempt.lines.clone())
}

/// The nonce of the run the protocol cases read.
const NONCE: &str = "0123456789abcdef0123456789abcdef";

/// The run call of the run whose nonce is [`NONCE`] that said `stdout` and `stderr` and exited 75, each stream read
/// as the run call reads it; with what its readers wrote to the log, which a line it passes on reaches as it reaches
/// the console.
fn run_call_said(stdout: &str, stderr: &str, test: &str) -> (Called, String) {
    run_call_ended(stdout, stderr, 75, test)
}

/// As [`run_call_said`], the call having exited `status`.
fn run_call_ended(stdout: &str, stderr: &str, status: i32, test: &str) -> (Called, String) {
    let log = crate::test_support::temp_dir().join(format!("gate-client-protocol-{}-{test}.log", std::process::id()));
    let shared = Shared::new();
    let reading = Reading {
        echo: Echo::LogOnly,
        capped: false,
        lines: Some(std::sync::Arc::new(ProtocolLines::new(NONCE, CHECKOUT_BUILDER))),
        log_cap: LOG_CAP,
    };
    let file = std::fs::File::create(&log).expect("the log can be made");
    let other = file.try_clone().expect("the log can be shared");
    relay(stdout.as_bytes(), Reader::new(false, reading.clone(), Some(other)), &shared);
    relay(stderr.as_bytes(), Reader::new(true, reading, Some(file)), &shared);
    let heard = std::mem::take(&mut *held(&shared.heard));
    let called = called_of(CallEnd::Exited(status), Raised::default(), heard).expect("a call that ended");
    let said = crate::remote::log_texts(&log);
    std::fs::remove_file(&log).expect("the log can be removed");
    (called, said)
}

/// The builder name the run call [`run_call_said`] reads gives the PC's checkout lines.
const CHECKOUT_BUILDER: &str = "box";

fn unwritten_log() -> std::path::PathBuf {
    crate::test_support::temp_dir().join("gate-client-tests-no-such-folder").join("out.log")
}

fn lines(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

fn failed(failure: WarmFailure, reason: &str) -> WarmEnd {
    WarmEnd::Failed {
        failure,
        reason: reason.to_owned(),
    }
}

/// A run call's end `end`, the box having said the start marker when `started`, its last error line `last_error`.
fn ran(end: End, started: bool, last_error: Option<String>) -> RunEnd {
    RunEnd {
        end,
        outputs: None,
        back_commits: None,
        back_commit_none: false,
        names_skipped: false,
        cross_not_brought_back: false,
        started,
        last_error,
    }
}

fn entry(mode: &str, kind: &str, path: &str) -> Entry {
    Entry {
        mode: mode.to_owned(),
        kind: kind.to_owned(),
        oid: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        size: None,
        path: path.to_owned(),
    }
}

const BOOTED: &str = "2026-10-10T08:00:00.0000000Z";

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// A snapshot of [`COMMIT`] with no bridge, and no history refs.
fn snapshot() -> Snapshot {
    Snapshot {
        commit: COMMIT.to_owned(),
        bridge: None,
        objects: PathBuf::from(r"C:\app\.git\objects"),
        head: None,
        base: None,
    }
}

#[test]
fn a_setup_call_the_client_cut_says_so_and_a_lost_connection_does_not() {
    let log = fresh_state("setup-cut").join("out.log");
    let (call, transport) = (call(&log), nowhere());
    let mut called = ended_with(1, "gone");
    called.cut = Some(Cut::Watchdog(Kill::Backstop));
    let mut cut = attempt(&call, &transport);
    let end = cut.not_started_if_killed("the push", &called).expect_err("the cut ends the attempt");
    assert!(cut.outcome(end).setup_cut);

    let mut lost = attempt(&call, &transport);
    assert!(lost.not_started_if_killed("the push", &ended_with(255, "gone")).is_ok());
    assert!(!lost.outcome(End::Refused(FallbackReason::Unreachable)).setup_cut);
}
