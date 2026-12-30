//! The stamp of the last background prune sweep a routed run started, as that run and `gate check` read it: how long it
//! stands, and when the next sweep is due.

use std::io;
use std::path::Path;

use gate_state::v1;
use jiff::{SignedDuration, Timestamp};

use crate::worktree_record;

/// How long a background prune sweep's stamp stands before a routed run starts the next sweep.
const PRUNE_SWEEP_EVERY: SignedDuration = SignedDuration::from_hours(6);
/// How far in the future a sweep stamp may be, for a clock set back a little, before it counts as unusable.
const PRUNE_SWEEP_SKEW: SignedDuration = SignedDuration::from_mins(5);
/// The most bytes a sweep stamp is read to.
const PRUNE_SWEEP_STAMP_CAP: usize = 4096;

/// What the sweep stamp says of the last background sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LastSweep {
    /// There is no stamp.
    Missing,
    /// It cannot be read as a stamp, or its time is more than [`PRUNE_SWEEP_SKEW`] ahead of now.
    Unusable,
    /// The last sweep was started at this time.
    Started(Timestamp),
}

impl LastSweep {
    /// Whether the next background sweep is due at `now`: always, but for a start under [`PRUNE_SWEEP_EVERY`] ago.
    pub(crate) fn due(self, now: Timestamp) -> bool {
        match self {
            LastSweep::Missing | LastSweep::Unusable => true,
            LastSweep::Started(at) => now.duration_since(at) >= PRUNE_SWEEP_EVERY,
        }
    }
}

/// What the sweep stamp at `path` says at `now`.
pub(crate) fn last_sweep(path: &Path, now: Timestamp) -> LastSweep {
    let bytes = match worktree_record::read_regular_within(path, PRUNE_SWEEP_STAMP_CAP) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return LastSweep::Missing,
        Err(_) => return LastSweep::Unusable,
    };
    match v1::prune_sweep_stamp(&bytes) {
        Ok(stamp) if now.duration_since(stamp.at) >= -PRUNE_SWEEP_SKEW => LastSweep::Started(stamp.at),
        _ => LastSweep::Unusable,
    }
}
