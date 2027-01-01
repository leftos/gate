//! The client's sync-back: after a run call that ended with the command's own status, the changes the command left on
//! the builder are fetched from `refs/gate-back/<key>` and applied to the worktree when the worktree's own changes
//! meet none of the remote ones and every path the remote ones write has a free way here.
//! The builder is trusted less than this PC. A back commit that was not made from this snapshot is ignored, and an
//! advertised one the fetch did not bring fails the run. One that touches a `.git*` path or a `.lfsconfig` or makes a link or a
//! submodule, one that writes or deletes a path the worktree's attributes give a checkout filter or `ident`, one whose
//! files would write more than the apply cap into the worktree (a file the checkout converts to CRLF counted twice, one
//! with a `working-tree-encoding` four times, and one with both eight), one whose changes meet a path the worktree
//! changed here during the run, or meet a `.gitattributes` file it changed, or one whose written path has a folder,
//! file or link in the way here that the commit does not replace, is kept at `refs/gate-remote/<key>-back` and fails a run that
//! had passed; one whose changes meet none of the worktree's own and whose ways are free is applied and leaves the
//! worktree's own changes in place, the log alone counting the other files it changed; one that a step before its apply
//! could not take further, as it failed or was interrupted, is kept there too, and the line that ends the run says
//! where to see its changes. A fetch whose job writes more than the fetch cap is stopped and fails a run that had
//! passed, the changes left on the builder and nothing applied.
//! The fetch writes its objects into a quarantine folder of its own inside the repository's object store, which git
//! reads beside the store; they are moved into the store only when the back commit is kept or applied, and the folder
//! is removed at the sync-back's end, unless a move that failed keeps it. The quarantines gates that ended left are
//! swept at the start of the next sync-back; a kept one stays for a week.
//! No worktree lock is held while the builder answers: each back commit is asked for, fetched and checked against its
//! snapshot first ([`fetched`]), the worktree's folder open, and the lock is taken for the checks that read the worktree
//! and the writes. A lock not had in time fails the run, and the commit is kept.
//! A pair's sync-back is all or nothing: only the back commits the box's back commits line names are fetched, each
//! repository's into a quarantine of its own in its own store; every repository is checked, each refusal said with
//! the repository's name, and every patch checked with `git apply --check` before any is applied. Any refusal or
//! failed check applies nothing anywhere and keeps every back commit; an apply that fails after them all says which
//! repositories were applied and which not.
//! The two git calls that reach the builder take the pre-banner retry and keep their lines out of the log; any other
//! git failure is the run's, status 1 and `gate: the remote run failed: ...`, with no fallback. Every name and git line
//! said here has its control characters escaped.

mod fetched;

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gate_inputs::lfs::{ATTRIBUTES, SLICE_CAP, attribute_values, slices_asking};
use gate_inputs::names::{alias_stem, components};
use gate_router::routing_file::ROUTING_NAME;
use gate_router::{FolderId, escaped, repo_name};
use gate_win32::OwnedMutexGuard;
use gate_wire::{BACK_COMMITS_FAILED, BACK_COMMITS_PREFIX, ordinal_upper};

use self::fetched::{Back, Brought, Quarantine, Remote, Source, brought, cleared, has_back};
use super::RemoteCall;
use super::client::{Attempt, Called, End};
use super::git::{self, Git, GitBounds, GitError};
use super::install;
use super::payload;
use super::snapshot::{self, BACK, REFS, Snapshot};
use super::watchdog;
use super::worktree_lock::{self, Folder, Opened, Wait};
use crate::commit::forward::Checked;
use crate::outputs::names::{is_git_s, is_lfs_config};

/// The patch an applied sync-back is written to in the git folder, named for the process and a nonce, and removed
/// whether or not it applied.
const PATCH: &str = "gate-remote-";
const PATCH_SUFFIX: &str = ".patch";
/// The modes of a symbolic link and of a submodule, which no entry of a back commit may take.
const LINK_MODES: [&str; 2] = ["120000", "160000"];
/// What the mode of a regular or executable file starts with.
const REGULAR_MODE: &str = "100";

/// One repository a sync-back brings changes back to: its name in the pair, its worktree's root, the name of its
/// repository on the builder, the snapshot the run was made from, and the refs of the run's key its back commit lives
/// at, on the builder and, when it is kept rather than applied, in the worktree.
pub(super) struct Target<'a> {
    /// The name the box's back commits line gives the repository, and every pair line says.
    name: &'a str,
    root: &'a str,
    /// The id the route read for the worktree's folder, which its lock checks the folder against.
    id: FolderId,
    /// The name the transport's push target is asked for.
    repo: String,
    snapshot: &'a Snapshot,
    /// `refs/gate-back/<key>`, on the builder.
    reference: String,
    /// `refs/gate-remote/<key>-back`, in the worktree.
    kept: String,
}

impl<'a> Target<'a> {
    /// The repository of the worktree `folder`, named `repo` on the builder, synced back for `snapshot` in the run of
    /// the key `key`.
    pub(super) fn new(folder: Folder<'a>, repo: &str, snapshot: &'a Snapshot, key: &str) -> Target<'a> {
        Target {
            name: folder.name,
            root: folder.root,
            id: folder.id,
            repo: repo.to_owned(),
            snapshot,
            reference: format!("refs/gate-back/{key}"),
            kept: format!("{REFS}{key}{BACK}"),
        }
    }

    /// The worktree as its lock takes it.
    fn folder(&self) -> Folder<'a> {
        Folder {
            name: self.name,
            root: self.root,
            id: self.id,
        }
    }
}

/// The repositories `call`'s sync-back brings changes back to, the main one first for `snapshot`, then each sibling the
/// call carries for its snapshot in `sibling_snapshots`, in order, named on the builder as [`repo_name`] makes its
/// folder name; the main one alone for a call that carries no siblings. `None` when there is not a snapshot for each
/// sibling: such a pair applies nothing ([`unmatched`]).
pub(super) fn targets<'a>(call: &RemoteCall<'a>, snapshot: &'a Snapshot, sibling_snapshots: &'a [Snapshot]) -> Option<Vec<Target<'a>>> {
    let main_folder = Folder {
        name: call.leaf,
        root: call.root,
        id: call.root_id,
    };
    let main = Target::new(main_folder, call.repo, snapshot, call.key);
    if call.siblings.is_empty() {
        return Some(vec![main]);
    }
    if sibling_snapshots.len() != call.siblings.len() {
        return None;
    }
    let siblings = call.siblings.iter().zip(sibling_snapshots).map(|(sibling, snapshot)| {
        let folder = Folder {
            name: sibling.name(),
            root: sibling.root(),
            id: sibling.id(),
        };
        Target::new(folder, &repo_name(sibling.name()), snapshot, call.key)
    });
    Some(std::iter::once(main).chain(siblings).collect())
}

/// How the sync-back of a pair whose sibling snapshots do not match its siblings ends: nothing applied, its line said,
/// and a passing run as 1.
pub(super) fn unmatched(attempt: &mut Attempt<'_, '_>, status: i64) -> Synced {
    attempt.say(format!("{NOT_APPLIED}the run's sibling snapshots do not match its siblings"));
    not_applied(status)
}

/// How a pair's run whose changes were not applied ends: a passing run as 1, for [`PAIR_NOT_APPLIED`].
fn not_applied(status: i64) -> Synced {
    Synced {
        end: End::Status(not_passing(status)),
        reason: Some(PAIR_NOT_APPLIED),
    }
}

/// How a sync-back ended: the run's end, and, for a pair whose changes were not applied, why, which the outputs step
/// says in place of the remote changes not applied.
#[derive(Debug)]
pub(super) struct Synced {
    pub(super) end: End,
    pub(super) reason: Option<&'static str>,
}

/// Why a pair's passing run whose changes were not applied ends 1, as the outputs step says it.
pub(super) const PAIR_NOT_APPLIED: &str = "the pair's remote changes were not applied";

/// A target as the sync-back works in it: the target, git found against its worktree, and whether it is a pair's,
/// whose lines name it.
struct Worktree<'t> {
    target: &'t Target<'t>,
    git: Git,
    pair: bool,
}

impl<'t> Worktree<'t> {
    /// The worktree of `target`, git found against it; `pair` when the lines of its sync-back name it.
    fn of(target: &'t Target<'t>, pair: bool) -> Result<Worktree<'t>, End> {
        Ok(Worktree {
            target,
            git: Git::find(Path::new(target.root)).map_err(End::Failed)?,
            pair,
        })
    }

    /// The line `line` as the sync-back says it for this worktree: naming its repository in a pair ([`in_repo`]).
    fn said(&self, line: String) -> String {
        if self.pair { in_repo(&line, self.target.name) } else { line }
    }

    /// The worktree's root.
    fn root(&self) -> &Path {
        Path::new(self.target.root)
    }

    /// The commit of the target's snapshot.
    fn snapshot(&self) -> &str {
        &self.target.snapshot.commit
    }

    /// The object store of the worktree's repository, as the snapshot named it.
    fn objects(&self) -> &Path {
        &self.target.snapshot.objects
    }
}

