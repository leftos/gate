//! The attempt's git calls: the builder's refs, the pushes, and the check of a stuck work volume.

use std::path::Path;
use std::time::{Duration, Instant};

use gate_args::BoxVerb;
use gate_state::FallbackReason;
use gate_win32::Interrupt;

use super::called::{Called, Echo};
use super::feed::CallOnly;
use super::heard::{push_size, seconds};
use super::limits::Watch;
use super::phases::{MOVED_GIT, not_routed, repo_end, who};
use super::preflight::{Volume, builder_stuck_line, volume_line, volume_said};
use super::run_call::git_end;
use super::said::{local_sdk_listing, said_created};
use super::{Attempt, End, Push, Repo, VOLUME_BOUND, short_commit};
use crate::environment::Variables;
use crate::remote::git::{self, Git, GitError};
use crate::remote::parity;
use crate::remote::payload;
use crate::remote::retry::GIT_SSH_FAILED;
use crate::remote::snapshot::{self, Bounded, Snapshot};
use crate::remote::watchdog::{Cut, Kill};

impl Attempt<'_, '_> {
    /// What git writes on standard output for `args` in the worktree, as the bytes it wrote, a call the console
    /// interrupt ends; a failure is the run's to tell apart.
    pub(in crate::remote) fn git_bytes(&self, git: &Git, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.git_bytes_in(Path::new(self.call.root), git, args)
    }

    /// What git writes on standard output for `args` in the worktree `folder`, as [`Attempt::git_bytes`] asks it, a pair's
    /// repository asked at the place git found it at its check ([`Attempt::bound_at`]).
    pub(super) fn git_bytes_in(&self, folder: &Path, git: &Git, args: &[&str]) -> Result<Vec<u8>, GitError> {
        self.git_bytes_within(folder, git, args, None, git::OUTPUT_CAP)
    }

    /// [`Attempt::git_bytes_in`] with the bytes `stdin` fed on git's standard input and its standard output read up to
    /// `cap` bytes, for a call git answers from what it is fed and a caller whose own cap bounds the answer.
    pub(super) fn git_bytes_within(&self, folder: &Path, git: &Git, args: &[&str], stdin: Option<&[u8]>, cap: usize) -> Result<Vec<u8>, GitError> {
        // A run of one repository gives git no variable of its own.
        let set = self.bound_at(folder).map_err(GitError::Failed)?.map_or_default(|bound| bound.variables());
        git.output_bytes_within(&self.git_call(folder, args, &set, stdin), cap)
    }

