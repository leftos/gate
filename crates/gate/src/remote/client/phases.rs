//! The phases of an attempt in their order, and the preparation of its run call.

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gate_args::is_godot_console;
use gate_router::{DROPPED_NO_BUILD_LINE, SendPlan};
use gate_state::FallbackReason;
use gate_win32::{Interrupt, Share};

use super::limits::{Limits, OneCall, stall_seam};
use super::locks::found;
use super::reader::PolledLines;
use super::said::cold_line;
use super::tree::Tree;
use super::watched::{HangPhase, PullWatch, RunHang};
use super::{Attempt, Carried, End, NO_HANDLER, Prepared, Repo, RunEnd, RustClient, lfs_digests, run_words, sibling_fields};
use crate::durations::routed_usual;
use crate::remote::env_paths;
use crate::remote::held::sibling_who;
use crate::remote::inputs;
use crate::remote::lfs;
use crate::remote::outputs;
use crate::remote::payload::{self, Location, RunCall, WarmCall};
use crate::remote::snapshot::Bounded;
use crate::remote::syncback;
#[cfg(feature = "test-seams")]
use crate::remote::tamper;
use crate::remote::toolchain::{self, Pin};
use crate::remote::transport::{Profile, Transport};
use crate::remote::watchdog;
use crate::remote::{FAILED, RemoteCall, RemoteOutcome, Split, WarmEnd, Warmth};
use crate::route::open_followed;

/// What one attempt of the client makes: every phase of the run, or the preflight alone of a drain poll.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phases {
    All,
    DrainPoll,
}

/// `transport`, or why it starts nothing for `call`: its program lies inside one of the call's worktrees, which are known
/// only once the call is made.
fn judged_outside<'t>(transport: &'t mut dyn Transport, call: &RemoteCall<'_>) -> Result<&'t mut dyn Transport, String> {
    std::iter::once(call.root)
        .chain(call.siblings.iter().map(super::Sibling::root))
        .try_for_each(|root| transport.judge(Path::new(root)))?;
    Ok(transport)
}

impl RustClient {
    /// One attempt of `call` with fresh limits, making `phases`, and its outcome. A drain poll says neither the raised
    /// stall line nor the missing handler's, which the run's own attempts say.
    pub(super) fn attempted(&mut self, call: &RemoteCall<'_>, phases: Phases) -> RemoteOutcome {
        let transport = match found(&mut self.transport).and_then(|transport| judged_outside(transport, call)) {
            Ok(transport) => transport,
            Err(why) => return RemoteOutcome::not_started(why),
        };
        let one = self.watch_call.as_deref();
        let (stall_ms, one_stall) = stall_seam(self.stall_ms, one, self.cut_from_line.is_some());
        let (stall, raised) = watchdog::stall_window(call.stall, stall_ms);
        let mut attempt = Attempt {
            call,
            transport: &*transport,
            git: self.git,
            lock_wait: call.lane.map_or(self.git.limit, |lane| lane.worktree_wait),
            pause: self.pause,
            transfer_pauses: self.transfer_pauses,
            transfer_failed: false,
            limits: Limits::starting((call.timeout, call.critical), stall, self.backstop_ms, self.bound),
            one_call: one.map(|name| OneCall {
                name,
                ceiling: self.timeout_ms.map(Duration::from_millis),
            }),
            one_stall,
            interrupt_at: self.interrupt_at.as_deref(),
            channel_fault: self.channel_fault.as_deref(),
            channel_send_buffer: self.channel_send_buffer,
            local_sdks: self.local_sdks.as_deref(),
            dotnet_limit: self.dotnet_limit,
            fetch_cap: self.fetch_cap,
            apply_cap: self.apply_cap,
            outputs_budget: self.outputs_budget,
            inputs_budget: self.inputs_budget,
            lfs_budget: self.lfs_budget,
            log_cap: self.log_cap,
            own_start_fails: self.own_start_fails,
            hint_from_pull: self.hint_from_pull,
            #[cfg(feature = "test-seams")]
            tamper: self.tamper.as_deref(),
            #[cfg(feature = "test-seams")]
            park: self.park.as_ref(),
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
            snapshot_age: self.snapshot_age,
            outputs_progress: self.outputs_progress,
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
            backstop_seam: self.backstop_ms.map(Duration::from_millis),
            cut_wait: self.cut_wait,
            cut_from_line: self.cut_from_line.as_deref(),
            carried: carried_for(&mut self.carried, phases, call.host()),
            polled: polled_for(&mut self.polled, phases),
        };
        if phases == Phases::DrainPoll {
            let (end, polled) = attempt.drain_polled();
            if let Some(prepared) = polled {
                self.carried.add(call.host(), prepared.new_tree, &prepared.created);
            }
            return attempt.outcome(end);
        }
        if let Some(line) = raised {
            attempt.say(line);
        }
        if attempt.interrupt_at.is_some() && call.interrupt.is_none() {
            attempt.told(NO_HANDLER);
        }
        let (Ok(end) | Err(end)) = attempt.phases();
        // An attempt the drain refused, before its run call or at it, never used the work folder its preflight found:
        // the next attempt takes it on.
        if matches!(end, End::Draining(_)) {
            self.carried = std::mem::take(&mut attempt.carried);
        }
        attempt.outcome(end)
    }
}

