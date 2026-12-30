//! The back commits of a pair's repositories, and the layout record of the work folder.

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::calls::{gate_box, git, git_folder, lines, passed, path_for_run, payload};
use super::fixtures::{
    PAIR_KEY, after_checkout, back_none_said, changing_pair, changing_two_of_three, changing_two_of_three_after, entries_of, field, has_ref,
    has_ref_in, is_gone, is_real_folder, lines_starting, pair_payload, pair_snapshot, pair_tree, renamed, run_box, run_box_with_path,
    run_box_with_seams, sibling_bare, snapshot, started_line,
};
use crate::support::{Case, FAKE_TOOL, Outcome, box_payload, shown, wait_until_closed};

#[test]
fn box_run_clears_a_stale_sibling_back_ref_when_the_fetch_fails() {
    let case = Case::new("box_run_clears_stale_sibling_back_ref");
    let (payload, commits) = changing_pair(&case);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run passes");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    let lib_bare = sibling_bare(&payload, "lib");
    let lib_git = format!("--git-dir={lib_bare}");
    git(&[&lib_git, "update-ref", &back, &commits[1]]);
    git(&[&lib_git, "update-ref", "-d", &format!("refs/gate/{PAIR_KEY}")]);
    assert!(has_ref(&payload, &back), "the first run left the main repo's back commit");

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_ne!(outcome.code, Some(0), "the sibling's fetch fails: {outcome:?}");
    assert!(outcome.stderr.contains("gate: remote fetch lib failed"), "{outcome:?}");
    assert!(!has_ref_in(&lib_bare, &back), "the sibling's stale back ref is gone");
    assert!(!has_ref(&payload, &back), "and the main repo's");
}

#[test]
fn box_run_that_fails_a_sibling_s_push_leaves_no_back_ref_in_either_bare() {
    let case = Case::new("box_run_sibling_push_fails");
    // The command first prints a line that looks like the box's own back commits line.
    let payload = changing_two_of_three_after(&case, &format!("@>&2 echo {}\r\n", forged_back_commits()));
    let stub = case.folder().join("stub-git");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("git.cmd"),
        format!(
            concat!(
                "@echo off\r\n",
                "echo %*| findstr /c:\" push \" >nul || goto real\r\n",
                "echo %*| findstr /i /c:\"lib.git\" >nul || goto real\r\n",
                "exit /b 1\r\n:real\r\n\"{}\" %*\r\n",
            ),
            shown(&git_folder().join("git.exe"))
        ),
    )
    .expect("the git stub can be written");

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote sync-back failed: push lib failed (status 1)"),
        "{outcome:?}"
    );
    let back = format!("refs/gate-back/{PAIR_KEY}");
    assert!(!has_ref(&payload, &back), "the main repo's pushed back ref is deleted");
    assert!(!has_ref_in(&sibling_bare(&payload, "lib"), &back), "the sibling has none");
    let said = lines_starting(&outcome, BACK_COMMITS);
    assert_eq!(
        said.first().copied(),
        Some(forged_back_commits().as_str()),
        "the command's line came: {outcome:?}"
    );
    assert_eq!(
        said.last().copied(),
        Some(BACK_COMMITS_FAILED),
        "the box's failed line is the last: {outcome:?}"
    );
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let failed_at = lines.iter().rposition(|line| *line == BACK_COMMITS_FAILED);
    let push_at = lines
        .iter()
        .position(|line| *line == "gate: remote sync-back failed: push lib failed (status 1)");
    assert!(failed_at < push_at, "the box says failed before its failure line: {outcome:?}");
}

/// What every back commits line starts with.
const BACK_COMMITS: &str = "gate: remote back commits: ";
/// The box's back commits line for a pair run whose back commits failed or were never made.
const BACK_COMMITS_FAILED: &str = "gate: remote back commits: failed";

/// A back commits line a command prints to pass for the box's, naming the pair `app`, `lib` and `tools`.
fn forged_back_commits() -> String {
    format!("{BACK_COMMITS}app {}, lib {}, tools none", "a".repeat(40), "b".repeat(40))
}

#[test]
fn box_pair_run_that_ends_before_its_command_says_its_back_commits_failed() {
    let case = Case::new("box_pair_run_subfolder_missing");
    let mut payload = changing_two_of_three(&case);
    payload["Subfolder"] = json!("nope");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        format!("gate: remote subfolder nope does not exist in the snapshot\n{BACK_COMMITS_FAILED}\n"),
        "{outcome:?}"
    );
}

