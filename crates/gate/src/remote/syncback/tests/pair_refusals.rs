//! The refusals of a pair's sync-back, and the lines its repositories are named in.

use super::*;

#[test]
fn every_refused_repo_of_a_pair_is_said() {
    let case = PairCase::new("both-refused");
    let app = case.plant(0, &[(".gitmodules", "x\n")]);
    let lib = case.plant(1, &[(".gitmodules", "y\n")]);

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(
        without_sync_back(&case),
        [touched_in(&case, 0, &app), touched_in(&case, 1, &lib)],
        "no repo is left untouched"
    );
    case.remove();
}

/// lib's back commit adds `d.txt`, which the worktree holds untracked and ignored: the worktree still matches its
/// snapshot, but the patch cannot apply.
#[test]
fn a_failed_apply_check_applies_nothing_and_keeps_every_back_commit() {
    let case = PairCase::new("check");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("d.txt", "builder\n")]);
    put(&case.root(1).join("d.txt"), "local\n");

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    let ending = format!("); nothing was applied{KEPT_PAIR}");
    assert!(
        matches!(&ended, Err(End::Failed(why)) if why.starts_with("git apply --check failed in lib (") && why.ends_with(&ending)),
        "{ended:?}"
    );
    assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
    let local = std::fs::read_to_string(case.root(1).join("d.txt")).expect("d.txt is there");
    assert_eq!(local, "local\n", "nor to lib");
    assert_eq!(case.kept(0), Some(app), "app's back commit is kept");
    assert_eq!(case.kept(1), Some(lib), "lib's is");
    case.remove();
}

#[test]
fn a_pair_without_a_back_commits_line_applies_nothing() {
    let case = PairCase::new("no-line");
    case.plant(0, &[("b.txt", "b\n")]);
    case.plant(1, &[("c.txt", "c\n")]);

    let ended = case.synced(None);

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
    assert!(
        !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
        "nothing is applied"
    );
    assert_eq!((case.kept(0), case.kept(1)), (None, None), "nothing is kept");
    assert_eq!((case.quarantines(0), case.quarantines(1)), (0, 0), "nothing is fetched");
    assert_eq!(case.said(), [UNSAID]);
    case.remove();
}

#[test]
fn a_back_commits_line_naming_other_repos_applies_nothing() {
    let case = PairCase::new("other-names");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let entry = |name: &str, commit: &str| (name.to_owned(), Some(commit.to_owned()));
    let lines = [
        vec![entry("app", &app), entry("tools", &lib)],
        vec![entry("lib", &lib), entry("app", &app)],
        vec![entry("app", &app)],
        vec![entry("app", &app), entry("lib", &lib), ("tools".to_owned(), None)],
    ];

    for line in lines {
        let ended = case.synced(Some(&line));

        assert!(
            matches!(
                &ended,
                Ok(Synced {
                    end: End::Status(1),
                    reason: Some(_)
                })
            ),
            "{line:?}: {ended:?}"
        );
    }
    assert!(
        !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
        "nothing is applied"
    );
    assert_eq!((case.kept(0), case.kept(1)), (None, None), "nothing is kept");
    assert_eq!(case.said(), [UNSAID; 4]);
    case.remove();
}

/// What a pair run with no usable back commits line says.
const UNSAID: &str = "gate: remote changes not applied: the builder did not say which commits it made";

#[test]
fn a_forged_back_commits_line_is_not_applied_when_the_box_fails_after_the_command() {
    let case = PairCase::new("forged");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let forged = format!("gate: remote back commits: app {app}, lib {lib}");
    let mut kept = None;
    // The command prints a line that looks like the box's; the box's back commits then fail, and it says so after.
    for line in [forged.as_str(), "gate: remote back commits: failed"] {
        super::keep_back_commits_line(&mut kept, line, true);
    }
    let named = kept.as_deref().and_then(super::back_commits);

    let ended = case.synced(named.as_deref());

    assert_eq!(named, Some(Vec::new()), "the box's failed line names no commit");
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
    assert!(
        !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
        "nothing is applied"
    );
    assert_eq!((case.quarantines(0), case.quarantines(1)), (0, 0), "nothing is fetched");
    assert_eq!(case.said(), Vec::<String>::new(), "the box's own failure line says why");
    case.remove();
}

