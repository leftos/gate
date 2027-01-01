//! The sync-back of a commit stage: its hooks' fixes checked against the index, then applied or refused.

use std::ffi::OsStr;
use std::path::Path;
use std::time::Instant;

use gate_router::escaped;

#[cfg(test)]
use super::PatchHook;
use super::fetched::{Back, Brought, Quarantine, Remote, Source, brought, cleared, has_back};
use super::{
    BackChange, Synced, Target, Verdict, Worktree, changed_names, escaped_end, git_call, keep, kept_after, line, locked, locked_call, never_written,
    not_passing, remove, removed_or_said, see_diff, sync_back_ended_line, syncing_line, unmoved_line, written_patch,
};
use crate::commit::forward::Checked;
use crate::remote::client::{Attempt, End};
use crate::remote::snapshot;
use crate::remote::worktree_lock::{self, Folder, Opened};

/// How a commit stage's sync-back ended, which the commit's run reads to choose what comes next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Staged {
    /// The hooks passed, and their fixes to this many files were applied to the index and the worktree.
    Applied(usize),
    /// The hooks passed and changed nothing.
    Clean,
    /// The hooks passed but the stage was refused before any write to the index or the worktree; its line was said.
    Refused,
    /// The hooks failed with `status`; what became of their fixes.
    HooksFailed { status: i64, fixes: Fixes },
    /// Writing the fixes failed after every check passed, for hooks that ended `status`; its line was said, and the
    /// fixes are kept unless that line says they could not be.
    ApplyFailed { status: i64 },
}

/// What became of the fixes of hooks that failed: there were none, they are in the worktree, unstaged, or they are kept
/// at the run's `-back` ref, their line said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fixes {
    None,
    Worktree,
    Kept,
}

/// A commit stage's end and the run's end beside it.
type StageEnd = (Staged, End);

#[cfg(test)]
thread_local! {
    /// What a test does with a stage's patch once the stage tried to write its fixes, before the patch is removed.
    pub(super) static AFTER_STAGE_WRITE: std::cell::RefCell<Option<PatchHook>> = const { std::cell::RefCell::new(None) };
}

