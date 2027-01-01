//! The worktree's lock and the fetch's place while a sync-back works.

use super::*;

/// The lock of the worktree at `at` in `case`'s pair, held by another run until the sender it hands back is sent to.
fn locked_elsewhere(case: &PairCase, at: usize) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    held_elsewhere(&lock_name(&state, &case.roots[at]))
}

/// What a sync-back whose worktree `app`'s lock another run holds says before it gives up.
const APP_WAITED: &str = "gate: remote waiting for the worktree app: another run holds it";

#[test]
fn a_single_sync_back_whose_worktree_lock_is_held_elsewhere_keeps_its_back_commit() {
    let case = PairCase::new("single-locked");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
    let transport = case.local();
    let (release, holder) = locked_elsewhere(&case, 0);

    let ended = case.with_attempt(&transport, None, |attempt| {
        no_lock_wait(attempt);
        sync_back(attempt, &[target], None, 0, false)
    });

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    let held = format!(
        "another run held the worktree app for more than 0 s; the changes are kept: {}",
        see_diff(&case.snapshots[0].commit, &app)
    );
    assert!(matches!(&ended, Err(End::Failed(why)) if *why == held), "{ended:?}");
    assert!(!case.root(0).join("b.txt").exists(), "nothing is applied");
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    assert_eq!(case.quarantines(0), 0, "no quarantine is left");
    let said = case.said();
    assert_eq!(said.len(), 3, "the start line, the lock's line and the end line: {said:?}");
    assert_eq!(
        said[0], SYNCING,
        "the step opens once the back commit is known, before the lock is waited for"
    );
    assert_eq!(said[1], APP_WAITED);
    assert!(
        said[2].starts_with("gate: sync-back from builder ended in ") && said[2].ends_with(" s"),
        "the end line closes the step, its figure any: {said:?}"
    );
    case.remove();
}

/// The back commit a single repository's sync-back refuses closes the step it opened: its end line comes after the
/// refusal.
#[test]
fn a_single_sync_back_refused_after_its_start_says_its_end() {
    let case = PairCase::new("single-refused");
    case.plant(0, &[(".gitmodules", "x\n")]);
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

    let ended = case.with_attempt(&case.local(), None, |attempt| sync_back(attempt, &[target], None, 0, false));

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
    let said = case.said();
    assert_eq!(said.len(), 3, "the start line, the refusal and the end line: {said:?}");
    assert_eq!(said[0], SYNCING);
    assert!(said[1].starts_with("gate: remote changes not applied:"), "{said:?}");
    assert!(
        said[2].starts_with("gate: sync-back from builder ended in ") && said[2].ends_with(" s"),
        "the refusal is inside the step, its figure any: {said:?}"
    );
    case.remove();
}

/// A pair whose first named repository the builder does not advertise opens its step all the same, and closes it
/// after the line saying the commit was not applied.
#[test]
fn a_pair_whose_first_named_repo_is_unadvertised_opens_and_closes_its_step() {
    let case = PairCase::new("first-unadvertised");
    case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);

    // app is named with lib's commit, which the builder advertises for lib alone.
    let ended = case.synced(Some(&line_of([Some(&lib), None])));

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
    let said = case.said();
    assert_eq!(
        said.len(),
        4,
        "lib's none line, the start line, the line saying the commit was not applied, and the end line: {said:?}"
    );
    assert_eq!(said[0], UNCHANGED_LIB, "lib's back commit is none, said before the step opens");
    assert_eq!(said[1], SYNCING, "the step opens before the first named repo's work");
    assert!(
        said[2].starts_with("gate: remote changes not applied: app: the builder does not have the commit it named"),
        "{said:?}"
    );
    assert!(
        said[3].starts_with("gate: sync-back from builder ended in ") && said[3].ends_with(" s"),
        "the end line closes the step, its figure any: {said:?}"
    );
    case.remove();
}

#[test]
fn a_pair_waits_only_for_the_locks_of_repos_with_a_back_commit() {
    let case = PairCase::new("pair-locked");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    case.plant(1, &[("c.txt", "c\n")]);
    let line = line_of([Some(&app), None]);

    let (release, holder) = locked_elsewhere(&case, 0);
    let app_held = case.synced_with(Some(&line), &case.local(), no_lock_wait);
    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    let (release, holder) = locked_elsewhere(&case, 1);
    let lib_held = case.synced_with(Some(&line), &case.local(), no_lock_wait);
    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");

    let held = format!("another run held the worktree app for more than 0 s{KEPT_PAIR}");
    assert!(matches!(&app_held, Err(End::Failed(why)) if *why == held), "{app_held:?}");
    assert!(
        matches!(
            &lib_held,
            Ok(Synced {
                end: End::Status(0),
                reason: None
            })
        ),
        "lib's back commit is none, so its held lock is not waited for: {lib_held:?}"
    );
    assert!(case.root(0).join("b.txt").exists(), "app's change is applied once its lock is free");
    assert!(!case.root(1).join("c.txt").exists(), "lib's advertised ref is not fetched");
    assert_eq!(case.quarantines(1), 0);
    let said = case.said();
    assert_eq!(
        said.len(),
        8,
        "each attempt says lib's none line, opens and closes a step of its own, the refused one's around the lock's \
         line: {said:?}"
    );
    assert_eq!(said[0], UNCHANGED_LIB, "lib's back commit is none, said before the step opens");
    assert_eq!(said[1], SYNCING, "the refused attempt opens its step before its lock is waited for");
    assert_eq!(said[2], APP_WAITED);
    assert_eq!(
        said[4], UNCHANGED_LIB,
        "the second attempt says lib's none line again, before its own step"
    );
    assert_eq!(said[5], SYNCING);
    assert_eq!(said[6], "gate: synced back 1 file(s) in app: b.txt");
    for end in [&said[3], &said[7]] {
        assert!(
            end.starts_with("gate: sync-back from builder ended in ") && end.ends_with(" s"),
            "each attempt's step ends after its own lines, its figure any: {said:?}"
        );
    }
    case.remove();
}