/// The upload-pack the builder runs changes app's `a.txt` from its third call on, lib's `ls-remote`: after app was
/// fetched and checked, before any write.
#[test]
fn a_worktree_changed_after_its_own_fetch_is_refused_before_any_write() {
    let case = PairCase::new("rechecked");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let count = case.folder.join("calls").to_string_lossy().replace('\\', "/");
    let changed = case.root(0).join("b.txt").to_string_lossy().replace('\\', "/");
    let pack =
        format!("f() {{ echo x >> '{count}'; if [ $(wc -l < '{count}') -ge 3 ]; then echo changed > '{changed}'; fi; git-upload-pack \"$@\"; }}; f");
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
    assert_eq!(
        std::fs::read_to_string(case.root(0).join("b.txt")).expect("the worktree's b.txt is there"),
        "changed\n",
        "the worktree's own change stands"
    );
    assert!(!case.root(1).join("c.txt").exists(), "nothing is written to lib");
    let refused = format!(
        "gate: remote changes not applied: app: the worktree changed during the run: b.txt; see git diff {} {}",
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

/// A patch held open, as a scanner holds a file it reads, cannot be removed: that is said, and nothing else.
#[test]
fn a_patch_left_after_a_successful_pair_apply_is_only_said() {
    let case = PairCase::new("patch-left");
    let patch = case.folder.join("gate-remote-1-0123.patch");
    put(&patch, "applied\n");
    let handle = held_open(&patch);

    case.with_attempt(&case.local(), None, |attempt| super::removed_or_said(attempt, &patch));

    drop(handle);
    let said = case.said();
    assert!(said.len() == 1 && said[0].starts_with("gate: cannot remove "), "{said:?}");
    assert!(patch.exists(), "the patch is still there");
    case.remove();
}

#[test]
fn a_pair_missing_a_sibling_snapshot_applies_nothing() {
    let case = PairCase::new("unmatched");
    let root = case.roots[0].clone();
    let run = RemoteRun {
        builder: gate_router::Builder {
            alias: "builder".to_owned(),
            os: gate_router::BuilderOs::Windows,
            root: None,
            slots: 1,
            id: None,
            data: None,
        },
        root: root.clone(),
        root_id: crate::route::root_id(&root).expect("the main worktree's id is read"),
        leaf: "app".to_owned(),
        siblings: vec![CarriedSibling {
            name: "lib".to_owned(),
            root: sibling_root(&root, "lib"),
            id: FolderId { volume: 1, file: [2; 16] },
            repo: "lib".to_owned(),
            inputs: Vec::new(),
            inputs_file: None,
        }],
        absent_siblings: Vec::new(),
        carried_folders_problem: None,
        user_tools: Vec::new(),
        user_tools_problem: None,
        repo: "app".to_owned(),
        key: KEY.to_owned(),
        subfolder: String::new(),
        pattern: "*".to_owned(),
        words: Vec::new(),
        fallback: Vec::new(),
        program_named: false,
        outputs: Vec::new(),
        inputs: Vec::new(),
        inputs_file: None,
        dropped_no_build: false,
        send: None,
        outputs_list: None,
        outputs_withheld: false,
        failure_outputs: Vec::new(),
        desktop: None,
        source_revision: None,
        later: Vec::new(),
        balanced: None,
        cross_build: None,
        cross_build_blocked: None,
        bins_withheld: false,
        declared: gate_router::Declared::No,
        pre_restore: None,
        standings: gate_router::balance::Standings::default(),
    };
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&root, &case.log, &state);
    call.siblings = crate::remote::carried(&run.root, &run.siblings).expect("the sibling is carried");
    let transport = case.local();
    let mut attempt = Attempt::for_tests(&call, &transport);

    let targets = super::targets(&call, &case.snapshots[0], &[]);
    let ended = super::unmatched(&mut attempt, 0);

    assert!(targets.is_none(), "no target is made of a pair missing a sibling's snapshot");
    assert!(
        matches!(
            &ended,
            Synced {
                end: End::Status(1),
                reason: Some(_)
            }
        ),
        "{ended:?}"
    );
    assert_eq!(
        case.said(),
        ["gate: remote changes not applied: the run's sibling snapshots do not match its siblings"]
    );
    case.remove();
}

#[test]
fn an_unadvertised_back_commit_names_its_repo_and_reason() {
    let case = PairCase::new("unadvertised");
    let app = case.plant(0, &[("b.txt", "b\n")]);

    // lib's bare repository holds no back ref, whatever the line names.
    let ended = case.synced(Some(&line_of([Some(&app), Some(&app)])));

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert!(!case.root(0).join("b.txt").exists(), "nothing is applied to app");
    assert_eq!(
        without_sync_back(&case),
        [
            format!(
                "gate: remote changes not applied: lib: the builder does not have the commit it named ({})",
                &app[..8]
            ),
            "gate: remote changes not applied to app either: a sync-back of a pair is all or nothing".to_owned()
        ]
    );
    case.remove();
}

#[test]
fn a_pair_fetch_stopped_at_its_cap_names_its_repo() {
    let case = PairCase::new("fetch-cap");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &case.local(), |attempt| attempt.fetch_cap = 1);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    let said = without_sync_back(&case);
    for (at, repo) in PAIR.iter().enumerate() {
        let named = format!("gate: remote sync-back stopped: {repo}: the fetch wrote more than ");
        assert!(said.get(at).is_some_and(|line| line.starts_with(&named)), "{said:?}");
    }
    assert!(
        !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
        "nothing is applied"
    );
    case.remove();
}