/// What an attempt making `phases` on the builder `host` takes over of `carried`: a whole attempt, all of it that is for
/// that builder ([`Carried::taken_for`]), leaving none; a drain poll, nothing.
fn carried_for(carried: &mut Carried, phases: Phases, host: &str) -> Carried {
    match phases {
        Phases::All => std::mem::take(carried).taken_for(host),
        Phases::DrainPoll => Carried::default(),
    }
}

/// What an attempt making `phases` logs its lines past, by `polled`, what the polls since the last whole attempt logged:
/// that for a drain poll, and nothing for a whole attempt, which logs all of its own and ends the wait those polls were
/// of.
fn polled_for(polled: &mut Arc<PolledLines>, phases: Phases) -> Option<Arc<PolledLines>> {
    match phases {
        Phases::All => {
            *polled = Arc::default();
            None
        }
        Phases::DrainPoll => Some(Arc::clone(polled)),
    }
}

/// What the line of a run that stays here for one of its pair's repositories starts with.
pub(super) const NOT_ROUTED: &str = "gate: not routed: ";
/// Why a worktree whose lock another run holds past the lock wait keeps the run here: the holder may be another routed
/// run's snapshot, push or sync-back.
const BUSY: &str = "is busy with another routed run";
/// Why a pair's repository keeps the run here when git finds it elsewhere after its save than at its check.
pub(super) const MOVED_GIT: &str = "changed its git location while it was held";

/// The status of an attempt that ended `status`, the warm-up having ended as `warm`: a warm-up that failed never hands
/// back a passing status, as one the box did not confirm ends 0.
pub(super) fn warm_status(status: i64, warm: Option<&WarmEnd>) -> i64 {
    if status == 0 && matches!(warm, Some(WarmEnd::Failed { .. })) {
        FAILED
    } else {
        status
    }
}

/// What `attempt`'s run call carries of its outputs ([`outputs::sent`]): nothing for a warm-up, which reads, saves and
/// marks no outputs state whatever output globs its call holds.
pub(super) fn outputs_sent<'a>(attempt: &mut Attempt<'_, 'a>) -> Result<outputs::Sent<'a>, End> {
    match attempt.call.warmth {
        Warmth::WarmUp { .. } => Ok(outputs::Sent::nothing()),
        Warmth::Unasked | Warmth::Consented(_) => outputs::sent(attempt),
    }
}

/// The end of a run that stays here for its repository said as `who`, the main one's folder name or `sibling {name}`,
/// for `why`: `gate: not routed: {who} {why}`.
pub(super) fn not_routed(who: &str, why: impl std::fmt::Display) -> End {
    End::NotRouted(format!("{NOT_ROUTED}{who} {why}"))
}

/// How the run's repository `name` at `at` in its order is said in a refusal: the main one, first, by its folder name;
/// a sibling as `sibling {name}`.
pub(super) fn who(at: usize, name: &str) -> String {
    if at == 0 { name.to_owned() } else { sibling_who(name) }
}

/// The end of a run whose worktree `name`'s lock another routed run holds past the wait, the main one's, named
/// `leaf`, or a sibling's.
pub(super) fn busy(leaf: &str, name: &str) -> End {
    let who = if name == leaf { name.to_owned() } else { sibling_who(name) };
    not_routed(&who, BUSY)
}

/// `end`, a failure of the pair's sibling `name`, as the run staying here naming it; any other end as it is.
pub(super) fn sibling_end(name: &str, end: End) -> End {
    match end {
        End::Failed(why) => not_routed(&sibling_who(name), format_args!("cannot be sent: {why}")),
        end => end,
    }
}

