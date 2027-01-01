//! How an attempt ends: what a send left behind, a killed or a lost run, the warm-up's end and the outcome.

use std::ops::Range;
use std::time::Duration;
#[cfg(feature = "test-seams")]
use std::time::Instant;

use gate_router::{SendPlan, build_settings};
use gate_state::FallbackReason;
use gate_state::v1::{self, WarmFailure};
use gate_wire::warm_line;

use super::called::Called;
#[cfg(feature = "test-seams")]
use super::locks::PARK_HANG_GUARD;
use super::locks::hold_records;
use super::phases::{NOT_ROUTED, warm_status};
use super::tree::Tree;
use super::{Attempt, End, Landed, PROMISOR_HINT, Repo, RunEnd, lost_fetches, run_words};
use crate::no_build;
use crate::remote::inputs;
use crate::remote::launch::KILLED;
use crate::remote::lfs;
use crate::remote::outputs::{self, from};
use crate::remote::payload::Location;
use crate::remote::retry::SSH_FAILED;
use crate::remote::toolchain;
use crate::remote::watchdog::Kill;
use crate::remote::worktree_lock::{self, Folder, Locked};
use crate::remote::{FAILED, FAILED_RUN, REFUSED, RemoteOutcome, WarmEnd, Warmth};
use crate::run::CONTROL_C_EXIT;