#[test]
fn box_pair_run_whose_command_the_ceiling_kills_says_its_back_commits_failed() {
    let case = Case::new("box_pair_run_ceiling_kill");
    let forged = forged_back_commits();
    let mut payload = pair_payload(&case, &["lib", "tools"], &[FAKE_TOOL, "err", &forged, "sleep", "600000"]);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    pair_snapshot(
        &case,
        &mut payload,
        &[("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")]), ("tools", &[("c.txt", "tools\n")])],
    );

    // The whole machine free, so the clock runs with wall time however loaded the machine running the case is.
    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let said = lines_starting(&outcome, BACK_COMMITS);
    assert_eq!(said.first().copied(), Some(forged.as_str()), "the command's line came: {outcome:?}");
    assert_eq!(
        said.last().copied(),
        Some(BACK_COMMITS_FAILED),
        "the box's failed line is the last: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_with_a_pair_names_each_repo_s_back_commit() {
    let case = Case::new("box_run_pair_names_back_commits");
    let payload = changing_two_of_three(&case);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    let main = git(&[&format!("--git-dir={}", field(&payload, "Bare")), "rev-parse", &back]);
    let lib = git(&[&format!("--git-dir={}", sibling_bare(&payload, "lib")), "rev-parse", &back]);
    let line = format!("gate: remote back commits: app {main}, lib {lib}, tools none");
    assert_eq!(
        lines(&outcome.stderr).iter().filter(|said| **said == line).count(),
        1,
        "one line names each repo's back commit: {outcome:?}"
    );
}

#[test]
fn box_run_whose_command_changes_nothing_says_its_back_commit_was_not_made() {
    let case = Case::new("box_run_nothing_changed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran there"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let back_none = back_none_said(&payload);
    assert_eq!(
        lines(&outcome.stderr).iter().filter(|said| **said == back_none.as_str()).count(),
        1,
        "one line says the back commit was not made: {outcome:?}"
    );
}

#[test]
fn box_run_whose_command_changes_a_file_says_no_back_commit_none_line() {
    let case = Case::new("box_run_file_changed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran there"]);
    // The file the command writes inside the work folder, which is what makes its back commit.
    let made = shown(&Path::new(field(&payload, "Work")).join("made-on-box.txt"));
    payload["Command"] = json!([FAKE_TOOL, "mark", made]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "the command changed a file: {outcome:?}"
    );
}

#[test]
fn a_box_run_replaces_the_folder_mark_with_its_folder() {
    let case = Case::new("box_run_folder_mark");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "{gate-folder}/a.txt"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let expected = format!("{}/a.txt", field(&payload, "Work"));
    assert!(outcome.stdout.contains(&expected), "the word starts with the run's folder: {outcome:?}");
    assert!(!outcome.stdout.contains("{gate-folder}"), "{outcome:?}");
}

#[test]
fn box_run_with_a_pair_says_no_back_commit_none_line() {
    let case = Case::new("box_run_pair_no_none_line");
    let (payload, _) = changing_pair(&case);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "a pair says its own line: {outcome:?}"
    );
}

/// A pair whose command changes nothing in either repo says the pair's line naming both `none`, and no single-repo
/// `none` line beside it.
#[test]
fn box_run_with_a_pair_that_changes_nothing_says_both_none() {
    let case = Case::new("box_run_pair_nothing_changed");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran there"]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "main\n")], &[("lib", &[("b.txt", "lib\n")])]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = "gate: remote back commits: app none, lib none";
    assert_eq!(
        lines(&outcome.stderr).iter().filter(|line| **line == said).count(),
        1,
        "one line names both repos as none: {outcome:?}"
    );
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "a pair says its own line: {outcome:?}"
    );
}

#[test]
fn box_run_with_the_same_siblings_in_another_order_keeps_the_work_folder() {
    let case = Case::new("box_run_same_siblings_other_order");
    let mut payload = pair_payload(&case, &["lib", "tools"], &[FAKE_TOOL, "exit", "0"]);
    pair_snapshot(
        &case,
        &mut payload,
        &[("a.txt", "main\n")],
        &[
            ("lib", &[("b.txt", "lib\n"), (".gitignore", "out/\n")]),
            ("tools", &[("c.txt", "tools\n")]),
        ],
    );
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    let marker = Path::new(&pair_tree(&payload, "lib")).join(r"out\marker.txt");
    fs::create_dir_all(marker.parent().expect("the marker has a folder")).expect("the build output folder can be made");
    fs::write(&marker, "built").expect("the marker can be written");
    let mut reordered = renamed(&payload, 1);
    reordered["Pair"] = json!({"Leaf": "app", "Siblings": ["tools", "lib"]});

    let outcome = run_box(&case, &reordered);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker.exists(), "the same siblings in another order clear nothing");
}

