//! A run of a pair of repositories: each checked out in its own folder, and the links and layouts it never follows.

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Value, json};

use super::calls::{ReadBack, gate_box, git, git_folder, lines, passed, path_for_run, payload};
use super::fixtures::{
    PAIR_KEY, after_checkout_start, canary, changing_pair, changing_two_of_three, entries_of, field, has_ref, has_ref_in, is_gone, is_real_folder,
    let_go, pair_payload, pair_snapshot, pair_tree, push_repo_snapshot, push_snapshot, renamed, run_box, sibling_bare, snapshot, start_box,
    work_entries,
};
use crate::support::{Case, FAKE_TOOL, allow_breakaway, box_payload, junction, shown, wait_until_closed};

#[test]
fn box_run_refuses_a_payload_without_a_40_hex_snapshot() {
    let case = Case::new("box_run_snapshot_refused");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the good payload runs");
    let work = PathBuf::from(field(&payload, "Work"));
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    let head = git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]);
    let mut held = renamed(&payload, 1);
    held["Command"] = json!([FAKE_TOOL, "err", "started", "wait", &go_word]);
    let running = start_box(&case, &held);
    running.wait_for_stderr("started");
    // Seeded while the held run holds the lock: a refusal before the lock leaves both behind.
    fs::write(work.join("untracked.txt"), "stray").expect("an untracked file can be written");
    git(&[&bare, "update-ref", "refs/gate-back/k", &head]);
    let shortened = head[..39].to_owned();
    let shouted = head.to_uppercase();
    let mut absent = payload.clone();
    let dropped = absent.as_object_mut().expect("the payload is an object").remove("Snapshot");
    assert!(dropped.is_some(), "the good payload has a Snapshot to drop");
    let mut short = payload.clone();
    short["Snapshot"] = json!(&shortened);
    let mut upper = payload.clone();
    upper["Snapshot"] = json!(&shouted);
    let mut number = payload.clone();
    number["Snapshot"] = json!(3);

    for (what, refused, quoted) in [
        ("a missing key", &absent, ""),
        ("a 39-character value", &short, shortened.as_str()),
        ("an upper-case sha", &upper, shouted.as_str()),
        ("a non-string value", &number, "3"),
    ] {
        let outcome = run_box(&case, refused);

        assert_eq!(outcome.code, Some(2), "{what}: refused before the lock, never busy: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{what}");
        assert_eq!(
            outcome.stderr,
            format!("gate: remote run payload's Snapshot '{quoted}' is not a 40-hex commit sha\n"),
            "{what}: the refusal line"
        );
        assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), head, "{what}: HEAD stands");
        assert!(work.join("untracked.txt").exists(), "{what}: the untracked file stands");
        assert!(has_ref(&payload, "refs/gate-back/k"), "{what}: the back ref stands");
    }

    let_go(&go);
    assert_eq!(running.finish_read().code, Some(0), "the held run ends");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_checks_out_the_payload_snapshot_not_the_ref_tip() {
    let case = Case::new("box_run_snapshot_not_ref_tip");
    let mut payload = box_payload(&case, "k", &[r".\show.cmd"]);
    let a = snapshot(&case, &mut payload, &[("show.cmd", "@type a.txt\r\n"), ("a.txt", "a\n")]);
    let b = push_snapshot(&case, &payload, &[("a.txt", "b\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_ne!(a, b, "the ref moved on past the payload's commit");
    assert_eq!(git(&[&bare, "rev-parse", "refs/gate/k"]), b, "the key's tip is the later commit");
    assert_eq!(
        git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]),
        a,
        "the payload's commit is what is checked out"
    );
    assert_eq!(outcome.stdout, "a\n", "the command sees the payload's commit's file");
}

#[test]
fn box_run_says_a_snapshot_missing_after_the_fetch() {
    let case = Case::new("box_run_snapshot_missing");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the good payload runs");
    let work = PathBuf::from(field(&payload, "Work"));
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    let head = git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]);
    // Seeded before the refused run: it ends before the checkout and the back-ref clear, so both stand behind.
    fs::write(work.join("untracked.txt"), "stray").expect("an untracked file can be written");
    git(&[&bare, "update-ref", "refs/gate-back/k", &head]);
    let absent = "0".repeat(40);
    payload["Snapshot"] = json!(&absent);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout_start(&payload, &outcome.stderr),
        format!("gate: remote snapshot {absent} is not in the work folder's repository after the fetch\n"),
        "a checkout that fails says no done line"
    );
    assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), head, "HEAD stands");
    assert!(work.join("untracked.txt").exists(), "the untracked file stands");
    assert!(has_ref(&payload, "refs/gate-back/k"), "the back ref stands");
}

