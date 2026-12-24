//! The work folder's layout: the records and stop markers of earlier runs, the lock files a cut-short git left, and the trees.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use gate_wire::{LAYOUT_CHANGING, Refusal, busy_line, escaped, layout_line, names_another_layout};

use crate::beneath;
use crate::command::{self, command_record};
use crate::console::{LineSink, Output};
use crate::files;
use crate::git::{self, AlternatesFailure, Failed, RunGit, Steps, failed_for, for_repo, line_ends_set, origin_set};
use crate::lines::{FolderFlaw, OwnerFlaw, WRITABLE_BY_OTHERS, owner_flaw, recorded_group, signal_guard};
use crate::packages;
use crate::preflight::layout_record;
use crate::process::StopMarker;
use crate::stop::{Record, own_group, record_current};
use crate::tools;

use super::asked::{Repo, Request};
use super::checkout::back_refs_cleared;
use super::readying::{Laying, Unready};
use super::{failure, refused, repo_name};

/// Ends the run of `request` whose work folder could not be laid out as `not` says: refused `layout` with the layout
/// line naming the repo and why, or failed with a step's lines; the status.
pub(super) fn not_laid_out<S: LineSink>(output: &Output<S>, request: &Request<'_>, not: NotLaidOut) -> Unready {
    match not {
        NotLaidOut::Busy => {
            refused(output, request, Refusal::Busy, &busy_line(request.key));
            Unready::Refused
        }
        NotLaidOut::Refused(why) => {
            let line = layout_line(repo_name(&request.main.bare), &escaped(&why));
            refused(output, request, Refusal::Layout, &line);
            Unready::Refused
        }
        NotLaidOut::Failed(failed) => Unready::Ended(failure(output, &failed)),
    }
}

/// Why the work lock `lock` could not be taken, for `error`: a lock file another user owns ([`files::lock_not_owned`])
/// refused `layout`, so the PC runs the command itself; any other failure the line saying it, [`FAILED_STATUS`](crate::lines::FAILED_STATUS).
pub(crate) fn lock_untaken(error: &io::Error, lock: &str) -> NotLaidOut {
    let not_owned = files::lock_not_owned(Path::new(lock));
    if error.kind() == io::ErrorKind::PermissionDenied && error.to_string() == not_owned {
        NotLaidOut::Refused(not_owned)
    } else {
        NotLaidOut::Failed(Failed::line(format!("gate: remote could not open the work folder lock {lock}: {error}")))
    }
}

/// `gate: remote subfolder <sub> is not a folder inside the work folder`, as the Windows box says it.
pub(super) fn not_inside(sub: &str) -> String {
    format!("gate: remote subfolder {} is not a folder inside the work folder", escaped(sub))
}

/// The folder the command runs in: `work` itself for an empty `sub`, else `sub` below it, its `.` and `..` folded
/// without reading the file system; `None` when `sub` is rooted or climbs out of `work`.
pub(super) fn place_of(work: &str, sub: &str) -> Option<PathBuf> {
    if sub.is_empty() {
        return Some(PathBuf::from(work));
    }
    if sub.starts_with('/') {
        return None;
    }
    let joined = Path::new(work).join(sub);
    let folded = folded_names(&joined);
    if !folded.starts_with(&folded_names(Path::new(work))) {
        return None;
    }
    Some(Path::new("/").join(folded.iter().collect::<PathBuf>()))
}

