//! A stale gate handing its run to the installed gate.

use std::ffi::OsString;
use std::process::{Command, Stdio};

use gate_wire::build_version;

use gate_win32::{Interrupt, OwnedMutexGuard};

use crate::console::Console;
use crate::installed;
use crate::remote::RemoteOutcome;
use crate::resolve::HANDED_OVER_VARIABLE;

use super::commit_stage::HandOver;
use super::program::exit_status;
use super::remote_call::Hold;
use super::{CONTROL_C_EXIT, GATE_FAILED, Run};

impl Run<'_> {
    /// The installed gate this run hands its request to after its own preflight refused the builder `outcome` names
    /// ([`RemoteOutcome::other_build`]): only when the run is no commit stage and no rerouted held-back run, no gate
    /// handed it over, no Ctrl+C came, and the installed gate's `--version` is that builder's build, which this gate's
    /// own is not. `None` in every other case, an installed gate that is missing or whose version cannot be read
    /// included; the version is read only once every other check passed.
    pub(super) fn hands_over(&self, outcome: &RemoteOutcome) -> Option<HandOver> {
        if self.staging.is_some()
            || self.rerouted_for.is_some()
            || self.environment.handed_over.is_some()
            || self.host.interrupt.is_some_and(Interrupt::is_raised)
        {
            return None;
        }
        let theirs = outcome.other_build.as_deref()?;
        // A start folder that could not be read leaves nothing to start the installed gate in.
        if theirs == build_version() || self.invoked.folder.as_os_str().is_empty() {
            return None;
        }
        let installed = installed::installed_gate(self.environment)?;
        let variables: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        let version = installed::local_version(&installed, &variables).ok()?;
        (version == theirs).then_some(HandOver { installed, version })
    }

    /// Hands the run to the installed gate `handover` names: journals the release of what the run still holds, then,
    /// unless a Ctrl+C came, lets the log go, drops this gate's notes and starts that gate with the words and in the
    /// folder the gate was invoked with ([`Run::invoked`]), marked with this gate's build, on this console, and waits for
    /// it. Its whole exit code; a Ctrl+C before the start ends the run as interrupted, saying so and writing the log
    /// with the notes held, and a gate that cannot be started or waited for fails it, saying so. The release tells no
    /// trial ([`Balanced::end_trial`](gate_router::balance::Balanced::end_trial)), as the installed gate's own release
    /// counts the one it makes.
    pub(super) fn hand_over(mut self, hold: Hold, log_guard: OwnedMutexGuard, handover: HandOver, console: &mut Console) -> u32 {
        let HandOver { installed, .. } = handover;
        if let Some(balanced) = &mut self.routing.balanced {
            balanced.end_trial();
        }
        self.release(hold, None, console);
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            console.err("gate: interrupted before handing the run to the installed gate");
            // Written while the log's mutex is still held, as any run's log is.
            self.finish_log(console);
            drop(log_guard);
            return CONTROL_C_EXIT;
        }
        drop(log_guard);
        // The log is the installed gate's: this gate's notes are not written.
        drop(console.take_held());
        let mut command = Command::new(&installed);
        command
            .args(&self.invoked.args)
            .current_dir(&self.invoked.folder)
            .env(HANDED_OVER_VARIABLE, build_version())
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        // The child shares this console and its group, so a Ctrl+C reaches it; this gate's handler only raises its
        // flag, so the wait goes on to the child's own end.
        match gate_win32::spawn(&mut command).and_then(|mut child| child.wait()) {
            Ok(status) => status.code().map_or(exit_status(GATE_FAILED), i32::cast_unsigned),
            Err(error) => {
                console.err(&format!("gate: cannot start the installed gate {}: {error}", installed.display()));
                exit_status(GATE_FAILED)
            }
        }
    }
}