/// The sync-back of a commit stage for `targets`, the main repository first: each sibling whose hooks changed it refuses
/// the stage, its back commit kept; then the main repository's fixes are checked and applied ([`stage_main`]) under its
/// worktree's lock. A sibling's worktree is neither read nor written, so its lock is not taken; every target's folder is
/// open throughout. How the stage ended is left on the attempt ([`Attempt::staged`]); the run's end is the hooks'
/// `status`, a passing one as 1 when the stage was refused or its apply failed. Its step's start line and end line are
/// said around it, whatever happened.
pub(super) fn stage(attempt: &mut Attempt<'_, '_>, targets: &[Target<'_>], status: i64) -> Result<Synced, End> {
    attempt.go_on()?;
    let Some((main, siblings)) = targets.split_first() else {
        return Err(End::Failed("a commit stage has no repository to sync back".to_owned()));
    };
    let call = attempt.call;
    let worktrees: Vec<Folder<'_>> = targets.iter().map(Target::folder).collect();
    attempt.say(syncing_line(call.host()));
    let started = Instant::now();
    let ended = (|| -> Result<StageEnd, End> {
        let folders = worktree_lock::opened(call.state, &worktrees)?;
        for sibling in siblings {
            if let Some(refused) = sibling_changed(attempt, sibling, status)? {
                return Ok(refused);
            }
        }
        stage_main(attempt, main, &folders, status)
    })();
    attempt.say(sync_back_ended_line(call.host(), started.elapsed()));
    let (staged, end) = ended?;
    attempt.staged = Some(staged);
    Ok(Synced { end, reason: None })
}

/// Fetches the back commit `advertised` into a quarantine of its own and gives it to `act` when it is the one advertised
/// and was made from the worktree's snapshot; a stale one is said and is `None` to `act`, as no back commit is. A fetch
/// stopped at its cap or its ceiling refuses the stage. The quarantine goes however it ended, once `act` let any lock it
/// took go, unless a move that failed kept it.
fn fetched_back(
    attempt: &mut Attempt<'_, '_>,
    (worktree, remote): (&Worktree<'_>, &Remote<'_>),
    advertised: &str,
    status: i64,
    act: impl FnOnce(&mut Attempt<'_, '_>, Option<&Back<'_>>) -> Result<Option<StageEnd>, End>,
) -> Result<Option<StageEnd>, End> {
    let quarantine = Quarantine::of_run(attempt, worktree, "")?;
    let back = Back {
        commit: advertised,
        quarantine: &quarantine,
    };
    let ended = brought(attempt, worktree, remote, &back, status).and_then(|brought| match brought {
        Brought::Stopped(end) => Ok(Some((refused(status, Fixes::None), end))),
        Brought::Ignored(said) => {
            attempt.say(said);
            act(attempt, None)
        }
        Brought::Ours => act(attempt, Some(&back)),
    });
    cleared(attempt, &quarantine);
    ended
}

/// How a stage whose sibling `target` holds a back commit ends: refused, the commit kept at the sibling's `-back` ref;
/// `None` when the sibling's hooks changed nothing.
fn sibling_changed(attempt: &mut Attempt<'_, '_>, target: &Target<'_>, status: i64) -> Result<Option<StageEnd>, End> {
    let worktree = Worktree::of(target, true)?;
    let source = Source::of(attempt, &worktree)?;
    let remote = source.remote(target);
    let Some(advertised) = has_back(attempt, &worktree, &remote)? else {
        return Ok(None);
    };
    fetched_back(attempt, (&worktree, &remote), &advertised, status, |attempt, back| {
        let Some(back) = back else {
            return Ok(None);
        };
        let said = format!(
            "gate: commit refused: a sibling's hooks changed {}; the fixes are kept at {}",
            escaped(target.name),
            target.kept
        );
        Ok(Some(stage_refused_end(attempt, &worktree, back, said, status)))
    })
}

/// The main repository's part of a commit stage: its back commit, when the builder holds one, is fetched with no lock
/// held, and the stage is then ended under the lock of its worktree, one of `folders`, whether there is one or not
/// ([`stage_locked`]).
fn stage_main(attempt: &mut Attempt<'_, '_>, target: &Target<'_>, folders: &[Opened], status: i64) -> Result<StageEnd, End> {
    let worktree = Worktree::of(target, false)?;
    let source = Source::of(attempt, &worktree)?;
    let remote = source.remote(target);
    let fetched = match has_back(attempt, &worktree, &remote)? {
        Some(advertised) => fetched_back(attempt, (&worktree, &remote), &advertised, status, |attempt, back| {
            stage_locked(attempt, &worktree, folders, back, status).map(Some)
        })?,
        None => None,
    };
    match fetched {
        Some(ended) => Ok(ended),
        None => stage_locked(attempt, &worktree, folders, None, status),
    }
}

/// Ends a commit stage under the lock of the main worktree, one of `folders`: its back commit `back`, when there is one
/// made from this snapshot, is checked and applied ([`stage_receive`]); with none, the checks that the worktree's `HEAD`
/// and index are still the snapshot's run all the same ([`stage_unchanged`]). A lock that cannot be had, or a wait for it
/// that was interrupted, keeps `back` and is the run's end.
fn stage_locked(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    folders: &[Opened],
    back: Option<&Back<'_>>,
    status: i64,
) -> Result<StageEnd, End> {
    let _locks = locked(attempt, folders, &[worktree.target]).map_err(|failed| match back {
        Some(back) => kept_after(attempt, worktree, back, failed),
        None => failed,
    })?;
    let ended = match back {
        Some(back) => stage_receive(attempt, worktree, back, status)?,
        None => stage_unchanged(attempt, worktree, status)?,
    };
    if matches!(ended.0, Staged::Applied(_) | Staged::Clean) {
        // The stage's end stands whatever becomes of its checked tree: one that cannot be read is carried as why, and
        // the commit's child runs the local hooks again. An interrupt leaves nothing checked, the fixes being written
        // already: the run sees the raised interrupt once the stage ends and starts no commit.
        attempt.checked = match checked_of(attempt, worktree) {
            Ok(checked) => Some(Ok(checked)),
            Err(End::Failed(why)) => Some(Err(why)),
            Err(End::Interrupted) => None,
            Err(other) => return Err(other),
        };
    }
    Ok(ended)
}

#[cfg(test)]
thread_local! {
    /// What a test does with a stage's worktree root just before its checked tree is read.
    pub(super) static BEFORE_CHECKED_TREE: std::cell::RefCell<Option<PatchHook>> = const { std::cell::RefCell::new(None) };
}

/// What a stage whose hooks passed checked, read under its worktree lock once its fixes, if any, were written: the
/// `HEAD` it sent, and the checked tree, `git write-tree` of a fresh copy of the worktree's index, never the real one.
fn checked_of(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>) -> Result<Checked, End> {
    #[cfg(test)]
    BEFORE_CHECKED_TREE.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook(worktree.root());
        }
    });
    let Some(head) = worktree.target.snapshot.head.clone() else {
        return Err(End::Failed("a commit stage's snapshot names no HEAD".to_owned()));
    };
    let copy = snapshot::IndexCopy::made(worktree.root(), attempt.git, attempt.call.interrupt).map_err(escaped_end)?;
    let set = [("GIT_INDEX_FILE", copy.path().as_os_str())];
    let tree = line(attempt, worktree, &["write-tree"], &set);
    let removed = copy.removed().map_err(escaped_end);
    let tree = tree?;
    removed?;
    Ok(Checked { head, tree })
}

