//! The detached PC prune sweep a routed run starts. `gate push` runs the sweep itself and starts none.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;

use gate_args::RunRequest;
use gate_state::v1;
use gate_win32::Interrupt;
use jiff::{SignedDuration, Timestamp};

use crate::nesting::Nesting;
use crate::worktree_record;

use super::{BuilderCall, Run};

impl Run<'_> {
    /// Starts the background prune sweep ([`start_prune_sweep`]) after a run whose builder call ended, unless a Ctrl+C
    /// came or the gate runs inside a box run. A run nested under another gate starts it only where its job allows
    /// breakaway.
    pub(super) fn sweep_after(&self) {
        let interrupted = self.host.interrupt.is_some_and(Interrupt::is_raised);
        if self.builder_call == BuilderCall::Ended && !interrupted && !matches!(self.nesting, Nesting::InBox) {
            start_prune_sweep(self.request, &self.root.path, self.nesting);
        }
    }
}

/// Whether a run under `nesting` may start the sweep, `refused` being whether its job refuses breakaway
/// ([`gate_win32::breakaway_refused`]). A run under no other gate may in any job. One nested under another gate
/// ([`Nesting::inside_a_gate`]) may only where its job allows breakaway: a sweep left in the outer gate's job would count
/// as that gate's progress and be ended by its kill.
fn job_lets_sweep(nesting: &Nesting, refused: io::Result<bool>) -> bool {
    !nesting.inside_a_gate() || refused.is_ok_and(|refused| !refused)
}

/// How long a background prune sweep's stamp stands before a routed run starts the next sweep.
const PRUNE_SWEEP_EVERY: SignedDuration = SignedDuration::from_hours(6);
/// How far in the future a sweep stamp may be, for a clock set back a little, before it counts as stale.
const PRUNE_SWEEP_SKEW: SignedDuration = SignedDuration::from_mins(5);
/// The variable that names the state root, which the background sweep is given the run's in.
const STATE_DIR_VARIABLE: &str = "GATE_STATE_DIR";
/// The most bytes a sweep stamp is read to.
const PRUNE_SWEEP_STAMP_CAP: usize = 4096;

/// Starts the background prune sweep, `gate prune --builders --quiet` detached from this run, when its stamp under the
/// state root `state` is missing, unreadable, six hours old or more, or more than five minutes in the future: the stamp
/// is written first, and removed again when the sweep cannot be started. Where this process's job refuses breakaway, a
/// run under no other gate starts the sweep inside that job, so it ends if the job ends its processes, its stamp
/// standing all the same; a run nested under another gate starts none and leaves the stamp alone, for the next run that
/// is not nested ([`job_lets_sweep`]). Whatever fails is dropped unsaid: the sweep never changes the run's status or
/// output.
pub(super) fn start_prune_sweep(request: &RunRequest, state: &Path, nesting: &Nesting) {
    if !prune_sweep_on(request) || !job_lets_sweep(nesting, gate_win32::breakaway_refused()) {
        return;
    }
    let stamp = v1::prune_sweep_stamp_path(state);
    let now = Timestamp::now();
    if !prune_sweep_due(&stamp, now) || v1::write_prune_sweep_stamp(&stamp, &v1::PruneSweepStamp { at: now }).is_err() {
        return;
    }
    if prune_sweep_started(request, state).is_err() {
        // A stamp left would hold the next sweep back six hours for one that never ran; one that cannot be removed
        // leaves nothing more to do.
        let _ = fs::remove_file(&stamp);
    }
}

/// Whether the background sweep is due at `now` by the stamp at `path`: when it cannot be read as a stamp, or its `at`
/// is [`PRUNE_SWEEP_EVERY`] or more before `now` or more than [`PRUNE_SWEEP_SKEW`] after it.
fn prune_sweep_due(path: &Path, now: Timestamp) -> bool {
    let read = worktree_record::read_regular_within(path, PRUNE_SWEEP_STAMP_CAP)
        .ok()
        .and_then(|bytes| v1::prune_sweep_stamp(&bytes).ok());
    let Some(stamp) = read else {
        return true;
    };
    let age = now.duration_since(stamp.at);
    age >= PRUNE_SWEEP_EVERY || age < -PRUNE_SWEEP_SKEW
}

