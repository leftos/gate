//! A commit's pre-commit stage, routed and applied.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use gate_router::RemoteRun;
use gate_state::{RemoteTag, StageFacts, StageOutcome};
use gate_win32::Interrupt;

use crate::commit;
use crate::commit::forward::Checked;
use crate::console::Console;
use crate::environment::Variables;
use crate::remote::syncback::Staged;
use crate::remote::{RemoteOutcome, git};
use crate::slots;

use super::key_wait::Figures;
use super::program::{Adjusted, Plan};
use super::remote_call::{Hold, Remotely, left_after};
use super::{COMMIT_UNCHECKED, CONTROL_C_EXIT, Ended, GATE_FAILED, Run};

/// The installed gate a stale run hands its request to, and the build its `--version` said, the refused builder's.
pub(super) struct HandOver {
    pub(super) installed: PathBuf,
    pub(super) version: String,
}

/// A commit run's forwarder hooks folder, what its stage checked, and the worktree its child commits in.
pub(super) struct Forwarded {
    forwarders: commit::forward::Forwarders,
    checked: Checked,
    root: PathBuf,
}

/// How a commit goes on after its pre-commit stage on a builder ([`Run::stage`]).
enum Staging {
    /// It starts, under these figures; once hooks that passed there, with what they checked or why that could not be
    /// read.
    Commit(Figures, Option<Result<Checked, String>>),
    /// It ended without starting, as this says.
    Ended(Ended),
}

/// The clock of a commit's stage: the commit's one ceiling, which the stage's attempts, their waits and the hooks run
/// here after a fallback all share.
#[derive(Clone, Copy)]
pub(super) struct StageClock {
    /// The commit's own figures, whose ceiling the stage started with.
    figures: Figures,
    started: Instant,
    /// The time the stage's client claimed beside the time that passed ([`RemoteClient::take_claimed`](crate::remote::RemoteClient::take_claimed)).
    claimed: Duration,
}

impl StageClock {
    /// The clock of a stage that starts now under the commit's `figures`.
    pub(super) fn start(figures: Figures) -> StageClock {
        StageClock {
            figures,
            started: Instant::now(),
            claimed: Duration::ZERO,
        }
    }

    /// Counts `time` the stage's client claimed as the stage's own.
    pub(super) fn claim(&mut self, time: Duration) {
        self.claimed += time;
    }

    fn total(self) -> Duration {
        Duration::from_secs(self.figures.ceiling)
    }

    fn elapsed(self) -> Duration {
        self.started.elapsed() + self.claimed
    }

    /// The commit's figures with what is left of its ceiling now, which an attempt that starts now is sent and the
    /// commit starts under.
    pub(super) fn left(self) -> Figures {
        left_after(self.figures, self.elapsed())
    }

    /// How long a wait of the stage that starts now, whose own bound is `own`, may last ([`stage_wait`]).
    pub(super) fn wait(self, own: Option<Duration>) -> Duration {
        stage_wait(self.total(), self.elapsed(), own)
    }

    /// Whether the stage tries another builder now, after an attempt that took `took` ([`tries_next`]).
    fn tries_next(self, took: Duration) -> bool {
        tries_next(self.total(), self.elapsed(), took)
    }
}

/// The part of a commit's ceiling `total` its stage keeps for the hooks run here: half of it, a floor, as nothing
/// measures how long the hooks take here.
fn kept_here(total: Duration) -> Duration {
    total / 2
}

/// How long a wait of a commit's stage may last before the stage's command starts, once `elapsed` of the commit's
/// ceiling `total` passed: its `own` bound, `None` for a wait with none, cut to what is left above the time kept for the
/// hooks here ([`kept_here`]).
pub(super) fn stage_wait(total: Duration, elapsed: Duration, own: Option<Duration>) -> Duration {
    let room = total.saturating_sub(elapsed).saturating_sub(kept_here(total));
    own.map_or(room, |own| own.min(room))
}

/// Whether a commit's stage tries another builder once `elapsed` of the commit's ceiling `total` passed, its refused
/// attempt having taken `took`: only when a next attempt as long still leaves the time kept for the hooks here
/// ([`kept_here`]).
pub(super) fn tries_next(total: Duration, elapsed: Duration, took: Duration) -> bool {
    total.saturating_sub(elapsed) >= took + kept_here(total)
}