/// The names of `path`, each `..` dropping the name before it, `.` and the root left out.
fn folded_names(path: &Path) -> Vec<&OsStr> {
    let mut folded = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => folded.push(name),
            Component::ParentDir => {
                folded.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    folded
}

/// Whether `place`, every link on its way followed, lies in the work folder `work`, its links followed too; a path
/// that cannot be followed lies nowhere.
pub(super) fn inside_work(work: &str, place: &Path) -> bool {
    match (fs::canonicalize(work), fs::canonicalize(place)) {
        (Ok(work), Ok(place)) => place.starts_with(work),
        _ => false,
    }
}

/// Why the work folder could not be laid out.
pub(crate) enum NotLaidOut {
    /// An earlier run's recorded process group still runs in it: the run is refused `busy`.
    Busy,
    /// A file-system step failed, or a path is not what the run uses, for this reason: the run is refused `layout`.
    Refused(String),
    /// A git step failed, or the work folder is not one the box uses: the lines and the status.
    Failed(Failed),
}

impl From<Failed> for NotLaidOut {
    fn from(failed: Failed) -> NotLaidOut {
        NotLaidOut::Failed(failed)
    }
}

/// The group record of the work folder `work`, `<work>.pgid`, which `box stop` reads.
pub(crate) fn group_record(work: &str) -> String {
    format!("{work}.pgid")
}

/// The stop marker of the work folder `work`, `<work>.stop`: `box stop` writes it, naming its job ([`marker_text`]),
/// before it reads any group record; the run it names starts no further step a stop ends, and a later run removes it.
pub(crate) fn stop_marker(work: &str) -> String {
    format!("{work}.stop")
}

/// The whole text of a stop marker naming the run's job `job`: the name and a line feed.
pub(crate) fn marker_text(job: &str) -> String {
    format!("{job}\n")
}

/// Whether a `box stop` marked the run of the job `job` in the work folder `work`: its stop marker names the job
/// ([`StopMarker::names_job`]), the answer a step's child gets before its program would run.
///
/// # Errors
///
/// Why the marker could not be read.
pub(crate) fn stop_marked(work: &str, job: &str) -> io::Result<bool> {
    StopMarker::new(&stop_marker(work), job).names_job()
}

/// Whether a `box stop` marked the run of `request` ([`stop_marked`]); a marker that cannot be read counts as none, as it
/// does for a step's child.
pub(crate) fn run_stopped(request: &Request<'_>) -> bool {
    matches!(stop_marked(request.work, request.job), Ok(true))
}

/// Looks at each group record an earlier run of `laying`'s work folder left, its git step's `<work>.pgid`, its tool
/// restore's `<work>.tools.pgid` and its package restore's `<work>.packages.pgid` ([`earlier_record_cleared`]), a box
/// that ended without removing it:
/// whatever job it names, a group that is still the one its run made ([`record_current`]) refuses the run
/// [`NotLaidOut::Busy`], the group never signalled and its git's lock files never swept; a record naming no group a
/// run makes (malformed, init, or the box's own), or a group that is no longer its run's (no process left, one the box
/// may not signal, or its id another's since), is removed under the work lock and the run goes on. A record that
/// cannot be read, a link or a folder at its name, refuses the run `layout`.
pub(crate) fn earlier_group_cleared(laying: &Laying<'_>) -> Result<(), NotLaidOut> {
    let records = [
        group_record(laying.work),
        tools::tools_group_record(laying.work),
        packages::packages_group_record(laying.work),
    ];
    for record in records {
        earlier_record_cleared(&record)?;
    }
    Ok(())
}

/// What an earlier run of `laying`'s work folder left cleared for the run of the job `job`, under the work lock: its
/// group records ([`earlier_group_cleared`]), then the stop marker of another job ([`earlier_stop_cleared`]).
pub(super) fn earlier_run_cleared(laying: &Laying<'_>, job: &str) -> Result<(), NotLaidOut> {
    earlier_group_cleared(laying)?;
    earlier_stop_cleared(laying.work, job)
}

/// Removes the stop marker of the work folder `work` unless it names the run's own job `job`: a stop that came before
/// the run held the work lock still holds. A missing one is fine. The marker is renamed aside, looked at again there and
/// put back when it names the run's job, so a stop of this run that writes it meanwhile is not lost. One that cannot be
/// read, a folder or a link at its name, or that cannot be removed refuses the run `layout`.
fn earlier_stop_cleared(work: &str, job: &str) -> Result<(), NotLaidOut> {
    let marker = stop_marker(work);
    let refused = |what: &str, error: &io::Error| NotLaidOut::Refused(format!("cannot {what} {marker}: {error}"));
    if stop_marked(work, job).map_err(|error| refused("read", &error))? {
        return Ok(());
    }
    // Named as a record's temp file is, so a prune of the key removes one a killed box left.
    let aside = format!("{marker}.gate-new-{}-aside", std::process::id());
    match fs::rename(&marker, &aside) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        moved => moved.map_err(|error| refused("remove", &error))?,
    }
    let own = StopMarker::new(&aside, job).names_job().map_err(|error| refused("read", &error))?;
    if own {
        fs::rename(&aside, &marker).map_err(|error| refused("put back", &error))
    } else {
        removed(&aside)
    }
}

