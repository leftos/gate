//! The cases of a pair run: its trees, their back refs and its back commits line.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use crate::console::{Output, RecordingSink, Stream};
use crate::files::{Locked, take_lock};
use crate::git::test_program::{self, real_git};
use crate::run::readying::prepare;
use crate::run::{REFUSED_STATUS, Request};

use super::{Case, KEY, back_commits_said, decoded, git, identity, own_path, pair_keys, quiet_periods, ran, stderr_of, whole_run};

#[test]
fn a_pair_request_reads_its_repos_the_main_one_first() {
    let case = Case::new("pair-read");
    let (main, lib) = ("a".repeat(40), "b".repeat(40));
    let payload = decoded(&case.json(&main, &pair_keys(&lib)));
    let request = Request::read(&payload).expect("the pair request reads");
    let repos: Vec<(Option<String>, String, String, String)> = request
        .repos()
        .map(|repo| (repo.name.clone(), repo.tree.clone(), repo.bare.clone(), repo.snapshot.to_owned()))
        .collect();
    let (work, root) = (case.work(), case.root());
    assert_eq!(
        repos,
        [
            (Some("repo".to_owned()), format!("{work}/repo"), case.bare(), main),
            (Some("lib".to_owned()), format!("{work}/lib"), format!("{root}/lib.git"), lib),
        ]
    );
    assert_eq!(request.tree(), format!("{work}/repo"), "the main tree is the run's tree");
}

#[test]
fn a_pair_run_checks_out_every_tree_at_its_snapshot_and_is_placed_in_the_main_tree() {
    let case = Case::new("pair-run");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let payload = decoded(&case.pair_json(&main, &lib, &json!({})));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let ready = prepare(&payload, &output, quiet_periods(), own_path);
    assert!(ready.is_ok(), "{:?}", stderr_of(&output));
    let ready = ready.expect("the run is ready");
    assert_eq!(ready.place, PathBuf::from(case.tree("repo")), "the place is the main tree");
    assert_eq!(Case::head_of(&case.tree("repo")), main);
    assert_eq!(Case::head_of(&case.tree("lib")), lib);
    assert!(
        Path::new(&case.tree("lib")).join("b.txt").is_file(),
        "the sibling sits beside the main tree"
    );
    assert_eq!(case.work_names(), ["lib", "repo"]);
    assert_eq!(case.layout_record(), "pair repo lib");
    let alternates = fs::read_to_string(format!("{}/.git/objects/info/alternates", case.tree("lib"))).expect("the alternates are read");
    assert_eq!(
        alternates,
        format!("{}/objects\n", case.lib_bare()),
        "each tree borrows its own bare's objects"
    );
}

#[test]
fn a_pair_run_sweeps_every_tree_s_stale_locks_and_clears_every_repo_s_back_ref() {
    let case = Case::new("pair-swept");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let json = case.pair_json(&main, &lib, &json!({}));
    let (status, said) = ran(&json);
    assert_eq!(status, 0, "{said:?}");
    let mut locks = Vec::new();
    for (tree, bare) in [(case.tree("repo"), case.bare()), (case.tree("lib"), case.lib_bare())] {
        for lock in ["index.lock", "HEAD.lock", "config.lock"] {
            locks.push(format!("{tree}/.git/{lock}"));
        }
        fs::create_dir_all(format!("{bare}/refs/gate-back")).expect("the back refs' folder is made");
        locks.push(format!("{bare}/refs/gate-back/{KEY}.lock"));
        git(&[
            &format!("--git-dir={bare}"),
            "update-ref",
            &format!("refs/gate-back/{KEY}"),
            if bare == case.bare() { &main } else { &lib },
        ]);
    }
    for lock in &locks {
        fs::write(lock, "").expect("a stale lock file is written");
    }

    let (status, said) = ran(&json);
    assert_eq!(status, 0, "{said:?}");
    for lock in &locks {
        assert!(!Path::new(lock).exists(), "{lock} is swept");
    }
    for bare in [case.bare(), case.lib_bare()] {
        assert!(!Case::has_back_ref_in(&bare), "{bare}'s back ref is cleared");
    }
}