#[test]
fn preflight_with_a_pair_creates_each_bare_and_nothing_in_the_work_folder() {
    let case = Case::new("preflight_with_a_pair_creates_each_bare");
    let payload = pair_payload(&case, &["lib", "tools"], &[]);
    let work = PathBuf::from(field(&payload, "Work"));
    let folder = work.parent().expect("the work folder has a parent");
    fs::create_dir_all(folder).expect("the work folder's parent can be made");
    // Held as a run of the key holds it: the preflight takes no lock, so it must change nothing inside the work folder.
    let _lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(field(&payload, "Lock"))
        .expect("the lock can be taken");

    let outcome = gate_box(&case, "preflight", &self::payload(&payload), None);

    let printed = passed(&outcome);
    let bares = [
        field(&payload, "Bare").to_owned(),
        sibling_bare(&payload, "lib"),
        sibling_bare(&payload, "tools"),
    ];
    let created: Vec<String> = printed.iter().take(3).map(|line| (*line).to_owned()).collect();
    assert_eq!(
        created,
        bares.iter().map(|bare| format!("gate: remote created {bare}")).collect::<Vec<_>>(),
        "{outcome:?}"
    );
    assert_eq!(
        printed.len(),
        8,
        "the created lines, then the version, warm, new work tree, boot and sdks lines: {outcome:?}"
    );
    assert_eq!(printed[4], "gate: remote warm none", "{outcome:?}");
    assert_eq!(printed[5], "gate: remote new work tree", "a pair's first run is cold: {outcome:?}");
    for bare in &bares {
        assert_eq!(
            git(&[&format!("--git-dir={bare}"), "rev-parse", "--is-bare-repository"]),
            "true",
            "{bare}"
        );
    }
    assert!(!work.exists(), "nothing is made at or in the work folder: {outcome:?}");
    let beside: Vec<String> = fs::read_dir(folder)
        .expect("the work folder's parent can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, [format!("{PAIR_KEY}.lock")], "only the held lock is beside it");
}

#[test]
fn box_run_with_a_pair_checks_out_each_repo_in_its_own_folder() {
    let case = Case::new("box_run_pair_checks_out_each_repo");
    let mut payload = pair_payload(&case, &["lib", "tools"], &[r".\show.cmd"]);
    let show = "@type a.txt\r\n@type ..\\lib\\b.txt\r\n@type ..\\tools\\c.txt\r\n";
    let commits = pair_snapshot(
        &case,
        &mut payload,
        &[("show.cmd", show), ("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")]), ("tools", &[("c.txt", "tools\n")])],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "main\nlib\ntools\n",
        "the command runs in the main tree and finds each sibling beside it"
    );
    for (name, commit) in ["app", "lib", "tools"].iter().zip(&commits) {
        assert_eq!(
            &git(&["-C", &pair_tree(&payload, name), "rev-parse", "HEAD"]),
            commit,
            "{name} is at its own snapshot"
        );
    }
    let alternates = Path::new(&pair_tree(&payload, "lib")).join(r".git\objects\info\alternates");
    assert_eq!(
        fs::read(alternates).expect("the sibling's alternates file can be read"),
        format!("{}/objects\n", sibling_bare(&payload, "lib").replace('\\', "/")).into_bytes(),
        "a sibling's tree borrows its own bare repository's objects"
    );
    let mut entries = work_entries(&payload);
    entries.sort();
    assert_eq!(
        entries,
        ["app", "lib", "tools"],
        "the work folder holds the trees and no repository of its own"
    );
}

