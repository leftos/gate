//! What stands in the way of a back commit's paths: local changes, folders and junctions.

use super::*;

/// Makes `link` a junction to `target`.
#[expect(clippy::disallowed_methods, reason = "a test's one mklink takes no spawn lock")]
fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("cmd.exe runs");
    assert!(made.status.success(), "a junction needs no privilege: {made:?}");
}

#[test]
fn a_returned_file_where_an_empty_folder_stands_is_refused() {
    let case = PairCase::new_with("way-empty-folder", &[("z.txt", "before\n")]);
    let app = case.plant(0, &[("gen", "gen\n"), ("z.txt", "box\n")]);
    std::fs::create_dir_all(case.root(0).join("gen")).expect("the empty folder can be made");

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
    assert!(case.root(0).join("gen").is_dir(), "the folder stays a folder");
    assert_eq!(
        std::fs::read_dir(case.root(0).join("gen")).expect("the folder is listed").count(),
        0,
        "nothing is written into the folder"
    );
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("z.txt")).expect("z.txt is there"),
        "before\n",
        "z.txt is untouched"
    );
    let refused = format!(
        "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    case.remove();
}

#[test]
fn a_returned_file_where_a_folder_of_ignored_files_stands_is_refused() {
    let case = PairCase::new_with("way-ignored-folder", &[("z.txt", "before\n")]);
    let app = case.plant(0, &[("gen", "gen\n"), ("z.txt", "box\n")]);
    put(&case.root(0).join("gen/ignored.txt"), "ignored\n");
    put(&case.root(0).join(".git/info/exclude"), "gen/\n");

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
        std::fs::read_to_string(case.root(0).join("gen/ignored.txt")).expect("the ignored file is there"),
        "ignored\n",
        "the ignored file stands"
    );
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("z.txt")).expect("z.txt is there"),
        "before\n",
        "z.txt is untouched"
    );
    let refused = format!(
        "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    case.remove();
}

#[test]
fn a_returned_file_replacing_a_tracked_folder_whose_only_file_it_deletes_is_applied() {
    let case = PairCase::new_with("way-replace-folder", &[("gen/a.txt", "a\n")]);
    case.plant_changes(0, &[("gen", "gen\n")], &["gen/a.txt"]);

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
    assert!(case.root(0).join("gen").is_file(), "the folder is replaced by the file");
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("gen")).expect("gen is there"),
        "gen\n",
        "the returned file is written"
    );
    assert_eq!(case.kept(0), None, "an applied back commit is not kept");
    case.remove();
}

#[test]
fn a_returned_file_where_a_folder_of_a_deleted_file_and_an_ignored_file_stands_is_refused() {
    let case = PairCase::new_with("way-ignored-extra", &[("gen/a.txt", "a\n")]);
    let app = case.plant_changes(0, &[("gen", "gen\n")], &["gen/a.txt"]);
    put(&case.root(0).join("gen/ignored.txt"), "ignored\n");
    put(&case.root(0).join(".git/info/exclude"), "gen/\n");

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
    assert!(case.root(0).join("gen").is_dir(), "the folder stays a folder");
    let refused = format!(
        "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    case.remove();
}

#[test]
fn a_returned_file_under_an_ignored_file_is_refused() {
    let case = PairCase::new("way-ignored-file");
    let app = case.plant(0, &[("gen/x.txt", "x\n")]);
    put(&case.root(0).join("gen"), "ignored\n");
    put(&case.root(0).join(".git/info/exclude"), "gen\n");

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
        std::fs::read_to_string(case.root(0).join("gen")).expect("gen is there"),
        "ignored\n",
        "the ignored file stands"
    );
    let refused = format!(
        "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    case.remove();
}

#[test]
fn a_returned_file_replacing_a_tracked_file_it_deletes_is_applied() {
    let case = PairCase::new_with("way-replace-file", &[("gen", "snap\n")]);
    case.plant_changes(0, &[("gen/x.txt", "x\n")], &["gen"]);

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
        std::fs::read_to_string(case.root(0).join("gen/x.txt")).expect("gen/x.txt is there"),
        "x\n",
        "the returned file is written in the new folder"
    );
    assert_eq!(case.kept(0), None, "an applied back commit is not kept");
    case.remove();
}

#[test]
fn a_returned_file_in_new_folders_applies() {
    let case = PairCase::new("way-new-folders");
    case.plant(0, &[("new/deep/x.txt", "x\n")]);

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
        std::fs::read_to_string(case.root(0).join("new/deep/x.txt")).expect("new/deep/x.txt is there"),
        "x\n",
        "the returned file is written"
    );
    case.remove();
}

