//! The fetch and the checkout of the snapshots, their LFS content's cover and checks, and the clear of a broken `.venv`.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use gate_inputs::OUTPUT_CAP;
use gate_inputs::lfs::{
    ATTRIBUTES_FILES, NO_STORAGE_CHECKOUT, Pointer, RECHECKOUT_OUTPUT, UNSENT_LISTING, UNSENT_STATUS, pointers_of, unsent_line, unsent_pointers,
};
use gate_wire::{Refusal, escaped};

use crate::beneath;
use crate::console::{GAT, LineSink, Output};
use crate::git::{Failed, GitClass, RunGit, Steps};
use crate::lfs::{NotCheckedOut, RunLfs, deleted_files, post_checked, small_file};
use crate::lines::{lfs_no_scratch, lfs_not_the_snapshots};
use crate::process::Ran;

use super::asked::{Repo, Request};
use super::brought_back::noted;
use super::readying::{Laying, Unready, lfs_let_go};
use super::{failure, refused};

/// The Python virtual environment folder uv makes at the top of a tree, the one name [`venvs_cleared`] looks at.
const VENV: &str = ".venv";

/// Removes the broken `.venv` at the top of each tree of the run ([`venv_cleared`]), so the command's `uv` makes it
/// anew, and says `gate: remote cleared a broken .venv in <tree>` for each, the tree `.` on a run of one repo and the
/// repo's name on a pair run; a look, a git listing or a removal that fails is said, and the run goes on either way.
pub(super) fn venvs_cleared<S: LineSink>(request: &Request<'_>, git: &RunGit<'_, S>, output: &Output<S>) {
    for repo in request.repos() {
        let tree = repo.name.as_deref().unwrap_or(".");
        let cleared = tree_held(request.work, repo)
            .map_err(|error| error.to_string())
            .and_then(|held| venv_cleared(&held, || venv_tracked(git, repo)));
        let line = match cleared {
            Ok(false) => continue,
            Ok(true) => format!("gate: remote cleared a broken .venv in {tree}"),
            Err(error) => format!("gate: remote could not clear the broken .venv in {tree}: {error}"),
        };
        noted(output, GAT, &line);
    }
}

/// Whether git tracks any file under the `.venv` of the tree of `repo` (`git ls-files -- .venv` lists one); else why
/// the listing failed.
fn venv_tracked<S: LineSink>(git: &RunGit<'_, S>, repo: &Repo<'_>) -> Result<bool, String> {
    git.tree_step(
        &repo.step("venv listing"),
        &repo.git_tree().args(&["ls-files", "--", VENV]),
        GitClass::Short,
    )
    .map(|listed| !listed.is_empty())
    .map_err(|failed| failed.lines.join("; "))
}

/// The tree of `repo` in the work folder `work`, held by its descriptor: the work folder itself, reached beneath its
/// judged root ([`beneath::work_beneath_root`]), on a run of one repo, its folder `<name>` in it on a pair run, no link
/// at any of them followed.
fn tree_held(work: &str, repo: &Repo<'_>) -> io::Result<beneath::Folder> {
    let work = beneath::work_beneath_root(Path::new(work))?;
    match &repo.name {
        None => Ok(work),
        Some(name) => work.open_child(OsStr::new(name)),
    }
}

/// Removes the `.venv` folder at the top of the held tree `tree` when it is broken ([`venv_broken`]) and git tracks no
/// file under it (`tracked`, asked only then), with everything in it ([`beneath::Folder::remove_child_tree`]). A
/// `.venv` that is a link, or anything but a folder, is left alone and never followed. Whether it was removed; else
/// why the look, the listing or the removal failed.
fn venv_cleared(tree: &beneath::Folder, tracked: impl FnOnce() -> Result<bool, String>) -> Result<bool, String> {
    if !venv_broken(tree).map_err(|error| error.to_string())? || tracked()? {
        return Ok(false);
    }
    tree.remove_child_tree(OsStr::new(VENV)).map_err(|error| error.to_string())?;
    Ok(true)
}