/// prek's status as the release's `stage` journals it, and how the stage ended, from the client's `outcome` of a stage
/// whose command started: no status when its result never came back, which refuses the commit.
fn stage_outcome(outcome: &RemoteOutcome) -> (Option<i64>, StageOutcome) {
    match outcome.staged {
        Some(Staged::Applied(_)) => (Some(0), StageOutcome::Applied),
        Some(Staged::Clean) => (Some(0), StageOutcome::Clean),
        Some(Staged::Refused) => (Some(0), StageOutcome::Refused),
        Some(Staged::ApplyFailed { status }) => (Some(status), StageOutcome::Refused),
        Some(Staged::HooksFailed { status, .. }) => (Some(status), StageOutcome::HooksFailed),
        None => (None, StageOutcome::Refused),
    }
}

/// The status of a commit that does not start after its stage ended `staged`: the hooks' own when they failed, a failed
/// write's included, else a failed gate's.
fn unstarted_status(staged: Staged) -> i64 {
    match staged {
        Staged::HooksFailed { status, .. } | Staged::ApplyFailed { status } if status != 0 => status,
        _ => GATE_FAILED,
    }
}

impl Run<'_> {
    /// Runs the commit's pre-commit hooks on the builder of its `stage` before the commit starts here, the commit's own
    /// slot held throughout: says so, then tries the stage's builders as a routed run tries its own
    /// ([`Run::try_builders_logged`]), under the commit's `figures`. Its remote slot is taken into a hold of its own, whose take
    /// and release are not journalled; the run names the stage's builder as its remote tag only while the stage runs,
    /// and its log is closed while the client writes to it. The release's `stage` is set for a stage that fell back or
    /// whose command started ([`Run::journal_stage`]). The commit starts under what is left of its ceiling once a stage
    /// fell back before its command ran, or once its hooks passed ([`Run::after_stage`]); a Ctrl+C before its command
    /// started ends it as one before a command started does, its log reopened, so its slot is released as any run's.
    ///
    /// The stage's builders, their waits and the hooks here share that one ceiling ([`StageClock`]): each attempt is sent
    /// what is left of it as it starts, and the waits before the command and the builders after the first are given
    /// only the time above what is kept for the hooks here ([`stage_wait`], [`tries_next`]).
    fn stage(&mut self, remote: &RemoteRun, figures: Figures, console: &mut Console) -> Staging {
        console.err(&format!("gate: running the commit's pre-commit hooks on {}", remote.builder.alias));
        let clock = StageClock::start(figures);
        self.close_log(console);
        self.staging = Some(clock);
        self.tag = Some(RemoteTag {
            host: remote.builder.alias.clone(),
            key: remote.key.clone(),
            critical_pid: None,
        });
        let mut hold = Hold::nothing();
        let (remotely, _) = self.try_builders_logged(remote, &mut hold, console);
        let clock = self.staging.take().unwrap_or(clock);
        // A fallback took the tag; the stage then names the builder it was decided for.
        let host = self.tag.take().map_or_else(|| remote.builder.alias.clone(), |tag| tag.host);
        if let Some(taken) = hold.taken.take() {
            slots::delete_claim(&taken.held, console);
            drop(taken);
            slots::wake_waiters(self.root, &mut self.survey, console);
        }
        self.journal_stage(&remotely, &host, &remote.key, clock.started);
        let figures = clock.left();
        match remotely {
            Remotely::Interrupted => {
                self.open_log(console);
                Staging::Ended(self.interrupted_before_start(console))
            }
            Remotely::Ended(ended) => Staging::Ended(ended),
            Remotely::Here => {
                self.open_log(console);
                Staging::Commit(figures, None)
            }
            Remotely::Staged(called) => {
                self.open_log(console);
                self.after_stage(&called, &host, figures, console)
            }
            Remotely::HandOver(_) => unreachable!("a commit's stage never hands over"),
        }
    }

    /// How long the attempt that began at `begun` took, its waits and the time its client claims beside it included,
    /// which a commit's stage counts as its own.
    pub(super) fn attempt_took(&mut self, begun: Instant) -> Duration {
        let claimed = self.client.take_claimed();
        if let Some(stage) = self.staging.as_mut() {
            stage.claim(claimed);
        }
        begun.elapsed() + claimed
    }

    /// Whether the run is a commit's stage whose refused attempt, having taken `took`, leaves too little of the commit's
    /// ceiling to try another builder ([`tries_next`]).
    pub(super) fn keeps_time_here(&self, took: Duration) -> bool {
        self.staging.is_some_and(|stage| !stage.tries_next(took))
    }

    /// How the commit goes on once its stage's command ran on `host`, as the client's `outcome` says: it starts under
    /// `figures` once the hooks passed, saying so, unless a Ctrl+C came by then, which ends it with the fixes staged.
    /// It ends without starting when the stage was refused or its apply failed, as a failed gate, the sync-back having
    /// said why, when the hooks failed, with their status, and when their result never came back, saying so.
    fn after_stage(&mut self, outcome: &RemoteOutcome, host: &str, figures: Figures, console: &mut Console) -> Staging {
        let (line, interrupted) = match outcome.staged {
            Some(Staged::Applied(files)) => (
                format!("gate: staged the hooks' fixes to {files} files from {host}; committing"),
                "gate: the run was interrupted; the hooks' fixes are applied and staged",
            ),
            Some(Staged::Clean) => (
                format!("gate: the hooks passed on {host}; committing"),
                "gate: the run was interrupted; the hooks passed and nothing was changed",
            ),
            Some(other) => return Staging::Ended(self.stage_ended(unstarted_status(other), None, console)),
            None => return Staging::Ended(self.not_brought_back(host, console)),
        };
        console.err(&line);
        if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            return Staging::Ended(self.stage_ended(i64::from(CONTROL_C_EXIT.cast_signed()), Some(interrupted), console));
        }
        Staging::Commit(figures, outcome.checked.clone())
    }

    /// Runs the command under `figures` once the run holds its slot: a commit with a `stage` first runs its pre-commit
    /// hooks on that builder ([`Run::stage`]) and starts only as the stage says, its child pointed at the forwarder
    /// hooks folder once the hooks passed there ([`Run::skip_hooks`]). The closing tail of a commit with a `stage`
    /// whose command goes on starts where the stage ended ([`Run::start_tail_here`]).
    pub(super) fn staged_command(&mut self, plan: Plan, stage: Option<&RemoteRun>, figures: Figures, console: &mut Console) -> Ended {
        let Some(remote) = stage else {
            return self.command(plan, figures, console);
        };
        let (plan, figures) = match self.stage(remote, figures, console) {
            Staging::Ended(ended) => return ended,
            Staging::Commit(figures, None) => (plan, figures),
            Staging::Commit(figures, Some(Err(why))) => {
                console.err(&commit::forward::no_skip_line(&why));
                (plan, figures)
            }
            Staging::Commit(figures, Some(Ok(checked))) => match self.skip_hooks(plan, remote, checked, console) {
                Ok(plan) => (plan, figures),
                Err(ended) => return ended,
            },
        };
        self.start_tail_here(console);
        self.command(plan, figures, console)
    }

    /// Starts the run's closing tail at the log's end now ([`Run::tail_from`]). The log is open, so every line said
    /// so far is in it. A length that cannot be read is noted in the log, and the tail starts at the log's start.
    fn start_tail_here(&mut self, console: &mut Console) {
        match self.log.len() {
            Ok(length) => self.tail_from = length,
            Err(error) => console.note(&format!(
                "gate: cannot read the length of the log {}, so its tail may repeat the stage's lines: {error}",
                self.log.path().display()
            )),
        }
    }

    /// The plan of a commit's child once its stage on `remote` passed, having `checked` what it did: the old forwarder
    /// folders swept first ([`commit::forward::sweep`]), their failures noted in the log alone, then the real hooks
    /// folder read and this run's forwarder folder written ([`commit::forward::skip`]), and the child planned again with
    /// the variables that point it there. When no skip can be made, says why, and the child of `plan` runs the local
    /// hooks again.
    fn skip_hooks(&mut self, plan: Plan, remote: &RemoteRun, checked: Checked, console: &mut Console) -> Result<Plan, Ended> {
        for line in commit::forward::sweep(&self.root.path, SystemTime::now()) {
            console.note(&line);
        }
        let root = PathBuf::from(&remote.root);
        let bounds = git::GitBounds::of(&self.request.test_seams);
        let real = git::Git::find(&root)
            .map_err(git::GitError::Failed)
            .and_then(|found| commit::stage::real_hooks_folder(&root, &found, bounds))
            .map_err(String::from);
        let config_count_set = Variables::from_process().is_set("GIT_CONFIG_COUNT");
        let owner = (self.gate.pid, self.gate.start_ms);
        let skip = match commit::forward::skip(&self.root.path, owner, config_count_set, real, &checked) {
            Ok(skip) => skip,
            Err(why) => {
                console.err(&commit::forward::no_skip_line(&why));
                return Ok(plan);
            }
        };
        let set: Vec<(&str, &str)> = skip.variables.iter().map(|(name, value)| (*name, value.as_str())).collect();
        // The first plan said what it had to of the command's priority; this one says it no more.
        let adjusted = Adjusted {
            withheld: &[],
            set: &set,
            quiet: true,
        };
        let plan = self.replan_with(&plan.words, adjusted, console)?;
        self.forwarded = Some(Forwarded {
            forwarders: skip.forwarders,
            checked,
            root,
        });
        Ok(plan)
    }

    /// The status of a run whose command exited `exited`: for a commit run whose child was pointed at a forwarder
    /// folder, once the commit it made is checked against what its stage checked ([`commit::forward::commit_checked`]),
    /// a passing one is [`COMMIT_UNCHECKED`] when the commit is not the one checked or cannot be checked, its line said.
    /// The commit is never undone, and the folder is kept for the sweep. Any other run's is `exited`.
    pub(super) fn check_commit(&mut self, exited: i64, console: &mut Console) -> i64 {
        let Some(forwarded) = self.forwarded.take() else {
            return exited;
        };
        let bounds = git::GitBounds::of(&self.request.test_seams);
        let checked = git::Git::find(&forwarded.root)
            .map_err(|why| commit::forward::cannot_check_line(&why))
            .and_then(|found| commit::forward::commit_checked(&forwarded.root, &found, bounds, &forwarded.checked));
        if let Err(line) = &checked {
            console.err(line);
        }
        forwarded.forwarders.end();
        match checked {
            Err(_) if exited == 0 => COMMIT_UNCHECKED,
            _ => exited,
        }
    }

    /// Ends a commit whose stage's command ran on `host` but whose result never came back, saying so: failed, or as an
    /// interrupt when a Ctrl+C is raised.
    fn not_brought_back(&mut self, host: &str, console: &mut Console) -> Ended {
        let line = format!("gate: commit refused: the hooks ran on {host} but their result could not be brought back; nothing was written");
        let status = if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            i64::from(CONTROL_C_EXIT.cast_signed())
        } else {
            GATE_FAILED
        };
        self.stage_ended(status, Some(&line), console)
    }

    /// Sets the release's `stage` for a stage of `host` and `key` that began at `started` and fell back, or whose
    /// command started, as `remotely` says it ended; a stage a Ctrl+C or a pinned end stopped before then sets none.
    fn journal_stage(&mut self, remotely: &Remotely, host: &str, key: &str, started: Instant) {
        let (status, outcome) = match remotely {
            Remotely::Interrupted | Remotely::Ended(_) => return,
            Remotely::Here => (None, StageOutcome::FellBack),
            Remotely::Staged(called) => stage_outcome(called),
            Remotely::HandOver(_) => unreachable!("a commit's stage never hands over"),
        };
        self.routing.stage = Some(StageFacts {
            host: host.to_owned(),
            key: key.to_owned(),
            status,
            outcome,
            seconds: started.elapsed().as_secs_f64(),
        });
    }

    /// Ends a commit that never starts after its stage with `status`, no verdict, saying `line` when there is one, and
    /// completes the log.
    fn stage_ended(&mut self, status: i64, line: Option<&str>, console: &mut Console) -> Ended {
        if let Some(line) = line {
            console.err(line);
        }
        self.log_owed_end_load(None, console);
        if let Err(error) = self.log.finish(console) {
            console.err(&format!("gate: could not write to {}: {error}", self.log.path().display()));
        }
        Ended { status, facts: None }
    }
}
