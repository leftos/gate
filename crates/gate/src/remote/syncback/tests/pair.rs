//! A pair's sync-back, all or nothing: what is applied, kept and said for both repositories.

use super::*;

#[test]
fn a_pair_syncs_back_every_changed_repo_main_first() {
    let case = PairCase::new("synced");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n"), ("e.txt", "e\n")]);

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    assert!(
        matches!(
            &ended,
            Ok(Synced {
                end: End::Status(0),
                reason: None
            })
        ),
        "{ended:?}"
    );
    assert!(case.root(0).join("b.txt").exists(), "app's change is applied");
    assert!(case.root(1).join("c.txt").exists() && case.root(1).join("e.txt").exists(), "lib's are");
    let said = case.said();
    assert_eq!(said.len(), 4, "one start line, two synced lines and one end line: {said:?}");
    assert_eq!(said[0], SYNCING, "the pair's one start line comes before every fetch");
    assert_eq!(said[1], "gate: synced back 1 file(s) in app: b.txt");
    assert_eq!(said[2], "gate: synced back 2 file(s) in lib: c.txt, e.txt");
    assert!(
        said[3].starts_with("gate: sync-back from builder ended in ") && said[3].ends_with(" s"),
        "the pair's one end line comes after every repo, its figure any: {said:?}"
    );
    case.remove();
}

#[test]
fn a_pair_refusal_names_the_repo_and_applies_nothing() {
    let case = PairCase::new("refused");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[(".gitmodules", "x\n")]);

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    let not_applied = Some(super::PAIR_NOT_APPLIED);
    assert!(
        matches!(&ended, Ok(Synced { end: End::Status(1), reason }) if *reason == not_applied),
        "{ended:?}"
    );
    assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
    assert!(!case.root(1).join(".gitmodules").exists(), "nor to lib");
    assert_eq!(
        without_sync_back(&case),
        [
            touched_in(&case, 1, &lib),
            "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned()
        ]
    );
    assert_eq!(case.kept(0), Some(app), "app's back commit is kept");
    assert_eq!(case.kept(1), Some(lib), "lib's is");
    case.remove();
}

#[test]
fn a_disjoint_local_edit_lets_the_change_in_and_logs_one_other_file() {
    let case = PairCase::new("disjoint-log");
    case.plant(0, &[("b.txt", "b\n")]);
    put(&case.root(0).join("a.txt"), "local\n");

    let ended = single_app(&case);

    assert!(
        matches!(
            &ended,
            Ok(Synced {
                end: End::Status(0),
                reason: None
            })
        ),
        "{ended:?}"
    );
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("b.txt")).expect("b.txt is there"),
        "b\n",
        "the remote change is applied"
    );
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
        "local\n",
        "the local edit stands"
    );
    assert_eq!(case.kept(0), None, "an applied back commit is not kept");
    assert_eq!(
        without_sync_back(&case),
        [
            "gate: synced back 1 file(s): b.txt".to_owned(),
            "gate: 1 other file(s) changed here during the run; the remote changes touch none of them".to_owned()
        ]
    );
    case.remove();
}

#[test]
fn a_change_the_worktree_changed_the_same_way_is_refused() {
    let case = PairCase::new("same-way");
    let app = case.plant(0, &[("a.txt", "same\n")]);
    put(&case.root(0).join("a.txt"), "same\n");

    let ended = single_app(&case);

    assert!(
        matches!(
            &ended,
            Ok(Synced {
                end: End::Status(1),
                reason: None
            })
        ),
        "{ended:?}"
    );
    let refused = format!(
        "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
        "same\n",
        "a local change to the same content is no special case"
    );
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    case.remove();
}

#[test]
fn a_local_commit_of_another_file_does_not_refuse_the_change() {
    let case = PairCase::new("local-commit");
    case.plant(0, &[("a.txt", "remote\n")]);
    let root = case.root(0).to_path_buf();
    BEFORE_FETCH.set(Some(Box::new(move |_| {
        put(&root.join("b.txt"), "committed\n");
        asked(&root, &[], &["add", "b.txt"]).expect("b.txt is added");
        asked(&root, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "local"]].concat()).expect("b.txt is committed");
    })));

    let ended = single_app(&case);

    BEFORE_FETCH.set(None);
    assert!(
        matches!(
            &ended,
            Ok(Synced {
                end: End::Status(0),
                reason: None
            })
        ),
        "{ended:?}"
    );
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
        "remote\n",
        "the remote change is applied"
    );
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("b.txt")).expect("b.txt is there"),
        "committed\n",
        "the committed local file stays"
    );
    assert_ne!(
        asked(case.root(0), &[], &["rev-parse", "HEAD"]).expect("HEAD is read").trim_end(),
        case.snapshots[0].commit,
        "the local commit was made here during the run"
    );
    assert_eq!(
        without_sync_back(&case),
        [
            "gate: synced back 1 file(s): a.txt".to_owned(),
            "gate: 1 other file(s) changed here during the run; the remote changes touch none of them".to_owned()
        ]
    );
    case.remove();
}