/// `end` of the pair's repository at `at` in the run's order, named `name`: the main one's, first, as it is; a
/// sibling's as [`sibling_end`] has it.
pub(super) fn repo_end(at: usize, name: &str, end: End) -> End {
    if at == 0 { end } else { sibling_end(name, end) }
}

/// Whether the paths `a` and `b` name one folder as git spells them: equal but for `\` against `/` and ASCII case.
pub(super) fn same_path(a: &str, b: &str) -> bool {
    a.replace('\\', "/").eq_ignore_ascii_case(&b.replace('\\', "/"))
}

/// The single repository's root `call` names, opened following links without delete sharing, so it cannot be moved
/// or replaced while the handle is open; one whose id cannot be read, or is not the one the route was decided for,
/// keeps the run here naming it, as a pair's root does ([`Held::hold`](crate::remote::held::Held::hold)).
pub(super) fn root_checked(call: &RemoteCall<'_>) -> Result<File, End> {
    let cannot = |error: io::Error| not_routed(call.leaf, format_args!("cannot be checked: {error}"));
    let folder = open_followed(Path::new(call.root), Share::NoDelete).map_err(cannot)?;
    let (volume, file) = gate_win32::file_id(&folder).map_err(cannot)?;
    if (gate_router::FolderId { volume, file }) != call.root_id {
        return Err(not_routed(call.leaf, "is not the folder the route was decided for"));
    }
    Ok(folder)
}

/// The pair's repository `repo` as its git calls ask about it, bounded at the pair's parent folder `ceiling`.
pub(super) fn bounded<'b>(repo: &'b Repo, ceiling: &'b Path) -> Bounded<'b> {
    Bounded {
        root: Path::new(&repo.root),
        ceiling,
        place: None,
    }
}

/// The line of a snapshot listing that cannot be read, for `why`: the main repository's, `of` `None`, skips the
/// toolchain check; the sibling `of`'s skips its SDK check.
pub(super) fn skipped_listing(of: Option<&str>, why: &str) -> String {
    match of {
        None => format!("gate: cannot list the snapshot's files: {why}; skipping the toolchain check"),
        Some(name) => format!("gate: cannot list the snapshot's files of {name}: {why}; skipping its SDK check"),
    }
}

impl Attempt<'_, '_> {
    /// The profile of the call's builder over the transport ([`super::transport::Transport::profile`](crate::remote::transport::Transport::profile)).
    pub(in crate::remote) fn profile(&self) -> Profile {
        self.transport.profile(self.call.builder)
    }

    /// The drain poll's one phase, the preflight with no needs at the run's place, which makes the same word the run's
    /// own preflight does: its end, [`End::Status`] 0 once the builder admits the run, and what the preflight found,
    /// the work tree new and the bares created, which the box makes only for a poll it admits.
    fn drain_polled(&mut self) -> (End, Option<Prepared>) {
        let mut repos = self.repos();
        let polled = self.location(&mut repos).and_then(|location| self.preflight(&location, &[], &[]));
        match polled {
            Ok(prepared) => (End::Status(0), Some(prepared)),
            Err(end) => (end, None),
        }
    }

    /// The `--env` pairs the run call sends: [`env_paths::translated`] moves each value naming a path in one of the
    /// builder's work folder trees to its place there, and the variables whose value moved are said once, naming none of
    /// their values.
    fn run_env(&mut self, location: &Location) -> Vec<(String, String)> {
        let (main, siblings) = outputs::box_trees(location, self.call);
        let mut trees: Vec<(String, &str)> = Vec::with_capacity(1 + siblings.len());
        trees.push((main, self.call.root));
        trees.extend(siblings);
        let (env, translated) = env_paths::translated_env(self.call.env, &trees, location.form);
        if !translated.is_empty() {
            self.say(format!(
                "gate: remote: --env {} named a path in the worktree and was sent as its place in the builder's work folder",
                translated.join(", ")
            ));
        }
        env
    }