#[test]
fn preflight_of_one_repo_leaves_a_work_folder_laid_out_for_a_pair_alone() {
    let case = Case::new("preflight_one_repo_on_a_pair_folder");
    let (pair, _) = changing_pair(&case);
    assert_eq!(run_box(&case, &pair).code, Some(0), "the pair run lays out the work folder");
    let mut single = renamed(&pair, 1);
    let object = single.as_object_mut().expect("the payload is an object");
    object.remove("Pair");
    object.remove("SiblingSnapshots");
    let work = PathBuf::from(field(&single, "Work"));

    for record in ["pair app lib", "changing"] {
        fs::write(format!("{}.layout", shown(&work)), record).expect("the layout record can be written");
        let outcome = gate_box(&case, "preflight", &self::payload(&single), None);

        passed(&outcome);
        assert_eq!(
            entries_of(&work),
            ["app", "lib"],
            "a record saying {record:?}: the preflight, holding no lock, makes nothing in the work folder: {outcome:?}"
        );
    }
}

#[test]
fn box_run_with_a_pair_never_touches_a_planted_work_git_folder() {
    let case = Case::new("box_run_pair_planted_work_git");
    let (payload, commits) = changing_pair(&case);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    let work = PathBuf::from(field(&payload, "Work"));
    let work_text = shown(&work);
    git(&["init", "-q", &work_text]);
    fs::write(work.join(r".git\canary.txt"), "keep").expect("the canary file can be written");
    let looked = || {
        let config = fs::read(work.join(r".git\config")).expect("the planted config can be read");
        let head = fs::read(work.join(r".git\HEAD")).expect("the planted HEAD can be read");
        (config, head, git(&["-C", &work_text, "for-each-ref"]))
    };
    let before = looked();

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(fs::read_to_string(work.join(r".git\canary.txt")).expect("the canary file stands"), "keep");
    assert_eq!(looked(), before, "the planted repository's config, HEAD and refs are untouched");
    assert!(
        !work.join(r".git\index").exists(),
        "no git call staged anything in the planted repository"
    );
    assert_eq!(
        git(&["-C", &pair_tree(&payload, "app"), "rev-parse", "HEAD"]),
        commits[0],
        "the main tree is at its snapshot"
    );
}

#[test]
fn box_run_with_a_pair_refuses_a_subfolder_into_a_sibling() {
    let case = Case::new("box_run_pair_subfolder_into_sibling");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    payload["Subfolder"] = json!(r"..\lib");
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains(r"gate: remote subfolder ..\lib is not a folder inside the work folder"),
        "{outcome:?}"
    );
    assert!(!marker.exists(), "the command never ran");
}

#[test]
fn box_run_of_one_repo_on_a_fresh_key_folder_writes_no_layout_record() {
    let case = Case::new("box_run_one_repo_no_layout_record");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let record = format!("{}.layout", field(&payload, "Work"));
    assert!(is_gone(Path::new(&record)), "no record: a run of one repo's layout needs none");
}

/// Why the run of `payload` was refused `layout`: what follows the owner's line, which follows the refusal tag; the
/// outcome refused before the start marker with 75.
fn layout_why(outcome: &Outcome, payload: &Value) -> String {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate-remote-started:"), "refused before the start marker");
    let said = lines(&outcome.stderr);
    let tag = format!("gate-remote-refused: {} layout", field(payload, "Nonce"));
    let refused = said.iter().position(|line| *line == tag).expect("the box says the layout tag");
    let line = format!("gate: not routed: the builder could not clear {PAIR_KEY}'s work folder: ");
    said.get(refused + 1)
        .and_then(|next| next.strip_prefix(line.as_str()))
        .expect("the owner's line follows the tag")
        .to_owned()
}

#[test]
fn box_run_with_a_folder_for_its_layout_record_refuses_with_layout() {
    let case = Case::new("box_run_layout_record_is_a_folder");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let record = PathBuf::from(format!("{}.layout", field(&payload, "Work")));
    fs::create_dir_all(&record).expect("a folder can take the record's name");

    let outcome = run_box(&case, &payload);

    let why = layout_why(&outcome, &payload);
    assert!(why.contains(&shown(&record)), "the line names the record it could not write: {why}");
    assert!(!marker.exists(), "the command never ran");
    assert!(is_real_folder(&record), "the folder at the record's name stands");
}