#[test]
fn a_pair_refuses_whole_when_one_repo_overlaps() {
    let case = PairCase::new("pair-one-overlaps");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    put(&case.root(1).join("c.txt"), "local\n");

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    assert!(
        matches!(
            &ended,
            Ok(Synced {
                end: End::Status(1),
                reason: Some(reason)
            }) if *reason == super::PAIR_NOT_APPLIED
        ),
        "{ended:?}"
    );
    assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
    assert_eq!(
        std::fs::read_to_string(case.root(1).join("c.txt")).expect("c.txt is there"),
        "local\n",
        "lib's own change stands"
    );
    let refused = format!(
        "gate: remote changes not applied: lib: the worktree changed during the run: c.txt; see git diff {} {}",
        &case.snapshots[1].commit[..8],
        &lib[..8]
    );
    assert_eq!(
        without_sync_back(&case),
        [
            refused,
            "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned()
        ]
    );
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
    case.remove();
}

/// A pair whose repository at `refused` has a back commit the first phase refuses, and whose other one holds a local
/// edit its back commit meets: both refusals are said, the first phase's first, and nothing is written.
fn both_refusals_said(name: &str, refused: usize) {
    let overlapped = 1 - refused;
    let case = PairCase::new(name);
    let touching = case.plant(refused, &[(".gitmodules", "x\n")]);
    let meeting = case.plant(overlapped, &[("a.txt", "box\n"), ("c.txt", "c\n")]);
    put(&case.root(overlapped).join("a.txt"), "local\n");
    let mut commits = [Some(touching.as_str()); 2];
    commits[overlapped] = Some(&meeting);

    let ended = case.synced(Some(&line_of(commits)));

    assert!(
        matches!(&ended, Ok(Synced { end: End::Status(1), reason: Some(reason) }) if *reason == super::PAIR_NOT_APPLIED),
        "{ended:?}"
    );
    assert!(!case.root(refused).join(".gitmodules").exists(), "nothing is written to the refused repo");
    let local = std::fs::read_to_string(case.root(overlapped).join("a.txt")).expect("a.txt is there");
    assert_eq!(local, "local\n", "the local edit stands");
    assert!(!case.root(overlapped).join("c.txt").exists(), "nor is anything written beside it");
    let overlap = format!(
        "gate: remote changes not applied: {}: the worktree changed during the run: a.txt; see git diff {} {}",
        PAIR[overlapped],
        &case.snapshots[overlapped].commit[..8],
        &meeting[..8]
    );
    assert_eq!(without_sync_back(&case), [touched_in(&case, refused, &touching), overlap]);
    assert_eq!(case.kept(refused), Some(touching), "the refused back commit is kept");
    assert_eq!(case.kept(overlapped), Some(meeting), "and the overlapping one");
    case.remove();
}

#[test]
fn a_pair_says_an_overlap_in_lib_beside_app_s_first_phase_refusal() {
    both_refusals_said("app-refused-lib-met", 0);
}

#[test]
fn a_pair_says_an_overlap_in_app_beside_lib_s_first_phase_refusal() {
    both_refusals_said("lib-refused-app-met", 1);
}

/// Makes `git add -A` fail in app's worktree: a new file there goes through a required clean filter that fails.
fn comparison_broken(case: &PairCase) {
    for (key, value) in [("filter.slow.clean", "false"), ("filter.slow.required", "true")] {
        asked(case.root(0), &[], &["config", key, value]).expect("the filter is configured");
    }
    put(&case.root(0).join(".git/info/attributes"), "*.slow filter=slow\n");
    put(&case.root(0).join("held.slow"), "held\n");
}

/// lib's fetch fails, so the run ends with its reason, and app's own failed comparison is not lost beside it.
#[test]
fn a_failed_comparison_is_said_when_the_sibling_s_transfer_fails() {
    let case = PairCase::new("compare-and-transfer");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    comparison_broken(&case);

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &from_call(&case, 4, "exit 1"), |_| {});

    assert_ended_by_lib_s_fetch(&case, &ended);
    let said = without_retries(&case);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("gate: remote changes not applied: app: git ")
            && said[0].contains(" add -A ")
            && said[0].contains("held.slow: clean filter 'slow' failed"),
        "app's failure is said, naming it: {said:?}"
    );
    assert!(nothing_written(&case), "nothing is written");
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "app's back commit is kept");
    case.remove();
}