#[test]
fn a_pair_run_s_failing_checkout_step_names_its_repo() {
    let case = Case::new("pair-unfetched");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    case.lib_bare();
    let (status, said) = ran(&case.pair_json(&main, &"b".repeat(40), &json!({})));
    assert_ne!(status, 0, "{said:?}");
    let mut from_last = said.iter().rev();
    let (last, fetch) = (from_last.next().expect("a line is said"), from_last.next().expect("two lines are said"));
    assert!(fetch.starts_with("gate: remote fetch lib failed"), "{said:?}");
    assert_eq!(last, gate_wire::BACK_COMMITS_FAILED, "a pair run ending before its command says so last");
    assert_eq!(back_commits_said(said.iter().map(String::as_str)), 1, "{said:?}");
}

#[test]
fn a_pair_run_whose_lock_cannot_be_opened_says_its_back_commits_failed() {
    let case = Case::new("pair-lock-folder");
    fs::create_dir_all(case.lock()).expect("a folder takes the lock's name");
    let (status, said) = ran(&case.pair_json(&"a".repeat(40), &"b".repeat(40), &json!({})));
    assert_eq!(status, 1, "{said:?}");
    assert!(
        said.first()
            .is_some_and(|line| line.starts_with("gate: remote could not open the work folder lock ")),
        "{said:?}"
    );
    assert_eq!(said.last().map(String::as_str), Some(gate_wire::BACK_COMMITS_FAILED), "{said:?}");
    assert_eq!(back_commits_said(said.iter().map(String::as_str)), 1, "{said:?}");
}

#[test]
fn a_pair_run_whose_sibling_bare_is_unusable_says_its_back_commits_failed() {
    let case = Case::new("pair-bare-file");
    fs::create_dir_all(case.root()).expect("the root is made");
    fs::write(format!("{}/lib.git", case.root()), "kept\n").expect("a file takes the sibling's bare repository's name");
    let (status, said) = ran(&case.pair_json(&"a".repeat(40), &"b".repeat(40), &json!({})));
    assert_eq!(status, 1, "{said:?}");
    assert_eq!(said.len(), 2, "the bare's line, then the failed line: {said:?}");
    assert_eq!(said.last().map(String::as_str), Some(gate_wire::BACK_COMMITS_FAILED), "{said:?}");
}

#[test]
fn a_pair_run_refused_busy_says_no_back_commits_line() {
    let case = Case::new("pair-busy");
    fs::create_dir_all(Path::new(&case.work()).parent().expect("the work folder has a parent")).expect("the parent is made");
    let held = take_lock(Path::new(&case.lock())).expect("the lock opens");
    assert!(matches!(held, Locked::Held(_)), "the case takes the lock");
    let (status, said) = ran(&case.pair_json(&"a".repeat(40), &"b".repeat(40), &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(back_commits_said(said.iter().map(String::as_str)), 0, "{said:?}");
}

#[test]
fn a_pair_run_whose_git_step_exits_75_says_its_back_commits_failed() {
    let case = Case::new("pair-git-75");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let shim = case.base.with_file_name("git-shim-75");
    // Every fetch exits 75, the status a refusal ends on, before any back commit is made.
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in\n*\" fetch \"*) echo 'fatal: fetch stopped' >&2; exit 75;;\nesac\nexec '{}' \"$@\"\n",
        real_git().display()
    );
    fs::write(&shim, script).expect("the shim is written");
    fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the shim is made runnable");
    test_program::set(&shim);
    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "the git step's status ends the run: {said:?}");
    assert!(said.iter().any(|line| line.contains("(status 75)")), "{said:?}");
    assert_eq!(said.last().map(String::as_str), Some(gate_wire::BACK_COMMITS_FAILED), "{said:?}");
    assert_eq!(back_commits_said(said.iter().map(String::as_str)), 1, "{said:?}");
}

#[test]
fn a_pair_run_whose_subfolder_leaves_the_main_tree_clears_every_back_ref_and_says_its_back_commits_failed() {
    let case = Case::new("pair-subfolder-out");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    for (bare, commit) in [(case.bare(), &main), (case.lib_bare(), &lib)] {
        git(&[&format!("--git-dir={bare}"), "update-ref", &format!("refs/gate-back/{KEY}"), commit]);
    }
    let (status, said) = ran(&case.pair_json(&main, &lib, &json!({"Subfolder": "../lib"})));
    assert_eq!(status, crate::lines::USAGE_STATUS, "{said:?}");
    assert_eq!(
        said,
        [
            "gate: remote subfolder ../lib is not a folder inside the work folder".to_owned(),
            gate_wire::BACK_COMMITS_FAILED.to_owned()
        ]
    );
    for bare in [case.bare(), case.lib_bare()] {
        assert!(!Case::has_back_ref_in(&bare), "{bare}'s back ref is cleared");
    }
}

