//! `gate remote move --finish`: takes out of `remote.json` the entries a repo's own routing declaration replaces
//! ([`gate_router::remove_repo_lists`]), once every live worktree of the repo reads a file that has each key
//! `remote.json` has a value for, a worktree's own file in its `HEAD` too, so a worktree cut from it has the keys. It
//! compares which keys a file has, not their values.

use std::path::Path;
use std::time::Duration;

use gate_router::routing_file::{DeclaredLists, ROUTING_NAME, read_lists};
use gate_router::{Config, HeldKey, escaped, remote_keys, remove_repo_lists};
use jiff::Timestamp;

use crate::console::Console;
use crate::prune_cmd::worktree_list;
use crate::remote::git::{self, Git, GitError};
use crate::remote_cmd::{refusal_line, replace_read};
use crate::route;

/// The line of a dry run.
const DRY_RUN: &str = "remote: dry run; nothing written";
/// The bound of one git call.
const GIT_BOUND: Duration = Duration::from_secs(30);

/// A finish asked for in a worktree of the repo.
pub(crate) struct Finishing<'a> {
    /// The worktree's root.
    pub root: &'a Path,
    /// The repo's name as its checkout gives it.
    pub repo: &'a str,
    pub config: &'a Config,
    /// Where `remote.json` is.
    pub path: &'a Path,
    /// The text of `remote.json` as read.
    pub text: &'a str,
}

/// Takes the repo's entries out, or says what would go when `dry_run`; else the lines to refuse with.
pub(crate) fn finish(asked: &Finishing<'_>, dry_run: bool, console: &mut Console) -> Result<(), Vec<String>> {
    let keys = remote_keys(asked.text, asked.repo).map_err(|why| vec![format!("remote: refused: {why}; nothing written")])?;
    if keys.is_empty() {
        console.out(&format!(
            "remote: nothing to take out: remote.json has nothing of {} that its own file may hold",
            escaped(asked.repo)
        ));
        return Ok(());
    }
    asked.consented(&keys).map_err(|line| vec![line])?;
    asked.every_worktree_has(&keys)?;
    let edited = remove_repo_lists(asked.text, asked.repo).map_err(|refusal| vec![refusal_line(&refusal, asked.path)])?;
    let written = if dry_run {
        vec![DRY_RUN.to_owned()]
    } else {
        let reread = |path: &Path| std::fs::read(path);
        replace_read(asked.path, (asked.text.as_bytes(), &edited.text), None, reread, Timestamp::now()).map_err(|line| vec![line])?
    };
    for line in edited.lines.iter().chain(&written) {
        console.out(line);
    }
    Ok(())
}

impl Finishing<'_> {
    /// Refuses when `repoRouting` does not let the repo's own file declare the kind of one of `keys`.
    fn consented(&self, keys: &[HeldKey]) -> Result<(), String> {
        let kinds = self
            .config
            .repo_kinds(self.repo)
            .map_err(|why| format!("remote: refused: {}; nothing written", escaped(why)))?;
        let mut refused: Vec<&str> = keys.iter().filter(|key| !*kinds.get(key.kind)).map(|key| key.kind.name()).collect();
        refused.dedup();
        if refused.is_empty() {
            return Ok(());
        }
        let repo = escaped(self.repo);
        Err(format!(
            "remote: remote.json does not let {repo}'s own file declare {}; run gate remote move {repo} first; nothing written",
            refused.join(", ")
        ))
    }

    /// Refuses, naming each, when a live worktree of the repo lacks one of `keys`.
    fn every_worktree_has(&self, keys: &[HeldKey]) -> Result<(), Vec<String>> {
        let refused = |why: String| vec![format!("remote: {why}; nothing written")];
        let git = Git::find(self.root).map_err(refused)?;
        let roots = self.live_worktrees(&git).map_err(refused)?;
        let mut lines: Vec<String> = roots.iter().filter_map(|root| self.lacking(&git, root, keys)).collect();
        if lines.is_empty() {
            return Ok(());
        }
        lines.push(format!(
            "remote: {} of {} worktrees of {} still need remote.json's lists; nothing written",
            lines.len(),
            roots.len(),
            escaped(self.repo)
        ));
        Err(lines)
    }

    /// The roots of the repo's worktrees, in git's order, but the bare one and those git calls prunable.
    fn live_worktrees(&self, git: &Git) -> Result<Vec<String>, String> {
        let common =
            route::common_folder_of(self.root).ok_or_else(|| format!("cannot find the git folder of {}", escaped(&self.root.to_string_lossy())))?;
        let porcelain = worktree_list(&common.to_string_lossy(), git)?;
        Ok(live_roots(&porcelain))
    }

    /// The line naming what the worktree at `root` lacks of `keys`, read as a run there reads it and then, for a file of
    /// its own, as its `HEAD` has it; `None` when nothing.
    fn lacking(&self, git: &Git, root: &str, keys: &[HeldKey]) -> Option<String> {
        let (read, source) = route::read_declaration(Path::new(root), self.repo, Some(self.config), ROUTING_NAME);
        let lists = read.and_then(|bytes| bytes.map_or_else(|| Ok(DeclaredLists::default()), |bytes| read_lists(&bytes)));
        let shown = escaped(root);
        let lists = match lists {
            Ok(lists) => lists,
            Err(problem) => return Some(format!("remote: {shown}: {}", escaped(&problem))),
        };
        if let Some(lacked) = lacked(&lists, keys) {
            return Some(format!("remote: {shown} lacks {lacked}"));
        }
        // A declarations folder's copy is committed nowhere.
        if !matches!(source.origin, route::Origin::Repo) {
            return None;
        }
        uncommitted(git, Path::new(root), keys).map(|why| format!("remote: {shown}{why}"))
    }
}

