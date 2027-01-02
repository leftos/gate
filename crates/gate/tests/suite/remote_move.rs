//! `gate remote move` in the case's own worktree: the routing declaration it writes, the consent it adds to the case's
//! `remote.json`, what it leaves, and where it refuses.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::routing::{declarations_holding, name_declarations, repo};
use crate::support::{Case, Outcome, git, git_init, names, write_remote_json};

/// What `remote.json` has for the case's repo, as its own file holds it.
const DECLARED: &str = r#"# What gate routes for this repo, and what a routed run sends and brings back.

outputs = [
    "target/**",
]
sendBuild = true

[patterns]
windows = [
    "cargo test*",
    "cargo build*",
]
"#;

/// A case with a git repo of its own that its `remote.json` has lists of, another repo's beside them: the case, the
/// repo's name and the path of `remote.json`.
fn listed_case(name: &str) -> (Case, String, PathBuf) {
    let case = Case::new(name);
    git_init(&case);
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

/// The case worktree's own routing declaration, spelled as git gives the worktree.
fn own_file(case: &Case) -> PathBuf {
    let root = git(case, &["rev-parse", "--show-toplevel"]).replace('/', r"\");
    Path::new(&root).join(".gate").join("routing.toml")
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

/// The one backup beside `path`, as the line that says it.
fn backup_line(path: &Path) -> String {
    let found = backups(path);
    assert_eq!(found.len(), 1, "one backup: {found:?}");
    format!("remote: backup {}", path.with_file_name(&found[0]).display())
}

/// Asserts that `outcome` refused with the one line `line`.
fn assert_refused(outcome: &Outcome, line: &str) {
    assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(1), ""), "{outcome:?}");
    assert_eq!(lines(&outcome.stderr), [line], "{outcome:?}");
}

/// The lines of the consent the case's move adds.
fn consent_lines(repo: &str) -> Vec<String> {
    ["outputs", "sendBuild", "patterns"]
        .iter()
        .map(|kind| format!("remote: repoRouting.{repo}: + {kind}"))
        .collect()
}

/// The lines of the keys the case's move adds to the file the lines name `file`.
fn key_lines(file: &str) -> Vec<String> {
    ["outputs (1)", "sendBuild (true)", "patterns.windows (2)"]
        .iter()
        .map(|key| format!("remote: {file}: + {key}"))
        .collect()
}

#[test]
fn a_move_writes_the_file_and_the_consent_and_the_gate_then_reads_the_file() {
    let (case, repo, path) = listed_case("remote_move_writes");
    let before: Value = serde_json::from_str(&read(&path)).expect("the routing file is JSON");

    let outcome = case.run(&["remote", "move", &repo.to_uppercase()]);

    assert_eq!((outcome.code, outcome.stderr.as_str()), (Some(0), ""), "{outcome:?}");
    let file = own_file(&case);
    let mut expected = key_lines(".gate/routing.toml");
    expected.push(format!("remote: wrote {}", file.display()));
    expected.extend(consent_lines(&repo));
    expected.push(backup_line(&path));
    expected.push(format!("remote: wrote {}", path.display()));
    expected.push(format!(
        "remote: commit .gate/routing.toml; another worktree of {repo} keeps remote.json's lists until it has the file"
    ));
    assert_eq!(lines(&outcome.stdout), expected, "{outcome:?}");
    assert_eq!(read(&file), DECLARED);

    let mut after: Value = serde_json::from_str(&read(&path)).expect("the routing file is JSON");
    let consents = after["repoRouting"].as_object_mut().expect("the consents are an object");
    assert_eq!(consents.remove(&repo), Some(json!(["outputs", "sendBuild", "patterns"])));
    assert_eq!(after, before, "every other value stays");

    let matched = case.run(&["remote", "match", &repo, "cargo test --workspace"]);
    assert_eq!(
        lines(&matched.stdout),
        ["cargo test*", "in patterns.windows of .gate/routing.toml"],
        "{matched:?}"
    );
}

#[test]
fn a_move_run_again_changes_neither_file() {
    let (case, repo, path) = listed_case("remote_move_again");
    assert_eq!(case.run(&["remote", "move", &repo]).code, Some(0));
    let file = own_file(&case);
    let written = (read(&file), read(&path));

    let again = case.run(&["remote", "move", &repo]);

    assert_eq!((again.code, again.stderr.as_str()), (Some(0), ""), "{again:?}");
    let keys = ["outputs", "sendBuild", "patterns.windows"];
    let kinds = ["outputs", "sendBuild", "patterns"];
    let expected: Vec<String> = keys
        .iter()
        .map(|key| format!("remote: .gate/routing.toml: unchanged (already declares {key})"))
        .chain(
            kinds
                .iter()
                .map(|kind| format!("remote: repoRouting.{repo}: unchanged (already has {kind})")),
        )
        .collect();
    assert_eq!(lines(&again.stdout), expected, "{again:?}");
    assert_eq!((read(&file), read(&path)), written);
    assert_eq!(backups(&path).len(), 1, "no second backup");
}

#[test]
fn a_dry_run_says_the_move_and_writes_neither_file() {
    let (case, repo, path) = listed_case("remote_move_dry_run");
    let before = read(&path);

    let outcome = case.run(&["remote", "move", &repo, "--dry-run"]);

    assert_eq!((outcome.code, outcome.stderr.as_str()), (Some(0), ""), "{outcome:?}");
    let mut expected = key_lines(".gate/routing.toml");
    expected.extend(consent_lines(&repo));
    expected.push("remote: dry run; nothing written".to_owned());
    assert_eq!(lines(&outcome.stdout), expected, "{outcome:?}");
    assert!(!case.folder().join(".gate").exists(), "no .gate folder is made");
    assert_eq!(read(&path), before);
    assert_eq!(backups(&path), Vec::<String>::new());
}

#[test]
fn a_move_outside_a_worktree_of_the_repo_is_refused() {
    let (case, _, path) = listed_case("remote_move_elsewhere");
    let before = read(&path);

    let outcome = case.run(&["remote", "move", "other"]);

    assert_refused(&outcome, "remote: run this in a worktree of other");
    assert!(!case.folder().join(".gate").exists(), "no .gate folder is made");
    assert_eq!(read(&path), before);
}

#[test]
fn a_repo_with_a_declarations_folder_gets_its_file_there() {
    let (case, repo, path) = listed_case("remote_move_declarations");
    let folder = declarations_holding(&case, &[]);
    name_declarations(&case, &folder);

    let outcome = case.run(&["remote", "move", &repo]);

    assert_eq!((outcome.code, outcome.stderr.as_str()), (Some(0), ""), "{outcome:?}");
    let file = folder.join("routing.toml");
    let mut expected = key_lines(&file.to_string_lossy());
    expected.push(format!("remote: wrote {}", file.display()));
    expected.extend(consent_lines(&repo));
    expected.push(backup_line(&path));
    expected.push(format!("remote: wrote {}", path.display()));
    assert_eq!(lines(&outcome.stdout), expected, "{outcome:?}");
    assert_eq!(read(&file), DECLARED);
    assert!(!case.folder().join(".gate").exists(), "the worktree gets no file");
}

#[test]
fn a_gate_that_is_no_folder_is_refused_and_the_declarations_folder_left() {
    let (case, repo, path) = listed_case("remote_move_gate_file");
    let declared = "inputs = ['data/**']\n";
    let folder = declarations_holding(&case, &[("routing.toml", declared)]);
    name_declarations(&case, &folder);
    let before = read(&path);
    fs::write(case.folder().join(".gate"), "a file\n").expect("the file can be written");

    let outcome = case.run(&["remote", "move", &repo]);

    let gate = own_file(&case).parent().expect("the file has a folder").display().to_string();
    assert_refused(&outcome, &format!("remote: {gate} is not a folder; nothing written"));
    assert_eq!(read(&folder.join("routing.toml")), declared);
    assert_eq!(read(&path), before);
}

#[test]
fn a_remote_json_with_a_comment_is_refused_and_no_file_is_made() {
    let (case, repo, path) = listed_case("remote_move_comment");
    let commented = format!("{} // mine\n", read(&path));
    write_remote_json(&case, &commented);

    let outcome = case.run(&["remote", "move", &repo]);

    assert_refused(
        &outcome,
        "remote: refused: the file holds comments or trailing commas, which a rewrite would drop; edit it by hand; nothing written",
    );
    assert!(!case.folder().join(".gate").exists(), "no routing.toml is made");
    assert_eq!(read(&path), commented);
}