#[test]
fn box_run_with_a_pair_names_the_repo_in_a_failed_step() {
    let case = Case::new("box_run_pair_names_the_repo");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    passed(&gate_box(&case, "preflight", &self::payload(&payload), None));
    let main = push_snapshot(&case, &payload, &[("a.txt", "a\n")]);
    payload["Snapshot"] = json!(main);
    payload["SiblingSnapshots"] = json!({"lib": main});
    let fetch = Regex::new(r"(?m)^gate: remote fetch lib failed \(status (-?\d+)\)$").expect("the pattern compiles");

    // Nothing pushed to the sibling's bare repository yet: its fetch fails.
    let outcome = run_box(&case, &payload);

    let captures = fetch.captures(&outcome.stderr).expect("the fetch's line names the sibling");
    let status: i32 = captures[1].parse().expect("the status is a number");
    assert_ne!(status, 0, "{outcome:?}");
    assert_eq!(outcome.code, Some(status), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    assert_eq!(
        git(&["-C", &pair_tree(&payload, "app"), "rev-parse", "HEAD"]),
        main,
        "the main repo, first, was checked out"
    );

    // The sibling's ref pushed, but the payload names a commit only the main repo has.
    push_repo_snapshot(&case, "source-lib", &sibling_bare(&payload, "lib"), PAIR_KEY, &[("b.txt", "b\n")]);
    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == format!("gate: remote snapshot {main} is not in the repository of lib after the fetch")),
        "the missing snapshot's line names the sibling: {outcome:?}"
    );
}

#[test]
fn box_run_git_in_a_tree_ignores_a_core_worktree_pointing_elsewhere() {
    let case = Case::new("box_run_ignores_core_worktree");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let canary = case.folder().join("canary");
    fs::create_dir_all(&canary).expect("the canary folder can be made");
    fs::write(canary.join("untracked.txt"), "keep").expect("the canary's file can be written");
    let canary_text = canary.to_str().expect("the case folder is Unicode");
    git(&["-C", field(&payload, "Work"), "config", "core.worktree", canary_text]);

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        canary.join("untracked.txt").exists(),
        "the clean never reaches the folder core.worktree names"
    );
    assert!(!canary.join("a.txt").exists(), "nor does the checkout");
    assert!(
        Path::new(field(&payload, "Work")).join("a.txt").is_file(),
        "the snapshot is checked out in the tree"
    );
}

#[test]
fn box_run_with_a_pair_writes_a_back_commit_per_changed_repo() {
    let case = Case::new("box_run_pair_back_commit_per_repo");
    let mut payload = pair_payload(&case, &["lib", "tools"], &[r".\change.cmd"]);
    let change = "@echo changed> a.txt\r\n@echo changed> ..\\lib\\b.txt\r\n";
    let commits = pair_snapshot(
        &case,
        &mut payload,
        &[("change.cmd", change), ("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")]), ("tools", &[("c.txt", "tools\n")])],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    let main_bare = field(&payload, "Bare").to_owned();
    for (bare, commit, file) in [(main_bare, &commits[0], "a.txt"), (sibling_bare(&payload, "lib"), &commits[1], "b.txt")] {
        let git_dir = format!("--git-dir={bare}");
        assert!(has_ref_in(&bare, &back), "{bare} has its own back commit: {outcome:?}");
        assert_eq!(&git(&[&git_dir, "rev-parse", &format!("{back}^")]), commit, "{bare}: on its own snapshot");
        assert_eq!(
            git(&[&git_dir, "show", &format!("{back}:{file}")]),
            "changed",
            "{bare}: with its own change"
        );
    }
    assert!(
        !has_ref_in(&sibling_bare(&payload, "tools"), &back),
        "an unchanged repo gets no back commit"
    );
}

/// The text of the work folder's layout record, `{Work}.layout`, empty when there is none.
fn layout_record(payload: &Value) -> String {
    fs::read_to_string(format!("{}.layout", field(payload, "Work"))).unwrap_or_default()
}

#[test]
fn preflight_skips_a_junction_at_the_objects_info_folder_and_the_run_repairs_it() {
    let case = Case::new("preflight_skips_info_junction");
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let work = PathBuf::from(field(&json, "Work"));
    let info = work.join(r".git\objects\info");
    fs::remove_dir_all(&info).expect("the info folder can be removed");
    let target = canary(&case, "canary");
    junction(&info, &target);

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert_eq!(entries_of(&target), ["keep.txt"], "the preflight leaves the junction's target alone");

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(entries_of(&target), ["keep.txt"], "the run leaves the junction's target alone");
    assert!(is_real_folder(&info), "the info folder is a folder again");
    assert_eq!(git(&["-C", &shown(&work), "rev-parse", "HEAD"]), commit, "at the snapshot");
    passed(&gate_box(&case, "preflight", &payload(&json), None));
}