/// Fetches and applies the builder's changes for `targets`, the main repository first, or ends the run as `status`
/// when there is nothing to do, the run's own when the changes were ignored, and 1 when a passing run's changes could
/// not be applied. A single repository's back commit is the one the builder's ref advertises, and `back_commits` is
/// not read; a pair's are only those the box's line, `back_commits`, names ([`pair`]). `back_commit_none` says the
/// box's run call said its command left the tree as the snapshot had it: a single repository's builder is not asked
/// for a back commit, the run says the command changed nothing and ends with its own status.
pub(super) fn sync_back(
    attempt: &mut Attempt<'_, '_>,
    targets: &[Target<'_>],
    back_commits: Option<&[BackCommit]>,
    status: i64,
    back_commit_none: bool,
) -> Result<Synced, End> {
    if attempt.call.commit_stage {
        return stage(attempt, targets, status);
    }
    match targets {
        [target] => one(attempt, target, status, back_commit_none).map(|end| Synced { end, reason: None }),
        _ => pair(attempt, targets, back_commits, status),
    }
}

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

/// What a test does with a path of a stage's: its patch once the stage tried to write its fixes
/// ([`AFTER_STAGE_WRITE`]), or its worktree root before its checked tree is read ([`BEFORE_CHECKED_TREE`]).
#[cfg(test)]
type PatchHook = Box<dyn FnMut(&Path)>;

#[cfg(test)]
thread_local! {
    /// What a test does with a stage's patch once the stage tried to write its fixes, before the patch is removed.
    static AFTER_STAGE_WRITE: std::cell::RefCell<Option<PatchHook>> = const { std::cell::RefCell::new(None) };
}

/// The sync-back of a commit stage for `targets`, the main repository first: each sibling whose hooks changed it refuses
/// the stage, its back commit kept; then the main repository's fixes are checked and applied ([`stage_main`]) under its
/// worktree's lock. A sibling's worktree is neither read nor written, so its lock is not taken; every target's folder is
/// open throughout. How the stage ended is left on the attempt ([`Attempt::staged`]); the run's end is the hooks'
/// `status`, a passing one as 1 when the stage was refused or its apply failed. Its step's start line and end line are
/// said around it, whatever happened.
fn stage(attempt: &mut Attempt<'_, '_>, targets: &[Target<'_>], status: i64) -> Result<Synced, End> {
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
    static BEFORE_CHECKED_TREE: std::cell::RefCell<Option<PatchHook>> = const { std::cell::RefCell::new(None) };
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

/// How a stage refused for `said` before `back`'s objects are in the store ends, as [`refused_end`] ends a sync-back's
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

/// The sync-back of a single repository, `target`, as [`sync_back`] ends it: its step's start line said once a back
/// commit is known, and its end line said however every step after that ends, the gate's own start or the quarantine's
/// failure, an interrupted fetch, the lock's refusal, a refusal and success among them. A box that said its command
/// left the tree as the snapshot had it, `back_commit_none`, changed nothing: the line saying so is said and the run
/// ends with its own status, the builder not asked for a back commit. A box that said nothing of its back commit is
/// asked for one and says nothing when it holds none, since a failed one leaves the files where they are.
fn one(attempt: &mut Attempt<'_, '_>, target: &Target<'_>, status: i64, back_commit_none: bool) -> Result<End, End> {
    attempt.go_on()?;
    let worktree = Worktree::of(target, false)?;
    let source = Source::of(attempt, &worktree)?;
    let remote = source.remote(target);
    if back_commit_none {
        // Only the box's own line says the command left the tree as the snapshot had it; its absence means a back
        // commit that failed, a killed run or one that ended before its command, none of which says the tree is clean.
        attempt.say(unchanged_line(attempt.call.host()));
        return Ok(End::Status(status));
    }
    let Some(advertised) = has_back(attempt, &worktree, &remote)? else {
        return Ok(End::Status(status));
    };
    attempt.say(syncing_line(attempt.call.host()));
    let started = Instant::now();
    let end = one_back(attempt, (&worktree, &remote), &advertised, status);
    attempt.say(sync_back_ended_line(attempt.call.host(), started.elapsed()));
    end
}

/// Fetches the back commit `advertised` of a single repository into a quarantine of its own, then applies or keeps it
/// ([`one_received`]). The worktree's folder is open from before the fetch until the quarantine, which goes however the
/// sync-back ended, is removed; the lock is let go before that.
fn one_back(attempt: &mut Attempt<'_, '_>, (worktree, remote): (&Worktree<'_>, &Remote<'_>), advertised: &str, status: i64) -> Result<End, End> {
    let folders = worktree_lock::opened(attempt.call.state, &[worktree.target.folder()])?;
    let quarantine = Quarantine::of_run(attempt, worktree, "")?;
    let back = Back {
        commit: advertised,
        quarantine: &quarantine,
    };
    let end = brought(attempt, worktree, remote, &back, status).and_then(|brought| match brought {
        Brought::Stopped(end) => Ok(end),
        Brought::Ignored(said) => {
            attempt.say(said);
            Ok(End::Status(status))
        }
        Brought::Ours => one_received(attempt, worktree, &folders, &back, status),
    });
    cleared(attempt, &quarantine);
    end
}

/// Applies or keeps the fetched back commit `back` ([`receive`]) under the lock of the worktree, one of `folders`; a lock
/// that cannot be had, or a wait for it that was interrupted, keeps it.
fn one_received(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, folders: &[Opened], back: &Back<'_>, status: i64) -> Result<End, End> {
    let _locks = locked(attempt, folders, &[worktree.target]).map_err(|failed| kept_after(attempt, worktree, back, failed))?;
    receive(attempt, worktree, back, status)
}

/// The worktree locks of `targets`, whose folders are among `folders`, waited for until the attempt's lock wait has
/// passed, counted from now; held until dropped.
fn locked(attempt: &mut Attempt<'_, '_>, folders: &[Opened], targets: &[&Target<'_>]) -> Result<Vec<OwnedMutexGuard>, End> {
    let wait = Wait::failing(attempt.lock_wait, attempt.call.interrupt);
    let wanted = folders.iter().filter(|folder| targets.iter().any(|target| folder.is(target.id)));
    worktree_lock::locked(wanted, &wait, |line| attempt.say(line))
}

/// What every line refusing a back commit starts with; a pair's names the repository right after it.
const NOT_APPLIED: &str = "gate: remote changes not applied: ";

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
fn pair(attempt: &mut Attempt<'_, '_>, targets: &[Target<'_>], back_commits: Option<&[BackCommit]>, status: i64) -> Result<Synced, End> {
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

/// The line `line`, `gate: <what>: <why>`, with the repository `name` right after the colon that ends `<what>`.
fn in_repo(line: &str, name: &str) -> String {
    let named = line
        .strip_prefix("gate: ")
        .and_then(|rest| rest.split_once(": "))
        .map(|(what, why)| format!("gate: {what}: {}: {why}", escaped(name)));
    named.unwrap_or_else(|| line.to_owned())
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

/// Removes the patch `patch` once every patch applied; one that cannot be removed is said, and the run's end stands.
fn removed_or_said(attempt: &mut Attempt<'_, '_>, patch: &Path) {
    if let Err(End::Failed(why)) = remove(patch) {
        attempt.say(format!("gate: {why}"));
    }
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

/// The line said for the changes applied to the pair's repository `name`, as [`synced_line`] says them.
fn pair_synced_line(names: &[String], name: &str) -> String {
    let shown: Vec<String> = names.iter().map(|name| escaped(name)).collect();
    format!("gate: synced back {} file(s) in {}: {}", names.len(), escaped(name), shown.join(", "))
}

/// `status`, but 1 for a passing run: how a run whose changes were not applied ends.
fn not_passing(status: i64) -> i64 {
    if status == 0 { 1 } else { status }
}

/// The line said for a back commit whose fetched objects could not be moved into the repository, for `reason`.
fn unmoved_line(reason: &str) -> String {
    format!("gate: remote changes not applied: {reason}")
}

/// Applies the back commit `back`, or keeps it when it touches what a sync-back never writes, its files would write
/// more than the apply cap into the worktree, the worktree's own changes meet the back commit's, or a written path has
/// a folder, file or link in the way here. A step that fails or is
/// interrupted before the patch applied keeps it as well, so its changes are not lost; a patch that applied but cannot
/// be removed then fails the run with nothing kept. Its fetched objects are moved into the store before it is kept or
/// applied; when they cannot be, nothing is kept or applied, the line says where they are kept, and a passing run is 1.
fn receive(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, status: i64) -> Result<End, End> {
    let applicable = match refusal(attempt, worktree, back).map_err(|failed| kept_after(attempt, worktree, back, failed))? {
        Verdict::Refused(said) => return refused_end(attempt, worktree, back, said, status),
        Verdict::Allowed(applicable) => applicable,
    };
    let patch = written_patch(attempt, worktree, back, Some(&applicable.folder)).map_err(|failed| kept_after(attempt, worktree, back, failed))?;
    if let Err(unmoved) = back.quarantine.moved_in(back.quarantine.wait, || {}) {
        attempt.say(unmoved_line(&unmoved));
        remove(&patch)?;
        return Ok(End::Status(not_passing(status)));
    }
    applied(attempt, worktree, &patch).map_err(|failed| kept_after(attempt, worktree, back, failed))?;
    remove(&patch)?;
    attempt.say(synced_line(&changed_names(&applicable.changes)));
    if let Some(line) = other_changes_line(worktree, applicable.local) {
        attempt.logged(&line);
    }
    Ok(End::Status(status))
}

/// How the run of the command that ended `status` ends once its back commit `back` is refused for the line `said`: its
/// objects moved in, the commit kept and the line said, a passing run as 1. Objects that cannot be moved in keep
/// nothing, and the line saying where they are kept is said instead.
fn refused_end(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, said: String, status: i64) -> Result<End, End> {
    if let Err(unmoved) = back.quarantine.moved_in(back.quarantine.wait, || {}) {
        attempt.say(unmoved_line(&unmoved));
        return Ok(End::Status(not_passing(status)));
    }
    keep(attempt, worktree, back.commit).map_err(End::Failed)?;
    attempt.say(said);
    Ok(End::Status(not_passing(status)))
}

/// What a check of a back commit decided.
enum Verdict<T> {
    /// It is kept rather than applied: the line said for it.
    Refused(String),
    /// It passed the check, and what the check read of it.
    Allowed(T),
}

/// A back commit that may be applied: the paths it changes, and how many paths of the worktree differ from its
/// snapshot, beside which the changes apply, and the worktree's git folder.
struct Applicable {
    changes: Vec<BackChange>,
    local: usize,
    folder: PathBuf,
}

/// Whether `back` may be applied, or the line said when it is kept: for a back commit that touches what a sync-back
/// never writes, for one that writes, or deletes, a path through a checkout filter or `ident`, for one whose files
/// would write more than the apply cap into the worktree, for one whose changes meet the worktree's own, or for one
/// whose written path has a folder, file or link in the way here.
fn refusal(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>) -> Result<Verdict<Applicable>, End> {
    let changes = match never_written(attempt, worktree, back)? {
        Verdict::Refused(said) => return Ok(Verdict::Refused(said)),
        Verdict::Allowed(changes) => changes,
    };
    let checked = changed(attempt, worktree, back, &changes)?;
    Ok(match checked.refused {
        Some(said) => Verdict::Refused(said),
        None => Verdict::Allowed(Applicable {
            changes,
            local: checked.local,
            folder: checked.folder,
        }),
    })
}

/// The line said for a back commit `back` that touches what a sync-back never writes, that writes, or deletes, a path
/// through a checkout filter or `ident`, or whose files would write more than the apply cap into the worktree; the
/// paths it changes, from the one listing read here, when it does none of these.
fn never_written(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>) -> Result<Verdict<Vec<BackChange>>, End> {
    let snapshot = worktree.snapshot();
    let set = back.quarantine.env();
    let listing = git_call(attempt, worktree, &["diff-tree", "-r", "-z", "--raw", snapshot, back.commit], &set)?;
    if let Some(path) = forbidden(&listing) {
        return Ok(Verdict::Refused(touched_line(&path, snapshot, back.commit)));
    }
    let paths = listed_paths(&listing);
    let attributes = attributes(attempt, worktree, &paths)?;
    let config = if paths.is_empty() {
        String::new()
    } else {
        git_call(attempt, worktree, &["config", "-z", "--list"], &[])?
    };
    if let Some((path, attribute)) = filtered(&paths, &attributes, names_odd_driver(&config)) {
        return Ok(Verdict::Refused(filtered_line(path, &attribute, snapshot, back.commit)));
    }
    let written = written_blobs(&listing);
    let weights = weights(&written, &attributes, LineEnds::of(&config));
    let size = written_size(attempt, worktree, &written, &weights, &set)?;
    Ok(match written_line(size, attempt.apply_cap, snapshot, back.commit) {
        Some(said) => Verdict::Refused(said),
        None => Verdict::Allowed(back_changes(&listing)),
    })
}

/// The bytes the files `written` write into the worktree total, each path counted: the sizes of their blobs, asked of
/// one `git cat-file --batch-check=%(objectsize)` given the variables `set` and fed their ids, each times its weight in
/// `weights`. An answer that is not a size for each of them is the run's failure.
fn written_size(
    attempt: &Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    written: &[Written<'_>],
    weights: &[u64],
    set: &[(&str, &OsStr)],
) -> Result<u64, End> {
    if written.is_empty() {
        return Ok(0);
    }
    let blobs: Vec<&str> = written.iter().map(|file| file.id).collect();
    let ids: String = blobs.iter().flat_map(|id| [*id, "\n"]).collect();
    let args = ["cat-file", "--batch-check=%(objectsize)"];
    let call = git::Call {
        interrupt: attempt.call.interrupt,
        stdin: Some(ids.as_bytes()),
        set,
        ..git::Call::bounded(worktree.root(), &args, attempt.git)
    };
    let answer = worktree.git.output(&call).map_err(escaped_end)?;
    total(&answer, &blobs, weights).map_err(|why| unreadable(worktree.target, &args, &why))
}

/// The run's failure for git with `args` in `target`'s worktree, whose answer could not be read for `why`.
fn unreadable(target: &Target<'_>, args: &[&str], why: &str) -> End {
    escaped_end(GitError::Failed(format!("git {} failed in {}: {why}", args.join(" "), target.root)))
}

/// One file a back commit writes: the id of the blob written there, and where its path stands among every path the
/// listing names.
struct Written<'a> {
    id: &'a str,
    at: usize,
}

/// The files a back commit's `diff-tree -r -z --raw` `listing` writes, one per path in the listing's order: each path
/// it adds or changes to a regular or executable file, a rename's or a copy's destination, so a blob two paths share is
/// written, and counted, twice. A deletion, whose new id is all zeros, writes nothing.
fn written_blobs(listing: &str) -> Vec<Written<'_>> {
    let mut written = Vec::new();
    let mut at = 0;
    for entry in entries(listing) {
        let writes = entry.new_mode.starts_with(REGULAR_MODE) && !entry.new_id.bytes().all(|digit| digit == b'0');
        if writes && !entry.paths.is_empty() {
            written.push(Written {
                id: entry.new_id,
                at: at + entry.paths.len() - 1,
            });
        }
        at += entry.paths.len();
    }
    written
}

/// Every path a back commit's `diff-tree -r -z --raw` `listing` names, in its order: what it writes, what it deletes,
/// and a rename's or a copy's source, each of which `git apply` reads from the worktree through its clean filter.
pub(crate) fn listed_paths(listing: &str) -> Vec<&str> {
    entries(listing).into_iter().flat_map(|entry| entry.paths).collect()
}

/// The arguments of the `git check-attr` call that reads [`ATTRIBUTES`] of the paths fed on its standard input.
pub(crate) const CHECK_ATTR_ARGS: [&str; 9] = [
    "check-attr",
    "-z",
    "--stdin",
    ATTRIBUTES[0],
    ATTRIBUTES[1],
    ATTRIBUTES[2],
    ATTRIBUTES[3],
    ATTRIBUTES[4],
    ATTRIBUTES[5],
];
/// What `git check-attr` says of an attribute no file sets, and of one a file unsets.
const NOT_GIVEN: [&str; 2] = ["unspecified", "unset"];
/// What the config keys of a filter driver named as `git check-attr` says of an attribute not given start with: a
/// `filter` that reads so may name that driver.
const ODD_DRIVERS: [&str; 2] = ["filter.unspecified.", "filter.unset."];
/// How many times a path the checkout converts to CRLF is counted: each LF may become two bytes.
const CRLF_WEIGHT: u64 = 2;
/// How many times a path with a `working-tree-encoding` is counted: UTF-32 writes four bytes for each one.
const ENCODED_WEIGHT: u64 = 4;

/// The checkout attributes of one listed path, as `git check-attr` gives them: `unspecified`, `set`, `unset` or the
/// value.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Attributes {
    filter: String,
    ident: String,
    encoding: String,
    text: String,
    eol: String,
    crlf: String,
}

/// The worktree's attributes of each of `paths`, in its order, read by `git check-attr -z --stdin` in the worktree, so
/// its own `.git/info/attributes` counts as the apply would read it, fed the paths in slices whose answers stay under
/// the runner's cap. An answer that does not give each attribute of each path is the run's failure.
fn attributes(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, paths: &[&str]) -> Result<Vec<Attributes>, End> {
    let args = CHECK_ATTR_ARGS;
    let mut read = Vec::with_capacity(paths.len());
    for slice in attribute_slices(paths, SLICE_CAP) {
        let fed: String = slice.iter().flat_map(|path| [*path, "\0"]).collect();
        let call = git::Call {
            interrupt: attempt.call.interrupt,
            stdin: Some(fed.as_bytes()),
            ..git::Call::bounded(worktree.root(), &args, attempt.git)
        };
        let answer = worktree.git.output(&call).map_err(escaped_end)?;
        read.extend(read_attributes(&answer, slice).map_err(|why| unreadable(worktree.target, &args, &why))?);
    }
    Ok(read)
}

/// `paths` cut into slices, in order, each holding as many paths as `git check-attr` can answer within `cap` bytes,
/// [`gate_inputs::lfs::ATTRIBUTE_ROOM`] allowed for each attribute beside the path; a path that alone needs more is a
/// slice of its own.
pub(crate) fn attribute_slices<'a>(paths: &'a [&'a str], cap: usize) -> Vec<&'a [&'a str]> {
    slices_asking(paths, ATTRIBUTES.len(), cap)
}

/// The attributes of each of `paths` from `git check-attr -z`'s `answer`: a `path`, attribute, value triple for each
/// attribute of [`ATTRIBUTES`] of each path, in their order; else why the answer cannot be read.
pub(crate) fn read_attributes(answer: &str, paths: &[&str]) -> Result<Vec<Attributes>, String> {
    let values = attribute_values(answer, paths, ATTRIBUTES)?;
    Ok(values
        .into_iter()
        .map(|values| {
            let [filter, ident, encoding, text, eol, crlf] = values.map(str::to_owned);
            Attributes {
                filter,
                ident,
                encoding,
                text,
                eol,
                crlf,
            }
        })
        .collect())
}

/// Whether an attribute `git check-attr` gave as `value` is set to anything: neither unspecified nor unset.
fn is_given(value: &str) -> bool {
    !NOT_GIVEN.contains(&value)
}

/// Whether the config `git config -z --list` gave as `listed` defines a filter driver named `unspecified` or `unset`,
/// which a path's `filter` names in the words `git check-attr` says of an attribute not given.
pub(crate) fn names_odd_driver(listed: &str) -> bool {
    listed.split('\0').any(|entry| ODD_DRIVERS.iter().any(|start| entry.starts_with(start)))
}

/// The first of `paths`, in its order, that the apply would read or write through a checkout filter, with the
/// attribute `attributes` gives it; `None` when no path is. `odd_driver` says whether the config defines a driver named
/// as an attribute not given reads.
pub(crate) fn filtered<'a>(paths: &[&'a str], attributes: &[Attributes], odd_driver: bool) -> Option<(&'a str, String)> {
    paths
        .iter()
        .zip(attributes)
        .find_map(|(path, given)| checkout_filter(given, odd_driver).map(|attribute| (*path, attribute)))
}

/// The checkout filter the attributes `given` set, as the refusal names it: `filter=<driver>`, `filter (no driver)` for
/// a `filter` set with no value, or `ident` for any `ident` given; a `filter` not given counts as `filter=<what it
/// reads>` when `odd_driver` says the config defines a driver of that name. `None` for no checkout filter.
fn checkout_filter(given: &Attributes, odd_driver: bool) -> Option<String> {
    match given.filter.as_str() {
        "set" => return Some("filter (no driver)".to_owned()),
        driver if is_given(driver) || odd_driver => return Some(format!("filter={driver}")),
        _ => {}
    }
    is_given(&given.ident).then(|| "ident".to_owned())
}

/// How `core.autocrlf` is set: `true`, `input`, or false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoCrlf {
    True,
    Input,
    False,
}

/// The worktree's line-end config, as the checkout reads it: its `core.autocrlf`, and whether its `core.eol` writes
/// CRLF, as `crlf`, `native` and no setting do in Git for Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineEnds {
    autocrlf: AutoCrlf,
    eol_crlf: bool,
}

impl LineEnds {
    /// The line ends `git config -z --list`'s `listed` sets, the last of each key winning as it does for git: a
    /// `core.autocrlf` is read by [`auto_crlf`], and a `core.eol` that is not `lf` is taken to write CRLF.
    fn of(listed: &str) -> LineEnds {
        let mut autocrlf = AutoCrlf::False;
        let mut eol_crlf = true;
        for entry in listed.split('\0') {
            let (key, value) = entry.split_once('\n').map_or((entry, None), |(key, value)| (key, Some(value)));
            match key {
                "core.autocrlf" => autocrlf = auto_crlf(value),
                "core.eol" => eol_crlf = !value.is_some_and(|value| value.eq_ignore_ascii_case("lf")),
                _ => {}
            }
        }
        LineEnds { autocrlf, eol_crlf }
    }

    /// Whether a path the checkout takes as text is written with CRLF.
    fn text_is_crlf(self) -> bool {
        self.autocrlf == AutoCrlf::True || (self.autocrlf != AutoCrlf::Input && self.eol_crlf)
    }
}

/// How `core.autocrlf`'s `value` sets it, failing toward true: `false`, `no`, `off`, an empty value or a number that
/// is 0 is false, `input` is input, its letter case aside, and anything else, no value included, is true.
fn auto_crlf(value: Option<&str>) -> AutoCrlf {
    let Some(value) = value else {
        return AutoCrlf::True;
    };
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "input" => AutoCrlf::Input,
        "false" | "no" | "off" | "" => AutoCrlf::False,
        number if number.parse::<i64>().is_ok_and(|number| number == 0) => AutoCrlf::False,
        _ => AutoCrlf::True,
    }
}

/// How many times each of `written` is counted toward the apply cap, in its order, by the attributes `attributes`
/// gives every listed path, under the line-end config `ends`. A file whose attributes are missing counts as much as
/// any can.
fn weights(written: &[Written<'_>], attributes: &[Attributes], ends: LineEnds) -> Vec<u64> {
    written
        .iter()
        .map(|file| attributes.get(file.at).map_or(ENCODED_WEIGHT * CRLF_WEIGHT, |given| weight(given, ends)))
        .collect()
}

/// How many times a path with the attributes `given` is counted under the line-end config `ends`: four times with a
/// `working-tree-encoding`, twice when the checkout converts it to CRLF, and both multiplied when it does both.
fn weight(given: &Attributes, ends: LineEnds) -> u64 {
    let encoded = if is_given(&given.encoding) { ENCODED_WEIGHT } else { 1 };
    let crlf = if converts_to_crlf(given, ends) { CRLF_WEIGHT } else { 1 };
    encoded * crlf
}

/// What a path's `text` attribute, or its legacy `crlf` attribute when `text` is not given, makes of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    /// Set: text.
    Text,
    /// Unset: binary, never converted.
    Binary,
    /// `input`: text written with LF.
    Input,
    /// `auto`: text unless git detects binary, which is not done here.
    Auto,
    /// Neither, nor another value: `core.autocrlf` decides.
    Undecided,
}

/// What the attribute value `value` makes of a path, as git reads `text` and `crlf`.
fn text_of(value: &str) -> Reading {
    match value {
        "set" => Reading::Text,
        "unset" => Reading::Binary,
        "input" => Reading::Input,
        "auto" => Reading::Auto,
        _ => Reading::Undecided,
    }
}

/// Whether the checkout may write a path with the attributes `given` with CRLF under the line-end config `ends`: its
/// `eol` is `crlf`; else not when it is binary, `input` or its `eol` is `lf`; else, as text or `auto`, when the config
/// writes text with CRLF, and when its text is undecided, when `core.autocrlf` is true.
fn converts_to_crlf(given: &Attributes, ends: LineEnds) -> bool {
    if given.eol == "crlf" {
        return true;
    }
    let text = match text_of(&given.text) {
        Reading::Undecided => text_of(&given.crlf),
        text => text,
    };
    match text {
        Reading::Binary | Reading::Input => false,
        _ if given.eol == "lf" => false,
        Reading::Text | Reading::Auto => ends.text_is_crlf(),
        Reading::Undecided => ends.autocrlf == AutoCrlf::True,
    }
}

/// One entry of a `diff-tree -r -z --raw` listing: the mode and the blob id it gives its path, each empty when its
/// header lacks them, whether it deletes the path, and the path it names, or a rename's or a copy's source and
/// destination.
struct Entry<'a> {
    new_mode: &'a str,
    new_id: &'a str,
    deleted: bool,
    paths: Vec<&'a str>,
}

/// The entries of a `diff-tree -r -z --raw` `listing`, in its order: each header field, `:` and its words, is followed
/// by as many path fields as its change names, which are read as paths whatever they start with.
fn entries(listing: &str) -> Vec<Entry<'_>> {
    let mut entries = Vec::new();
    let mut fields = listing.split('\0');
    while let Some(field) = fields.next() {
        let Some(meta) = field.strip_prefix(':') else {
            continue;
        };
        let words: Vec<&str> = meta.split(' ').collect();
        // A rename or a copy names its source and its destination; a plain change names one path.
        let count = if words.get(4).is_some_and(|change| change.starts_with(['R', 'C'])) {
            2
        } else {
            1
        };
        entries.push(Entry {
            new_mode: words.get(1).copied().unwrap_or_default(),
            new_id: words.get(3).copied().unwrap_or_default(),
            deleted: words.get(4) == Some(&"D"),
            paths: fields.by_ref().take(count).collect(),
        });
    }
    entries
}

