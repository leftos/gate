//! `gate remote add|remove` of a list the repo's own `.gate/routing.toml` may declare: the file it edits and the lines it says,
//! where it refuses, and the edits that still go to the case's `remote.json`.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::routing::{declarations_holding, name_declarations, repo, routing_file};
use crate::support::{Case, Outcome, finish, git, git_init, names, write_remote_json};

/// A file with a list of patterns for each system.
const PATTERNS: &str = "# ours\n[patterns]\nwindows = [\n    'cargo test*', # the suite\n]\nmacos = ['swift test*']\n";

/// The file's name in the lines.
const FILE: &str = ".gate/routing.toml";

/// A case with a git repo of its own whose routing file lets it, and the repo `other`, declare `kinds`.
struct Repo {
    case: Case,
    name: String,
    remote_json: PathBuf,
    /// The text of `remote.json`.
    listed: String,
}

impl Repo {
    /// The case `name`, whose `remote.json` lists patterns of the repo for each system, and outputs.
    fn new(name: &str, kinds: &[&str]) -> Repo {
        let case = Case::new(name);
        git_init(&case);
        let repo = repo(&case);
        let routing = json!({
            "host": "builder@example",
            "repos": { &repo: ["pc*"] },
            "outputs": { &repo: [] },
            "builders": [{ "host": "mac@example", "os": "macos", "root": "/m", "repos": { &repo: ["mac*"] } }],
            "repoRouting": { &repo: kinds, "other": kinds },
        });
        let listed = routing.to_string();
        let remote_json = write_remote_json(&case, &listed);
        Repo {
            case,
            name: repo,
            remote_json,
            listed,
        }
    }

    /// The case with `text` as its worktree's own file.
    fn with_file(name: &str, kinds: &[&str], text: &str) -> Repo {
        let repo = Repo::new(name, kinds);
        routing_file(&repo.case, text);
        repo
    }

    /// The worktree's own file, spelled as git gives the worktree.
    fn file(&self) -> PathBuf {
        let root = git(&self.case, &["rev-parse", "--show-toplevel"]).replace('/', r"\");
        Path::new(&root).join(".gate").join("routing.toml")
    }

    fn text(&self) -> String {
        fs::read_to_string(self.file()).expect("the file reads")
    }

    fn remote(&self, words: &[&str]) -> Outcome {
        self.case.run(&[&["remote"], words].concat())
    }

    /// The stdout lines of `gate remote` with `words`, which succeeds and leaves `remote.json`.
    fn said(&self, words: &[&str]) -> Vec<String> {
        let outcome = self.remote(words);
        assert_eq!((outcome.code, outcome.stderr.as_str()), (Some(0), ""), "{outcome:?}");
        self.assert_remote_json_left();
        outcome.stdout.lines().map(str::to_owned).collect()
    }

    /// Asserts that `gate remote` with `words` is refused with the one line `line` and leaves `remote.json`.
    fn assert_refused(&self, words: &[&str], line: &str) {
        let outcome = self.remote(words);
        assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(1), ""), "{outcome:?}");
        assert_eq!(outcome.stderr.lines().collect::<Vec<_>>(), [line], "{outcome:?}");
        self.assert_remote_json_left();
    }

    fn assert_remote_json_left(&self) {
        assert_eq!(fs::read_to_string(&self.remote_json).expect("the routing file reads"), self.listed);
        let beside = names(self.remote_json.parent().expect("the file has a folder"));
        assert!(!beside.iter().any(|name| name.contains(".bak-")), "no backup: {beside:?}");
    }

    /// The lines after the entries' of an edit that wrote the worktree's own file.
    fn wrote_lines(&self) -> [String; 2] {
        [
            format!("remote: wrote {}", self.file().display()),
            format!(
                "remote: commit {FILE}; another worktree of {} gets the change once it has the commit",
                self.name
            ),
        ]
    }
}

#[test]
fn an_add_to_the_declared_patterns_edits_the_file_and_the_gate_then_reads_it() {
    let repo = Repo::with_file("remote_file_add", &["patterns"], PATTERNS);

    let said = repo.said(&["add", "repos", &repo.name.to_uppercase(), "cargo test*", "cargo clippy*"]);

    let mut expected = vec![
        format!("remote: {FILE}: patterns.windows: unchanged (already has cargo test*)"),
        format!("remote: {FILE}: patterns.windows: + cargo clippy*"),
    ];
    expected.extend(repo.wrote_lines());
    assert_eq!(said, expected);
    assert_eq!(repo.text(), PATTERNS.replace("# the suite\n", "# the suite\n    \"cargo clippy*\",\n"));
    assert_eq!(
        repo.said(&["match", &repo.name, "cargo clippy --workspace"]),
        ["cargo clippy*", "in patterns.windows of .gate/routing.toml"]
    );
}

