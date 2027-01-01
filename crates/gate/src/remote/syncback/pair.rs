//! A pair's sync-back, all or nothing: every repository fetched, judged and compared before any is written.

use std::path::{Path, PathBuf};
use std::time::Instant;

use gate_router::escaped;

use super::compare::changed;
use super::fetched::{Back, Brought, Quarantine, Source, brought, cleared, has_back};
use super::{
    BackChange, BackCommit, NOT_APPLIED, SEE_ABOVE, Synced, Target, Verdict, Worktree, after_keep, applied, changed_names, git_call, in_repo, keep,
    locked, never_written, not_applied, other_changes_line, remove, removed_or_said, short, sync_back_ended_line, syncing_line, unmoved_line,
    written_patch,
};
use crate::remote::client::{Attempt, End};
use crate::remote::worktree_lock::{self, Folder, Opened};

/// One repository of a pair with a back commit the box's line names: where it stands in the pair, its target, and the
/// commit.
struct Repo<'t, 'c> {
    at: usize,
    target: &'t Target<'t>,
    commit: &'c str,
}

/// How far a pair's repository got with its back commit: fetched into its quarantine; taken, as the commit the line
/// named and made from its snapshot; moved into its store; or lost, its objects kept in the quarantine by a move that
/// failed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    Fetched,
    Taken,
    Moved,
    Lost,
}

/// A pair's repository whose back commit was fetched: its worktree, the commit, its quarantine, how far it got, whether
/// it may be applied, the paths it changes once its listing passed, and the patch once written.
struct Fetched<'t> {
    worktree: Worktree<'t>,
    commit: String,
    quarantine: Quarantine,
    held: Held,
    ready: bool,
    changes: Vec<BackChange>,
    patch: Option<PathBuf>,
    /// The paths of the worktree that differ from its snapshot, at its check.
    local: usize,
    /// The worktree's git folder, once its check read it.
    folder: Option<PathBuf>,
}

impl Fetched<'_> {
    /// The repository's name in the pair.
    fn name(&self) -> &str {
        self.worktree.target.name
    }
}

/// The sync-back of a pair, all or nothing: only the back commits the box's line `back_commits` names are fetched, and
/// only when it names the pair's repositories in order; else nothing is applied anywhere, the line saying so said, and
/// a passing run ends 1. The box's `failed` line, its failure said already, and a line naming no back commit apply
/// nothing and end the run as `status`.
/// First, no worktree lock held, each repository with a back commit is fetched in pair order and the commit checked as a
/// single one's is ([`all_brought`]). Then, under the locks of the worktrees whose commit was taken, each commit's paths
/// are checked and its objects moved in, and the worktree of each that passed is compared with its snapshot, once. Every
/// repository refused or ignored is said by the check that refused it, and any refusal applies nothing, keeps every back
/// commit, and ends a passing run as 1. Otherwise every patch is written and checked, and only then, the interrupt
/// looked at once, each is applied in pair order. The folders of the worktrees with a back commit are open throughout;
/// each quarantine and any patch left goes once the locks are let go.
/// Its step's start line is said before the first named repository's work and its end line after the last, whatever
/// happened; a line naming no repository says neither.
pub(super) fn pair(attempt: &mut Attempt<'_, '_>, targets: &[Target<'_>], back_commits: Option<&[BackCommit]>, status: i64) -> Result<Synced, End> {
    attempt.go_on()?;
    let unchanged = Synced {
        end: End::Status(status),
        reason: None,
    };
    if back_commits.is_some_and(<[BackCommit]>::is_empty) {
        return Ok(unchanged);
    }
    let Some(commits) = back_commits.and_then(|named| named_commits(targets, named)) else {
        attempt.say(format!("{NOT_APPLIED}the builder did not say which commits it made"));
        return Ok(not_applied(status));
    };
    // A repository the box called `none` changed nothing there: each says so in pair order, before the step opens.
    for (target, commit) in targets.iter().zip(&commits) {
        if commit.is_none() {
            attempt.say(pair_unchanged_line(target.name, attempt.call.host()));
        }
    }
    let backed: Vec<Repo<'_, '_>> = targets
        .iter()
        .zip(&commits)
        .enumerate()
        .filter_map(|(at, (target, commit))| commit.map(|commit| Repo { at, target, commit }))
        .collect();
    if backed.is_empty() {
        return Ok(unchanged);
    }
    attempt.say(syncing_line(attempt.call.host()));
    let started = Instant::now();
    let end = (|| -> Result<Synced, End> {
        let worktrees: Vec<Folder<'_>> = backed.iter().map(|repo| repo.target.folder()).collect();
        let folders = worktree_lock::opened(attempt.call.state, &worktrees)?;
        let mut fetched = Vec::with_capacity(backed.len());
        let end = pair_phases(attempt, (&backed, &folders), &mut fetched, status);
        for repo in &mut fetched {
            if let Some(patch) = repo.patch.take() {
                // The end stands; a patch that cannot be removed after it is the lesser problem.
                drop(remove(&patch));
            }
            cleared(attempt, &repo.quarantine);
        }
        end
    })();
    attempt.say(sync_back_ended_line(attempt.call.host(), started.elapsed()));
    end
}

/// The commit the box's line `named` gives each of `targets`, in order, `None` for one it calls `none`; `None` when it
/// does not name exactly the pair's repositories in their order.
fn named_commits<'c>(targets: &[Target<'_>], named: &'c [BackCommit]) -> Option<Vec<Option<&'c str>>> {
    let same = named.len() == targets.len() && named.iter().zip(targets).all(|((name, _), target)| name == target.name);
    same.then(|| named.iter().map(|(_, commit)| commit.as_deref()).collect())
}

