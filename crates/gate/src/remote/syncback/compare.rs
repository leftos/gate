//! A back commit's paths compared with the worktree's own changes, and what stands in the way of each write.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use gate_router::escaped;
use gate_wire::ordinal_upper;

use super::fetched::Back;
use super::{BackChange, Worktree, changed_names, escaped_end, git_call, line, see_diff};
use crate::remote::client::{Attempt, End};
use crate::remote::snapshot;

/// The first path a refusal names and how many more there are: the paths of the remote changes that meet the
/// worktree's own, or when none does the changed `.gitattributes` files, in their own order.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Overlap {
    pub(super) first: String,
    pub(super) more: usize,
}

/// The paths of `remote` that meet a path of `local` — equal without regard to letter case, or one a folder above
/// the other, also without regard to case — in `remote`'s order; when none does, the `.gitattributes` files of
/// `local`, in `local`'s order. A path's folder is only a prefix up to a `/`.
pub(super) fn overlap(remote: &[String], local: &[String]) -> Option<Overlap> {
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
pub(super) struct Changed {
    pub(super) local: usize,
    pub(super) folder: PathBuf,
    pub(super) refused: Option<String>,
}

/// Checks the worktree against its snapshot and against the back commit `back`: the paths that differ are compared
/// with the back commit's own paths by [`overlap`]; when they meet none, every path the back commit writes must
/// have a free way in the worktree ([`way_blocked`]). The tree `git add -A` would write for the worktree now is the
/// snapshot's tree at once, with no local path listing; the back commit's paths, `changes`, are the ones
/// [`never_written`](super::never_written) listed.
pub(super) fn changed(attempt: &Attempt<'_, '_>, worktree: &Worktree<'_>, back: &Back<'_>, changes: &[BackChange]) -> Result<Changed, End> {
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

/// The names in the NUL-separated list `listed`, as `git diff-tree -z --name-only` writes them.
fn split_names(listed: &str) -> Vec<String> {
    listed.split('\0').filter(|name| !name.is_empty()).map(str::to_owned).collect()
}

/// The line said for a back commit the worktree changed under at `overlap`'s first path, naming it and how many more
/// there are, so the changes can be read with `git diff`.
pub(super) fn not_applied_line(snapshot: &str, back: &str, overlap: &Overlap) -> String {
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
pub(super) fn in_the_way_line(path: &str, snapshot: &str, back: &str) -> String {
    format!(
        "gate: remote changes not applied: {} is in the way here; {}",
        escaped(path),
        see_diff(snapshot, back)
    )
}
