//! The cases of a run's sync back: its back commit, the back ref it is pushed to, and the lines that say so.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;

use gate_wire::{checkout_start_line, started_line};
use serde_json::json;

use crate::console::{Output, RecordingSink, Stream};
use crate::files::{Locked, take_lock};
use crate::git::test_program::{self, real_git};
use crate::run::run_along;

use super::{Case, KEY, NONCE, after_checkout, back_commits_said, decoded, err_of, free_watches, git, identity, own_path, shim_after_add, whole_run};

#[test]
fn a_run_says_the_checkout_start_and_done_lines_before_its_start_marker() {
    let case = Case::new("checkout-lines");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", "true"]));
    assert_eq!(status, 0, "{said:?}");
    let err: Vec<String> = said
        .iter()
        .filter(|(stream, _)| *stream == Stream::Err)
        .map(|(_, line)| line.clone())
        .collect();
    let start = checkout_start_line(NONCE);
    let started = err.iter().position(|line| *line == start).expect("the checkout's start line is said");
    let after = after_checkout(err.get(started..).unwrap_or_default());
    assert!(
        after.contains(&started_line(NONCE)),
        "the start line, then the done line, then the start marker: {said:?}"
    );
}

#[test]
fn a_command_that_changes_the_tree_pushes_a_back_commit_on_the_snapshot_with_the_payload_s_identity() {
    let case = Case::new("back-changed");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.back_ref_set(&commit);
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", "echo new > new.txt; echo b > a.txt"]));
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(
        back_commits_said(said.iter().map(|(_, line)| line.as_str())),
        0,
        "a run of one repo: {said:?}"
    );
    let back = case.back_commit().expect("the back ref is pushed");
    assert_ne!(back, commit, "a new commit, not the earlier run's ref");
    assert_eq!(case.shown("%P", &back), commit, "its parent is the snapshot");
    assert_eq!(
        case.shown("%an <%ae>|%cn <%ce>|%s", &back),
        "Box Author <author@example.com>|Box Committer <committer@example.com>|gate-remote back"
    );
    let bare = format!("--git-dir={}", case.bare());
    assert_eq!(git(&[&bare, "show", &format!("{back}:new.txt")]), "new");
    assert_eq!(git(&[&bare, "show", &format!("{back}:a.txt")]), "b");
    assert!(!Path::new(&format!("{}.index", case.work())).exists(), "the copied index is removed");
    assert!(matches!(take_lock(Path::new(&case.lock())), Ok(Locked::Held(_))), "the lock is let go");
}

/// git in a case's command script, with an identity and no signing.
const SCRIPT_GIT: &str = "git -c user.name=suite -c user.email=suite@example.invalid -c commit.gpgsign=false";

/// A run of `script` as the routed command over a snapshot of `a.txt`; the case, the snapshot and the lines said,
/// the run checked to have passed.
fn ran_script(name: &str, script: &str) -> (Case, String, Vec<(Stream, String)>) {
    let case = Case::new(name);
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", script]));
    assert_eq!(status, 0, "{said:?}");
    (case, commit, said)
}

/// Whether `said` holds exactly the line `line` on stderr.
fn said_line(said: &[(Stream, String)], line: &str) -> bool {
    said.iter().any(|(stream, text)| *stream == Stream::Err && text == line)
}

#[test]
fn a_command_that_commits_and_leaves_more_brings_all_of_it_back() {
    let script = format!("echo changed > a.txt && {SCRIPT_GIT} commit -q -am moved && echo x > new.txt");

    let (case, commit, said) = ran_script("back-commit-and-more", &script);

    let back = case.back_commit().expect("the back ref is pushed");
    assert_eq!(case.shown("%P", &back), commit, "its only parent is the snapshot");
    let bare = format!("--git-dir={}", case.bare());
    assert_eq!(git(&[&bare, "show", &format!("{back}:a.txt")]), "changed");
    assert_eq!(git(&[&bare, "show", &format!("{back}:new.txt")]), "x");
    assert!(said_line(&said, &gate_wire::back_uncommitted_line(None)), "{said:?}");
}

#[test]
fn a_command_that_commits_everything_brings_it_back() {
    let script = format!("echo changed > a.txt && echo x > new.txt && git add -A && {SCRIPT_GIT} commit -q -m all");

    let (case, commit, said) = ran_script("back-commit-all", &script);

    let back = case.back_commit().expect("the back ref is pushed");
    assert_eq!(case.shown("%P", &back), commit);
    let bare = format!("--git-dir={}", case.bare());
    assert_eq!(git(&[&bare, "show", &format!("{back}:a.txt")]), "changed");
    assert_eq!(git(&[&bare, "show", &format!("{back}:new.txt")]), "x");
    assert!(said_line(&said, &gate_wire::back_uncommitted_line(None)), "{said:?}");
}

