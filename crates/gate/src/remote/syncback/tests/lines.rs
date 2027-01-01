//! The lines a sync-back says: how it ends, what it leaves unapplied and what the checkout converts.

use super::*;

/// Where the lines of a kept back commit point, for [`SNAPSHOT`] and [`BACK`].
const SEE: &str = "see git diff b8a48121 8e8777a0";

#[test]
fn a_failure_whose_changes_are_kept_says_where_to_see_them() {
    assert_eq!(see_diff(SNAPSHOT, BACK), SEE);
    let (end, said) = after_keep(End::Failed("git apply failed".to_owned()), Ok(()), SEE);
    assert!(
        matches!(&end, End::Failed(why) if why == "git apply failed; the changes are kept: see git diff b8a48121 8e8777a0"),
        "{end:?}"
    );
    assert_eq!(said, None, "the failure's own line says it");
}

/// The lines a sync-back says when the command changed nothing, the builder and the pair's repository named in each.
#[test]
fn a_sync_back_that_changed_nothing_says_so() {
    assert_eq!(
        unchanged_line("builder"),
        "gate: the command changed no tracked file on builder; nothing to bring back"
    );
    assert_eq!(
        pair_unchanged_line("app", "builder"),
        "gate: the command changed no tracked file in app on builder; nothing to bring back"
    );
    assert_eq!(
        pair_unchanged_line("a\r\nb", "builder"),
        r"gate: the command changed no tracked file in a\r\nb on builder; nothing to bring back",
        "a name from the builder cannot break the line"
    );
}

/// The two lines a sync-back says around its work, the builder that made the back commit named in each.
#[test]
fn a_sync_back_says_its_start_and_end() {
    assert_eq!(syncing_line("mac-1"), "gate: syncing back from mac-1");
    assert_eq!(
        sync_back_ended_line("mac-1", Duration::from_millis(1240)),
        "gate: sync-back from mac-1 ended in 1.2 s"
    );
}

#[test]
fn a_failure_whose_changes_could_not_be_kept_says_both_reasons() {
    let (end, said) = after_keep(End::Failed("git apply failed".to_owned()), Err("git update-ref failed".to_owned()), SEE);
    assert!(
        matches!(&end, End::Failed(why) if why == "git apply failed; the changes could not be kept either: git update-ref failed"),
        "{end:?}"
    );
    assert_eq!(said, None);
}

#[test]
fn an_interrupt_whose_changes_are_kept_stays_an_interrupt_and_says_where_they_are() {
    let (end, said) = after_keep(End::Interrupted, Ok(()), SEE);
    assert!(matches!(end, End::Interrupted), "{end:?}");
    assert_eq!(
        said.as_deref(),
        Some("gate: the run was interrupted; the changes are kept: see git diff b8a48121 8e8777a0")
    );
}

#[test]
fn an_interrupt_whose_changes_could_not_be_kept_fails_with_both() {
    let (end, said) = after_keep(End::Interrupted, Err("git update-ref failed".to_owned()), SEE);
    assert!(
        matches!(&end, End::Failed(why) if why == "the run was interrupted, and the changes could not be kept: git update-ref failed"),
        "{end:?}"
    );
    assert_eq!(said, None);
}

#[test]
fn any_other_end_stands_and_a_failed_keep_beside_it_is_said() {
    let (end, said) = after_keep(End::Status(3), Err("git update-ref failed".to_owned()), SEE);
    assert!(matches!(end, End::Status(3)), "{end:?}");
    assert_eq!(said.as_deref(), Some("gate: the changes could not be kept: git update-ref failed"));
    let (end, said) = after_keep(End::Status(3), Ok(()), SEE);
    assert!(matches!(end, End::Status(3)), "{end:?}");
    assert_eq!(said, None);
}

#[test]
fn a_back_commit_of_this_snapshot_alone_is_one_parent_and_it() {
    assert!(from_snapshot(&format!("{BACK} {SNAPSHOT}"), SNAPSHOT), "one parent, the snapshot");
    assert!(
        !from_snapshot(&format!("{BACK} 6a1c2f3d4e5f60718293a4b5c6d7e8f90a1b2c3d"), SNAPSHOT),
        "another parent"
    );
    assert!(!from_snapshot(BACK, SNAPSHOT), "no parent at all");
    assert!(!from_snapshot("", SNAPSHOT), "no line");
    assert!(
        !from_snapshot(&format!("{BACK} {SNAPSHOT} 6a1c2f3d4e5f60718293a4b5c6d7e8f90a1b2c3d"), SNAPSHOT),
        "two parents"
    );
}