/// The bytes the blobs `blobs` total, from `cat-file --batch-check=%(objectsize)`'s `answer`, one line for each in
/// their order, each size times its weight in `weights`, summed up to `u64::MAX` at most; else why the answer cannot be
/// read: a line that is not a size, as `<id> missing` is not, or a line count other than the blobs'.
fn total(answer: &str, blobs: &[&str], weights: &[u64]) -> Result<u64, String> {
    let lines: Vec<&str> = answer.lines().collect();
    if lines.len() != blobs.len() {
        return Err(format!("it answered {} line(s) for {} object(s)", lines.len(), blobs.len()));
    }
    if weights.len() != blobs.len() {
        return Err(format!("{} weight(s) were given for {} object(s)", weights.len(), blobs.len()));
    }
    lines.iter().zip(blobs).zip(weights).try_fold(0_u64, |sum, ((line, id), weight)| {
        line.parse::<u64>()
            .map(|size| sum.saturating_add(size.saturating_mul(*weight)))
            .map_err(|_| format!("it answered '{line}' for {id}"))
    })
}

/// The line said for a back commit whose files would write `size` bytes into the worktree, more than the `cap` a
/// sync-back writes; `None` when they write no more than it.
fn written_line(size: u64, cap: u64, snapshot: &str, back: &str) -> Option<String> {
    (size > cap).then(|| {
        format!(
            "gate: remote changes not applied: they would write {} into the worktree, more than {}; {}",
            watchdog::size(size),
            watchdog::size(cap),
            see_diff(snapshot, back)
        )
    })
}