/// What the file committed in the `HEAD` of the worktree at `root` lacks of `keys`, as the end of that worktree's line;
/// `None` when nothing.
fn uncommitted(git: &Git, root: &Path, keys: &[HeldKey]) -> Option<String> {
    let lists = match committed(git, root) {
        Ok(bytes) => bytes.map_or_else(|| Ok(DeclaredLists::default()), |bytes| read_lists(&bytes)),
        Err(why) => return Some(format!(": {why}")),
    };
    match lists {
        Ok(lists) => lacked(&lists, keys).map(|lacked| format!(" has not committed {lacked} in .gate/{ROUTING_NAME}")),
        Err(problem) => Some(format!(": the committed .gate/{ROUTING_NAME} has a problem: {}", escaped(&problem))),
    }
}

/// The bytes of the declaration in the `HEAD` of the worktree at `root`; `None` when `HEAD` has no such file or is unborn;
/// else why git did not say. `ls-tree` is asked first, as `cat-file`'s status does not tell a missing path from a failure.
fn committed(git: &Git, root: &Path) -> Result<Option<Vec<u8>>, String> {
    let path = format!(".gate/{ROUTING_NAME}");
    let listed = match git_in(git, root, &["ls-tree", "HEAD", "--", &path]) {
        Ok(listed) => listed,
        // `rev-parse --verify -q` ends with 1 for an unborn `HEAD` alone.
        Err(_) if git_in(git, root, &["rev-parse", "--verify", "-q", "HEAD"]).is_err_and(|born| born.code == Some(1)) => return Ok(None),
        Err(fault) => return Err(fault.why),
    };
    if listed.is_empty() {
        return Ok(None);
    }
    let blob = format!("HEAD:{path}");
    git_in(git, root, &["cat-file", "blob", &blob]).map(Some).map_err(|fault| fault.why)
}

/// A git call that did not pass: its exit code when it ran to an end, and why, escaped.
struct Fault {
    code: Option<i32>,
    why: String,
}

/// What `git` said on stdout, run in `root` with `args`.
fn git_in(git: &Git, root: &Path, args: &[&str]) -> Result<Vec<u8>, Fault> {
    let unended = |why: String| Fault { code: None, why };
    match git.status_within(&git::Call::plain(root, args, GIT_BOUND), git::OUTPUT_CAP) {
        Ok((status, stdout, _)) if status.success() => Ok(stdout),
        Ok((status, _, stderr)) => {
            let stderr = String::from_utf8_lossy(&stderr);
            let said = stderr.lines().map(str::trim).rfind(|line| !line.is_empty());
            let why = said.map_or_else(|| format!("git ended with {status}"), escaped);
            Err(Fault { code: status.code(), why })
        }
        Err(GitError::Interrupted) => Err(unended("git was interrupted".to_owned())),
        Err(GitError::Failed(why) | GitError::OverCap(why)) => Err(unended(escaped(&why))),
    }
}

/// The names of the `keys` the file that declares `lists` does not have, joined; `None` when it has each.
fn lacked(lists: &DeclaredLists, keys: &[HeldKey]) -> Option<String> {
    let lacked: Vec<&str> = keys.iter().filter(|key| !has(lists, **key)).map(|key| key.name()).collect();
    (!lacked.is_empty()).then(|| lacked.join(", "))
}

/// Whether the file that declares `lists` has `key`.
fn has(lists: &DeclaredLists, key: HeldKey) -> bool {
    key.os.map_or_else(|| lists.has(key.kind), |os| lists.patterns.of(os).is_some())
}

/// The roots `git worktree list --porcelain` names in `porcelain`, spelled with `\`, but the bare and the prunable ones.
fn live_roots(porcelain: &str) -> Vec<String> {
    let mut roots = Vec::new();
    let mut root = None;
    for line in porcelain.lines().chain([""]) {
        if let Some(path) = line.strip_prefix("worktree ") {
            root = Some(path.replace('/', r"\"));
        } else if line == "bare" || line == "prunable" || line.starts_with("prunable ") {
            root = None;
        } else if line.is_empty() {
            roots.extend(root.take());
        }
    }
    roots
}