#[test]
fn box_run_that_cannot_write_a_tree_s_alternates_refuses_with_layout() {
    let case = Case::new("box_run_cannot_write_alternates");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    fs::remove_file(&marker).expect("the first run's marker can be removed");
    let alternates = Path::new(&pair_tree(&payload, "lib")).join(r".git\objects\info\alternates");
    fs::remove_file(&alternates).expect("the alternates file can be removed");
    fs::create_dir(&alternates).expect("a folder can take the alternates file's name");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(alternates.join("held.txt"))
        .expect("a file in it can be held");
    let again = renamed(&payload, 1);

    let outcome = run_box(&case, &again);

    let why = layout_why(&outcome, &again);
    assert!(why.contains(&shown(&alternates)), "the line names the alternates file: {why}");
    assert!(!marker.exists(), "the command never ran");
    drop(held);
}

#[test]
fn box_run_echoes_a_subfolder_with_control_characters_escaped() {
    let case = Case::new("box_run_subfolder_escaped");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    // One subfolder climbs out of the work folder and one is merely missing in the snapshot, so both refusal lines
    // that show the subfolder are checked; each holds ESC and CR/LF. The missing one is refused after the checkout.
    let subs = [
        (
            "..\\escape\u{1b}\r\n",
            r"..\escape\u{1b}\r\n",
            "is not a folder inside the work folder",
            false,
        ),
        ("missing\u{1b}\r\n", r"missing\u{1b}\r\n", "does not exist in the snapshot", true),
    ];
    for (sub, shown, refusal, checked_out) in subs {
        payload["Subfolder"] = json!(sub);

        let outcome = run_box(&case, &payload);

        assert_eq!(outcome.code, Some(2), "{sub:?}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{sub:?}");
        let said = if checked_out {
            after_checkout(&payload, &outcome.stderr)
        } else {
            outcome.stderr.as_str()
        };
        assert_eq!(
            said,
            format!("gate: remote subfolder {shown} {refusal}\n"),
            "{sub:?}: the refusal shows the subfolder with its control characters escaped"
        );
        assert!(
            !outcome.stderr.contains(['\u{1b}', '\r']),
            "{sub:?}: no raw control character of the subfolder reaches the client"
        );
    }
}

#[test]
fn box_run_echoes_a_command_word_with_control_characters_escaped() {
    let case = Case::new("box_run_command_word_escaped");
    let mut payload = box_payload(&case, "k", &[]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let work = Path::new(field(&payload, "Work"));
    // A bare word is looked for on PATH and found nowhere, so the refusal shows only the word; a relative word with a
    // separator is taken as written and read against the work folder, so the refusal shows the resolved path too. Both
    // hold ESC and CR/LF.
    let resolved = work
        .join("sub")
        .join("no-such-\u{1b}\r\n.exe")
        .to_string_lossy()
        .replace('\u{1b}', r"\u{1b}")
        .replace('\r', r"\r")
        .replace('\n', r"\n");
    let cases = [
        // A word the box cannot find is refused before the start marker; one whose launch fails, after it.
        (
            "gate-suite-no-such-\u{1b}\r\n-program".to_owned(),
            r"gate-suite-no-such-\u{1b}\r\n-program".to_owned(),
            String::new(),
            false,
        ),
        (
            "sub\\no-such-\u{1b}\r\n.exe".to_owned(),
            r"sub\no-such-\u{1b}\r\n.exe".to_owned(),
            format!(" ({resolved})"),
            true,
        ),
    ];
    for (word, shown, shown_resolved, marked) in cases {
        payload["Command"] = json!([word]);

        let outcome = run_box(&case, &payload);

        assert_eq!(outcome.code, Some(127), "{word:?}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{word:?}");
        let marker = format!("{}\n", started_line(&payload));
        let said = after_checkout(&payload, &outcome.stderr);
        let said = if marked {
            said.strip_prefix(&marker).expect("the marker comes first")
        } else {
            said
        };
        let line = said.strip_suffix('\n').expect("the refusal is one line");
        let prefix = format!("gate: could not start {shown}{shown_resolved}: ");
        assert!(
            line.starts_with(&prefix),
            "{word:?}: the refusal shows the word and the resolved path with their control characters escaped: {line:?}"
        );
        assert!(
            !line.contains(['\u{1b}', '\r']),
            "{word:?}: no raw control character of the word reaches the client"
        );
    }
}