/// What a run whose back commit's objects could not be moved in says it could not keep: the line said before it says
/// why.
const SEE_ABOVE: &str = "see the line above";

/// How the run ends once `back`, which a step before its apply could not take past `failed`, has its objects moved in
/// and is kept; what [`after_keep`] decides, and its line said. Objects that cannot be moved in are not kept: the line
/// saying where they are kept is said first, and the run's ending says the changes could not be kept, see above.
fn kept_after(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, failed: End) -> End {
    let kept = match back.quarantine.moved_in(back.quarantine.wait, || {}) {
        Ok(()) => keep(attempt, worktree, back.commit),
        Err(unmoved) => {
            attempt.say(unmoved_line(&unmoved));
            Err(SEE_ABOVE.to_owned())
        }
    };
    let (end, said) = after_keep(failed, kept, &see_diff(worktree.snapshot(), back.commit));
    if let Some(line) = said {
        attempt.say(line);
    }
    end
}

/// How a run that a step before the apply ended at `failed` ends once the back commit's keep came out as `kept`, and
/// the line it says then: a failure's reason says the changes are kept and where to `see` them, or that they could not
/// be kept and why; an interrupt whose changes are kept stays an interrupt and says so, and one whose changes could
/// not be kept is a failure, since they are lost. No reason is dropped: any other end stands, and a keep that failed
/// beside it is said.
fn after_keep(failed: End, kept: Result<(), String>, see: &str) -> (End, Option<String>) {
    match (failed, kept) {
        (failed @ (End::Failed(_) | End::TransferFailed(_)), kept) => {
            let said = |why: String| match &kept {
                Ok(()) => format!("{why}; the changes are kept: {see}"),
                Err(not_kept) => format!("{why}; the changes could not be kept either: {not_kept}"),
            };
            (failure_said(failed, said), None)
        }
        (End::Interrupted, Ok(())) => (
            End::Interrupted,
            Some(format!("gate: the run was interrupted; the changes are kept: {see}")),
        ),
        (End::Interrupted, Err(not_kept)) => (
            End::Failed(format!("the run was interrupted, and the changes could not be kept: {not_kept}")),
            None,
        ),
        (other, Ok(())) => (other, None),
        (other, Err(not_kept)) => (other, Some(format!("gate: the changes could not be kept: {not_kept}"))),
    }
}

