//! A commit stage run: the PC's head with the snapshot staged, its back commit, and the stage's own steps.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::calls::{ReadBack, gate_box, git, lines, payload};
use super::fixtures::{
    PAIR_KEY, after_checkout, after_checkout_start, back_none_said, command_record, field, has_ref, lines_starting, pair_payload, pair_snapshot,
    pair_tree, peak_commit_said, refused_line, run_box, run_box_with_seams, sibling_bare, snapshot, spawned_pid, start_box, started_line,
    status_said, wait_until_gone,
};
use crate::support::{Case, FAKE_TOOL, Outcome, box_payload, shown};

/// Readies a commit-stage run of `payload` as the PC sends one: commits `head` in the case's source repository as the
/// PC's HEAD, then stages `staged` over it ([`staged_snapshot`]). The PC's HEAD and the snapshot.
fn commit_stage_snapshot(case: &Case, payload: &mut Value, head: &[(&str, &str)], staged: &[(&str, &str)]) -> (String, String) {
    let head_commit = snapshot(case, payload, head);
    let snapshot_commit = staged_snapshot(case, payload, &head_commit, staged);
    (head_commit, snapshot_commit)
}

/// Makes the main repo of `payload` a commit stage's on the PC's HEAD `head_commit`, the source repository's HEAD, as
/// the PC sends one: pushes it to `refs/gate-head/<key>`, stages `staged` over it and pushes a parentless commit of the
/// staged tree to `refs/gate/<key>`, recorded as the payload's `Snapshot`, with `CommitStage` true and `head_commit`
/// as its `Head`. The snapshot.
fn staged_snapshot(case: &Case, payload: &mut Value, head_commit: &str, staged: &[(&str, &str)]) -> String {
    let source = case.folder().join("source");
    let source = source.to_str().expect("the case folder is Unicode");
    let (bare, key) = (field(payload, "Bare").to_owned(), field(payload, "Key").to_owned());
    git(&["-C", source, "push", "-q", "--force", &bare, &format!("HEAD:refs/gate-head/{key}")]);
    for (name, content) in staged {
        let file = Path::new(source).join(name);
        fs::create_dir_all(file.parent().expect("a file has a folder")).expect("the file's folder can be made");
        fs::write(file, content).expect("a staged file can be written");
    }
    git(&["-C", source, "add", "-A"]);
    let tree = git(&["-C", source, "write-tree"]);
    let mut commit_tree = vec!["-C", source];
    commit_tree.extend(SUITE_IDENTITY);
    commit_tree.extend(["commit-tree", &tree, "-m", "snapshot"]);
    let snapshot_commit = git(&commit_tree);
    git(&[
        "-C",
        source,
        "push",
        "-q",
        "--force",
        &bare,
        &format!("{snapshot_commit}:refs/gate/{key}"),
    ]);
    payload["Snapshot"] = json!(snapshot_commit);
    payload["CommitStage"] = json!(true);
    payload["Head"] = json!(head_commit);
    snapshot_commit
}

/// The identity a suite commit is made with.
const SUITE_IDENTITY: [&str; 4] = ["-c", "user.name=gate suite", "-c", "user.email=suite@example.invalid"];

/// The `refs/gate-head` refs the repository of the tree `tree` holds, one per line; empty when it holds none.
fn gate_head_refs(tree: &str) -> String {
    git(&["-C", tree, "for-each-ref", "refs/gate-head"])
}

#[test]
fn a_commit_stage_run_sees_the_pc_s_head_with_the_snapshot_staged() {
    let case = Case::new("box_run_commit_stage_head");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [
        ("stage.cmd", "@git rev-parse HEAD\r\n@git diff --cached --name-only\r\n"),
        ("a.txt", "a\n"),
    ];
    let staged = [("a.txt", "b\n"), ("s.txt", "s\n")];
    let (head, _) = commit_stage_snapshot(&case, &mut payload, &head, &staged);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{head}\na.txt\ns.txt\n"),
        "HEAD is the PC's, the staged names are the snapshot's"
    );
    assert_eq!(gate_head_refs(field(&payload, "Work")), "", "no PC head ref stays in the tree");
}