#[test]
fn a_command_that_commits_and_reverts_brings_nothing_back() {
    let script = format!("echo changed > a.txt && {SCRIPT_GIT} commit -q -am moved && {SCRIPT_GIT} revert --no-edit HEAD >/dev/null");

    let (case, _, said) = ran_script("back-commit-revert", &script);

    assert!(!case.has_back_ref(), "no back commit: {said:?}");
    assert!(!said_line(&said, &gate_wire::back_uncommitted_line(None)), "{said:?}");
    assert!(!said_line(&said, &gate_wire::back_left_line(None)), "{said:?}");
}

#[test]
fn a_command_that_leaves_another_commit_says_its_changes_stay() {
    let script = format!("git checkout -q --orphan other && echo other > a.txt && git add -A && {SCRIPT_GIT} commit -q -m other");

    let (case, commit, said) = ran_script("back-other-commit", &script);

    let back = case.back_commit().expect("the back ref is pushed");
    assert_ne!(case.shown("%P", &back), commit, "not made on the snapshot");
    assert!(said_line(&said, &gate_wire::back_left_line(None)), "{said:?}");
    assert!(!said_line(&said, &gate_wire::back_uncommitted_line(None)), "{said:?}");
}

#[test]
fn a_command_on_an_unborn_branch_gets_a_back_commit_with_no_parent() {
    let (case, _, said) = ran_script("back-unborn", "git checkout -q --orphan other && echo changed > a.txt");

    let back = case.back_commit().expect("the back ref is pushed");
    assert_eq!(case.shown("%P", &back), "", "it has no parent");
    assert!(said_line(&said, &gate_wire::back_left_line(None)), "{said:?}");
    assert!(!said_line(&said, &gate_wire::back_none_line(NONCE)), "{said:?}");
}

#[test]
fn a_pair_run_whose_sibling_is_left_unborn_still_names_both_back_commits() {
    let case = Case::new("back-pair-unborn");

    let (_, _, status, err) = case.pair_ran("echo x > new.txt && git -C ../lib checkout -q --orphan other && echo y > ../lib/made.txt");

    assert_eq!(status, 0, "{err:?}");
    let main_back = case.back_commit().expect("the main back ref is pushed");
    let lib_bare = case.lib_bare();
    let lib_back = Case::back_ref_in(&lib_bare).expect("the sibling's back ref is pushed");
    let named = gate_wire::back_commits_line(&[("repo", Some(&main_back)), ("lib", Some(&lib_back))]);
    assert!(err.contains(&named), "{err:?}");
    let bare = format!("--git-dir={lib_bare}");
    assert_eq!(git(&[&bare, "show", "-s", "--format=%P", &lib_back]), "", "the sibling's has no parent");
    assert!(err.contains(&gate_wire::back_left_line(Some("lib"))), "{err:?}");
}

#[test]
fn a_pair_run_with_one_repo_left_elsewhere_says_only_that_line() {
    let case = Case::new("back-pair-one-left");
    let script = format!(
        "echo changed > a.txt && {SCRIPT_GIT} commit -q -am app && git -C ../lib checkout -q --orphan other && \
         echo y > ../lib/b.txt && git -C ../lib add -A && {SCRIPT_GIT} -C ../lib commit -q -m lib"
    );

    let (_, _, status, err) = case.pair_ran(&script);

    assert_eq!(status, 0, "{err:?}");
    assert!(err.contains(&gate_wire::back_left_line(Some("lib"))), "{err:?}");
    assert!(!err.contains(&gate_wire::back_left_line(Some("repo"))), "{err:?}");
    assert!(!err.contains(&gate_wire::back_uncommitted_line(Some("repo"))), "{err:?}");
}

#[test]
fn a_pair_run_whose_sibling_commits_everything_brings_both_back() {
    let case = Case::new("back-pair-commits");
    let script = format!("echo x > new.txt && echo y > ../lib/made.txt && git -C ../lib add -A && {SCRIPT_GIT} -C ../lib commit -q -m lib");

    let (main, lib, status, err) = case.pair_ran(&script);

    assert_eq!(status, 0, "{err:?}");
    let main_back = case.back_commit().expect("the main back ref is pushed");
    assert_eq!(case.shown("%P", &main_back), main);
    let lib_bare = case.lib_bare();
    let lib_back = Case::back_ref_in(&lib_bare).expect("the sibling's back ref is pushed");
    let bare = format!("--git-dir={lib_bare}");
    assert_eq!(git(&[&bare, "show", "-s", "--format=%P", &lib_back]), lib);
    assert_eq!(git(&[&bare, "show", &format!("{lib_back}:made.txt")]), "y");
    assert!(err.contains(&gate_wire::back_uncommitted_line(Some("lib"))), "{err:?}");
    assert!(!err.contains(&gate_wire::back_uncommitted_line(Some("repo"))), "{err:?}");
}

