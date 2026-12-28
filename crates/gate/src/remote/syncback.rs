//! The client's sync-back: after a run call that ended with the command's own status, the changes the command left on
//! the builder are fetched from `refs/gate-back/<key>` and applied to the worktree when the worktree's own changes
//! meet none of the remote ones and every path the remote ones write has a free way here.
//! The builder is trusted less than this PC. A fetched commit that is not the one the builder advertised, or that was
//! not made from this snapshot, is ignored. One that touches a `.git*` path or a `.lfsconfig` or makes a link or a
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
//! A pair's sync-back is all or nothing: only the back commits the box's back commits line names are fetched, each
//! repository's into a quarantine of its own in its own store; every repository is checked, each refusal said with
//! the repository's name, and every patch checked with `git apply --check` before any is applied. Any refusal or
//! failed check applies nothing anywhere and keeps every back commit; an apply that fails after them all says which
//! repositories were applied and which not.
//! The two git calls that reach the builder take the pre-banner retry and keep their lines out of the log; any other
//! git failure is the run's, status 1 and `gate: the remote run failed: ...`, with no fallback. Every name and git line
//! said here has its control characters escaped.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gate_inputs::lfs::{ATTRIBUTES, SLICE_CAP, attribute_values, slices_asking};
use gate_router::{FolderId, escaped, repo_name};
use gate_wire::{BACK_COMMITS_FAILED, BACK_COMMITS_PREFIX, ordinal_upper};

use super::RemoteCall;
use super::client::{Attempt, Called, End, Watch};
use super::git::{self, Git, GitBounds, GitError};
use super::install;
use super::launch::KILL_WAIT;
use super::payload;
use super::retry::GIT_SSH_FAILED;
use super::snapshot::{self, BACK, REFS, Snapshot};
use super::watchdog::{self, Cut};
use super::worktree_lock::{self, Folder};
use crate::commit::forward::Checked;
use crate::outputs::names::{is_git_s, is_lfs_config};
use crate::slots::{self, Liveness};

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

impl Worktree<'_> {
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