#[test]
fn a_builder_s_repos_edit_is_of_the_list_of_its_system() {
    let repo = Repo::with_file("remote_file_builder", &["patterns"], PATTERNS);

    let said = repo.said(&["add", "repos", &repo.name, "swift build*", "--builder", "MAC@example"]);

    assert_eq!(said[0], format!("remote: {FILE}: patterns.macos: + swift build*"));
    assert_eq!(said[1..], repo.wrote_lines());
    assert_eq!(repo.text(), PATTERNS.replace("'swift test*'", "'swift test*', \"swift build*\""));
}

#[test]
fn an_edit_that_changes_nothing_and_a_dry_run_write_nothing() {
    let repo = Repo::with_file("remote_file_dry_run", &["patterns"], PATTERNS);

    let same = repo.said(&["add", "repos", &repo.name, "cargo test*"]);
    assert_eq!(same, [format!("remote: {FILE}: patterns.windows: unchanged (already has cargo test*)")]);
    let same = repo.said(&["add", "repos", &repo.name, "cargo test*", "--dry-run"]);
    assert_eq!(same, [format!("remote: {FILE}: patterns.windows: unchanged (already has cargo test*)")]);
    let dry = repo.said(&["remove", "repos", &repo.name, "cargo test*", "--dry-run"]);
    assert_eq!(
        dry,
        [
            format!("remote: {FILE}: patterns.windows: - cargo test*"),
            "remote: dry run; nothing written".to_owned()
        ]
    );
    assert_eq!(repo.text(), PATTERNS);
}

#[test]
fn a_tag_is_refused() {
    let repo = Repo::with_file("remote_file_tag", &["patterns"], PATTERNS);

    let line = format!(
        "remote: --tag names a backup of remote.json, and this edit is of {}'s .gate/routing.toml, which git keeps; nothing written",
        repo.name
    );
    repo.assert_refused(&["add", "repos", &repo.name, "x*", "--tag", "census"], &line);
    assert_eq!(repo.text(), PATTERNS);
}

#[test]
fn an_edit_outside_a_worktree_of_the_repo_says_where_to_run_it() {
    let repo = Repo::with_file("remote_file_elsewhere", &["patterns", "inputs"], PATTERNS);

    for (section, key) in [("inputs", "inputs"), ("repos", "patterns.windows")] {
        let line = format!("remote: other's {key} is in its .gate/routing.toml; run this in a worktree of other");
        repo.assert_refused(&["add", section, "other", "x"], &line);
    }
    assert_eq!(repo.text(), PATTERNS);
}

#[test]
fn an_edit_with_no_git_to_tell_the_worktree_is_refused() {
    let repo = Repo::with_file("remote_file_no_git", &["patterns"], PATTERNS);
    let mut command = repo.case.gate(&["remote", "add", "repos", &repo.name, "x*"]);
    command.env("PATH", repo.case.folder());

    let outcome = finish(command);

    assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(1), ""), "{outcome:?}");
    assert!(outcome.stderr.starts_with("remote: cannot find the git worktree: "), "{outcome:?}");
    assert_eq!(outcome.stderr.lines().count(), 1, "{outcome:?}");
    assert_eq!(repo.text(), PATTERNS);
    repo.assert_remote_json_left();
}

#[test]
fn a_file_that_cannot_be_read_is_refused() {
    let repo = Repo::new("remote_file_unreadable", &["inputs"]);
    fs::create_dir_all(repo.file()).expect("a folder can be made in the file's place");

    let outcome = repo.remote(&["add", "inputs", &repo.name, "data/**"]);

    assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(1), ""), "{outcome:?}");
    assert!(outcome.stderr.starts_with(&format!("remote: {FILE}: ")), "{outcome:?}");
    assert!(repo.file().is_dir(), "it is left");
    repo.assert_remote_json_left();
}

#[test]
fn a_list_only_remote_json_has_is_to_be_moved_first() {
    let repo = Repo::new("remote_file_unmoved", &["patterns", "outputs"]);
    let refused = |words: &[&str], key: &str| {
        let line = format!(
            "remote: remote.json lists {0}'s {key} and {FILE} does not, so a list there would replace it; take {FILE} from \
             the branch that has it, or, when none has, run gate remote move {0} here first; nothing written",
            repo.name
        );
        repo.assert_refused(words, &line);
    };

    refused(&["add", "repos", &repo.name, "x*"], "patterns.windows");
    refused(&["add", "outputs", &repo.name, "x/**"], "outputs");
    assert!(!repo.case.folder().join(".gate").exists(), "no .gate folder is made");
    let windows_only = "[patterns]\nwindows = ['x*']\n";
    routing_file(&repo.case, windows_only);
    refused(&["remove", "repos", &repo.name, "mac*", "--builder", "mac@example"], "patterns.macos");
    assert_eq!(repo.text(), windows_only);
}