/// Starts this gate's own exe as `prune --builders --quiet` detached ([`gate_win32::start_detached`]), with this
/// process's environment and `GATE_STATE_DIR` set to `state`, in `state`, its output replacing the sweep log there;
/// its pid, or why it was not started.
fn prune_sweep_started(request: &RunRequest, state: &Path) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let output = fs::File::create(v1::prune_sweep_log_path(state)).map_err(|error| error.to_string())?;
    let mut args: Vec<OsString> = ["prune", "--builders", "--quiet"].map(OsString::from).to_vec();
    args.extend(prune_sweep_seams(request));
    let variables = std::env::vars_os()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(STATE_DIR_VARIABLE))
        .chain([(OsString::from(STATE_DIR_VARIABLE), state.as_os_str().to_owned())]);
    let block = gate_win32::EnvironmentBlock::new(variables).map_err(|error| error.to_string())?;
    gate_win32::start_detached(&exe, &args, &block, state, &output).map_err(|error| error.to_string())
}

/// Whether a routed run whose builder call ended starts the background sweep: in a gate built with the `test-seams`
/// feature, only when the run carries `--test-prune-sweep`.
#[cfg(feature = "test-seams")]
fn prune_sweep_on(request: &RunRequest) -> bool {
    request.test_seams.prune_sweep
}

/// Whether a routed run whose builder call ended starts the background sweep: always.
#[cfg(not(feature = "test-seams"))]
fn prune_sweep_on(_request: &RunRequest) -> bool {
    true
}

/// The run's remote transport seams, `--test-remote-transport` and `--test-remote-ssh`, as the sweep's own words.
#[cfg(feature = "test-seams")]
fn prune_sweep_seams(request: &RunRequest) -> Vec<OsString> {
    let mut words = Vec::new();
    if let Some(transport) = &request.test_seams.remote_transport {
        words.extend([OsString::from("--test-remote-transport"), OsString::from(transport)]);
    }
    if let Some(ssh) = &request.test_seams.remote_ssh {
        words.extend([OsString::from("--test-remote-ssh"), ssh.as_os_str().to_owned()]);
    }
    words
}

/// No seams: a gate built without the `test-seams` feature has none.
#[cfg(not(feature = "test-seams"))]
fn prune_sweep_seams(_request: &RunRequest) -> Vec<OsString> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use std::io;

    use gate_args::Slot;

    use super::job_lets_sweep;
    use crate::nesting::{Nesting, Parent};

    /// A parent gate holding `held`.
    fn parent(held: Slot) -> Parent {
        Parent {
            held,
            pid: 4242,
            start_ms: 1,
            marker: String::new(),
            unjudged: None,
            stand_in: false,
            commit: false,
        }
    }

    /// What `breakaway_refused` can say: allowed, refused and unreadable.
    fn answers() -> [io::Result<bool>; 3] {
        [Ok(false), Ok(true), Err(io::Error::other("the job cannot be read"))]
    }

    #[test]
    fn a_nested_run_may_sweep_only_where_its_job_allows_breakaway() {
        let nested = [
            Nesting::Covered(parent(Slot::Heavy)),
            Nesting::Refused(parent(Slot::Heavy)),
            Nesting::Under(parent(Slot::Light)),
            Nesting::Beside(parent(Slot::None)),
            Nesting::InBox,
        ];
        for nesting in nested {
            let may = answers().map(|refused| job_lets_sweep(&nesting, refused));
            assert_eq!(may, [true, false, false], "{nesting:?}");
        }
    }

    #[test]
    fn a_run_under_no_gate_may_sweep_in_any_job() {
        let marker = String::new();
        let alone = [
            Nesting::Own,
            Nesting::Malformed(marker.clone()),
            Nesting::Ended {
                marker: marker.clone(),
                pid: 4242,
            },
            Nesting::Unbound { marker, pid: 4242 },
        ];
        for nesting in alone {
            let may = answers().map(|refused| job_lets_sweep(&nesting, refused));
            assert_eq!(may, [true, true, true], "{nesting:?}");
        }
    }
}