/// [`earlier_group_cleared`] for the one group record `record`: a git step's `<work>.pgid`, a tool restore's
/// `<work>.tools.pgid` or a package restore's `<work>.packages.pgid`.
fn earlier_record_cleared(record: &str) -> Result<(), NotLaidOut> {
    let (bytes, written) = match files::read_plain_dated(Path::new(record), files::RECORD_LIMIT) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(NotLaidOut::Refused(format!("cannot read {record}: {error}"))),
        Ok(read) => read,
    };
    if let Some(recorded) = recorded_group(&bytes)
        && signal_guard(recorded.group, own_group()).is_ok()
        && record_current(recorded, written) == Record::Current
    {
        return Err(NotLaidOut::Busy);
    }
    removed(record)
}

/// Removes the lock files a git step the box ended can leave where the work lock covers them, before the run's first
/// git step, as the Windows box sweeps them: the copied index's `<work>.index.lock`; each repo's tree's
/// `.git/index.lock`, `.git/HEAD.lock` and `.git/config.lock`; and in each repo's bare repository the run's own back
/// ref's `refs/gate-back/<key>.lock`, nothing else there touched. A folder on the way (the work folder included) that is
/// a link, not a folder or missing has none of its locks looked at; a link, a folder or anything but a file at a lock's
/// name refuses the run `layout`.
pub(crate) fn swept(laying: &Laying<'_>) -> Result<(), NotLaidOut> {
    if files::plain_folder(laying.parent) {
        lock_removed(Path::new(&format!("{}.index.lock", laying.work)))?;
    }
    let work = Path::new(laying.work);
    for repo in laying.repos() {
        let tree = Path::new(&repo.tree);
        let dot_git = tree.join(".git");
        if [work, tree, dot_git.as_path()].into_iter().all(files::plain_folder) {
            for lock in ["index.lock", "HEAD.lock", "config.lock"] {
                lock_removed(&dot_git.join(lock))?;
            }
        }
        let bare = Path::new(&repo.bare);
        let refs = bare.join("refs");
        let gate_back = refs.join("gate-back");
        if [bare, &refs, &gate_back].into_iter().all(files::plain_folder) {
            lock_removed(&gate_back.join(format!("{}.lock", laying.key)))?;
        }
    }
    Ok(())
}

/// Removes git's lock file `path`, a plain file; a missing one is fine. Else why not.
fn lock_removed(path: &Path) -> Result<(), NotLaidOut> {
    let shown = path.display();
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(NotLaidOut::Refused(format!("cannot open {shown}: {error}"))),
        Ok(metadata) if metadata.is_file() => fs::remove_file(path).map_err(|error| NotLaidOut::Refused(format!("cannot remove {shown}: {error}"))),
        Ok(metadata) if metadata.is_dir() => Err(NotLaidOut::Refused(format!("{shown} is a folder where git's lock file goes"))),
        Ok(_) => Err(NotLaidOut::Refused(format!("{shown} is a link or not a file where git's lock file goes"))),
    }
}

/// What [`layout_checked`] found for [`laid_out`].
pub(crate) struct Checked {
    /// For each repo of the run, the main one first, whether its tree is made anew.
    fresh: Vec<bool>,
    /// Whether the work folder was cleared for another layout ([`work_relaid`]), so the run's layout is recorded once
    /// its trees are laid out.
    relaid: bool,
}

/// Checks the work folder of `laying` before its layout, under the work lock: the interrupted-command record
/// `<work>.command` refused unless it is missing or a file itself, not followed, as the run could neither write nor
/// remove anything else there; the work folder failed unless it is missing or the box user's own folder
/// ([`files::unusable_folder`]); the work folder cleared when its layout record names another layout than the run's
/// ([`work_relaid`]); when the interrupted-command record is still there, the warm record `<work>.warm`, the tools
/// record `<work>.tools` and the packages record `<work>.packages` removed, so none trusts a tree a command was cut
/// short in, the checkout remaking the tree;
/// then for each repo's tree, a pair's tree itself refused unless it is missing or a folder itself, `.git`,
/// `.git/objects` and `.git/objects/info` refused unless each is missing or a folder itself, and `.git/config` and
/// `.git/HEAD` unless each is missing or a file itself, none followed, and each there the box user's own and writable by
/// no group or other ([`plain_or_missing`]); a tree with anything at `.git/commondir` refused; and, when a tree has no `.git/HEAD` or no
/// `.git/objects`, which [`laid_out`] makes anew, the warm record removed, and the ran record with whatever is at its
/// name ([`command::ran_removed`]). No git step runs.
pub(crate) fn layout_checked(laying: &Laying<'_>) -> Result<Checked, NotLaidOut> {
    let work = laying.work;
    let command = command_record(work);
    plain_or_missing(Path::new(&command), false)?;
    match files::unusable_folder(Path::new(work), false) {
        None => {}
        Some(FolderFlaw::Failed(line)) => return Err(NotLaidOut::Failed(Failed::line(line))),
        Some(FolderFlaw::Open { why, .. }) => return Err(NotLaidOut::Refused(why)),
    }
    let relaid = work_relaid(laying)?;
    if files::exists(Path::new(&command)) {
        for suffix in [".warm", ".tools", ".packages"] {
            removed(&format!("{work}{suffix}"))?;
        }
    }
    let fresh = laying
        .repos()
        .map(|repo| tree_checked(Path::new(&repo.tree), repo.name.is_some()))
        .collect::<Result<Vec<bool>, NotLaidOut>>()?;
    if fresh.contains(&true) {
        removed(&format!("{work}.warm"))?;
        ran_cleared(work)?;
    }
    Ok(Checked { fresh, relaid })
}