/// Whether the held tree `tree` holds a broken `.venv`: a folder itself, opened beneath it with no link followed, with
/// no `pyvenv.cfg` in it or no `bin/python` nor `bin/python3` ([`venv_whole`]).
fn venv_broken(tree: &beneath::Folder) -> io::Result<bool> {
    let name = OsStr::new(VENV);
    match tree.stat_child(name) {
        Ok(stat) if stat.st_mode & libc::S_IFMT == libc::S_IFDIR => Ok(!venv_whole(&tree.open_child(name)?)?),
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether the held `.venv` folder `venv` holds its `pyvenv.cfg` and its interpreter, `bin/python` or `bin/python3`,
/// each looked at as itself ([`holds_entry`]): an interpreter that is a link, as a venv's usually is, counts, never
/// followed; `bin` only when it is a folder itself.
fn venv_whole(venv: &beneath::Folder) -> io::Result<bool> {
    if !holds_entry(venv, "pyvenv.cfg")? {
        return Ok(false);
    }
    let bin = match venv.stat_child(OsStr::new("bin")) {
        Ok(stat) if stat.st_mode & libc::S_IFMT == libc::S_IFDIR => venv.open_child(OsStr::new("bin"))?,
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(holds_entry(&bin, "python")? || holds_entry(&bin, "python3")?)
}

/// Whether the held folder `folder` holds `name` as anything but a folder, a link included, looked at as itself.
fn holds_entry(folder: &beneath::Folder, name: &str) -> io::Result<bool> {
    match folder.stat_child(OsStr::new(name)) {
        Ok(stat) => Ok(stat.st_mode & libc::S_IFMT != libc::S_IFDIR),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The run's checkout ([`checked_out`]) as [`locked`](super::readying::locked) takes it: its LFS state; else how the run ends, its lines said: a
/// git step's failure, or the run refused `lfs` with the Windows box's line, its content not the snapshot's
/// ([`lfs_not_the_snapshots`]) or its scratch folder not made ([`lfs_no_scratch`]).
pub(super) fn checked_out_said<S: LineSink>(request: &Request<'_>, git: &RunGit<'_, S>, output: &Output<S>) -> Result<RunLfs, Unready> {
    checked_out(request, git, output).map_err(|not| match not {
        NotCheckedOut::Failed(failed) => Unready::Ended(failure(output, &failed)),
        NotCheckedOut::Refused(why) => {
            refused(output, request, Refusal::Lfs, &lfs_not_the_snapshots(request.key, &why));
            Unready::Refused
        }
        NotCheckedOut::NoScratch(why) => {
            refused(output, request, Refusal::Lfs, &lfs_no_scratch(&why));
            Unready::Refused
        }
    })
}

/// Each repo of `request`'s snapshot fetched ([`repo_fetched`]), its LFS content covered ([`lfs_covered`]) and checked
/// out ([`repo_checked_out`]), one repo after another, the main one first, so the stores' locks are taken in repo order;
/// then, on a run of one repo, the earlier run's back ref deleted ([`back_ref_cleared`]). A pair run deleted every
/// repo's as it laid the work folder out ([`laid_out`](super::layout::laid_out)). The run's LFS state, held; on a failure it is let go, each
/// scratch folder removed.
fn checked_out<S: LineSink>(request: &Request<'_>, git: &RunGit<'_, S>, output: &Output<S>) -> Result<RunLfs, NotCheckedOut> {
    let mut lfs = RunLfs::without_content();
    if let Err(not) = repos_checked_out(request, git, &mut lfs, output) {
        // As the Windows box's checkout closes its LFS state on a failure: a removal that fails is said.
        lfs_let_go(&mut lfs, output);
        return Err(not);
    }
    Ok(lfs)
}

/// [`checked_out`]'s steps, the run's LFS state `lfs` filled as each repo is covered.
fn repos_checked_out<S: LineSink>(request: &Request<'_>, git: &RunGit<'_, S>, lfs: &mut RunLfs, output: &Output<S>) -> Result<(), NotCheckedOut> {
    for repo in request.repos() {
        repo_fetched(git, request.key, repo)?;
        lfs_covered(request, repo, git, lfs, output)?;
        repo_checked_out(git, repo, lfs, output)?;
    }
    if request.siblings.is_empty() {
        back_ref_cleared(git, request.key, &request.main)?;
    }
    Ok(())
}

/// The LFS content of `repo`'s fetched snapshot added to the run's LFS state `lfs`, when the repo carries an LFS digest
/// ([`Repo::lfs_digest`]), as the Windows box's `lfs_covered` adds it: its pointers listed from the snapshot itself
/// before any checkout, as the PC lists them ([`pointers_of`]), each git call a `lfs listing` step fed its input
/// ([`RunGit::fed`]); the listing checked against the digest and the repo's store ([`RunLfs::covered`]), its lock taken
/// shared; then the repo's scratch folder made ([`RunLfs::with_scratch`]), each line of its stages' sweep noted. A repo
/// with no digest lists nothing; it has a scratch folder when its snapshot names the filter ([`snapshot_names_lfs`],
/// [`RunLfs::declared`]). Else the git step's failure, or why the run is refused `lfs`: the
/// repo's content, a pair repo's name before it, or a scratch folder that cannot be made.
fn lfs_covered<S: LineSink>(
    request: &Request<'_>,
    repo: &Repo<'_>,
    git: &RunGit<'_, S>,
    lfs: &mut RunLfs,
    output: &Output<S>,
) -> Result<(), NotCheckedOut> {
    match repo.lfs_digest {
        Some(digest) => lfs_listed_covered(request, repo, git, lfs, digest)?,
        // As the Windows box's `lfs_scratch`: a repo with no digest whose snapshot names the filter gets a scratch.
        None if snapshot_names_lfs(git, repo)? => lfs.declared(&repo.tree),
        None => return Ok(()),
    }
    lfs.with_scratch(&request.root, (request.key, request.nonce), &mut |line| noted(output, GAT, line))
        .map_err(NotCheckedOut::NoScratch)
}

/// The LFS content of `repo`, which sent the LFS digest `digest`, listed from its snapshot ([`pointers_of`]) and
/// covered into `lfs` ([`RunLfs::covered`]); else the listing's failure, or the refusal, a pair repo's name before it.
fn lfs_listed_covered<S: LineSink>(
    request: &Request<'_>,
    repo: &Repo<'_>,
    git: &RunGit<'_, S>,
    lfs: &mut RunLfs,
    digest: &str,
) -> Result<(), NotCheckedOut> {
    let (tree, step) = (repo.git_tree(), repo.step("lfs listing"));
    let listed = pointers_of(
        repo.snapshot,
        &mut |args, feed, cap| git.fed(&step, &tree.args(args), (feed, cap), GitClass::Short),
        |why| Failed::line(format!("gate: remote lfs listing failed: {why}")),
    )?;
    // Each repo of a pair has a tree of its own.
    let sibling = repo.tree != request.main.tree;
    lfs.covered(&request.root, (&repo.tree, &repo.bare), (digest, sibling), &listed)
        .map_err(|why| {
            NotCheckedOut::Refused(match &repo.name {
                Some(name) => format!("{name}: {why}"),
                None => why,
            })
        })
}

/// Whether a `.gitattributes` file of `repo`'s snapshot, at any depth and whatever the case of its name, holds the
/// text `filter=lfs` (`git grep`), as the Windows box's `lfs_scratch` asks it of a repo with no LFS digest; a comment
/// naming it counts, which costs only a scratch folder. Else the step's failure, its line ending in the first line
/// git said.
fn snapshot_names_lfs<S: LineSink>(git: &RunGit<'_, S>, repo: &Repo<'_>) -> Result<bool, Failed> {
    let step = repo.step("lfs listing");
    let words = ["grep", "-q", "-F", "-e", "filter=lfs", repo.snapshot, "--", ATTRIBUTES_FILES];
    let ran = git.quiet(&step, &repo.git_tree().args(&words), GitClass::Short)?;
    match ran.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let mut failed = git.failed(&step, &ran);
            let said = String::from_utf8_lossy(&ran.stderr);
            if let (Some(line), Some(first)) = (failed.lines.first_mut(), said.lines().find(|line| !line.trim().is_empty())) {
                *line = format!("{line}: {}", escaped(first));
            }
            Err(failed)
        }
    }
}

/// The fetched snapshot of `repo` checked out by its commit over whatever the last run left, every step pinned to the
/// repo's LFS scratch folder when it has one, else to the storage below the lock ([`RunGit::storing_in`]); each LFS
/// file then checked ([`lfs_post_check`]), untracked files removed, ignored ones (build output) kept, and, for a repo
/// with a scratch folder, no pointer whose content the run did not send left ([`unsent_check`]): the checkout of one
/// with no covered pointers has git-lfs skip ([`RunLfs::skip_pins`]). The commit, never the ref's tip, is what is
/// checked out, so a later push of the key changes nothing this run runs. A checkout that fails says why as the Windows box says it
/// ([`checkout_failed`]). Each step is named for the repo on a pair run ([`Repo::step`]).
fn repo_checked_out<S: LineSink>(git: &RunGit<'_, S>, repo: &Repo<'_>, lfs: &RunLfs, output: &Output<S>) -> Result<(), NotCheckedOut> {
    let storage = lfs.storage_of(&repo.tree);
    let git = git.storing_in(storage);
    let tree = repo.git_tree();
    let step = repo.step("checkout");
    let words = [lfs.skip_pins(&repo.tree), &["checkout", "-q", "--force", "--detach", repo.snapshot]].concat();
    let ran = git.tree_ran(&step, &tree.args(&words), GitClass::Long)?;
    if !ran.status.success() {
        return Err(checkout_failed(&git, (repo, storage.is_some()), (&step, &ran), output).into());
    }
    lfs_post_check(&git, repo, lfs)?;
    git.tree_step(&repo.step("clean"), &tree.args(&["clean", "-fdq"]), GitClass::Long)?;
    if storage.is_some() {
        unsent_check(&git, repo, lfs.pointers_in(&repo.tree))?;
    }
    Ok(())
}

/// The files of `repo`'s tree under the LFS filter checked once its checkout is done and its untracked files are
/// cleaned, as the Windows box's `unsent_check` checks them: listed in the tree itself ([`UNSENT_LISTING`]), those still
/// a pointer, the `covered` ones left out ([`unsent_pointers`]), are deleted, so no pointer text is left as content, and
/// fail the checkout with their line ([`unsent_line`]) and git's status for a failed one. A covered repo is checked too:
/// a skipped checkout that was cut off leaves pointer text no later checkout writes again. Else the listing's failure,
/// or the checkout's when a pointer cannot be deleted.
fn unsent_check<S: LineSink>(git: &RunGit<'_, S>, repo: &Repo<'_>, covered: &[Pointer]) -> Result<(), Failed> {
    let (tree, step, listing) = (repo.git_tree(), repo.step("checkout"), repo.step("lfs pointer listing"));
    // git reads the attributes files from the folder it runs in.
    let words = [&["-C", repo.tree.as_str()][..], &UNSENT_LISTING].concat();
    let listed = git.fed(&listing, &tree.args(&words), (None, OUTPUT_CAP), GitClass::Short)?;
    let unsent = unsent_pointers(&listed, covered, |path| small_file(&repo.tree, path))
        .map_err(|why| Failed::line(format!("gate: remote {listing} failed: {why}")))?;
    let Some(line) = unsent_line(&step, &unsent) else {
        return Ok(());
    };
    let deleted = deleted_files(&repo.tree, &unsent.iter().collect::<Vec<_>>());
    Err(Failed {
        lines: vec![deleted.map_or_else(|why| format!("gate: remote {step} failed: {why}"), |()| line)],
        status: UNSENT_STATUS,
    })
}

/// The failure of `repo`'s checkout `step`, which `ran` to a non-zero exit, as the Windows box's `checkout_failed`
/// says it: on a repo with no scratch folder whose attributes name the LFS filter ([`names_lfs`]), the line saying a
/// file under it was found that the snapshot does not declare ([`NO_STORAGE_CHECKOUT`]), with git's status, once the
/// tree's untracked files are cleaned (`clean -fdq`); a clean that fails is noted and leaves that line as it is, and a
/// client gone during it is the failure the run ends on. Else git's own ([`Steps::failed`]).
fn checkout_failed<S: LineSink>(git: &RunGit<'_, S>, (repo, scratch): (&Repo<'_>, bool), (step, ran): (&str, &Ran), output: &Output<S>) -> Failed {
    let failed = git.failed(step, ran);
    if scratch {
        return failed;
    }
    match names_lfs(git, repo, output) {
        Ok(true) => {}
        Ok(false) => return failed,
        Err(gone) => return gone,
    }
    if let Err(unclean) = git.tree_step(&repo.step("clean"), &repo.git_tree().args(&["clean", "-fdq"]), GitClass::Long) {
        if output.client_gone() {
            return unclean;
        }
        for line in &unclean.lines {
            noted(output, GAT, line);
        }
    }
    Failed {
        lines: vec![format!("gate: remote {step} failed: {NO_STORAGE_CHECKOUT}")],
        status: failed.status,
    }
}

/// Whether a `.gitattributes` file of `repo`, at any depth and whatever the case of its name, holds the text
/// `filter=lfs` (`git grep`) in its tree, tracked or untracked, as the Windows box's `names_lfs_in_tree` searches it.
/// The snapshot is not searched: a repo whose snapshot names the filter has a scratch folder ([`lfs_covered`]), so
/// only attributes the snapshot does not hold get here. A `git grep` that cannot run notes why, as the Windows box
/// says it, and answers no, so the caller keeps git's own failure; a client gone during it is the failure itself.
pub(crate) fn names_lfs<S: LineSink>(git: &RunGit<'_, S>, repo: &Repo<'_>, output: &Output<S>) -> Result<bool, Failed> {
    let step = repo.step("grep");
    let words = ["grep", "-q", "-F", "-e", "filter=lfs", "--untracked", "--", ATTRIBUTES_FILES];
    match git.quiet(&step, &repo.git_tree().args(&words), GitClass::Short) {
        Ok(ran) => Ok(ran.status.success()),
        // A client gone during it is the failure the run ends on, as on the Windows box.
        Err(failed) if output.client_gone() => Err(failed),
        Err(failed) => {
            for line in &failed.lines {
                let why = line.strip_prefix("gate: remote ").unwrap_or(line);
                noted(output, GAT, &format!("gate: remote leftover-LFS check could not run: {why}"));
            }
            Ok(false)
        }
    }
}

/// Every LFS pointer's path in `repo`'s tree checked after its checkout ([`post_checked`]): the wrong ones checked out
/// again once, by the Windows box's `lfs checkout` step, `git checkout` of those paths fed on its standard input with
/// the repo's pins ([`RunGit::tree_fed`]), and checked again. Nothing for a repo with no LFS content.
pub(super) fn lfs_post_check<S: LineSink>(git: &RunGit<'_, S>, repo: &Repo<'_>, lfs: &RunLfs) -> Result<(), NotCheckedOut> {
    let (tree, step) = (repo.git_tree(), repo.step("lfs checkout"));
    post_checked(&repo.tree, lfs.pointers_in(&repo.tree), |feed| {
        let words = [
            "--literal-pathspecs",
            "checkout",
            "-q",
            "--force",
            repo.snapshot,
            "--pathspec-from-file=-",
            "--pathspec-file-nul",
        ];
        git.tree_fed(&step, &tree.args(&words), (Some(feed), RECHECKOUT_OUTPUT), GitClass::Long)
            .map(drop)
    })
}

/// The snapshot of `repo` fetched from its bare repository at `refs/gate/<key>` and its commit found. Each step is
/// named for the repo on a pair run ([`Repo::step`]). A repo with a default branch has `refs/gate-base/<key>` fetched
/// in the same call as `refs/remotes/origin/<base>`, so the tree's `origin/<base>` names the PC's.
fn repo_fetched<S: LineSink>(git: &RunGit<'_, S>, key: &str, repo: &Repo<'_>) -> Result<(), Failed> {
    let tree = repo.git_tree();
    let refname = format!("refs/gate/{key}");
    let base = repo.base.map(|name| format!("+refs/gate-base/{key}:refs/remotes/origin/{name}"));
    let mut fetch = vec![
        "fetch",
        "-q",
        "--no-recurse-submodules",
        "--upload-pack=git-upload-pack",
        &repo.bare,
        &refname,
    ];
    fetch.extend(base.as_deref());
    git.step_as(&repo.step("fetch"), &tree.args(&fetch), GitClass::Long)?;
    let commit = format!("{}^{{commit}}", repo.snapshot);
    if !git
        .quiet(&repo.step("cat-file"), &tree.args(&["cat-file", "-e", &commit]), GitClass::Short)?
        .status
        .success()
    {
        return Err(Failed::line(missing_snapshot(repo)));
    }
    Ok(())
}

/// The line of a snapshot of `repo` its repository lacks after the fetch, as the Windows box says it.
fn missing_snapshot(repo: &Repo<'_>) -> String {
    let sha = repo.snapshot;
    match &repo.name {
        None => format!("gate: remote snapshot {sha} is not in the work folder's repository after the fetch"),
        Some(name) => format!("gate: remote snapshot {sha} is not in the repository of {name} after the fetch"),
    }
}

/// Deletes every repo's `refs/gate-back/<key>` in its bare repository ([`back_ref_cleared`]), the main one first.
pub(super) fn back_refs_cleared<S: LineSink>(git: &RunGit<'_, S>, laying: &Laying<'_>) -> Result<(), Failed> {
    laying.repos().try_for_each(|repo| back_ref_cleared(git, laying.key, repo))
}

/// Deletes `refs/gate-back/<key>` in the bare repository of `repo`, an earlier run's back commit, so the client finds
/// none to fetch after a run that makes none.
pub(crate) fn back_ref_cleared<S: LineSink>(git: &RunGit<'_, S>, key: &str, repo: &Repo<'_>) -> Result<(), Failed> {
    let bare = format!("--git-dir={}", repo.bare);
    let back = format!("refs/gate-back/{key}");
    git.bare_step(&repo.step("back ref reset"), &[&bare, "update-ref", "-d", &back], GitClass::Short)
}