/// The phases of a pair's sync-back for the repositories `backed`, whose worktrees' open folders are `folders`, each
/// fetched one pushed onto `fetched`: the fetches ([`all_brought`]), then, under the locks of the worktrees whose commit
/// was taken, the checks and the writes ([`pair_received`]). With no commit taken, or once interrupted, no lock is asked
/// for.
fn pair_phases<'t>(
    attempt: &mut Attempt<'_, '_>,
    (backed, folders): (&[Repo<'t, '_>], &[Opened]),
    fetched: &mut Vec<Fetched<'t>>,
    status: i64,
) -> Result<Synced, End> {
    let ready = all_brought(attempt, backed, fetched, status);
    if let Err(End::Interrupted) = ready {
        return Err(kept_all_after(attempt, fetched, End::Interrupted));
    }
    let taken: Vec<&Target<'_>> = fetched
        .iter()
        .filter(|repo| repo.held == Held::Taken)
        .map(|repo| repo.worktree.target)
        .collect();
    if taken.is_empty() {
        return ready.map(|_| not_applied(status));
    }
    match locked(attempt, folders, &taken) {
        Ok(_locks) => pair_received(attempt, fetched, ready, status),
        Err(refused) => Err(unlocked_end(attempt, fetched, refused, ready.err())),
    }
}

/// How a pair whose worktree locks could not be had, for `refused`, ends: every back commit taken kept, and the run's end
/// `refused`; or `earlier`, the failure that stopped the fetches, once the lock's reason is said. An interrupt of the
/// wait is the end whatever came before it.
fn unlocked_end(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>], refused: End, earlier: Option<End>) -> End {
    let end = match (refused, earlier) {
        (End::Failed(why), Some(earlier)) => {
            attempt.say(format!("{NOT_APPLIED}{why}"));
            earlier
        }
        (refused, _) => refused,
    };
    kept_all_after(attempt, fetched, end)
}

/// The part of a pair's sync-back made under its worktree locks: the checks of each back commit taken ([`all_judged`]),
/// the one comparison of each worktree whose commit passed, a refused sibling's beside it included ([`all_compared`]),
/// and, when neither refused any and `ready` says every fetch brought its commit, the writes. A step that fails or is
/// interrupted keeps every back commit taken so far ([`kept_all_after`]).
fn pair_received(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>], ready: Result<bool, End>, status: i64) -> Result<Synced, End> {
    let judged = all_judged(attempt, fetched, ready);
    match all_compared(attempt, fetched, judged) {
        Ok(true) => {}
        Ok(false) => return refused_pair(attempt, fetched, status),
        Err(failed) => return Err(kept_all_after(attempt, fetched, failed)),
    }
    match applied_pair(attempt, fetched) {
        Ok(()) => Ok(Synced {
            end: End::Status(status),
            reason: None,
        }),
        Err(failed) => Err(kept_all_after(attempt, fetched, failed)),
    }
}

/// Fetches the back commit of each repository of `backed` in pair order ([`pair_brought`]): whether every one was taken. A
/// failure stops the fetches and is the result, the repositories before it on `fetched` all the same.
fn all_brought<'t>(attempt: &mut Attempt<'_, '_>, backed: &[Repo<'t, '_>], fetched: &mut Vec<Fetched<'t>>, status: i64) -> Result<bool, End> {
    let mut ready = true;
    for repo in backed {
        ready &= pair_brought(attempt, repo, fetched, status)?;
    }
    Ok(ready)
}