    /// The attempt's git call in `folder` with `args`, given the variables `set` and fed `stdin`: under the attempt's
    /// git bounds, and ended by the call's console interrupt.
    pub(super) fn git_call<'b>(
        &self,
        folder: &'b Path,
        args: &'b [&'b str],
        set: &'b [(&'b str, &'b std::ffi::OsStr)],
        stdin: Option<&'b [u8]>,
    ) -> git::Call<'b> {
        git::Call {
            set,
            interrupt: self.call.interrupt,
            stdin,
            ..git::Call::bounded(folder, args, self.git)
        }
    }

    /// This PC's newest .NET SDK major, from `--test-local-sdks` when given, else from `dotnet --list-sdks`, read once
    /// a run with the folders of every worktree it sends, a pair's siblings' among them, kept from dotnet's search
    /// ([`local_sdk_listing`]); 0 when no dotnet is found or it lists no SDK. A list that cannot be read is said, and
    /// checks no major; one whose read failed while the console interrupt is raised says nothing and checks no major,
    /// and [`Attempt::parity`] then ends the run as an interrupt. `--test-remote-interrupt-at sdks` raises the interrupt
    /// just before the read.
    pub(super) fn local_major(&mut self) -> u64 {
        if let Some(major) = self.local_major {
            return major;
        }
        let major = self.read_local_major();
        self.local_major = Some(major);
        major
    }

    /// This PC's newest .NET SDK major as [`Attempt::local_major`] reads it, read now.
    fn read_local_major(&mut self) -> u64 {
        if let Some(listing) = self.local_sdks {
            return parity::newest_major(parity::listed(listing).iter().map(String::as_str));
        }
        if let Some(interrupt) = self.call.interrupt.filter(|_| self.raises_at("sdks")) {
            interrupt.raise();
        }
        let call = self.call;
        let worktrees: Vec<&Path> = std::iter::once(Path::new(call.root))
            .chain(call.siblings.iter().map(|sibling| Path::new(sibling.root())))
            .collect();
        match local_sdk_listing(Variables::from_process(), &worktrees, self.dotnet_limit, self.git.drain, call.interrupt) {
            Ok(listing) => parity::newest_major(gate_wire::sdk_versions(&listing)),
            Err(_) if self.call.interrupt.is_some_and(Interrupt::is_raised) => 0,
            Err(error) => {
                let why = String::from(error);
                self.say(format!("gate: cannot read this PC's SDK list: {why}; checking no SDK major"));
                0
            }
        }
    }

    /// Pushes each of `repos`' `snapshots` in order, the main one first, each then saved, under one transfer clock;
    /// the preflight `created` the bare repositories it names just now. The run's push time is the pushes' sum.
    pub(super) fn pushes(&mut self, repos: &[Repo], snapshots: &[Snapshot], created: &[String]) -> Result<(), End> {
        self.each_push(repos, snapshots, created, Self::push)
    }

    /// Makes each push of `repos`' `snapshots` in order through `push`, every one watched by the one transfer clock
    /// started before the first.
    pub(super) fn each_push(
        &mut self,
        repos: &[Repo],
        snapshots: &[Snapshot],
        created: &[String],
        mut push_one: impl FnMut(&mut Self, &Push<'_>, Watch) -> Result<(), End>,
    ) -> Result<(), End> {
        let watch = Watch::Setup(self.limits_for("push"));
        for (at, (repo, snapshot)) in repos.iter().zip(snapshots).enumerate() {
            let push = Push {
                at,
                repo,
                snapshot,
                created: said_created(created, &repo.bare),
            };
            push_one(self, &push, watch)?;
        }
        Ok(())
    }

    /// Asks git again, given no place, where the pair's repository `repo`, at `at` in the run's order, is, once it is
    /// saved: a place other than `bound`'s, the one checked, keeps the run here naming it, as a `core.worktree`, a
    /// `commondir` or a `gitdir:` written while it was held would.
    fn kept_its_place(&self, at: usize, repo: &Repo, bound: Bounded<'_>) -> Result<(), End> {
        let unplaced = Bounded { place: None, ..bound };
        let again = snapshot::place_of(unplaced, self.git, self.call.interrupt);
        let again = again.map_err(|error| repo_end(at, &repo.name, git_end(error)))?;
        if bound.place == Some(&again) {
            Ok(())
        } else {
            Err(not_routed(&who(at, &repo.name), MOVED_GIT))
        }
    }

    /// Pushes one repository's snapshot, its bridge unless its bare repository was created just now, and the PC's
    /// `HEAD` and default branch as `refs/gate-head/<key>` and `refs/gate-base/<key>` when it has them, with no hooks
    /// and no submodules, then saves the local ref and says the push: `gate: pushed snapshot …` for a run of one
    /// repository, `gate: remote pushed snapshot {name} …` for each of a pair's. The run's first push says it as it
    /// starts, `gate: pushing snapshot {8} to {host}`, or `gate: pushing snapshots to {host}` for a pair's. A push that
    /// fails as a connection fails, or that the client killed, is `unreachable`, or `wedged` when the client killed it
    /// stalled and the check of the builder's work volume finds its write stuck; one that fails otherwise is
    /// [`End::PushFailed`], `push`; a sibling's save that fails keeps the run here naming it, the main one's ends the run.
    pub(super) fn push(&mut self, push: &Push<'_>, watch: Watch) -> Result<(), End> {
        self.go_on()?;
        let Push { at, repo, snapshot, created } = *push;
        let (root, key, pair) = (Path::new(&repo.root), self.call.key, !self.call.siblings.is_empty());
        let target = self.transport.push_target(&self.profile(), &repo.on_builder);
        let target = target.map_err(|why| repo_end(at, &repo.name, End::Failed(why)))?;
        // Only the transport's own protocol may carry the push, so no `pushInsteadOf` a repository's config names can
        // turn it into a protocol helper: ssh to a builder, a local path for the test transport's bare repositories.
        // git reads `GIT_ALLOW_PROTOCOL` in place of every `protocol.*.allow`, a repository's own config's among them.
        let protocol = if target.ssh_command.is_some() { "ssh" } else { "file" };
        let mut args: Vec<String> = ["push", "--no-verify", "--no-recurse-submodules", "--progress"].map(str::to_owned).into();
        args.extend(target.receive_pack.iter().map(|pack| format!("--receive-pack={pack}")));
        args.extend(["--".to_owned(), target.url.clone(), format!("+{}:refs/gate/{key}", snapshot.commit)]);
        let bridge = snapshot.bridge.as_deref().filter(|_| !created);
        args.extend(bridge.map(|bridge| format!("+{bridge}:refs/gate-bridge/{key}")));
        if let Some(head) = &snapshot.head {
            args.push(format!("+{head}:refs/gate-head/{key}"));
        }
        if let Some(base) = &snapshot.base {
            args.push(format!("+{}:refs/gate-base/{key}", base.commit));
        }
        let git = Git::find(root).map_err(|why| repo_end(at, &repo.name, End::Failed(why)))?;
        let started = Instant::now();
        let ceiling = self.ceiling.clone();
        let place = self.bound_at(root).map_err(End::Failed)?.and_then(|bound| bound.place).cloned();
        let bound = ceiling.as_deref().map(|ceiling| Bounded {
            root,
            ceiling,
            place: place.as_ref(),
        });
        // A run of one repository gives git no variable of its own.
        let variables = bound.map_or_default(|bound| bound.variables());
        let ssh_command = target.ssh_command.as_deref().map(|ssh| ("GIT_SSH_COMMAND", std::ffi::OsStr::new(ssh)));
        let allowed = ("GIT_ALLOW_PROTOCOL", std::ffi::OsStr::new(protocol));
        let set: Vec<(&str, &std::ffi::OsStr)> = ssh_command.into_iter().chain([allowed]).chain(variables.iter().copied()).collect();
        // Said once, before the run's first push call: a pair's two pushes say one line between them.
        if at == 0 {
            let line = if pair {
                format!("gate: pushing snapshots to {}", self.call.host())
            } else {
                format!("gate: pushing snapshot {} to {}", short_commit(&snapshot.commit), self.call.host())
            };
            self.say(line);
        }
        let (mut called, _) = self.with_retry(GIT_SSH_FAILED, |attempt| {
            attempt.git_started(git.command(root), &args, &set, Echo::Progress, watch)
        })?;
        let size = push_size(&called.lines);
        // Read before the call's lines join the attempt's: a push that failed as a connection fails, by the rules a
        // transfer or a call before the banner is retried on, is `unreachable`, worth another builder; any other
        // failure is the push's own, carrying whether git said its promisor remote could not give an object.
        let failed = (called.status != 0).then(|| {
            if called.transfer_failed(GIT_SSH_FAILED) || called.before_the_banner(GIT_SSH_FAILED) {
                End::Refused(FallbackReason::Unreachable)
            } else {
                End::PushFailed {
                    promisor: called.said().any(|line| line.contains("promisor remote")),
                }
            }
        });
        self.lines.append(&mut called.lines);
        self.not_started_if_killed("the push", &called)?;
        if let Some(end) = failed {
            let of = if pair { format!(" of {}", repo.name) } else { String::new() };
            self.say(format!(
                "gate: pushing the snapshot{of} to {} failed (status {})",
                target.url, called.status
            ));
            return Err(end);
        }
        // A commit stage's staged tree is never saved: no later run's bridge builds on it.
        if !matches!(self.sent(at), snapshot::Sent::Staged(_)) {
            let reference = snapshot::snapshot_ref(key, self.call.builder.id.as_deref());
            let saved = snapshot::save(root, &variables, &reference, &snapshot.commit, self.git);
            saved.map_err(|error| repo_end(at, &repo.name, git_end(error)))?;
        }
        // The push is timed to its save; the check of where git finds the repository is not part of it.
        let took = started.elapsed();
        if let Some(bound) = bound {
            self.kept_its_place(at, repo, bound)?;
        }
        self.pushed(repo, &snapshot.commit, &size, took);
        Ok(())
    }

    /// Adds `took`, the time of the push of `repo`'s `commit` of `size`, to the run's push time, the pushes' sum, and
    /// says the push.
    pub(super) fn pushed(&mut self, repo: &Repo, commit: &str, size: &str, took: Duration) {
        self.split.push += took;
        let short = short_commit(commit);
        let line = if self.call.siblings.is_empty() {
            format!("gate: pushed snapshot {short} in {} s ({size})", seconds(took))
        } else {
            format!("gate: remote pushed snapshot {} {short} in {} s ({size})", repo.name, seconds(took))
        };
        self.say(line);
    }

    /// Ends the call `what`, a preflight or a push, that the client killed as the fallback `unreachable`, or `wedged`
    /// when the kill came from a stall and a check of the builder's work volume finds its write stuck: the command
    /// never started, so nothing is stopped. Its line names the builder unreachable, not the kill: the run goes on here
    /// with the same log, whose verdict would read a kill line as its own. The check says so when the volume answers,
    /// and no evidence keeps the line as it was. The outcome says the cut ([`RemoteOutcome::setup_cut`]).
    pub(super) fn not_started_if_killed(&mut self, what: &str, called: &Called) -> Result<(), End> {
        let Some(cut) = called.cut else {
            return Ok(());
        };
        let volume = if matches!(cut, Cut::Watchdog(Kill::Stalled)) {
            self.volume_judged()?
        } else {
            Volume::Unknown
        };
        let line = volume_line(self.call.host(), what, cut, volume);
        self.say(line);
        self.noted(called);
        let reason = if volume == Volume::Stuck {
            FallbackReason::Wedged
        } else {
            FallbackReason::Unreachable
        };
        self.setup_cut = true;
        Err(End::Refused(reason))
    }

    /// Whether one check of the builder's work volume ([`Attempt::volume_judged`]), made after the run call or an outputs
    /// fetch was cut for a stall, finds its write stuck, which is said so the cut is not read as the command's
    /// ([`builder_stuck_line`]); a volume that answers and no evidence say nothing. `Err` only for the interrupt.
    pub(in crate::remote) fn builder_stuck(&mut self) -> Result<bool, End> {
        let stuck = self.volume_judged()? == Volume::Stuck;
        if stuck {
            self.say(builder_stuck_line(self.call.host()));
        }
        Ok(stuck)
    }

    /// One check of the builder's work volume, `gate box volume`, made after a call to it stalled: a write the
    /// box has said stuck stays on its write past the box's own window, so the call is cut at [`VOLUME_BOUND`], which a
    /// Ctrl+C still ends. Its lines join the attempt's and its problem is noted; the call is never made again. `Err`
    /// only for the interrupt; a failed call says why on the log alone and is no evidence either way.
    fn volume_judged(&mut self) -> Result<Volume, End> {
        self.go_on()?;
        let root = self.profile().root().to_owned();
        let input = payload::input(&payload::volume_word(&root), None);
        let watch = Watch::Deadline(VOLUME_BOUND);
        let raise = self.raises_at("volume");
        match self.ssh(BoxVerb::Volume, Echo::LogOnly, watch, raise, CallOnly::plain(input)) {
            Ok(mut called) => {
                let volume = volume_said(&called);
                self.lines.append(&mut called.lines);
                self.noted(&called);
                Ok(volume)
            }
            Err(End::Failed(why)) => {
                self.logged(&format!("gate: the check of the builder's work volume was not made: {why}"));
                Ok(Volume::Unknown)
            }
            Err(End::Interrupted) => Err(End::Interrupted),
            Err(_) => Ok(Volume::Unknown),
        }
    }
}
