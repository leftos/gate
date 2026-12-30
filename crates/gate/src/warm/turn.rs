//! A warm-up's turn: the cap of one warm-up at a time on this PC, waited for while it holds no work folder, then its
//! key's mutex, tried for a moment, and whether a run of the worktree used the folder while the warm-up was queued.
//!
//! A warm-up never waits long with the cap in hand, so no run keeps the other worktrees' warm-ups back, and never waits
//! for the cap with the key in hand, so it keeps no run of its own worktree back.

use std::fs::{self, File};
use std::thread;
use std::time::{Duration, Instant};

use gate_router::escaped;
use gate_state::v1;
use gate_win32::OwnedMutexGuard;

use super::{End, Ending, Held, Lock, Prepared, WarmUp, call_of, ceiling_of, refused, shown, take_lock};
use crate::console::Console;
use crate::remote::{KeyWait, RemoteCall, RemoteClient, Warmth};
use crate::worktree_record;

/// How long one slice of the cap's wait lasts, between two looks at the console interrupt.
const CAP_SLICE: Duration = Duration::from_millis(100);
/// How long a warm-up that holds the cap tries its key: long enough to ride out a holder that keeps it only for a
/// record's write.
const KEY_TRY: Duration = Duration::from_secs(2);
/// Why a warm-up that another warm-up kept from the cap past the wait did not start.
const CAP_BUSY: &str = "another warm-up held the warm-up cap past the wait";
/// What a warm-up says as it ends because a run of its worktree holds the key.
const KEY_HELD: &str = "gate: warm: another run of this worktree holds its work folder; this warm-up ends without warming";

/// Takes the turn of `warm_up` into `held`: the cap, waited for up to the file's ceiling, then its key's mutex, tried
/// for [`KEY_TRY`]; `--test-warm-wait-ms` replaces both bounds.
///
/// # Errors
///
/// How the warm-up ends: refused when the cap stays held or a lock cannot be taken, interrupted, or withdrawn when a run
/// of the worktree holds the key or has used the folder on the builder since the warm-up queued.
pub(super) fn take(warm_up: &WarmUp<'_, '_>, client: &dyn RemoteClient, held: &mut Held, console: &mut Console) -> Result<(), Ending> {
    let prepared = warm_up.prepared;
    let first = &prepared.first;
    let ceiling = ceiling_of(&first.file);
    let warmth = Warmth::WarmUp {
        commands: &first.commands,
        hash: &first.hash,
    };
    let call = call_of(prepared, warm_up.log, warm_up.interrupt, ceiling, warmth).map_err(|why| refused(&first.hash, why))?;
    let seamed = warm_up.seams.warm_wait_ms.map(Duration::from_millis);
    let listed = lists_builder(prepared);
    held.cap = Some(held_cap(warm_up, seamed.unwrap_or(Duration::from_secs(ceiling)), console)?);
    raise_when(warm_up, warm_up.seams.interrupt_before_key);
    held.key = held_key(client, &call, seamed.unwrap_or(KEY_TRY), &first.hash)?;
    if !listed && lists_builder(prepared) {
        let host = escaped(&prepared.target.builder.alias);
        return Err(skipped(format!(
            "gate: warm: another run of this worktree has used its work folder on {host} since; this warm-up ends without warming"
        )));
    }
    Ok(())
}

/// The ending of a warm-up that leaves the work folder to a run of its worktree, saying `line`.
fn skipped(line: String) -> Ending {
    Ending::Withdrawn(End::Running(line))
}

/// Whether the worktree record of the warm-up's key lists its builder: a run call of the worktree reached the builder.
fn lists_builder(prepared: &Prepared<'_>) -> bool {
    let target = &prepared.target;
    worktree_record::read_worktree_record(&v1::worktree_record_path(&prepared.root.path, &target.key))
        .is_some_and(|record| record.builders.contains(&target.builder.alias))
}

/// The key's mutex, tried for up to `wait`: the guard, `None` for a client that takes none; else the ending of a
/// warm-up of the file of `hash` that did not get it.
fn held_key(client: &dyn RemoteClient, call: &RemoteCall<'_>, wait: Duration, hash: &str) -> Result<Option<OwnedMutexGuard>, Ending> {
    match client.hold_key_waiting(call, wait) {
        Ok(KeyWait::Held(guard)) => Ok(guard),
        Ok(KeyWait::Busy) => Err(skipped(KEY_HELD.to_owned())),
        Ok(KeyWait::Interrupted) => Err(Ending::Interrupted),
        Err(line) => Err(refused(hash, line)),
    }
}

/// The cap of one warm-up at a time, waited for up to `wait` in slices of [`CAP_SLICE`], the interrupt looked at
/// between them: its lock file; else the ending of the warm-up that did not get it.
fn held_cap(warm_up: &WarmUp<'_, '_>, wait: Duration, console: &mut Console) -> Result<File, Ending> {
    let path = v1::warm_cap_lock_path(&warm_up.prepared.root.path);
    let hash = &warm_up.prepared.first.hash;
    let begun = Instant::now();
    let mut queued = false;
    loop {
        match take_lock(&path, Duration::ZERO) {
            Lock::Taken(file) => return Ok(file),
            Lock::Refused(why) => return Err(refused(hash, format!("cannot take {}: {why}", shown(&path)))),
            Lock::Held if !queued => {
                queued = true;
                queue_seams(warm_up, console);
            }
            Lock::Held => {}
        }
        if warm_up.interrupted() {
            return Err(Ending::Interrupted);
        }
        let left = wait.saturating_sub(begun.elapsed());
        if left.is_zero() {
            return Err(refused(hash, CAP_BUSY.to_owned()));
        }
        thread::sleep(left.min(CAP_SLICE));
    }
}

/// What the test seams do the first time the warm-up finds the cap held: the cap-reached file is written, and the
/// console interrupt raised.
fn queue_seams(warm_up: &WarmUp<'_, '_>, console: &mut Console) {
    if let Some(path) = warm_up.seams.warm_cap_reached.as_deref()
        && let Err(error) = fs::write(path, "")
    {
        console.err(&format!("gate: cannot write {}: {error}", path.display()));
    }
    raise_when(warm_up, warm_up.seams.interrupt_queued);
}

/// Raises the console interrupt when the test seam `asked` for it.
fn raise_when(warm_up: &WarmUp<'_, '_>, asked: bool) {
    if asked && let Some(interrupt) = warm_up.interrupt {
        interrupt.raise();
    }
}