#[test]
fn a_pair_with_one_repo_blocked_is_refused_whole() {
    let case = PairCase::new("pair-blocked");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("gen", "gen\n")]);
    std::fs::create_dir_all(case.root(1).join("gen")).expect("lib's folder can be made");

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
    assert!(case.root(1).join("gen").is_dir(), "lib's folder stays a folder");
    assert_eq!(
        std::fs::read_dir(case.root(1).join("gen")).expect("the folder is listed").count(),
        0,
        "nothing is written into lib's folder"
    );
    let refused = format!(
        "gate: remote changes not applied: lib: gen is in the way here; see git diff {} {}",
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

#[test]
fn a_pair_folder_appearing_after_its_repo_s_fetch_is_refused_before_any_write() {
    let case = PairCase::new("pair-way-recheck");
    let app = case.plant(0, &[("gen", "gen\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let count = case.folder.join("calls").to_string_lossy().replace('\\', "/");
    let changed = case.root(0).join("gen").to_string_lossy().replace('\\', "/");
    let pack = format!("f() {{ echo x >> '{count}'; if [ $(wc -l < '{count}') -ge 3 ]; then mkdir -p '{changed}'; fi; git-upload-pack \"$@\"; }}; f");
    let through = Through {
        local: case.local(),
        pack: Some(pack),
        interrupt: None,
        readied: Cell::new(0),
        locks: Vec::new(),
    };

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &through, |_| {});

    assert!(
        matches!(
            &ended,
            Ok(Synced {
                end: End::Status(1),
                reason: Some(_)
            })
        ),
        "{ended:?}"
    );
    assert!(case.root(0).join("gen").is_dir(), "the folder appeared");
    assert_eq!(
        std::fs::read_dir(case.root(0).join("gen")).expect("the folder is listed").count(),
        0,
        "nothing is written into app's folder"
    );
    assert!(!case.root(1).join("c.txt").exists(), "nothing is written to lib");
    let refused = format!(
        "gate: remote changes not applied: app: gen is in the way here; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(
        without_sync_back(&case),
        [
            refused,
            "gate: remote changes not applied to lib either: a sync-back of a pair is all or nothing".to_owned()
        ]
    );
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
    case.remove();
}

#[test]
fn a_returned_file_under_a_junction_to_a_folder_is_applied_through_it() {
    let case = PairCase::new_with("way-junction-above", &[("data/o.txt", "old\n")]);
    case.plant(0, &[("data/o.txt", "box\n")]);
    let target = case.folder.join("target-data");
    put(&target.join("o.txt"), "old\n");
    std::fs::remove_file(case.root(0).join("data/o.txt")).expect("the snapshot file is removed");
    std::fs::remove_dir(case.root(0).join("data")).expect("the snapshot folder is removed");
    junction(&case.root(0).join("data"), &target);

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
        std::fs::read_to_string(case.root(0).join("data/o.txt")).expect("data/o.txt is there through the junction"),
        "box\n",
        "the change is applied through the junction"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("o.txt")).expect("the target file is there"),
        "box\n",
        "the target holds the applied file"
    );
    assert_eq!(case.kept(0), None, "an applied back commit is not kept");
    case.remove();
}

#[test]
fn a_returned_file_in_a_new_folder_under_a_junction_is_applied() {
    let case = PairCase::new("way-junction-new-folder");
    case.plant(0, &[("data/new/x.txt", "x\n")]);
    let target = case.folder.join("target-new");
    std::fs::create_dir_all(&target).expect("the target folder can be made");
    junction(&case.root(0).join("data"), &target);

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
        std::fs::read_to_string(case.root(0).join("data/new/x.txt")).expect("data/new/x.txt is there through the junction"),
        "x\n",
        "the change is applied through the junction"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("new/x.txt")).expect("the target file is there"),
        "x\n",
        "the target holds the applied file"
    );
    case.remove();
}

#[test]
fn a_returned_file_under_a_junction_whose_target_is_gone_is_refused() {
    let case = PairCase::new("way-dangling-junction");
    let app = case.plant(0, &[("data/o.txt", "box\n")]);
    let target = case.folder.join("target-gone");
    std::fs::create_dir_all(&target).expect("the target folder can be made");
    junction(&case.root(0).join("data"), &target);
    std::fs::remove_dir(&target).expect("the target folder is removed");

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
        "gate: remote changes not applied: data is in the way here; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    assert!(
        std::fs::symlink_metadata(case.root(0).join("data")).is_ok(),
        "the junction is still there"
    );
    case.remove();
}

#[test]
fn a_returned_file_where_an_ignored_junction_stands_is_refused() {
    let case = PairCase::new("way-ignored-junction");
    let app = case.plant(0, &[("gen", "gen\n")]);
    let target = case.folder.join("target-gen");
    std::fs::create_dir_all(&target).expect("the target folder can be made");
    junction(&case.root(0).join("gen"), &target);
    put(&case.root(0).join(".git/info/exclude"), "gen\n");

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
        "gate: remote changes not applied: gen is in the way here; see git diff {} {}",
        &case.snapshots[0].commit[..8],
        &app[..8]
    );
    assert_eq!(without_sync_back(&case), [refused]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    assert!(std::fs::symlink_metadata(case.root(0).join("gen")).is_ok(), "the junction is still there");
    assert_eq!(
        std::fs::read_dir(&target).expect("the target is listed").count(),
        0,
        "nothing was written through the junction"
    );
    case.remove();
}
