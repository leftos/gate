//! `gate-box box run`: the request read and checked as the Windows box reads it, what this builder does not build
//! refused so the PC runs the command itself, the work root checked, the work lock taken, the subfolder placed, the work
//! folder laid out, the inputs the PC sent checked and the payload's snapshot checked out; then the command run, the tree it left synced back
//! and, after a passing command, its outputs packed for the PC to fetch ([`run`]). Each line is said as the Windows box says it, byte for
//! byte.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gate_args::BoxSeams;
use gate_wire::load::WINDOW;
use gate_wire::slots::CRITICAL_LIMIT;
use gate_wire::{BACK_COMMITS_FAILED, PathForm, Payload, Refusal, bare_stem, refused_line};

use crate::command::Sampler;
use crate::console::{GAT, LineSink, Output, Stamp, Stream};
use crate::git::{CLOSED_STATUS, Failed};
use crate::heartbeat::Periods;
use crate::lines::FAILED_STATUS;
use crate::outputs;
use crate::process;
use crate::run_lock;

mod asked;
mod brought_back;
mod checkout;
mod commanded;
mod layout;
mod readying;
mod temp;

pub use asked::{REFUSED_STATUS, Repo, Request, RunLockAsked};
pub(crate) use asked::{Unbuilt, layout_repos};
pub use brought_back::RunOutputs;
pub(crate) use checkout::{back_ref_cleared, names_lfs};
use commanded::run_reading;
pub(crate) use layout::{
    NotLaidOut, earlier_group_cleared, group_record, layout_checked, lock_untaken, marker_text, run_stopped, stop_marked, stop_marker, swept,
    trees_laid_out,
};
pub(crate) use readying::{Laying, Unready, run_git};
pub use readying::{LoginShell, Ready};
pub use temp::RunTemp;

/// How a run's watches look and where its ceiling reads the machine's load from: the defaults, or the test seams'.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watches {
    /// How often the heartbeat looks and the ceiling samples.
    pub periods: Periods,
    /// Where the ceiling reads the machine's load from.
    pub sampler: Sampler,
    /// The bytes the output folder's archives are trimmed to after a pack ([`outputs::trim`]).
    pub budget: u64,
    /// The drain's clock the run is admitted by.
    pub drain: DrainSeams,
    /// How long a critical run may hold the builder: [`CRITICAL_LIMIT`], or `--test-box-critical-limit-ms`.
    pub critical_limit: Duration,
    /// How long each load window of a critical run measures: [`WINDOW`], or `--test-box-load-window-ms`.
    pub load_window: Duration,
    /// When the run verb started, taken as its watches are read ([`started_at`]). The pack after a kill measures the
    /// PC's backstop from it ([`pack_after_kill`](brought_back::pack_after_kill)).
    pub started: Instant,
    /// `--test-box-pack-delay-ms`: how long a pack waits between making its archive and its first byte, standing in
    /// for a slow pack ([`outputs::bring_back`]).
    pub pack_delay: Option<Duration>,
    /// `--test-box-park-outputs`: the path a run parks on right after its command ends, before its back commit and
    /// every pack decision ([`parked`](commanded::parked)).
    pub park_outputs: Option<PathBuf>,
    /// `--test-box-park-pack`: the path a passing run parks on just before its pack, after its cross build
    /// ([`parked`](commanded::parked)).
    pub park_pack: Option<PathBuf>,
    /// `--test-box-lock-wait-ms`: how long a run waits for the work folder's lock, in place of its 60 s, for its
    /// `--lock`, in place of its `RunLockWait`, and for the tool restore's lock, in place of
    /// [`tools::RESTORE_LOCK_WAIT`](crate::tools::RESTORE_LOCK_WAIT).
    pub lock_wait: Option<Duration>,
    /// The path a run's own pack parks on once its archive is written, before its trim ([`brought_back`](fn@brought_back), [`parked`](commanded::parked)):
    /// a unit test's, set by no flag; `None` from [`Watches::of`]. Only in a build with the test seams.
    #[cfg(feature = "test-seams")]
    pub park_trim: Option<PathBuf>,
}

/// When the run verb started, taken as it starts: shifted by `--test-box-start-shift-ms` when `seams` give it, earlier
/// for a positive shift and later for a negative one; a shift the clock cannot take, which the seam's parse refuses,
/// leaves the start as taken.
fn started_at(seams: &BoxSeams) -> Instant {
    let now = Instant::now();
    seams
        .start_shift_ms
        .and_then(|shift| {
            let by = Duration::from_millis(shift.unsigned_abs());
            if shift >= 0 { now.checked_sub(by) } else { now.checked_add(by) }
        })
        .unwrap_or(now)
}