/// [`layout_checked`] for the tree `tree`, a pair's when `paired`: whether it is made anew. No git step runs, so the
/// preflight judges a tree by it before readying it.
pub(crate) fn tree_checked(tree: &Path, paired: bool) -> Result<bool, NotLaidOut> {
    // A pair's tree sits in the work folder; a run of one repo's is the work folder, checked before.
    if paired {
        plain_or_missing(tree, true)?;
    }
    let dot_git = tree.join(".git");
    let objects = dot_git.join("objects");
    let info = objects.join("info");
    for folder in [&dot_git, &objects, &info] {
        plain_or_missing(folder, true)?;
    }
    for file in [dot_git.join("config"), dot_git.join("HEAD")] {
        plain_or_missing(&file, false)?;
    }
    let commondir = dot_git.join("commondir");
    if files::exists(&commondir) {
        return Err(NotLaidOut::Refused(format!("{} names another repository's folders", commondir.display())));
    }
    Ok(!files::exists(&dot_git.join("HEAD")) || !files::exists(&objects))
}

/// Clears the work folder of `laying` when its layout record `<work>.layout` names another layout than the run's
/// ([`names_another_layout`]), a pair's first run having none, as the Windows box clears it: the warm record and the
/// ran record ([`command::ran_record`]) removed, so the folder is new again until a command starts in it;
/// the inputs record `<work>.inputs` removed, whether or not the work folder is there, so no record names copies the
/// clear takes away; the layout record saying [`LAYOUT_CHANGING`], so a clear cut short still finds another layout
/// and clears again; every child of the work folder removed as itself, a link never followed ([`work_cleared`]); then
/// the interrupted-command record removed, since what it guarded is gone. Whether the folder was cleared.
fn work_relaid(laying: &Laying<'_>) -> Result<bool, NotLaidOut> {
    let work = laying.work;
    if !names_another_layout(&layout_record(work), &laying.layout()) {
        return Ok(false);
    }
    removed(&format!("{work}.warm"))?;
    ran_cleared(work)?;
    removed(&format!("{work}.inputs"))?;
    layout_written(work, LAYOUT_CHANGING)?;
    if files::exists(Path::new(work)) {
        work_cleared(Path::new(work))?;
    }
    removed(&command_record(work))?;
    Ok(true)
}

/// Removes every child of the work folder `work`, each as itself, beneath the folder's own descriptor: the folder
/// reached beneath its judged root and `<root>/work`, a link at any of them never followed
/// ([`beneath::work_beneath_root`]), listed from that descriptor, and each child removed beneath it, a folder with all
/// it holds and a link never followed ([`beneath::Folder::remove_child_tree`]). Else why one could not be removed or the folder
/// not opened or listed, a link at `work` or an untrusted root included.
pub(super) fn work_cleared(work: &Path) -> Result<(), NotLaidOut> {
    let unlisted = |error: io::Error| NotLaidOut::Refused(format!("cannot list {}: {error}", work.display()));
    let folder = beneath::work_beneath_root(work).map_err(unlisted)?;
    for name in folder.entries().map_err(unlisted)? {
        folder
            .remove_child_tree(&name)
            .map_err(|error| NotLaidOut::Refused(format!("cannot remove {}: {error}", work.join(&name).display())))?;
    }
    Ok(())
}

/// Writes `layout` as the whole of the layout record of the work folder `work`, `<work>.layout`
/// ([`files::replace_plain`]); else why it could not be, refusing the run `layout`.
fn layout_written(work: &str, layout: &str) -> Result<(), NotLaidOut> {
    let record = format!("{work}.layout");
    files::replace_plain(Path::new(&record), layout.as_bytes()).map_err(|failure| NotLaidOut::Refused(format!("cannot write {record}: {failure}")))
}