#[test]
fn a_commit_stage_run_resets_to_its_head_whatever_the_head_ref_names() {
    let case = Case::new("box_run_commit_stage_moved_ref");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [("stage.cmd", "@git rev-parse HEAD\r\n"), ("a.txt", "a\n")];
    let (head, _) = commit_stage_snapshot(&case, &mut payload, &head, &[("a.txt", "b\n")]);
    let source = case.folder().join("source");
    let source = source.to_str().expect("the case folder is Unicode");
    let mut later = vec!["-C", source];
    later.extend(SUITE_IDENTITY);
    later.extend(["commit", "-q", "--allow-empty", "-m", "later"]);
    git(&later);
    let moved = format!("HEAD:refs/gate-head/{}", field(&payload, "Key"));
    git(&["-C", source, "push", "-q", "--force", field(&payload, "Bare"), &moved]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{head}\n"), "HEAD is the payload's Head, not the ref's later tip");
    assert_eq!(gate_head_refs(field(&payload, "Work")), "", "no PC head ref stays in the tree");
}

#[test]
fn a_commit_stage_run_s_back_commit_is_parented_on_the_snapshot() {
    let case = Case::new("box_run_commit_stage_back");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [("stage.cmd", "@echo changed>s.txt\r\n@git add s.txt\r\n"), ("a.txt", "a\n")];
    let (_, snapshot) = commit_stage_snapshot(&case, &mut payload, &head, &[("s.txt", "s\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_eq!(
        git(&[&bare, "rev-parse", "refs/gate-back/k^@"]),
        snapshot,
        "the snapshot is the back commit's only parent"
    );
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:s.txt"]), "changed");
}

#[test]
fn a_commit_stage_run_that_changes_nothing_leaves_no_back_commit() {
    let case = Case::new("box_run_commit_stage_unchanged");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("a.txt", "b\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !has_ref(&payload, "refs/gate-back/k"),
        "a tree the command left as the snapshot gets no back commit"
    );
}

#[test]
fn a_commit_stage_run_whose_head_commit_was_not_sent_is_refused_layout_before_its_command() {
    let case = Case::new("box_run_commit_stage_no_head");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("a.txt", "b\n")]);
    payload["Head"] = json!("d".repeat(40));

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    assert_eq!(
        after_checkout_start(&payload, &outcome.stderr),
        format!(
            "{}\ngate: remote commit stage: the PC's HEAD dddddddd was not sent\n",
            refused_line(&payload, "layout")
        )
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "no back commit");
}

/// A `.gate/stage.toml` declaring the one command `words`, each a TOML literal string, with `rest` after it.
fn stage_toml(words: &[&str], rest: &str) -> String {
    let words: Vec<String> = words.iter().map(|word| format!("'{word}'")).collect();
    format!("commands = [[{}]]\n{rest}", words.join(", "))
}

/// Asserts `outcome` is a refusal of the commit stage `payload` before its command: its `said` lines in order, then the
/// tag and its explanatory line together, with no command and no back commit.
fn assert_stage_prep_refused(payload: &Value, outcome: &Outcome, said: &[&str]) {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    let stderr = after_checkout(payload, &outcome.stderr);
    let refusal = format!(
        "{}\ngate: the stage's preparation failed on this builder; the hooks will not run here\n",
        refused_line(payload, "tools")
    );
    let tagged = stderr.find(&refusal);
    assert!(tagged.is_some(), "the tag and its line come together: {stderr:?}");
    let before = lines(stderr.get(..tagged.unwrap_or_default()).unwrap_or_default());
    let mut from = 0;
    for line in said {
        let at = before.iter().skip(from).position(|found| found == line);
        assert!(at.is_some(), "{line:?} is said, in order, before the tag: {stderr:?}");
        from += at.unwrap_or_default() + 1;
    }
    assert!(!stderr.contains(&started_line(payload)), "the command never started: {stderr:?}");
    assert!(!has_ref(payload, "refs/gate-back/k"), "no back commit");
}

#[test]
fn a_commit_stage_runs_the_repo_s_stage_prep_before_its_command() {
    let case = Case::new("box_run_stage_prep");
    let marker = shown(&case.folder().join("prep-marker"));
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let shows_marker = format!("@type \"{marker}\"\r\n");
    let head = [("stage.cmd", shows_marker.as_str()), ("a.txt", "a\n")];
    let prep = stage_toml(&[FAKE_TOOL, "mark", &marker], "");
    commit_stage_snapshot(&case, &mut payload, &head, &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "run\n", "the command read what the preparation wrote");
    let words = format!("{FAKE_TOOL} mark {marker}");
    let said = lines(&outcome.stderr);
    let running = format!("gate: remote stage prep: running {words}");
    let passed = format!("gate: remote stage prep: {words} passed in ");
    let start = started_line(&payload);
    let running = said.iter().position(|line| *line == running);
    let passed = said
        .iter()
        .position(|line| line.strip_prefix(passed.as_str()).is_some_and(|rest| rest.ends_with(" s")));
    let started = said.iter().position(|line| *line == start);
    assert!(
        matches!((running, passed, started), (Some(running), Some(passed), Some(started)) if running < passed && passed < started),
        "running, then passed, then the start marker: {outcome:?}"
    );
    assert_eq!(
        lines_starting(&outcome, "gate-remote-status:"),
        [status_said(&payload, 0)],
        "the run's command's status line alone; the stage preparation says none: {outcome:?}"
    );
    let _ = peak_commit_said(&outcome, &payload);
}

#[test]
fn a_commit_stage_whose_stage_prep_fails_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_fails");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = format!("gate: remote stage prep failed: {FAKE_TOOL} exit 3 exited 3");
    assert_stage_prep_refused(&payload, &outcome, &[&failed]);
    assert!(!command_record(&payload).exists(), "a prep that exited leaves no record: {outcome:?}");
}

