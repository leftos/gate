//! `gate remote move --finish` in the case's own worktrees: the entries it takes out of the case's `remote.json` once
//! every live worktree has the repo's routing declaration, and where it refuses.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::routing::{declarations_holding, name_declarations, repo};
use crate::support::{Case, Outcome, git, git_init, names, write_remote_json};

/// A case with a git repo of its own, one empty commit in it, that its `remote.json` has lists of beside another repo's:
/// the case, the repo's name and the path of `remote.json`.
fn listed_case(name: &str) -> (Case, String, PathBuf) {
    let case = Case::new(name);
    git_init(&case);
    git(&case, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let repo = repo(&case);
    let routing = json!({
        "host": "builder@example",
        "repos": { &repo: ["cargo test*", "cargo build*"], "other": ["x*"] },
        "outputs": { &repo: ["target/**"], "other": [] },
        "sendBuild": ["other", &repo],
        "repoRouting": { "other": ["inputs"] },
    });
    let path = write_remote_json(&case, &routing.to_string());
    (case, repo, path)
}

/// Moves the case's lists into its file and commits the file.
fn moved(case: &Case, repo: &str) {
    let outcome = case.run(&["remote", "move", repo]);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    git(case, &["add", ".gate"]);
    git(case, &["commit", "-q", "-m", "declare routing"]);
}

/// A new worktree of the case's repo at the commit `at`, in a folder `name`: its root as a line names it.
fn second_worktree(case: &Case, name: &str, at: &str) -> String {
    let folder = case.local_app_data().join(name);
    let folder = folder.to_str().expect("the folder is Unicode");
    git(case, &["worktree", "add", "-q", "--detach", folder, at]);
    git(case, &["-C", folder, "rev-parse", "--show-toplevel"]).replace('/', r"\")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("the file reads")
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// The backups beside the routing file at `path`.
fn backups(path: &Path) -> Vec<String> {
    let mut found = names(path.parent().expect("the file has a folder"));
    found.retain(|name| name.starts_with("remote.json.bak-"));
    found
}

fn removal_lines(repo: &str) -> Vec<String> {
    vec![
        format!("remote: repos.{repo}: removed (2)"),
        format!("remote: outputs.{repo}: removed (1)"),
        format!("remote: sendBuild: - {repo}"),
    ]
}

/// Asserts that `outcome` refused with exactly the lines `refusal`, and that `remote.json` is still `before`.
fn assert_refused(outcome: &Outcome, refusal: &[String], path: &Path, before: &str) {
    assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(1), ""), "{outcome:?}");
    assert_eq!(lines(&outcome.stderr), refusal, "{outcome:?}");
    assert_eq!(read(path), before);
}

/// Asserts that `--finish` went through and took the case's entries out.
fn assert_finished(outcome: &Outcome, repo: &str, path: &Path) {
    assert_eq!((outcome.code, outcome.stderr.as_str()), (Some(0), ""), "{outcome:?}");
    let after: Value = serde_json::from_str(&read(path)).expect("the routing file is JSON");
    assert_eq!(after["repos"], json!({ "other": ["x*"] }), "{outcome:?}");
    assert_eq!(after["outputs"], json!({ "other": [] }), "{outcome:?}");
    assert_eq!(after["sendBuild"], json!(["other"]), "{outcome:?}");
    assert_eq!(after["repoRouting"][repo], json!(["outputs", "sendBuild", "patterns"]), "{outcome:?}");
}

#[test]
fn a_finish_takes_the_entries_out_and_the_file_still_answers() {
    let (case, repo, path) = listed_case("remote_finish_removes");
    moved(&case, &repo);
    let backups_before = backups(&path);

    let outcome = case.run(&["remote", "move", &repo.to_uppercase(), "--finish"]);

    assert_finished(&outcome, &repo, &path);
    let new: Vec<String> = backups(&path).into_iter().filter(|name| !backups_before.contains(name)).collect();
    assert_eq!(new.len(), 1, "one backup: {new:?}");
    let mut expected = removal_lines(&repo);
    expected.push(format!("remote: backup {}", path.with_file_name(&new[0]).display()));
    expected.push(format!("remote: wrote {}", path.display()));
    assert_eq!(lines(&outcome.stdout), expected, "{outcome:?}");

    let matched = case.run(&["remote", "match", &repo, "cargo test --workspace"]);
    assert_eq!(
        lines(&matched.stdout),
        ["cargo test*", "in patterns.windows of .gate/routing.toml"],
        "{matched:?}"
    );

    let again = case.run(&["remote", "move", &repo, "--finish"]);
    assert_eq!((again.code, again.stderr.as_str()), (Some(0), ""), "{again:?}");
    assert_eq!(
        lines(&again.stdout),
        [format!(
            "remote: nothing to take out: remote.json has nothing of {repo} that its own file may hold"
        )],
        "{again:?}"
    );
}

#[test]
fn a_dry_run_of_a_finish_says_the_removal_and_writes_nothing() {
    let (case, repo, path) = listed_case("remote_finish_dry_run");
    moved(&case, &repo);
    let (before, backups_before) = (read(&path), backups(&path));

    let outcome = case.run(&["remote", "move", &repo, "--finish", "--dry-run"]);

    assert_eq!((outcome.code, outcome.stderr.as_str()), (Some(0), ""), "{outcome:?}");
    let mut expected = removal_lines(&repo);
    expected.push("remote: dry run; nothing written".to_owned());
    assert_eq!(lines(&outcome.stdout), expected, "{outcome:?}");
    assert_eq!((read(&path), backups(&path)), (before, backups_before));
}

#[test]
fn a_worktree_without_the_file_is_named_with_its_keys() {
    let (case, repo, path) = listed_case("remote_finish_lacking");
    moved(&case, &repo);
    let second = second_worktree(&case, "second", "HEAD~1");
    let before = read(&path);

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    let refusal = [
        format!("remote: {second} lacks outputs, sendBuild, patterns.windows"),
        format!("remote: 1 of 2 worktrees of {repo} still need remote.json's lists; nothing written"),
    ];
    assert_refused(&outcome, &refusal, &path, &before);
}

#[test]
fn a_worktree_with_a_bad_file_is_named_with_its_problem() {
    let (case, repo, path) = listed_case("remote_finish_bad");
    moved(&case, &repo);
    let second = second_worktree(&case, "second", "HEAD");
    fs::write(Path::new(&second).join(".gate").join("routing.toml"), "pattern = []\n").expect("the file can be written");
    let before = read(&path);

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(1), ""), "{outcome:?}");
    let said = lines(&outcome.stderr);
    assert_eq!(said.len(), 2, "{outcome:?}");
    assert!(
        said[0].starts_with(&format!("remote: {second}: ")) && said[0].contains("pattern"),
        "{outcome:?}"
    );
    assert_eq!(
        said[1],
        format!("remote: 1 of 2 worktrees of {repo} still need remote.json's lists; nothing written")
    );
    assert_eq!(read(&path), before);
}