#[test]
fn the_fetch_and_the_back_push_recurse_into_no_submodule() {
    let case = Case::new("no-submodules");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let words = case.base.with_file_name("git-words");
    let shim = case.base.with_file_name("git-shim-words");
    let script = format!(
        "#!/bin/sh\nprintf ' %s \\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
        words.display(),
        real_git().display()
    );
    fs::write(&shim, script).expect("the shim is written");
    fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the shim is made runnable");
    test_program::set(&shim);

    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", "echo new > new.txt"]));

    assert_eq!(status, 0, "{said:?}");
    assert!(case.back_commit().is_some(), "the back ref is pushed");
    let words = fs::read_to_string(&words).expect("the shim's words are read");
    for step in [
        " fetch -q --no-recurse-submodules --upload-pack=git-upload-pack ",
        " push -q --no-recurse-submodules --receive-pack=git-receive-pack ",
    ] {
        assert!(words.lines().any(|line| line.contains(step)), "{step}: {words}");
    }
}

#[test]
fn a_same_size_rewrite_in_the_second_the_index_was_written_is_in_the_back_commit() {
    let case = Case::new("back-racy");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    // The command rewrites a.txt at its size and leaves it, and the tree's index, in one second the index's entry
    // for a.txt also names, as a fast command leaves them within its checkout's second: the stat data alone cannot
    // tell the rewrite, and only the index's own mtime makes git look at the content. git compares ctime only to
    // the second, so it is left out of the comparison here rather than raced.
    let script = "git config core.trustctime false && touch -t 200101010000 a.txt && git update-index -q --refresh \
                  && echo b > a.txt && touch -t 200101010000 a.txt .git/index";
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", script]));
    assert_eq!(status, 0, "{said:?}");
    let back = case.back_commit().expect("the rewritten a.txt makes a back commit");
    assert_eq!(git(&[&format!("--git-dir={}", case.bare()), "show", &format!("{back}:a.txt")]), "b");
}

#[test]
fn a_command_that_changes_nothing_makes_no_commit_and_leaves_no_back_ref() {
    let case = Case::new("back-unchanged");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.back_ref_set(&commit);
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", "cat a.txt"]));
    assert_eq!(status, 0, "{said:?}");
    assert!(!case.has_back_ref(), "no back ref: {said:?}");
}

#[test]
fn a_stale_copied_index_is_replaced() {
    let case = Case::new("back-stale-index");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let index = format!("{}.index", case.work());
    fs::create_dir_all(Path::new(&case.work()).parent().expect("the work folder has a parent")).expect("the parent is made");
    fs::write(&index, "not an index").expect("a stale index is left");
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", "echo c > c.txt"]));
    assert_eq!(status, 0, "{said:?}");
    let back = case.back_commit().expect("the back ref is pushed");
    assert_eq!(
        git(&[&format!("--git-dir={}", case.bare()), "show", &format!("{back}:a.txt")]),
        "a",
        "the tree kept a.txt"
    );
    assert!(!Path::new(&index).exists(), "the copy is removed");
}

#[test]
fn a_push_that_fails_says_the_sync_back_line_and_fails_a_command_that_exited_0() {
    let case = Case::new("back-push-fails");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    // The command puts a folder holding a file at the back ref's name once the checkout reset the ref, which fails
    // the push's ref update; git would remove an empty one.
    let in_the_way = format!("{}/refs/gate-back/{KEY}", case.bare());
    let script = format!("echo x > x.txt; mkdir -p '{in_the_way}'; echo x > '{in_the_way}/in-the-way'");
    let payload = decoded(&case.commanded(&commit, &["/bin/sh", "-c", &script]));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_along(&payload, &output, &free_watches(), own_path);
    let err: Vec<String> = output
        .sink()
        .said()
        .into_iter()
        .filter(|(stream, _)| *stream == Stream::Err)
        .map(|(_, line)| line)
        .collect();
    assert_eq!(status, 1, "{err:?}");
    let none = gate_wire::back_none_line(NONCE);
    assert!(
        err.last()
            .is_some_and(|line| line.starts_with("gate: remote sync-back failed: push failed")),
        "{err:?}"
    );
    assert!(
        !err.iter().any(|line| line.as_str() == none.as_str()),
        "a back commit that failed says nothing of a command that changed nothing: {err:?}"
    );
}

#[test]
fn a_command_the_box_killed_makes_no_back_commit() {
    let case = Case::new("back-killed");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.back_ref_set(&commit);
    let json = case.json(
        &commit,
        &json!({"Command": ["/bin/sh", "-c", "echo x > x.txt; sleep 600"], "Identity": identity(), "Timeout": 1}),
    );
    let (status, said) = whole_run(&json);
    assert_eq!(status, 124, "{said:?}");
    assert!(!case.has_back_ref(), "no back ref, the earlier one deleted: {said:?}");
    assert_eq!(
        back_commits_said(said.iter().map(|(_, line)| line.as_str())),
        0,
        "a run of one repo: {said:?}"
    );
}