#[test]
fn a_stage_prep_that_cannot_start_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_no_program");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&["no-such-program-of-a-stage-prep"], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = "gate: remote stage prep failed: no-such-program-of-a-stage-prep could not start (status 127)";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

#[test]
fn a_stage_prep_stops_at_its_first_failing_command() {
    let case = Case::new("box_run_stage_prep_first_fails");
    let second = case.folder().join("second");
    let word = shown(&second);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = format!("commands = [['{FAKE_TOOL}', 'exit', '3'], ['{FAKE_TOOL}', 'mark', '{word}']]\n");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = format!("gate: remote stage prep failed: {FAKE_TOOL} exit 3 exited 3");
    assert_stage_prep_refused(&payload, &outcome, &[&failed]);
    assert!(!second.exists(), "the second command never ran: {outcome:?}");
}

#[test]
fn a_stage_prep_says_no_start_marker_before_a_refusal() {
    let case = Case::new("box_run_stage_prep_no_marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let marker = started_line(&payload);
    assert!(!outcome.stdout.contains(&marker), "{outcome:?}");
    assert!(!outcome.stderr.contains(&marker), "{outcome:?}");
}

/// The run of a stage whose preparation is the one command `words`, with `a.txt` in the snapshot.
fn stage_prep_changing(case: &Case, words: &[&str]) -> (Value, Outcome) {
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(words, "");
    commit_stage_snapshot(case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);
    let outcome = run_box(case, &payload);
    (payload, outcome)
}

#[test]
fn a_stage_prep_that_changes_a_tracked_file_in_the_tree_is_refused() {
    let case = Case::new("box_run_stage_prep_tracked");
    let (payload, outcome) = stage_prep_changing(&case, &[FAKE_TOOL, "write", "a.txt", "changed"]);

    let failed = "gate: remote stage prep failed: it changed 1 file(s) in the tree, first a.txt";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

#[test]
fn a_stage_prep_that_adds_an_untracked_file_in_the_tree_is_refused() {
    let case = Case::new("box_run_stage_prep_untracked");
    let (payload, outcome) = stage_prep_changing(&case, &[FAKE_TOOL, "write", "new.txt", "new"]);

    let failed = "gate: remote stage prep failed: it changed 1 file(s) in the tree, first new.txt";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

#[test]
fn a_stage_prep_may_write_ignored_files() {
    let case = Case::new("box_run_stage_prep_ignored");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [(".gitignore", "obj/\n"), ("stage.cmd", "@type obj\\made.txt\r\n")];
    let prep = stage_toml(&[FAKE_TOOL, "write", "obj/made.txt", "kept"], "");
    commit_stage_snapshot(&case, &mut payload, &head, &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "kept\n", "the ignored file reached the command");
}

/// A stop ends the run: the PC must not take it for a failed preparation and run the hooks itself.
#[test]
fn a_stop_during_a_stage_prep_ends_the_run_with_no_refusal() {
    let case = Case::new("box_run_stage_prep_stopped");
    let never = shown(&case.folder().join("never"));
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "spawn-wait", &never, "wait", &never], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);
    let running = start_box(&case, &payload);
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    wait_until_gone(helper);
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate-remote-refused:"), "{outcome:?}");
    assert!(!outcome.stderr.contains("stage prep failed"), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran\n"), "the command never ran: {outcome:?}");
}

#[test]
fn a_commit_stage_with_a_bad_stage_toml_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_bad_file");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let staged = [(".gate/stage.toml", "commands = [[]]\nextra = 1\n")];
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &staged);

    let outcome = run_box(&case, &payload);

    assert_stage_prep_refused(
        &payload,
        &outcome,
        &[
            "gate: remote stage prep failed: .gate/stage.toml: commands[0] is empty",
            "gate: remote stage prep failed: .gate/stage.toml: extra is not a key (commands, timeout)",
        ],
    );
}