/// The sync-back of a commit stage for `targets`, the main repository first: under the worktree locks of every target,
/// each sibling whose hooks changed it refuses the stage, its back commit kept; then the main repository's fixes are
/// checked and applied ([`stage_main`]). How the stage ended is left on the attempt ([`Attempt::staged`]); the run's end
/// is the hooks' `status`, a passing one as 1 when the stage was refused or its apply failed. Its step's start line and
/// end line are said around it, whatever happened.
fn stage(attempt: &mut Attempt<'_, '_>, targets: &[Target<'_>], status: i64) -> Result<Synced, End> {
    attempt.go_on()?;
    let Some((main, siblings)) = targets.split_first() else {
        return Err(End::Failed("a commit stage has no repository to sync back".to_owned()));
    };
    let call = attempt.call;
    let folders: Vec<Folder<'_>> = targets.iter().map(Target::folder).collect();
    attempt.say(syncing_line(call.host()));
    let started = Instant::now();
    let ended = (|| -> Result<StageEnd, End> {
        let _locks = worktree_lock::held(call.state, &folders, attempt.lock_wait, call.interrupt, |line| attempt.say(line))?;
        for sibling in siblings {
            if let Some(refused) = sibling_changed(attempt, sibling, status)? {
                return Ok(refused);
            }
        }
        stage_main(attempt, main, status)
    })();
    attempt.say(sync_back_ended_line(call.host(), started.elapsed()));
    let (staged, end) = ended?;
    attempt.staged = Some(staged);
    Ok(Synced { end, reason: None })
}

/// What `act` makes of `target`'s worktree and of the builder's repository it fetches from, once the quarantines gates
/// that ended left in its store are swept; `pair` when the target is a sibling, whose lines name it.
fn with_remote<R>(
    attempt: &mut Attempt<'_, '_>,
    target: &Target<'_>,
    pair: bool,
    act: impl FnOnce(&mut Attempt<'_, '_>, &Worktree<'_>, &Remote<'_>) -> Result<R, End>,
) -> Result<R, End> {
    let profile = attempt.profile();
    let pushed = attempt.transport.push_target(&profile, &target.repo).map_err(End::Failed)?;
    let pack = attempt.transport.upload_pack(&profile);
    let remote = Remote {
        url: &pushed.url,
        pack: pack.as_deref(),
        ssh: pushed.ssh_command.as_deref(),
        reference: &target.reference,
    };
    let worktree = Worktree {
        target,
        git: Git::find(Path::new(target.root)).map_err(End::Failed)?,
        pair,
    };
    for line in swept(worktree.objects(), SystemTime::now(), slots::gate_liveness) {
        attempt.say(line);
    }
    act(attempt, &worktree, &remote)
}

/// Fetches the back commit `advertised` into a quarantine of its own and gives it to `act` when it is the one fetched
/// and was made from the worktree's snapshot; a stale one is said and is `None` to `act`, as no back commit is. A fetch
/// stopped at its cap or its ceiling refuses the stage. The quarantine goes however it ended, unless a move that failed
/// kept it.
fn fetched_back(
    attempt: &mut Attempt<'_, '_>,
    (worktree, remote): (&Worktree<'_>, &Remote<'_>),
    advertised: &str,
    status: i64,
    act: impl FnOnce(&mut Attempt<'_, '_>, Option<&Back<'_>>) -> Result<Option<StageEnd>, End>,
) -> Result<Option<StageEnd>, End> {
    let name = incoming_name(std::process::id(), own_start(attempt.own_start_fails)?, &payload::job_nonce());
    let quarantine = Quarantine::made(worktree.objects(), &name).map_err(End::Failed)?;
    let back = Back {
        commit: advertised,
        quarantine: &quarantine,
    };
    let ended = fetch(attempt, worktree, remote, &quarantine, status).and_then(|stopped| {
        if let Some(stopped) = stopped {
            return Ok(Some((refused(status, Fixes::None), stopped)));
        }
        if let Some(ignored) = stale(attempt, worktree, &back)? {
            attempt.say(ignored);
            act(attempt, None)
        } else {
            act(attempt, Some(&back))
        }
    });
    if let Some(line) = quarantine.removed(KILL_WAIT, || {}) {
        attempt.say(line);
    }
    ended
}

/// How a stage whose sibling `target` holds a back commit ends: refused, the commit kept at the sibling's `-back` ref;
/// `None` when the sibling's hooks changed nothing.
fn sibling_changed(attempt: &mut Attempt<'_, '_>, target: &Target<'_>, status: i64) -> Result<Option<StageEnd>, End> {
    with_remote(attempt, target, true, |attempt, worktree, remote| {
        let Some(advertised) = has_back(attempt, worktree, remote)? else {
            return Ok(None);
        };
        fetched_back(attempt, (worktree, remote), &advertised, status, |attempt, back| {
            let Some(back) = back else {
                return Ok(None);
            };
            let said = format!(
                "gate: commit refused: a sibling's hooks changed {}; the fixes are kept at {}",
                escaped(target.name),
                target.kept
            );
            Ok(Some(stage_refused_end(attempt, worktree, back, said, status)))
        })
    })
}

/// The main repository's part of a commit stage: its back commit, when the builder holds one made from this snapshot,
/// is checked and applied ([`stage_receive`]); with none, the checks that the worktree's `HEAD` and index are still the
/// snapshot's run all the same ([`stage_unchanged`]).
fn stage_main(attempt: &mut Attempt<'_, '_>, target: &Target<'_>, status: i64) -> Result<StageEnd, End> {
    with_remote(attempt, target, false, |attempt, worktree, remote| {
        let received = match has_back(attempt, worktree, remote)? {
            Some(advertised) => fetched_back(attempt, (worktree, remote), &advertised, status, |attempt, back| match back {
                Some(back) => stage_receive(attempt, worktree, back, status).map(Some),
                None => Ok(None),
            })?,
            None => None,
        };
        let ended = match received {
            Some(ended) => ended,
            None => stage_unchanged(attempt, worktree, status)?,
        };
        if matches!(ended.0, Staged::Applied(_) | Staged::Clean) {
            // The stage's end stands whatever becomes of its checked tree: one that cannot be read is carried as why,
            // and the commit's child runs the local hooks again. An interrupt leaves nothing checked, the fixes being
            // written already: the run sees the raised interrupt once the stage ends and starts no commit.
            attempt.checked = match checked_of(attempt, worktree) {
                Ok(checked) => Some(Ok(checked)),
                Err(End::Failed(why)) => Some(Err(why)),
                Err(End::Interrupted) => None,
                Err(other) => return Err(other),
            };
        }
        Ok(ended)
    })
}

#[cfg(test)]
thread_local! {
    /// What a test does with a stage's worktree root just before its checked tree is read.
    static BEFORE_CHECKED_TREE: std::cell::RefCell<Option<PatchHook>> = const { std::cell::RefCell::new(None) };
    /// What a test does with a stage's worktree root just before its fetch, once its snapshot was checked.
    static BEFORE_FETCH: std::cell::RefCell<Option<PatchHook>> = const { std::cell::RefCell::new(None) };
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
/// commit is known, and its end line said however every step after that ends, the lock's refusal, the gate's own start
/// or the quarantine's failure, a refusal, an interrupted fetch and success among them. A box that said its command
/// left the tree as the snapshot had it, `back_commit_none`, changed nothing: the line saying so is said and the run
/// ends with its own status, the builder not asked for a back commit. A box that said nothing of its back commit is
/// asked for one and says nothing when it holds none, since a failed one leaves the files where they are.
fn one(attempt: &mut Attempt<'_, '_>, target: &Target<'_>, status: i64, back_commit_none: bool) -> Result<End, End> {
    attempt.go_on()?;
    let profile = attempt.profile();
    let pushed = attempt.transport.push_target(&profile, &target.repo).map_err(End::Failed)?;
    let pack = attempt.transport.upload_pack(&profile);
    let remote = Remote {
        url: &pushed.url,
        pack: pack.as_deref(),
        ssh: pushed.ssh_command.as_deref(),
        reference: &target.reference,
    };
    let worktree = Worktree {
        target,
        git: Git::find(Path::new(target.root)).map_err(End::Failed)?,
        pair: false,
    };
    let objects = worktree.objects();
    for line in swept(objects, SystemTime::now(), slots::gate_liveness) {
        attempt.say(line);
    }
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
    let end = (|| -> Result<End, End> {
        let call = attempt.call;
        let _lock = worktree_lock::held(call.state, &[target.folder()], attempt.lock_wait, call.interrupt, |line| {
            attempt.say(line);
        })?;
        let name = incoming_name(std::process::id(), own_start(attempt.own_start_fails)?, &payload::job_nonce());
        let quarantine = Quarantine::made(objects, &name).map_err(End::Failed)?;
        let back = Back {
            commit: &advertised,
            quarantine: &quarantine,
        };
        let end = fetch(attempt, &worktree, &remote, &quarantine, status).and_then(|stopped| match stopped {
            Some(stopped) => Ok(stopped),
            None => taken(attempt, &worktree, &back, status),
        });
        // However the sync-back ended, the quarantine goes, unless a move that failed kept it; the end stands as it
        // would without the removal, and its lines come before the removal's.
        if let Some(line) = quarantine.removed(KILL_WAIT, || {}) {
            attempt.say(line);
        }
        end
    })();
    attempt.say(sync_back_ended_line(attempt.call.host(), started.elapsed()));
    end
}

/// This gate's start in Unix epoch milliseconds, read as the gate reads it for its slots, with the
/// `--test-own-start-fails` seam `seam`, which names its quarantine beside its pid; else why it cannot be read.
fn own_start(seam: bool) -> Result<u64, End> {
    slots::own_start(seam)
        .map(slots::epoch_ms)
        .map_err(|error| End::Failed(format!("cannot read this gate's start: {error}")))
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
/// In the first phase, in pair order, each repository with a back commit is fetched, the commit checked as a single
/// one's is, and its objects moved in. Then the worktree of each that passed is compared with its snapshot, once. Every
/// repository refused or ignored is said by the check that refused it, and any refusal applies nothing, keeps every back
/// commit, and ends a passing run as 1. Otherwise every patch is written and checked, and only then, the interrupt
/// looked at once, each is applied in pair order. The locks of the worktrees with a back commit
/// ([`worktree_lock::held`]) are held throughout, and each quarantine and any patch left goes at the end.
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
        let call = attempt.call;
        let worktrees: Vec<Folder<'_>> = backed.iter().map(|repo| repo.target.folder()).collect();
        let _locks = worktree_lock::held(call.state, &worktrees, attempt.lock_wait, call.interrupt, |line| attempt.say(line))?;
        let mut fetched = Vec::with_capacity(backed.len());
        let end = pair_phases(attempt, &backed, &mut fetched, status);
        for repo in &mut fetched {
            if let Some(patch) = repo.patch.take() {
                // The end stands; a patch that cannot be removed after it is the lesser problem.
                drop(remove(&patch));
            }
            if let Some(line) = repo.quarantine.removed(KILL_WAIT, || {}) {
                attempt.say(line);
            }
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

/// The phases of a pair's sync-back for the repositories `backed`, each fetched one pushed onto `fetched`: the first
/// ([`first_phases`]), the one comparison of each worktree that got past it, a refused sibling's beside it included
/// ([`unchanged_since`]), and, when neither refused any, the writes. A step that fails or is interrupted keeps every back
/// commit taken so far ([`kept_all_after`]).
fn pair_phases<'t>(attempt: &mut Attempt<'_, '_>, backed: &[Repo<'t, '_>], fetched: &mut Vec<Fetched<'t>>, status: i64) -> Result<Synced, End> {
    let allowed = first_phases(attempt, backed, fetched, status).and_then(|ready| Ok(unchanged_since(attempt, fetched)? && ready));
    match allowed {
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

/// The first phase of each repository of `backed` in pair order ([`first_phase`]): whether every one passed it. When one
/// fails, the ones before it are still compared with their snapshots ([`compared_beside_failure`]) before the failure
/// ends the run; an interrupt compares nothing more.
fn first_phases<'t>(attempt: &mut Attempt<'_, '_>, backed: &[Repo<'t, '_>], fetched: &mut Vec<Fetched<'t>>, status: i64) -> Result<bool, End> {
    let mut ready = true;
    for repo in backed {
        match first_phase(attempt, repo, fetched, status) {
            Ok(fine) => ready &= fine,
            Err(failed) => {
                if !matches!(failed, End::Interrupted) {
                    compared_beside_failure(attempt, fetched)?;
                }
                return Err(failed);
            }
        }
    }
    Ok(ready)
}

/// Compares each repository of `fetched` that passed its first phase with its snapshot when another's first phase
/// failed, which ends the run whatever is found here: a refusal says its line, and so does a comparison that itself
/// fails, naming the repository. Only an interrupt is this function's own end.
fn compared_beside_failure(attempt: &mut Attempt<'_, '_>, fetched: &mut [Fetched<'_>]) -> Result<(), End> {
    for repo in fetched.iter_mut().filter(|repo| repo.ready) {
        match compared(attempt, repo) {
            Ok(_) => {}
            Err(End::Failed(why)) => attempt.say(repo.worktree.said(format!("{NOT_APPLIED}{why}"))),
            Err(ended) => return Err(ended),
        }
    }
    Ok(())
}

/// The first phase for one repository `repo` of a pair: whether its back commit may be applied as far as the commit
/// itself says, its worktree not compared yet. One the builder does not advertise as the line's commit is ignored; else
/// it is fetched into a quarantine of its own, named for its place in the pair, and pushed onto `fetched` however its checks end.
fn first_phase<'t>(attempt: &mut Attempt<'_, '_>, repo: &Repo<'t, '_>, fetched: &mut Vec<Fetched<'t>>, status: i64) -> Result<bool, End> {
    let target = repo.target;
    let profile = attempt.profile();
    let pushed = attempt.transport.push_target(&profile, &target.repo).map_err(End::Failed)?;
    let pack = attempt.transport.upload_pack(&profile);
    let remote = Remote {
        url: &pushed.url,
        pack: pack.as_deref(),
        ssh: pushed.ssh_command.as_deref(),
        reference: &target.reference,
    };
    let worktree = Worktree {
        target,
        git: Git::find(Path::new(target.root)).map_err(End::Failed)?,
        pair: true,
    };
    let objects = worktree.objects();
    for line in swept(objects, SystemTime::now(), slots::gate_liveness) {
        attempt.say(line);
    }
    if has_back(attempt, &worktree, &remote)?.as_deref() != Some(repo.commit) {
        attempt.say(worktree.said(unadvertised_line(repo.commit)));
        return Ok(false);
    }
    let name = incoming_name(std::process::id(), own_start(attempt.own_start_fails)?, &payload::job_nonce());
    let quarantine = Quarantine::made(objects, &format!("{name}-{}", repo.at)).map_err(End::Failed)?;
    let mut repo = Fetched {
        worktree,
        commit: repo.commit.to_owned(),
        quarantine,
        held: Held::Fetched,
        ready: false,
        changes: Vec::new(),
        patch: None,
        local: 0,
        folder: None,
    };
    let judged = judged(attempt, &mut repo, &remote, status);
    fetched.push(repo);
    judged
}

/// Whether the back commit `repo` holds may be applied, its worktree not looked at: fetched, taken, touching nothing a
/// sync-back never writes ([`never_written`]), and its objects moved in. A fetch that was stopped, a commit that is not
/// the named one or not made from the snapshot, a refusal, and objects that cannot be moved in each say their line, the
/// refusals naming the repository.
fn judged(attempt: &mut Attempt<'_, '_>, repo: &mut Fetched<'_>, remote: &Remote<'_>, status: i64) -> Result<bool, End> {
    if fetch(attempt, &repo.worktree, remote, &repo.quarantine, status)?.is_some() {
        return Ok(false);
    }
    let back = Back {
        commit: &repo.commit,
        quarantine: &repo.quarantine,
    };
    if let Some(ignored) = stale(attempt, &repo.worktree, &back)? {
        attempt.say(repo.worktree.said(ignored));
        return Ok(false);
    }
    repo.held = Held::Taken;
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

/// Whether every worktree of `fetched` whose repository passed the first phase may take its back commit: the pair's one
/// comparison of each ([`compared`]), made after every fetch and before any write. One the first phase refused is not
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

/// The back commit the fetch brought, applied or kept when it is the one the builder advertised, `back`, and was made
/// from the worktree's snapshot; else it is ignored, and the run ends as `status`.
fn taken(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, status: i64) -> Result<End, End> {
    if let Some(ignored) = stale(attempt, worktree, back)? {
        attempt.say(ignored);
        return Ok(End::Status(status));
    }
    receive(attempt, worktree, back, status)
}

/// The back commit the builder advertised, and the quarantine its fetched objects are read from.
struct Back<'a> {
    commit: &'a str,
    quarantine: &'a Quarantine,
}

/// The back commit the builder advertises for this run, from `ls-remote` of its ref; `None` when it holds none. The
/// call's time is added to the run's back check however it ends.
fn has_back(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, remote: &Remote<'_>) -> Result<Option<String>, End> {
    let ls_remote = Network {
        verb: "ls-remote",
        watch: Watch::Deadline(attempt.deadline_for("ls-remote", attempt.git.limit)),
        set: &[],
    };
    let args = remote.args(&["ls-remote"]);
    let started = Instant::now();
    let called = transfer_retried(attempt, worktree, remote, (&ls_remote, &args), |attempt, called| {
        checked(attempt, worktree, &ls_remote, &args, called)
    });
    // Each repository asked adds its time to the run's back check, a pair asking only for those the box named a commit
    // of, retries and their pauses included.
    attempt.split.back_check = Some(attempt.split.back_check.unwrap_or_default() + started.elapsed());
    let called = called?;
    Ok(advertised(&called.lines, remote.reference))
}

/// The words of the sync-back's fetch: every object it sends is checked, and the automatic housekeeping git would
/// otherwise start inside the fetch's own job — a `maintenance run --auto` or a `gc --auto`, whose lock a Ctrl+C
/// during the fetch can leave in the user's repository — is off. Only the fetch, which runs with the console
/// interrupt, needs this: the calls that hold a lock already run without it.
const FETCH_WORDS: [&str; 10] = [
    "-c",
    "fetch.fsckObjects=true",
    "-c",
    "maintenance.auto=false",
    "-c",
    "gc.auto=0",
    "fetch",
    "--progress",
    "--no-recurse-submodules",
    "--no-tags",
];

/// Fetches the back ref the builder holds into `FETCH_HEAD`, its objects written into `quarantine` alone, every object
/// it sends checked, and no tag or submodule. A commit stage's snapshot is the one object no ref of the PC's names, so
/// only its fetch names it as a negotiation tip, and only while the store holds it: the tip is what lets the builder
/// send only the fix back. A single repository's and each of a pair's saved snapshot ref already names the snapshot, so
/// they fetch as they always have. It says its progress, which a live fetch keeps sending on standard error, so only a
/// fetch that went quiet stalls. Its job may write at most the attempt's fetch cap: past it the fetch is stopped, and
/// the run of the command that ended `status` ends with the line saying the changes stay on the builder, a passing run
/// as 1. One still running at its transfer ceiling is stopped with the TRANSFER TIMED OUT line: a passing run ends
/// killed, and a failing one keeps its command's status. That end; `None` when the fetch went through.
fn fetch(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    quarantine: &Quarantine,
    status: i64,
) -> Result<Option<End>, End> {
    let set = quarantine.env();
    let fetch = Network {
        verb: "fetch",
        watch: Watch::Fetch(attempt.limits_for("fetch"), Some(attempt.fetch_cap)),
        set: &set,
    };
    let begun = Instant::now();
    let stopped = fetched(attempt, worktree, remote, &fetch, status);
    // A pair's sync-back fetches once per repository, and its part of the run's split is their sum, retries and their
    // pauses included.
    attempt.split.sync_back = Some(attempt.split.sync_back.unwrap_or_default() + begun.elapsed());
    stopped
}

/// The fetch of [`fetch`], its call `fetch` given the quarantine's variables: a commit stage's snapshot is named as the
/// tip when the store holds it, and the fetch is made once more without the tip when the snapshot went between the
/// check and the fetch; every other sync-back fetches with no tip, as it always has.
fn fetched(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    fetch: &Network<'_>,
    status: i64,
) -> Result<Option<End>, End> {
    let snapshot = worktree.snapshot();
    let tipped = attempt.call.commit_stage && holds(attempt, worktree, fetch.set);
    let tip = format!("--negotiation-tip={snapshot}");
    let words: Vec<&str> = if tipped {
        FETCH_WORDS.iter().copied().chain([tip.as_str()]).collect()
    } else {
        FETCH_WORDS.to_vec()
    };
    #[cfg(test)]
    BEFORE_FETCH.with_borrow_mut(|hook| {
        if let Some(hook) = hook {
            hook(worktree.root());
        }
    });
    let mut went = false;
    let args = remote.args(&words);
    let judge = Judge {
        worktree,
        fetch,
        remote,
        args: &args,
        status,
    };
    let stopped = transfer_retried(attempt, worktree, remote, (fetch, &args), |attempt, called| {
        if tipped && tip_gone(&called, snapshot) {
            went = true;
            return Ok(None);
        }
        judge.judge(attempt, called)
    })?;
    if !went {
        return Ok(stopped);
    }
    attempt.logged(&format!(
        "gate: the stage's snapshot {snapshot} went before the fetch; fetching without it"
    ));
    let args = remote.args(&FETCH_WORDS);
    let judge = Judge {
        worktree,
        fetch,
        remote,
        args: &args,
        status,
    };
    transfer_retried(attempt, worktree, remote, (fetch, &args), |attempt, called| judge.judge(attempt, called))
}

/// Whether the fetch `called` failed because git could not read the commit its tip names: the stage's snapshot went
/// between the check and the fetch.
fn tip_gone(called: &Called, snapshot: &str) -> bool {
    called.cut.is_none() && called.status != 0 && git::failure_text(&called.lines).contains(&format!("fatal: the object {snapshot} does not exist"))
}

/// One fetch's calls as they are judged: the worktree, the call with its words, where the builder holds the back ref,
/// and the status of the command the fetch serves.
struct Judge<'a, 't> {
    worktree: &'t Worktree<'t>,
    fetch: &'a Network<'a>,
    remote: &'a Remote<'a>,
    args: &'a [String],
    status: i64,
}

impl Judge<'_, '_> {
    /// What the fetch call `called` means: the run's end when it was stopped at its cap or at its transfer ceiling,
    /// `None` when it went through, and the run's failure otherwise.
    fn judge(&self, attempt: &mut Attempt<'_, '_>, called: Called) -> Result<Option<End>, End> {
        let (worktree, remote, status) = (self.worktree, self.remote, self.status);
        match called.cut {
            Some(Cut::TooBig(cap)) => {
                attempt.noted(&called);
                attempt.say(worktree.said(stopped_line(cap, remote.reference)));
                Ok(Some(End::Status(not_passing(status))))
            }
            Some(Cut::Ceiling(ceiling)) => {
                attempt.say(watchdog::transfer_line(ceiling, "fetching the sync-back"));
                attempt.noted(&called);
                if status == 0 { Err(End::Killed) } else { Ok(Some(End::Status(status))) }
            }
            _ => checked(attempt, worktree, self.fetch, self.args, called).map(|_| None),
        }
    }
}

/// Whether the worktree's store holds the run's snapshot, as git given the variables `set` sees it: `git cat-file -e`
/// exits 0 only when it does. It is a sub-millisecond local object lookup, which takes no interrupt as [`locked_call`]
/// takes none, since the fetch right after it ends on a Ctrl+C anyway. A store without it is no failure — only a fetch
/// made without the tip, since a stage's snapshot is a loose commit no ref names, which a `git gc --prune=now` during
/// the stage can take away — but a check git could not finish is said, and is no snapshot held either.
fn holds(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, set: &[(&str, &OsStr)]) -> bool {
    let snapshot = worktree.snapshot();
    let object = format!("{snapshot}^{{commit}}");
    let args = ["cat-file", "-e", object.as_str()];
    match worktree.git.status_within(&locked_with(worktree, &args, set, attempt.git), 0) {
        Ok((status, _, _)) => status.success(),
        Err(error) => {
            let why = String::from(error);
            attempt.logged(&format!(
                "gate: cannot check the stage's snapshot {snapshot} before the fetch ({why}); fetching without it"
            ));
            false
        }
    }
}

/// `status`, but 1 for a passing run: how a run whose changes were not applied ends.
fn not_passing(status: i64) -> i64 {
    if status == 0 { 1 } else { status }
}

/// The real object store `objects` as `GIT_ALTERNATE_OBJECT_DIRECTORIES` names it: as it is, or C-quoted, its `\` and
/// `"` escaped, when it holds the list's separator `;` or starts with the `"` git reads a quoted entry by.
fn alternates(objects: &Path) -> OsString {
    let bytes = objects.as_os_str().as_encoded_bytes();
    if !bytes.contains(&b';') && bytes.first() != Some(&b'"') {
        return objects.as_os_str().to_owned();
    }
    let mut quoted = String::from('"');
    for character in objects.to_string_lossy().chars() {
        if matches!(character, '\\' | '"') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    OsString::from(quoted)
}

/// What the folder a sync-back's fetch writes its objects into is named, in the repository's object store:
/// `incoming-gate-<pid>-<start>-<nonce>`, for the gate's pid, its start in Unix epoch milliseconds and a nonce.
const INCOMING: &str = "incoming-gate-";
/// The file a quarantine whose objects could not be moved in holds, so that no sweep removes it at once.
const KEPT_MARK: &str = "gate-kept";
/// What the reason a move into the store failed for starts with.
const UNMOVED: &str = "the fetched objects could not be moved into the repository";
/// What the name of a pack's own file starts with: `pack-<hash>.<kind>`.
const PACK_FILE: &str = "pack-";
/// Windows' error for a file another process holds open, which refuses its move or its removal.
const SHARING_VIOLATION: i32 = 32;
/// How long a move or a removal waits before it tries again a file another process holds open.
const RETRY_STEP: Duration = Duration::from_millis(20);

/// The name of the quarantine of the gate `pid` started at `start`, in Unix epoch milliseconds, for the nonce `nonce`.
fn incoming_name(pid: u32, start: u64, nonce: &str) -> String {
    format!("{INCOMING}{pid}-{start}-{nonce}")
}

/// The pid and the start of the gate the quarantine `name` was made for; `None` for a name that does not read as one.
fn incoming_owner(name: &str) -> Option<(u32, u64)> {
    let mut parts = name.strip_prefix(INCOMING)?.splitn(3, '-');
    let pid = parts.next()?.parse().ok()?;
    let start = parts.next()?.parse().ok()?;
    parts.next().filter(|nonce| !nonce.is_empty())?;
    Some((pid, start))
}

/// The folder a sync-back's fetch writes its objects into, inside the repository's object store `objects` so that each
/// move into the store is a rename. git is given it as its object store and the real one as its alternate, so nothing
/// reaches the store before the back commit is kept or applied; it is removed at the sync-back's end, unless a move
/// that failed kept it.
struct Quarantine {
    folder: PathBuf,
    objects: PathBuf,
    /// The store as the alternates variable names it.
    alternates: OsString,
    /// Whether a move that failed kept the folder.
    kept: Cell<bool>,
    /// How long the sync-back's move waits for a file another process holds open: [`KILL_WAIT`], or a test's own.
    wait: Duration,
}

impl Quarantine {
    /// The new folder `name` made in the object store `objects`; else why it could not be made, escaped.
    fn made(objects: &Path, name: &str) -> Result<Quarantine, String> {
        let folder = objects.join(name);
        std::fs::create_dir(&folder).map_err(|error| escaped(&format!("cannot make {}: {error}", folder.display())))?;
        Ok(Quarantine {
            folder,
            objects: objects.to_path_buf(),
            alternates: alternates(objects),
            kept: Cell::new(false),
            wait: KILL_WAIT,
        })
    }

    /// The variables that point git at the quarantine, the store its alternate: what the fetch and every call that reads
    /// the objects it brought are given.
    fn env(&self) -> [(&'static str, &OsStr); 2] {
        [
            ("GIT_OBJECT_DIRECTORY", self.folder.as_os_str()),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", self.alternates.as_os_str()),
        ]
    }

    /// Moves the fetched objects into the store as [`move_plan`] orders them, a file the store holds already left where
    /// it is; a file another process holds open is tried again for up to `wait`, `held` called before each wait. A move
    /// that fails even so, or a quarantine that cannot be listed, stops there: every file the move put into the store
    /// is returned to the quarantine, and the quarantine is kept, marked: why, and where the objects are kept. A
    /// quarantine that is gone keeps nothing, and the reason says so.
    fn moved_in(&self, wait: Duration, mut held: impl FnMut()) -> Result<(), String> {
        let deadline = Instant::now() + wait;
        let plan = match move_plan(&self.folder, &self.objects) {
            Ok(plan) => plan,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(format!("{UNMOVED}: the quarantine folder is gone")),
            Err(error) => return Err(self.kept_for(&format!("cannot list the quarantine: {error}"))),
        };
        let mut done = Vec::new();
        for (source, target) in &plan {
            match moved(source, target, deadline, &mut held) {
                Ok(true) => done.push((source, target)),
                Ok(false) => {}
                Err(error) => {
                    let shown = source.strip_prefix(&self.folder).unwrap_or(source).display();
                    let unreturned = returned(&done, wait, &mut held);
                    return Err(self.kept_for(&format!("{shown}: {error}{unreturned}")));
                }
            }
        }
        Ok(())
    }

    /// Keeps the quarantine after a move that failed for `detail`, marked with [`KEPT_MARK`]: the reason, escaped, which
    /// says where the objects are kept, and when the mark could not be written, that a later sweep may remove them.
    fn kept_for(&self, detail: &str) -> String {
        self.kept.set(true);
        let unmarked = match std::fs::write(self.folder.join(KEPT_MARK), "") {
            Ok(()) => String::new(),
            Err(error) => format!("; it could not be marked kept, so the next sync-back may remove it: {error}"),
        };
        escaped(&format!("{UNMOVED}: {detail}; they are kept in {}{unmarked}", self.folder.display()))
    }

    /// Removes the quarantine whole, unless a move that failed kept it; a file another process holds open is tried
    /// again for up to `wait`, `held` called before each wait. The line saying it could not be removed even so.
    fn removed(&self, wait: Duration, mut held: impl FnMut()) -> Option<String> {
        if self.kept.get() {
            return None;
        }
        tree_removed(&self.folder, Instant::now() + wait, &mut held)
            .err()
            .map(|error| unremoved_line(&self.folder, &error))
    }
}

/// The moves that bring the quarantine `folder`'s objects into the store `objects`, in order, each a file and where it
/// goes: the packs' own files, every `.idx` after all the others, so that git sees no pack before its data is in;
/// then the loose objects of each two-hex-digit folder. A `.keep`, or any other file, is left to the quarantine's
/// removal, and a `pack` folder the quarantine lacks holds nothing; a quarantine `folder` that is gone is a `NotFound`
/// error.
fn move_plan(folder: &Path, objects: &Path) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut loose = listed(folder)?;
    let mut packs = names_in(&folder.join("pack"))?;
    packs.retain(|name| name.starts_with(PACK_FILE) && !is_kind(name, "keep"));
    packs.sort();
    packs.sort_by_key(|name| is_kind(name, "idx"));
    let mut plan: Vec<(PathBuf, PathBuf)> = packs
        .iter()
        .map(|name| (folder.join("pack").join(name), objects.join("pack").join(name)))
        .collect();
    loose.retain(|name| name.len() == 2 && is_hex(name));
    loose.sort();
    for part in loose {
        let mut files = names_in(&folder.join(&part))?;
        files.retain(|name| is_hex(name));
        files.sort();
        plan.extend(files.iter().map(|name| (folder.join(&part).join(name), objects.join(&part).join(name))));
    }
    Ok(plan)
}

/// Whether the file `name`'s extension is `kind`, its letter case aside.
fn is_kind(name: &str, kind: &str) -> bool {
    Path::new(name).extension().is_some_and(|extension| extension.eq_ignore_ascii_case(kind))
}

/// Whether `name` is hex digits alone, as the folders and the files of loose objects are named.
fn is_hex(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The names in `folder` that are text, as git names every file it writes; a folder that cannot be listed, or is not
/// there, is an error.
fn listed(folder: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        names.extend(entry?.file_name().into_string().ok());
    }
    Ok(names)
}

/// The names [`listed`] reads in `folder`; none when there is no such folder.
fn names_in(folder: &Path) -> io::Result<Vec<String>> {
    match listed(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        names => names,
    }
}

/// Moves the file `source` to `target`, its folder made when missing, never replacing a file `target` names, which
/// has the same content under the same name: whether it moved, `false` when `target` was there already. Tried again
/// every [`RETRY_STEP`] until `deadline` while another process holds it open, `held` called before each wait.
fn moved(source: &Path, target: &Path, deadline: Instant, held: &mut impl FnMut()) -> io::Result<bool> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match retried(deadline, held, || gate_win32::move_no_replace(source, target)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Returns each file a move that failed put into the store, `done` as its source in the quarantine and its target in
/// the store, to the quarantine, the last moved first; a file another process holds open is tried again for up to
/// `wait`, `held` called before each wait. What the kept line adds: nothing when every file went back, else how many
/// could not and where the first of them is.
fn returned(done: &[(&PathBuf, &PathBuf)], wait: Duration, held: &mut impl FnMut()) -> String {
    let deadline = Instant::now() + wait;
    let stuck: Vec<&PathBuf> = done
        .iter()
        .rev()
        .filter(|(source, target)| retried(deadline, &mut *held, || gate_win32::move_no_replace(target, source)).is_err())
        .map(|(_, target)| *target)
        .collect();
    match stuck.first() {
        None => String::new(),
        Some(first) => format!("; {} moved files could not be returned: {}", stuck.len(), first.display()),
    }
}

/// Removes the folder `path` whole, tried again every [`RETRY_STEP`] until `deadline` while another process holds a
/// file of it open, `held` called before each wait; a folder already gone counts as removed.
fn tree_removed(path: &Path, deadline: Instant, held: &mut impl FnMut()) -> io::Result<()> {
    retried(deadline, held, || match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    })
}

/// What `act` ends with, tried again every [`RETRY_STEP`] until `deadline` while it fails as another process holds its
/// file open, `held` called before each wait.
fn retried(deadline: Instant, held: &mut impl FnMut(), mut act: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    loop {
        match act() {
            Err(error) if error.raw_os_error() == Some(SHARING_VIOLATION) && Instant::now() < deadline => {
                held();
                thread::sleep(RETRY_STEP);
            }
            done => return done,
        }
    }
}

/// The line said for the folder `path`, which could not be removed for `error`.
fn unremoved_line(path: &Path, error: &io::Error) -> String {
    format!("gate: remote could not remove {}: {error}", escaped(&path.display().to_string()))
}

/// The line said for the store `objects`, which could not be listed for `error` to sweep the quarantines left in it.
fn unlisted_line(objects: &Path, error: &io::Error) -> String {
    escaped(&format!(
        "gate: remote could not list {} for leftover sync-backs: {error}",
        objects.display()
    ))
}

/// The line said for a back commit whose fetched objects could not be moved into the repository, for `reason`.
fn unmoved_line(reason: &str) -> String {
    format!("gate: remote changes not applied: {reason}")
}

/// How long a quarantine marked kept stays, from its mark's last write, before a sweep removes it.
const KEPT_FOR: Duration = Duration::from_hours(7 * 24);

/// The most quarantines marked kept, of gates that ended, a sweep leaves in an object store.
const KEPT_MOST: usize = 3;

/// Removes the quarantines in the store `objects` that gates which ended left, tried once each: one whose gate is gone
/// by `liveness` at once, unless it is marked kept, and a kept one once it is [`KEPT_FOR`] old at `now`, or once
/// [`KEPT_MOST`] kept ones are newer. A live gate's own, one whose gate's liveness cannot be read, and a folder whose
/// name does not read as a quarantine's are left, and not counted. Nothing is said of a removal: the lines saying each
/// quarantine that could not be removed, or the store that could not be listed.
fn swept(objects: &Path, now: SystemTime, liveness: impl Fn(u32, u64) -> Liveness) -> Vec<String> {
    let names = match names_in(objects) {
        Ok(names) => names,
        Err(error) => return vec![unlisted_line(objects, &error)],
    };
    let mut ended = Vec::new();
    let mut kept = Vec::new();
    for folder in names.iter().filter_map(|name| ended_quarantine(objects, name, &liveness)) {
        match kept_since(&folder, now) {
            Some(since) if now.duration_since(since).is_ok_and(|age| age < KEPT_FOR) => kept.push((since, folder)),
            _ => ended.push(folder),
        }
    }
    // The oldest go first, so the newest kept ones stay.
    kept.sort();
    let extra = kept.len().saturating_sub(KEPT_MOST);
    ended.extend(kept.into_iter().take(extra).map(|(_, folder)| folder));
    ended
        .iter()
        .filter_map(|folder| {
            tree_removed(folder, Instant::now(), &mut || {})
                .err()
                .map(|error| unremoved_line(folder, &error))
        })
        .collect()
}

/// The quarantine `name` in the store `objects` when it is a folder whose gate is gone by `liveness`; `None` for a live
/// gate's, one whose gate's liveness cannot be read, and a name that does not read as a quarantine's.
fn ended_quarantine(objects: &Path, name: &str, liveness: &impl Fn(u32, u64) -> Liveness) -> Option<PathBuf> {
    let (pid, start) = incoming_owner(name)?;
    let folder = objects.join(name);
    (folder.is_dir() && matches!(liveness(pid, start), Liveness::Gone)).then_some(folder)
}

/// When the quarantine `folder` was marked kept, as a sweep ages it: its mark's last write; when that cannot be read or
/// lies past `now`, the folder's creation; when that cannot be read or lies past `now` either, `now`, so it counts as
/// newly kept and [`KEPT_MOST`] still bounds it. `None` when it is not marked kept.
fn kept_since(folder: &Path, now: SystemTime) -> Option<SystemTime> {
    let mark = match std::fs::metadata(folder.join(KEPT_MARK)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        mark => mark,
    };
    let past = |time: io::Result<SystemTime>| time.ok().filter(|time| *time <= now);
    let since = past(mark.and_then(|mark| mark.modified())).or_else(|| past(std::fs::metadata(folder).and_then(|folder| folder.created())));
    Some(since.unwrap_or(now))
}

/// The line said for a fetch stopped once its job wrote more than `cap` bytes, whose changes stay at `reference`.
fn stopped_line(cap: u64, reference: &str) -> String {
    format!(
        "gate: remote sync-back stopped: the fetch wrote more than {}; the run's changes stay on the builder ({reference})",
        watchdog::size(cap)
    )
}

/// One git call of the sync-back that reaches the builder: its verb, and how it is watched. `ls-remote` gets the git
/// limit; `fetch`, which may take long, ends once nothing came from it for the run's stall window, or at its transfer
/// ceiling, counted from its own start.
struct Network<'a> {
    verb: &'static str,
    watch: Watch,
    /// The variables the call is given beside the ssh it runs: the quarantine's, for the fetch.
    set: &'a [(&'a str, &'a OsStr)],
}

/// git with `args`, the call `network` that reaches the builder, made by [`reached`] as [`Attempt::transfer_call`]
/// makes a transfer, each retry said with the reason [`failure_why`] gives, and its last call ended by `judge`. When
/// that call failed as a connection fails with no retry left, the failure `judge` gives is the run's
/// [`End::TransferFailed`]. A retried fetch writes into the same quarantine.
fn transfer_retried<T>(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    (network, args): (&Network<'_>, &[String]),
    mut judge: impl FnMut(&mut Attempt<'_, '_>, Called) -> Result<T, End>,
) -> Result<T, End> {
    let transferred = attempt.transfer_call(
        GIT_SSH_FAILED,
        network.watch,
        |attempt, watch| reached(attempt, worktree, remote, &Network { watch, ..*network }, args),
        |called| failure_why(worktree.target.root, network, args, called),
    )?;
    match judge(attempt, transferred.called) {
        Err(End::Failed(why)) if transferred.exhausted => Err(End::TransferFailed(why)),
        end => end,
    }
}

/// Why the call `network` with `args` in the worktree at `root`, made by [`reached`], failed: its cut, or git's
/// failure.
fn failure_why(root: &str, network: &Network<'_>, args: &[String], called: &Called) -> String {
    match called.cut {
        Some(cut) => escaped(&cut.reason(&format!("git {}", network.verb))),
        None => git_failure_why(root, args, called),
    }
}

/// git with `args` in `worktree`, the call `network` that reaches the builder: retried when it failed before the
/// banner, its lines kept out of the log, and killed as its watch says or at a line longer than the cap; the call that
/// counts, however it ended. A retried call is given the same variables, so a retried fetch writes into the same
/// quarantine.
fn reached(
    attempt: &mut Attempt<'_, '_>,
    worktree: &Worktree<'_>,
    remote: &Remote<'_>,
    network: &Network<'_>,
    args: &[String],
) -> Result<Called, End> {
    let mut set = network.set.to_vec();
    set.extend(remote.ssh.map(|ssh| ("GIT_SSH_COMMAND", OsStr::new(ssh))));
    let (called, _) = attempt.with_retry(GIT_SSH_FAILED, |attempt| {
        attempt.git_in(worktree.root(), &worktree.git, args, &set, network.watch)
    })?;
    Ok(called)
}

/// The call `network` with `args` that [`reached`] made, ended: a cut or a failure is the run's, or its interrupt when
/// the console interrupt was raised during the call.
fn checked(attempt: &mut Attempt<'_, '_>, worktree: &Worktree<'_>, network: &Network<'_>, args: &[String], called: Called) -> Result<Called, End> {
    if called.cut.is_some() {
        attempt.noted(&called);
        return Err(End::Failed(failure_why(worktree.target.root, network, args, &called)));
    }
    if called.status != 0 {
        attempt.go_on()?;
        return Err(End::Failed(failure_why(worktree.target.root, network, args, &called)));
    }
    Ok(called)
}

/// The line said for the commit the fetch brought when it is not the one the builder advertised, `back`, or was not
/// made from the worktree's snapshot; `None` when it is and was. One `rev-list --parents` line of `FETCH_HEAD`, read
/// through the quarantine, holds both answers; `--` keeps a worktree file named `FETCH_HEAD` from making it ambiguous.
/// Only when that call fails is `FETCH_HEAD` itself asked for, so one that cannot be read fails the run as its own.
fn stale(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>) -> Result<Option<String>, End> {
    let asked = ["rev-list", "--parents", "-n", "1", "FETCH_HEAD", "--"];
    let parents = match line(attempt, worktree, &asked, &back.quarantine.env()) {
        Err(End::Failed(why)) => {
            let fetched = line(attempt, worktree, &["rev-parse", "FETCH_HEAD"], &[])?;
            if fetched == back.commit {
                return Err(End::Failed(why));
            }
            fetched
        }
        read => read?,
    };
    let fetched = parents.split(' ').next().unwrap_or_default();
    let ours = fetched == back.commit && from_snapshot(&parents, worktree.snapshot());
    Ok((!ours).then(|| ignored_line(fetched, worktree.snapshot())))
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
/// from the worktree, either named as Windows opens it or by a name shaped as its 8.3 alias, or one the back commit
/// makes a symbolic link or a submodule. `None` when every path may be written.
pub(crate) fn forbidden(listing: &str) -> Option<String> {
    entries(listing).into_iter().find_map(|entry| {
        let link = LINK_MODES.contains(&entry.new_mode);
        entry
            .paths
            .into_iter()
            .find(|path| link || is_git_s(path) || is_lfs_config(path))
            .map(str::to_owned)
    })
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

/// Where the sync-back's two calls that reach the builder go: the push's URL and ssh, the fetch's own pack command,
/// and the ref the back commit lives at.
struct Remote<'a> {
    url: &'a str,
    pack: Option<&'a str>,
    ssh: Option<&'a str>,
    reference: &'a str,
}

impl Remote<'_> {
    /// The words of a call: its `words`, the pack command when there is one, then `--`, the URL and the ref.
    fn args(&self, words: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        args.extend(self.pack.map(|pack| format!("--upload-pack={pack}")));
        args.extend(["--".to_owned(), self.url.to_owned(), self.reference.to_owned()]);
        args
    }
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
mod tests {
    use std::ffi::OsStr;
    use std::fs::{File, FileTimes, OpenOptions};
    use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime};

    use gate_inputs::lfs::ATTRIBUTE_ROOM;
    use gate_state::StateRoot;
    use gate_win32::Interrupt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_WRITE_ATTRIBUTES};

    use super::{
        ATTRIBUTES, Attributes, AutoCrlf, Back, BackCommit, FETCH_WORDS, Fixes, LineEnds, Overlap, Quarantine, Remote, Staged, Synced, Target,
        Worktree, advertised, after_keep, alternates, attribute_slices, auto_crlf, converts_to_crlf, entries, fetch, filtered, forbidden,
        from_snapshot, has_back, ignored_line, in_the_way_line, incoming_name, incoming_owner, listed_paths, move_plan, names_odd_driver,
        not_applied_line, overlap, pair_unchanged_line, read_attributes, receive, refused_end, see_diff, swept, sync_back, sync_back_ended_line,
        synced_line, syncing_line, total, touched_line, tree_removed, unchanged_line, unmoved_line, weight, written_blobs, written_line,
    };
    use crate::commit::forward::Checked;
    use crate::remote::RemoteCall;
    use crate::remote::client::{Attempt, End};
    use crate::remote::git::{self, Git};
    use crate::remote::snapshot::{Snapshot, repository};
    use crate::remote::transport::{Local, Profile, Program, PushTarget, Transport, Wire};
    use crate::remote::worktree_lock::tests::routed;
    use crate::slots;
    use gate_router::escaped;
    use gate_router::{CarriedSibling, FolderId, RemoteRun, sibling_root};

    const BACK: &str = "8e8777a0e71c530018dc15bdebd7288f4f432aa4";
    const SNAPSHOT: &str = "b8a4812193314ab4b2404479b93f2338078c69eb";
    /// Where the lines of a kept back commit point, for [`SNAPSHOT`] and [`BACK`].
    const SEE: &str = "see git diff b8a48121 8e8777a0";

    #[test]
    fn a_failure_whose_changes_are_kept_says_where_to_see_them() {
        assert_eq!(see_diff(SNAPSHOT, BACK), SEE);
        let (end, said) = after_keep(End::Failed("git apply failed".to_owned()), Ok(()), SEE);
        assert!(
            matches!(&end, End::Failed(why) if why == "git apply failed; the changes are kept: see git diff b8a48121 8e8777a0"),
            "{end:?}"
        );
        assert_eq!(said, None, "the failure's own line says it");
    }

    /// The lines a sync-back says when the command changed nothing, the builder and the pair's repository named in each.
    #[test]
    fn a_sync_back_that_changed_nothing_says_so() {
        assert_eq!(
            unchanged_line("builder"),
            "gate: the command changed no tracked file on builder; nothing to bring back"
        );
        assert_eq!(
            pair_unchanged_line("app", "builder"),
            "gate: the command changed no tracked file in app on builder; nothing to bring back"
        );
        assert_eq!(
            pair_unchanged_line("a\r\nb", "builder"),
            r"gate: the command changed no tracked file in a\r\nb on builder; nothing to bring back",
            "a name from the builder cannot break the line"
        );
    }

    /// The two lines a sync-back says around its work, the builder that made the back commit named in each.
    #[test]
    fn a_sync_back_says_its_start_and_end() {
        assert_eq!(syncing_line("mac-1"), "gate: syncing back from mac-1");
        assert_eq!(
            sync_back_ended_line("mac-1", Duration::from_millis(1240)),
            "gate: sync-back from mac-1 ended in 1.2 s"
        );
    }

    #[test]
    fn a_failure_whose_changes_could_not_be_kept_says_both_reasons() {
        let (end, said) = after_keep(End::Failed("git apply failed".to_owned()), Err("git update-ref failed".to_owned()), SEE);
        assert!(
            matches!(&end, End::Failed(why) if why == "git apply failed; the changes could not be kept either: git update-ref failed"),
            "{end:?}"
        );
        assert_eq!(said, None);
    }

    #[test]
    fn an_interrupt_whose_changes_are_kept_stays_an_interrupt_and_says_where_they_are() {
        let (end, said) = after_keep(End::Interrupted, Ok(()), SEE);
        assert!(matches!(end, End::Interrupted), "{end:?}");
        assert_eq!(
            said.as_deref(),
            Some("gate: the run was interrupted; the changes are kept: see git diff b8a48121 8e8777a0")
        );
    }

    #[test]
    fn an_interrupt_whose_changes_could_not_be_kept_fails_with_both() {
        let (end, said) = after_keep(End::Interrupted, Err("git update-ref failed".to_owned()), SEE);
        assert!(
            matches!(&end, End::Failed(why) if why == "the run was interrupted, and the changes could not be kept: git update-ref failed"),
            "{end:?}"
        );
        assert_eq!(said, None);
    }

    #[test]
    fn any_other_end_stands_and_a_failed_keep_beside_it_is_said() {
        let (end, said) = after_keep(End::Status(3), Err("git update-ref failed".to_owned()), SEE);
        assert!(matches!(end, End::Status(3)), "{end:?}");
        assert_eq!(said.as_deref(), Some("gate: the changes could not be kept: git update-ref failed"));
        let (end, said) = after_keep(End::Status(3), Ok(()), SEE);
        assert!(matches!(end, End::Status(3)), "{end:?}");
        assert_eq!(said, None);
    }

    /// git's call to the builder fails while the console interrupt is raised, as a Ctrl+C ends the git it reaches: the
    /// run is an interrupt, not the client's failure. The worktree is a repository of the test's own, so the fetch finds
    /// its pack folder and git's fetch itself runs.
    #[test]
    fn a_ctrl_c_during_a_sync_back_call_to_the_builder_is_an_interrupt() {
        let folder = crate::test_support::temp_dir().join(format!("gate-sync-back-interrupt-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the test's folder can be made");
        let root = folder.to_string_lossy().into_owned();
        let log = folder.join("out.log");
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let interrupt = Interrupt::install().expect("the console handler is installed");
        interrupt.raise();
        let call = RemoteCall {
            commit_stage: false,
            critical: false,
            cross_build: None,
            builder: &crate::test_support::HOST,
            key: "app-1a2b3c4d",
            lane: None,
            session: "0123456789abcdef0123456789abcdef",
            root: &root,
            root_id: crate::route::root_id(&root).expect("the test's folder's id is read"),
            leaf: "app",
            siblings: Vec::new(),
            repo: "app",
            subfolder: "",
            words: &[],
            outputs: &[],
            outputs_withheld: false,
            bins_withheld: false,
            declared_no_outputs: false,
            pre_restore: None,
            failure_outputs: &[],
            dropped_no_build: false,
            send: None,
            desktop: None,
            inputs: &[],
            user_tools: &[],
            log: &log,
            timeout: 60,
            usual: None,
            stall: 60,
            tail: 0,
            no_markers: false,
            bring_tracked: &[],
            lock: None,
            godot: None,
            env: &[],
            interrupt: Some(interrupt),
            state: &state,
            state_dir: Path::new(r"C:\gate-sync-back-tests"),
            spare_folders: &[],
            warmth: crate::remote::Warmth::Unasked,
        };
        let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
        let mut attempt = Attempt::for_tests(&call, &transport);
        let git = Git::find(&folder).expect("git is found");
        git.output(&git::Call::bounded(&folder, &["init", "--quiet"], git::GIT_BOUNDS))
            .expect("the test's folder is made a repository");
        let objects = folder.join(".git").join("objects");
        let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
        let remote = Remote {
            url: r"C:\gate-sync-back-tests\no-such.git",
            pack: None,
            ssh: None,
            reference: "refs/gate-back/app-1a2b3c4d",
        };

        let snapshot = Snapshot {
            commit: SNAPSHOT.to_owned(),
            bridge: None,
            objects: objects.clone(),
            head: None,
            base: None,
        };
        let target = Target::new(routed("app", &root), "app", &snapshot, "app-1a2b3c4d");
        let worktree = Worktree {
            target: &target,
            git,
            pair: false,
        };

        let listed = has_back(&mut attempt, &worktree, &remote);
        std::fs::remove_file(&log).expect("the ls-remote's call opened the log");
        let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

        assert!(matches!(listed, Err(End::Interrupted)), "the ls-remote: {listed:?}");
        assert!(matches!(fetched, Err(End::Interrupted)), "the fetch: {fetched:?}");
        assert!(log.exists(), "the fetch's own git call was started, which opens the log");
        std::fs::remove_dir_all(&folder).expect("the test's folder can be removed");
    }

    /// The longest a move or removal test lets a held file be waited for: a guard against a hang, never a timing bound.
    const HANG_GUARD: Duration = Duration::from_secs(600);
    /// The nonce of every test's quarantine.
    const NONCE: &str = "0123456789ab";

    /// A new, empty object store of the test `name`'s own, holding only its `pack` folder.
    fn store(name: &str) -> PathBuf {
        let objects = crate::test_support::temp_dir().join(format!("gate-quarantine-{name}-{}", std::process::id()));
        if objects.exists() {
            std::fs::remove_dir_all(&objects).expect("an earlier run's store is removed");
        }
        std::fs::create_dir_all(objects.join("pack")).expect("the store can be made");
        objects
    }

    /// The store of the test `name`'s own and this process's quarantine in it, started at 1.
    fn quarantined(name: &str) -> (PathBuf, Quarantine) {
        let objects = store(name);
        let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
        (objects, quarantine)
    }

    /// Writes `text` to the file `path`, making its folder.
    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("a file has a folder")).expect("the file's folder can be made");
        std::fs::write(path, text).expect("the file can be written");
    }

    /// Makes `link` a junction to `target`.
    #[expect(clippy::disallowed_methods, reason = "a test's one mklink takes no spawn lock")]
    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("cmd.exe runs");
        assert!(made.status.success(), "a junction needs no privilege: {made:?}");
    }

    /// The file `path` opened without delete sharing, as a scanner or a live git holds it, which refuses its move.
    fn held_open(path: &Path) -> File {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .expect("the file can be held open")
    }

    #[test]
    fn the_quarantine_is_named_for_the_gate_s_pid_start_and_nonce() {
        assert_eq!(
            incoming_name(4242, 1_760_000_000_123, NONCE),
            "incoming-gate-4242-1760000000123-0123456789ab"
        );
        assert_eq!(
            incoming_owner("incoming-gate-4242-1760000000123-0123456789ab"),
            Some((4242, 1_760_000_000_123))
        );
        for name in [
            "incoming-gate-x-1-ab",
            "incoming-gate-4242-1760000000123",
            "incoming-gate-4242-1760000000123-",
            "incoming-gate-4242--ab",
            "incoming-gate-",
            "incoming-1-2-ab",
        ] {
            assert_eq!(incoming_owner(name), None, "{name}");
        }
        let (objects, quarantine) = quarantined("name");
        let folder = objects.join(format!("incoming-gate-{}-1-{NONCE}", std::process::id()));
        assert_eq!(quarantine.folder, folder);
        assert!(folder.is_dir(), "the folder is made");
        assert_eq!(
            quarantine.env(),
            [
                ("GIT_OBJECT_DIRECTORY", folder.as_os_str()),
                ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects.as_os_str())
            ]
        );
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// The packs go in first, every `.idx` after every other file of the packs and a `.keep` or a `tmp_*` never, then
    /// the loose objects, into a two-digit folder made when missing; a file the store already holds is not replaced,
    /// and its copy stays in the quarantine until the quarantine is removed.
    #[test]
    fn the_move_puts_the_indexes_last_never_a_keep_and_replaces_nothing() {
        let (objects, quarantine) = quarantined("order");
        let folder = quarantine.folder.clone();
        let pack = folder.join("pack");
        for name in [
            "pack-aa.idx",
            "pack-aa.pack",
            "pack-aa.rev",
            "pack-aa.keep",
            "pack-bb.idx",
            "pack-bb.pack",
            "tmp_pack_x1",
        ] {
            put(&pack.join(name), name);
        }
        put(&folder.join("ab").join("cdef"), "new loose");
        put(&folder.join("12").join("3456"), "loose copy");
        put(&objects.join("12").join("3456"), "loose held");
        put(&objects.join("pack").join("pack-bb.pack"), "pack held");

        let plan: Vec<PathBuf> = move_plan(&folder, &objects)
            .expect("the quarantine can be listed")
            .into_iter()
            .map(|(source, _)| source)
            .collect();
        let moved = quarantine.moved_in(HANG_GUARD, || {});

        let sources = ["pack-aa.pack", "pack-aa.rev", "pack-bb.pack", "pack-aa.idx", "pack-bb.idx"].map(|name| pack.join(name));
        let loose = [folder.join("12").join("3456"), folder.join("ab").join("cdef")];
        assert_eq!(plan, [&sources[..], &loose[..]].concat());
        assert_eq!(moved, Ok(()));
        let read = |path: PathBuf| std::fs::read_to_string(path).expect("the file is there");
        for name in ["pack-aa.pack", "pack-aa.rev", "pack-aa.idx", "pack-bb.idx"] {
            assert_eq!(read(objects.join("pack").join(name)), name, "{name} went in");
        }
        assert!(!objects.join("pack").join("pack-aa.keep").exists(), "a .keep never goes in");
        assert!(pack.join("pack-aa.keep").exists(), "the .keep stays for the quarantine's removal");
        assert_eq!(
            read(objects.join("pack").join("pack-bb.pack")),
            "pack held",
            "a pack the store holds is not replaced"
        );
        assert_eq!(
            read(objects.join("ab").join("cdef")),
            "new loose",
            "a loose object went in, its folder made"
        );
        assert_eq!(
            read(objects.join("12").join("3456")),
            "loose held",
            "a loose object the store holds is not replaced"
        );
        assert!(folder.join("12").join("3456").exists(), "its copy is left to the quarantine's removal");
        assert_eq!(quarantine.removed(HANG_GUARD, || {}), None);
        assert!(!folder.exists(), "the quarantine is removed whole");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// A file held open when the move first tries it is let go at its first wait: it is moved then.
    #[test]
    fn a_file_let_go_while_the_move_waits_is_moved() {
        let (objects, quarantine) = quarantined("let-go");
        let source = quarantine.folder.join("pack").join("pack-cc.pack");
        put(&source, "pack");
        let mut held = Some(held_open(&source));
        let mut waits = 0;

        let moved = quarantine.moved_in(HANG_GUARD, || {
            waits += 1;
            held.take();
        });

        assert_eq!(moved, Ok(()));
        assert!(objects.join("pack").join("pack-cc.pack").exists(), "the pack went in");
        assert!(waits >= 1, "the move waited for the held file");
        assert_eq!(quarantine.removed(HANG_GUARD, || {}), None);
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// A pack held open past the move's wait stops the move before its index goes in: the quarantine is marked kept and
    /// is not removed, and the reason names the file and the folder it is kept in.
    #[test]
    fn a_file_held_past_the_wait_keeps_the_quarantine_and_says_where() {
        let (objects, quarantine) = quarantined("held");
        let folder = quarantine.folder.clone();
        let source = folder.join("pack").join("pack-dd.pack");
        put(&source, "pack");
        put(&folder.join("pack").join("pack-dd.idx"), "idx");
        let handle = held_open(&source);

        let moved = quarantine.moved_in(Duration::from_millis(50), || {});

        let why = moved.expect_err("a file held past the wait cannot move");
        let start = format!(
            "the fetched objects could not be moved into the repository: {}: ",
            escaped(&Path::new("pack").join("pack-dd.pack").display().to_string())
        );
        assert!(why.starts_with(&start), "{why}");
        let end = format!("(os error 32); they are kept in {}", escaped(&folder.display().to_string()));
        assert!(why.ends_with(&end), "{why}");
        assert_eq!(unmoved_line(&why), format!("gate: remote changes not applied: {why}"));
        assert!(
            !objects.join("pack").join("pack-dd.idx").exists(),
            "the index never goes in before its pack"
        );
        assert!(folder.join("gate-kept").exists(), "the quarantine is marked kept");
        drop(handle);
        assert_eq!(
            quarantine.removed(HANG_GUARD, || {}),
            None,
            "a kept quarantine is not removed, and nothing is said"
        );
        assert!(source.exists(), "the kept quarantine holds the pack");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// A pid no process has: Windows pids are multiples of 4.
    const DEAD_PID: u32 = u32::MAX - 1;
    /// A day.
    const DAY: Duration = Duration::from_hours(24);

    /// A folder `name` in the store `objects` holding a pack: the folder.
    fn leftover(objects: &Path, name: &str) -> PathBuf {
        let folder = objects.join(name);
        put(&folder.join("pack").join("pack-ee.pack"), "pack");
        folder
    }

    /// Marks the quarantine `folder` kept, its mark last written at `at`.
    fn marked(folder: &Path, at: SystemTime) {
        let mark = folder.join("gate-kept");
        std::fs::write(&mark, "").expect("the mark can be written");
        let file = OpenOptions::new().write(true).open(&mark).expect("the mark can be opened");
        file.set_modified(at).expect("the mark's last write can be set");
    }

    /// The sweep removes the quarantine of a gate whose pid no process has, and of one whose pid a process started at
    /// another time has, and a kept one whose mark is over 7 days old; it leaves this live gate's own, a kept one whose
    /// mark is younger, and every folder whose name does not read as a quarantine's, and says nothing.
    #[test]
    fn the_sweep_removes_the_quarantines_of_gates_that_ended_and_leaves_the_rest() {
        let objects = store("sweep");
        let pid = std::process::id();
        let start = slots::epoch_ms(gate_win32::process_start().expect("this process's start can be read"));
        let now = SystemTime::now();
        let dead = leftover(&objects, &incoming_name(DEAD_PID, 1, NONCE));
        let reused = leftover(&objects, &incoming_name(pid, start + 1, NONCE));
        let live = leftover(&objects, &incoming_name(pid, start, NONCE));
        let young = leftover(&objects, &incoming_name(DEAD_PID, 2, NONCE));
        marked(&young, now - 6 * DAY);
        let old = leftover(&objects, &incoming_name(DEAD_PID, 3, NONCE));
        marked(&old, now - 8 * DAY);
        let unreadable = leftover(&objects, &format!("incoming-gate-x-1-{NONCE}"));
        let other = leftover(&objects, "info");

        let said = swept(&objects, now, slots::gate_liveness);

        assert_eq!(said, Vec::<String>::new(), "a removal says nothing");
        assert!(!dead.exists(), "a dead pid's quarantine is removed");
        assert!(!reused.exists(), "a quarantine whose pid another process now has is removed");
        assert!(live.exists(), "a live gate's quarantine is left");
        assert!(young.exists(), "a kept quarantine under 7 days old is left");
        assert!(!old.exists(), "a kept quarantine over 7 days old is removed");
        assert!(unreadable.exists(), "a name that does not read as a quarantine's is left");
        assert!(other.exists(), "a folder that is no quarantine is left");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// A dead gate's quarantine holding a file another process holds open cannot be removed: one line says so.
    #[test]
    fn a_quarantine_the_sweep_cannot_remove_is_said_once() {
        let objects = store("sweep-held");
        let folder = leftover(&objects, &incoming_name(DEAD_PID, 1, NONCE));
        put(&folder.join("pack").join("pack-ee.idx"), "idx");
        let handle = held_open(&folder.join("pack").join("pack-ee.pack"));

        let said = swept(&objects, SystemTime::now(), slots::gate_liveness);

        let start = format!("gate: remote could not remove {}: ", escaped(&folder.display().to_string()));
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with(&start), "{said:?}");
        assert!(folder.exists(), "the folder stays");
        drop(handle);
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// A quarantine whose `pack` is a file cannot be listed: the move fails as any move that fails does, the folder
    /// kept and marked, and the reason says the listing failed.
    #[test]
    fn a_quarantine_that_cannot_be_listed_is_kept_as_a_failed_move() {
        let (objects, quarantine) = quarantined("unlisted");
        let folder = quarantine.folder.clone();
        put(&folder.join("pack"), "not a folder");

        let moved = quarantine.moved_in(HANG_GUARD, || {});

        let why = moved.expect_err("a quarantine that cannot be listed cannot be moved");
        let start = "the fetched objects could not be moved into the repository: cannot list the quarantine: ";
        assert!(why.starts_with(start), "{why}");
        let end = format!("; they are kept in {}", escaped(&folder.display().to_string()));
        assert!(why.ends_with(&end), "{why}");
        assert!(folder.join("gate-kept").exists(), "the quarantine is marked kept");
        assert_eq!(quarantine.removed(HANG_GUARD, || {}), None);
        assert!(folder.exists(), "a kept quarantine is not removed");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// A pack's index held open past the wait stops the move after its other files went in: they are returned to the
    /// quarantine, so the store holds no file of the pack, and the quarantine is kept whole.
    #[test]
    fn a_move_that_fails_part_way_returns_what_it_moved() {
        let (objects, quarantine) = quarantined("rollback");
        let folder = quarantine.folder.clone();
        let pack = folder.join("pack");
        let names = ["pack-ff.pack", "pack-ff.rev", "pack-ff.idx"];
        for name in names {
            put(&pack.join(name), name);
        }
        put(&folder.join("ab").join("cdef"), "loose");
        let handle = held_open(&pack.join("pack-ff.idx"));

        let moved = quarantine.moved_in(Duration::from_millis(50), || {});

        drop(handle);
        let why = moved.expect_err("an index held past the wait cannot move");
        assert!(why.contains("pack-ff.idx"), "{why}");
        assert!(!why.contains("could not be returned"), "{why}");
        let store: Vec<_> = std::fs::read_dir(objects.join("pack"))
            .expect("the store's pack folder can be listed")
            .collect();
        assert!(store.is_empty(), "the store holds no file of the pack: {store:?}");
        for name in names {
            assert!(pack.join(name).exists(), "{name} is in the quarantine");
        }
        assert!(!objects.join("ab").join("cdef").exists(), "no loose object went in");
        assert!(folder.join("gate-kept").exists(), "the quarantine is marked kept");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// A quarantine folder that is gone by the move fails it: nothing is kept, and the reason says the folder is gone.
    #[test]
    fn a_quarantine_that_is_gone_fails_the_move() {
        let (objects, quarantine) = quarantined("gone");
        std::fs::remove_dir(&quarantine.folder).expect("the quarantine can be removed");

        let moved = quarantine.moved_in(HANG_GUARD, || {});

        assert_eq!(
            moved,
            Err("the fetched objects could not be moved into the repository: the quarantine folder is gone".to_owned())
        );
        assert_eq!(quarantine.removed(HANG_GUARD, || {}), None, "a folder already gone counts as removed");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// Sets the creation time of the folder `folder` to `at`.
    fn created(folder: &Path, at: SystemTime) {
        let handle = OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
            .expect("the folder can be opened");
        handle
            .set_times(FileTimes::new().set_created(at))
            .expect("the folder's creation time can be set");
    }

    /// A kept quarantine whose mark was last written in the future is aged by its folder's creation instead: one made 8
    /// days ago is removed, one made now is left.
    #[test]
    fn a_kept_quarantine_whose_mark_lies_in_the_future_is_aged_by_its_folder() {
        let objects = store("sweep-future");
        let now = SystemTime::now();
        let old = leftover(&objects, &incoming_name(DEAD_PID, 1, NONCE));
        marked(&old, now + DAY);
        created(&old, now - 8 * DAY);
        let young = leftover(&objects, &incoming_name(DEAD_PID, 2, NONCE));
        marked(&young, now + DAY);

        let said = swept(&objects, now, slots::gate_liveness);

        assert_eq!(said, Vec::<String>::new());
        assert!(!old.exists(), "a folder made 8 days ago is removed");
        assert!(young.exists(), "a folder made now is left");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// The sweep leaves at most 3 kept quarantines of gates that ended, the newest, whatever their age; a live gate's
    /// kept quarantine is neither touched nor counted.
    #[test]
    fn the_sweep_leaves_the_three_newest_kept_quarantines() {
        let objects = store("sweep-most");
        let now = SystemTime::now();
        let kept: Vec<PathBuf> = (1..=5_u64)
            .map(|days| {
                let folder = leftover(&objects, &incoming_name(DEAD_PID, days, NONCE));
                marked(&folder, now - u32::try_from(days).expect("a few days") * DAY);
                folder
            })
            .collect();
        let start = slots::epoch_ms(gate_win32::process_start().expect("this process's start can be read"));
        let live = leftover(&objects, &incoming_name(std::process::id(), start, NONCE));
        marked(&live, now);

        let said = swept(&objects, now, slots::gate_liveness);

        assert_eq!(said, Vec::<String>::new());
        let left: Vec<bool> = kept.iter().map(|folder| folder.exists()).collect();
        assert_eq!(left, [true, true, true, false, false], "the two oldest are removed");
        assert!(live.exists(), "a live gate's quarantine is left");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    #[test]
    fn a_back_commit_of_this_snapshot_alone_is_one_parent_and_it() {
        assert!(from_snapshot(&format!("{BACK} {SNAPSHOT}"), SNAPSHOT), "one parent, the snapshot");
        assert!(
            !from_snapshot(&format!("{BACK} 6a1c2f3d4e5f60718293a4b5c6d7e8f90a1b2c3d"), SNAPSHOT),
            "another parent"
        );
        assert!(!from_snapshot(BACK, SNAPSHOT), "no parent at all");
        assert!(!from_snapshot("", SNAPSHOT), "no line");
        assert!(
            !from_snapshot(&format!("{BACK} {SNAPSHOT} 6a1c2f3d4e5f60718293a4b5c6d7e8f90a1b2c3d"), SNAPSHOT),
            "two parents"
        );
    }

    #[test]
    fn only_the_ref_named_whole_is_the_advertised_back_commit() {
        let lines = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>();
        let reference = "refs/gate-back/app-1a2b3c4d";
        assert_eq!(advertised(&lines(&[&format!("{BACK}\t{reference}")]), reference), Some(BACK.to_owned()));
        assert_eq!(
            advertised(
                &lines(&[&format!("{SNAPSHOT}\trefs/gate-back/x/{reference}"), &format!("{BACK}\t{reference}")]),
                reference
            ),
            Some(BACK.to_owned()),
            "a ref that ends in the name is another's"
        );
        assert_eq!(
            advertised(&lines(&[&format!("{SNAPSHOT}\trefs/gate-back/x/{reference}")]), reference),
            None
        );
        assert_eq!(advertised(&lines(&["warning: something", ""]), reference), None, "no ref line");
    }

    /// One entry of `diff-tree -r -z --raw`: its modes, its change and its paths, each field ended by NUL.
    fn entry(old: &str, new: &str, change: &str, paths: &[&str]) -> String {
        let mut text = format!(":{old} {new} {SNAPSHOT} {BACK} {change}\0");
        for path in paths {
            text.push_str(path);
            text.push('\0');
        }
        text
    }

    #[test]
    fn a_back_commit_may_not_touch_git_s_own_files_or_make_a_link_or_a_submodule() {
        let plain = entry("100644", "100644", "M", &["src/a.txt"]);
        let added = entry("000000", "100755", "A", &["run.sh"]);
        assert_eq!(forbidden(&format!("{plain}{added}")), None, "files git does not read itself");
        assert_eq!(forbidden(""), None, "no change");
        for (listing, path) in [
            (entry("100644", "100644", "M", &[".gitignore"]), ".gitignore"),
            (entry("000000", "100644", "A", &["sub/.GitAttributes"]), "sub/.GitAttributes"),
            (entry("000000", "100644", "A", &[".gitmodules"]), ".gitmodules"),
            (
                entry("000000", "100644", "A", &["deep/.git/hooks/pre-commit"]),
                "deep/.git/hooks/pre-commit",
            ),
            (entry("000000", "120000", "A", &["link"]), "link"),
            (entry("100644", "120000", "T", &["was-a-file"]), "was-a-file"),
            (entry("000000", "160000", "A", &["vendor/lib"]), "vendor/lib"),
            (entry("100644", "100644", "R100", &["a.txt", ".gitignore"]), ".gitignore"),
        ] {
            assert_eq!(forbidden(&format!("{plain}{listing}")), Some(path.to_owned()), "{listing:?}");
        }
        let deleted_link = entry("120000", "000000", "D", &["old-link"]);
        assert_eq!(forbidden(&deleted_link), None, "a link the back commit removes");
        let first = format!(
            "{}{}",
            entry("000000", "120000", "A", &["one"]),
            entry("000000", "100644", "A", &[".gitignore"])
        );
        assert_eq!(forbidden(&first), Some("one".to_owned()), "the first path it names");
    }

    /// The blob ids of the files the `diff-tree -r -z --raw` `listing` writes, in its order.
    fn ids(listing: &str) -> Vec<&str> {
        written_blobs(listing).iter().map(|file| file.id).collect()
    }

    /// One entry of `diff-tree -r -z --raw` whose new blob is `new_id`: its modes, its change and its paths.
    fn written_entry(old: &str, new: &str, new_id: &str, change: &str, paths: &[&str]) -> String {
        let mut text = format!(":{old} {new} {SNAPSHOT} {new_id} {change}\0");
        for path in paths {
            text.push_str(path);
            text.push('\0');
        }
        text
    }

    #[test]
    fn a_back_commit_counts_each_path_it_writes_and_nothing_it_deletes() {
        let shared = "1111111111111111111111111111111111111111";
        let other = "2222222222222222222222222222222222222222";
        let zeros = "0000000000000000000000000000000000000000";
        let listing = [
            written_entry("000000", "100644", shared, "A", &["a.bin"]),
            written_entry("000000", "100755", shared, "A", &["run.sh"]),
            written_entry("100644", "100644", other, "M", &["c.txt"]),
            written_entry("100644", "000000", zeros, "D", &["gone.txt"]),
            written_entry("100644", "100644", other, "R100", &[":100644 100644 x y A", "renamed.txt"]),
        ]
        .concat();

        let blobs = ids(&listing);

        assert_eq!(blobs, [shared, shared, other, other], "per path, the deletion left out");
        assert_eq!(total("5\n5\n7\n7\n", &blobs, &[1; 4]), Ok(24), "a blob two paths share counts twice");
        assert_eq!(ids(""), Vec::<&str>::new(), "no change writes nothing");
        assert_eq!(total("", &[], &[]), Ok(0));
        assert_eq!(
            total("18446744073709551615\n1\n", &[shared, other], &[1, 1]),
            Ok(u64::MAX),
            "the sum stops at the most a u64 holds"
        );
    }

    /// A path field is read by its entry's count, so a name that starts with `:` and looks like a header is a path: the
    /// first entry writes that name, and the next real entry's link is still seen.
    #[test]
    fn a_path_that_looks_like_a_header_is_read_as_a_path() {
        let zeros = "0000000000000000000000000000000000000000";
        let first = "1111111111111111111111111111111111111111";
        let second = "2222222222222222222222222222222222222222";
        let crafted = ":000000 120000 aaaa bbbb A";
        let listing = format!(":000000 100644 {zeros} {first} A\0{crafted}\0:000000 120000 {zeros} {second} A\0evil\0");

        let read = entries(&listing);

        let paths: Vec<&[&str]> = read.iter().map(|entry| entry.paths.as_slice()).collect();
        assert_eq!(paths, [&[crafted][..], &["evil"][..]]);
        assert_eq!(forbidden(&listing), Some("evil".to_owned()), "the link the second entry makes");
        assert_eq!(ids(&listing), [first], "the crafted name is a file the first entry writes");
    }

    #[test]
    fn an_answer_that_is_not_a_size_for_each_blob_is_never_a_size() {
        let id = "1111111111111111111111111111111111111111";
        assert_eq!(
            total(&format!("{id} missing\n"), &[id], &[1]),
            Err(format!("it answered '{id} missing' for {id}"))
        );
        assert_eq!(total("5\n", &[id, id], &[1, 1]), Err("it answered 1 line(s) for 2 object(s)".to_owned()));
        assert_eq!(total("5\n5\n", &[id], &[1]), Err("it answered 2 line(s) for 1 object(s)".to_owned()));
        assert_eq!(total("-1\n", &[id], &[1]), Err(format!("it answered '-1' for {id}")));
    }

    #[test]
    fn a_back_commit_that_writes_one_byte_past_the_cap_is_refused() {
        assert_eq!(written_line(1_048_576, 1_048_576, SNAPSHOT, BACK), None, "the cap itself passes");
        assert_eq!(
            written_line(1_048_577, 1_048_576, SNAPSHOT, BACK).as_deref(),
            Some("gate: remote changes not applied: they would write 1.0 MiB into the worktree, more than 1.0 MiB; see git diff b8a48121 8e8777a0")
        );
        assert_eq!(
            written_line(8_388_608, 1_048_576, SNAPSHOT, BACK).as_deref(),
            Some("gate: remote changes not applied: they would write 8.0 MiB into the worktree, more than 1.0 MiB; see git diff b8a48121 8e8777a0")
        );
    }

    /// The paths `names` as the lists [`overlap`] compares.
    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// The [`Overlap`] naming `first` with `more` beside it.
    fn named(first: &str, more: usize) -> Overlap {
        Overlap {
            first: first.to_owned(),
            more,
        }
    }

    #[test]
    fn a_change_the_worktree_did_not_touch_is_applied() {
        assert_eq!(overlap(&paths(&["a.txt"]), &[]), None, "a clean worktree meets nothing");
    }

    #[test]
    fn a_change_the_worktree_changed_is_refused() {
        assert_eq!(overlap(&paths(&["a.txt"]), &paths(&["a.txt"])), Some(named("a.txt", 0)));
    }

    #[test]
    fn a_folder_compared_without_regard_to_case_is_refused() {
        assert_eq!(overlap(&paths(&["Dir/A.txt"]), &paths(&["dir/a.txt"])), Some(named("Dir/A.txt", 0)));
    }

    #[test]
    fn a_local_file_where_the_remote_adds_a_folder_is_refused() {
        assert_eq!(overlap(&paths(&["dir"]), &paths(&["dir/x.txt"])), Some(named("dir", 0)));
        assert_eq!(
            overlap(&paths(&["dir"]), &paths(&["dir/x.txt", "dir/y.txt"])),
            Some(named("dir", 0)),
            "one remote path meeting two local ones is named once"
        );
    }

    #[test]
    fn a_remote_file_where_the_worktree_has_a_folder_is_refused() {
        assert_eq!(overlap(&paths(&["dir/x.txt"]), &paths(&["dir"])), Some(named("dir/x.txt", 0)));
        assert_eq!(
            overlap(&paths(&["dir/x.txt", "dir/y.txt"]), &paths(&["dir"])),
            Some(named("dir/x.txt", 1)),
            "each remote path meeting the local one is counted"
        );
    }

    #[test]
    fn a_shared_name_prefix_is_no_overlap() {
        assert_eq!(
            overlap(&paths(&["dir/x.txt"]), &paths(&["dir2/y.txt", "dir.txt"])),
            None,
            "a prefix is a folder only across a separator"
        );
    }

    #[test]
    fn a_remote_delete_meeting_a_local_edit_is_refused() {
        let case = PairCase::new("remote-delete-local-edit");
        let app = case.plant_changes(0, &[], &["a.txt"]);
        put(&case.root(0).join("a.txt"), "edited\n");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
            "edited\n",
            "the worktree's own edit stands"
        );
        let refused = format!(
            "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_local_delete_meeting_a_remote_change_is_refused() {
        let case = PairCase::new("local-delete-remote-edit");
        let app = case.plant(0, &[("a.txt", "box\n")]);
        std::fs::remove_file(case.root(0).join("a.txt")).expect("a.txt is removed");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert!(!case.root(0).join("a.txt").exists(), "the worktree's own deletion stands");
        let refused = format!(
            "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_changed_gitattributes_file_at_any_depth_or_case_is_refused() {
        assert_eq!(overlap(&paths(&["a.txt"]), &paths(&[".gitattributes"])), Some(named(".gitattributes", 0)));
        assert_eq!(
            overlap(&paths(&["a.txt"]), &paths(&["sub/.GitAttributes"])),
            Some(named("sub/.GitAttributes", 0))
        );
        assert_eq!(
            overlap(&paths(&["a.txt"]), &paths(&["a.txt", ".gitattributes"])),
            Some(named("a.txt", 0)),
            "remote paths meeting local ones win over the attributes file"
        );
        assert_eq!(
            overlap(&paths(&["a.txt"]), &paths(&[".gitattributes", "sub/.gitattributes"])),
            Some(named(".gitattributes", 1)),
            "the attributes files are listed in the worktree's order"
        );
    }

    #[test]
    fn two_overlaps_name_the_first_and_count_the_rest() {
        assert_eq!(overlap(&paths(&["a.txt", "c.txt"]), &paths(&["a.txt", "c.txt"])), Some(named("a.txt", 1)));
        assert_eq!(
            overlap(&paths(&["c.txt", "a.txt"]), &paths(&["a.txt", "c.txt"])),
            Some(named("c.txt", 1)),
            "the remote changes' own order names the first"
        );
    }

    #[test]
    fn the_sync_back_lines_cut_the_commits_to_eight_hex_digits() {
        assert_eq!(
            ignored_line(BACK, SNAPSHOT),
            "gate: ignored stale remote changes 8e8777a0: not made from snapshot b8a48121"
        );
        assert_eq!(
            not_applied_line(
                SNAPSHOT,
                BACK,
                &Overlap {
                    first: "a.txt".to_owned(),
                    more: 0
                }
            ),
            "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff b8a48121 8e8777a0"
        );
        assert_eq!(
            in_the_way_line("gen", SNAPSHOT, BACK),
            "gate: remote changes not applied: gen is in the way here; see git diff b8a48121 8e8777a0"
        );
        assert_eq!(
            in_the_way_line("a\nb", SNAPSHOT, BACK),
            r"gate: remote changes not applied: a\nb is in the way here; see git diff b8a48121 8e8777a0",
            "a name from the worktree cannot break the line"
        );
        assert_eq!(
            not_applied_line(
                SNAPSHOT,
                BACK,
                &Overlap {
                    first: "a.txt".to_owned(),
                    more: 1
                }
            ),
            "gate: remote changes not applied: the worktree changed during the run: a.txt and 1 more; see git diff b8a48121 8e8777a0"
        );
        assert_eq!(
            not_applied_line(
                SNAPSHOT,
                BACK,
                &Overlap {
                    first: "a\nb.txt".to_owned(),
                    more: 0
                }
            ),
            r"gate: remote changes not applied: the worktree changed during the run: a\nb.txt; see git diff b8a48121 8e8777a0",
            "a name from the worktree cannot break the line"
        );
        assert_eq!(
            ignored_line("abc", "de"),
            "gate: ignored stale remote changes abc: not made from snapshot de"
        );
        assert_eq!(
            touched_line(".gitignore", SNAPSHOT, BACK),
            "gate: remote changes not applied: they touch .gitignore, which a sync-back never writes; see git diff b8a48121 8e8777a0"
        );
        assert_eq!(
            touched_line("a\n.gitignore", SNAPSHOT, BACK),
            r"gate: remote changes not applied: they touch a\n.gitignore, which a sync-back never writes; see git diff b8a48121 8e8777a0",
            "a name from the builder cannot break the line"
        );
    }

    #[test]
    fn the_synced_back_line_names_the_files_and_says_zero_with_nothing_after_the_colon() {
        let names = ["made-on-box.txt".to_owned()];
        assert_eq!(synced_line(&names), "gate: synced back 1 file(s): made-on-box.txt");
        assert_eq!(synced_line(&[]), "gate: synced back 0 file(s): ", "as PowerShell joins no names");
        let two = ["a.txt".to_owned(), "b.txt".to_owned()];
        assert_eq!(synced_line(&two), "gate: synced back 2 file(s): a.txt, b.txt");
        let forged = ["a\r\ngate: forged".to_owned()];
        assert_eq!(
            synced_line(&forged),
            r"gate: synced back 1 file(s): a\r\ngate: forged",
            "a name from the builder cannot break the line"
        );
    }

    #[test]
    fn the_network_calls_carry_the_pack_then_dash_dash_the_url_and_the_ref() {
        let remote = Remote {
            url: "builder:D:/gate-remote/app.git",
            pack: Some("pwsh -NoProfile -NonInteractive -Command git-upload-pack"),
            ssh: Some("ssh -o BatchMode=yes"),
            reference: "refs/gate-back/app-1a2b3c4d",
        };
        assert_eq!(
            remote.args(&["ls-remote"]),
            [
                "ls-remote",
                "--upload-pack=pwsh -NoProfile -NonInteractive -Command git-upload-pack",
                "--",
                "builder:D:/gate-remote/app.git",
                "refs/gate-back/app-1a2b3c4d",
            ]
        );
        let local = Remote { pack: None, ..remote };
        assert_eq!(
            local.args(&["-c", "fetch.fsckObjects=true", "fetch", "-q"]),
            [
                "-c",
                "fetch.fsckObjects=true",
                "fetch",
                "-q",
                "--",
                "builder:D:/gate-remote/app.git",
                "refs/gate-back/app-1a2b3c4d"
            ]
        );
    }

    /// The fetch turns off git's automatic housekeeping, whose lock a Ctrl+C during the fetch can leave behind: the
    /// two config overrides it carries before the verb, as the `fetch.fsckObjects` one does.
    #[test]
    fn the_fetch_turns_off_auto_maintenance() {
        let remote = Remote {
            url: "builder:D:/gate-remote/app.git",
            pack: None,
            ssh: None,
            reference: "refs/gate-back/app-1a2b3c4d",
        };
        let args = remote.args(&FETCH_WORDS);
        let verb = args.iter().position(|word| word == "fetch").expect("the fetch verb is in the words");
        let pairs: Vec<(&str, &str)> = args[..verb].windows(2).map(|pair| (pair[0].as_str(), pair[1].as_str())).collect();
        assert!(pairs.contains(&("-c", "maintenance.auto=false")), "{args:?}");
        assert!(pairs.contains(&("-c", "gc.auto=0")), "{args:?}");
    }

    /// The `-c` words that let a test's repository commit whatever the user's own configuration says.
    const COMMITTER: [&str; 6] = [
        "-c",
        "user.name=gate",
        "-c",
        "user.email=gate@example.invalid",
        "-c",
        "commit.gpgsign=false",
    ];

    /// git with `args` in `root`, given the variables `set`: what it printed, or why it failed.
    fn asked(root: &Path, set: &[(&str, &OsStr)], args: &[&str]) -> Result<String, git::GitError> {
        let git = Git::find(root).expect("git is found");
        git.output(&git::Call {
            set,
            ..git::Call::bounded(root, args, git::GIT_BOUNDS)
        })
    }

    /// Every file under `objects` but those in the folder `left_out`, sorted.
    fn stored(objects: &Path, left_out: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut folders = vec![objects.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).expect("a folder of the store can be listed") {
                let path = entry.expect("an entry can be read").path();
                if path == left_out {
                    continue;
                }
                if path.is_dir() {
                    folders.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files.sort();
        files
    }

    /// A fetch run with the quarantine's two variables writes nothing into the real store, and the commit it brought
    /// is read through them alone: `FETCH_HEAD` names it, the real store lacks it, and the quarantine holds it.
    #[test]
    fn a_fetch_into_the_quarantine_leaves_the_real_store_alone_and_is_read_through_it() {
        let builder = repository("quarantine-builder");
        asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
        asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
        let client = repository("quarantine-client");
        let objects = client.join(".git").join("objects");
        let folder = objects.join("incoming-gate-test");
        std::fs::create_dir(&folder).expect("the quarantine can be made");
        let before = stored(&objects, &folder);
        let real = alternates(&objects);
        let set = [
            ("GIT_OBJECT_DIRECTORY", folder.as_os_str()),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", real.as_os_str()),
        ];
        let url = builder.to_string_lossy();

        asked(&client, &set, &["fetch", "--quiet", "--no-tags", "--", &url, "HEAD"]).expect("the fetch goes through");

        assert_eq!(stored(&objects, &folder), before, "the real store is as it was");
        let back = asked(&client, &[], &["rev-parse", "FETCH_HEAD"]).expect("FETCH_HEAD names the commit");
        let back = back.trim_end();
        assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
        assert_eq!(
            asked(&client, &set, &["cat-file", "-e", back]),
            Ok(String::new()),
            "the quarantine holds {back}"
        );
        std::fs::remove_dir_all(&builder).expect("the builder can be removed");
        std::fs::remove_dir_all(&client).expect("the client can be removed");
    }

    /// git reads a C-quoted entry of `GIT_ALTERNATE_OBJECT_DIRECTORIES` whole, so a real store whose path holds the
    /// list's separator `;` is still read through it; unquoted, the path splits there and the object is not found.
    #[test]
    fn an_alternate_quoted_for_a_path_holding_a_semicolon_is_honoured() {
        let root = repository("alternates;semicolon");
        let objects = root.join(".git").join("objects");
        let id = asked(&root, &[], &["hash-object", "-w", "a.txt"]).expect("the file is stored");
        let id = id.trim_end();
        let folder = objects.join("incoming-gate-test");
        std::fs::create_dir(&folder).expect("the quarantine can be made");
        let quoted = alternates(&objects);
        let through = |alternate: &OsStr| {
            let set = [
                ("GIT_OBJECT_DIRECTORY", folder.as_os_str()),
                ("GIT_ALTERNATE_OBJECT_DIRECTORIES", alternate),
            ];
            asked(&root, &set, &["cat-file", "-e", id])
        };

        assert!(quoted.to_string_lossy().starts_with('"'), "a path holding ';' is quoted: {quoted:?}");
        assert_eq!(through(&quoted), Ok(String::new()), "the quoted store is read");
        assert!(through(objects.as_os_str()).is_err(), "unquoted, the path splits at its ';'");
        assert_eq!(
            alternates(Path::new(r"C:\work\app\.git\objects")),
            OsStr::new(r"C:\work\app\.git\objects"),
            "no ';', no quotes"
        );
        std::fs::remove_dir_all(&root).expect("the repository can be removed");
    }

    /// The work-folder key of every wiring test's call.
    const KEY: &str = "app-1a2b3c4d";

    /// The call of a wiring test in the repository `root`, its lines written to `log`.
    fn call_in<'a>(root: &'a str, log: &'a Path, state: &'a StateRoot) -> RemoteCall<'a> {
        RemoteCall {
            commit_stage: false,
            critical: false,
            cross_build: None,
            builder: &crate::test_support::HOST,
            key: KEY,
            lane: None,
            session: "0123456789abcdef0123456789abcdef",
            root,
            root_id: crate::route::root_id(root).expect("the wiring test's repository's id is read"),
            leaf: "app",
            siblings: Vec::new(),
            repo: "app",
            subfolder: "",
            words: &[],
            outputs: &[],
            outputs_withheld: false,
            bins_withheld: false,
            declared_no_outputs: false,
            pre_restore: None,
            failure_outputs: &[],
            dropped_no_build: false,
            send: None,
            desktop: None,
            inputs: &[],
            user_tools: &[],
            log,
            timeout: 60,
            usual: None,
            stall: 60,
            tail: 0,
            no_markers: false,
            bring_tracked: &[],
            lock: None,
            godot: None,
            env: &[],
            interrupt: None,
            state,
            state_dir: Path::new(r"C:\gate-sync-back-tests"),
            spare_folders: &[],
            warmth: crate::remote::Warmth::Unasked,
        }
    }

    /// The log of the wiring test `name`, outside its repository, and none there yet.
    fn test_log(name: &str) -> PathBuf {
        let log = crate::test_support::temp_dir().join(format!("gate-sync-back-{name}-{}.log", std::process::id()));
        if log.exists() {
            std::fs::remove_file(&log).expect("an earlier run's log is removed");
        }
        log
    }

    /// The repository of the test `name`'s own whose one commit is the snapshot, and this process's quarantine in it,
    /// which waits 50 ms for a held file and holds a back commit of the snapshot's own tree: the repository, the
    /// snapshot, the back commit and the quarantine.
    fn backed(name: &str) -> (PathBuf, Snapshot, String, Quarantine) {
        let root = repository(name);
        asked(&root, &[], &["add", "-A"]).expect("the file is added");
        asked(&root, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "snapshot"]].concat()).expect("the snapshot is committed");
        let snapshot = asked(&root, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
        let objects = root.join(".git").join("objects");
        let mut quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
        quarantine.wait = Duration::from_millis(50);
        let tree = format!("{snapshot}^{{tree}}");
        let words = [&COMMITTER[..], &["commit-tree", "-p", &snapshot, "-m", "back", &tree]].concat();
        let back = asked(&root, &quarantine.env(), &words).expect("the back commit is made");
        let snapshot = Snapshot {
            commit: snapshot,
            bridge: None,
            objects,
            head: None,
            base: None,
        };
        (root, snapshot, back.trim_end().to_owned(), quarantine)
    }

    /// How a sync-back whose move failed ends: `ended` is a passing run's 1, the repository `root` holds no kept ref, the
    /// quarantine stays marked after the sync-back's removal, and the log `log` says one line of where it is kept.
    fn assert_unmoved(ended: &Result<End, End>, root: &Path, quarantine: &Quarantine, log: &Path) {
        assert!(matches!(ended, Ok(End::Status(1))), "{ended:?}");
        let kept = format!("refs/gate-remote/{KEY}-back");
        assert!(asked(root, &[], &["rev-parse", "--verify", "--quiet", &kept]).is_err(), "no kept ref");
        assert_eq!(quarantine.removed(HANG_GUARD, || {}), None, "the sync-back's removal says nothing");
        assert!(quarantine.folder.join("gate-kept").exists(), "the quarantine stays, marked kept");
        let said = crate::remote::log_texts(log);
        let owner = "gate: remote changes not applied: the fetched objects could not be moved into the repository: ";
        assert_eq!(said.lines().filter(|line| line.starts_with(owner)).count(), 1, "{said}");
    }

    /// The back commit `back`'s loose object in the quarantine `folder`.
    fn loose_object(folder: &Path, back: &str) -> PathBuf {
        folder.join(&back[..2]).join(&back[2..])
    }

    /// A back commit that may be applied, whose objects cannot be moved in as one is held open past the wait, is
    /// neither applied nor kept.
    #[test]
    fn a_back_commit_whose_objects_cannot_be_moved_in_is_not_applied() {
        let (root, snapshot, back, quarantine) = backed("unmoved-receive");
        let shown = root.to_string_lossy().into_owned();
        let log = test_log("unmoved-receive");
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let call = call_in(&shown, &log, &state);
        let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
        let mut attempt = Attempt::for_tests(&call, &transport);
        let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
        let worktree = Worktree {
            target: &target,
            git: Git::find(&root).expect("git is found"),
            pair: false,
        };
        let handle = held_open(&loose_object(&quarantine.folder, &back));

        let back_of = Back {
            commit: &back,
            quarantine: &quarantine,
        };
        let ended = receive(&mut attempt, &worktree, &back_of, 0);

        drop(handle);
        assert_unmoved(&ended, &root, &quarantine, &log);
        assert!(
            !std::fs::read_to_string(&log).expect("the log").contains("synced back"),
            "nothing is applied"
        );
        std::fs::remove_dir_all(&root).expect("the repository can be removed");
        std::fs::remove_file(&log).expect("the log can be removed");
    }

    /// A refused back commit whose objects cannot be moved in, as one is held open past the wait, is not kept, and the
    /// refusal's own line is not said.
    #[test]
    fn a_refused_back_commit_whose_objects_cannot_be_moved_in_is_not_kept() {
        let (root, snapshot, back, quarantine) = backed("unmoved-refused");
        let shown = root.to_string_lossy().into_owned();
        let log = test_log("unmoved-refused");
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let call = call_in(&shown, &log, &state);
        let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
        let mut attempt = Attempt::for_tests(&call, &transport);
        let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
        let worktree = Worktree {
            target: &target,
            git: Git::find(&root).expect("git is found"),
            pair: false,
        };
        let handle = held_open(&loose_object(&quarantine.folder, &back));

        let back_of = Back {
            commit: &back,
            quarantine: &quarantine,
        };
        let ended = refused_end(&mut attempt, &worktree, &back_of, "gate: the refusal's own line".to_owned(), 0);

        drop(handle);
        assert_unmoved(&ended, &root, &quarantine, &log);
        assert!(
            !std::fs::read_to_string(&log).expect("the log").contains("the refusal's own line"),
            "the refusal is not said"
        );
        std::fs::remove_dir_all(&root).expect("the repository can be removed");
        std::fs::remove_file(&log).expect("the log can be removed");
    }

    /// A fetch whose first try fails before the banner is tried again with the same variables, so the retry writes into
    /// the same quarantine: the commit it brought is read through it, and the real store lacks it. The first try's
    /// pack command fails as ssh does when the builder closes the connection before its banner.
    #[test]
    fn a_fetch_retried_before_the_banner_writes_into_the_same_quarantine() {
        let builder = repository("retry-builder");
        asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
        asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
        let client = repository("retry-client");
        asked(&client, &[], &["add", "-A"]).expect("the client's file is added");
        asked(&client, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "base"]].concat()).expect("the client commits");
        let base = asked(&client, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
        let objects = client.join(".git").join("objects");
        let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
        let marker = crate::test_support::temp_dir().join(format!("gate-sync-back-retry-{}", std::process::id()));
        if marker.exists() {
            std::fs::remove_file(&marker).expect("an earlier run's marker is removed");
        }
        let at = marker.to_string_lossy().replace('\\', "/");
        let pack = format!(
            "f() {{ if [ -e '{at}' ]; then git-upload-pack \"$@\"; else : > '{at}'; \
             echo 'kex_exchange_identification: read: Connection reset by peer' >&2; exit 128; fi; }}; f"
        );
        let url = builder.to_string_lossy().into_owned();
        let remote = Remote {
            url: &url,
            pack: Some(&pack),
            ssh: None,
            reference: "HEAD",
        };
        let shown = client.to_string_lossy().into_owned();
        let log = test_log("retry");
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let call = call_in(&shown, &log, &state);
        let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
        let mut attempt = Attempt::for_tests(&call, &transport);
        let snapshot = Snapshot {
            commit: base,
            bridge: None,
            objects: objects.clone(),
            head: None,
            base: None,
        };
        let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
        let worktree = Worktree {
            target: &target,
            git: Git::find(&client).expect("git is found"),
            pair: false,
        };

        let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

        assert!(matches!(fetched, Ok(None)), "{fetched:?}");
        let said = crate::remote::log_texts(&log);
        assert!(
            said.contains("gate: builder did not answer the ssh banner; trying again (1 of 3)"),
            "{said}"
        );
        let back = asked(&client, &[], &["rev-parse", "FETCH_HEAD"]).expect("FETCH_HEAD names the commit");
        let back = back.trim_end();
        assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
        assert_eq!(
            asked(&client, &quarantine.env(), &["cat-file", "-e", back]),
            Ok(String::new()),
            "the quarantine holds {back}"
        );
        let quarantines = std::fs::read_dir(&objects)
            .expect("the store can be listed")
            .filter(|entry| {
                let entry = entry.as_ref().expect("an entry can be read");
                entry.file_name().to_string_lossy().starts_with("incoming-gate-")
            })
            .count();
        assert_eq!(quarantines, 1, "no other quarantine was made");
        std::fs::remove_dir_all(&builder).expect("the builder can be removed");
        std::fs::remove_dir_all(&client).expect("the client can be removed");
        std::fs::remove_file(&marker).expect("the marker can be removed");
        std::fs::remove_file(&log).expect("the log can be removed");
    }

    /// A commit stage's snapshot no object of the worktree names still fetches: the negotiation tip is given only when
    /// the store holds the snapshot, as a `git gc --prune=now` during a stage can take a loose snapshot away.
    #[test]
    fn a_fetch_whose_snapshot_is_gone_fetches_without_the_tip() {
        let builder = repository("gone-builder");
        asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
        asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
        let client = repository("gone-client");
        let objects = client.join(".git").join("objects");
        let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
        let url = builder.to_string_lossy().into_owned();
        let remote = Remote {
            url: &url,
            pack: None,
            ssh: None,
            reference: "HEAD",
        };
        let shown = client.to_string_lossy().into_owned();
        let log = test_log("gone");
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&shown, &log, &state);
        call.commit_stage = true;
        let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
        let mut attempt = Attempt::for_tests(&call, &transport);
        let snapshot = Snapshot {
            commit: SNAPSHOT.to_owned(),
            bridge: None,
            objects: objects.clone(),
            head: None,
            base: None,
        };
        let target = Target::new(routed("app", &shown), "app", &snapshot, KEY);
        let worktree = Worktree {
            target: &target,
            git: Git::find(&client).expect("git is found"),
            pair: false,
        };

        let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

        assert!(matches!(fetched, Ok(None)), "{fetched:?}");
        let back = asked(&client, &[], &["rev-parse", "FETCH_HEAD"]).expect("FETCH_HEAD names the commit");
        let back = back.trim_end();
        assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
        assert_eq!(
            asked(&client, &quarantine.env(), &["cat-file", "-e", back]),
            Ok(String::new()),
            "the quarantine holds {back}"
        );
        std::fs::remove_dir_all(&builder).expect("the builder can be removed");
        std::fs::remove_dir_all(&client).expect("the client can be removed");
        std::fs::remove_file(&log).expect("the log can be removed");
    }

    /// A stage's snapshot the check finds and that goes before the fetch: git cannot read the tip, so the fetch is made
    /// again without it and says the snapshot went.
    #[test]
    fn a_stage_s_snapshot_that_goes_before_the_fetch_is_fetched_without_a_tip() {
        let builder = repository("tip-gone-builder");
        asked(&builder, &[], &["add", "-A"]).expect("the builder's file is added");
        asked(&builder, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the builder commits");
        let client = repository("tip-gone-client");
        asked(&client, &[], &["add", "-A"]).expect("the client's file is added");
        let tree = asked(&client, &[], &["write-tree"]).expect("the client's tree is written");
        let snapshot = asked(
            &client,
            &[],
            &[&COMMITTER[..], &["commit-tree", tree.trim_end(), "-m", "snapshot"]].concat(),
        )
        .expect("the stage's snapshot is made");
        let snapshot = snapshot.trim_end().to_owned();
        let objects = client.join(".git").join("objects");
        let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
        let url = builder.to_string_lossy().into_owned();
        let remote = Remote {
            url: &url,
            pack: None,
            ssh: None,
            reference: "HEAD",
        };
        let shown = client.to_string_lossy().into_owned();
        let log = test_log("tip-gone");
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&shown, &log, &state);
        call.commit_stage = true;
        let transport = Local::new(r"local:C:\gate-sync-back-tests", None).expect("a local transport");
        let mut attempt = Attempt::for_tests(&call, &transport);
        let made = Snapshot {
            commit: snapshot.clone(),
            bridge: None,
            objects: objects.clone(),
            head: None,
            base: None,
        };
        let target = Target::new(routed("app", &shown), "app", &made, KEY);
        let worktree = Worktree {
            target: &target,
            git: Git::find(&client).expect("git is found"),
            pair: false,
        };
        let loose = objects.join(&snapshot[..2]).join(&snapshot[2..]);
        super::BEFORE_FETCH.set(Some(Box::new(move |_: &Path| {
            std::fs::remove_file(&loose).expect("the snapshot's object can be removed");
        })));

        let fetched = fetch(&mut attempt, &worktree, &remote, &quarantine, 0);

        super::BEFORE_FETCH.set(None);
        assert!(matches!(fetched, Ok(None)), "{fetched:?}");
        let said = crate::remote::log_texts(&log);
        assert!(
            said.contains(&format!(
                "gate: the stage's snapshot {snapshot} went before the fetch; fetching without it"
            )),
            "{said}"
        );
        let back = asked(&client, &[], &["rev-parse", "FETCH_HEAD"]).expect("FETCH_HEAD names the commit");
        let back = back.trim_end();
        assert!(asked(&client, &[], &["cat-file", "-e", back]).is_err(), "the real store lacks {back}");
        assert_eq!(
            asked(&client, &quarantine.env(), &["cat-file", "-e", back]),
            Ok(String::new()),
            "the quarantine holds {back}"
        );
        std::fs::remove_dir_all(&builder).expect("the builder can be removed");
        std::fs::remove_dir_all(&client).expect("the client can be removed");
        std::fs::remove_file(&log).expect("the log can be removed");
    }

    /// The repositories of every pair test, the main one first.
    const PAIR: [&str; 2] = ["app", "lib"];
    /// The ref every pair test's kept back commits live at.
    const KEPT: &str = "refs/gate-remote/app-1a2b3c4d-back";
    /// How long a pair test's cleanup waits for the processes it started to let go of the pair's files: a hang guard a
    /// passing run never reaches.
    const PAIR_REMOVAL_GUARD: Duration = Duration::from_secs(300);
    /// How a pair test's back commits are said to be kept.
    const KEPT_PAIR: &str = "; the changes are kept: see git diff in each repo at refs/gate-remote/app-1a2b3c4d-back";

    /// A pair of the test's own: a folder holding the worktrees `app` and `lib`, each with one commit, its snapshot,
    /// that holds `a.txt` and a `.gitignore` naming `d.txt`, and the folder `builder` holding a bare repository of each,
    /// which the local transport's push targets name; and the test's log.
    struct PairCase {
        folder: PathBuf,
        roots: [String; 2],
        snapshots: [Snapshot; 2],
        log: PathBuf,
    }

    impl PairCase {
        fn new(name: &str) -> PairCase {
            PairCase::new_with(name, &[])
        }

        /// [`PairCase::new`] with `extra` files also written into both worktrees before their snapshot commits.
        fn new_with(name: &str, extra: &[(&str, &str)]) -> PairCase {
            let folder = crate::test_support::temp_dir().join(format!("gate-pair-{name}-{}", std::process::id()));
            if folder.exists() {
                std::fs::remove_dir_all(&folder).expect("an earlier run's pair is removed");
            }
            std::fs::create_dir_all(folder.join("builder")).expect("the builder folder can be made");
            let made = PAIR.map(|repo| {
                let root = folder.join(repo);
                std::fs::create_dir_all(&root).expect("the worktree can be made");
                asked(&root, &[], &["init", "--quiet"]).expect("the worktree is made a repository");
                put(&root.join("a.txt"), "a\n");
                put(&root.join(".gitignore"), "d.txt\n");
                for (path, text) in extra {
                    put(&root.join(path), text);
                }
                asked(&root, &[], &["add", "-A"]).expect("the files are added");
                asked(&root, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "snapshot"]].concat()).expect("the snapshot is committed");
                let commit = asked(&root, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
                let bare = folder.join("builder").join(format!("{repo}.git"));
                asked(&folder, &[], &["init", "--bare", "--quiet", &bare.to_string_lossy()]).expect("the bare repository is made");
                (
                    root.to_string_lossy().into_owned(),
                    Snapshot {
                        commit,
                        bridge: None,
                        objects: root.join(".git/objects"),
                        head: None,
                        base: None,
                    },
                )
            });
            let [(app, app_snapshot), (lib, lib_snapshot)] = made;
            PairCase {
                log: test_log(&format!("pair-{name}")),
                folder,
                roots: [app, lib],
                snapshots: [app_snapshot, lib_snapshot],
            }
        }

        /// The worktree of the repository at `at` in the pair.
        fn root(&self, at: usize) -> &Path {
            Path::new(&self.roots[at])
        }

        /// Plants a back commit of the repository at `at`, its snapshot with `files` written, at the builder's
        /// `refs/gate-back/<key>`, made in a clone so the worktree's own store lacks it: the commit.
        fn plant(&self, at: usize, files: &[(&str, &str)]) -> String {
            self.plant_changes(at, files, &[])
        }

        /// [`PairCase::plant`] with `removed` paths also deleted from the snapshot before its commit.
        fn plant_changes(&self, at: usize, files: &[(&str, &str)], removed: &[&str]) -> String {
            let scratch = self.folder.join(format!("scratch-{}", PAIR[at]));
            asked(&self.folder, &[], &["clone", "--quiet", &self.roots[at], &scratch.to_string_lossy()]).expect("the worktree is cloned");
            for path in removed {
                std::fs::remove_file(scratch.join(path)).expect("the back file is removed");
            }
            for path in removed {
                let mut parent = scratch.join(path).parent().map(Path::to_path_buf);
                while let Some(folder) = parent {
                    if folder == scratch || std::fs::remove_dir(&folder).is_err() {
                        break;
                    }
                    parent = folder.parent().map(Path::to_path_buf);
                }
            }
            for (path, text) in files {
                put(&scratch.join(path), text);
            }
            asked(&scratch, &[], &["add", "-A", "-f"]).expect("the back files are added");
            asked(&scratch, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the back commit is made");
            let back = asked(&scratch, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned();
            let bare = self.folder.join("builder").join(format!("{}.git", PAIR[at]));
            let target = format!("HEAD:refs/gate-back/{KEY}");
            asked(&scratch, &[], &["push", "--quiet", &bare.to_string_lossy(), &target]).expect("the back commit is pushed");
            back
        }

        /// The local transport whose builder is the pair's `builder` folder.
        fn local(&self) -> Local {
            Local::new(&format!("local:{}", self.folder.join("builder").display()), None).expect("a local transport")
        }

        /// What `act` makes of an attempt of the pair's call through `transport`, given the console interrupt
        /// `interrupt`.
        fn with_attempt<R>(&self, transport: &dyn Transport, interrupt: Option<Interrupt>, act: impl FnOnce(&mut Attempt<'_, '_>) -> R) -> R {
            let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
            let mut call = call_in(&self.roots[0], &self.log, &state);
            call.interrupt = interrupt;
            let mut attempt = Attempt::for_tests(&call, transport);
            act(&mut attempt)
        }

        /// The pair's sync-back of a passing run through `transport`, the box's line naming `line`, once `tweak` has
        /// set the attempt up.
        fn synced_with(
            &self,
            line: Option<&[BackCommit]>,
            transport: &dyn Transport,
            tweak: impl FnOnce(&mut Attempt<'_, '_>),
        ) -> Result<Synced, End> {
            let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &self.roots[at]), PAIR[at], &self.snapshots[at], KEY));
            self.with_attempt(transport, None, |attempt| {
                tweak(attempt);
                sync_back(attempt, &targets, line, 0, false)
            })
        }

        /// The pair's sync-back of a passing run, the box's line naming `line`.
        fn synced(&self, line: Option<&[BackCommit]>) -> Result<Synced, End> {
            self.synced_with(line, &self.local(), |_| {})
        }

        /// The lines the sync-back said.
        fn said(&self) -> Vec<String> {
            crate::remote::log_texts(&self.log).lines().map(str::to_owned).collect()
        }

        /// The commit the repository at `at` keeps at the key's `-back` ref; `None` when it keeps none.
        fn kept(&self, at: usize) -> Option<String> {
            asked(self.root(at), &[], &["rev-parse", "--verify", "--quiet", KEPT])
                .ok()
                .map(|kept| kept.trim_end().to_owned())
        }

        /// The quarantine folders left in the store of the repository at `at`.
        fn quarantines(&self, at: usize) -> usize {
            std::fs::read_dir(self.root(at).join(".git").join("objects"))
                .expect("the store can be listed")
                .filter(|entry| {
                    let entry = entry.as_ref().expect("an entry can be read");
                    entry.file_name().to_string_lossy().starts_with("incoming-gate-")
                })
                .count()
        }

        /// Removes the pair's folder and log. A git process the case started (a fetch stopped at its cap, the builder's
        /// upload-pack beside it) may still be ending and hold a file of the folder open, so the removal is tried again
        /// while one is held, up to a hang guard of minutes.
        fn remove(self) {
            tree_removed(&self.folder, Instant::now() + PAIR_REMOVAL_GUARD, &mut || {}).expect("the pair can be removed");
            if self.log.exists() {
                std::fs::remove_file(&self.log).expect("the log can be removed");
            }
        }
    }

    /// The box's back commits line naming each of the pair's repositories with `commits`, in order.
    fn line_of(commits: [Option<&str>; 2]) -> Vec<BackCommit> {
        PAIR.iter()
            .zip(commits)
            .map(|(name, commit)| ((*name).to_owned(), commit.map(str::to_owned)))
            .collect()
    }

    /// The refusal line of `case`'s repository at `at` for its back commit `back` touching `.gitmodules`.
    fn touched_in(case: &PairCase, at: usize, back: &str) -> String {
        format!(
            "gate: remote changes not applied: {}: they touch .gitmodules, which a sync-back never writes; see git diff {} {}",
            PAIR[at],
            &case.snapshots[at].commit[..8],
            &back[..8]
        )
    }

    /// The start line of every sync-back a pair makes from the tests' builder, [`crate::test_support::HOST`].
    const SYNCING: &str = "gate: syncing back from builder";

    /// The line a pair says for `app`, a repository whose back commit the box called `none`.
    const UNCHANGED_APP: &str = "gate: the command changed no tracked file in app on builder; nothing to bring back";

    /// The same for `lib`.
    const UNCHANGED_LIB: &str = "gate: the command changed no tracked file in lib on builder; nothing to bring back";

    /// The lines `case` said, less the sync-back's start line and its end line: a pair that fetched a back commit says
    /// one of each, first and last, and the end line's figure is any.
    fn without_sync_back(case: &PairCase) -> Vec<String> {
        let mut said = case.said();
        assert!(said.len() >= 2, "a fetched pair says a start line and an end line: {said:?}");
        assert_eq!(said.remove(0), SYNCING, "the pair's one start line comes first");
        let end = said.pop().expect("the pair's one end line comes last");
        assert!(
            end.starts_with("gate: sync-back from builder ended in ") && end.ends_with(" s"),
            "the end line ends the sync-back, its figure any: {end}"
        );
        said
    }

    #[test]
    fn a_pair_syncs_back_every_changed_repo_main_first() {
        let case = PairCase::new("synced");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n"), ("e.txt", "e\n")]);

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert!(case.root(0).join("b.txt").exists(), "app's change is applied");
        assert!(case.root(1).join("c.txt").exists() && case.root(1).join("e.txt").exists(), "lib's are");
        let said = case.said();
        assert_eq!(said.len(), 4, "one start line, two synced lines and one end line: {said:?}");
        assert_eq!(said[0], SYNCING, "the pair's one start line comes before every fetch");
        assert_eq!(said[1], "gate: synced back 1 file(s) in app: b.txt");
        assert_eq!(said[2], "gate: synced back 2 file(s) in lib: c.txt, e.txt");
        assert!(
            said[3].starts_with("gate: sync-back from builder ended in ") && said[3].ends_with(" s"),
            "the pair's one end line comes after every repo, its figure any: {said:?}"
        );
        case.remove();
    }

    #[test]
    fn a_pair_refusal_names_the_repo_and_applies_nothing() {
        let case = PairCase::new("refused");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[(".gitmodules", "x\n")]);

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        let not_applied = Some(super::PAIR_NOT_APPLIED);
        assert!(
            matches!(&ended, Ok(Synced { end: End::Status(1), reason }) if *reason == not_applied),
            "{ended:?}"
        );
        assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
        assert!(!case.root(1).join(".gitmodules").exists(), "nor to lib");
        assert_eq!(
            without_sync_back(&case),
            [
                touched_in(&case, 1, &lib),
                "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned()
            ]
        );
        assert_eq!(case.kept(0), Some(app), "app's back commit is kept");
        assert_eq!(case.kept(1), Some(lib), "lib's is");
        case.remove();
    }

    /// The single repository's sync-back of `case`'s app through the local transport.
    fn single_app(case: &PairCase) -> Result<Synced, End> {
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
        case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, false))
    }

    #[test]
    fn a_disjoint_local_edit_lets_the_change_in_and_logs_one_other_file() {
        let case = PairCase::new("disjoint-log");
        case.plant(0, &[("b.txt", "b\n")]);
        put(&case.root(0).join("a.txt"), "local\n");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("b.txt")).expect("b.txt is there"),
            "b\n",
            "the remote change is applied"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
            "local\n",
            "the local edit stands"
        );
        assert_eq!(case.kept(0), None, "an applied back commit is not kept");
        assert_eq!(
            without_sync_back(&case),
            [
                "gate: synced back 1 file(s): b.txt".to_owned(),
                "gate: 1 other file(s) changed here during the run; the remote changes touch none of them".to_owned()
            ]
        );
        case.remove();
    }

    #[test]
    fn a_change_the_worktree_changed_the_same_way_is_refused() {
        let case = PairCase::new("same-way");
        let app = case.plant(0, &[("a.txt", "same\n")]);
        put(&case.root(0).join("a.txt"), "same\n");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        let refused = format!(
            "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
            "same\n",
            "a local change to the same content is no special case"
        );
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_local_commit_of_another_file_does_not_refuse_the_change() {
        let case = PairCase::new("local-commit");
        case.plant(0, &[("a.txt", "remote\n")]);
        let root = case.root(0).to_path_buf();
        super::BEFORE_FETCH.set(Some(Box::new(move |_| {
            put(&root.join("b.txt"), "committed\n");
            asked(&root, &[], &["add", "b.txt"]).expect("b.txt is added");
            asked(&root, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "local"]].concat()).expect("b.txt is committed");
        })));

        let ended = single_app(&case);

        super::BEFORE_FETCH.set(None);
        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
            "remote\n",
            "the remote change is applied"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("b.txt")).expect("b.txt is there"),
            "committed\n",
            "the committed local file stays"
        );
        assert_ne!(
            asked(case.root(0), &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end(),
            case.snapshots[0].commit,
            "the local commit was made here during the run"
        );
        assert_eq!(
            without_sync_back(&case),
            [
                "gate: synced back 1 file(s): a.txt".to_owned(),
                "gate: 1 other file(s) changed here during the run; the remote changes touch none of them".to_owned()
            ]
        );
        case.remove();
    }

    #[test]
    fn a_pair_refuses_whole_when_one_repo_overlaps() {
        let case = PairCase::new("pair-one-overlaps");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        put(&case.root(1).join("c.txt"), "local\n");

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: Some(reason)
                }) if *reason == super::PAIR_NOT_APPLIED
            ),
            "{ended:?}"
        );
        assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
        assert_eq!(
            std::fs::read_to_string(case.root(1).join("c.txt")).expect("c.txt is there"),
            "local\n",
            "lib's own change stands"
        );
        let refused = format!(
            "gate: remote changes not applied: lib: the worktree changed during the run: c.txt; see git diff {} {}",
            &case.snapshots[1].commit[..8],
            &lib[..8]
        );
        assert_eq!(
            without_sync_back(&case),
            [
                refused,
                "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned()
            ]
        );
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
        case.remove();
    }

    /// A pair whose repository at `refused` has a back commit the first phase refuses, and whose other one holds a local
    /// edit its back commit meets: both refusals are said, the first phase's first, and nothing is written.
    fn both_refusals_said(name: &str, refused: usize) {
        let overlapped = 1 - refused;
        let case = PairCase::new(name);
        let touching = case.plant(refused, &[(".gitmodules", "x\n")]);
        let meeting = case.plant(overlapped, &[("a.txt", "box\n"), ("c.txt", "c\n")]);
        put(&case.root(overlapped).join("a.txt"), "local\n");
        let mut commits = [Some(touching.as_str()); 2];
        commits[overlapped] = Some(&meeting);

        let ended = case.synced(Some(&line_of(commits)));

        assert!(
            matches!(&ended, Ok(Synced { end: End::Status(1), reason: Some(reason) }) if *reason == super::PAIR_NOT_APPLIED),
            "{ended:?}"
        );
        assert!(!case.root(refused).join(".gitmodules").exists(), "nothing is written to the refused repo");
        let local = std::fs::read_to_string(case.root(overlapped).join("a.txt")).expect("a.txt is there");
        assert_eq!(local, "local\n", "the local edit stands");
        assert!(!case.root(overlapped).join("c.txt").exists(), "nor is anything written beside it");
        let overlap = format!(
            "gate: remote changes not applied: {}: the worktree changed during the run: a.txt; see git diff {} {}",
            PAIR[overlapped],
            &case.snapshots[overlapped].commit[..8],
            &meeting[..8]
        );
        assert_eq!(without_sync_back(&case), [touched_in(&case, refused, &touching), overlap]);
        assert_eq!(case.kept(refused), Some(touching), "the refused back commit is kept");
        assert_eq!(case.kept(overlapped), Some(meeting), "and the overlapping one");
        case.remove();
    }

    #[test]
    fn a_pair_says_an_overlap_in_lib_beside_app_s_first_phase_refusal() {
        both_refusals_said("app-refused-lib-met", 0);
    }

    #[test]
    fn a_pair_says_an_overlap_in_app_beside_lib_s_first_phase_refusal() {
        both_refusals_said("lib-refused-app-met", 1);
    }

    /// Makes `git add -A` fail in app's worktree: a new file there goes through a required clean filter that fails.
    fn comparison_broken(case: &PairCase) {
        for (key, value) in [("filter.slow.clean", "false"), ("filter.slow.required", "true")] {
            asked(case.root(0), &[], &["config", key, value]).expect("the filter is configured");
        }
        put(&case.root(0).join(".git/info/attributes"), "*.slow filter=slow\n");
        put(&case.root(0).join("held.slow"), "held\n");
    }

    /// Whether neither repository of `case` holds the file its back commit adds, app's `b.txt` and lib's `c.txt`.
    fn nothing_written(case: &PairCase) -> bool {
        !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists()
    }

    /// lib's fetch fails, so the run ends with its reason, and app's own failed comparison is not lost beside it.
    #[test]
    fn a_failed_comparison_is_said_when_the_sibling_s_transfer_fails() {
        let case = PairCase::new("compare-and-transfer");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        comparison_broken(&case);

        let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &from_call(&case, 4, "exit 1"), |_| {});

        assert_ended_by_lib_s_fetch(&case, &ended);
        let said = without_retries(&case);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].starts_with("gate: remote changes not applied: app: git ")
                && said[0].contains(" add -A ")
                && said[0].contains("held.slow: clean filter 'slow' failed"),
            "app's failure is said, naming it: {said:?}"
        );
        assert!(nothing_written(&case), "nothing is written");
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "app's back commit is kept");
        case.remove();
    }

    /// What `case` said between its start and end lines, less the lines of a transfer that is tried again.
    fn without_retries(case: &PairCase) -> Vec<String> {
        let mut said = without_sync_back(case);
        said.retain(|line| !line.starts_with("gate: bringing the results back from builder failed ("));
        said
    }

    /// Fails unless `ended` is the failure of the fetch in lib's worktree, app's back commit kept.
    fn assert_ended_by_lib_s_fetch(case: &PairCase, ended: &Result<Synced, End>) {
        assert!(
            matches!(ended, Err(End::Failed(why) | End::TransferFailed(why))
                if why.contains(" fetch ") && why.contains(&escaped(&case.roots[1])) && why.ends_with(KEPT_PAIR)),
            "the end is lib's fetch: {ended:?}"
        );
    }

    #[test]
    fn an_overlap_is_said_when_the_sibling_s_transfer_fails() {
        let case = PairCase::new("overlap-and-transfer");
        let app = case.plant(0, &[("a.txt", "box\n"), ("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        put(&case.root(0).join("a.txt"), "local\n");

        let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &from_call(&case, 4, "exit 1"), |_| {});

        assert_ended_by_lib_s_fetch(&case, &ended);
        let refused = format!(
            "gate: remote changes not applied: app: the worktree changed during the run: a.txt; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_retries(&case), [refused]);
        assert_eq!(text_of(&case, "a.txt"), "local\n", "the local edit stands");
        assert!(nothing_written(&case), "nothing is written");
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "app's back commit is kept");
        case.remove();
    }

    #[test]
    fn a_failed_comparison_fails_the_pair_and_keeps_both_back_commits() {
        let case = PairCase::new("compare-fails");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        comparison_broken(&case);

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        assert!(
            matches!(&ended, Err(End::Failed(why))
                if why.contains(" add -A ") && why.contains("clean filter 'slow' failed") && why.ends_with(KEPT_PAIR)),
            "{ended:?}"
        );
        assert_eq!(without_sync_back(&case), Vec::<String>::new(), "the run's own end says it");
        assert!(nothing_written(&case), "nothing is written");
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
        case.remove();
    }

    /// The commit a scratch clone's `HEAD` holds once `path` is written and committed there, pushed to `reference` of
    /// the bare repository at `at`: made from whatever the clone [`PairCase::plant`] left stands on.
    fn planted_on(case: &PairCase, at: usize, path: &str, reference: &str) -> String {
        let scratch = case.folder.join(format!("scratch-{}", PAIR[at]));
        put(&scratch.join(path), "more\n");
        asked(&scratch, &[], &["add", "-A", "-f"]).expect("the file is added");
        asked(&scratch, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "more"]].concat()).expect("the commit is made");
        let bare = case.folder.join("builder").join(format!("{}.git", PAIR[at]));
        asked(&scratch, &[], &["push", "--quiet", &bare.to_string_lossy(), &format!("HEAD:{reference}")]).expect("the commit is pushed");
        asked(&scratch, &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end().to_owned()
    }

    /// What `case` says when lib's fetched commit `stale` is ignored and app could have been applied.
    fn ignored_in_lib(case: &PairCase, stale: &str) -> [String; 2] {
        [
            format!(
                "gate: ignored stale remote changes {}: lib: not made from snapshot {}",
                &stale[..8],
                &case.snapshots[1].commit[..8]
            ),
            "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned(),
        ]
    }

    #[test]
    fn a_stale_back_commit_of_another_parent_applies_nothing_in_a_pair() {
        let case = PairCase::new("stale-parent");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        case.plant(1, &[("c.txt", "c\n")]);
        let stale = planted_on(&case, 1, "e.txt", &format!("refs/gate-back/{KEY}"));

        let ended = case.synced(Some(&line_of([Some(&app), Some(&stale)])));

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(without_sync_back(&case), ignored_in_lib(&case, &stale));
        assert!(nothing_written(&case) && !case.root(1).join("e.txt").exists(), "nothing is written");
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "only app's is kept");
        case.remove();
    }

    /// lib's ref moves between its `ls-remote` and its fetch to another commit, itself made from this run's snapshot:
    /// only that it is not the one the box named tells them apart.
    #[test]
    fn a_moved_ref_s_commit_of_the_same_snapshot_applies_nothing_in_a_pair() {
        let case = PairCase::new("stale-moved");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        let scratch = case.folder.join("scratch-lib");
        asked(&scratch, &[], &["reset", "--quiet", "--hard", &case.snapshots[1].commit]).expect("the clone goes back to the snapshot");
        let moved = planted_on(&case, 1, "e.txt", "refs/heads/moved");
        let bare = case.folder.join("builder").join("lib.git").to_string_lossy().replace('\\', "/");
        let through = from_call(&case, 4, &format!("git --git-dir='{bare}' update-ref refs/gate-back/{KEY} {moved}"));

        let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &through, |_| {});

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(without_sync_back(&case), ignored_in_lib(&case, &moved));
        assert!(nothing_written(&case) && !case.root(1).join("e.txt").exists(), "nothing is written");
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "only app's is kept");
        case.remove();
    }

    /// A stage ignores such a commit and ends as one whose hooks changed nothing.
    #[test]
    fn a_stale_back_commit_of_another_parent_is_ignored_by_a_stage() {
        let case = stage_case("stale-stage", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);
        let stale = planted_on(&case, 0, "a.txt", &format!("refs/gate-back/{KEY}"));

        let (ended, staged) = staged_through(&case, &case.local(), 0);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Clean));
        let ignored = format!(
            "gate: ignored stale remote changes {}: not made from snapshot {}",
            &stale[..8],
            &case.snapshots[0].commit[..8]
        );
        assert_eq!(without_sync_back(&case), [ignored]);
        assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
        assert_eq!(staged_names(&case), "", "nothing is staged");
        assert_eq!(case.kept(0), None, "nothing is kept");
        case.remove();
    }

    #[test]
    fn a_pair_applies_a_disjoint_edit_in_each_repo() {
        let case = PairCase::new("pair-disjoint");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        put(&case.root(0).join("a.txt"), "app local\n");
        put(&case.root(1).join("a.txt"), "lib local\n");

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            (
                std::fs::read_to_string(case.root(0).join("b.txt")).expect("b.txt is there"),
                std::fs::read_to_string(case.root(1).join("c.txt")).expect("c.txt is there")
            ),
            ("b\n".to_owned(), "c\n".to_owned()),
            "both remote changes are applied"
        );
        assert_eq!(
            (
                std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
                std::fs::read_to_string(case.root(1).join("a.txt")).expect("a.txt is there")
            ),
            ("app local\n".to_owned(), "lib local\n".to_owned()),
            "both local edits stand"
        );
        assert_eq!(
            without_sync_back(&case),
            [
                "gate: synced back 1 file(s) in app: b.txt".to_owned(),
                "gate: 1 other file(s) changed here during the run in app; the remote changes touch none of them".to_owned(),
                "gate: synced back 1 file(s) in lib: c.txt".to_owned(),
                "gate: 1 other file(s) changed here during the run in lib; the remote changes touch none of them".to_owned()
            ]
        );
        case.remove();
    }

    #[test]
    fn a_returned_file_where_an_empty_folder_stands_is_refused() {
        let case = PairCase::new_with("way-empty-folder", &[("z.txt", "before\n")]);
        let app = case.plant(0, &[("gen", "gen\n"), ("z.txt", "box\n")]);
        std::fs::create_dir_all(case.root(0).join("gen")).expect("the empty folder can be made");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert!(case.root(0).join("gen").is_dir(), "the folder stays a folder");
        assert_eq!(
            std::fs::read_dir(case.root(0).join("gen")).expect("the folder is listed").count(),
            0,
            "nothing is written into the folder"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("z.txt")).expect("z.txt is there"),
            "before\n",
            "z.txt is untouched"
        );
        let refused = format!(
            "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_where_a_folder_of_ignored_files_stands_is_refused() {
        let case = PairCase::new_with("way-ignored-folder", &[("z.txt", "before\n")]);
        let app = case.plant(0, &[("gen", "gen\n"), ("z.txt", "box\n")]);
        put(&case.root(0).join("gen/ignored.txt"), "ignored\n");
        put(&case.root(0).join(".git/info/exclude"), "gen/\n");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("gen/ignored.txt")).expect("the ignored file is there"),
            "ignored\n",
            "the ignored file stands"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("z.txt")).expect("z.txt is there"),
            "before\n",
            "z.txt is untouched"
        );
        let refused = format!(
            "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_replacing_a_tracked_folder_whose_only_file_it_deletes_is_applied() {
        let case = PairCase::new_with("way-replace-folder", &[("gen/a.txt", "a\n")]);
        case.plant_changes(0, &[("gen", "gen\n")], &["gen/a.txt"]);

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert!(case.root(0).join("gen").is_file(), "the folder is replaced by the file");
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("gen")).expect("gen is there"),
            "gen\n",
            "the returned file is written"
        );
        assert_eq!(case.kept(0), None, "an applied back commit is not kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_where_a_folder_of_a_deleted_file_and_an_ignored_file_stands_is_refused() {
        let case = PairCase::new_with("way-ignored-extra", &[("gen/a.txt", "a\n")]);
        let app = case.plant_changes(0, &[("gen", "gen\n")], &["gen/a.txt"]);
        put(&case.root(0).join("gen/ignored.txt"), "ignored\n");
        put(&case.root(0).join(".git/info/exclude"), "gen/\n");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert!(case.root(0).join("gen").is_dir(), "the folder stays a folder");
        let refused = format!(
            "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_under_an_ignored_file_is_refused() {
        let case = PairCase::new("way-ignored-file");
        let app = case.plant(0, &[("gen/x.txt", "x\n")]);
        put(&case.root(0).join("gen"), "ignored\n");
        put(&case.root(0).join(".git/info/exclude"), "gen\n");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("gen")).expect("gen is there"),
            "ignored\n",
            "the ignored file stands"
        );
        let refused = format!(
            "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_replacing_a_tracked_file_it_deletes_is_applied() {
        let case = PairCase::new_with("way-replace-file", &[("gen", "snap\n")]);
        case.plant_changes(0, &[("gen/x.txt", "x\n")], &["gen"]);

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("gen/x.txt")).expect("gen/x.txt is there"),
            "x\n",
            "the returned file is written in the new folder"
        );
        assert_eq!(case.kept(0), None, "an applied back commit is not kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_in_new_folders_applies() {
        let case = PairCase::new("way-new-folders");
        case.plant(0, &[("new/deep/x.txt", "x\n")]);

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("new/deep/x.txt")).expect("new/deep/x.txt is there"),
            "x\n",
            "the returned file is written"
        );
        case.remove();
    }

    #[test]
    fn a_pair_with_one_repo_blocked_is_refused_whole() {
        let case = PairCase::new("pair-blocked");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("gen", "gen\n")]);
        std::fs::create_dir_all(case.root(1).join("gen")).expect("lib's folder can be made");

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: Some(reason)
                }) if *reason == super::PAIR_NOT_APPLIED
            ),
            "{ended:?}"
        );
        assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
        assert!(case.root(1).join("gen").is_dir(), "lib's folder stays a folder");
        assert_eq!(
            std::fs::read_dir(case.root(1).join("gen")).expect("the folder is listed").count(),
            0,
            "nothing is written into lib's folder"
        );
        let refused = format!(
            "gate: remote changes not applied: lib: gen is in the way here; see git diff {} {}",
            &case.snapshots[1].commit[..8],
            &lib[..8]
        );
        assert_eq!(
            without_sync_back(&case),
            [
                refused,
                "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned()
            ]
        );
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
        case.remove();
    }

    #[test]
    fn a_pair_folder_appearing_after_its_repo_s_fetch_is_refused_before_any_write() {
        let case = PairCase::new("pair-way-recheck");
        let app = case.plant(0, &[("gen", "gen\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        let count = case.folder.join("calls").to_string_lossy().replace('\\', "/");
        let changed = case.root(0).join("gen").to_string_lossy().replace('\\', "/");
        let pack =
            format!("f() {{ echo x >> '{count}'; if [ $(wc -l < '{count}') -ge 3 ]; then mkdir -p '{changed}'; fi; git-upload-pack \"$@\"; }}; f");
        let through = Through {
            local: case.local(),
            pack: Some(pack),
            interrupt: None,
            readied: std::cell::Cell::new(0),
        };

        let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &through, |_| {});

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: Some(_)
                })
            ),
            "{ended:?}"
        );
        assert!(case.root(0).join("gen").is_dir(), "the folder appeared");
        assert_eq!(
            std::fs::read_dir(case.root(0).join("gen")).expect("the folder is listed").count(),
            0,
            "nothing is written into app's folder"
        );
        assert!(!case.root(1).join("c.txt").exists(), "nothing is written to lib");
        let refused = format!(
            "gate: remote changes not applied: app: gen is in the way here; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(
            without_sync_back(&case),
            [
                refused,
                "gate: remote changes not applied to lib either: a sync-back of a pair is all or nothing".to_owned()
            ]
        );
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_under_a_junction_to_a_folder_is_applied_through_it() {
        let case = PairCase::new_with("way-junction-above", &[("data/o.txt", "old\n")]);
        case.plant(0, &[("data/o.txt", "box\n")]);
        let target = case.folder.join("target-data");
        put(&target.join("o.txt"), "old\n");
        std::fs::remove_file(case.root(0).join("data/o.txt")).expect("the snapshot file is removed");
        std::fs::remove_dir(case.root(0).join("data")).expect("the snapshot folder is removed");
        junction(&case.root(0).join("data"), &target);

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("data/o.txt")).expect("data/o.txt is there through the junction"),
            "box\n",
            "the change is applied through the junction"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("o.txt")).expect("the target file is there"),
            "box\n",
            "the target holds the applied file"
        );
        assert_eq!(case.kept(0), None, "an applied back commit is not kept");
        case.remove();
    }

    #[test]
    fn a_returned_file_in_a_new_folder_under_a_junction_is_applied() {
        let case = PairCase::new("way-junction-new-folder");
        case.plant(0, &[("data/new/x.txt", "x\n")]);
        let target = case.folder.join("target-new");
        std::fs::create_dir_all(&target).expect("the target folder can be made");
        junction(&case.root(0).join("data"), &target);

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("data/new/x.txt")).expect("data/new/x.txt is there through the junction"),
            "x\n",
            "the change is applied through the junction"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("new/x.txt")).expect("the target file is there"),
            "x\n",
            "the target holds the applied file"
        );
        case.remove();
    }

    #[test]
    fn a_returned_file_under_a_junction_whose_target_is_gone_is_refused() {
        let case = PairCase::new("way-dangling-junction");
        let app = case.plant(0, &[("data/o.txt", "box\n")]);
        let target = case.folder.join("target-gone");
        std::fs::create_dir_all(&target).expect("the target folder can be made");
        junction(&case.root(0).join("data"), &target);
        std::fs::remove_dir(&target).expect("the target folder is removed");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        let refused = format!(
            "gate: remote changes not applied: data is in the way here; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        assert!(
            std::fs::symlink_metadata(case.root(0).join("data")).is_ok(),
            "the junction is still there"
        );
        case.remove();
    }

    #[test]
    fn a_returned_file_where_an_ignored_junction_stands_is_refused() {
        let case = PairCase::new("way-ignored-junction");
        let app = case.plant(0, &[("gen", "gen\n")]);
        let target = case.folder.join("target-gen");
        std::fs::create_dir_all(&target).expect("the target folder can be made");
        junction(&case.root(0).join("gen"), &target);
        put(&case.root(0).join(".git/info/exclude"), "gen\n");

        let ended = single_app(&case);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        let refused = format!(
            "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(without_sync_back(&case), [refused]);
        assert_eq!(case.kept(0), Some(app), "the back commit is kept");
        assert!(std::fs::symlink_metadata(case.root(0).join("gen")).is_ok(), "the junction is still there");
        assert_eq!(
            std::fs::read_dir(&target).expect("the target is listed").count(),
            0,
            "nothing was written through the junction"
        );
        case.remove();
    }

    #[test]
    fn every_refused_repo_of_a_pair_is_said() {
        let case = PairCase::new("both-refused");
        let app = case.plant(0, &[(".gitmodules", "x\n")]);
        let lib = case.plant(1, &[(".gitmodules", "y\n")]);

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(
            without_sync_back(&case),
            [touched_in(&case, 0, &app), touched_in(&case, 1, &lib)],
            "no repo is left untouched"
        );
        case.remove();
    }

    /// lib's back commit adds `d.txt`, which the worktree holds untracked and ignored: the worktree still matches its
    /// snapshot, but the patch cannot apply.
    #[test]
    fn a_failed_apply_check_applies_nothing_and_keeps_every_back_commit() {
        let case = PairCase::new("check");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("d.txt", "builder\n")]);
        put(&case.root(1).join("d.txt"), "local\n");

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        let ending = format!("); nothing was applied{KEPT_PAIR}");
        assert!(
            matches!(&ended, Err(End::Failed(why)) if why.starts_with("git apply --check failed in lib (") && why.ends_with(&ending)),
            "{ended:?}"
        );
        assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
        let local = std::fs::read_to_string(case.root(1).join("d.txt")).expect("d.txt is there");
        assert_eq!(local, "local\n", "nor to lib");
        assert_eq!(case.kept(0), Some(app), "app's back commit is kept");
        assert_eq!(case.kept(1), Some(lib), "lib's is");
        case.remove();
    }

    #[test]
    fn a_pair_without_a_back_commits_line_applies_nothing() {
        let case = PairCase::new("no-line");
        case.plant(0, &[("b.txt", "b\n")]);
        case.plant(1, &[("c.txt", "c\n")]);

        let ended = case.synced(None);

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: Some(_)
                })
            ),
            "{ended:?}"
        );
        assert!(
            !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
            "nothing is applied"
        );
        assert_eq!((case.kept(0), case.kept(1)), (None, None), "nothing is kept");
        assert_eq!((case.quarantines(0), case.quarantines(1)), (0, 0), "nothing is fetched");
        assert_eq!(case.said(), [UNSAID]);
        case.remove();
    }

    #[test]
    fn a_back_commits_line_naming_other_repos_applies_nothing() {
        let case = PairCase::new("other-names");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        let entry = |name: &str, commit: &str| (name.to_owned(), Some(commit.to_owned()));
        let lines = [
            vec![entry("app", &app), entry("tools", &lib)],
            vec![entry("lib", &lib), entry("app", &app)],
            vec![entry("app", &app)],
            vec![entry("app", &app), entry("lib", &lib), ("tools".to_owned(), None)],
        ];

        for line in lines {
            let ended = case.synced(Some(&line));

            assert!(
                matches!(
                    &ended,
                    Ok(Synced {
                        end: End::Status(1),
                        reason: Some(_)
                    })
                ),
                "{line:?}: {ended:?}"
            );
        }
        assert!(
            !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
            "nothing is applied"
        );
        assert_eq!((case.kept(0), case.kept(1)), (None, None), "nothing is kept");
        assert_eq!(case.said(), [UNSAID; 4]);
        case.remove();
    }

    /// What a pair run with no usable back commits line says.
    const UNSAID: &str = "gate: remote changes not applied: the builder did not say which commits it made";

    /// The local transport, its upload-pack `pack` when there is one, the console interrupt `interrupt` raised as the
    /// second repository's fetch is readied.
    struct Through {
        local: Local,
        pack: Option<String>,
        interrupt: Option<Interrupt>,
        readied: std::cell::Cell<u32>,
    }

    impl Transport for Through {
        fn root(&self) -> &str {
            self.local.root()
        }

        fn call(&self, host: &str, line: &str, wire: Wire) -> Program {
            self.local.call(host, line, wire)
        }

        fn push_target(&self, profile: &Profile, repo: &str) -> Result<PushTarget, String> {
            self.local.push_target(profile, repo)
        }

        fn upload_pack(&self, _profile: &Profile) -> Option<String> {
            self.readied.set(self.readied.get() + 1);
            if self.readied.get() == 2
                && let Some(interrupt) = self.interrupt
            {
                interrupt.raise();
            }
            self.pack.clone()
        }

        fn box_runs_here(&self) -> bool {
            self.local.box_runs_here()
        }
    }

    #[test]
    fn a_forged_back_commits_line_is_not_applied_when_the_box_fails_after_the_command() {
        let case = PairCase::new("forged");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        let forged = format!("gate: remote back commits: app {app}, lib {lib}");
        let mut kept = None;
        // The command prints a line that looks like the box's; the box's back commits then fail, and it says so after.
        for line in [forged.as_str(), "gate: remote back commits: failed"] {
            super::keep_back_commits_line(&mut kept, line, true);
        }
        let named = kept.as_deref().and_then(super::back_commits);

        let ended = case.synced(named.as_deref());

        assert_eq!(named, Some(Vec::new()), "the box's failed line names no commit");
        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert!(
            !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
            "nothing is applied"
        );
        assert_eq!((case.quarantines(0), case.quarantines(1)), (0, 0), "nothing is fetched");
        assert_eq!(case.said(), Vec::<String>::new(), "the box's own failure line says why");
        case.remove();
    }

    /// The upload-pack the builder runs changes app's `a.txt` from its third call on, lib's `ls-remote`: after app was
    /// fetched and checked, before any write.
    #[test]
    fn a_worktree_changed_after_its_own_fetch_is_refused_before_any_write() {
        let case = PairCase::new("rechecked");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        let count = case.folder.join("calls").to_string_lossy().replace('\\', "/");
        let changed = case.root(0).join("b.txt").to_string_lossy().replace('\\', "/");
        let pack = format!(
            "f() {{ echo x >> '{count}'; if [ $(wc -l < '{count}') -ge 3 ]; then echo changed > '{changed}'; fi; git-upload-pack \"$@\"; }}; f"
        );
        let through = Through {
            local: case.local(),
            pack: Some(pack),
            interrupt: None,
            readied: std::cell::Cell::new(0),
        };

        let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &through, |_| {});

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: Some(_)
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            std::fs::read_to_string(case.root(0).join("b.txt")).expect("the worktree's b.txt is there"),
            "changed\n",
            "the worktree's own change stands"
        );
        assert!(!case.root(1).join("c.txt").exists(), "nothing is written to lib");
        let refused = format!(
            "gate: remote changes not applied: app: the worktree changed during the run: b.txt; see git diff {} {}",
            &case.snapshots[0].commit[..8],
            &app[..8]
        );
        assert_eq!(
            without_sync_back(&case),
            [
                refused,
                "gate: remote changes not applied to lib either: a sync-back of a pair is all or nothing".to_owned()
            ]
        );
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
        case.remove();
    }

    /// A patch held open, as a scanner holds a file it reads, cannot be removed: that is said, and nothing else.
    #[test]
    fn a_patch_left_after_a_successful_pair_apply_is_only_said() {
        let case = PairCase::new("patch-left");
        let patch = case.folder.join("gate-remote-1-0123.patch");
        put(&patch, "applied\n");
        let handle = held_open(&patch);

        case.with_attempt(&case.local(), None, |attempt| super::removed_or_said(attempt, &patch));

        drop(handle);
        let said = case.said();
        assert!(said.len() == 1 && said[0].starts_with("gate: cannot remove "), "{said:?}");
        assert!(patch.exists(), "the patch is still there");
        case.remove();
    }

    #[test]
    fn a_pair_missing_a_sibling_snapshot_applies_nothing() {
        let case = PairCase::new("unmatched");
        let root = case.roots[0].clone();
        let run = RemoteRun {
            builder: gate_router::Builder {
                alias: "builder".to_owned(),
                os: gate_router::BuilderOs::Windows,
                root: None,
                slots: 1,
                id: None,
                data: None,
            },
            root: root.clone(),
            root_id: crate::route::root_id(&root).expect("the main worktree's id is read"),
            leaf: "app".to_owned(),
            siblings: vec![CarriedSibling {
                name: "lib".to_owned(),
                root: sibling_root(&root, "lib"),
                id: FolderId { volume: 1, file: [2; 16] },
                repo: "lib".to_owned(),
                inputs: Vec::new(),
            }],
            absent_siblings: Vec::new(),
            carried_folders_problem: None,
            user_tools: Vec::new(),
            user_tools_problem: None,
            repo: "app".to_owned(),
            key: KEY.to_owned(),
            subfolder: String::new(),
            pattern: "*".to_owned(),
            words: Vec::new(),
            fallback: Vec::new(),
            program_named: false,
            outputs: Vec::new(),
            inputs: Vec::new(),
            dropped_no_build: false,
            send: None,
            outputs_withheld: false,
            failure_outputs: Vec::new(),
            desktop: None,
            source_revision: None,
            later: Vec::new(),
            balanced: None,
            cross_build: None,
            cross_build_blocked: None,
            bins_withheld: false,
            declared_no_outputs: false,
            pre_restore: None,
        };
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&root, &case.log, &state);
        call.siblings = crate::remote::carried(&run.root, &run.siblings).expect("the sibling is carried");
        let transport = case.local();
        let mut attempt = Attempt::for_tests(&call, &transport);

        let targets = super::targets(&call, &case.snapshots[0], &[]);
        let ended = super::unmatched(&mut attempt, 0);

        assert!(targets.is_none(), "no target is made of a pair missing a sibling's snapshot");
        assert!(
            matches!(
                &ended,
                Synced {
                    end: End::Status(1),
                    reason: Some(_)
                }
            ),
            "{ended:?}"
        );
        assert_eq!(
            case.said(),
            ["gate: remote changes not applied: the run's sibling snapshots do not match its siblings"]
        );
        case.remove();
    }

    #[test]
    fn an_unadvertised_back_commit_names_its_repo_and_reason() {
        let case = PairCase::new("unadvertised");
        let app = case.plant(0, &[("b.txt", "b\n")]);

        // lib's bare repository holds no back ref, whatever the line names.
        let ended = case.synced(Some(&line_of([Some(&app), Some(&app)])));

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
        assert_eq!(
            without_sync_back(&case),
            [
                format!(
                    "gate: remote changes not applied: lib: the builder does not have the commit it named ({})",
                    &app[..8]
                ),
                "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned()
            ]
        );
        case.remove();
    }

    #[test]
    fn a_pair_fetch_stopped_at_its_cap_names_its_repo() {
        let case = PairCase::new("fetch-cap");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);

        let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &case.local(), |attempt| attempt.fetch_cap = 1);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        let said = without_sync_back(&case);
        for (at, repo) in PAIR.iter().enumerate() {
            let named = format!("gate: remote sync-back stopped: {repo}: the fetch wrote more than ");
            assert!(said.get(at).is_some_and(|line| line.starts_with(&named)), "{said:?}");
        }
        assert!(
            !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
            "nothing is applied"
        );
        case.remove();
    }

    /// `--test-remote-interrupt-at apply` raises the interrupt once both patches were written and checked, just before
    /// the first apply: the check before the writes is all that stops them.
    #[test]
    fn an_interrupt_before_the_writes_applies_nothing() {
        let case = PairCase::new("interrupt-apply");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        let interrupt = Interrupt::install().expect("the console handler is installed");
        let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &case.roots[at]), PAIR[at], &case.snapshots[at], KEY));
        let line = line_of([Some(&app), Some(&lib)]);
        let transport = case.local();

        let ended = case.with_attempt(&transport, Some(interrupt), |attempt| {
            attempt.interrupt_at = Some("apply");
            sync_back(attempt, &targets, Some(&line), 0, false)
        });

        assert!(matches!(&ended, Err(End::Interrupted)), "{ended:?}");
        assert!(
            !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
            "nothing is applied in either repo"
        );
        assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
        assert_eq!(
            without_sync_back(&case),
            [format!(
                "gate: the run was interrupted; the changes are kept: see git diff in each repo at {KEPT}"
            )]
        );
        case.remove();
    }

    /// The interrupt is raised as lib's fetch is readied, after app's back commit was taken and before any write.
    #[test]
    fn an_interrupt_in_the_first_phase_keeps_what_was_taken_and_applies_nothing() {
        let case = PairCase::new("interrupt");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);
        let interrupt = Interrupt::install().expect("the console handler is installed");
        let through = Through {
            local: case.local(),
            pack: None,
            interrupt: Some(interrupt),
            readied: std::cell::Cell::new(0),
        };
        let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &case.roots[at]), PAIR[at], &case.snapshots[at], KEY));
        let line = line_of([Some(&app), Some(&lib)]);

        let ended = case.with_attempt(&through, Some(interrupt), |attempt| sync_back(attempt, &targets, Some(&line), 0, false));

        assert!(matches!(&ended, Err(End::Interrupted)), "{ended:?}");
        assert!(
            !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
            "nothing is applied"
        );
        assert_eq!(case.kept(0), Some(app), "app's taken back commit is kept");
        assert_eq!(
            without_sync_back(&case),
            [format!(
                "gate: the run was interrupted; the changes are kept: see git diff in each repo at {KEPT}"
            )]
        );
        case.remove();
    }

    /// The lock of the worktree at `at` in `case`'s pair, held by another run until the sender it hands back is sent to.
    fn locked_elsewhere(case: &PairCase, at: usize) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let lock = crate::remote::worktree_lock::tests::lock_name(&state, &case.roots[at]);
        crate::remote::worktree_lock::tests::held_elsewhere(&lock)
    }

    /// What a sync-back whose worktree `app`'s lock another run holds says before it gives up.
    const APP_WAITED: &str = "gate: remote waiting for the worktree app: another run holds it";

    #[test]
    fn a_single_sync_back_whose_worktree_lock_is_held_elsewhere_fetches_nothing() {
        let case = PairCase::new("single-locked");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
        let transport = case.local();
        let (release, holder) = locked_elsewhere(&case, 0);

        let ended = case.with_attempt(&transport, None, |attempt| {
            attempt.lock_wait = Duration::ZERO;
            sync_back(attempt, &[target], None, 0, false)
        });

        release.send(()).expect("the other run is still there");
        holder.join().expect("the other run ends");
        assert!(
            matches!(&ended, Err(End::Failed(why)) if why == "another run held the worktree app for more than 0 s"),
            "{ended:?}"
        );
        assert!(!case.root(0).join("b.txt").exists(), "nothing is applied");
        assert!(
            asked(case.root(0), &[], &["cat-file", "-e", &app]).is_err(),
            "nothing is fetched: the worktree's store lacks the back commit"
        );
        // A fetch writes FETCH_HEAD even when its objects go only into a quarantine that is then removed.
        assert!(!case.root(0).join(".git").join("FETCH_HEAD").exists(), "no fetch ran");
        let said = case.said();
        assert_eq!(said.len(), 3, "the start line, the lock's line and the end line: {said:?}");
        assert_eq!(
            said[0], SYNCING,
            "the step opens once the back commit is known, before the lock is waited for"
        );
        assert_eq!(said[1], APP_WAITED);
        assert!(
            said[2].starts_with("gate: sync-back from builder ended in ") && said[2].ends_with(" s"),
            "the end line closes the step, its figure any: {said:?}"
        );
        case.remove();
    }

    /// The back commit a single repository's sync-back refuses closes the step it opened: its end line comes after the
    /// refusal.
    #[test]
    fn a_single_sync_back_refused_after_its_start_says_its_end() {
        let case = PairCase::new("single-refused");
        case.plant(0, &[(".gitmodules", "x\n")]);
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

        let ended = case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, false));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        let said = case.said();
        assert_eq!(said.len(), 3, "the start line, the refusal and the end line: {said:?}");
        assert_eq!(said[0], SYNCING);
        assert!(said[1].starts_with("gate: remote changes not applied:"), "{said:?}");
        assert!(
            said[2].starts_with("gate: sync-back from builder ended in ") && said[2].ends_with(" s"),
            "the refusal is inside the step, its figure any: {said:?}"
        );
        case.remove();
    }

    /// A pair whose first named repository the builder does not advertise opens its step all the same, and closes it
    /// after the line saying the commit was not applied.
    #[test]
    fn a_pair_whose_first_named_repo_is_unadvertised_opens_and_closes_its_step() {
        let case = PairCase::new("first-unadvertised");
        case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);

        // app is named with lib's commit, which the builder advertises for lib alone.
        let ended = case.synced(Some(&line_of([Some(&lib), None])));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: Some(_)
                })
            ),
            "{ended:?}"
        );
        let said = case.said();
        assert_eq!(
            said.len(),
            4,
            "lib's none line, the start line, the line saying the commit was not applied, and the end line: {said:?}"
        );
        assert_eq!(said[0], UNCHANGED_LIB, "lib's back commit is none, said before the step opens");
        assert_eq!(said[1], SYNCING, "the step opens before the first named repo's work");
        assert!(
            said[2].starts_with("gate: remote changes not applied: app: the builder does not have the commit it named"),
            "{said:?}"
        );
        assert!(
            said[3].starts_with("gate: sync-back from builder ended in ") && said[3].ends_with(" s"),
            "the end line closes the step, its figure any: {said:?}"
        );
        case.remove();
    }

    #[test]
    fn a_pair_waits_only_for_the_locks_of_repos_with_a_back_commit() {
        let case = PairCase::new("pair-locked");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        case.plant(1, &[("c.txt", "c\n")]);
        let line = line_of([Some(&app), None]);
        let no_wait = |attempt: &mut Attempt<'_, '_>| attempt.lock_wait = Duration::ZERO;

        let (release, holder) = locked_elsewhere(&case, 0);
        let app_held = case.synced_with(Some(&line), &case.local(), no_wait);
        release.send(()).expect("the other run is still there");
        holder.join().expect("the other run ends");
        let (release, holder) = locked_elsewhere(&case, 1);
        let lib_held = case.synced_with(Some(&line), &case.local(), no_wait);
        release.send(()).expect("the other run is still there");
        holder.join().expect("the other run ends");

        assert!(
            matches!(&app_held, Err(End::Failed(why)) if why == "another run held the worktree app for more than 0 s"),
            "{app_held:?}"
        );
        assert!(
            matches!(
                &lib_held,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "lib's back commit is none, so its held lock is not waited for: {lib_held:?}"
        );
        assert!(case.root(0).join("b.txt").exists(), "app's change is applied once its lock is free");
        assert!(!case.root(1).join("c.txt").exists(), "lib's advertised ref is not fetched");
        assert_eq!(case.quarantines(1), 0);
        let said = case.said();
        assert_eq!(
            said.len(),
            8,
            "each attempt says lib's none line, opens and closes a step of its own, the refused one's around the lock's \
             line: {said:?}"
        );
        assert_eq!(said[0], UNCHANGED_LIB, "lib's back commit is none, said before the step opens");
        assert_eq!(said[1], SYNCING, "the refused attempt opens its step before its lock is waited for");
        assert_eq!(said[2], APP_WAITED);
        assert_eq!(
            said[4], UNCHANGED_LIB,
            "the second attempt says lib's none line again, before its own step"
        );
        assert_eq!(said[5], SYNCING);
        assert_eq!(said[6], "gate: synced back 1 file(s) in app: b.txt");
        for end in [&said[3], &said[7]] {
            assert!(
                end.starts_with("gate: sync-back from builder ended in ") && end.ends_with(" s"),
                "each attempt's step ends after its own lines, its figure any: {said:?}"
            );
        }
        case.remove();
    }

    #[test]
    fn a_ref_the_line_calls_none_is_ignored() {
        let case = PairCase::new("none");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        case.plant(1, &[("c.txt", "c\n")]);

        let ended = case.synced(Some(&line_of([Some(&app), None])));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert!(case.root(0).join("b.txt").exists(), "app's change is applied");
        assert!(!case.root(1).join("c.txt").exists(), "lib's advertised ref is not fetched");
        assert_eq!(case.quarantines(1), 0);
        let said = case.said();
        assert_eq!(
            said.len(),
            4,
            "lib's none line, the start line, app's synced line and the end line: {said:?}"
        );
        assert_eq!(said[0], UNCHANGED_LIB, "lib's back commit is none, said before the step opens");
        assert_eq!(said[1], SYNCING);
        assert_eq!(said[2], "gate: synced back 1 file(s) in app: b.txt");
        assert!(
            said[3].starts_with("gate: sync-back from builder ended in ") && said[3].ends_with(" s"),
            "the end line closes the step, its figure any: {said:?}"
        );
        case.remove();
    }

    /// A single repository whose box said its command left the tree as the snapshot had it says the command changed
    /// nothing there, and nothing else: no step opens without a back commit.
    #[test]
    fn a_single_sync_back_the_box_says_made_no_back_commit_says_the_command_changed_nothing() {
        let case = PairCase::new("single-unchanged");
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

        let ended = case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, true));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            case.said(),
            ["gate: the command changed no tracked file on builder; nothing to bring back"],
            "the run says the command changed nothing on the builder"
        );
        case.remove();
    }

    /// A single repository whose box said nothing of a back commit says nothing of a command that changed nothing
    /// there: a back commit that failed, a killed run and a run that ended before its command all leave the files
    /// where they are, and none of them means the command changed nothing.
    #[test]
    fn a_single_sync_back_the_box_says_nothing_of_stays_silent() {
        let case = PairCase::new("single-back-silent");
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

        let ended = case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, false));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            case.said(),
            Vec::<String>::new(),
            "the box said nothing of a back commit; nothing here says it changed nothing"
        );
        case.remove();
    }

    /// A pair whose line calls every repository `none` says one line for each, in pair order, and neither the step's
    /// start nor its end line, the run ending as its command did.
    #[test]
    fn a_pair_the_box_says_changed_nothing_says_one_line_for_each_repo() {
        let case = PairCase::new("all-none");

        let ended = case.synced(Some(&line_of([None, None])));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(0),
                    reason: None
                })
            ),
            "{ended:?}"
        );
        assert_eq!(
            case.said(),
            [UNCHANGED_APP, UNCHANGED_LIB],
            "one line per repo, in pair order, and no step"
        );
        assert_eq!(case.quarantines(0) + case.quarantines(1), 0, "nothing is fetched");
        case.remove();
    }

    /// lib's `a.txt` is held open without delete sharing, as a scanner holds it: reading it, as the check does, works,
    /// but the apply cannot replace it.
    #[test]
    fn a_write_failing_after_the_check_names_applied_and_not_applied() {
        let case = PairCase::new("write");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("a.txt", "changed\n")]);
        let handle = held_open(&case.root(1).join("a.txt"));

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        drop(handle);
        let ending = format!("); applied: app; not applied: lib{KEPT_PAIR}");
        assert!(
            matches!(&ended, Err(End::Failed(why)) if why.starts_with("git apply failed in lib (") && why.ends_with(&ending)),
            "{ended:?}"
        );
        assert!(case.root(0).join("b.txt").exists(), "app's change was applied");
        let unchanged = std::fs::read_to_string(case.root(1).join("a.txt")).expect("a.txt is there");
        assert_eq!(unchanged, "a\n", "lib's was not");
        assert_eq!(case.kept(0), Some(app), "app's back commit is kept");
        assert_eq!(case.kept(1), Some(lib), "lib's is");
        assert!(!case.said().iter().any(|line| line.contains("synced back")), "{:?}", case.said());
        case.remove();
    }

    /// The pair case `name` set up for a commit stage of app alone: app holds `files` committed beside `a.txt`, and its
    /// snapshot is its `HEAD`, whose tree is its index's.
    fn stage_case(name: &str, files: &[(&str, &str)]) -> PairCase {
        let mut case = PairCase::new(name);
        if !files.is_empty() {
            for (path, text) in files {
                put(&case.root(0).join(path), text);
            }
            asked(case.root(0), &[], &["add", "-A"]).expect("the files are added");
            asked(case.root(0), &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "more"]].concat()).expect("the files are committed");
            asked(case.root(0), &[], &["rev-parse", "HEAD"])
                .expect("HEAD is read")
                .trim_end()
                .clone_into(&mut case.snapshots[0].commit);
        }
        case.snapshots[0].head = Some(case.snapshots[0].commit.clone());
        case
    }

    /// app's commit stage through `transport` for hooks that ended `status`: how its sync-back ended, and how the stage
    /// did.
    fn staged_through(case: &PairCase, transport: &dyn Transport, status: i64) -> (Result<Synced, End>, Option<Staged>) {
        let (ended, staged, _) = checked_through(case, transport, status);
        (ended, staged)
    }

    /// How a commit stage's sync-back ended, how the stage did, and what it checked or why that could not be read.
    type StagedChecked = (Result<Synced, End>, Option<Staged>, Option<Result<Checked, String>>);

    /// [`staged_through`], with what the stage checked.
    fn checked_through(case: &PairCase, transport: &dyn Transport, status: i64) -> StagedChecked {
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&case.roots[0], &case.log, &state);
        call.commit_stage = true;
        let mut attempt = Attempt::for_tests(&call, transport);
        let ended = sync_back(&mut attempt, &[target], None, status, false);
        (ended, attempt.staged, attempt.checked)
    }

    /// The `HEAD` app's stage sent.
    fn sent_head(case: &PairCase) -> String {
        case.snapshots[0].head.clone().expect("a stage's snapshot names its HEAD")
    }

    /// The local transport whose upload-pack runs the shell words `then` from its second call on, the fetch's: after the
    /// stage asked for its back commit, before anything is written.
    fn on_fetch(case: &PairCase, then: &str) -> Through {
        from_call(case, 2, then)
    }

    /// The local transport whose upload-pack runs the shell words `then` from its call `nth` on: a pair makes two for
    /// each repository, its `ls-remote`'s and then its fetch's, so lib's fetch is the fourth.
    fn from_call(case: &PairCase, nth: u32, then: &str) -> Through {
        let count = case.folder.join("calls").to_string_lossy().replace('\\', "/");
        let pack = format!("f() {{ echo x >> '{count}'; if [ $(wc -l < '{count}') -ge {nth} ]; then {then}; fi; git-upload-pack \"$@\"; }}; f");
        Through {
            local: case.local(),
            pack: Some(pack),
            interrupt: None,
            readied: std::cell::Cell::new(0),
        }
    }

    /// The names app's index stages against its `HEAD`, one a line.
    fn staged_names(case: &PairCase) -> String {
        asked(case.root(0), &[], &["diff", "--cached", "--name-only"]).expect("the staged names are listed")
    }

    /// The text of app's file `path`.
    fn text_of(case: &PairCase, path: &str) -> String {
        std::fs::read_to_string(case.root(0).join(path)).expect("the file can be read")
    }

    /// The bytes of app's real index file.
    fn index_bytes(case: &PairCase) -> Vec<u8> {
        std::fs::read(case.root(0).join(".git").join("index")).expect("the index can be read")
    }

    /// The line ending a stage refused from the tests' builder, and nothing written.
    const STAGE_KEPT: &str = "the fixes are kept at refs/gate-remote/app-1a2b3c4d-back";

    #[test]
    fn a_stage_applies_the_hooks_fixes_to_the_index_and_worktree() {
        let case = stage_case("stage-applied", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);

        let (ended, staged, checked) = checked_through(&case, &case.local(), 0);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Applied(1)));
        assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
        assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages it");
        let unstaged = asked(case.root(0), &[], &["diff", "--name-only"]).expect("the unstaged names are listed");
        assert_eq!(unstaged, "", "the worktree and the index agree");
        assert_eq!(case.kept(0), None, "an applied back commit is not kept");
        let tree = asked(case.root(0), &[], &["write-tree"]).expect("the real index's tree is written");
        assert_eq!(
            checked,
            Some(Ok(Checked {
                head: sent_head(&case),
                tree: tree.trim_end().to_owned()
            })),
            "the checked tree is the real index's once the fixes are applied"
        );
        case.remove();
    }

    /// `len` bytes no pack shrinks, from a fixed seed, so every run stages the same tree.
    fn incompressible(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut bytes = Vec::with_capacity(len);
        while bytes.len() < len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            bytes.extend_from_slice(&state.to_le_bytes());
        }
        bytes.truncate(len);
        bytes
    }

    /// A commit stage's sync-back fetches only what its fix changed: the snapshot no PC ref names is the fetch's
    /// negotiation tip, so the 4 MiB the stage sent is not sent back, and a fetch capped at 1 MiB goes through.
    #[test]
    fn a_stage_s_sync_back_fetches_only_what_the_fix_changed() {
        let mut case = stage_case("stage-fetch-tip", &[]);
        let root = case.root(0).to_path_buf();
        std::fs::write(root.join("big.bin"), incompressible(4 << 20)).expect("the big file can be written");
        asked(&root, &[], &["add", "-A"]).expect("the files are staged");
        let tree = asked(&root, &[], &["write-tree"]).expect("the staged tree is written");
        let made = asked(
            &root,
            &[],
            &[&COMMITTER[..], &["commit-tree", tree.trim_end(), "-m", "snapshot"]].concat(),
        )
        .expect("the stage's snapshot is made");
        made.trim_end().clone_into(&mut case.snapshots[0].commit);
        let snapshot = case.snapshots[0].commit.clone();
        assert_eq!(
            asked(&root, &[], &["rev-list", "--parents", "-n", "1", &snapshot])
                .expect("git answers")
                .split_whitespace()
                .count(),
            1,
            "the snapshot is parentless, as a stage's is"
        );
        let named = asked(&root, &[], &["for-each-ref", "--format=%(objectname)"]).expect("the refs are listed");
        assert!(!named.lines().any(|line| line.trim_end() == snapshot), "no PC ref names the snapshot");
        let bare = case.folder.join("builder").join("app.git");
        asked(
            &root,
            &[],
            &["push", "--quiet", &bare.to_string_lossy(), &format!("{snapshot}:refs/gate/{KEY}")],
        )
        .expect("the snapshot is pushed as a real run leaves it");
        let scratch = case.folder.join("scratch-app");
        asked(&case.folder, &[], &["init", "--quiet", &scratch.to_string_lossy()]).expect("the scratch repository is made");
        asked(&scratch, &[], &["fetch", "--quiet", &bare.to_string_lossy(), &format!("refs/gate/{KEY}")]).expect("the snapshot is fetched");
        asked(&scratch, &[], &["checkout", "--quiet", "FETCH_HEAD"]).expect("the snapshot is checked out");
        put(&scratch.join("a.txt"), "fixed\n");
        asked(&scratch, &[], &["add", "a.txt"]).expect("the fix is staged");
        asked(&scratch, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the back commit is made");
        asked(
            &scratch,
            &[],
            &["push", "--quiet", &bare.to_string_lossy(), &format!("HEAD:refs/gate-back/{KEY}")],
        )
        .expect("the back commit is pushed");
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&case.roots[0], &case.log, &state);
        call.commit_stage = true;
        let transport = case.local();
        let mut attempt = Attempt::for_tests(&call, &transport);
        attempt.fetch_cap = 1_048_576;

        let ended = sync_back(&mut attempt, &[target], None, 0, false);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
        assert_eq!(attempt.staged, Some(Staged::Applied(1)), "the fix is applied");
        assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
        assert_eq!(
            asked(&root, &[], &["show", ":a.txt"]).expect("the index's a.txt is read"),
            "fixed\n",
            "the index stages the fix"
        );
        assert!(
            !case.said().iter().any(|line| line.contains("gate: remote sync-back stopped:")),
            "the fetch was not stopped at its cap: {:?}",
            case.said()
        );
        case.remove();
    }

    #[test]
    fn a_stage_with_no_back_commit_still_checks_head_and_the_index() {
        let case = stage_case("stage-none", &[]);

        let (clean, clean_staged, clean_checked) = checked_through(&case, &case.local(), 0);
        put(&case.root(0).join("b.txt"), "b\n");
        asked(case.root(0), &[], &["add", "b.txt"]).expect("b.txt is staged");
        let (moved, moved_staged, moved_checked) = checked_through(&case, &case.local(), 0);

        assert!(matches!(&clean, Ok(Synced { end: End::Status(0), .. })), "{clean:?}");
        assert_eq!(clean_staged, Some(Staged::Clean));
        let sent = asked(case.root(0), &[], &["rev-parse", &format!("{}^{{tree}}", case.snapshots[0].commit)]).expect("the sent tree reads");
        assert_eq!(
            clean_checked,
            Some(Ok(Checked {
                head: sent_head(&case),
                tree: sent.trim_end().to_owned()
            })),
            "a clean stage's checked tree is the one sent"
        );
        assert!(matches!(&moved, Ok(Synced { end: End::Status(1), .. })), "{moved:?}");
        assert_eq!(moved_staged, Some(Staged::Refused));
        assert_eq!(moved_checked, None, "a refused stage checked nothing");
        let refused = "gate: commit refused: the index changed while the hooks ran on builder; nothing was written";
        assert!(case.said().iter().any(|line| line == refused), "{:?}", case.said());
        case.remove();
    }

    #[test]
    fn a_stage_whose_head_moved_refuses_and_writes_nothing() {
        let case = stage_case("stage-head", &[]);
        let back = case.plant(0, &[("a.txt", "fixed\n")]);
        let head = case.root(0).join(".git").join("HEAD").to_string_lossy().replace('\\', "/");
        let through = on_fetch(&case, &format!("echo 'ref: refs/heads/moved' > '{head}'"));

        let (ended, staged, checked) = checked_through(&case, &through, 0);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Refused));
        assert_eq!(checked, None, "a refused stage checked nothing");
        let refused = "gate: commit refused: HEAD moved while the hooks ran on builder; nothing was written";
        assert!(case.said().iter().any(|line| line == refused), "{:?}", case.said());
        assert_eq!(text_of(&case, "a.txt"), "a\n", "the worktree is as it was");
        assert_eq!(case.kept(0), Some(back), "the fixes are kept");
        case.remove();
    }

    #[test]
    fn a_stage_whose_index_changed_refuses_and_writes_nothing() {
        let case = stage_case("stage-index", &[]);
        let back = case.plant(0, &[("a.txt", "fixed\n")]);
        let index = case.root(0).join(".git").join("index");
        let other = case.folder.join("other.index");
        std::fs::copy(&index, &other).expect("the index can be copied");
        put(&case.root(0).join("b.txt"), "b\n");
        asked(case.root(0), &[("GIT_INDEX_FILE", other.as_os_str())], &["add", "b.txt"]).expect("b.txt is staged in the other index");
        let shown = |path: &Path| path.to_string_lossy().replace('\\', "/");
        let through = on_fetch(&case, &format!("cp '{}' '{}'", shown(&other), shown(&index)));

        let (ended, staged) = staged_through(&case, &through, 0);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Refused));
        let refused = "gate: commit refused: the index changed while the hooks ran on builder; nothing was written";
        assert!(case.said().iter().any(|line| line == refused), "{:?}", case.said());
        assert_eq!(text_of(&case, "a.txt"), "a\n", "the worktree is as it was");
        assert_eq!(case.kept(0), Some(back), "the fixes are kept");
        case.remove();
    }

    #[test]
    fn a_stage_whose_hooks_added_a_path_refuses_and_keeps_the_back_commit() {
        let case = stage_case("stage-added", &[]);
        let back = case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "b\n"), ("c.txt", "c\n")]);

        let (ended, staged) = staged_through(&case, &case.local(), 0);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Refused));
        let refused = format!("gate: commit refused: the hooks on builder added b.txt and 1 more; {STAGE_KEPT}");
        assert!(case.said().contains(&refused), "{:?}", case.said());
        assert!(!case.root(0).join("b.txt").exists(), "nothing is written");
        assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
        assert_eq!(case.kept(0), Some(back), "the back commit is kept");
        case.remove();
    }

    #[test]
    fn a_stage_whose_fixes_clash_with_an_unstaged_edit_refuses_and_writes_nothing() {
        let case = stage_case("stage-clash", &[]);
        let back = case.plant(0, &[("a.txt", "fixed\n")]);
        put(&case.root(0).join("a.txt"), "mine\n");

        let (ended, staged) = staged_through(&case, &case.local(), 0);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Refused));
        let refused = format!("gate: commit refused: the hooks' fixes clash with unstaged edits; {STAGE_KEPT}");
        let see = format!("gate: see git diff {} {}", &case.snapshots[0].commit[..8], &back[..8]);
        assert!(case.said().contains(&refused) && case.said().contains(&see), "{:?}", case.said());
        assert!(crate::remote::log_texts(&case.log).contains("+fixed"), "the patch is in the log");
        assert_eq!(text_of(&case, "a.txt"), "mine\n", "the unstaged edit stands");
        assert_eq!(staged_names(&case), "", "nothing is staged");
        assert_eq!(case.kept(0), Some(back), "the fixes are kept");
        case.remove();
    }

    #[test]
    fn a_stage_whose_hooks_failed_puts_its_fixes_in_the_worktree_only() {
        let case = stage_case("stage-failed", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);

        let (ended, staged, checked) = checked_through(&case, &case.local(), 3);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(3), .. })), "{ended:?}");
        assert_eq!(
            staged,
            Some(Staged::HooksFailed {
                status: 3,
                fixes: Fixes::Worktree
            })
        );
        assert_eq!(checked, None, "hooks that failed checked nothing");
        let said = "gate: the hooks failed on builder (status 3); their fixes are in the worktree, unstaged";
        assert!(case.said().iter().any(|line| line == said), "{:?}", case.said());
        assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
        assert_eq!(staged_names(&case), "", "nothing is staged");
        case.remove();
    }

    #[test]
    fn a_stage_whose_hooks_failed_keeps_fixes_that_clash() {
        let case = stage_case("stage-failed-clash", &[]);
        let back = case.plant(0, &[("a.txt", "fixed\n")]);
        put(&case.root(0).join("a.txt"), "mine\n");

        let (ended, staged) = staged_through(&case, &case.local(), 3);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(3), .. })), "{ended:?}");
        assert_eq!(
            staged,
            Some(Staged::HooksFailed {
                status: 3,
                fixes: Fixes::Kept
            })
        );
        let said = format!("gate: the hooks failed on builder (status 3); their fixes clash with unstaged edits and are kept at {KEPT}");
        assert!(case.said().contains(&said), "{:?}", case.said());
        assert_eq!(text_of(&case, "a.txt"), "mine\n", "the unstaged edit stands");
        assert_eq!(case.kept(0), Some(back), "the fixes are kept");
        case.remove();
    }

    #[test]
    fn a_stage_refusal_leaves_the_real_index_byte_identical() {
        let case = stage_case("stage-bytes", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);
        put(&case.root(0).join("a.txt"), "mine\n");
        let before = index_bytes(&case);

        let (_, staged) = staged_through(&case, &case.local(), 0);

        assert_eq!(staged, Some(Staged::Refused));
        assert!(index_bytes(&case) == before, "the real index is byte for byte as it was");
        assert!(!case.root(0).join(".git").join("index.lock").exists(), "no lock is left");
        case.remove();
    }

    /// app's `a.txt` is held open without delete sharing, as a scanner holds it: the checks read it, but the apply
    /// cannot replace it.
    #[test]
    fn a_stage_apply_that_fails_partway_names_the_paths_and_both_restores() {
        let case = stage_case("stage-partway", &[("b.txt", "b\n")]);
        let back = case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "fixed\n")]);
        let handle = held_open(&case.root(0).join("a.txt"));

        let (ended, staged, checked) = checked_through(&case, &case.local(), 0);

        drop(handle);
        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::ApplyFailed { status: 0 }));
        assert_eq!(checked, None, "a failed apply checked nothing");
        let said = case.said();
        let failed = said
            .iter()
            .find(|line| line.starts_with("gate: commit refused: the hooks' fixes could not be written: "))
            .cloned()
            .unwrap_or_default();
        assert!(!failed.is_empty(), "the failure is said: {said:?}");
        for part in [
            "the index is unchanged, but these files may have been rewritten or removed: a.txt b.txt;",
            "to go back to what was staged: git restore --worktree -- a.txt b.txt;",
            &format!("to take the fixes: git restore --source={KEPT} --staged --worktree -- a.txt b.txt"),
        ] {
            assert!(failed.contains(part), "{part} is in {failed}");
        }
        assert_eq!(staged_names(&case), "", "nothing is staged");
        assert_eq!(case.kept(0), Some(back), "the fixes are kept");
        case.remove();
    }

    /// [`checked_through`] for passed hooks, app's index held open with no sharing while its checked tree is read.
    fn checked_with_the_index_held(case: &PairCase) -> StagedChecked {
        let held: std::rc::Rc<std::cell::RefCell<Option<File>>> = std::rc::Rc::default();
        let holder = std::rc::Rc::clone(&held);
        super::BEFORE_CHECKED_TREE.set(Some(Box::new(move |root: &Path| {
            let index = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(root.join(".git").join("index"))
                .expect("the index can be held");
            holder.replace(Some(index));
        })));

        let through = checked_through(case, &case.local(), 0);

        super::BEFORE_CHECKED_TREE.set(None);
        drop(held.take().expect("the stage read its checked tree"));
        through
    }

    #[test]
    fn a_clean_stage_whose_checked_tree_cannot_be_read_still_passes_and_carries_why() {
        let case = stage_case("stage-clean-unchecked", &[]);

        let (ended, staged, checked) = checked_with_the_index_held(&case);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Clean), "the stage's end stands");
        let why = checked
            .expect("a passed stage carries its checked tree or why")
            .expect_err("the copy failed");
        assert!(why.starts_with("cannot copy the index "), "{why}");
        case.remove();
    }

    #[test]
    fn an_applied_stage_whose_checked_tree_cannot_be_read_still_applies_and_carries_why() {
        let case = stage_case("stage-applied-unchecked", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);

        let (ended, staged, checked) = checked_with_the_index_held(&case);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Applied(1)), "the stage's end stands");
        assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages the fix");
        let why = checked
            .expect("a passed stage carries its checked tree or why")
            .expect_err("the copy failed");
        assert!(why.starts_with("cannot copy the index "), "{why}");
        case.remove();
    }

    #[test]
    fn an_interrupt_while_the_checked_tree_is_read_leaves_the_applied_stage_standing_and_nothing_checked() {
        let case = stage_case("stage-applied-interrupted", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);
        let interrupt = Interrupt::install().expect("the console handler is installed");
        super::BEFORE_CHECKED_TREE.set(Some(Box::new(move |_: &Path| interrupt.raise())));
        let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&case.roots[0], &case.log, &state);
        call.commit_stage = true;
        call.interrupt = Some(interrupt);
        let transport = case.local();
        let mut attempt = Attempt::for_tests(&call, &transport);

        let ended = sync_back(&mut attempt, &[target], None, 0, false);

        super::BEFORE_CHECKED_TREE.set(None);
        assert!(
            matches!(&ended, Ok(Synced { end: End::Status(0), .. })),
            "the stage's end stands: {ended:?}"
        );
        assert_eq!(attempt.staged, Some(Staged::Applied(1)), "the fixes are applied and staged");
        assert_eq!(attempt.checked, None, "nothing is checked");
        assert!(interrupt.is_raised(), "the interrupt is left for the run to see");
        assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages the fix");
        case.remove();
    }

    /// app's patch is held open once the fixes are written, as a scanner holds a file it reads: the fixes stay
    /// applied, and the patch that cannot be removed is said.
    #[test]
    fn a_stage_whose_patch_cannot_be_removed_still_applies_and_says_so() {
        let case = stage_case("stage-patch-left", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);
        let held: std::rc::Rc<std::cell::RefCell<Option<(PathBuf, File)>>> = std::rc::Rc::default();
        let holder = std::rc::Rc::clone(&held);
        super::AFTER_STAGE_WRITE.set(Some(Box::new(move |patch: &Path| {
            holder.replace(Some((patch.to_owned(), held_open(patch))));
        })));

        let (ended, staged) = staged_through(&case, &case.local(), 0);

        super::AFTER_STAGE_WRITE.set(None);
        let (patch, handle) = held.take().expect("the stage wrote its fixes");
        drop(handle);
        assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Applied(1)), "the fixes stay applied");
        assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
        assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages it");
        let said = format!("gate: cannot remove {}: ", patch.display());
        assert!(case.said().iter().any(|line| line.starts_with(&said)), "{:?}", case.said());
        case.remove();
    }

    /// The apply fails on app's `a.txt`, held open, and the keep fails on a lock another git process holds on the
    /// `-back` ref: the failure's line still names the paths, and the keep's failure is said after it.
    #[test]
    fn a_stage_apply_failure_whose_keep_fails_still_names_the_paths() {
        let case = stage_case("stage-keep-fails", &[("b.txt", "b\n")]);
        case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "fixed\n")]);
        put(&case.root(0).join(".git").join(format!("{KEPT}.lock")), "");
        let handle = held_open(&case.root(0).join("a.txt"));

        let (ended, staged) = staged_through(&case, &case.local(), 0);

        drop(handle);
        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::ApplyFailed { status: 0 }));
        let said = case.said();
        let failed = said
            .iter()
            .position(|line| line.starts_with("gate: commit refused: the hooks' fixes could not be written: "));
        let unkept = said
            .iter()
            .position(|line| line.starts_with(&format!("gate: the fixes could not be kept at {KEPT}: ")));
        assert!(failed.is_some() && unkept.is_some() && failed < unkept, "{said:?}");
        assert!(
            failed.is_some_and(|at| said[at].contains("may have been rewritten or removed: a.txt b.txt;")),
            "{said:?}"
        );
        assert_eq!(case.kept(0), None, "nothing is kept");
        case.remove();
    }

    /// The hooks added paths, which refuses the stage, and the keep fails on a lock another git process holds on the
    /// `-back` ref: the refusal is still said, then the keep's failure, and nothing is written.
    #[test]
    fn a_stage_refusal_whose_keep_fails_still_says_the_refusal() {
        let case = stage_case("stage-refusal-keep-fails", &[]);
        case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "b\n"), ("c.txt", "c\n")]);
        put(&case.root(0).join(".git").join(format!("{KEPT}.lock")), "");

        let (ended, staged) = staged_through(&case, &case.local(), 0);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::Refused));
        let said = case.said();
        let refused = said
            .iter()
            .position(|line| line.starts_with("gate: commit refused: the hooks on builder added b.txt and 1 more; "));
        let unkept = said
            .iter()
            .position(|line| line.starts_with(&format!("gate: the fixes could not be kept at {KEPT}: ")));
        assert!(refused.is_some() && unkept.is_some() && refused < unkept, "{said:?}");
        assert!(!case.root(0).join("b.txt").exists(), "nothing is written");
        assert_eq!(case.kept(0), None, "nothing is kept");
        case.remove();
    }

    #[test]
    fn a_stage_whose_hooks_failed_and_whose_apply_fails_keeps_their_status() {
        let case = stage_case("stage-failed-apply-fails", &[("b.txt", "b\n")]);
        case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "fixed\n")]);
        let handle = held_open(&case.root(0).join("a.txt"));

        let (ended, staged) = staged_through(&case, &case.local(), 3);

        drop(handle);
        assert!(matches!(&ended, Ok(Synced { end: End::Status(3), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::ApplyFailed { status: 3 }));
        case.remove();
    }

    /// app and lib's hooks both changed their repository: lib's change refuses the stage before app's is checked, lib's
    /// back commit kept at its `-back` ref, and nothing is written in either.
    #[test]
    fn a_stage_whose_sibling_s_hooks_changed_it_refuses_and_keeps_its_back_commit() {
        let case = stage_case("stage-sibling", &[]);
        case.plant(0, &[("a.txt", "fixed\n")]);
        let lib = case.plant(1, &[("a.txt", "fixed\n")]);
        let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &case.roots[at]), PAIR[at], &case.snapshots[at], KEY));
        let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
        let mut call = call_in(&case.roots[0], &case.log, &state);
        call.commit_stage = true;
        let local = case.local();
        let mut attempt = Attempt::for_tests(&call, &local);

        let ended = sync_back(&mut attempt, &targets, None, 0, false);

        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(attempt.staged, Some(Staged::Refused));
        let refused = format!(
            "gate: commit refused: a sibling's hooks changed {}; the fixes are kept at {KEPT}",
            PAIR[1]
        );
        assert!(case.said().contains(&refused), "{:?}", case.said());
        assert_eq!(text_of(&case, "a.txt"), "a\n", "app's fixes are not written");
        assert_eq!(staged_names(&case), "", "nothing is staged in app");
        let lib_text = std::fs::read_to_string(case.root(1).join("a.txt")).expect("lib's a.txt is there");
        assert_eq!(lib_text, "a\n", "lib's change is not written");
        assert_eq!(case.kept(1), Some(lib), "lib's back commit is kept");
        case.remove();
    }

    /// Another git process takes app's `index.lock` once the stage fetched its fixes: the checks, all on a copy of the
    /// index, pass, and the real write finds the lock held.
    #[test]
    fn a_stage_whose_index_lock_is_held_says_another_git_process_held_it() {
        let case = stage_case("stage-lock", &[]);
        let back = case.plant(0, &[("a.txt", "fixed\n")]);
        let lock = case.root(0).join(".git").join("index.lock");
        let through = on_fetch(&case, &format!("touch '{}'", lock.to_string_lossy().replace('\\', "/")));
        let before = index_bytes(&case);

        let (ended, staged) = staged_through(&case, &through, 0);

        assert!(lock.exists(), "the other process's lock is left as it is");
        std::fs::remove_file(&lock).expect("the lock can be removed");
        assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
        assert_eq!(staged, Some(Staged::ApplyFailed { status: 0 }), "the checks passed and the write failed");
        let said = "gate: commit refused: another git process held the index; nothing was written";
        assert!(case.said().iter().any(|line| line == said), "{:?}", case.said());
        assert!(index_bytes(&case) == before, "the real index is byte for byte as it was");
        assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
        assert_eq!(case.kept(0), Some(back), "the fixes are kept");
        case.remove();
    }

    /// Each repository's fetch writes into a quarantine of its own in its own store: each back commit is in its own
    /// repository's store once applied, and no quarantine is left in either.
    #[test]
    fn each_repo_of_a_pair_gets_its_own_quarantine_and_all_are_removed() {
        let case = PairCase::new("quarantines");
        let app = case.plant(0, &[("b.txt", "b\n")]);
        let lib = case.plant(1, &[("c.txt", "c\n")]);

        let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

        assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
        for (at, back) in [(0, &app), (1, &lib)] {
            assert_eq!(
                asked(case.root(at), &[], &["cat-file", "-e", back]),
                Ok(String::new()),
                "{}'s store holds {back}",
                PAIR[at]
            );
            assert_eq!(case.quarantines(at), 0, "no quarantine is left in {}", PAIR[at]);
        }
        assert!(
            asked(case.root(0), &[], &["cat-file", "-e", &lib]).is_err(),
            "lib's commit never reached app's store"
        );
        case.remove();
    }

    #[test]
    fn the_sweep_reads_a_quarantine_with_a_repo_suffix() {
        let suffixed = format!("incoming-gate-4242-1760000000123-{NONCE}-1");
        assert_eq!(incoming_owner(&suffixed), Some((4242, 1_760_000_000_123)));
        let objects = store("suffix");
        let folder = objects.join(&suffixed);
        std::fs::create_dir(&folder).expect("the leftover can be made");

        let said = swept(&objects, SystemTime::now(), |_, _| slots::Liveness::Gone);

        assert_eq!(said, Vec::<String>::new());
        assert!(!folder.exists(), "the leftover of a gate that ended is swept");
        std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
    }

    /// Every attribute of a path not given: what `git check-attr` says of a path no attribute file names.
    const PLAIN: [&str; 6] = ["unspecified"; 6];

    /// The attributes `values` give, in [`ATTRIBUTES`]' order.
    fn given(values: [&str; 6]) -> Attributes {
        let [filter, ident, encoding, text, eol, crlf] = values.map(str::to_owned);
        Attributes {
            filter,
            ident,
            encoding,
            text,
            eol,
            crlf,
        }
    }

    /// What `git check-attr -z` answers for each path and its values, in [`ATTRIBUTES`]' order.
    fn answer(paths: &[(&str, [&str; 6])]) -> String {
        let mut text = String::new();
        for (path, values) in paths {
            for (name, value) in ATTRIBUTES.iter().zip(values) {
                text.extend([*path, "\0", name, "\0", value, "\0"]);
            }
        }
        text
    }

    #[test]
    fn check_attr_s_answer_is_read_path_by_path_and_attribute_by_attribute() {
        let lfs = ["lfs", "unspecified", "unspecified", "unset", "unspecified", "unspecified"];
        let whole = answer(&[("a.txt", PLAIN), ("b.lfs", lfs)]);

        assert_eq!(read_attributes(&whole, &["a.txt", "b.lfs"]), Ok(vec![given(PLAIN), given(lfs)]));
        assert_eq!(read_attributes("", &[]), Ok(vec![]), "no path, no answer");
        assert_eq!(
            read_attributes(&answer(&[("c.txt", lfs)]), &["c.txt"]),
            Ok(vec![given(lfs)]),
            "a second slice is read on its own"
        );
        assert_eq!(
            read_attributes(&whole, &["a.txt", "other"]),
            Err("it did not answer filter for other".to_owned()),
            "the wrong path"
        );
        assert_eq!(
            read_attributes(&whole.replacen("\0ident\0", "\0idents\0", 1), &["a.txt", "b.lfs"]),
            Err("it did not answer ident for a.txt".to_owned()),
            "the wrong attribute name"
        );
        assert_eq!(
            read_attributes(&answer(&[("a.txt", PLAIN)]), &["a.txt", "b.lfs"]),
            Err("it did not answer filter for b.lfs".to_owned()),
            "a short answer"
        );
        let cut = whole
            .strip_suffix("b.lfs\0crlf\0unspecified\0")
            .expect("the answer ends with b.lfs's crlf");
        assert_eq!(
            read_attributes(cut, &["a.txt", "b.lfs"]),
            Err("it did not answer crlf for b.lfs".to_owned()),
            "an answer cut short"
        );
        assert_eq!(
            read_attributes(&whole, &["a.txt"]),
            Err("it answered more than the 1 path(s) it was asked".to_owned()),
            "a surplus path"
        );
    }

    #[test]
    fn the_paths_fed_to_check_attr_are_cut_into_slices_that_fit_the_cap() {
        let cost = ATTRIBUTES.len() * (1 + ATTRIBUTE_ROOM);
        let paths = ["a", "b", "c"];

        assert_eq!(attribute_slices(&[], cost), Vec::<&[&str]>::new(), "no path, no slice");
        assert_eq!(attribute_slices(&paths, 3 * cost), [&paths[..]], "exactly at the cap: one slice");
        assert_eq!(
            attribute_slices(&paths, 3 * cost - 1),
            [&paths[..2], &paths[2..]],
            "a byte past the cap: the last path goes on"
        );
        let long = "x".repeat(10 * cost);
        let mixed = ["a", long.as_str(), "b"];
        assert_eq!(
            attribute_slices(&mixed, 2 * cost),
            [&mixed[..1], &mixed[1..2], &mixed[2..]],
            "a path over the cap alone is a slice of its own"
        );
        let many: Vec<String> = (0..50).map(|number| format!("path-{number}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let slices = attribute_slices(&many, 4 * cost);
        assert!(slices.len() > 1, "{slices:?}");
        assert_eq!(slices.concat(), many, "the slices join back in order");
    }

    #[test]
    fn the_line_end_config_takes_each_key_s_last_value() {
        let native = LineEnds {
            autocrlf: AutoCrlf::False,
            eol_crlf: true,
        };
        assert_eq!(LineEnds::of(""), native, "nothing set: no autocrlf, native CRLF");
        assert_eq!(
            LineEnds::of("core.autocrlf\ntrue\0core.eol\nlf\0core.autocrlf\nfalse\0core.eol\ncrlf\0"),
            native,
            "the last of each key wins"
        );
        assert_eq!(
            LineEnds::of("core.autocrlf\0core.eol\0"),
            LineEnds {
                autocrlf: AutoCrlf::True,
                eol_crlf: true
            },
            "valueless keys"
        );
        assert_eq!(
            LineEnds::of("core.eol\nLF\0core.autocrlf\nINPUT\0"),
            LineEnds {
                autocrlf: AutoCrlf::Input,
                eol_crlf: false
            },
            "values in any letter case"
        );
        assert_eq!(LineEnds::of("user.name\nlf\0core.eolx\nlf\0core.autocrlfx\ntrue\0"), native, "other keys");
    }

    #[test]
    fn core_autocrlf_fails_toward_true() {
        for (value, read) in [
            (None, AutoCrlf::True),
            (Some("yes"), AutoCrlf::True),
            (Some("on"), AutoCrlf::True),
            (Some("1"), AutoCrlf::True),
            (Some("-1"), AutoCrlf::True),
            (Some("0x1"), AutoCrlf::True),
            (Some("1k"), AutoCrlf::True),
            (Some("0"), AutoCrlf::False),
            (Some(""), AutoCrlf::False),
            (Some("FALSE"), AutoCrlf::False),
            (Some("no"), AutoCrlf::False),
            (Some("off"), AutoCrlf::False),
            (Some("INPUT"), AutoCrlf::Input),
        ] {
            assert_eq!(auto_crlf(value), read, "{value:?}");
        }
    }

    #[test]
    fn a_path_counts_as_its_checkout_converts_it() {
        let ends = |autocrlf, eol_crlf| LineEnds { autocrlf, eol_crlf };
        let (auto, lf, native, input) = (
            ends(AutoCrlf::True, false),
            ends(AutoCrlf::False, false),
            ends(AutoCrlf::False, true),
            ends(AutoCrlf::Input, true),
        );
        let u = "unspecified";
        for (values, line_ends, counted) in [
            (PLAIN, lf, 1),
            (PLAIN, auto, 2),
            (PLAIN, native, 1),
            ([u, u, u, "set", u, u], native, 2),
            ([u, u, u, "set", u, u], lf, 1),
            ([u, u, u, "set", u, u], input, 1),
            ([u, u, u, "auto", u, u], native, 2),
            ([u, u, u, "unset", u, u], auto, 1),
            ([u, u, u, "input", u, u], auto, 1),
            ([u, u, u, "set", "lf", u], auto, 1),
            ([u, u, u, u, "lf", u], auto, 1),
            ([u, u, u, u, "crlf", u], lf, 2),
            ([u, u, u, "unset", "crlf", u], lf, 2),
            ([u, u, u, u, u, "set"], native, 2),
            ([u, u, u, u, u, "unset"], auto, 1),
            ([u, u, u, u, u, "input"], auto, 1),
            ([u, u, u, "set", u, "unset"], native, 2),
            ([u, u, "UTF-16", u, u, u], lf, 4),
            ([u, u, "UTF-16", "set", u, u], native, 8),
            ([u, u, "UTF-16", u, "crlf", u], lf, 8),
        ] {
            let attributes = given(values);
            assert_eq!(weight(&attributes, line_ends), counted, "{values:?} under {line_ends:?}");
            assert_eq!(
                converts_to_crlf(&attributes, line_ends),
                matches!(counted, 2 | 8),
                "{values:?} under {line_ends:?}"
            );
        }
    }

    #[test]
    fn a_filter_any_driver_or_none_or_ident_refuses_the_first_path_it_is_on() {
        let u = "unspecified";
        let paths = ["a", "b", "c"];
        let refused = |values: [&str; 6], odd: bool| filtered(&paths, &[given(PLAIN), given(values), given(PLAIN)], odd);

        assert_eq!(refused(PLAIN, false), None, "no filter");
        assert_eq!(refused(["foo", u, u, u, u, u], false), Some(("b", "filter=foo".to_owned())));
        assert_eq!(refused(["set", u, u, u, u, u], false), Some(("b", "filter (no driver)".to_owned())));
        assert_eq!(refused([u, "set", u, u, u, u], false), Some(("b", "ident".to_owned())));
        assert_eq!(
            refused([u, "foo", u, u, u, u], false),
            Some(("b", "ident".to_owned())),
            "an ident with a value"
        );
        assert_eq!(refused(["unset", u, u, u, u, u], false), None, "a filter unset");
        assert_eq!(
            refused(["unset", u, u, u, u, u], true),
            Some(("a", "filter=unspecified".to_owned())),
            "a driver named as a filter not given may be any path's"
        );
        assert!(names_odd_driver("core.eol\nlf\0filter.unset.clean\nx\0"));
        assert!(names_odd_driver("filter.unspecified.smudge\nx\0"));
        assert!(!names_odd_driver("filter.unsets.clean\nx\0filter.lfs.smudge\nx\0"));
        assert!(!names_odd_driver(""));
    }

    #[test]
    fn every_listed_path_is_checked_and_only_the_written_ones_are_counted() {
        let zeros = "0000000000000000000000000000000000000000";
        let new = "1111111111111111111111111111111111111111";
        let listing = [
            written_entry("100644", "000000", zeros, "D", &["gone.x"]),
            written_entry("100644", "100644", new, "R100", &["old.txt", "new.txt"]),
            written_entry("000000", "100644", new, "A", &["added.txt"]),
        ]
        .concat();

        let listed = listed_paths(&listing);
        assert_eq!(listed, ["gone.x", "old.txt", "new.txt", "added.txt"]);
        let written: Vec<&str> = written_blobs(&listing).iter().map(|file| listed[file.at]).collect();
        assert_eq!(written, ["new.txt", "added.txt"], "each written file's place among the listed paths");
    }

    #[test]
    fn a_back_commit_may_not_write_an_lfsconfig_or_any_spelling_of_a_refused_name() {
        for path in [
            ".lfsconfig",
            "sub/.lfsconfig",
            ".LfsConfig",
            ".lfsconfig.",
            ".lfsconfig::$DATA",
            ".lfsconfig. . ",
            r"sub\.gitattributes",
            ".gitignore:stream",
            "GITHUB~1/workflows/x.yml",
            "LFSCON~1",
            "sub/gitatt~1",
            "GIT~1/config",
            "G~1",
        ] {
            let listing = entry("000000", "100644", "A", &[path]);
            assert_eq!(forbidden(&listing), Some(path.to_owned()), "{path}");
        }
        for path in [".lfsconfig/x", "x.lfsconfig", "A~1.txt", "notes~1.txt", "sub/lfs~x", "agit~1"] {
            let listing = entry("000000", "100644", "A", &[path]);
            assert_eq!(forbidden(&listing), None, "{path}");
        }
    }

    #[test]
    fn each_blob_counts_its_weight_and_every_blob_needs_one() {
        let (one, two) = ("1111111111111111111111111111111111111111", "2222222222222222222222222222222222222222");
        assert_eq!(total("5\n7\n", &[one, two], &[2, 8]), Ok(66));
        assert_eq!(total("5\n", &[one], &[]), Err("0 weight(s) were given for 1 object(s)".to_owned()));
        assert_eq!(
            total("18446744073709551615\n", &[one], &[8]),
            Ok(u64::MAX),
            "a weighted size stops at the most a u64 holds"
        );
    }
}
