//! `gate remote add|remove` on the case's own `remote.json`: what it writes, what it backs up, and what it leaves; and
//! what `gate remote match` answers of it.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::routing::{consent_to_kinds, consent_to_routing_file, declarations_holding, declare_local, name_declarations, repo, routing_file};
use crate::support::{Case, Outcome, git_init, write_remote_json};

/// A routing file as the rewrite lays it out.
const ROUTING: &str =
    "{\n    \"host\": \"builder@example\",\n    \"repos\": {\n        \"gate\": [\n            \"cargo test*\"\n        ]\n    }\n}\n";

/// A routing file with a routed `builders` entry at index 0 listing `gate` beside the top-level `repos`.
const BUILDER_ROUTING: &str = r#"{
    "host": "builder@example",
    "repos": {
        "gate": [
            "cargo test*"
        ]
    },
    "builders": [
        {
            "host": "one@example",
            "os": "windows",
            "repos": {
                "gate": [
                    "x*"
                ]
            }
        }
    ]
}
"#;

/// The names in the folder of `path`, sorted.
fn beside(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path.parent().expect("the file has a folder"))
        .expect("the folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The one backup beside `path`.
fn the_backup(path: &Path) -> PathBuf {
    let backups: Vec<String> = beside(path).into_iter().filter(|name| name.starts_with("remote.json.bak-")).collect();
    assert_eq!(backups.len(), 1, "one backup: {backups:?}");
    path.with_file_name(&backups[0])
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// Whether `gate check` says a problem of the routing file.
fn check_says_a_routing_problem(case: &Case) -> (bool, Outcome) {
    let outcome = case.run(&["check"]);
    let said = outcome.stderr.lines().any(|line| line.contains("remote.json:"));
    (said, outcome)
}

#[test]
fn a_match_prints_the_pattern_and_ends_zero() {
    let case = Case::new("remote_match_found");
    write_remote_json(&case, ROUTING);

    let outcome = case.run(&["remote", "match", "gate", "cargo test --workspace"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines(&outcome.stdout), ["cargo test*", "in repos.gate"], "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn a_match_on_a_builder_s_list_names_the_entry() {
    let case = Case::new("remote_match_builder");
    write_remote_json(&case, BUILDER_ROUTING);

    let outcome = case.run(&["remote", "match", "gate", "x --y"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines(&outcome.stdout), ["x*", "in builders[0].repos.gate"], "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn no_match_prints_nothing_and_ends_one() {
    let case = Case::new("remote_match_none");
    write_remote_json(&case, ROUTING);

    let outcome = case.run(&["remote", "match", "gate", "cargo build --workspace"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn a_match_with_no_remote_json_ends_two() {
    let case = Case::new("remote_match_missing");
    let path = case.local_app_data().join("gate").join("remote.json");

    let outcome = case.run(&["remote", "match", "gate", "cargo test --workspace"]);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(lines(&outcome.stderr), [format!("remote: no remote.json at {}", path.display())]);
    assert_eq!(outcome.stdout, "", "{outcome:?}");
}

#[test]
fn a_match_with_a_broken_remote_json_ends_two() {
    let case = Case::new("remote_match_broken");
    let path = write_remote_json(&case, "{\"host\": \"builder@example\", \"repos\": ");

    let outcome = case.run(&["remote", "match", "gate", "cargo test --workspace"]);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    let prefix = format!("remote: ignored {}: ", path.display());
    assert!(outcome.stderr.lines().any(|line| line.starts_with(&prefix)), "{prefix}: {outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
}

#[test]
fn remote_cmd_a_malformed_file_is_left_byte_identical_with_no_backup() {
    let case = Case::new("remote_cmd_malformed");
    let malformed = "{\"host\": \"builder@example\", \"repos\": ";
    let path = write_remote_json(&case, malformed);

    let outcome = case.run(&["remote", "add", "repos", "gate", "cargo build*"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let prefix = format!("remote: ignored {}: ", path.display());
    assert!(outcome.stderr.lines().any(|line| line.starts_with(&prefix)), "{prefix}: {outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(fs::read(&path).expect("the file reads"), malformed.as_bytes());
    assert_eq!(beside(&path), ["remote.json"]);
}

#[test]
fn remote_cmd_an_add_backs_up_the_original_and_writes_a_file_the_gate_reads() {
    let case = Case::new("remote_cmd_add");
    let path = write_remote_json(&case, "{\"host\": \"builder@example\", \"repos\": ");
    let (said, outcome) = check_says_a_routing_problem(&case);
    assert!(said, "gate check reads the routing file and says a problem of it: {outcome:?}");
    write_remote_json(&case, ROUTING);

    let outcome = case.run(&["remote", "add", "repos", "gate", "cargo build*"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let backup = the_backup(&path);
    let backup_line = format!("remote: backup {}", backup.display());
    let wrote_line = format!("remote: wrote {}", path.display());
    assert_eq!(
        lines(&outcome.stdout),
        ["remote: repos.gate: + cargo build*", backup_line.as_str(), wrote_line.as_str()],
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(fs::read(&backup).expect("the backup reads"), ROUTING.as_bytes());
    let written = fs::read_to_string(&path).expect("the file reads");
    assert!(written.contains("\"cargo build*\""), "{written}");
    let (said, outcome) = check_says_a_routing_problem(&case);
    assert!(!said, "the written file has no problem gate check says: {outcome:?}");
}

#[test]
fn remote_cmd_a_pattern_already_there_makes_no_backup_and_no_write() {
    let case = Case::new("remote_cmd_noop");
    let path = write_remote_json(&case, ROUTING);

    let outcome = case.run(&["remote", "add", "repos", "gate", "cargo test*"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines(&outcome.stdout), ["remote: repos.gate: unchanged (already has cargo test*)"]);
    assert_eq!(fs::read(&path).expect("the file reads"), ROUTING.as_bytes());
    assert_eq!(beside(&path), ["remote.json"]);
}

#[test]
fn remote_cmd_removing_an_absent_pattern_says_absent() {
    let case = Case::new("remote_cmd_absent");
    let path = write_remote_json(&case, ROUTING);

    let outcome = case.run(&["remote", "remove", "repos", "gate", "cargo bench*"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines(&outcome.stdout), ["remote: repos.gate: absent (no cargo bench*)"]);
    assert_eq!(fs::read(&path).expect("the file reads"), ROUTING.as_bytes());
    assert_eq!(beside(&path), ["remote.json"]);
}

#[test]
fn remote_cmd_a_dry_run_writes_nothing() {
    let case = Case::new("remote_cmd_dry_run");
    let path = write_remote_json(&case, ROUTING);

    let outcome = case.run(&["remote", "add", "repos", "gate", "cargo build*", "--dry-run"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        lines(&outcome.stdout),
        ["remote: repos.gate: + cargo build*", "remote: dry run; nothing written"]
    );
    assert_eq!(fs::read(&path).expect("the file reads"), ROUTING.as_bytes());
    assert_eq!(beside(&path), ["remote.json"]);
}

#[test]
fn remote_cmd_no_routing_file_is_a_failure() {
    let case = Case::new("remote_cmd_missing");
    let path = case.local_app_data().join("gate").join("remote.json");

    let outcome = case.run(&["remote", "add", "repos", "gate", "cargo build*"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(lines(&outcome.stderr), [format!("remote: no remote.json at {}", path.display())]);
    assert_eq!(outcome.stdout, "");
    assert!(!path.exists(), "no file is made");
}

#[test]
fn remote_cmd_a_tag_names_the_backup() {
    let case = Case::new("remote_cmd_tag");
    let path = write_remote_json(&case, ROUTING);

    let outcome = case.run(&["remote", "add", "repos", "gate", "cargo build*", "--tag", "census"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let backup = the_backup(&path);
    let name = backup.file_name().expect("a name").to_string_lossy().into_owned();
    let stamp = name.strip_prefix("remote.json.bak-census-").expect("the backup's name carries the tag");
    let shape = stamp.len() == 16
        && stamp.char_indices().all(|(at, ch)| match at {
            8 => ch == 'T',
            15 => ch == 'Z',
            _ => ch.is_ascii_digit(),
        });
    assert!(shape, "a yyyyMMddTHHmmssZ stamp: {name}");
}

/// A case with a git repo of its own whose `remote.json` lists `listed`, the repo's name when `None`, with the pattern
/// `cargo test*`, and whose `.gate/local.toml` holds `local`.
fn local_case(name: &str, listed: Option<&str>, local: &str) -> Case {
    let case = Case::new(name);
    git_init(&case);
    let listed = listed.map_or_else(|| repo(&case), str::to_owned);
    let routing = json!({ "host": "builder@example", "repos": { listed: ["cargo test*"] } });
    write_remote_json(&case, &routing.to_string());
    declare_local(&case, local);
    case
}

/// A case with a git repo of its own that its `remote.json` lists, with no `inputs` and no `repoRouting`.
fn inputs_edit_case(name: &str) -> Case {
    let case = Case::new(name);
    git_init(&case);
    let routing = json!({ "host": "builder@example", "repos": { repo(&case): ["cargo test*"] } });
    write_remote_json(&case, &routing.to_string());
    case
}

#[test]
fn remote_cmd_an_inputs_edit_a_routing_declaration_shadows_says_so() {
    let case = inputs_edit_case("remote_cmd_inputs_shadowed");
    consent_to_routing_file(&case, "inputs = ['own/**']\n");
    let repo = repo(&case);
    let line = |file: &str| format!("remote: inputs.{repo}: no effect in this worktree, whose {file} declares its own list");
    let own = line(".gate/routing.toml");

    for (words, first) in [
        (vec!["add", "inputs", &repo, "data/**", "--dry-run"], "+ data/**"),
        (vec!["add", "inputs", &repo, "data/**"], "+ data/**"),
        (vec!["add", "inputs", &repo, "data/**"], "unchanged (already has data/**)"),
        (vec!["remove", "inputs", &repo, "data/**"], "- data/**"),
    ] {
        let outcome = case.run(&[&["remote"], words.as_slice()].concat());

        assert_eq!(outcome.code, Some(0), "{outcome:?}");
        let said = lines(&outcome.stdout);
        assert_eq!(said.first(), Some(&format!("remote: inputs.{repo}: {first}").as_str()), "{outcome:?}");
        assert_eq!(said.last(), Some(&own.as_str()), "{outcome:?}");
        assert_eq!(said.iter().filter(|said| **said == own).count(), 1, "said once: {outcome:?}");
        assert_eq!(outcome.stderr, "", "{outcome:?}");
    }

    fs::remove_file(case.folder().join(".gate").join("routing.toml")).expect("the routing declaration can be removed");
    let folder = declarations_holding(&case, &[("routing.toml", "inputs = []\n")]);
    name_declarations(&case, &folder);
    let outcome = case.run(&["remote", "add", "inputs", &repo, "data/**", "--dry-run"]);
    let copy = line(&folder.join("routing.toml").to_string_lossy());
    assert_eq!(lines(&outcome.stdout).last(), Some(&copy.as_str()), "{outcome:?}");
}

#[test]
fn remote_cmd_an_inputs_edit_without_the_consent_says_nothing_of_the_file() {
    let case = inputs_edit_case("remote_cmd_inputs_unconsented");
    routing_file(&case, "inputs = ['own/**']\n");
    let repo = repo(&case);

    let outcome = case.run(&["remote", "add", "inputs", &repo, "data/**", "--dry-run"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let added = format!("remote: inputs.{repo}: + data/**");
    assert_eq!(
        lines(&outcome.stdout),
        [added.as_str(), "remote: dry run; nothing written"],
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

/// The last stdout line of `gate remote` with `words`, which succeeds.
fn last_line(case: &Case, words: &[&str]) -> String {
    let outcome = case.run(&[&["remote"], words].concat());
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    let said = lines(&outcome.stdout);
    (*said.last().expect("the edit says something")).to_owned()
}

#[test]
fn remote_cmd_an_edit_of_a_list_the_routing_declaration_governs_says_so_and_no_other() {
    let case = Case::new("remote_cmd_outputs_shadowed");
    git_init(&case);
    let repo = repo(&case);
    let routing = json!({
        "host": "builder@example",
        "repos": { &repo: ["cargo test*"] },
        "builders": [{ "host": "one@example", "os": "windows", "repos": { &repo: ["x*"] } }],
        "repoRouting": { &repo: ["outputs", "failureOutputs"] },
    });
    write_remote_json(&case, &routing.to_string());
    let shadowed = |section: &str| format!("remote: {section}.{repo}: no effect in this worktree, whose .gate/routing.toml declares its own list");
    let dry = "remote: dry run; nothing written";

    routing_file(&case, "inputs = ['own/**']\noutputs = []\n");
    for (section, expected) in [
        ("outputs", shadowed("outputs")),
        ("failureOutputs", dry.to_owned()),
        ("inputs", dry.to_owned()),
        ("repos", dry.to_owned()),
    ] {
        assert_eq!(last_line(&case, &["add", section, &repo, "data/**", "--dry-run"]), expected, "{section}");
    }

    routing_file(&case, "outputs = ['own/**']\nfailureOutputs = ['own/*.dmp']\n");
    for section in ["outputs", "failureOutputs"] {
        let add = ["add", section, &repo, "data/**", "--dry-run"];
        assert_eq!(last_line(&case, &add), shadowed(section));
        let on_builder = [&add[..], &["--builder", "one@example"]].concat();
        assert_eq!(last_line(&case, &on_builder), dry, "{section}: a builder's own list");
    }
}

#[test]
fn remote_cmd_an_edit_of_a_rule_the_routing_declaration_governs_says_so() {
    let case = inputs_edit_case("remote_cmd_rules_shadowed");
    routing_file(&case, "noOutputs = ['own*']\ncarriedFolders = []\n");
    let repo = repo(&case);
    let dry = "remote: dry run; nothing written";
    for section in ["noOutputs", "carriedFolders"] {
        let add = ["add", section, &repo, "data", "--dry-run"];
        consent_to_kinds(&case, &["inputs"]);
        assert_eq!(last_line(&case, &add), dry, "{section}: no consent");
        consent_to_kinds(&case, &[section]);
        let shadowed = format!("remote: {section}.{repo}: no effect in this worktree, whose .gate/routing.toml declares its own list");
        assert_eq!(last_line(&case, &add), shadowed);
    }
}

#[test]
fn a_match_the_worktree_s_local_file_keeps_here_says_so() {
    let case = local_case("remote_match_kept", None, "patterns = ['cargo test*']\n");
    let repo = repo(&case);

    let outcome = case.run(&["remote", "match", &repo, "cargo test --workspace"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        lines(&outcome.stdout),
        ["cargo test*", &format!("in repos.{repo}"), ".gate/local.toml keeps it here (cargo test*)"],
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn a_match_the_local_file_does_not_list_prints_two_lines() {
    let case = local_case("remote_match_unlisted", None, "patterns = ['cargo build*']\n");
    let repo = repo(&case);

    let outcome = case.run(&["remote", "match", &repo, "cargo test --workspace"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines(&outcome.stdout), ["cargo test*", &format!("in repos.{repo}")], "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn a_match_asked_of_another_repo_says_nothing_of_this_worktree_s_local_file() {
    let case = local_case("remote_match_other_repo", Some("other"), "patterns = ['cargo test*']\n");

    let outcome = case.run(&["remote", "match", "other", "cargo test --workspace"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines(&outcome.stdout), ["cargo test*", "in repos.other"], "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn a_match_beside_a_local_file_with_a_problem_says_the_problem() {
    let case = local_case("remote_match_local_problem", None, "patterns = 'a*'\n");
    let repo = repo(&case);

    let outcome = case.run(&["remote", "match", &repo, "cargo test --workspace"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        lines(&outcome.stdout),
        [
            "cargo test*",
            &format!("in repos.{repo}"),
            ".gate/local.toml: patterns is not an array (TOML string); every command stays here until it reads"
        ],
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn no_match_of_a_text_the_local_file_lists_prints_nothing_and_ends_one() {
    let case = local_case("remote_match_none_kept", None, "patterns = ['cargo build*']\n");
    let repo = repo(&case);

    let outcome = case.run(&["remote", "match", &repo, "cargo build --workspace"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

/// A case whose repo no list of `remote.json` names but its macOS builder's, and whose own file may declare its patterns.
fn own_patterns_case(name: &str) -> Case {
    let case = inputs_edit_case(name);
    let routing = json!({
        "host": "builder@example",
        "repos": {},
        "builders": [{ "host": "mac@example", "os": "macos", "root": "/m", "repos": { repo(&case): ["mac*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    consent_to_kinds(&case, &["patterns"]);
    case
}

#[test]
fn a_match_in_a_worktree_of_the_repo_reads_its_own_file() {
    let case = own_patterns_case("remote_match_own_file");
    routing_file(&case, "[patterns]\nwindows = ['cargo test*']\n");
    let repo = repo(&case);
    let asked = |text: &str| case.run(&["remote", "match", &repo, text]);

    let own = asked("cargo test --workspace");
    assert_eq!(own.code, Some(0), "{own:?}");
    assert_eq!(
        lines(&own.stdout),
        ["cargo test*", "in patterns.windows of .gate/routing.toml"],
        "{own:?}"
    );
    let pc = asked("mac build");
    assert_eq!(lines(&pc.stdout), ["mac*", &format!("in builders[0].repos.{repo}")], "{pc:?}");
    let none = asked("cargo build");
    assert_eq!((none.code, none.stdout.as_str(), none.stderr.as_str()), (Some(1), "", ""), "{none:?}");

    routing_file(&case, "[patterns]\nwindows = ['']\n");
    let bad = asked("cargo test");
    assert_eq!((bad.code, bad.stdout.as_str()), (Some(2), ""), "{bad:?}");
    assert_eq!(
        lines(&bad.stderr),
        ["remote: .gate/routing.toml: patterns.windows[0] is empty"],
        "{bad:?}"
    );
}

#[test]
fn a_match_outside_a_worktree_of_a_repo_whose_file_has_its_patterns_cannot_answer() {
    let case = own_patterns_case("remote_match_elsewhere");
    let routing = json!({ "host": "builder@example", "repos": {"other": ["cargo test*"]}, "repoRouting": { "other": ["patterns"] } });
    write_remote_json(&case, &routing.to_string());

    let outcome = case.run(&["remote", "match", "other", "cargo test"]);

    assert_eq!((outcome.code, outcome.stdout.as_str()), (Some(3), ""), "{outcome:?}");
    assert_eq!(
        lines(&outcome.stderr),
        ["remote: other's patterns are in its .gate/routing.toml; run this in a worktree of other"],
        "{outcome:?}"
    );
}

#[test]
fn remote_cmd_a_repos_edit_the_declared_patterns_shadow_says_so_by_its_builder_s_system() {
    let case = own_patterns_case("remote_cmd_repos_shadowed");
    let repo = repo(&case);
    let dry = "remote: dry run; nothing written";
    let top = ["add", "repos", &repo, "x*", "--dry-run"];
    let on_mac = [&top[..], &["--builder", "mac@example"]].concat();
    let shadowed = |label: &str| format!("remote: {label}.{repo}: no effect in this worktree, whose .gate/routing.toml declares its own list");

    routing_file(&case, "[patterns]\nwindows = []\n");
    assert_eq!(last_line(&case, &top), shadowed("repos"));
    assert_eq!(last_line(&case, &on_mac), dry, "no macOS list is declared");

    routing_file(&case, "[patterns]\nmacos = ['y*']\n");
    assert_eq!(last_line(&case, &top), dry, "no Windows list is declared");
    assert_eq!(last_line(&case, &on_mac), shadowed("builders[0].repos"));

    consent_to_kinds(&case, &["inputs"]);
    assert_eq!(last_line(&case, &on_mac), dry, "no consent");
}