#[test]
fn a_pair_run_whose_command_the_box_killed_says_its_back_commits_failed() {
    let case = Case::new("pair-killed");
    let main = case.snapshot(&[("a.txt", "a\n")]);
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let extra = json!({"Command": ["/bin/sh", "-c", "echo x > x.txt; sleep 600"], "Identity": identity(), "Timeout": 1});
    let (status, said) = whole_run(&case.pair_json(&main, &lib, &extra));
    assert_eq!(status, 124, "{said:?}");
    let err: Vec<&str> = said
        .iter()
        .filter(|(stream, _)| *stream == Stream::Err)
        .map(|(_, line)| line.as_str())
        .collect();
    assert_eq!(err.last().copied(), Some(gate_wire::BACK_COMMITS_FAILED), "{said:?}");
    assert_eq!(back_commits_said(err.iter().copied()), 1, "{said:?}");
    assert!(!Case::has_back_ref_in(&case.bare()), "no back ref in the main repo");
    assert!(!Case::has_back_ref_in(&case.lib_bare()), "no back ref in the sibling");
}

#[test]
fn a_pair_run_changing_both_trees_pushes_both_back_refs_and_names_them() {
    let case = Case::new("pair-back-both");
    let (main, lib, status, err) = case.pair_ran("echo c > c.txt; echo d > ../lib/d.txt");
    assert_eq!(status, 0, "{err:?}");
    let main_back = Case::back_ref_in(&case.bare()).expect("the main repo's back ref is pushed");
    let lib_back = Case::back_ref_in(&case.lib_bare()).expect("the sibling's back ref is pushed");
    let parent = |bare: &str, commit: &str| git(&[&format!("--git-dir={bare}"), "show", "-s", "--format=%P", commit]);
    assert_eq!(parent(&case.bare(), &main_back), main, "the main back commit is on its snapshot");
    assert_eq!(parent(&case.lib_bare(), &lib_back), lib, "the sibling's back commit is on its snapshot");
    assert_eq!(
        git(&[&format!("--git-dir={}", case.lib_bare()), "show", &format!("{lib_back}:d.txt")]),
        "d"
    );
    assert_eq!(
        err.last(),
        Some(&format!("gate: remote back commits: repo {main_back}, lib {lib_back}")),
        "{err:?}"
    );
    assert_eq!(back_commits_said(err.iter().map(String::as_str)), 1, "{err:?}");
}

#[test]
fn a_pair_run_changing_only_the_sibling_names_the_main_repo_none() {
    let case = Case::new("pair-back-sibling");
    let (_, _, status, err) = case.pair_ran("echo d > ../lib/d.txt");
    assert_eq!(status, 0, "{err:?}");
    assert!(!Case::has_back_ref_in(&case.bare()), "no back ref in the unchanged main repo");
    let lib_back = Case::back_ref_in(&case.lib_bare()).expect("the sibling's back ref is pushed");
    assert_eq!(
        err.last(),
        Some(&format!("gate: remote back commits: repo none, lib {lib_back}")),
        "{err:?}"
    );
    assert_eq!(back_commits_said(err.iter().map(String::as_str)), 1, "{err:?}");
}

#[test]
fn a_pair_run_changing_nothing_names_every_repo_none() {
    let case = Case::new("pair-back-none");
    let (_, _, status, err) = case.pair_ran("cat a.txt");
    assert_eq!(status, 0, "{err:?}");
    assert!(
        !Case::has_back_ref_in(&case.bare()) && !Case::has_back_ref_in(&case.lib_bare()),
        "no back ref"
    );
    assert_eq!(
        err.last().map(String::as_str),
        Some("gate: remote back commits: repo none, lib none"),
        "{err:?}"
    );
    assert_eq!(back_commits_said(err.iter().map(String::as_str)), 1, "{err:?}");
}