#[test]
fn a_file_with_a_problem_and_an_entry_that_makes_one_are_refused() {
    let bad = "inputs = ['']\n";
    let repo = Repo::with_file("remote_file_problem", &["inputs"], bad);
    repo.assert_refused(
        &["add", "inputs", &repo.name, "data/**"],
        "remote: refused: the file has a problem: inputs[0] is empty; nothing written",
    );
    assert_eq!(repo.text(), bad);

    let good = "inputs = ['data/**']\n";
    routing_file(&repo.case, good);
    repo.assert_refused(
        &["add", "inputs", &repo.name, "/maps"],
        "remote: refused: the file would have a problem: inputs[1] starts with /: \"/maps\"; nothing written",
    );
    assert_eq!(repo.text(), good);
}

#[test]
fn a_list_neither_has_is_made_and_a_remove_from_it_makes_nothing() {
    let repo = Repo::new("remote_file_made", &["inputs"]);

    let absent = repo.said(&["remove", "inputs", &repo.name, "data/**"]);
    assert_eq!(absent, [format!("remote: {FILE}: inputs: absent (no data/**)")]);
    assert!(!repo.case.folder().join(".gate").exists(), "no .gate folder is made");

    let said = repo.said(&["add", "inputs", &repo.name, "data/**"]);
    assert_eq!(said[0], format!("remote: {FILE}: inputs: + data/**"));
    assert_eq!(said[1..], repo.wrote_lines());
    assert_eq!(
        repo.text(),
        "# What gate routes for this repo, and what a routed run sends and brings back.\n\ninputs = [\n    \"data/**\",\n]\n"
    );
}

#[test]
fn a_remove_of_the_last_entry_leaves_an_empty_list() {
    let repo = Repo::with_file("remote_file_emptied", &["noOutputs"], "noOutputs = ['cargo clippy*']\n");

    let said = repo.said(&["remove", "noOutputs", &repo.name, "cargo clippy*"]);

    assert_eq!(said[0], format!("remote: {FILE}: noOutputs: - cargo clippy*"));
    assert_eq!(said[1..], repo.wrote_lines());
    assert_eq!(repo.text(), "noOutputs = []\n");
}

#[test]
fn a_declarations_folder_s_copy_is_the_one_edited() {
    let mut repo = Repo::new("remote_file_declarations", &["carriedFolders"]);
    let folder = declarations_holding(&repo.case, &[("routing.toml", "carriedFolders = ['a']\n")]);
    name_declarations(&repo.case, &folder);
    repo.listed = fs::read_to_string(&repo.remote_json).expect("the routing file reads");

    let said = repo.said(&["add", "carriedFolders", &repo.name, "b"]);

    let copy = folder.join("routing.toml");
    let shown = copy.display();
    assert_eq!(
        said,
        [format!("remote: {shown}: carriedFolders: + b"), format!("remote: wrote {shown}")],
        "no line on a commit"
    );
    assert_eq!(fs::read_to_string(&copy).expect("the copy reads"), "carriedFolders = ['a', \"b\"]\n");
    assert!(!repo.case.folder().join(".gate").exists(), "the worktree gets no file");
}

#[test]
fn an_edit_of_any_other_list_is_of_remote_json() {
    let own = "inputs = ['own/**']\noutputs = ['own/**']\n";
    let repo = Repo::with_file("remote_file_others", &["outputs", "patterns"], own);
    let name = &repo.name;
    for (words, label) in [
        (vec!["add", "inputs", name, "x"], "inputs"),
        (vec!["add", "first", name, "x"], "first"),
        (vec!["add", "outputs", name, "x", "--builder", "mac@example"], "builders[0].outputs"),
    ] {
        let dry = repo.said(&[words.as_slice(), &["--dry-run"]].concat());
        assert_eq!(
            dry,
            [format!("remote: {label}.{name}: + x"), "remote: dry run; nothing written".to_owned()],
            "{words:?}"
        );
    }

    let outcome = repo.remote(&["add", "inputs", name, "x", "--tag", "census"]);

    assert_eq!((outcome.code, outcome.stderr.as_str()), (Some(0), ""), "{outcome:?}");
    let wrote = format!("remote: wrote {}", repo.remote_json.display());
    assert_eq!(outcome.stdout.lines().last(), Some(wrote.as_str()), "{outcome:?}");
    assert_eq!(repo.text(), own);
}