/// How a stage whose hooks ended `status` is refused: refused when they passed, and their failure with what became of
/// their `fixes` when they failed.
fn refused(status: i64, fixes: Fixes) -> Staged {
    if status == 0 {
        Staged::Refused
    } else {
        Staged::HooksFailed { status, fixes }
    }
}

/// How a stage with no back commit ends: refused when the worktree's `HEAD` or index moved during the run, else clean
/// for hooks that passed and failed with no fixes for hooks that did not.
fn stage_unchanged(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, status: i64) -> Result<StageEnd, End> {
    if let IndexChecked::Moved(said) = index_checked(attempt, worktree, None)? {
        attempt.say(said);
        return Ok((refused(status, Fixes::None), End::Status(not_passing(status))));
    }
    if status == 0 {
        Ok((Staged::Clean, End::Status(0)))
    } else {
        Ok((Staged::HooksFailed { status, fixes: Fixes::None }, End::Status(status)))
    }
}

/// The main repository's back commit `back`, checked before anything is written: it may touch nothing a sync-back never
/// writes, and when the hooks passed it may add no path; its patch is written and its objects moved in; the worktree's
/// `HEAD` and index must still be the snapshot's; and the patch must apply to a copy of the index and the worktree.
/// Only then is it applied ([`stage_apply`]). Every refusal keeps the commit at the run's `-back` ref.
fn stage_receive(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, status: i64) -> Result<StageEnd, End> {
    let changes = match stage_refusal(attempt, worktree, back, status).map_err(|failed| kept_after(attempt, worktree, back, failed))? {
        Verdict::Refused(said) => return Ok(stage_refused_end(attempt, worktree, back, said, status)),
        Verdict::Allowed(changes) => changes,
    };
    let names = changed_names(&changes);
    let patch = written_patch(attempt, worktree, back, None).map_err(|failed| kept_after(attempt, worktree, back, failed))?;
    if names.is_empty() {
        remove(&patch)?;
        return stage_unchanged(attempt, worktree, status);
    }
    if let Err(unmoved) = back.quarantine.moved_in(back.quarantine.wait, || {}) {
        attempt.say(unmoved_line(&unmoved));
        remove(&patch)?;
        return Ok((refused(status, Fixes::None), End::Status(not_passing(status))));
    }
    let ended = stage_apply(attempt, worktree, back, (&names, &patch), status);
    #[cfg(test)]
    AFTER_STAGE_WRITE.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook(&patch);
        }
    });
    // The stage's end stands: a patch that cannot be removed once the stage may have written is only said.
    removed_or_said(attempt, &patch);
    ended
}