/// Lays out the work folder of `laying`, its files checked as `checked` says ([`layout_checked`]): on a pair run every
/// repo's back ref deleted first ([`back_refs_cleared`]), so no repo keeps an earlier run's back commit whatever step
/// of this run fails after; then its trees laid out and its layout recorded ([`trees_laid_out`]).
pub(super) fn laid_out<S: LineSink>(laying: &Laying<'_>, git: &RunGit<'_, S>, checked: &Checked) -> Result<(), NotLaidOut> {
    if !laying.siblings.is_empty() {
        back_refs_cleared(git, laying)?;
    }
    trees_laid_out(laying, git, checked)
}

/// The layout of a run of one repo, and of a pair's once [`laid_out`] has cleared its back refs: each repo's tree laid
/// out ([`tree_laid_out`]); then, after a clear, the layout recorded, last, so a layout cut short leaves
/// [`LAYOUT_CHANGING`] and the next run clears again.
pub(crate) fn trees_laid_out(laying: &Laying<'_>, git: &impl Steps, checked: &Checked) -> Result<(), NotLaidOut> {
    for (repo, fresh) in laying.repos().zip(&checked.fresh) {
        tree_laid_out(git, repo, *fresh)?;
    }
    if checked.relaid {
        layout_written(laying.work, &laying.layout())?;
    }
    Ok(())
}

/// Lays out the tree of `repo`: a `fresh` tree made with `git init`; then its `origin`, its line-ending config and its
/// alternates file naming its own bare repository's objects, written whole ([`git::alternates_written`]). Each step and
/// its failure name the repo on a pair run, as the Windows box's layout steps do ([`for_repo`], [`failed_for`]).
fn tree_laid_out(git: &impl Steps, repo: &Repo<'_>, fresh: bool) -> Result<(), NotLaidOut> {
    let name = repo.name.as_deref();
    if fresh {
        let step = "git init";
        git.step(&for_repo(step, name), &["init", "-q", &repo.tree])
            .map_err(|failed| failed_for(failed, step, name))?;
    }
    let info = Path::new(&repo.tree).join(".git").join("objects").join("info");
    let tree = repo.git_tree();
    origin_set(git, &tree, &repo.bare)?;
    line_ends_set(git, &tree)?;
    git::alternates_written(&info, &repo.bare).map_err(|failure| {
        NotLaidOut::Refused(match failure {
            AlternatesFailure::Folder { path, error } => format!("cannot create {}: {error}", path.display()),
            AlternatesFailure::Write { path, failure } => format!("cannot write {}: {failure}", path.display()),
        })
    })
}

/// Removes the file `path`; a missing one is fine. Else why not, refusing the run `layout`.
fn removed(path: &str) -> Result<(), NotLaidOut> {
    files::remove_if_there(Path::new(path)).map_err(|error| NotLaidOut::Refused(format!("cannot remove {path}: {error}")))
}

/// Removes whatever is at the ran record of the work folder `work` as itself ([`command::ran_removed`]), a folder
/// there included; else why it could not be, refusing the run `layout`.
fn ran_cleared(work: &str) -> Result<(), NotLaidOut> {
    command::ran_removed(work).map_err(|error| NotLaidOut::Refused(format!("cannot remove {}: {error}", command::ran_record(work))))
}

/// Whether `path` is missing or, looked at without following a link, a folder itself (`folder`) or a file itself, the
/// box user's own and writable by no group or other.
fn plain_or_missing(path: &Path, folder: bool) -> Result<(), NotLaidOut> {
    let shown = path.display();
    let metadata = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(NotLaidOut::Refused(format!("cannot read {shown}: {error}"))),
        Ok(metadata) => metadata,
    };
    let euid = files::effective_uid();
    if folder && !metadata.is_dir() {
        Err(NotLaidOut::Refused(format!("{shown} is a link or not a folder")))
    } else if !folder && !metadata.is_file() {
        Err(NotLaidOut::Refused(format!("{shown} is a link or not a file")))
    } else {
        match owner_flaw(metadata.uid(), metadata.mode(), euid, WRITABLE_BY_OTHERS) {
            Some(OwnerFlaw::Owner) => Err(NotLaidOut::Refused(format!("{shown} is not owned by {}", files::user_name(euid)))),
            Some(OwnerFlaw::Open) => Err(NotLaidOut::Refused(format!("{shown} is writable by others"))),
            None => Ok(()),
        }
    }
}
