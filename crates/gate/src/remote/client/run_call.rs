//! The run call and its limits, the calls made again, and what follows a lost connection.

use std::ops::Range;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use gate_args::BoxVerb;
use gate_router::escaped;
use gate_state::FallbackReason;
use gate_win32::Interrupt;

use super::called::{Called, Echo, Transferred, bounded_line};
use super::ends::status_end;
use super::feed::{CallOnly, Input};
use super::limits::{Limits, OneCall, Watch};
use super::preflight::{install_tag_refusal, run_install_refused};
use super::said::{Loss, after_loss, boot_time};
use super::{Attempt, End, PAUSE_STEP, RunEnd};
use crate::remote::git::{self, GitError};
use crate::remote::launch::KILLED;
use crate::remote::payload::{self, Location};
use crate::remote::retry::{self, SSH_FAILED};
use crate::remote::transport::Wire;
use crate::remote::watchdog::{self, Cut};

impl Attempt<'_, '_> {
    /// Says what else went wrong around a call the client killed, which the kill's own end keeps: a reader's problem,
    /// or a failure to end the call.
    pub(in crate::remote) fn noted(&mut self, called: &Called) {
        if let Some(problem) = &called.problem {
            self.say(format!("gate: {problem}"));
        }
    }

    /// The limits the call `name` is watched by: the attempt's, whose clock the setup's calls count on; the run call and
    /// the fetches count from their own start ([`Watch`]). For the one call the stall seam applies to ([`stall_seam`](super::limits::stall_seam)),
    /// its stall window; for the one call `--test-remote-watch-call` names, when it is not `run`, whose backstop has a
    /// seam of its own, its transfer ceiling, counted from now.
    pub(in crate::remote) fn limits_for(&self, name: &str) -> Limits {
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
    pub(in crate::remote) fn deadline_for(&self, name: &str, limit: Duration) -> Duration {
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
    pub(super) fn run_call(&mut self, location: &Location, input: &Arc<str>, nonce: &str) -> Result<RunEnd, End> {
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
        let mut cpu = None;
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
            cpu = called.cpu;
            started = called.started;
            last_error.clone_from(&called.last_error);
            Ok(called)
        });
        self.split.command = begun.map_or(Duration::ZERO, |begun| begun.elapsed());
        self.adjusted = adjusted;
        self.peak_commit = peak_commit;
        self.cpu = cpu;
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
    pub(super) fn run_call_made(
        &mut self,
        location: &Location,
        limits: Limits,
        mut make: impl FnMut(&mut Self) -> Result<Called, End>,
    ) -> Result<End, End> {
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
    pub(in crate::remote) fn with_retry(
        &mut self,
        fail_status: i32,
        mut make: impl FnMut(&mut Self) -> Result<Called, End>,
    ) -> Result<(Called, bool), End> {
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
    pub(in crate::remote) fn transfer_call(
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
    pub(super) fn connection_lost(&mut self, location: &Location, before: Option<&str>, output: Range<usize>) -> End {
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
}

/// Waits out `pause` in short steps, ending it when the console `interrupt` is raised.
pub(super) fn paused(pause: Duration, interrupt: Option<Interrupt>) -> Result<(), End> {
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
pub(super) fn git_end(error: GitError) -> End {
    match error {
        GitError::Interrupted => End::Interrupted,
        GitError::Failed(why) | GitError::OverCap(why) => End::Failed(why),
    }
}