/// Why the back commit `back` of hooks that ended `status` may not be applied: what [`never_written`] refuses, and,
/// for hooks that passed, a path it adds, named with how many more it adds; the paths it changes when it may be.
fn stage_refusal(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, status: i64) -> Result<Verdict<Vec<BackChange>>, End> {
    let changes = match never_written(attempt, worktree, back)? {
        Verdict::Allowed(changes) if status == 0 => changes,
        decided => return Ok(decided),
    };
    let args = [
        "diff-tree",
        "-r",
        "-z",
        "--name-only",
        "--diff-filter=A",
        worktree.snapshot(),
        back.commit,
    ];
    let listed = git_call(attempt, worktree, &args, &back.quarantine.env())?;
    let added: Vec<&str> = listed.split('\0').filter(|name| !name.is_empty()).collect();
    let Some(first) = added.first() else {
        return Ok(Verdict::Allowed(changes));
    };
    let more = match added.len() - 1 {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    Ok(Verdict::Refused(format!(
        "gate: commit refused: the hooks on {} added {}{more}; the fixes are kept at {}",
        attempt.call.host(),
        escaped(first),
        worktree.target.kept
    )))
}

/// What the checks of a stage on one copy of the worktree's index found ([`index_checked`]).
enum IndexChecked {
    /// The worktree's `HEAD` or index moved during the run: the line refusing the stage.
    Moved(String),
    /// The patch does not apply to the copy and the worktree: it clashes with unstaged edits.
    Clash,
    /// Nothing moved, and the patch, when there is one, applies.
    Passed,
}

/// The checks of a stage on one fresh copy of the worktree's index, made for them and removed once, after both: the
/// worktree's `HEAD` must be the snapshot's and the copy's tree the one sent ([`stage_moved`]); then, given the patch
/// `shown`, it must apply to the copy and the worktree ([`applies_to_copy`]).
fn index_checked(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, shown: Option<&str>) -> Result<IndexChecked, End> {
    let copy = snapshot::IndexCopy::made(worktree.root(), attempt.git, attempt.call.interrupt).map_err(escaped_end)?;
    let set = [("GIT_INDEX_FILE", copy.path().as_os_str())];
    let found = stage_moved(attempt, worktree, &set).and_then(|moved| match (moved, shown) {
        (Some(said), _) => Ok(IndexChecked::Moved(said)),
        (None, None) => Ok(IndexChecked::Passed),
        (None, Some(shown)) => {
            applies_to_copy(attempt, worktree, shown, &set).map(|applies| if applies { IndexChecked::Passed } else { IndexChecked::Clash })
        }
    });
    let removed = copy.removed().map_err(escaped_end);
    let found = found?;
    removed?;
    Ok(found)
}

/// The line refusing a stage whose worktree's `HEAD` is not the snapshot's, or whose index's tree, as `git write-tree`
/// writes it from the copy of the index `set` points git at, is not the one sent; `None` when both are as they were.
fn stage_moved(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, set: &[(&str, &OsStr)]) -> Result<Option<String>, End> {
    let host = attempt.call.host();
    let printed = git_call(attempt, worktree, &["rev-parse", "--revs-only", "HEAD^{commit}"], &[])?;
    let head = printed.lines().next().map(str::trim_end).filter(|head| !head.is_empty());
    if head != worktree.target.snapshot.head.as_deref() {
        return Ok(Some(format!(
            "gate: commit refused: HEAD moved while the hooks ran on {host}; nothing was written"
        )));
    }
    let now = line(attempt, worktree, &["write-tree"], set)?;
    let then = line(attempt, worktree, &["rev-parse", &format!("{}^{{tree}}", worktree.snapshot())], &[])?;
    Ok((now != then).then(|| format!("gate: commit refused: the index changed while the hooks ran on {host}; nothing was written")))
}

/// The words of an apply of `patch`, `--check` or `--index` among `options`: NTFS protection refuses a path that names
/// `.git` by its 8.3 short name or an alternate stream, whatever the repository's own setting.
fn apply_words<'a>(options: &[&'a str], patch: &'a str) -> Vec<&'a str> {
    let mut words = vec!["-c", "core.protectNTFS=true", "apply"];
    words.extend_from_slice(options);
    words.extend(["--whitespace=nowarn", "--", patch]);
    words
}