/// The local transport of `case`, and the count of the fetches made through it: another run takes and lets go both
/// worktrees' locks as each repository's push target is asked for, before its `ls-remote`, and just before each fetch.
fn another_run_beside(case: &PairCase) -> (Through, Rc<Cell<u32>>) {
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let locks: Vec<String> = case.roots.iter().map(|root| lock_name(&state, root)).collect();
    let fetches = Rc::new(Cell::new(0));
    let (counted, at_fetch) = (Rc::clone(&fetches), locks.clone());
    BEFORE_FETCH.set(Some(Box::new(move |_: &Path| {
        passed_by_another_run(&at_fetch);
        counted.set(counted.get() + 1);
    })));
    let through = Through {
        local: case.local(),
        pack: None,
        interrupt: None,
        readied: Cell::new(0),
        locks,
    };
    (through, fetches)
}

/// The commit stage of `case`'s app with lib its sibling through `transport`, for hooks that passed, once `tweak`
/// has set the attempt up: how its sync-back ended, and how the stage did.
fn pair_staged(case: &PairCase, transport: &dyn Transport, tweak: impl FnOnce(&mut Attempt<'_, '_>)) -> (Result<Synced, End>, Option<Staged>) {
    let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &case.roots[at]), PAIR[at], &case.snapshots[at], KEY));
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&case.roots[0], &case.log, &state);
    call.commit_stage = true;
    let mut attempt = Attempt::for_tests(&call, transport);
    tweak(&mut attempt);
    let ended = sync_back(&mut attempt, &targets, None, 0, false);
    (ended, attempt.staged)
}

/// Ends each wait of `attempt` for a worktree lock at once.
fn no_lock_wait(attempt: &mut Attempt<'_, '_>) {
    attempt.lock_wait = Duration::ZERO;
}

#[test]
fn a_single_sync_back_holds_no_worktree_lock_while_the_builder_answers() {
    let case = PairCase::new("single-unlocked");
    case.plant(0, &[("b.txt", "b\n")]);
    let (through, fetches) = another_run_beside(&case);
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);

    let ended = case.with_attempt(&through, None, |attempt| sync_back(attempt, &[target], None, 0, false));

    BEFORE_FETCH.set(None);
    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(fetches.get(), 1, "the back commit is fetched");
    assert!(case.root(0).join("b.txt").exists(), "its change is applied");
    case.remove();
}

#[test]
fn a_pair_holds_no_worktree_lock_while_the_builder_answers() {
    let case = PairCase::new("pair-unlocked");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let (through, fetches) = another_run_beside(&case);

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &through, |_| {});

    BEFORE_FETCH.set(None);
    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(fetches.get(), 2, "each back commit is fetched");
    assert!(
        case.root(0).join("b.txt").exists() && case.root(1).join("c.txt").exists(),
        "both changes are applied"
    );
    case.remove();
}

/// lib's back commit is a stale one, which the stage fetches, ignores and goes past to app's.
#[test]
fn a_stage_holds_no_worktree_lock_while_the_builder_answers() {
    let case = stage_case("stage-unlocked", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);
    case.plant(1, &[("c.txt", "c\n")]);
    planted_on(&case, 1, "e.txt", &format!("refs/gate-back/{KEY}"));
    let (through, fetches) = another_run_beside(&case);

    let (ended, staged) = pair_staged(&case, &through, |_| {});

    BEFORE_FETCH.set(None);
    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Applied(1)));
    assert_eq!(fetches.get(), 2, "lib's back commit and app's are fetched");
    case.remove();
}

/// The user's own `git fetch` in the worktree names another commit in `FETCH_HEAD`: the sync-back neither reads it
/// nor writes it.
#[test]
fn a_sync_back_leaves_the_worktree_s_fetch_head_alone() {
    let case = PairCase::new("fetch-head");
    case.plant(0, &[("b.txt", "b\n")]);
    let fetch_head = case.root(0).join(".git").join("FETCH_HEAD");
    let planted = format!("{}\t\tbranch 'main' of elsewhere\n", case.snapshots[0].commit);
    put(&fetch_head, &planted);

    let ended = single_app(&case);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert!(case.root(0).join("b.txt").exists(), "the change is applied");
    assert_eq!(
        std::fs::read_to_string(&fetch_head).expect("FETCH_HEAD can be read"),
        planted,
        "FETCH_HEAD is as the user's fetch left it"
    );
    case.remove();
}