#[test]
fn a_run_whose_command_changes_nothing_says_its_back_commit_was_not_made() {
    let case = Case::new("back-none");
    let commit = case.snapshot(&[("a.txt", "a\n")]);

    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", "true"]));

    assert_eq!(status, 0, "{said:?}");
    let none = gate_wire::back_none_line(NONCE);
    let err: Vec<&str> = said
        .iter()
        .filter(|(stream, _)| *stream == Stream::Err)
        .map(|(_, line)| line.as_str())
        .collect();
    assert_eq!(
        err.iter().filter(|line| **line == none.as_str()).count(),
        1,
        "one line says the back commit was not made: {said:?}"
    );
    assert_eq!(case.back_commit(), None, "no back ref was pushed");
}

#[test]
fn a_run_whose_command_changes_a_file_says_no_back_commit_none_line() {
    let case = Case::new("back-changed");
    let commit = case.snapshot(&[("a.txt", "a\n")]);

    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", "echo c > c.txt"]));

    assert_eq!(status, 0, "{said:?}");
    assert!(case.back_commit().is_some(), "the back ref is pushed");
    let none = gate_wire::back_none_line(NONCE);
    assert!(!said.iter().any(|(_, line)| line.as_str() == none.as_str()), "{said:?}");
}

#[test]
fn a_pair_run_says_no_back_commit_none_line() {
    let case = Case::new("back-pair-none");

    let (_, _, status, said) = case.pair_ran("true");

    assert_eq!(status, 0, "{said:?}");
    let none = gate_wire::back_none_line(NONCE);
    assert!(
        !said.iter().any(|line| line.as_str() == none.as_str()),
        "a pair says its own line: {said:?}"
    );
}

#[test]
fn a_copied_index_that_is_gone_before_write_tree_fails_the_sync_back_and_commits_nothing() {
    let case = Case::new("back-index-gone");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    shim_after_add(&case, "rm -f \"$GIT_INDEX_FILE\"");
    let payload = decoded(&case.commanded(&commit, &["/bin/sh", "-c", "echo x > x.txt"]));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_along(&payload, &output, &free_watches(), own_path);
    let err = err_of(&output);
    assert_eq!(status, 1, "{err:?}");
    assert_eq!(
        err.last().map(String::as_str),
        Some(
            format!(
                "gate: remote sync-back failed: write-tree failed: the copied index {}.index is gone",
                case.work()
            )
            .as_str()
        )
    );
    assert!(!case.has_back_ref(), "no commit is pushed");
}

#[test]
fn a_lost_lock_leaves_the_copied_index_in_place() {
    let case = Case::new("back-lock-lost");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    shim_after_add(&case, &format!("rm -f '{}'", case.lock()));
    let payload = decoded(&case.commanded(&commit, &["/bin/sh", "-c", "echo x > x.txt"]));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_along(&payload, &output, &free_watches(), own_path);
    let err = err_of(&output);
    assert_eq!(status, 1, "{err:?}");
    // The lock goes inside the add step, which may see it lost itself, else the look before write-tree does.
    let lost = format!("the work folder lock {} is no longer held", case.lock());
    assert!(
        err.last()
            .is_some_and(|line| line.starts_with("gate: remote sync-back failed: ") && line.ends_with(&lost)),
        "{err:?}"
    );
    assert!(
        Path::new(&format!("{}.index", case.work())).exists(),
        "the copy is left, the lock being lost"
    );
    assert!(!case.has_back_ref(), "no commit is pushed");
}

#[test]
fn a_link_at_the_index_copy_fails_the_sync_back() {
    let case = Case::new("back-index-link");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let target = case.base.with_file_name("elsewhere");
    fs::write(&target, "kept").expect("the link's target is written");
    let copy = format!("{}.index", case.work());
    symlink(&target, &copy).expect("a link takes the copy's name");
    let payload = decoded(&case.commanded(&commit, &["/bin/sh", "-c", "echo x > x.txt"]));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_along(&payload, &output, &free_watches(), own_path);
    let err = err_of(&output);
    assert_eq!(status, 1, "{err:?}");
    assert!(
        err.last().is_some_and(
            |line| line.starts_with("gate: remote sync-back failed: cannot copy ") && line.ends_with(&format!("{copy} is a link or not a file"))
        ),
        "{err:?}"
    );
    assert_eq!(
        fs::read_to_string(&target).expect("the target is read"),
        "kept",
        "the link's target is untouched"
    );
    assert!(!case.has_back_ref(), "no commit is pushed");
}