/// Applies the checked back commit `back`, whose patch `patch` changes the files `names`, for hooks that ended
/// `status`, once the worktree's `HEAD` and index are still the snapshot's and the patch applies to a copy of the index
/// with the worktree ([`index_checked`]): to the index and the worktree for hooks that passed, to the worktree alone for hooks
/// that failed ([`stage_write`]). A patch that does not apply to the copy clashes with unstaged edits ([`clashed`]).
fn stage_apply(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    back: &Back<'_>,
    (names, patch): (&[String], &Path),
    status: i64,
) -> Result<StageEnd, End> {
    let shown = patch.display().to_string();
    Ok(match index_checked(attempt, worktree, Some(&shown))? {
        IndexChecked::Moved(said) => kept_refused(attempt, worktree, back, &[said], status),
        IndexChecked::Clash => clashed(attempt, worktree, back, patch, status),
        IndexChecked::Passed => stage_write(attempt, worktree, back, (names, &shown), status),
    })
}

/// How a stage whose patch `patch` clashes with unstaged edits ends, for hooks that ended `status`: nothing is written,
/// the commit is kept, the patch goes into the log, and the refusal and the diff to see are said.
fn clashed(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, patch: &Path, status: i64) -> StageEnd {
    let host = attempt.call.host();
    let kept = worktree.target.kept.as_str();
    logged_patch(attempt, patch);
    let said = if status == 0 {
        format!("gate: commit refused: the hooks' fixes clash with unstaged edits; the fixes are kept at {kept}")
    } else {
        format!("gate: the hooks failed on {host} (status {status}); their fixes clash with unstaged edits and are kept at {kept}")
    };
    let see = format!("gate: {}", see_diff(worktree.snapshot(), back.commit));
    kept_refused(attempt, worktree, back, &[said, see], status)
}

/// Writes the checked patch `shown`, which changes the files `names`, for hooks that ended `status`: to the real index
/// and the worktree for hooks that passed, to the worktree alone for hooks that failed. How the stage ended is set on
/// the attempt as soon as the write was tried, before anything after it can fail. A write that failed keeps the commit
/// and says which files it may have rewritten; the seam's Ctrl+C (`--test-remote-interrupt-at apply`) comes once the
/// fixes of hooks that passed are written.
fn stage_write(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, (names, shown): (&[String], &str), status: i64) -> StageEnd {
    let written = if status == 0 {
        locked_call(attempt, worktree, &["update-index", "-q", "--refresh"])
            .and_then(|_| locked_call(attempt, worktree, &apply_words(&["--index"], shown)))
    } else {
        locked_call(attempt, worktree, &apply_words(&[], shown))
    };
    let staged = match (&written, status) {
        (Err(_), _) => Staged::ApplyFailed { status },
        (Ok(_), 0) => Staged::Applied(names.len()),
        (Ok(_), _) => Staged::HooksFailed {
            status,
            fixes: Fixes::Worktree,
        },
    };
    attempt.staged = Some(staged);
    if let Err(failed) = written {
        let said = apply_failed_line(&failed, names, &worktree.target.kept, index_lock_held(attempt, worktree));
        let (_, end) = kept_refused(attempt, worktree, back, &[said], status);
        return (staged, end);
    }
    if status == 0 {
        if let Some(interrupt) = attempt.call.interrupt.filter(|_| attempt.raises_at("apply")) {
            interrupt.raise();
        }
        return (staged, End::Status(0));
    }
    attempt.say(format!(
        "gate: the hooks failed on {} (status {status}); their fixes are in the worktree, unstaged",
        attempt.call.host()
    ));
    (staged, End::Status(status))
}