#[test]
fn only_the_ref_named_whole_is_the_advertised_back_commit() {
    let lines = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect::<Vec<_>>();
    let reference = "refs/gate-back/app-1a2b3c4d";
    assert_eq!(advertised(&lines(&[&format!("{BACK}\t{reference}")]), reference), Some(BACK.to_owned()));
    assert_eq!(
        advertised(
            &lines(&[&format!("{SNAPSHOT}\trefs/gate-back/x/{reference}"), &format!("{BACK}\t{reference}")]),
            reference
        ),
        Some(BACK.to_owned()),
        "a ref that ends in the name is another's"
    );
    assert_eq!(
        advertised(&lines(&[&format!("{SNAPSHOT}\trefs/gate-back/x/{reference}")]), reference),
        None
    );
    assert_eq!(advertised(&lines(&["warning: something", ""]), reference), None, "no ref line");
}

#[test]
fn a_change_the_worktree_did_not_touch_is_applied() {
    assert_eq!(overlap(&paths(&["a.txt"]), &[]), None, "a clean worktree meets nothing");
}

#[test]
fn a_change_the_worktree_changed_is_refused() {
    assert_eq!(overlap(&paths(&["a.txt"]), &paths(&["a.txt"])), Some(named("a.txt", 0)));
}

#[test]
fn a_folder_compared_without_regard_to_case_is_refused() {
    assert_eq!(overlap(&paths(&["Dir/A.txt"]), &paths(&["dir/a.txt"])), Some(named("Dir/A.txt", 0)));
}

#[test]
fn a_local_file_where_the_remote_adds_a_folder_is_refused() {
    assert_eq!(overlap(&paths(&["dir"]), &paths(&["dir/x.txt"])), Some(named("dir", 0)));
    assert_eq!(
        overlap(&paths(&["dir"]), &paths(&["dir/x.txt", "dir/y.txt"])),
        Some(named("dir", 0)),
        "one remote path meeting two local ones is named once"
    );
}

#[test]
fn a_remote_file_where_the_worktree_has_a_folder_is_refused() {
    assert_eq!(overlap(&paths(&["dir/x.txt"]), &paths(&["dir"])), Some(named("dir/x.txt", 0)));
    assert_eq!(
        overlap(&paths(&["dir/x.txt", "dir/y.txt"]), &paths(&["dir"])),
        Some(named("dir/x.txt", 1)),
        "each remote path meeting the local one is counted"
    );
}

#[test]
fn a_shared_name_prefix_is_no_overlap() {
    assert_eq!(
        overlap(&paths(&["dir/x.txt"]), &paths(&["dir2/y.txt", "dir.txt"])),
        None,
        "a prefix is a folder only across a separator"
    );
}

#[test]
fn a_remote_delete_meeting_a_local_edit_is_refused() {
    let case = PairCase::new("remote-delete-local-edit");
    let app = case.plant_changes(0, &[], &["a.txt"]);
    put(&case.root(0).join("a.txt"), "edited\n");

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
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("a.txt")).expect("a.txt is there"),
        "edited\n",
        "the worktree's own edit stands"
    );
    let refused = format!(
        "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    case.remove();
}