/// A key folder of one repo, its first run passed, whose `Work\.git` `link` makes lead to a canary repository: a
/// preflight passes and leaves the canary's config and alternates file byte-identical, and the next run checks out the
/// snapshot in a `.git` folder of the tree's own.
fn preflight_leaves_the_repository_a_linked_git_leads_to_alone(name: &str, link: fn(&Path, &Path)) {
    let case = Case::new(name);
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let target = canary(&case, "canary-repo");
    git(&["init", "-q", &shown(&target)]);
    let canary_git = target.join(".git");
    let looked = || {
        let config = fs::read(canary_git.join("config")).expect("the canary's config can be read");
        (config, fs::read(canary_git.join(r"objects\info\alternates")).ok())
    };
    let before = looked();
    let work_git = Path::new(field(&json, "Work")).join(".git");
    fs::remove_dir_all(&work_git).expect("the work folder's .git can be removed");
    link(&work_git, &canary_git);

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert_eq!(looked(), before, "the preflight leaves the canary's config, remotes and alternates alone");

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(looked(), before, "the run leaves the canary's config, remotes and alternates alone");
    assert!(is_real_folder(&work_git), "the work folder's .git is a folder again");
    assert_eq!(git(&["-C", field(&json, "Work"), "rev-parse", "HEAD"]), commit, "at the snapshot");
}

#[test]
fn preflight_of_one_repo_leaves_the_repository_a_junction_at_its_git_leads_to_alone() {
    preflight_leaves_the_repository_a_linked_git_leads_to_alone("preflight_git_junction_canary", junction);
}

#[test]
fn preflight_of_one_repo_leaves_the_repository_a_gitdir_file_at_its_git_names_alone() {
    preflight_leaves_the_repository_a_linked_git_leads_to_alone("preflight_gitdir_file_canary", |link, target| {
        fs::write(link, format!("gitdir: {}\n", shown(target))).expect("the gitdir file can be written");
    });
}

#[test]
fn preflight_of_one_repo_leaves_the_config_a_link_at_its_git_config_leads_to_alone() {
    let case = Case::new("preflight_git_config_link_canary");
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let target = canary(&case, "canary-repo");
    git(&["init", "-q", &shown(&target)]);
    let canary_config = target.join(r".git\config");
    let before = fs::read(&canary_config).expect("the canary's config can be read");
    let config = Path::new(field(&json, "Work")).join(r".git\config");
    fs::remove_file(&config).expect("the work folder's config can be removed");
    std::os::windows::fs::symlink_file(&canary_config, &config).expect("this machine lets a test make a symbolic link");

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert_eq!(
        fs::read(&canary_config).expect("the canary's config can be read"),
        before,
        "the preflight leaves the canary's config alone"
    );

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        fs::read(&canary_config).expect("the canary's config can be read"),
        before,
        "the run leaves the canary's config alone"
    );
    assert!(
        fs::symlink_metadata(&config).is_ok_and(|metadata| metadata.is_file()),
        "the work folder's config is a file of its own again"
    );
    assert_eq!(git(&["-C", field(&json, "Work"), "rev-parse", "HEAD"]), commit, "at the snapshot");
}

#[test]
fn box_run_of_one_repo_replaces_a_dangling_junction_at_its_objects_folder() {
    let case = Case::new("box_run_dangling_objects_junction");
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let work = PathBuf::from(field(&json, "Work"));
    let objects = work.join(r".git\objects");
    fs::remove_dir_all(&objects).expect("the objects folder can be removed");
    let target = canary(&case, "canary");
    junction(&objects, &target);
    fs::remove_dir_all(&target).expect("the junction's target can be removed");

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert!(is_gone(&target), "the preflight makes nothing at the junction's target");
    assert!(
        !is_gone(&objects) && !is_real_folder(&objects),
        "the preflight leaves the junction in place"
    );

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(is_real_folder(&objects), "the objects folder is a folder again");
    assert!(is_gone(&target), "the run makes nothing at the junction's target");
    assert_eq!(git(&["-C", &shown(&work), "rev-parse", "HEAD"]), commit, "at the snapshot");
    let again = run_box(&case, &renamed(&json, 2));
    assert_eq!(again.code, Some(0), "a second run passes: {again:?}");
}