/// What the drain's clock reads of the test seams: `--test-box-now`, `--test-box-drain-lease-ms`,
/// `--test-box-drain-lapse-ms` and `--test-box-drain-lock-ms`, each `None` for its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrainSeams {
    /// The Unix second the drain judges at.
    pub now: Option<u64>,
    /// The lease of a ticket and a session, in milliseconds.
    pub lease_ms: Option<u64>,
    /// The lapse of a barrier, in milliseconds.
    pub lapse_ms: Option<u64>,
    /// How long the run waits for a drain lock another call holds, in milliseconds.
    pub lock_ms: Option<u64>,
}

impl DrainSeams {
    /// The drain's seams of `seams`.
    #[must_use]
    pub fn of(seams: &BoxSeams) -> DrainSeams {
        DrainSeams {
            now: seams.now,
            lease_ms: seams.drain_lease_ms,
            lapse_ms: seams.drain_lapse_ms,
            lock_ms: seams.drain_lock_ms,
        }
    }

    /// The seams the drain reads, every other one its default.
    fn seams(self) -> BoxSeams {
        BoxSeams {
            now: self.now,
            drain_lease_ms: self.lease_ms,
            drain_lapse_ms: self.lapse_ms,
            drain_lock_ms: self.lock_ms,
            ..BoxSeams::default()
        }
    }
}

impl Watches {
    /// The watches `seams` ask for: `--test-heartbeat-ms` and `--test-box-sample-ms` over [`Periods::default`];
    /// `--test-box-sampler-fail`, else `--test-box-free-percent`, over [`Sampler::Machine`], and
    /// `--test-outputs-budget-bytes` over [`outputs::OUTPUTS_BUDGET`] ([`outputs::budget`]), and the drain's clock
    /// ([`DrainSeams::of`]), as the Windows box reads them. All defaults in a box built without the `test-seams` feature.
    #[must_use]
    pub fn of(seams: &BoxSeams) -> Watches {
        let defaults = Periods::default();
        let periods = Periods {
            heartbeat: seams.heartbeat_ms.map_or(defaults.heartbeat, Duration::from_millis),
            sample: seams.sample_ms.map_or(defaults.sample, Duration::from_millis),
        };
        let sampler = match (seams.sampler_fail, seams.free_percent) {
            (true, _) => Sampler::Failing,
            (false, Some(percent)) => Sampler::FreePercent(percent),
            (false, None) => Sampler::Machine,
        };
        Watches {
            load_window: seams.load_window_ms.map_or(WINDOW, Duration::from_millis),
            periods,
            sampler,
            budget: outputs::budget(seams),
            drain: DrainSeams::of(seams),
            critical_limit: seams.critical_limit_ms.map_or(CRITICAL_LIMIT, Duration::from_millis),
            started: started_at(seams),
            pack_delay: seams.pack_delay_ms.map(Duration::from_millis),
            park_outputs: seams.park_outputs.clone(),
            park_pack: seams.park_pack.clone(),
            lock_wait: seams.lock_wait_ms.map(Duration::from_millis),
            #[cfg(feature = "test-seams")]
            park_trim: None,
        }
    }
}

/// Runs `payload`'s run, saying its lines through `output`, watched as `watches` says; the status the box exits with.
///
/// The login shell's `PATH` is read once, by [`prepared`](readying::prepared) ([`process::login_shell`]); the git steps and the command run
/// along it ([`run_along`]), and a Godot run finds its install under the login shell's `GATE_GODOT_ROOT`.
pub fn run<S: LineSink + 'static>(payload: &Payload, output: &Arc<Output<S>>, watches: &Watches) -> u8 {
    run_along(payload, output, watches, process::login_shell)
}

/// [`run`], the login shell's `PATH` read from `login` and the PC's outputs manifest from stdin ([`run_reading`]).
fn run_along<S: LineSink + 'static>(payload: &Payload, output: &Arc<Output<S>>, watches: &Watches, login: LoginShell) -> u8 {
    run_reading(payload, output, watches, login, &mut io::stdin().lock())
}