#[test]
fn a_local_delete_meeting_a_remote_change_is_refused() {
    let case = PairCase::new("local-delete-remote-edit");
    let app = case.plant(0, &[("a.txt", "box\n")]);
    std::fs::remove_file(case.root(0).join("a.txt")).expect("a.txt is removed");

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
    assert!(!case.root(0).join("a.txt").exists(), "the worktree's own deletion stands");
    let refused = format!(
        "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    case.remove();
}

#[test]
fn a_changed_gitattributes_file_at_any_depth_or_case_is_refused() {
    assert_eq!(overlap(&paths(&["a.txt"]), &paths(&[".gitattributes"])), Some(named(".gitattributes", 0)));
    assert_eq!(
        overlap(&paths(&["a.txt"]), &paths(&["sub/.GitAttributes"])),
        Some(named("sub/.GitAttributes", 0))
    );
    assert_eq!(
        overlap(&paths(&["a.txt"]), &paths(&["a.txt", ".gitattributes"])),
        Some(named("a.txt", 0)),
        "remote paths meeting local ones win over the attributes file"
    );
    assert_eq!(
        overlap(&paths(&["a.txt"]), &paths(&[".gitattributes", "sub/.gitattributes"])),
        Some(named(".gitattributes", 1)),
        "the attributes files are listed in the worktree's order"
    );
}

#[test]
fn two_overlaps_name_the_first_and_count_the_rest() {
    assert_eq!(overlap(&paths(&["a.txt", "c.txt"]), &paths(&["a.txt", "c.txt"])), Some(named("a.txt", 1)));
    assert_eq!(
        overlap(&paths(&["c.txt", "a.txt"]), &paths(&["a.txt", "c.txt"])),
        Some(named("c.txt", 1)),
        "the remote changes' own order names the first"
    );
}

#[test]
fn the_sync_back_lines_cut_the_commits_to_eight_hex_digits() {
    assert_eq!(
        ignored_line(BACK, SNAPSHOT),
        "gate: ignored stale remote changes 8e8777a0: not made from snapshot b8a48121"
    );
    assert_eq!(
        not_applied_line(
            SNAPSHOT,
            BACK,
            &Overlap {
                first: "a.txt".to_owned(),
                more: 0
            }
        ),
        "gate: remote changes not applied: the worktree changed during the run: a.txt; see git diff b8a48121 8e8777a0"
    );
    assert_eq!(
        in_the_way_line("gen", SNAPSHOT, BACK),
        "gate: remote changes not applied: gen is in the way here; see git diff b8a48121 8e8777a0"
    );
    assert_eq!(
        in_the_way_line("a\nb", SNAPSHOT, BACK),
        r"gate: remote changes not applied: a\nb is in the way here; see git diff b8a48121 8e8777a0",
        "a name from the worktree cannot break the line"
    );
    assert_eq!(
        not_applied_line(
            SNAPSHOT,
            BACK,
            &Overlap {
                first: "a.txt".to_owned(),
                more: 1
            }
        ),
        "gate: remote changes not applied: the worktree changed during the run: a.txt and 1 more; see git diff b8a48121 8e8777a0"
    );
    assert_eq!(
        not_applied_line(
            SNAPSHOT,
            BACK,
            &Overlap {
                first: "a\nb.txt".to_owned(),
                more: 0
            }
        ),
        r"gate: remote changes not applied: the worktree changed during the run: a\nb.txt; see git diff b8a48121 8e8777a0",
        "a name from the worktree cannot break the line"
    );
    assert_eq!(
        ignored_line("abc", "de"),
        "gate: ignored stale remote changes abc: not made from snapshot de"
    );
    assert_eq!(
        touched_line(".gitignore", SNAPSHOT, BACK),
        "gate: remote changes not applied: they touch .gitignore, which a sync-back never writes; see git diff b8a48121 8e8777a0"
    );
    assert_eq!(
        touched_line("a\n.gitignore", SNAPSHOT, BACK),
        r"gate: remote changes not applied: they touch a\n.gitignore, which a sync-back never writes; see git diff b8a48121 8e8777a0",
        "a name from the builder cannot break the line"
    );
}

#[test]
fn the_synced_back_line_names_the_files_and_says_zero_with_nothing_after_the_colon() {
    let names = ["made-on-box.txt".to_owned()];
    assert_eq!(synced_line(&names), "gate: synced back 1 file(s): made-on-box.txt");
    assert_eq!(synced_line(&[]), "gate: synced back 0 file(s): ", "as PowerShell joins no names");
    let two = ["a.txt".to_owned(), "b.txt".to_owned()];
    assert_eq!(synced_line(&two), "gate: synced back 2 file(s): a.txt, b.txt");
    let forged = ["a\r\ngate: forged".to_owned()];
    assert_eq!(
        synced_line(&forged),
        r"gate: synced back 1 file(s): a\r\ngate: forged",
        "a name from the builder cannot break the line"
    );
}