impl Attempt<'_, '_> {
    /// After a run call `called` to `location` whose connection was lost, ruled a lost connection rather than a restart
    /// or an unreachable builder ([`Attempt::connection_lost`]): the disconnected run's narrowed set the box packed for
    /// the outputs `nonce` once it found its client gone, fetched by name once the box's run ended and installed
    /// ([`outputs::cut_end`], a transfer that failed said naming the lost connection). Only for a call that heard the
    /// command's start marker and none of the box's own end, its back commit line or its outputs line: a box that said
    /// those reached its end with the client there, and packed against a back commit the PC never applied, so nothing
    /// is fetched, as for a Ctrl+C. The run's end is the loss's whatever this gives.
    pub(super) fn lost_fetched(&mut self, location: &Location, nonce: &str, sent: &outputs::Sent<'_>, called: &RunEnd) {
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
    pub(super) fn box_killed_end(&mut self, location: &Location, nonce: &str, sent: &outputs::Sent<'_>, called: &RunEnd) -> End {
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
    pub(super) fn pc_cut_end(&mut self, location: &Location, nonce: &str, sent: &outputs::Sent<'_>, called: &RunEnd) -> End {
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
    pub(super) fn outputs_ran<'r>(
        &self,
        location: &'r Location,
        nonce: &'r str,
        status: i64,
        called: &RunEnd,
    ) -> (outputs::Ran<'r>, Option<outputs::Brought>) {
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
    pub(super) fn transferred(&mut self, status: i64, end: Result<End, End>) -> Result<End, End> {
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
    pub(in crate::remote) fn say_transfer_failed(&mut self, ended: &str, why: &str) {
        let host = self.call.host();
        self.say(format!("gate: TRANSFER FAILED: {ended} on {host}; {why}"));
    }

    /// Whether the run needs git-lfs of the builder, its need then added to `needs` ([`toolchain::with_git_lfs`]): when
    /// it sends LFS content (`sending`), or when any of `repos`, whose trees `trees` holds, uses the LFS filter
    /// ([`Attempt::lfs_filtered`]), as the box's checkout then runs git-lfs. A listing git fails refuses the route `lfs`;
    /// a Ctrl+C ends the run.
    pub(super) fn git_lfs_needed(
        &mut self,
        sending: bool,
        repos: &[Repo],
        trees: &[Option<Tree>],
        needs: &mut Vec<(String, String)>,
    ) -> Result<bool, End> {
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
    pub(super) fn sent_contents(
        &mut self,
        location: &Location,
        nonce: &str,
        inputs: &mut Option<inputs::Built>,
        lfs: &[lfs::Sending],
    ) -> Result<bool, End> {
        let landed = inputs::send(self, location, nonce, inputs)?;
        lfs::send(self, location, nonce, lfs)?;
        Ok(landed)
    }

    /// The send of the PC's build the route plans ([`inputs::sent_build`]), after the inputs and the LFS content. Once it
    /// landed, the builder keeps `--no-build` and builds nothing: the withheld-outputs marker is taken out of `sent`, so
    /// none is written, but a run whose output globs the routing file dropped keeps its own ([`outputs::sent`]), and the run's outcome
    /// no longer counts `--no-build` dropped. `None` with no send planned, and for
    /// a send that did not land or was not made while the last build's outputs are not back ([`Attempt::outputs_not_back`]),
    /// or while another run held the worktree past the lock wait, the dropped line then said; else the end a Ctrl+C or an
    /// `install` refusal ended it on. The worktree's lock is held from that check until the PC's files are hashed, and again
    /// while the send packs them, never while the builder answers the diff between the two: the pack refuses a file an
    /// install replaced meanwhile.
    pub(super) fn sent_build(&mut self, location: &Location, sent: &mut outputs::Sent<'_>) -> Result<Option<Landed>, End> {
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
    /// the record was written, and the lines saying what could not be done.
    pub(in crate::remote) fn leave_nothing_back_held(&self, brought_back: bool) -> (bool, Vec<String>) {
        let call = self.call;
        let words = run_words(call, !self.dropped_no_build);
        let command = no_build::RoutedCommand {
            state: call.state,
            state_dir: call.state_dir,
            base: call.base_key(),
            host: &call.builder.alias,
            words,
        };
        let outputs = no_build::UsedOutputs {
            globs: call.outputs,
            list: call.outputs_list,
        };
        command.leave_nothing_back_held(no_build::nothing_back_step(self.dropped_no_build, brought_back, words, outputs))
    }

    /// Whether the run's send of the PC's build landed, so the builder ran words that keep `--no-build` and built nothing.
    pub(in crate::remote) fn send_landed(&self) -> bool {
        self.call.send.is_some() && !self.dropped_no_build
    }

    /// The lock of the run's main worktree, waited for up to `limit` while another run holds it, which is said once
    /// ([`worktree_lock::held`]); else the interrupt, or the failure saying why it is not held. The mutex is recursive on
    /// its thread, so it keeps out other runs alone, and it is never asked for while the records lock is held.
    pub(in crate::remote) fn main_held(&mut self, limit: Duration) -> Result<Vec<Locked>, End> {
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
    pub(in crate::remote) fn park_at(&self, point: &str) -> Result<(), String> {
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
    /// nothing-back record ([`no_build::read_record`]) has a build of no configuration or the run's own (the last folder of [`SendPlan::bin`], in any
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
            Ok(Some(record)) => record.stands_for(&configuration).then(standing),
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
    pub(super) fn takes_the_drop(&mut self, line: &'static str) -> Result<(), End> {
        let (state, base) = (self.call.state, self.call.base_key());
        let cleared = hold_records(state, base).and_then(|_records| no_build::clear_for_routed_build(self.call.state_dir, base));
        if let Err(cannot) = cleared {
            self.say(cannot);
            return Err(End::Refused(FallbackReason::Inputs));
        }
        self.say(line.to_owned());
        Ok(())
    }

    /// Whether the call is a warm-up, whose run call ended as `called`: its end is then classed and kept for the outcome.
    pub(super) fn warm_ran(&mut self, called: &RunEnd) -> bool {
        let Warmth::WarmUp { hash, .. } = self.call.warmth else {
            return false;
        };
        self.warm = Some(warm_end(hash, called.started, &called.end, called.last_error.as_deref()));
        true
    }

    /// The end of a warm-up whose run call ended as `called`, which never reaches the sync-back or the outputs step: a
    /// lost connection is handled as a run's is, and an interrupt it ends on leaves no record; a refusal of its inputs
    /// or its LFS content is handled as a run's is; any other end is the attempt's as it is.
    pub(super) fn warm_ended(&mut self, called: RunEnd, location: &Location, boot: Option<&str>) -> End {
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

    /// The outcome of an attempt that ended at `end`; a line that could not be written fails the run.
    pub(super) fn outcome(mut self, end: End) -> RemoteOutcome {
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
            cpu: self.cpu,
            box_killed: self.box_killed,
            pc_cut: self.pc_cut,
            transfer_failed,
            warm,
            raised: self.raised,
            draining,
            run_called: self.run_call_started,
            lost_mid_run: self.lost_mid_run,
            setup_cut: self.setup_cut,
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

/// How a run call that ended as `called`, its own lines at `output` among the attempt's, ends the run when neither a
/// kill nor an interrupt ended it: a lost connection when it exited 255; a refusal when its 75 comes with the box's
/// refusal tag and no start marker, its `sent` tag among them ([`End::SentRefused`]); else the command's own status
/// ([`command_status`]).
pub(super) fn status_end(called: &Called, output: Range<usize>) -> End {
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
pub(super) fn warm_end(hash: &str, started: bool, end: &End, last_error: Option<&str>) -> WarmEnd {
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