#[test]
fn box_run_with_a_pair_names_the_repo_after_its_failing_tree_step() {
    let case = Case::new("box_run_pair_names_failing_tree_step");
    let (json, _) = changing_pair(&case);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run lays out the pair");
    let lib_git = Path::new(&pair_tree(&json, "lib")).join(".git");
    fs::remove_dir_all(&lib_git).expect("lib's .git can be removed");
    fs::create_dir(&lib_git).expect("an empty .git folder can be made");
    // An empty HEAD, so the folder is taken as made and read as no repository, rather than made again as a `.git` an
    // `init` cut short left without its HEAD.
    fs::write(lib_git.join("HEAD"), "").expect("an empty HEAD can be written");

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_ne!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote git remote add failed for lib (status "),
        "{outcome:?}"
    );
}

#[test]
fn preflight_with_a_pair_names_the_repo_whose_bare_repository_it_cannot_create() {
    let case = Case::new("preflight_pair_names_failing_bare");
    let json = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    let stub = case.folder().join("stub-git");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("git.cmd"),
        format!(
            concat!(
                "@echo off\r\n",
                "echo %*| findstr /c:\"init --bare\" >nul || goto real\r\n",
                "echo %*| findstr /i /c:\"lib.git\" >nul || goto real\r\n",
                "exit /b 3\r\n:real\r\n\"{}\" %*\r\n",
            ),
            shown(&git_folder().join("git.exe"))
        ),
    )
    .expect("the git stub can be written");

    let outcome = gate_box(&case, "preflight", &payload(&json), Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    assert_eq!(outcome.stderr.trim_end(), "gate: remote git init --bare failed for lib (status 3)");
}

#[test]
fn box_run_of_one_repo_replaces_a_junction_at_its_git_folder_and_leaves_its_target_alone() {
    let case = Case::new("box_run_replaces_work_git_junction");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run passes");
    let target = canary(&case, "canary-repo");
    let target_text = shown(&target);
    git(&["init", "-q", &target_text]);
    let looked = || {
        let config = fs::read(target.join(r".git\config")).expect("the canary's config can be read");
        let head = fs::read(target.join(r".git\HEAD")).expect("the canary's HEAD can be read");
        (config, head, git(&["-C", &target_text, "for-each-ref"]))
    };
    let before = looked();
    let work_git = Path::new(field(&payload, "Work")).join(".git");
    fs::remove_dir_all(&work_git).expect("the work folder's .git can be removed");
    junction(&work_git, &target.join(".git"));

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(looked(), before, "the canary repository's config, HEAD and refs are untouched");
    assert!(is_real_folder(&work_git), "the work folder's .git is a folder again");
    assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), commit, "at the snapshot");
}

#[test]
fn box_run_clearing_a_layout_removes_a_junction_without_following_it() {
    let case = Case::new("box_run_clearing_removes_a_junction");
    let (payload, _) = changing_pair(&case);
    let (first, second) = (canary(&case, "canary"), canary(&case, "canary2"));
    let work = PathBuf::from(field(&payload, "Work"));
    fs::create_dir_all(work.join(r"old2\node_modules")).expect("the stale folders can be made");
    junction(&work.join("old"), &first);
    junction(&work.join(r"old2\node_modules\x"), &second);

    // No record is a run of one repo's layout, so the pair's first run clears the work folder.
    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    for canary in [&first, &second] {
        assert_eq!(entries_of(canary), ["keep.txt"], "{} keeps its file: {outcome:?}", canary.display());
    }
    assert!(is_gone(&work.join("old")), "the junction is gone");
    assert!(is_gone(&work.join("old2")), "the folder holding a junction is gone");
    assert_eq!(entries_of(&work), ["app", "lib"], "only the pair's trees");
    assert!(
        layout_record(&payload).eq_ignore_ascii_case("pair app lib"),
        "the record names the pair: {:?}",
        layout_record(&payload)
    );
}

#[test]
fn box_run_that_cannot_clear_a_held_file_refuses_before_the_command() {
    let case = Case::new("box_run_cannot_clear_a_held_file");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let old = PathBuf::from(field(&payload, "Work")).join("old");
    fs::create_dir_all(&old).expect("the stale folder can be made");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(old.join("held.txt"))
        .expect("the stale file can be held");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = format!("gate-remote-refused: {} layout", field(&payload, "Nonce"));
    let refused = said.iter().position(|line| *line == tag).expect("the box says the layout tag");
    let line = format!("gate: not routed: the builder could not clear {PAIR_KEY}'s work folder: ");
    let why = said
        .get(refused + 1)
        .and_then(|next| next.strip_prefix(line.as_str()))
        .expect("the owner's line follows the tag");
    assert!(why.contains(&shown(&old)), "the line names what could not be removed: {why}");
    assert!(!outcome.stderr.contains("gate-remote-started:"), "refused before the start marker");
    assert!(!marker.exists(), "the command never ran");
    assert_eq!(layout_record(&payload), "changing", "the record says the clear did not finish");

    drop(held);
    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "a clear that did not finish clears again: {again:?}");
    assert!(is_gone(&old), "the stale folder is gone");
    assert!(marker.exists(), "the command ran");
}