#[test]
fn a_pair_whose_worktree_lock_is_held_elsewhere_keeps_every_back_commit() {
    let case = PairCase::new("pair-locked-kept");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let (release, holder) = locked_elsewhere(&case, 0);

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &case.local(), no_lock_wait);

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    let held = format!("another run held the worktree app for more than 0 s{KEPT_PAIR}");
    assert!(matches!(&ended, Err(End::Failed(why)) if *why == held), "{ended:?}");
    assert_eq!(without_sync_back(&case), [APP_WAITED]);
    assert!(nothing_written(&case), "nothing is written");
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), Some(lib)), "both back commits are kept");
    assert_eq!((case.quarantines(0), case.quarantines(1)), (0, 0), "no quarantine is left");
    case.remove();
}

#[test]
fn a_stage_whose_worktree_lock_is_held_elsewhere_keeps_its_back_commit() {
    let case = stage_case("stage-locked-kept", &[]);
    let back = case.plant(0, &[("a.txt", "fixed\n")]);
    let before = index_bytes(&case);
    let (release, holder) = locked_elsewhere(&case, 0);

    let (ended, staged) = pair_staged(&case, &case.local(), no_lock_wait);

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    let held = format!(
        "another run held the worktree app for more than 0 s; the changes are kept: {}",
        see_diff(&case.snapshots[0].commit, &back)
    );
    assert!(matches!(&ended, Err(End::Failed(why)) if *why == held), "{ended:?}");
    assert_eq!(staged, None, "the stage never came to its checks");
    assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
    assert!(index_bytes(&case) == before, "the real index is byte for byte as it was");
    assert_eq!(case.kept(0), Some(back), "the fixes are kept");
    assert_eq!(case.quarantines(0), 0, "no quarantine is left");
    case.remove();
}

/// A stage neither reads nor writes its sibling's worktree, so another run's hold of it is no wait.
#[test]
fn a_stage_does_not_wait_for_its_sibling_s_worktree_lock() {
    let case = stage_case("stage-sibling-locked", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);
    let (release, holder) = locked_elsewhere(&case, 1);

    let (ended, staged) = pair_staged(&case, &case.local(), no_lock_wait);

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Applied(1)));
    assert_eq!(without_sync_back(&case), Vec::<String>::new(), "nothing is waited for");
    case.remove();
}

/// The interrupt is raised once the sync-back says it waits for the worktree, its back commit fetched by then.
#[test]
fn an_interrupt_while_the_worktree_lock_is_waited_for_keeps_the_back_commit() {
    let case = PairCase::new("interrupt-lock-wait");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let interrupt = Interrupt::install().expect("the console handler is installed");
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
    let (release, holder) = locked_elsewhere(&case, 0);
    let ended = std::sync::atomic::AtomicBool::new(false);
    let order = std::sync::atomic::Ordering::SeqCst;

    let end = std::thread::scope(|scope| {
        scope.spawn(|| {
            let waits = || std::fs::read_to_string(&case.log).is_ok_and(|log| log.contains(APP_WAITED));
            while !waits() && !ended.load(order) {
                std::thread::sleep(Duration::from_millis(10));
            }
            interrupt.raise();
        });
        let end = case.with_attempt(&case.local(), Some(interrupt), |attempt| sync_back(attempt, &[target], None, 0, false));
        ended.store(true, order);
        end
    });

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    assert!(matches!(&end, Err(End::Interrupted)), "{end:?}");
    assert!(!case.root(0).join("b.txt").exists(), "nothing is applied");
    let kept = format!(
        "gate: the run was interrupted; the changes are kept: {}",
        see_diff(&case.snapshots[0].commit, &app)
    );
    assert_eq!(without_sync_back(&case), [APP_WAITED.to_owned(), kept]);
    assert_eq!(case.kept(0), Some(app), "the back commit is kept");
    assert_eq!(case.quarantines(0), 0, "no quarantine is left");
    case.remove();
}

#[test]
fn a_held_worktree_lock_is_said_beside_the_sibling_s_failed_transfer() {
    let case = PairCase::new("lock-and-transfer");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);
    let (release, holder) = locked_elsewhere(&case, 0);

    let ended = case.synced_with(Some(&line_of([Some(&app), Some(&lib)])), &from_call(&case, 4, "exit 1"), no_lock_wait);

    release.send(()).expect("the other run is still there");
    holder.join().expect("the other run ends");
    assert_ended_by_lib_s_fetch(&case, &ended);
    assert_eq!(
        without_retries(&case),
        [
            APP_WAITED,
            "gate: remote changes not applied: another run held the worktree app for more than 0 s"
        ]
    );
    assert!(nothing_written(&case), "nothing is written");
    assert_eq!((case.kept(0), case.kept(1)), (Some(app), None), "app's back commit is kept");
    case.remove();
}