/// The run lock of the run `ready` when it asks for one ([`run_lock::held`]): waited for within its
/// `RunLockWait`, or `watches`' seam in its place, beating itself every heartbeat period when its pump did not start,
/// its holder record naming its job, work folder, repo and PC. `Ok(None)` for a run with no lock. Else the status the
/// run ends on before its command, nothing started: a client gone closed, as a client gone before its command; a lock
/// still held past the wait refused `lock` ([`run_lock::ran_out_line`]); a lock folder or file that could not be used
/// failed as a slots folder that could not be ([`run_lock::failed_line`]), its back commits never made.
fn run_lock_held<S: LineSink + 'static>(ready: &Ready<'_>, output: &Arc<Output<S>>, watches: &Watches) -> Result<Option<run_lock::RunLock>, u8> {
    let request = &ready.request;
    let Some(RunLockAsked { name, wait, repo, pc }) = request.run_lock else {
        return Ok(None);
    };
    let total = watches.lock_wait.unwrap_or(Duration::from_secs(wait));
    let asked = run_lock::Asked {
        name,
        root: Path::new(&request.root),
        own: run_lock::HolderRecord {
            job: request.job.to_owned(),
            work: request.work.to_owned(),
            repo: repo.to_owned(),
            pc: pc.to_owned(),
            pid: std::process::id(),
            started_ms: 0,
        },
        live: run_lock::group_live,
    };
    match run_lock::held(&asked, output.as_ref(), lock_bound(ready.pump.is_some(), ready.periods, total)) {
        run_lock::Waited::Took(held) => Ok(Some(held)),
        run_lock::Waited::Gone => Err(back_commits_failed(output, request, CLOSED_STATUS)),
        run_lock::Waited::RanOut => Err(refused(output, request, Refusal::Lock, &run_lock::ran_out_line(name, total))),
        run_lock::Waited::Failed(why) => {
            let status = said(output, &[&run_lock::failed_line(name, &why)], FAILED_STATUS);
            Err(back_commits_failed(output, request, status))
        }
    }
}

/// The bound of a run's wait of `total` for its `--lock` or the tool restore's lock: beating itself every heartbeat
/// period of `periods` when its heartbeat pump did not start (`pumped` false), and leaving the beats to the pump when
/// it did.
fn lock_bound(pumped: bool, periods: Periods, total: Duration) -> run_lock::Bound {
    run_lock::Bound {
        total,
        beat: (!pumped).then_some(periods.heartbeat),
    }
}

/// On a pair run of `request`, says [`BACK_COMMITS_FAILED`] after the lines of a run that ends with `status` without
/// its back commits pushed, as the Windows box's `back_commits_failed` does, so the PC applies nothing and a back
/// commits line the command printed itself is no longer the last; `status`. A run of one repo says nothing more.
fn back_commits_failed<S: LineSink>(output: &Output<S>, request: &Request<'_>, status: u8) -> u8 {
    if request.siblings.is_empty() {
        return status;
    }
    said(output, &[BACK_COMMITS_FAILED], status)
}

/// Says `lines` on stderr together, stamped `gat`, unless the client is gone; `status`.
fn said<S: LineSink>(output: &Output<S>, lines: &[&str], status: u8) -> u8 {
    let lines: Vec<(Stamp, &str)> = lines.iter().map(|line| (GAT, *line)).collect();
    said_as(output, &lines, status)
}

/// Says `lines` on stderr together, each as its stamp says, unless the client is gone; `status`.
fn said_as<S: LineSink>(output: &Output<S>, lines: &[(Stamp, &str)], status: u8) -> u8 {
    // A client that has gone has no one left to tell, and the status still ends the ssh session; one still connected
    // but no longer reading would hold the write, and the output lock, for good.
    if output.client_gone() {
        return status;
    }
    let lines: Vec<(Stream, Stamp, &str)> = lines.iter().map(|(stamp, line)| (Stream::Err, *stamp, *line)).collect();
    let _ = output.say_together(&lines);
    status
}

/// Says the lines of `failed`; its status.
fn failure<S: LineSink>(output: &Output<S>, failed: &Failed) -> u8 {
    let lines: Vec<&str> = failed.lines.iter().map(String::as_str).collect();
    said(output, &lines, failed.status)
}

/// Refuses the run of `request` for `refusal`: its tag, then `line`, said together; [`REFUSED_STATUS`].
fn refused<S: LineSink>(output: &Output<S>, request: &Request<'_>, refusal: Refusal, line: &str) -> u8 {
    said_as(
        output,
        &[(Stamp::Bare, &refused_line(request.nonce, refusal)), (GAT, line)],
        REFUSED_STATUS,
    )
}

/// The name routing gives the repo of the bare repository `bare`: the stem of `<name>.git` ([`bare_stem`]), or the
/// bare repository's whole file name when it is not of that form.
pub(crate) fn repo_name(bare: &str) -> &str {
    let (folder, file) = bare.rsplit_once('/').unwrap_or(("", bare));
    bare_stem(bare, folder, PathForm::Unix).unwrap_or(file)
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test whose temp folder, repository or payload cannot be made must fail loudly"
)]
mod tests;