#[test]
fn a_commit_stage_with_git_in_stage_toml_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_git");
    let marker = case.folder().join("made-by-git");
    let word = shown(&marker);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&["git", "init", "-q", &word], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = "gate: remote stage prep failed: .gate/stage.toml: command 1 starts with git, which a routed run never sends";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
    assert!(!marker.exists(), "git never ran: {outcome:?}");
}

#[test]
fn an_ordinary_run_never_reads_stage_toml() {
    let case = Case::new("box_run_stage_prep_ordinary");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), (".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "ran\n");
    assert!(!outcome.stderr.contains("stage prep"), "{outcome:?}");
}

#[test]
fn a_prek_run_naming_its_files_runs_the_repo_s_stage_prep_before_its_command() {
    let case = Case::new("box_run_stage_prep_prek");
    let marker = shown(&case.folder().join("prep-marker"));
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run", "--all-files"]);
    let shows_marker = format!("@type \"{marker}\"\r\n");
    let prep = stage_toml(&[FAKE_TOOL, "mark", &marker], "");
    snapshot(
        &case,
        &mut payload,
        &[("prek.cmd", shows_marker.as_str()), ("a.txt", "a\n"), (".gate/stage.toml", &prep)],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "run\n", "the command read what the preparation wrote");
    let words = format!("{FAKE_TOOL} mark {marker}");
    let said = lines(&outcome.stderr);
    let running = format!("gate: remote stage prep: running {words}");
    let passed = format!("gate: remote stage prep: {words} passed in ");
    let start = started_line(&payload);
    let running = said.iter().position(|line| *line == running);
    let passed = said
        .iter()
        .position(|line| line.strip_prefix(passed.as_str()).is_some_and(|rest| rest.ends_with(" s")));
    let started = said.iter().position(|line| *line == start);
    assert!(
        matches!((running, passed, started), (Some(running), Some(passed), Some(started)) if running < passed && passed < started),
        "running, then passed, then the start marker: {outcome:?}"
    );
}

#[test]
fn a_prek_run_naming_its_files_whose_stage_prep_fails_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_prek_fails");
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run", "--all-files"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    snapshot(
        &case,
        &mut payload,
        &[("prek.cmd", "@exit /b 0\r\n"), ("a.txt", "a\n"), (".gate/stage.toml", &prep)],
    );

    let outcome = run_box(&case, &payload);

    let failed = format!("gate: remote stage prep failed: {FAKE_TOOL} exit 3 exited 3");
    assert_stage_prep_refused(&payload, &outcome, &[&failed]);
}

