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

mod compare;
mod conversions;
mod fetched;
mod pair;
mod stage;

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gate_inputs::names::{alias_stem, components};
use gate_router::routing_file::ROUTING_NAME;
use gate_router::{FolderId, escaped, repo_name};
use gate_win32::OwnedMutexGuard;
use gate_wire::{BACK_COMMITS_FAILED, BACK_COMMITS_PREFIX};

use self::compare::changed;
pub(crate) use self::conversions::{Attributes, CHECK_ATTR_ARGS, attribute_slices, filtered, names_odd_driver, read_attributes};
use self::conversions::{LineEnds, attributes, filtered_line, weights, written_blobs, written_line, written_size};
use self::fetched::{Back, Brought, Quarantine, Remote, Source, brought, cleared, has_back};
use self::pair::pair;
pub(crate) use self::stage::Staged;
use self::stage::stage;
use super::RemoteCall;
use super::client::{Attempt, Called, End};
use super::git::{self, Git, GitBounds, GitError};
use super::install;
use super::payload;
use super::snapshot::{BACK, REFS, Snapshot};
use super::worktree_lock::{self, Folder, Opened, Wait};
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

/// What a test does with a path of a stage's: its patch once the stage tried to write its fixes
/// ([`AFTER_STAGE_WRITE`](self::stage::AFTER_STAGE_WRITE)), or its
/// worktree root before its checked tree is read ([`BEFORE_CHECKED_TREE`](self::stage::BEFORE_CHECKED_TREE)).
#[cfg(test)]
type PatchHook = Box<dyn FnMut(&Path)>;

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

/// The line `line`, `gate: <what>: <why>`, with the repository `name` right after the colon that ends `<what>`.
fn in_repo(line: &str, name: &str) -> String {
    let named = line
        .strip_prefix("gate: ")
        .and_then(|rest| rest.split_once(": "))
        .map(|(what, why)| format!("gate: {what}: {}: {why}", escaped(name)));
    named.unwrap_or_else(|| line.to_owned())
}

/// Removes the patch `patch` once every patch applied; one that cannot be removed is said, and the run's end stands.
fn removed_or_said(attempt: &mut Attempt<'_, '_>, patch: &Path) {
    if let Err(End::Failed(why)) = remove(patch) {
        attempt.say(format!("gate: {why}"));
    }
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

/// Every path a back commit's `diff-tree -r -z --raw` `listing` names, in its order: what it writes, what it deletes,
/// and a rename's or a copy's source, each of which `git apply` reads from the worktree through its clean filter.
pub(crate) fn listed_paths(listing: &str) -> Vec<&str> {
    entries(listing).into_iter().flat_map(|entry| entry.paths).collect()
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

/// The line a sync-back says as it starts, from the builder `builder` that made the back commit it brings.
fn syncing_line(builder: &str) -> String {
    format!("gate: syncing back from {builder}")
}

/// The line a sync-back of a single repository says when the box made no back commit: the command changed nothing in
/// the worktree `builder` ran it in.
fn unchanged_line(builder: &str) -> String {
    format!("gate: the command changed no tracked file on {builder}; nothing to bring back")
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
