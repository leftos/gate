//! The case worktree and the builder's repository: writing files, git, snapshots and refs.

use std::path::Path;
use std::process::{Command, Stdio};

use std::fs;

use super::client::GIT_HANG_GUARDS;
use crate::git_repo::git_program;
use crate::support::{Case, GIT_REDIRECTS, heavy_words};

pub(crate) const HOST: &str = "builder";
/// How a run of the seam says its commits: `gate: remote snapshot <commit> bridge <commit or none>`.
pub(super) const SAID: &str = "gate: remote snapshot ";

pub(super) const REMOTE_WAITING: &str = "gate: waiting for a remote slot on builder (1 busy)";

/// The words of a routed run logging to `log` that stops after its snapshot, `extra` before `--`.
pub(super) fn snapshot_words<'a>(log: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut before = vec!["--test-remote-snapshot"];
    before.extend(GIT_HANG_GUARDS);
    before.extend(extra);
    heavy_words(log, &before, &[r".\tool.exe", "out", "hi"])
}

/// Writes `text` to the case folder's file `name`, making its folder.
pub(crate) fn write(case: &Case, name: &str, text: &str) {
    let path = case.folder().join(name);
    fs::create_dir_all(path.parent().expect("a worktree file has a folder")).expect("the file's folder can be made");
    fs::write(path, text).expect("a worktree file can be written");
}

/// What git with `args` printed on stdout in the case folder, its trailing line end cut, with `env` set; fails the
/// case when git fails.
pub(super) fn git_out(case: &Case, env: &[(&str, &Path)], args: &[&str]) -> String {
    let mut command = Command::new(git_program());
    for name in GIT_REDIRECTS {
        command.env_remove(name);
    }
    crate::support::git_home_for(&mut command);
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command
        .args(args)
        .current_dir(case.folder())
        .stdin(Stdio::null())
        .output()
        .expect("git starts");
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).expect("git's output is UTF-8").trim_end().to_owned()
}

pub(super) fn is_sha(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