#[test]
fn a_prek_run_naming_no_files_never_reads_stage_toml() {
    let case = Case::new("box_run_stage_prep_prek_no_files");
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    snapshot(
        &case,
        &mut payload,
        &[("prek.cmd", "@exit /b 0\r\n"), ("a.txt", "a\n"), (".gate/stage.toml", &prep)],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("stage prep"), "{outcome:?}");
}

#[test]
fn a_prek_run_from_a_subfolder_runs_the_root_s_stage_prep_in_the_root() {
    let case = Case::new("box_run_stage_prep_prek_subfolder");
    let marker = shown(&case.folder().join("prep-marker"));
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run", "--all-files"]);
    payload["Subfolder"] = json!("web");
    let stage = format!("@cd>\"{marker}\"\r\n");
    let shows_marker = format!("@type \"{marker}\"\r\n");
    let prep = stage_toml(&[r".\stage.cmd"], "");
    snapshot(
        &case,
        &mut payload,
        &[
            ("web/prek.cmd", shows_marker.as_str()),
            ("stage.cmd", stage.as_str()),
            (".gate/stage.toml", &prep),
        ],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.trim().eq_ignore_ascii_case(field(&payload, "Work")),
        "the preparation ran in the main repo's tree: {outcome:?}"
    );
}

/// Runs a stage whose preparation waits for a file nothing makes under `rest` of its `.gate/stage.toml` and `timeout`
/// of the run, the box's clock running with wall time; the payload, the outcome and the preparation's words.
fn stage_prep_killed(case: &Case, rest: &str, timeout: Option<u64>) -> (Value, Outcome, String) {
    let never = shown(&case.folder().join("never"));
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "ran"]);
    if let Some(timeout) = timeout {
        payload["Timeout"] = json!(timeout);
    }
    let prep = stage_toml(&[FAKE_TOOL, "wait", &never], rest);
    commit_stage_snapshot(case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);
    let outcome = run_box_with_seams(case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);
    (payload, outcome, format!("{FAKE_TOOL} wait {never}"))
}

/// The box's own budget ends the preparation; the step it runs would wait far longer for a file nothing makes.
#[test]
fn a_stage_prep_past_its_timeout_is_refused() {
    let case = Case::new("box_run_stage_prep_timeout");
    let (payload, outcome, words) = stage_prep_killed(&case, "timeout = 1\n", None);

    let past = format!("gate: remote stage prep failed: {words} ran past its budget of 1 s");
    assert_stage_prep_refused(&payload, &outcome, &[&past]);
    assert!(
        lines_starting(&outcome, "gate-remote-killed:").is_empty(),
        "no kill tag before the refusal: {outcome:?}"
    );
}

#[test]
fn a_killed_stage_prep_leaves_the_interrupted_record() {
    let case = Case::new("box_run_stage_prep_record");
    let (payload, outcome, _) = stage_prep_killed(&case, "timeout = 1\n", None);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(command_record(&payload).exists(), "the next run clears what it left: {outcome:?}");
}

#[test]
fn a_stage_prep_budget_is_a_third_of_the_run_s_ceiling() {
    let case = Case::new("box_run_stage_prep_third");
    let (payload, outcome, words) = stage_prep_killed(&case, "timeout = 600\n", Some(3));

    let past = format!("gate: remote stage prep failed: {words} ran past its budget of 1 s");
    assert_stage_prep_refused(&payload, &outcome, &[&past]);
}