/// `--test-remote-interrupt-at apply` raises the interrupt once both patches were written and checked, just before
/// the first apply: the check before the writes is all that stops them.
#[test]
fn an_interrupt_before_the_writes_applies_nothing() {
    let case = PairCase::new("interrupt-apply");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &case.roots[at]), PAIR[at], &case.snapshots[at], KEY));
    let line = line_of([Some(&app), Some(&lib)]);
    let transport = case.local();

    let ended = case.with_attempt(&transport, Some(interrupt), |attempt| {
        attempt.interrupt_at = Some("apply");
        sync_back(attempt, &targets, Some(&line), 0, false)
    });

    assert!(matches!(&ended, Err(End::Interrupted)), "{ended:?}");
    assert!(
        !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
        "nothing is applied in either repo"
    );
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
    assert_eq!(
        without_sync_back(&case),
        [format!(
            "gate: the run was interrupted; the changes are kept: see git diff in each repo at {KEPT}"
        )]
    );
    case.remove();
}

/// The interrupt is raised as lib's fetch is readied, after app's back commit was taken and before any write.
#[test]
fn an_interrupt_in_the_first_phase_keeps_what_was_taken_and_applies_nothing() {
    let case = PairCase::new("interrupt");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let through = Through {
        local: case.local(),
        pack: None,
        interrupt: Some(interrupt),
        readied: Cell::new(0),
        locks: Vec::new(),
    };
    let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &case.roots[at]), PAIR[at], &case.snapshots[at], KEY));
    let line = line_of([Some(&app), Some(&lib)]);

    let ended = case.with_attempt(&through, Some(interrupt), |attempt| sync_back(attempt, &targets, Some(&line), 0, false));

    assert!(matches!(&ended, Err(End::Interrupted)), "{ended:?}");
    assert!(
        !case.root(0).join("b.txt").exists() && !case.root(1).join("c.txt").exists(),
        "nothing is applied"
    );
    assert_eq!(case.kept(0), Some(app), "app's taken back commit is kept");
    assert_eq!(
        without_sync_back(&case),
        [format!(
            "gate: the run was interrupted; the changes are kept: see git diff in each repo at {KEPT}"
        )]
    );
    case.remove();
}