/// `failed`, a failure of the run or of its transfer after the command, its reason as `said` turns it; any other end
/// as it is.
fn failure_said(failed: End, said: impl FnOnce(String) -> String) -> End {
    match failed {
        End::Failed(why) => End::Failed(said(why)),
        End::TransferFailed(why) => End::TransferFailed(said(why)),
        other => other,
    }
}

/// `see git diff <snapshot> <back>`, the two commits' short shas: where every line that keeps a back commit points.
fn see_diff(snapshot: &str, back: &str) -> String {
    format!("see git diff {} {}", short(snapshot), short(back))
}

/// The first path a refusal names and how many more there are: the paths of the remote changes that meet the
/// worktree's own, or when none does the changed `.gitattributes` files, in their own order.
#[derive(Debug, PartialEq, Eq)]
struct Overlap {
    first: String,
    more: usize,
}

/// The paths of `remote` that meet a path of `local` — equal without regard to letter case, or one a folder above
/// the other, also without regard to case — in `remote`'s order; when none does, the `.gitattributes` files of
/// `local`, in `local`'s order. A path's folder is only a prefix up to a `/`.
fn overlap(remote: &[String], local: &[String]) -> Option<Overlap> {
    let mut found = meeting(remote, local);
    if found.is_empty() {
        found.extend(local.iter().filter(|path| is_gitattributes(path)).map(String::as_str));
    }
    let first = found.first()?;
    Some(Overlap {
        first: (*first).to_owned(),
        more: found.len() - 1,
    })
}

/// The paths of `remote` that meet a path of `local`: equal, or one a folder above the other, without regard to
/// letter case, in `remote`'s order.
fn meeting<'a>(remote: &'a [String], local: &'a [String]) -> Vec<&'a str> {
    let folded_remote: Vec<String> = remote.iter().map(|path| ordinal_upper(path)).collect();
    let folded_local: Vec<String> = local.iter().map(|path| ordinal_upper(path)).collect();
    let locals: HashSet<&str> = folded_local.iter().map(String::as_str).collect();
    let remotes: HashSet<&str> = folded_remote.iter().map(String::as_str).collect();
    let mut met: HashSet<&str> = HashSet::new();
    for folded in &folded_remote {
        let path = folded.as_str();
        if meets_local(path, &locals) {
            met.insert(path);
        }
    }
    for folded in &folded_local {
        for folder in ancestors(folded) {
            if remotes.contains(folder) {
                met.insert(folder);
            }
        }
    }
    folded_remote
        .iter()
        .zip(remote)
        .filter(|(folded, _)| met.contains(folded.as_str()))
        .map(|(_, path)| path.as_str())
        .collect()
}

/// Whether `path` is in `locals` or lies in a folder `locals` names.
fn meets_local(path: &str, locals: &HashSet<&str>) -> bool {
    locals.contains(path) || ancestors(path).any(|folder| locals.contains(folder))
}

/// The folders `path` lies in, as `/`-separated prefixes: `a/b/c.txt` gives `a` and `a/b`.
fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/').map(|(at, _)| &path[..at])
}

/// Whether `path` names a `.gitattributes` file, at any depth and in any letter case.
fn is_gitattributes(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|name| ordinal_upper(name) == ".GITATTRIBUTES")
}

/// The paths of the worktree that differ from its snapshot, its git folder, and the line refusing the back commit's
/// changes when one is there.
struct Changed {
    local: usize,
    folder: PathBuf,
    refused: Option<String>,
}

/// Checks the worktree against its snapshot and against the back commit `back`: the paths that differ are compared
/// with the back commit's own paths by [`overlap`]; when they meet none, every path the back commit writes must
/// have a free way in the worktree ([`way_blocked`]). The tree `git add -A` would write for the worktree now is the
/// snapshot's tree at once, with no local path listing; the back commit's paths, `changes`, are the ones
/// [`never_written`] listed.
fn changed(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, changes: &[BackChange]) -> Result<Changed, End> {
    let (now, folder) = snapshot::worktree_and_folder(worktree.root(), attempt.git, attempt.call.interrupt).map_err(escaped_end)?;
    let then = line(attempt, worktree, &["rev-parse", &format!("{}^{{tree}}", worktree.snapshot())], &[])?;
    let local = if now == then {
        Vec::new()
    } else {
        local_names(attempt, worktree, &then, &now)?
    };
    let refused = if let Some(found) = overlap(&changed_names(changes), &local) {
        Some(not_applied_line(worktree.snapshot(), back.commit, &found))
    } else {
        way_blocked(worktree.root(), changes)
            .map_err(|why| End::Failed(escaped(&why)))?
            .map(|path| in_the_way_line(&path, worktree.snapshot(), back.commit))
    };
    Ok(Changed {
        local: local.len(),
        folder,
        refused,
    })
}

