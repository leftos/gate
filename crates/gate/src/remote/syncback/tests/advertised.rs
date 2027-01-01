//! What the builder advertises for the back commit, and a run that has none.

use super::*;

/// The line a pair says for `app`, a repository whose back commit the box called `none`.
const UNCHANGED_APP: &str = "gate: the command changed no tracked file in app on builder; nothing to bring back";

/// The transport of `case` that moves app's back ref between its `ls-remote` and its fetch, to another commit made
/// from the same snapshot, so the fetch does not bring the one advertised.
fn moved_before_the_fetch(case: &PairCase) -> Through {
    let scratch = case.folder.join("scratch-app");
    asked(&scratch, &[], &["reset", "--quiet", "--hard", &case.snapshots[0].commit]).expect("the clone goes back to the snapshot");
    let moved = planted_on(case, 0, "e.txt", "refs/heads/moved");
    let bare = case.folder.join("builder").join("app.git").to_string_lossy().replace('\\', "/");
    on_fetch(case, &format!("git --git-dir='{bare}' update-ref refs/gate-back/{KEY} {moved}"))
}

#[test]
fn an_advertised_commit_the_fetch_did_not_bring_fails_a_single_sync_back() {
    let case = PairCase::new("single-moved");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let through = moved_before_the_fetch(&case);
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

    let ended = case.with_attempt(&through, None, |attempt| sync_back(attempt, &[target], None, 0, false));

    assert!(matches!(&ended, Err(End::Failed(why)) if why.contains(&app)), "{ended:?}");
    assert!(
        !case.root(0).join("b.txt").exists() && !case.root(0).join("e.txt").exists(),
        "nothing is applied"
    );
    assert_eq!(case.kept(0), None, "there is no commit here to keep");
    assert_eq!(case.quarantines(0), 0, "no quarantine is left");
    case.remove();
}

#[test]
fn an_advertised_commit_the_fetch_did_not_bring_fails_a_stage() {
    let case = stage_case("stage-moved", &[]);
    let app = case.plant(0, &[("a.txt", "fixed\n")]);
    let through = moved_before_the_fetch(&case);

    let (ended, staged) = staged_through(&case, &through, 0);

    assert!(matches!(&ended, Err(End::Failed(why)) if why.contains(&app)), "{ended:?}");
    assert_eq!(staged, None, "the stage never came to its checks");
    assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
    assert_eq!(staged_names(&case), "", "nothing is staged");
    case.remove();
}

/// The worktree's store holds the back commit already, named by no ref, so the fetch brings no object of it.
#[test]
fn a_back_commit_the_store_already_holds_is_applied() {
    let case = PairCase::new("already-held");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let bare = case.folder.join("builder").join("app.git");
    let back_ref = format!("refs/gate-back/{KEY}");
    let words = [
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        "--",
        &bare.to_string_lossy(),
        &back_ref,
    ];
    asked(case.root(0), &[], &words).expect("the store is given the commit");
    asked(case.root(0), &[], &["cat-file", "-e", &app]).expect("the store holds it");

    let ended = single_app(&case);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert!(case.root(0).join("b.txt").exists(), "the change is applied");
    assert_eq!(case.quarantines(0), 0, "no quarantine is left");
    case.remove();
}

#[test]
fn a_ref_the_line_calls_none_is_ignored() {
    let case = PairCase::new("none");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    case.plant(1, &[("c.txt", "c\n")]);

    let ended = case.synced(Some(&line_of([Some(&app), None])));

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
    assert!(!case.root(1).join("c.txt").exists(), "lib's advertised ref is not fetched");
    assert_eq!(case.quarantines(1), 0);
    let said = case.said();
    assert_eq!(
        said.len(),
        4,
        "lib's none line, the start line, app's synced line and the end line: {said:?}"
    );
    assert_eq!(said[0], UNCHANGED_LIB, "lib's back commit is none, said before the step opens");
    assert_eq!(said[1], SYNCING);
    assert_eq!(said[2], "gate: synced back 1 file(s) in app: b.txt");
    assert!(
        said[3].starts_with("gate: sync-back from builder ended in ") && said[3].ends_with(" s"),
        "the end line closes the step, its figure any: {said:?}"
    );
    case.remove();
}

/// A single repository whose box said its command left the tree as the snapshot had it says the command changed
/// nothing there, and nothing else: no step opens without a back commit.
#[test]
fn a_single_sync_back_the_box_says_made_no_back_commit_says_the_command_changed_nothing() {
    let case = PairCase::new("single-unchanged");
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

    let ended = case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, true));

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
        case.said(),
        ["gate: the command changed no tracked file on builder; nothing to bring back"],
        "the run says the command changed nothing on the builder"
    );
    case.remove();
}

/// A single repository whose box said nothing of a back commit says nothing of a command that changed nothing
/// there: a back commit that failed, a killed run and a run that ended before its command all leave the files
/// where they are, and none of them means the command changed nothing.
#[test]
fn a_single_sync_back_the_box_says_nothing_of_stays_silent() {
    let case = PairCase::new("single-back-silent");
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

    let ended = case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, false));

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
        case.said(),
        Vec::<String>::new(),
        "the box said nothing of a back commit; nothing here says it changed nothing"
    );
    case.remove();
}

/// A pair whose line calls every repository `none` says one line for each, in pair order, and neither the step's
/// start nor its end line, the run ending as its command did.
#[test]
fn a_pair_the_box_says_changed_nothing_says_one_line_for_each_repo() {
    let case = PairCase::new("all-none");

    let ended = case.synced(Some(&line_of([None, None])));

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
        case.said(),
        [UNCHANGED_APP, UNCHANGED_LIB],
        "one line per repo, in pair order, and no step"
    );
    assert_eq!(case.quarantines(0) + case.quarantines(1), 0, "nothing is fetched");
    case.remove();
}

/// lib's `a.txt` is held open without delete sharing, as a scanner holds it: reading it, as the check does, works,
/// but the apply cannot replace it.
#[test]
fn a_write_failing_after_the_check_names_applied_and_not_applied() {
    let case = PairCase::new("write");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("a.txt", "changed\n")]);
    let handle = held_open(&case.root(1).join("a.txt"));

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    drop(handle);
    let ending = format!("); applied: app; not applied: lib{KEPT_PAIR}");
    assert!(
        matches!(&ended, Err(End::Failed(why)) if why.starts_with("git apply failed in lib (") && why.ends_with(&ending)),
        "{ended:?}"
    );
    assert!(case.root(0).join("b.txt").exists(), "app's change was applied");
    let unchanged = std::fs::read_to_string(case.root(1).join("a.txt")).expect("a.txt is there");
    assert_eq!(unchanged, "a\n", "lib's was not");
    assert_eq!(case.kept(0), Some(app), "app's back commit is kept");
    assert_eq!(case.kept(1), Some(lib), "lib's is");
    assert!(!case.said().iter().any(|line| line.contains("synced back")), "{:?}", case.said());
    case.remove();
}