/// Fetches the back commit of one repository `repo` of a pair: whether it was taken, as the commit the box's line named
/// and made from the worktree's snapshot. One the builder does not advertise as the line's commit is not fetched; else
/// it is fetched into a quarantine of its own, named for its place in the pair, and pushed onto `fetched` however that
/// ends. A commit not advertised, a fetch that was stopped and a commit not made from the snapshot each say their line.
fn pair_brought<'t>(attempt: &mut Attempt<'_, '_>, repo: &Repo<'t, '_>, fetched: &mut Vec<Fetched<'t>>, status: i64) -> Result<bool, End> {
    let worktree = Worktree::of(repo.target, true)?;
    let source = Source::of(attempt, &worktree)?;
    let remote = source.remote(repo.target);
    if has_back(attempt, &worktree, &remote)?.as_deref() != Some(repo.commit) {
        attempt.say(worktree.said(unadvertised_line(repo.commit)));
        return Ok(false);
    }
    let quarantine = Quarantine::of_run(attempt, &worktree, &format!("-{}", repo.at))?;
    let back = Back {
        commit: repo.commit,
        quarantine: &quarantine,
    };
    let brought = brought(attempt, &worktree, &remote, &back, status);
    let taken = matches!(brought, Ok(Brought::Ours));
    if let Ok(Brought::Ignored(said)) = &brought {
        attempt.say(worktree.said(said.clone()));
    }
    fetched.push(Fetched {
        worktree,
        commit: repo.commit.to_owned(),
        quarantine,
        held: if taken { Held::Taken } else { Held::Fetched },
        ready: false,
        changes: Vec::new(),
        patch: None,
        local: 0,
        folder: None,
    });
    brought.map(|_| taken)
}

/// Checks each back commit of `fetched` that was taken ([`judged`]), `ready` being what the fetches came to: whether every
/// one was taken and passed. The first failure, of a fetch or of a check, is the result, and a later one is said naming
/// its repository; an interrupt ends the checks.
fn all_judged(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>], mut ready: Result<bool, End>) -> Result<bool, End> {
    for repo in fetched.iter_mut().filter(|repo| repo.held == Held::Taken) {
        ready = match (judged(attempt, repo), ready) {
            (Ok(fine), Ok(ready)) => Ok(fine && ready),
            (Ok(_), failed) => failed,
            (Err(End::Interrupted), _) => return Err(End::Interrupted),
            (Err(failed), Ok(_)) => Err(failed),
            (Err(failed), earlier) => {
                said_beside(attempt, &repo.worktree, failed)?;
                earlier
            }
        };
    }
    ready
}

/// Compares each repository of `fetched` that passed its checks with its snapshot, `judged` being what the checks came to:
/// whether every one may be applied. After a failure they are still compared ([`compared_beside_failure`]) before it
/// ends the run; an interrupt compares nothing more.
fn all_compared(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>], judged: Result<bool, End>) -> Result<bool, End> {
    match judged {
        Ok(ready) => Ok(unchanged_since(attempt, fetched)? && ready),
        Err(End::Interrupted) => Err(End::Interrupted),
        Err(failed) => {
            compared_beside_failure(attempt, fetched)?;
            Err(failed)
        }
    }
}

/// Compares each repository of `fetched` that passed its checks with its snapshot when another's fetch or check failed,
/// which ends the run whatever is found here: a refusal says its line, and so does a comparison that itself fails,
/// naming the repository. Only an interrupt is this function's own end.
fn compared_beside_failure(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>]) -> Result<(), End> {
    for repo in fetched.iter_mut().filter(|repo| repo.ready) {
        if let Err(failed) = compared(attempt, repo) {
            said_beside(attempt, &repo.worktree, failed)?;
        }
    }
    Ok(())
}

/// Says the failure `failed` of a step in `worktree`, naming its repository, beside the earlier one that ends the run; any
/// other end is handed back.
fn said_beside(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, failed: End) -> Result<(), End> {
    match failed {
        End::Failed(why) => {
            attempt.say(worktree.said(format!("{NOT_APPLIED}{why}")));
            Ok(())
        }
        ended => Err(ended),
    }
}