/// The attribute Windows sets on a symbolic link or junction (a reparse point).
const REPARSE_POINT: u32 = 0x400;

/// What looking at a path in the worktree found, as itself: a folder, a file, a link or junction that resolves to a
/// folder, a link or junction that resolves to a file or nothing, or nothing.
#[derive(Clone, Copy)]
enum OnDisk {
    Missing,
    Folder,
    File,
    LinkFolder,
    LinkOther,
}

/// Whether `kind` is a missing-name error, as Windows reports a missing path or a path whose folder is a file.
fn missing_name(kind: io::ErrorKind) -> bool {
    matches!(kind, io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

/// Looks at `relative` in `root` as itself, following no link: a plain folder or file, a link or junction with what it
/// resolves to (a folder, or a file or nothing), or missing.
fn look(root: &Path, relative: &str) -> Result<OnDisk, String> {
    let path = root.join(relative);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if missing_name(error.kind()) => return Ok(OnDisk::Missing),
        Err(error) => return Err(format!("cannot look at {}: {error}", path.display())),
    };
    if metadata.file_attributes() & REPARSE_POINT == 0 {
        return Ok(if metadata.is_dir() { OnDisk::Folder } else { OnDisk::File });
    }
    match std::fs::metadata(&path) {
        Ok(followed) if followed.is_dir() => Ok(OnDisk::LinkFolder),
        Ok(_) => Ok(OnDisk::LinkOther),
        Err(error) if missing_name(error.kind()) => Ok(OnDisk::LinkOther),
        Err(error) => Err(format!("cannot look at {}: {error}", path.display())),
    }
}

/// [`look`] for `relative`, keeping each name looked at once in `seen`, folded as the overlap rule folds names.
fn looked(root: &Path, relative: &str, seen: &mut HashMap<String, OnDisk>) -> Result<OnDisk, String> {
    let key = ordinal_upper(relative);
    if let Some(&state) = seen.get(&key) {
        return Ok(state);
    }
    let state = look(root, relative)?;
    seen.insert(key, state);
    Ok(state)
}

/// Whether every entry beneath the folder `relative` in `root` is a file the back commit deletes, and there is at
/// least one: an empty folder or any other entry is something else beneath it.
fn folder_holds_only(root: &Path, relative: &str, deleted: &HashSet<String>) -> Result<bool, String> {
    let listing = root.join(relative).display().to_string();
    let entries = std::fs::read_dir(root.join(relative)).map_err(|error| format!("cannot list {listing}: {error}"))?;
    let mut count = 0_usize;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot list {listing}: {error}"))?;
        count += 1;
        let name = entry.file_name().to_string_lossy().into_owned();
        let child = format!("{relative}/{name}");
        match look(root, &child)? {
            OnDisk::Missing => {}
            OnDisk::Folder => {
                if !folder_holds_only(root, &child, deleted)? {
                    return Ok(false);
                }
            }
            OnDisk::File | OnDisk::LinkFolder | OnDisk::LinkOther => {
                if !deleted.contains(&ordinal_upper(&child)) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(count > 0)
}

/// The first written path of `changes` whose way in the worktree `root` is blocked, and the folder or file in the
/// way, relative to the worktree and `/`-separated; `None` when every written path has a free way.
fn way_blocked(root: &Path, changes: &[BackChange]) -> Result<Option<String>, String> {
    let deleted: HashSet<String> = changes
        .iter()
        .filter(|change| change.deleted)
        .map(|change| ordinal_upper(&change.path))
        .collect();
    let mut deleted_folders: HashSet<String> = HashSet::new();
    for path in &deleted {
        deleted_folders.extend(ancestors(path).map(str::to_owned));
    }
    let mut seen: HashMap<String, OnDisk> = HashMap::new();
    for change in changes.iter().filter(|change| !change.deleted) {
        if let Some(blocker) = blocked_change(root, &change.path, &deleted, &deleted_folders, &mut seen)? {
            return Ok(Some(blocker));
        }
    }
    Ok(None)
}

/// Whether the ancestor `folder` blocks a written path: a missing name, a plain folder or a link resolving to a
/// folder passes; a plain file passes only when the back commit deletes it; a link resolving to a file or nothing
/// blocks.
fn ancestor_blocks(root: &Path, folder: &str, deleted: &HashSet<String>, seen: &mut HashMap<String, OnDisk>) -> Result<bool, String> {
    let folded = ordinal_upper(folder);
    Ok(match looked(root, folder, seen)? {
        OnDisk::Missing | OnDisk::Folder | OnDisk::LinkFolder => false,
        OnDisk::File => !deleted.contains(&folded),
        OnDisk::LinkOther => true,
    })
}

/// The blocker of the way for the written path `path`, if any: a folder or file above it that is not a folder and
/// that the back commit does not delete, or the path itself as a folder the back commit does not replace with a
/// file whose deleted files are all beneath it, or as a link or junction it does not delete.
fn blocked_change(
    root: &Path,
    path: &str,
    deleted: &HashSet<String>,
    deleted_folders: &HashSet<String>,
    seen: &mut HashMap<String, OnDisk>,
) -> Result<Option<String>, String> {
    for folder in ancestors(path) {
        if ancestor_blocks(root, folder, deleted, seen)? {
            return Ok(Some(folder.to_owned()));
        }
    }
    let folded = ordinal_upper(path);
    match looked(root, path, seen)? {
        OnDisk::Folder => {
            let replaceable = deleted_folders.contains(&folded) && folder_holds_only(root, path, deleted)?;
            Ok((!replaceable).then(|| path.to_owned()))
        }
        OnDisk::LinkFolder | OnDisk::LinkOther => Ok((!deleted.contains(&folded)).then(|| path.to_owned())),
        OnDisk::Missing | OnDisk::File => Ok(None),
    }
}

/// The paths the worktree's tree `now` differs in from the snapshot's tree `then`, as git's plumbing lists them, no
/// renaming looked for.
fn local_names(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, then: &str, now: &str) -> Result<Vec<String>, End> {
    let args = ["diff-tree", "-r", "-z", "--no-renames", "--name-only", then, now];
    let listed = git_call(attempt, worktree, &args, &[])?;
    Ok(split_names(&listed))
}

/// Keeps `back` at the worktree's `refs/gate-remote/<key>-back`, for the changes a run could not apply; else why not,
/// escaped.
fn keep(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &str) -> Result<(), String> {
    let args = ["update-ref", worktree.target.kept.as_str(), back];
    let call = git::Call::locked(worktree.root(), &args, attempt.git);
    worktree.git.output(&call).map(drop).map_err(|error| escaped(&String::from(error)))
}

/// Writes the back commit's changes as a patch into the git folder, read through its quarantine: the patch, which the
/// caller applies and removes. `folder` is the git folder where a check already read it. A patch that could not be
/// written is removed here, and the diff's failure is the one the run ends with.
fn written_patch(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, folder: Option<&Path>) -> Result<PathBuf, End> {
    let set = back.quarantine.env();
    let patch = patch_file(attempt, worktree, folder)?;
    let output = format!("--output={}", patch.display());
    let diff = [
        "diff-tree",
        "-p",
        "--binary",
        "--full-index",
        "-r",
        &output,
        worktree.snapshot(),
        back.commit,
    ];
    if let Err(failed) = git_call(attempt, worktree, &diff, &set) {
        // The diff's failure is the run's; a patch that cannot be removed after it is the lesser problem.
        drop(remove(&patch));
        return Err(failed);
    }
    Ok(patch)
}

/// Applies the patch `patch` to the worktree. A patch that did not apply is removed here, and the apply's failure is
/// the one the run ends with.
fn applied(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, patch: &Path) -> Result<(), End> {
    let shown = patch.display().to_string();
    // NTFS protection refuses a path that names `.git` by its 8.3 short name or an alternate stream, whatever the
    // repository's own setting.
    let apply = ["-c", "core.protectNTFS=true", "apply", "--whitespace=nowarn", "--", &shown];
    locked_call(attempt, worktree, &apply).map(drop).inspect_err(|_| {
        // The apply's failure is the run's; a patch that cannot be removed after it is the lesser problem.
        drop(remove(patch));
    })
}

/// One path the back commit changes, against the worktree's snapshot, and whether the commit deletes it.
struct BackChange {
    path: String,
    deleted: bool,
}

/// The paths a back commit's `diff-tree -r -z --raw` `listing` names, in its order, each with whether it is deleted:
/// the plumbing looks for no renaming unless asked to, so each entry names one path.
fn back_changes(listing: &str) -> Vec<BackChange> {
    entries(listing)
        .into_iter()
        .flat_map(|entry| {
            let deleted = entry.deleted;
            entry.paths.into_iter().map(move |path| BackChange {
                path: path.to_owned(),
                deleted,
            })
        })
        .collect()
}

/// The paths of `changes`, in their order: what the synced line names and the worktree's own changes are held against.
fn changed_names(changes: &[BackChange]) -> Vec<String> {
    changes.iter().map(|change| change.path.clone()).collect()
}

/// The names in the NUL-separated list `listed`, as `git diff-tree -z --name-only` writes them.
fn split_names(listed: &str) -> Vec<String> {
    listed.split('\0').filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

/// A new, empty file in the git folder for this run's patch, named for the process and a nonce so no other process
/// can name it beforehand; one already there fails the run. The git folder is `folder`, else asked of git.
fn patch_file(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, folder: Option<&Path>) -> Result<PathBuf, End> {
    let name = format!("{PATCH}{}-{}{PATCH_SUFFIX}", std::process::id(), payload::job_nonce());
    let path = match folder {
        Some(folder) => folder.join(&name),
        None => worktree.root().join(line(attempt, worktree, &["rev-parse", "--git-path", &name], &[])?),
    };
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| End::Failed(format!("cannot make the patch file {}: {error}", path.display())))?;
    Ok(path)
}

/// Removes the patch; a patch that cannot be removed fails the run, as PowerShell's `Remove-Item` would.
fn remove(patch: &Path) -> Result<(), End> {
    match std::fs::remove_file(patch) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(End::Failed(format!("cannot remove {}: {error}", patch.display()))),
        _ => Ok(()),
    }
}

/// Runs git with `args` in the worktree, given the variables `set`, and returns what it wrote on standard output; a
/// failure is the run's.
fn git_call(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, args: &[&str], set: &[(&str, &OsStr)]) -> Result<String, End> {
    let call = git::Call {
        interrupt: attempt.call.interrupt,
        set,
        ..git::Call::bounded(worktree.root(), args, attempt.git)
    };
    worktree.git.output(&call).map_err(escaped_end)
}

/// The call [`locked_call`] makes with `args` in the worktree, given the variables `set`: a [`git::Call::locked`] call,
/// whose console is hidden and which no Ctrl+C ends while it holds a lock in the git folder.
fn locked_with<'a>(worktree: &'a Worktree<'a>, args: &'a [&'a str], set: &'a [(&'a str, &'a OsStr)], bounds: GitBounds) -> git::Call<'a> {
    git::Call {
        set,
        ..git::Call::locked(worktree.root(), args, bounds)
    }
}

/// Runs git with `args` in the worktree as [`git_call`] does, but as a [`git::Call::locked`] call, which no Ctrl+C
/// ends while it holds a lock in the git folder.
fn locked_call(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, args: &[&str]) -> Result<String, End> {
    worktree.git.output(&locked_with(worktree, args, &[], attempt.git)).map_err(escaped_end)
}

/// A git failure as the attempt's end, its text escaped: an interrupt is the run's interrupt, any other a failure.
fn escaped_end(error: GitError) -> End {
    match error {
        GitError::Interrupted => End::Interrupted,
        GitError::Failed(why) | GitError::OverCap(why) => End::Failed(escaped(&why)),
    }
}

/// The first line of what git with `args`, given the variables `set`, wrote on standard output: what every call that
/// asks git for one value reads.
fn line(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, args: &[&str], set: &[(&str, &OsStr)]) -> Result<String, End> {
    git_call(attempt, worktree, args, set)?
        .lines()
        .next()
        .map(|line| line.trim_end().to_owned())
        .ok_or_else(|| End::Failed(format!("git {} printed nothing", args.join(" "))))
}

/// Why the git call of the sync-back with `args` in the worktree at `root` failed: the attempt's own failure, with no
/// fallback and the run's status 1.
fn git_failure_why(root: &str, args: &[String], called: &Called) -> String {
    escaped(&format!(
        "git {} failed in {root} (status {}): {}",
        args.join(" "),
        called.status,
        git::failure_text(&called.lines)
    ))
}

/// The hash `ls-remote` printed among its `lines` for exactly `reference`: a ref that only ends in it is another's.
fn advertised(lines: &[String], reference: &str) -> Option<String> {
    lines.iter().find_map(|line| {
        let (hash, name) = line.split_once('\t')?;
        (name == reference).then(|| hash.to_owned())
    })
}

/// The first path the back commit's `diff-tree -r -z --raw` listing names that a sync-back never writes: one with a
/// component whose name starts with `.git`, its letter case aside, a `.lfsconfig` at any depth, which git-lfs reads
/// from the worktree, or the repo's routing declaration ([`is_routing_file`]), each named as Windows opens it or by a
/// name shaped as its 8.3 alias, or one the back commit makes a symbolic link or a submodule. `None` when every path may be written.
pub(crate) fn forbidden(listing: &str) -> Option<String> {
    entries(listing).into_iter().find_map(|entry| {
        let link = LINK_MODES.contains(&entry.new_mode);
        entry
            .paths
            .into_iter()
            .find(|path| link || is_git_s(path) || is_lfs_config(path) || is_routing_file(path))
            .map(str::to_owned)
    })
}

/// Whether `path` is `.gate/routing.toml` at the root of the tree, each name read by [`components`] and compared in any
/// letter case, or shaped as its 8.3 alias: a builder never changes what the next run sends.
pub(super) fn is_routing_file(path: &str) -> bool {
    let mut names = components(path);
    let next_is = |name: Option<&str>, spelled: &str, alias: &str| {
        name.is_some_and(|name| name.eq_ignore_ascii_case(spelled) || alias_stem(name).is_some_and(|stem| alias.starts_with(&stem)))
    };
    next_is(names.next(), ".gate", "GATE") && next_is(names.next(), ROUTING_NAME, "ROUTING") && names.next().is_none()
}

/// Whether the back commit whose `rev-list --parents -n 1` line is `parents` was made from `snapshot`: one parent, and
/// it is the snapshot itself.
pub(super) fn from_snapshot(parents: &str, snapshot: &str) -> bool {
    let line = parents.lines().next().unwrap_or_default();
    let mut words = line.split(' ').skip(1);
    matches!((words.next(), words.next()), (Some(parent), None) if parent == snapshot)
}

/// The line said for a back commit not made from this snapshot, or not the one the builder advertised, which is left
/// where it is.
pub(super) fn ignored_line(back: &str, snapshot: &str) -> String {
    format!(
        "gate: ignored stale remote changes {}: not made from snapshot {}",
        short(back),
        short(snapshot)
    )
}

/// The line said for a back commit the worktree changed under at `overlap`'s first path, naming it and how many more
/// there are, so the changes can be read with `git diff`.
fn not_applied_line(snapshot: &str, back: &str, overlap: &Overlap) -> String {
    let more = match overlap.more {
        0 => String::new(),
        count => format!(" and {count} more"),
    };
    format!(
        "gate: remote changes not applied: the worktree changed during the run: {}{more}; {}",
        escaped(&overlap.first),
        see_diff(snapshot, back)
    )
}

/// The line said for a written path whose way in the worktree is held by `path`, a folder or file there the back
/// commit does not replace.
fn in_the_way_line(path: &str, snapshot: &str, back: &str) -> String {
    format!(
        "gate: remote changes not applied: {} is in the way here; {}",
        escaped(path),
        see_diff(snapshot, back)
    )
}

/// The log-only line said for an applied back commit beside `local` other paths that changed here during the run,
/// naming a pair's repository as [`in_repo`] escapes it; `None` when none did.
fn other_changes_line(worktree: &Worktree<'_>, local: usize) -> Option<String> {
    (local > 0).then(|| {
        let repo = if worktree.pair {
            format!(" in {}", escaped(worktree.target.name))
        } else {
            String::new()
        };
        format!("gate: {local} other file(s) changed here during the run{repo}; the remote changes touch none of them")
    })
}

/// The line said for a back commit that touches `path`, which a sync-back never writes.
fn touched_line(path: &str, snapshot: &str, back: &str) -> String {
    format!(
        "gate: remote changes not applied: they touch {}, which a sync-back never writes; {}",
        escaped(path),
        see_diff(snapshot, back)
    )
}

/// The line said for a back commit that writes `path` through the checkout filter `attribute`, `filter=<driver>` or
/// `ident`, which a sync-back does not take.
fn filtered_line(path: &str, attribute: &str, snapshot: &str, back: &str) -> String {
    format!(
        "gate: remote changes not applied: {} is written through a checkout filter ({}), which a sync-back does not take; {}",
        escaped(path),
        escaped(attribute),
        see_diff(snapshot, back)
    )
}

/// The line a sync-back says as it starts, from the builder `builder` that made the back commit it brings.
fn syncing_line(builder: &str) -> String {
    format!("gate: syncing back from {builder}")
}

/// The line a sync-back of a single repository says when the box made no back commit: the command changed nothing in
/// the worktree `builder` ran it in.
fn unchanged_line(builder: &str) -> String {
    format!("gate: the command changed no tracked file on {builder}; nothing to bring back")
}

/// The line a sync-back of a pair says for `name`, a repository whose back commit the box called `none` on `builder`.
fn pair_unchanged_line(name: &str, builder: &str) -> String {
    format!(
        "gate: the command changed no tracked file in {} on {builder}; nothing to bring back",
        escaped(name)
    )
}

/// The line a sync-back from `builder` says once it ended, `took` after its start line: the fetch and every file it
/// wrote, applied or refused, included.
fn sync_back_ended_line(builder: &str, took: Duration) -> String {
    format!("gate: sync-back from {builder} ended in {} s", install::one_decimal(took.as_secs_f64()))
}

/// The line said for the changes applied to the worktree, saying `0 file(s)` and nothing after the colon when the back
/// commit changed none, as PowerShell joins no names.
pub(super) fn synced_line(names: &[String]) -> String {
    let shown: Vec<String> = names.iter().map(|name| escaped(name)).collect();
    format!("gate: synced back {} file(s): {}", names.len(), shown.join(", "))
}

/// The first eight hex digits of a commit sha, or the whole sha when it is shorter.
fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

/// One entry of the box's back commits line: a repository's name and its back commit, `None` for a repository whose
/// tree the run left unchanged.
pub(super) type BackCommit = (String, Option<String>);

/// Keeps `line` as `kept`, a call's last back commits line, when it came on standard error (`stderr`) and starts
/// `gate: remote back commits: `: a line on standard output never counts, and a later line replaces an earlier one.
pub(super) fn keep_back_commits_line(kept: &mut Option<String>, line: &str, stderr: bool) {
    if stderr && line.starts_with(BACK_COMMITS_PREFIX) {
        *kept = Some(line.to_owned());
    }
}

/// What the back commits line `line` names: after `gate: remote back commits: `, `<name> <commit>` for each repository,
/// comma-separated, its commit 40 lowercase hex digits or `none`. `None` for a line that does not read so, whole: a
/// line with one entry that is not a name and a commit names nothing. The line a box says when a pair run's back commits
/// failed or were never made after its command ended, [`BACK_COMMITS_FAILED`], names none, so nothing is applied.
pub(super) fn back_commits(line: &str) -> Option<Vec<BackCommit>> {
    let named = line.strip_prefix(BACK_COMMITS_PREFIX)?;
    if line == BACK_COMMITS_FAILED {
        return Some(Vec::new());
    }
    named.split(", ").map(back_commit).collect()
}

/// One entry of the back commits line, `<name> <commit>`, as [`back_commits`] reads it; `None` for one with no name, or
/// whose commit is neither a sha nor `none`.
fn back_commit(entry: &str) -> Option<BackCommit> {
    let (name, commit) = entry.rsplit_once(' ')?;
    if name.is_empty() {
        return None;
    }
    let commit = match commit {
        "none" => None,
        sha if is_sha(sha) => Some(sha.to_owned()),
        _ => return None,
    };
    Some((name.to_owned(), commit))
}

/// Whether `word` is a commit sha as git prints it: 40 lowercase hex digits.
fn is_sha(word: &str) -> bool {
    word.len() == 40 && word.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The `check-attr` slicing at the runner's own cap, which a `test-seams` build never slices with, run by a test build
/// with or without the feature.
#[cfg(test)]
mod output_cap_slices {
    use std::collections::HashSet;

    use super::{ATTRIBUTES, attribute_slices, git};
    use gate_inputs::lfs::ATTRIBUTE_ROOM;

    /// The UTF-16 units of the longest path Windows opens, each at most three bytes in UTF-8: no worktree path is longer.
    const LONGEST_PATH_UNITS: usize = 32_767;

    /// The bytes `git check-attr` is planned to answer for `paths`, by the figure the slicing plans each path with.
    fn planned(paths: &[&str]) -> usize {
        paths.iter().map(|path| ATTRIBUTES.len() * (path.len() + ATTRIBUTE_ROOM)).sum()
    }

    /// Short ASCII paths, short non-ASCII ones and non-ASCII ones near the longest a worktree path can be, all distinct.
    fn mixed_paths() -> Vec<String> {
        (0..180)
            .map(|number| match number % 3 {
                0 => format!("src/file-{number}.rs"),
                1 => format!("données/été-{number}.txt"),
                _ => format!("{number:04}/{}", "日".repeat(LONGEST_PATH_UNITS - 64)),
            })
            .collect()
    }

    #[test]
    fn every_path_lands_in_exactly_one_slice_in_order_at_the_output_cap() {
        let owned = mixed_paths();
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();
        assert_eq!(paths.iter().collect::<HashSet<_>>().len(), paths.len(), "the paths are distinct");

        let slices = attribute_slices(&paths, git::OUTPUT_CAP);

        let joined = slices.concat();
        assert!(
            joined == paths,
            "the slices join back to {} path(s) of {}, not each once in order",
            joined.len(),
            paths.len()
        );
    }

    #[test]
    fn paths_whose_answers_pass_the_output_cap_take_more_than_one_slice() {
        let owned = mixed_paths();
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();
        assert!(
            planned(&paths) > git::OUTPUT_CAP,
            "the paths plan {} bytes, within the cap",
            planned(&paths)
        );

        let slices = attribute_slices(&paths, git::OUTPUT_CAP);

        assert!(slices.len() >= 2, "{} slice(s)", slices.len());
    }

    #[test]
    fn each_slice_s_planned_answer_stays_within_the_output_cap() {
        let owned = mixed_paths();
        let paths: Vec<&str> = owned.iter().map(String::as_str).collect();

        for (at, slice) in attribute_slices(&paths, git::OUTPUT_CAP).iter().enumerate() {
            assert!(planned(slice) <= git::OUTPUT_CAP, "slice {at} plans {} bytes", planned(slice));
        }
    }

    #[test]
    fn a_path_whose_answer_alone_passes_the_output_cap_is_a_slice_of_its_own() {
        let huge = "日".repeat(git::OUTPUT_CAP / 3);
        let paths = ["a.txt", huge.as_str(), "été.txt"];
        assert!(planned(&paths[1..2]) > git::OUTPUT_CAP, "the huge path plans within the cap");

        let slices = attribute_slices(&paths, git::OUTPUT_CAP);

        let sizes: Vec<usize> = slices.iter().map(|slice| slice.len()).collect();
        assert!(
            slices == [&paths[..1], &paths[1..2], &paths[2..]],
            "the huge path is not kept alone between its neighbours: slices of {sizes:?} path(s)"
        );
    }
}

/// The box's `back commits` line as the client reads it, run by a test build with or without the `test-seams` feature.
#[cfg(test)]
mod back_commits_lines {
    use super::back_commits;

    const APP: &str = "8e8777a0e71c530018dc15bdebd7288f4f432aa4";
    const LIB: &str = "b8a4812193314ab4b2404479b93f2338078c69eb";

    #[test]
    fn back_commits_line_parses_every_repo_in_order() {
        let line = format!("gate: remote back commits: app {APP}, lib {LIB}, tools none");

        let read = back_commits(&line);

        let named = vec![
            ("app".to_owned(), Some(APP.to_owned())),
            ("lib".to_owned(), Some(LIB.to_owned())),
            ("tools".to_owned(), None),
        ];
        assert_eq!(read, Some(named));
    }

    #[test]
    fn back_commits_line_with_a_bad_sha_is_rejected() {
        let bad = [
            APP[..39].to_owned(),
            format!("{APP}0"),
            APP.to_uppercase(),
            format!("{}g", &APP[..39]),
            String::new(),
        ];
        for sha in bad {
            let line = format!("gate: remote back commits: app {APP}, lib {sha}, tools none");

            assert_eq!(back_commits(&line), None, "a line naming lib's commit as '{sha}' is rejected whole");
        }
    }

    #[test]
    fn back_commits_line_names_none_as_no_commit() {
        let read = back_commits("gate: remote back commits: app none, lib none");

        assert_eq!(read, Some(vec![("app".to_owned(), None), ("lib".to_owned(), None)]));
    }
}

#[cfg(all(test, feature = "test-seams"))]
#[expect(clippy::expect_used, reason = "a test whose interrupt, transport or git cannot be had must fail loudly")]
mod tests;