    /// The phases in order; `Err` for an end before the run call.
    pub(super) fn phases(&mut self) -> Result<End, End> {
        #[cfg(feature = "test-seams")]
        tamper::at(self.tamper, tamper::BEFORE_HOLD, self.call)?;
        self.hold_run()?;
        let begun = Instant::now();
        let mut repos = self.repos();
        let snapshots = self.snapshots(&repos)?;
        let location = self.location(&mut repos)?;
        let nonce = payload::run_nonce();
        let mut sent = outputs_sent(self)?;
        let mut inputs = inputs::sent(self)?;
        let Some((snapshot, siblings)) = snapshots.split_first() else {
            return Err(End::Failed("the snapshot made no commit".to_owned()));
        };
        let (sibling_snapshots, sibling_bases) = sibling_fields(&repos, siblings);
        let trees = self.trees(&repos, &snapshots)?;
        let lfs = self.lfs_sending(&repos, &snapshots, &trees)?;
        let mut needs = self.preflight_needs(&trees);
        let git_lfs = self.git_lfs_needed(!lfs.is_empty(), &repos, &trees, &mut needs)?;
        // What follows until the run call reads commits and tool folders, never a worktree's files, and may take as long
        // as the builder does to answer.
        self.let_locks_go();
        let prepared = self.preflighted(&location, &needs, begun)?;
        let chosen = self.parity(&repos, &snapshots, &trees, &prepared, git_lfs)?;
        let raised = self.cold_ceiling(self.carried.new_tree);
        let created = self.carried.created.clone();
        self.pushes(&repos, &snapshots, &created)?;
        // The pair's folders are let go before the run call, which never runs while they are held.
        self.release_run()?;
        // After the push, so a route refused before it sends no input, and before the marker, so one the inputs refuse
        // leaves none.
        let inputs_landed = self.sent_contents(&location, &nonce, &mut inputs, &lfs)?;
        let (sent_digest, withheld) = self
            .sent_build(&location, &mut sent)?
            .map_or((None, None), |landed| (Some(landed.digest), landed.withheld));
        // After the push: a run refused before it, at the preflight or by the parity check, leaves no marker.
        outputs::marked(&sent)?;
        if let Some(raised) = raised {
            self.raise_ceiling(raised);
        }
        // A commit stage sends the PC's HEAD its snapshot read, which the box soft-resets to; a stage without one cannot
        // run, before anything ran.
        let stage_head = match (self.call.commit_stage, snapshot.head.as_deref()) {
            (false, _) => None,
            (true, Some(head)) => Some(head),
            (true, None) => return Err(End::Failed("a commit stage needs the commit of the PC's HEAD".to_owned())),
        };
        let (lfs_digest, sibling_lfs_digests) = lfs_digests(&lfs);
        let env = self.run_env(&location);
        // After the preflight, whose installs the Godot and Unreal Engine versions are chosen from, and after the send,
        // whose landing keeps `--no-build`.
        let run = RunCall {
            words: run_words(self.call, sent_digest.is_some()),
            subfolder: self.call.subfolder,
            nonce: &nonce,
            snapshot: &snapshot.commit,
            outputs: sent.globs,
            failure_outputs: sent.failure_globs,
            full: sent.full,
            written: self.call.declared_no_outputs,
            timeout: raised.unwrap_or(self.call.timeout),
            host: self.call.host(),
            sibling_snapshots: &sibling_snapshots,
            inputs_digest: inputs.as_ref().filter(|_| inputs_landed).map(|built| built.digest.as_str()),
            lfs_digest,
            sibling_lfs_digests: &sibling_lfs_digests,
            sent_digest: sent_digest.as_deref(),
            env: &env,
            godot_version: chosen.godot.as_deref(),
            unreal_version: chosen.unreal.as_deref(),
            blender_version: chosen.blender.as_deref(),
            engine_env: &chosen.engine_env,
            lock: self.call.lock,
            desktop: self.call.desktop,
            cross_build: self.call.cross_build,
            pre_restore: self.call.pre_restore,
            base: snapshot.base.as_ref().map(|base| base.name.as_str()),
            sibling_bases: &sibling_bases,
            commit_stage_head: stage_head,
            critical: self.call.critical,
        };
        self.run_call_started = true;
        let (called, nonce) = self.run_called(&location, &run, &mut sent, withheld)?;
        // A warm-up brings nothing back: its end is classed, and neither the sync-back nor the outputs step follows.
        if self.warm_ran(&called) {
            return Ok(self.warm_ended(called, &location, prepared.boot.as_deref()));
        }
        // The sync-back runs after a run call that ended with the command's own status; a refusal, an interrupt, a
        // kill, a lost connection or a failed call ended the attempt before it, so a box refusal's 75 never syncs back.
        // A command the box's ceiling killed, said so, has its narrowed set brought back when its run call exited 124 of
        // its own, with no sync-back, and stays killed however the call ended; one the PC's own watchdog cut has it
        // fetched by name after the stop, unless a stall's check finds the builder's work volume stuck, with no
        // sync-back, and stays killed too. A run call whose connection was lost
        // after the command's start, before the box said its own end, has it fetched by name the same way once the
        // loss is ruled a lost connection, and stays lost. The pending marker stays on every end but a passing run
        // whose box packed nothing.
        match called.end {
            End::Status(status) => {
                let back_commits = called.back_commits.as_deref().and_then(syncback::back_commits);
                let synced = match syncback::targets(self.call, snapshot, siblings) {
                    Some(targets) => syncback::sync_back(self, &targets, back_commits.as_deref(), status, called.back_commit_none),
                    None => Ok(syncback::unmatched(self, status)),
                };
                let end = synced.map(|synced| {
                    let (ran, brought) = self.outputs_ran(&location, &nonce, status, &called);
                    outputs::ended(self, &sent, &ran, synced, brought.as_ref())
                });
                self.transferred(status, end)
            }
            End::Killed if self.box_killed.is_some() => Ok(self.box_killed_end(&location, &nonce, &sent, &called)),
            End::Killed if self.pc_cut.is_some() => Ok(self.pc_cut_end(&location, &nonce, &sent, &called)),
            End::Lost(ref output) => match self.connection_lost(&location, prepared.boot.as_deref(), output.clone()) {
                End::Lost(output) => {
                    self.lost_fetched(&location, &nonce, &sent, &called);
                    Ok(End::Lost(output))
                }
                other => Ok(other),
            },
            end => Ok(self.refused_end(end, called.last_error.as_deref())),
        }
    }