/// Whether the patch `shown` applies to the copy of the worktree's index `set` points git at and to the worktree, the
/// copy's stat information refreshed first: a patch that does not clashes with unstaged edits.
fn applies_to_copy(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, shown: &str, set: &[(&str, &OsStr)]) -> Result<bool, End> {
    git_call(attempt, worktree, &["update-index", "-q", "--refresh"], set)?;
    match git_call(attempt, worktree, &apply_words(&["--check", "--index"], shown), set) {
        Ok(_) => Ok(true),
        Err(End::Failed(_)) => Ok(false),
        Err(other) => Err(other),
    }
}

/// Writes the patch at `patch` into the log alone, line by line, each escaped.
fn logged_patch(attempt: &mut Attempt<'_, '_>, patch: &Path) {
    match std::fs::read(patch) {
        Ok(bytes) => {
            for text in String::from_utf8_lossy(&bytes).lines() {
                attempt.logged(&escaped(text));
            }
        }
        Err(error) => attempt.logged(&format!("gate: cannot read the patch {}: {error}", patch.display())),
    }
}

/// How a stage refused once `back`'s objects are in the store ends: the commit kept at the run's `-back` ref, each of
/// `said` said, and the hooks' `status` as the stage's refusal ([`refused`]). A keep that failed is said after them,
/// and the fixes are then kept nowhere.
fn kept_refused(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, said: &[String], status: i64) -> StageEnd {
    let kept = keep(attempt, worktree, back.commit);
    for line in said {
        attempt.say(line.clone());
    }
    let fixes = match kept {
        Ok(()) => Fixes::Kept,
        Err(why) => {
            attempt.say(format!("gate: the fixes could not be kept at {}: {why}", worktree.target.kept));
            Fixes::None
        }
    };
    (refused(status, fixes), End::Status(not_passing(status)))
}

/// How a stage refused for `said` before `back`'s objects are in the store ends, as [`refused_end`](super::refused_end) ends a sync-back's
/// refusal: the objects moved in, then the commit kept as [`kept_refused`] keeps it. Objects that cannot be moved in
/// are said, and nothing is kept.
fn stage_refused_end(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, said: String, status: i64) -> StageEnd {
    if let Err(unmoved) = back.quarantine.moved_in(back.quarantine.wait, || {}) {
        attempt.say(unmoved_line(&unmoved));
        return (refused(status, Fixes::None), End::Status(not_passing(status)));
    }
    kept_refused(attempt, worktree, back, &[said], status)
}

/// Whether the index lock of the repository at `worktree` is there now, as `git rev-parse --git-path` names it: a
/// write that failed with git's status 128 then ran into another git process's lock, which `update-index -q` does not
/// name. A lock that cannot be looked for is taken as not there.
fn index_lock_held(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>) -> bool {
    git_call(attempt, worktree, &["rev-parse", "--git-path", "index.lock"], &[])
        .is_ok_and(|path| Path::new(worktree.root()).join(path.trim_end()).exists())
}

/// The line said when writing a stage's fixes to the files `names` failed at `failed`, the fixes kept at `kept`: a
/// busy index lock, one git named or one `lock_held` says is there, wrote nothing; any other failure leaves the index
/// as it was but may have rewritten or removed the files, and the line gives both ways back.
fn apply_failed_line(failed: &End, names: &[String], kept: &str, lock_held: bool) -> String {
    let why = match failed {
        End::Failed(why) => why.as_str(),
        _ => "the gate was interrupted",
    };
    if why.contains("(status 128)") && (lock_held || why.contains("index.lock")) {
        return "gate: commit refused: another git process held the index; nothing was written".to_owned();
    }
    let paths: Vec<String> = names
        .iter()
        .map(|name| {
            let shown = escaped(name);
            if shown.contains(' ') { format!("\"{shown}\"") } else { shown }
        })
        .collect();
    let paths = paths.join(" ");
    format!(
        "gate: commit refused: the hooks' fixes could not be written: {why}; the index is unchanged, but these files may have been \
         rewritten or removed: {paths}; to go back to what was staged: git restore --worktree -- {paths}; to take the fixes: git \
         restore --source={kept} --staged --worktree -- {paths}"
    )
}