#[test]
fn a_pair_run_whose_second_push_fails_deletes_the_first_and_says_its_back_commits_failed() {
    let case = Case::new("pair-back-push-fails");
    // A folder holding a file at the sibling's back ref, put there once the layout cleared the ref, fails its push.
    let in_the_way = format!("{}/refs/gate-back/{KEY}", case.lib_bare());
    let script = format!("echo c > c.txt; echo d > ../lib/d.txt; mkdir -p '{in_the_way}'; echo x > '{in_the_way}/in-the-way'");
    let (_, _, status, err) = case.pair_ran(&script);
    assert_eq!(status, 1, "{err:?}");
    assert!(
        !Case::has_back_ref_in(&case.bare()),
        "the main repo's pushed back ref is deleted: {err:?}"
    );
    let mut from_last = err.iter().rev();
    let (sync_back, failed) = (from_last.next().expect("a line is said"), from_last.next().expect("two lines are said"));
    assert_eq!(failed, gate_wire::BACK_COMMITS_FAILED, "{err:?}");
    assert!(sync_back.starts_with("gate: remote sync-back failed: push lib failed"), "{err:?}");
    assert_eq!(back_commits_said(err.iter().map(String::as_str)), 1, "{err:?}");
}

#[test]
fn a_pair_run_whose_lock_is_lost_between_its_pushes_undoes_nothing() {
    let case = Case::new("pair-back-lock-lost");
    let shim = case.base.with_file_name("git-shim-lock");
    // The main repo's push, the first, takes the lock's name from the run once it is done, as another run would
    // take it: the push step's own lock check fails it with its back ref pushed, and the sibling is never pushed.
    let script = format!(
        concat!(
            "#!/bin/sh\n'{git}' \"$@\"\nstatus=$?\ncase \" $* \" in\n",
            "*\" push -q --no-recurse-submodules --receive-pack=git-receive-pack {bare} \"*) rm -f '{lock}';;\n",
            "esac\nexit $status\n"
        ),
        git = real_git().display(),
        bare = case.bare(),
        lock = case.lock()
    );
    fs::write(&shim, script).expect("the shim is written");
    fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the shim is made runnable");
    test_program::set(&shim);
    let (_, _, status, err) = case.pair_ran("echo c > c.txt; echo d > ../lib/d.txt");
    assert_eq!(status, 1, "{err:?}");
    assert!(
        Case::has_back_ref_in(&case.bare()),
        "the main repo's pushed back ref is left to whoever holds the lock: {err:?}"
    );
    assert!(!Case::has_back_ref_in(&case.lib_bare()), "the sibling is never pushed: {err:?}");
    assert!(
        err.iter().all(|line| !line.contains("back ref reset")),
        "no back ref deletion is tried without the lock: {err:?}"
    );
    let mut from_last = err.iter().rev();
    let (sync_back, failed) = (from_last.next().expect("a line is said"), from_last.next().expect("two lines are said"));
    assert_eq!(failed, gate_wire::BACK_COMMITS_FAILED, "{err:?}");
    assert_eq!(
        sync_back,
        &format!(
            "gate: remote sync-back failed: push repo failed: the work folder lock {} is no longer held",
            case.lock()
        ),
        "{err:?}"
    );
    assert_eq!(back_commits_said(err.iter().map(String::as_str)), 1, "{err:?}");
}

#[test]
fn a_malformed_pair_is_a_usage_error_and_nothing_is_laid_out() {
    let case = Case::new("pair-malformed");
    let commit = "a".repeat(40);
    for (extra, line) in [
        (
            json!({ "Pair": { "Leaf": "repo", "Siblings": ["lib"] } }),
            "gate: box payload SiblingSnapshots must name exactly the Pair's siblings: lib".to_owned(),
        ),
        (
            json!({ "Pair": { "Leaf": "other", "Siblings": ["lib"] }, "SiblingSnapshots": { "lib": commit } }),
            format!("gate: box payload Key {KEY} is not the work-folder key of the Pair's Leaf other"),
        ),
    ] {
        let (status, said) = ran(&case.json(&commit, &extra));
        assert_eq!(status, 2, "{line}: {said:?}");
        assert_eq!(said, [line]);
        assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
        assert!(!Path::new(&case.work()).exists(), "nothing is laid out");
    }
}