#[test]
fn an_overlap_is_said_when_the_sibling_s_transfer_fails() {
    let case = PairCase::new("overlap-and-transfer");
    let app = case.plant(0, &[("a.txt", "box\n"), ("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    put(&case.root(0).join("a.txt"), "local\n");

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &from_call(&case, 4, "exit 1"), |_| {});

    assert_ended_by_lib_s_fetch(&case, &ended);
    let refused = format!(
        "gate: remote changes not applied: app: the worktree changed during the run: a.txt; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_retries(&case), [refused]);
    assert_eq!(text_of(&case, "a.txt"), "local\n", "the local edit stands");
    assert!(nothing_written(&case), "nothing is written");
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "app's back commit is kept");
    case.remove();
}

#[test]
fn a_failed_comparison_fails_the_pair_and_keeps_both_back_commits() {
    let case = PairCase::new("compare-fails");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    comparison_broken(&case);

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    assert!(
        matches!(&ended, Err(End::Failed(why))
            if why.contains(" add -A ") && why.contains("clean filter 'slow' failed") && why.ends_with(KEPT_PAIR)),
        "{ended:?}"
    );
    assert_eq!(without_sync_back(&case), Vec::<String>::new(), "the run's own end says it");
    assert!(nothing_written(&case), "nothing is written");
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
    case.remove();
}

/// What `case` says when lib's fetched commit `stale` is ignored and app could have been applied.
fn ignored_in_lib(case: &PairCase, stale: &str) -> [String; 2] {
    [
        format!(
            "gate: ignored stale remote changes {}: lib: not made from snapshot {}",
            &stale[..8],
            &case.snapshots[1].commit[..8]
        ),
        "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned(),
    ]
}

#[test]
fn a_stale_back_commit_of_another_parent_applies_nothing_in_a_pair() {
    let case = PairCase::new("stale-parent");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    case.plant(1, &[("c.txt", "c\n")]);
    let stale = planted_on(&case, 1, "e.txt", &format!("refs/gate-back/{KEY}"));

    let ended = case.synced(Some(&line_of([Some(&app), Some(&stale)])));

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(without_sync_back(&case), ignored_in_lib(&case, &stale));
    assert!(nothing_written(&case) && !case.root(1).join("e.txt").exists(), "nothing is written");
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "only app's is kept");
    case.remove();
}

/// lib's ref moves between its `ls-remote` and its fetch to another commit, itself made from this run's snapshot: the
/// one the box named is not here, which is the run's failure, and app's is kept.
#[test]
fn a_moved_ref_s_commit_of_the_same_snapshot_applies_nothing_in_a_pair() {
    let case = PairCase::new("stale-moved");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let scratch = case.folder.join("scratch-lib");
    asked(&scratch, &[], &["reset", "--quiet", "--hard", &case.snapshots[1].commit]).expect("the clone goes back to the snapshot");
    let moved = planted_on(&case, 1, "e.txt", "refs/heads/moved");
    let bare = case.folder.join("builder").join("lib.git").to_string_lossy().replace('\\', "/");
    let through = from_call(&case, 4, &format!("git --git-dir='{bare}' update-ref refs/gate-back/{KEY} {moved}"));

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &through, |_| {});

    assert!(
        matches!(&ended, Err(End::Failed(why)) if why.contains(&lib) && why.ends_with(KEPT_PAIR)),
        "{ended:?}"
    );
    assert_eq!(without_sync_back(&case), Vec::<String>::new(), "the run's own end says it");
    assert!(nothing_written(&case) && !case.root(1).join("e.txt").exists(), "nothing is written");
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "only app's is kept");
    case.remove();
}

/// A stage ignores such a commit and ends as one whose hooks changed nothing.
#[test]
fn a_stale_back_commit_of_another_parent_is_ignored_by_a_stage() {
    let case = stage_case("stale-stage", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);
    let stale = planted_on(&case, 0, "a.txt", &format!("refs/gate-back/{KEY}"));

    let (ended, staged) = staged_through(&case, &case.local(), 0);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Clean));
    let ignored = format!(
        "gate: ignored stale remote changes {}: not made from snapshot {}",
        &stale[..8],
        &case.snapshots[0].commit[..8]
    );
    assert_eq!(without_sync_back(&case), [ignored]);
    assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
    assert_eq!(staged_names(&case), "", "nothing is staged");
    assert_eq!(case.kept(0), None, "nothing is kept");
    case.remove();
}

#[test]
fn a_pair_applies_a_disjoint_edit_in_each_repo() {
    let case = PairCase::new("pair-disjoint");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    put(&case.root(0).join("a.txt"), "app local\n");
    put(&case.root(1).join("a.txt"), "lib local\n");

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    assert!(
        matches!(
            &ended,
            Ok(Synced {
                end: End::Status(0),
                reason: None
            })
        ),
        "{ended:?}"
    );
    assert_eq!(
        (
            std::fs::read_to_string(case.root(0).join("b.txt")).expect("b.txt is there"),
            std::fs::read_to_string(case.root(1).join("c.txt")).expect("c.txt is there")
        ),
        ("b\n".to_owned(), "c\n".to_owned()),
        "both remote changes are applied"
    );
    assert_eq!(
        (
            std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
            std::fs::read_to_string(case.root(1).join("a.txt")).expect("a.txt is there")
        ),
        ("app local\n".to_owned(), "lib local\n".to_owned()),
        "both local edits stand"
    );
    assert_eq!(
        without_sync_back(&case),
        [
            "gate: synced back 1 file(s) in app: b.txt".to_owned(),
            "gate: 1 other file(s) changed here during the run in app; the remote changes touch none of them".to_owned(),
            "gate: synced back 1 file(s) in lib: c.txt".to_owned(),
            "gate: 1 other file(s) changed here during the run in lib; the remote changes touch none of them".to_owned()
        ]
    );
    case.remove();
}