#[test]
fn box_run_replaces_a_junction_where_a_tree_or_its_git_folder_should_be() {
    let case = Case::new("box_run_replaces_a_junction_tree");
    let payload = changing_two_of_three(&case);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    let lib = PathBuf::from(pair_tree(&payload, "lib"));
    let tools = PathBuf::from(pair_tree(&payload, "tools"));
    let tools_git = tools.join(".git");
    let tree_target = canary(&case, "canary");
    fs::remove_dir_all(&lib).expect("the sibling's tree can be removed");
    junction(&lib, &tree_target);
    let git_target = canary(&case, "canary2");
    fs::remove_dir_all(&tools_git).expect("the sibling's .git can be removed");
    junction(&tools_git, &git_target);

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(entries_of(&tree_target), ["keep.txt"], "the tree's canary is untouched");
    assert_eq!(entries_of(&git_target), ["keep.txt"], "the .git's canary is untouched");
    assert!(is_real_folder(&lib), "the tree is a folder again");
    assert!(is_real_folder(&tools_git), "the .git is a folder again");
    let snapshots = &payload["SiblingSnapshots"];
    let lib_snapshot = snapshots["lib"].as_str().expect("lib's snapshot is a commit");
    let tools_snapshot = snapshots["tools"].as_str().expect("tools' snapshot is a commit");
    assert_eq!(git(&["-C", &shown(&lib), "rev-parse", "HEAD"]), lib_snapshot, "at its snapshot");
    assert_eq!(git(&["-C", &shown(&tools), "rev-parse", "HEAD"]), tools_snapshot, "at its snapshot");
}

#[test]
fn box_run_pair_then_single_leaves_no_gitlink_and_no_leaf_folder() {
    let case = Case::new("box_run_pair_then_single");
    let (pair, commits) = changing_pair(&case);
    assert_eq!(run_box(&case, &pair).code, Some(0), "the pair run passes");
    let mut single = renamed(&pair, 1);
    let object = single.as_object_mut().expect("the payload is an object");
    object.remove("Pair");
    object.remove("SiblingSnapshots");
    passed(&gate_box(&case, "preflight", &self::payload(&single), None));

    let outcome = run_box(&case, &single);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let mut entries = work_entries(&single);
    entries.sort();
    assert_eq!(entries, [".git", "a.txt", "change.cmd"], "the main repo's tree alone, in the work folder");
    let bare = format!("--git-dir={}", field(&single, "Bare"));
    let back = format!("refs/gate-back/{PAIR_KEY}");
    assert_eq!(
        git(&[&bare, "rev-parse", &format!("{back}^")]),
        commits[0],
        "the back commit is on the snapshot"
    );
    let listed = git(&[&bare, "ls-tree", "-r", &back]);
    assert!(!listed.lines().any(|line| line.starts_with("160000")), "no gitlink: {listed}");
    assert!(layout_record(&single).eq_ignore_ascii_case("single"), "{:?}", layout_record(&single));
}

#[test]
fn box_run_single_then_pair_leaves_no_work_git_folder() {
    let case = Case::new("box_run_single_then_pair");
    let mut single = box_payload(&case, PAIR_KEY, &[r".\change.cmd"]);
    snapshot(&case, &mut single, &[("change.cmd", "@echo changed> a.txt\r\n"), ("a.txt", "main\n")]);
    assert_eq!(run_box(&case, &single).code, Some(0), "the run of one repo passes");
    let mut pair = renamed(&single, 1);
    pair["Pair"] = json!({"Leaf": "app", "Siblings": ["lib"]});
    let commits = pair_snapshot(&case, &mut pair, &[("a.txt", "main again\n")], &[("lib", &[("b.txt", "lib\n")])]);

    let outcome = run_box(&case, &pair);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let mut entries = work_entries(&pair);
    entries.sort();
    assert_eq!(entries, ["app", "lib"], "no .git and no file of the old tree in the work folder");
    assert_eq!(git(&["-C", &pair_tree(&pair, "app"), "rev-parse", "HEAD"]), commits[0]);
}