#[test]
fn a_worktree_whose_folder_was_deleted_is_skipped() {
    let (case, repo, path) = listed_case("remote_finish_pruned");
    moved(&case, &repo);
    let second = second_worktree(&case, "second", "HEAD~1");
    fs::remove_dir_all(&second).expect("the worktree can be deleted");

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    assert_finished(&outcome, &repo, &path);
}

#[test]
fn a_file_with_the_keys_and_other_entries_passes() {
    let (case, repo, path) = listed_case("remote_finish_edited");
    moved(&case, &repo);
    let second = second_worktree(&case, "second", "HEAD");
    let own = "outputs = ['out/**']\nsendBuild = false\ninputs = ['data/**']\n[patterns]\nwindows = ['just *']\n";
    fs::write(Path::new(&second).join(".gate").join("routing.toml"), own).expect("the file can be written");

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    assert_finished(&outcome, &repo, &path);
}

#[test]
fn a_finish_before_the_consent_is_refused() {
    let (case, repo, path) = listed_case("remote_finish_no_consent");
    let before = read(&path);

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    let refusal = [format!(
        "remote: remote.json does not let {repo}'s own file declare outputs, sendBuild, patterns; run gate remote move {repo} first; \
         nothing written"
    )];
    assert_refused(&outcome, &refusal, &path, &before);
}

#[test]
fn the_copy_in_a_declarations_folder_serves_every_worktree() {
    let (case, repo, path) = listed_case("remote_finish_declarations");
    let folder = declarations_holding(&case, &[]);
    name_declarations(&case, &folder);
    assert_eq!(case.run(&["remote", "move", &repo]).code, Some(0));
    second_worktree(&case, "second", "HEAD");

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    assert_finished(&outcome, &repo, &path);
}

/// The case worktree's root as a line names it.
fn own_root(case: &Case) -> String {
    git(case, &["rev-parse", "--show-toplevel"]).replace('/', r"\")
}

/// The lines of a finish whose one worktree, the case's, has not committed `keys`.
fn uncommitted(case: &Case, repo: &str, keys: &str) -> [String; 2] {
    [
        format!("remote: {} has not committed {keys} in .gate/routing.toml", own_root(case)),
        format!("remote: 1 of 1 worktrees of {repo} still need remote.json's lists; nothing written"),
    ]
}

#[test]
fn a_finish_before_the_file_is_committed_is_refused() {
    let (case, repo, path) = listed_case("remote_finish_uncommitted");
    assert_eq!(case.run(&["remote", "move", &repo]).code, Some(0));
    let before = read(&path);

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    let refusal = uncommitted(&case, &repo, "outputs, sendBuild, patterns.windows");
    assert_refused(&outcome, &refusal, &path, &before);
}

#[test]
fn a_committed_file_without_a_key_of_the_file_on_disk_names_that_key() {
    let (case, repo, path) = listed_case("remote_finish_half_committed");
    assert_eq!(case.run(&["remote", "move", &repo]).code, Some(0));
    let own = case.folder().join(".gate").join("routing.toml");
    let whole = read(&own);
    let without = whole.replace("sendBuild = true\n", "");
    assert_ne!(without, whole, "the moved file has the key");
    fs::write(&own, without).expect("the file can be written");
    git(&case, &["add", ".gate"]);
    git(&case, &["commit", "-q", "-m", "declare some routing"]);
    fs::write(&own, whole).expect("the file can be written");
    let before = read(&path);

    let outcome = case.run(&["remote", "move", &repo, "--finish"]);

    let refusal = uncommitted(&case, &repo, "sendBuild");
    assert_refused(&outcome, &refusal, &path, &before);
}
