//! The locks a run takes on this PC, and the local transport it may go through.

use std::path::Path;
#[cfg(feature = "test-seams")]
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use gate_state::{KernelObject, StateRoot, key_hash};
use gate_win32::{AcquireError, Interrupt, NamedMutex, OwnedMutexGuard};

#[cfg(feature = "test-seams")]
use crate::environment::Variables;
use crate::remote::RemoteCall;
use crate::remote::git::NO_CURRENT_FOLDER;
#[cfg(feature = "test-seams")]
use crate::remote::transport::Local;
use crate::remote::transport::ssh::Ssh;
use crate::remote::transport::{Program, Transport};
#[cfg(feature = "test-seams")]
use crate::run::find_program;

/// The local transport `transport` names, its calls made through the stand-in `ssh` names when one is given; else the
/// line saying why the transport cannot be used, or why the stand-in cannot be found.
#[cfg(feature = "test-seams")]
pub(crate) fn local_transport(transport: &str, ssh: Option<&Path>) -> Result<Local, String> {
    // The transport's form is refused first, so `--test-remote-transport remote:x` reports the form and not a stand-in
    // it cannot find; the stand-in is then looked for, and the transport built with it.
    Local::new(transport, ssh)?;
    let stub = ssh.map(|word| stand_in(transport, word)).transpose()?;
    Local::new(transport, stub.as_deref())
}

/// The stand-in `--test-remote-ssh` names, resolved as the gate resolves its own programs: a name with a folder part
/// against the gate's working folder, a bare name along its `PATH` alone; else the line saying why it cannot be found.
#[cfg(feature = "test-seams")]
fn stand_in(transport: &str, word: &Path) -> Result<PathBuf, String> {
    let cannot = |why: String| format!("gate: cannot use the remote transport '{transport}': {why}");
    let folder = std::env::current_dir().map_err(|error| cannot(format!("cannot read the working directory: {error}")))?;
    let word = word.to_string_lossy();
    find_program(&word, &Variables::from_process(), &folder).map_err(|why| cannot(format!("cannot find --test-remote-ssh {word}: {why}")))
}

/// The lock of `call`'s work-folder key: a root-hashed kernel mutex taken without waiting, which a routed run holds from
/// before it takes a remote slot until its remote attempt ends. A lock its last holder left without releasing is taken.
/// Else `None` when another routed run holds it, or the line saying why it could not be opened or taken.
pub(crate) fn hold_key(call: &RemoteCall<'_>) -> Result<OwnedMutexGuard, Option<String>> {
    match hold_key_waiting(call, Duration::ZERO).map_err(Some)? {
        KeyHold::Held(held) => Ok(held),
        KeyHold::Busy | KeyHold::Interrupted => Err(None),
    }
}

/// How long one slice of [`hold_key_waiting`]'s wait lasts, between two looks at the console interrupt. A run that
/// waits in slices of its own ([`crate::run`]) takes each one as a call's whole wait.
pub(crate) const KEY_WAIT_SLICE: Duration = Duration::from_millis(100);

/// How a wait for a named mutex (the work-folder key's lock, the desktop queue) ended.
pub(crate) enum KeyHold {
    /// The lock is held.
    Held(OwnedMutexGuard),
    /// Another holder still had it at the end of the wait.
    Busy,
    /// The console interrupt was raised during the wait.
    Interrupted,
}

/// The lock of `call`'s work-folder key, the one [`hold_key`] takes, waited for up to `wait` in slices of
/// [`KEY_WAIT_SLICE`], the call's interrupt looked at between them; `Err` with the line saying why it could not be
/// opened or taken.
pub(crate) fn hold_key_waiting(call: &RemoteCall<'_>, wait: Duration) -> Result<KeyHold, String> {
    let name = call.state.object_name(KernelObject::Routed { hash: key_hash(call.key) });
    hold_mutex_waiting(&name, call.interrupt, wait)
}

/// How long a park of `--test-remote-park` waits for its file: a hang guard.
#[cfg(feature = "test-seams")]
pub(super) const PARK_HANG_GUARD: Duration = Duration::from_secs(600);

/// How long a take of a worktree's records lock ([`hold_records`]) waits for another holder, which holds it for the
/// milliseconds of one record's read and write.
const RECORDS_WAIT: Duration = Duration::from_secs(10);

/// The records lock of the worktree whose own work-folder key is `base`, under the state root `state`: the mutex every
/// read and rewrite of its built-here, Godot built-here, nothing-back and outputs-from records holds
/// ([`KernelObject::Records`]), waited for up to [`RECORDS_WAIT`], a Ctrl+C never ending the wait, so a record is never
/// left half rewritten. Nothing else is taken while it is held.
///
/// # Errors
///
/// The line saying the lock cannot be opened or taken, or was held past its wait.
pub(crate) fn hold_records(state: &StateRoot, base: &str) -> Result<OwnedMutexGuard, String> {
    let name = state.object_name(KernelObject::Records { hash: key_hash(base) });
    match hold_mutex_waiting(&name, None, RECORDS_WAIT)? {
        KeyHold::Held(held) => Ok(held),
        KeyHold::Busy | KeyHold::Interrupted => Err(format!(
            "gate: another run held the worktree's records lock {name} for more than {} s",
            RECORDS_WAIT.as_secs()
        )),
    }
}

/// The named mutex `name`, waited for up to `wait` in slices of [`KEY_WAIT_SLICE`], `interrupt` looked at between
/// them, as [`hold_key_waiting`] waits for the key: a mutex its last holder left without releasing is taken. `Err`
/// with the line saying why it could not be opened or taken.
pub(crate) fn hold_mutex_waiting(name: &str, interrupt: Option<Interrupt>, wait: Duration) -> Result<KeyHold, String> {
    let begun = Instant::now();
    loop {
        // A wait that times out gives its handle up, so each slice waits on one of its own.
        let mutex = NamedMutex::open(name).map_err(|error| format!("gate: cannot open the mutex {name}: {error}"))?;
        let left = wait.saturating_sub(begun.elapsed());
        match mutex.acquire_owned(left.min(KEY_WAIT_SLICE)) {
            Ok(held) => return Ok(KeyHold::Held(held)),
            Err(AcquireError::Timeout) if left <= KEY_WAIT_SLICE => return Ok(KeyHold::Busy),
            Err(AcquireError::Timeout) => {}
            Err(AcquireError::Failed(error)) => return Err(format!("gate: cannot take the mutex {name}: {error}")),
        }
        if interrupt.is_some_and(Interrupt::is_raised) {
            return Ok(KeyHold::Interrupted);
        }
    }
}

/// The command of one call of `program`: its words, the system folder `system` as its working folder and
/// [`NO_CURRENT_FOLDER`] set, so neither ssh nor a program or library it looks for by name, a `ProxyCommand`'s say, is
/// found in the gate's own working folder, which may be the worktree.
pub(super) fn call_command(program: Program, system: &Path) -> Command {
    let mut command = Command::new(program.program);
    command.args(program.args).current_dir(system).env(NO_CURRENT_FOLDER, "1");
    command
}

/// The transport in `slot`, the ssh one kept there when the slot is empty: the ssh `remote.json` names, else `ssh.exe`
/// found along the gate's own `PATH`; else why ssh cannot be found.
pub(super) fn found(slot: &mut Option<Box<dyn Transport>>) -> Result<&mut dyn Transport, String> {
    let transport = match slot {
        Some(transport) => transport,
        None => slot.insert(Box::new(Ssh::find_as_remote_json_says()?)),
    };
    Ok(transport.as_mut())
}