/// Whether the back commit `repo` took may be applied, its worktree not compared yet: touching nothing a sync-back never
/// writes ([`never_written`]), and its objects moved in. A refusal, and objects that cannot be moved in, each say their
/// line naming the repository.
fn judged(attempt: &mut Attempt<'_, '_>, repo: &mut Fetched<'_>) -> Result<bool, End> {
    let back = Back {
        commit: &repo.commit,
        quarantine: &repo.quarantine,
    };
    let refused = match never_written(attempt, &repo.worktree, &back)? {
        Verdict::Refused(said) => Some(said),
        Verdict::Allowed(changes) => {
            repo.changes = changes;
            None
        }
    };
    let name = repo.worktree.target.name;
    if let Err(unmoved) = repo.quarantine.moved_in(repo.quarantine.wait, || {}) {
        repo.held = Held::Lost;
        attempt.say(in_repo(&unmoved_line(&unmoved), name));
        return Ok(false);
    }
    repo.held = Held::Moved;
    if let Some(said) = refused {
        attempt.say(in_repo(&said, name));
        return Ok(false);
    }
    repo.ready = true;
    Ok(true)
}

/// The line said for a back commit `back` the box's line named but the builder does not advertise.
fn unadvertised_line(back: &str) -> String {
    format!("{NOT_APPLIED}the builder does not have the commit it named ({})", short(back))
}

/// Whether every worktree of `fetched` whose repository passed its checks may take its back commit: the pair's one
/// comparison of each ([`compared`]), made after every fetch and before any write. One the checks refused is not
/// compared.
fn unchanged_since(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>]) -> Result<bool, End> {
    let mut unchanged = true;
    for repo in fetched.iter_mut().filter(|repo| repo.ready) {
        unchanged &= compared(attempt, repo)?;
    }
    Ok(unchanged)
}

/// Whether the worktree of `repo` may take its back commit, compared with its snapshot now, its other changed paths
/// recorded for its log line; one that may not is refused, its line naming the repository.
fn compared(attempt: &mut Attempt<'_, '_>, repo: &mut Fetched<'_>) -> Result<bool, End> {
    let back = Back {
        commit: &repo.commit,
        quarantine: &repo.quarantine,
    };
    let checked = changed(attempt, &repo.worktree, &back, &repo.changes)?;
    repo.local = checked.local;
    repo.folder = Some(checked.folder);
    if let Some(said) = checked.refused {
        attempt.say(repo.worktree.said(said));
        repo.ready = false;
    }
    Ok(repo.ready)
}

/// How a pair one of whose back commits was refused or ignored ends: every taken back commit kept, the repositories
/// that could have been applied said, and a passing run as 1. A keep that fails is the run's failure.
fn refused_pair(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>], status: i64) -> Result<Synced, End> {
    keep_all(attempt, fetched).map_err(End::Failed)?;
    let untouched: Vec<&str> = fetched.iter().filter(|repo| repo.ready).map(Fetched::name).collect();
    if !untouched.is_empty() {
        attempt.say(untouched_line(&untouched));
    }
    Ok(not_applied(status))
}

/// Writes and checks every repository's patch, and only then, the interrupt looked at once, applies each in pair
/// order, and says each repository's synced line. A failure names the repository, and a failed apply also the ones
/// applied and not.
fn applied_pair(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>]) -> Result<(), End> {
    for repo in fetched.iter_mut() {
        let back = Back {
            commit: &repo.commit,
            quarantine: &repo.quarantine,
        };
        let patch = written_patch(attempt, &repo.worktree, &back, repo.folder.as_deref())?;
        let patch = repo.patch.insert(patch);
        apply_checked(attempt, &repo.worktree, patch)?;
    }
    if let Some(interrupt) = attempt.call.interrupt.filter(|_| attempt.raises_at("apply")) {
        interrupt.raise();
    }
    attempt.go_on()?;
    for (at, repo) in fetched.iter().enumerate() {
        if let Some(patch) = &repo.patch {
            applied(attempt, &repo.worktree, patch).map_err(|failed| write_failed(failed, fetched, at))?;
        }
    }
    pair_said(attempt, fetched);
    for repo in fetched.iter_mut() {
        if let Some(patch) = repo.patch.take() {
            removed_or_said(attempt, &patch);
        }
    }
    Ok(())
}