#[test]
fn a_commit_stage_pair_run_resets_only_the_main_repo() {
    let case = Case::new("box_run_commit_stage_pair");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", lib)]);
    staged_snapshot(&case, &mut payload, &commits[0], &[("a.txt", "b\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let app = pair_tree(&payload, "app");
    assert_eq!(git(&["-C", &app, "rev-parse", "HEAD"]), commits[0], "the main repo's HEAD is the PC's");
    assert_eq!(
        git(&["-C", &pair_tree(&payload, "lib"), "rev-parse", "HEAD"]),
        commits[1],
        "the sibling's HEAD stays its snapshot"
    );
    assert_eq!(gate_head_refs(&app), "", "no PC head ref stays in the main repo's tree");
}

#[test]
fn a_stage_prep_that_changes_a_sibling_tree_is_refused() {
    let case = Case::new("box_run_stage_prep_sibling");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", lib)]);
    let prep = stage_toml(&[FAKE_TOOL, "write", "../lib/b.txt", "changed"], "");
    staged_snapshot(&case, &mut payload, &commits[0], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = "gate: remote stage prep failed: it changed 1 file(s) in the tree, first ../lib/b.txt";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

/// git in a case's command script, with an identity and no signing.
const SCRIPT_GIT: &str = "@git -c user.name=suite -c user.email=suite@example.invalid -c commit.gpgsign=false";

/// Runs `script` as the routed command over a snapshot holding it and `a.txt`; the payload, the snapshot and the
/// outcome, checked to have passed.
fn ran_script(case: &Case, script: &str) -> (Value, String, Outcome) {
    let mut payload = box_payload(case, "k", &[r".\move.cmd"]);
    let snapshot = snapshot(case, &mut payload, &[("move.cmd", script), ("a.txt", "a\n")]);
    let outcome = run_box(case, &payload);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    (payload, snapshot, outcome)
}

/// Whether the run of `outcome` said exactly the line `line` on stderr.
fn said_line(outcome: &Outcome, line: &str) -> bool {
    outcome.stderr.lines().any(|said| said == line)
}

#[test]
fn a_command_that_commits_and_leaves_more_brings_all_of_it_back() {
    let case = Case::new("box_run_commit_and_more_back");
    let script = format!("@echo changed>a.txt\r\n@git add a.txt\r\n{SCRIPT_GIT} commit -q --no-verify -m moved\r\n@echo x>new.txt\r\n");

    let (payload, snapshot, outcome) = ran_script(&case, &script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_eq!(
        git(&[&bare, "rev-parse", "refs/gate-back/k^@"]),
        snapshot,
        "the back commit's only parent is the snapshot"
    );
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:a.txt"]), "changed");
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:new.txt"]), "x");
    assert!(said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
}

#[test]
fn a_command_that_commits_everything_brings_it_back() {
    let case = Case::new("box_run_commit_all_back");
    let script = format!("@echo changed>a.txt\r\n@echo x>new.txt\r\n@git add -A\r\n{SCRIPT_GIT} commit -q --no-verify -m all\r\n");

    let (payload, snapshot, outcome) = ran_script(&case, &script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert!(has_ref(&payload, "refs/gate-back/k"), "a back commit: {outcome:?}");
    assert_eq!(git(&[&bare, "rev-parse", "refs/gate-back/k^@"]), snapshot);
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:a.txt"]), "changed");
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:new.txt"]), "x");
    assert!(said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
}

#[test]
fn a_command_that_commits_and_reverts_brings_nothing_back() {
    let case = Case::new("box_run_commit_revert_back");
    let script = format!("@echo changed>a.txt\r\n{SCRIPT_GIT} commit -q --no-verify -am moved\r\n{SCRIPT_GIT} revert --no-edit HEAD >nul\r\n");

    let (payload, _, outcome) = ran_script(&case, &script);

    assert!(!has_ref(&payload, "refs/gate-back/k"), "no back commit: {outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_left_line(None)), "{outcome:?}");
}

#[test]
fn a_command_that_leaves_another_commit_says_its_changes_stay() {
    let case = Case::new("box_run_other_commit_back");
    let script = format!("@git checkout -q --orphan other\r\n@echo other>a.txt\r\n@git add -A\r\n{SCRIPT_GIT} commit -q --no-verify -m other\r\n");

    let (payload, snapshot, outcome) = ran_script(&case, &script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_ne!(git(&[&bare, "rev-parse", "refs/gate-back/k^@"]), snapshot, "not made on the snapshot");
    assert!(said_line(&outcome, &gate_wire::back_left_line(None)), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
}

#[test]
fn a_command_on_an_unborn_branch_gets_a_back_commit_with_no_parent() {
    let case = Case::new("box_run_unborn_back");
    let script = "@git checkout -q --orphan other\r\n@echo changed>a.txt\r\n";

    let (payload, _, outcome) = ran_script(&case, script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert!(has_ref(&payload, "refs/gate-back/k"), "a back commit: {outcome:?}");
    assert_eq!(git(&[&bare, "rev-parse", "refs/gate-back/k^@"]), "", "it has no parent");
    assert!(said_line(&outcome, &gate_wire::back_left_line(None)), "{outcome:?}");
    assert!(!said_line(&outcome, &back_none_said(&payload)), "{outcome:?}");
}

/// Runs `script` as the routed command of the pair `app` and `lib`, `app` holding it and `lib` holding `b.txt`; the
/// payload, the snapshots (the main first) and the outcome, checked to have passed.
fn ran_pair_script(case: &Case, script: &str) -> (Value, Vec<String>, Outcome) {
    let mut payload = pair_payload(case, &["lib"], &[r".\move.cmd"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(case, &mut payload, &[("move.cmd", script)], &[("lib", lib)]);
    let outcome = run_box(case, &payload);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    (payload, commits, outcome)
}

#[test]
fn a_pair_run_whose_sibling_is_left_unborn_still_names_both_back_commits() {
    let case = Case::new("box_run_pair_sibling_unborn");
    let script = "@echo x>new.txt\r\n@git -C ..\\lib checkout -q --orphan other\r\n@echo y>..\\lib\\made.txt\r\n";

    let (payload, _, outcome) = ran_pair_script(&case, script);

    let back = format!("refs/gate-back/{PAIR_KEY}");
    let app = format!("--git-dir={}", field(&payload, "Bare"));
    let lib = format!("--git-dir={}", sibling_bare(&payload, "lib"));
    let lib_back = git(&[&lib, "rev-parse", &back]);
    let app_back = git(&[&app, "rev-parse", &back]);
    let named = gate_wire::back_commits_line(&[("app", Some(&app_back)), ("lib", Some(&lib_back))]);
    assert!(said_line(&outcome, &named), "{outcome:?}");
    assert_eq!(git(&[&lib, "rev-parse", &format!("{back}^@")]), "", "the sibling's has no parent");
    assert!(said_line(&outcome, &gate_wire::back_left_line(Some("lib"))), "{outcome:?}");
}

#[test]
fn a_pair_run_with_one_repo_left_elsewhere_says_only_that_line() {
    let case = Case::new("box_run_pair_one_left");
    let script = format!(
        "@echo changed>move.txt\r\n@git add move.txt\r\n{SCRIPT_GIT} commit -q --no-verify -m app\r\n\
         @git -C ..\\lib checkout -q --orphan other\r\n@echo y>..\\lib\\b.txt\r\n@git -C ..\\lib add -A\r\n\
         {SCRIPT_GIT} -C ..\\lib commit -q --no-verify -m lib\r\n"
    );

    let (_, _, outcome) = ran_pair_script(&case, &script);

    assert!(said_line(&outcome, &gate_wire::back_left_line(Some("lib"))), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_left_line(Some("app"))), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(Some("app"))), "{outcome:?}");
}

#[test]
fn a_pair_run_whose_sibling_commits_everything_brings_both_back() {
    let case = Case::new("box_run_pair_sibling_commits");
    let mut payload = pair_payload(&case, &["lib"], &[r".\move.cmd"]);
    let script =
        format!("@echo x>new.txt\r\n@echo y>..\\lib\\made.txt\r\n@git -C ..\\lib add -A\r\n{SCRIPT_GIT} -C ..\\lib commit -q --no-verify -m lib\r\n");
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(&case, &mut payload, &[("move.cmd", &script)], &[("lib", lib)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let parents = format!("refs/gate-back/{PAIR_KEY}^@");
    let app = format!("--git-dir={}", field(&payload, "Bare"));
    let lib = format!("--git-dir={}", sibling_bare(&payload, "lib"));
    assert_eq!(git(&[&app, "rev-parse", &parents]), commits[0]);
    assert_eq!(git(&[&lib, "rev-parse", &parents]), commits[1]);
    assert_eq!(git(&[&lib, "show", &format!("refs/gate-back/{PAIR_KEY}:made.txt")]), "y");
    assert!(said_line(&outcome, &gate_wire::back_uncommitted_line(Some("lib"))), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(Some("app"))), "{outcome:?}");
}