    /// The run call of `run` to `location`, fed `sent`'s manifest line, and the nonce of the call that counts. A call
    /// the box refused for the PC's build its `SentDigest` names ([`End::SentRefused`]) is made once more, under a nonce
    /// new to it, with the words whose `--no-build` the route dropped and no `SentDigest`, as for a send that did not
    /// land: the dropped line said first, and the withheld-outputs marker the landed send took, `withheld`, written.
    fn run_called(
        &mut self,
        location: &Location,
        run: &RunCall<'_>,
        sent: &mut outputs::Sent<'_>,
        withheld: Option<PathBuf>,
    ) -> Result<(RunEnd, String), End> {
        let input = payload::input(&self.run_word(location, run), sent.manifest.as_deref());
        let called = self.run_call(location, &input, run.nonce)?;
        if !matches!(called.end, End::SentRefused) {
            return Ok((called, run.nonce.to_owned()));
        }
        self.dropped_no_build = true;
        let dropped = self.call.send.map_or(DROPPED_NO_BUILD_LINE, SendPlan::dropped_line);
        self.takes_the_drop(dropped)?;
        sent.withhold(withheld);
        outputs::marked(sent)?;
        let nonce = payload::run_nonce();
        let again = RunCall {
            words: self.call.words,
            nonce: &nonce,
            sent_digest: None,
            ..*run
        };
        let input = payload::input(&self.run_word(location, &again), sent.manifest.as_deref());
        let called = self.run_call(location, &input, &nonce)?;
        Ok((called, nonce))
    }

    /// The end of a run call that ended at `end`, its last error line `last_error`: a refusal of its inputs or of its
    /// LFS content said in the log ([`inputs::run_refused`], [`lfs::run_refused`]); any other end as it is.
    pub(super) fn refused_end(&mut self, end: End, last_error: Option<&str>) -> End {
        match end {
            End::Refused(FallbackReason::Inputs) => inputs::run_refused(self),
            End::Refused(FallbackReason::Lfs) => lfs::run_refused(self, last_error),
            end => end,
        }
    }

    /// The Godot version `--godot` names for the run, which it uses in place of the versions the repo pins.
    pub(super) fn named_godot(&self) -> Option<Pin> {
        self.call.godot.and_then(Pin::parse)
    }

    /// The `Needs` the preflight sends for the main repository, the first of `trees` ([`Tree::needs`]); for one that
    /// could not be listed, the version `--godot` names alone.
    fn preflight_needs(&self, trees: &[Option<Tree>]) -> Vec<(String, String)> {
        let named = self.named_godot();
        match trees.first().and_then(Option::as_ref) {
            Some(tree) => tree.needs(named, self.godot_command()),
            None => toolchain::routed_needs(None, &[], named, false),
        }
    }