/// Says each repository's synced line, and the log-only line counting the other files changed here for a repository
/// that applied beside any.
fn pair_said(attempt: &mut Attempt<'_, '_>, fetched: &[Fetched<'_>]) {
    for repo in fetched {
        attempt.say(pair_synced_line(&changed_names(&repo.changes), repo.name()));
        if let Some(line) = other_changes_line(&repo.worktree, repo.local) {
            attempt.logged(&line);
        }
    }
}

/// Checks that the patch `patch` applies to the worktree, as [`applied`] would apply it, writing nothing; a failure
/// names the repository and says nothing was applied.
fn apply_checked(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, patch: &Path) -> Result<(), End> {
    let shown = patch.display().to_string();
    let check = ["-c", "core.protectNTFS=true", "apply", "--check", "--whitespace=nowarn", "--", &shown];
    git_call(attempt, worktree, &check, &[]).map(drop).map_err(|failed| match failed {
        End::Failed(why) => End::Failed(format!(
            "git apply --check failed in {} ({why}); nothing was applied",
            escaped(worktree.target.name)
        )),
        other => other,
    })
}

/// The failure of the apply of `fetched`'s repository at `at`, `failed`, naming it, the repositories applied before it
/// and the ones not applied, it among them.
fn write_failed(failed: End, fetched: &[Fetched<'_>], at: usize) -> End {
    let End::Failed(why) = failed else {
        return failed;
    };
    let (before, after) = fetched.split_at(at);
    let names = |repos: &[Fetched<'_>]| repos.iter().map(|repo| escaped(repo.name())).collect::<Vec<_>>().join(", ");
    let applied = if before.is_empty() { "none".to_owned() } else { names(before) };
    let failing = after.first().map_or_default(Fetched::name);
    End::Failed(format!(
        "git apply failed in {} ({why}); applied: {applied}; not applied: {}",
        escaped(failing),
        names(after)
    ))
}

/// How a pair's sync-back that a step ended at `failed` ends once every back commit taken is kept, as [`after_keep`]
/// decides, its line said; `failed` as it is when none was taken.
fn kept_all_after(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>], failed: End) -> End {
    if !fetched.iter().any(|repo| matches!(repo.held, Held::Taken | Held::Moved)) {
        return failed;
    }
    let kept = keep_all(attempt, fetched);
    let see = fetched
        .first()
        .map_or_default(|repo| format!("see git diff in each repo at {}", repo.worktree.target.kept));
    let (end, said) = after_keep(failed, kept, &see);
    if let Some(line) = said {
        attempt.say(line);
    }
    end
}

/// Keeps every taken back commit of `fetched` at its worktree's `refs/gate-remote/<key>-back`, its objects moved in
/// first where they are not yet; objects that cannot be moved in are said, named, and not kept. Why the first that could
/// not be kept was not.
fn keep_all(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>]) -> Result<(), String> {
    let mut first = None;
    for repo in fetched.iter_mut() {
        if repo.held == Held::Taken {
            match repo.quarantine.moved_in(repo.quarantine.wait, || {}) {
                Ok(()) => repo.held = Held::Moved,
                Err(unmoved) => {
                    repo.held = Held::Lost;
                    attempt.say(in_repo(&unmoved_line(&unmoved), repo.worktree.target.name));
                    first.get_or_insert_with(|| SEE_ABOVE.to_owned());
                }
            }
        }
        if repo.held == Held::Moved
            && let Err(why) = keep(attempt, &repo.worktree, &repo.commit)
        {
            first.get_or_insert(why);
        }
    }
    first.map_or(Ok(()), Err)
}

/// The line said for the repositories `untouched` of a pair, which could have been applied but were not.
fn untouched_line(untouched: &[&str]) -> String {
    let shown: Vec<String> = untouched.iter().map(|name| escaped(name)).collect();
    format!(
        "gate: remote changes not applied to {} either: a sync-back of a pair is all or nothing",
        shown.join(", ")
    )
}

/// The line said for the changes applied to the pair's repository `name`, as [`synced_line`](super::synced_line) says them.
fn pair_synced_line(names: &[String], name: &str) -> String {
    let shown: Vec<String> = names.iter().map(|name| escaped(name)).collect();
    format!("gate: synced back {} file(s) in {}: {}", names.len(), escaped(name), shown.join(", "))
}

/// The line a sync-back of a pair says for `name`, a repository whose back commit the box called `none` on `builder`.
pub(super) fn pair_unchanged_line(name: &str, builder: &str) -> String {
    format!(
        "gate: the command changed no tracked file in {} on {builder}; nothing to bring back",
        escaped(name)
    )
}