    /// Whether the call runs a Godot console, which the preflight's Godot need and [`Attempt::parity`]'s Godot rule
    /// both read: a run's first word, or any of a warm-up's commands' first words, since a warm-up's call carries none
    /// of its own.
    pub(super) fn godot_command(&self) -> bool {
        match self.call.warmth {
            Warmth::WarmUp { commands, .. } => commands.iter().any(|command| command.first().is_some_and(|word| is_godot_console(word))),
            Warmth::Unasked | Warmth::Consented(_) => self.call.words.first().is_some_and(|word| is_godot_console(word)),
        }
    }

    /// The payload word of the run call `run` to `location`: a warm-up's for a warm-up, else a run's.
    fn run_word(&self, location: &Location, run: &RunCall<'_>) -> String {
        match self.call.warmth {
            Warmth::WarmUp { commands, hash } => payload::warm_word(location, run, &WarmCall { commands, hash }),
            Warmth::Unasked | Warmth::Consented(_) => payload::run_word(location, run),
        }
    }

    /// The ceiling the run call sends a run whose work tree the preflight found new (`new_tree`), raised from the
    /// call's ([`watchdog::cold_ceiling`]); `None` for a tree that is not new, for a warm-up, whose tree is new by
    /// design, and for a critical run, which holds the builder for no longer than it asked.
    fn cold_ceiling(&self, new_tree: bool) -> Option<u64> {
        let warm_up = matches!(self.call.warmth, Warmth::WarmUp { .. });
        (new_tree && !warm_up && !self.call.critical).then(|| watchdog::cold_ceiling(self.call.timeout))
    }

    /// Gives the run call the `raised` ceiling, and the backstop it sets unless the backstop seam gives one, and says
    /// the cold note once ([`cold_line`]): `gate warm` for a run whose repo has warm-up consent and a warm-up file
    /// that parsed.
    fn raise_ceiling(&mut self, raised: u64) {
        self.raised = Some(raised);
        self.limits.command = Duration::from_secs(raised);
        self.limits.backstop = self.backstop_seam.unwrap_or_else(|| watchdog::backstop(raised));
        let warm_up = matches!(self.call.warmth, Warmth::Consented(_));
        self.say(cold_line(self.call.timeout, raised, warm_up));
    }

    /// The hang hint a call watches for until the attempt has said it: the run call's (`run_call`), or the outputs
    /// pull's once the run call heard the box's start marker, from the call's usual p90, which a run whose ceiling was
    /// raised for a new work tree has none of ([`routed_usual`]); `None` for any other call. With
    /// `--test-remote-hint-from-pull` the run call watches for none, and the pull's counts from the pull's start.
    pub(super) fn run_hang(&self, run_call: bool) -> Option<RunHang<'_>> {
        let phase = if run_call {
            if self.hint_from_pull {
                return None;
            }
            HangPhase::Running
        } else {
            let pull = self.pulling?;
            let command_started = self.command_started?;
            HangPhase::Pulling {
                counted_from: if self.hint_from_pull { pull.started } else { command_started },
                pull_started: pull.started,
                bringing: pull.bringing,
            }
        };
        routed_usual(self.call.usual, self.raised.is_some())
            .filter(|_| !self.hang_said)
            .map(|usual| RunHang {
                usual,
                log: self.call.log,
                phase,
                builder: self.call.host(),
            })
    }

    /// The pull's progress the call being made says: the outputs pull's, against the attempt's one count of the periods
    /// the pull said; `None` for every call but an outputs call.
    pub(super) fn pull_watch(&self) -> Option<PullWatch<'_>> {
        self.pulling.map(|pull| PullWatch {
            total: pull.total,
            started: pull.started,
            bringing: pull.bringing,
            every: self.outputs_progress,
            log: self.call.log,
            periods_said: &self.pull_periods_said,
        })
    }

    /// Goes on unless the console interrupt is raised, which ends the attempt as an interrupt.
    pub(in crate::remote) fn go_on(&self) -> Result<(), End> {
        if self.call.interrupt.is_some_and(Interrupt::is_raised) {
            return Err(End::Interrupted);
        }
        Ok(())
    }
}
