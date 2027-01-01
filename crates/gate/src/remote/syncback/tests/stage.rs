//! The sync-back of a commit stage: what is staged, refused and left as it was.

use super::*;

/// The `HEAD` app's stage sent.
fn sent_head(case: &PairCase) -> String {
    case.snapshots[0].head.clone().expect("a stage's snapshot names its HEAD")
}

/// The line ending a stage refused from the tests' builder, and nothing written.
const STAGE_KEPT: &str = "the fixes are kept at refs/gate-remote/app-1a2b3c4d-back";

#[test]
fn a_stage_applies_the_hooks_fixes_to_the_index_and_worktree() {
    let case = stage_case("stage-applied", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);

    let (ended, staged, checked) = checked_through(&case, &case.local(), 0);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Applied(1)));
    assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
    assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages it");
    let unstaged = asked(case.root(0), &[], &["diff", "--name-only"]).expect("the unstaged names are listed");
    assert_eq!(unstaged, "", "the worktree and the index agree");
    assert_eq!(case.kept(0), None, "an applied back commit is not kept");
    let tree = asked(case.root(0), &[], &["write-tree"]).expect("the real index's tree is written");
    assert_eq!(
        checked,
        Some(Ok(Checked {
            head: sent_head(&case),
            tree: tree.trim_end().to_owned()
        })),
        "the checked tree is the real index's once the fixes are applied"
    );
    case.remove();
}

/// `len` bytes no pack shrinks, from a fixed seed, so every run stages the same tree.
fn incompressible(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut bytes = Vec::with_capacity(len);
    while bytes.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    bytes.truncate(len);
    bytes
}

/// A commit stage's sync-back fetches only what its fix changed: the snapshot no PC ref names is the fetch's
/// negotiation tip, so the 4 MiB the stage sent is not sent back, and a fetch capped at 1 MiB goes through.
#[test]
fn a_stage_s_sync_back_fetches_only_what_the_fix_changed() {
    let mut case = stage_case("stage-fetch-tip", &[]);
    let root = case.root(0).to_path_buf();
    std::fs::write(root.join("big.bin"), incompressible(4 << 20)).expect("the big file can be written");
    asked(&root, &[], &["add", "-A"]).expect("the files are staged");
    let tree = asked(&root, &[], &["write-tree"]).expect("the staged tree is written");
    let made = asked(
        &root,
        &[],
        &[&COMMITTER[..], &["commit-tree", tree.trim_end(), "-m", "snapshot"]].concat(),
    )
    .expect("the stage's snapshot is made");
    made.trim_end().clone_into(&mut case.snapshots[0].commit);
    let snapshot = case.snapshots[0].commit.clone();
    assert_eq!(
        asked(&root, &[], &["rev-list", "--parents", "-n", "1", &snapshot])
            .expect("git answers")
            .split_whitespace()
            .count(),
        1,
        "the snapshot is parentless, as a stage's is"
    );
    let named = asked(&root, &[], &["for-each-ref", "--format=%(objectname)"]).expect("the refs are listed");
    assert!(!named.lines().any(|line| line.trim_end() == snapshot), "no PC ref names the snapshot");
    let bare = case.folder.join("builder").join("app.git");
    asked(
        &root,
        &[],
        &["push", "--quiet", &bare.to_string_lossy(), &format!("{snapshot}:refs/gate/{KEY}")],
    )
    .expect("the snapshot is pushed as a real run leaves it");
    let scratch = case.folder.join("scratch-app");
    asked(&case.folder, &[], &["init", "--quiet", &scratch.to_string_lossy()]).expect("the scratch repository is made");
    asked(&scratch, &[], &["fetch", "--quiet", &bare.to_string_lossy(), &format!("refs/gate/{KEY}")]).expect("the snapshot is fetched");
    asked(&scratch, &[], &["checkout", "--quiet", "FETCH_HEAD"]).expect("the snapshot is checked out");
    put(&scratch.join("a.txt"), "fixed\n");
    asked(&scratch, &[], &["add", "a.txt"]).expect("the fix is staged");
    asked(&scratch, &[], &[&COMMITTER[..], &["commit", "--quiet", "-m", "back"]].concat()).expect("the back commit is made");
    asked(
        &scratch,
        &[],
        &["push", "--quiet", &bare.to_string_lossy(), &format!("HEAD:refs/gate-back/{KEY}")],
    )
    .expect("the back commit is pushed");
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&case.roots[0], &case.log, &state);
    call.commit_stage = true;
    let transport = case.local();
    let mut attempt = Attempt::for_tests(&call, &transport);
    attempt.fetch_cap = 1_048_576;

    let ended = sync_back(&mut attempt, &[target], None, 0, false);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(attempt.staged, Some(Staged::Applied(1)), "the fix is applied");
    assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
    assert_eq!(
        asked(&root, &[], &["show", ":a.txt"]).expect("the index's a.txt is read"),
        "fixed\n",
        "the index stages the fix"
    );
    assert!(
        !case.said().iter().any(|line| line.contains("gate: remote sync-back stopped:")),
        "the fetch was not stopped at its cap: {:?}",
        case.said()
    );
    case.remove();
}

#[test]
fn a_stage_with_no_back_commit_still_checks_head_and_the_index() {
    let case = stage_case("stage-none", &[]);

    let (clean, clean_staged, clean_checked) = checked_through(&case, &case.local(), 0);
    put(&case.root(0).join("b.txt"), "b\n");
    asked(case.root(0), &[], &["add", "b.txt"]).expect("b.txt is staged");
    let (moved, moved_staged, moved_checked) = checked_through(&case, &case.local(), 0);

    assert!(matches!(&clean, Ok(Synced { end: End::Status(0), .. })), "{clean:?}");
    assert_eq!(clean_staged, Some(Staged::Clean));
    let sent = asked(case.root(0), &[], &["rev-parse", &format!("{}^{{tree}}", case.snapshots[0].commit)]).expect("the sent tree reads");
    assert_eq!(
        clean_checked,
        Some(Ok(Checked {
            head: sent_head(&case),
            tree: sent.trim_end().to_owned()
        })),
        "a clean stage's checked tree is the one sent"
    );
    assert!(matches!(&moved, Ok(Synced { end: End::Status(1), .. })), "{moved:?}");
    assert_eq!(moved_staged, Some(Staged::Refused));
    assert_eq!(moved_checked, None, "a refused stage checked nothing");
    let refused = "gate: commit refused: the index changed while the hooks ran on builder; nothing was written";
    assert!(case.said().iter().any(|line| line == refused), "{:?}", case.said());
    case.remove();
}

#[test]
fn a_stage_whose_head_moved_refuses_and_writes_nothing() {
    let case = stage_case("stage-head", &[]);
    let back = case.plant(0, &[("a.txt", "fixed\n")]);
    let head = case.root(0).join(".git").join("HEAD").to_string_lossy().replace('\\', "/");
    let through = on_fetch(&case, &format!("echo 'ref: refs/heads/moved' > '{head}'"));

    let (ended, staged, checked) = checked_through(&case, &through, 0);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Refused));
    assert_eq!(checked, None, "a refused stage checked nothing");
    let refused = "gate: commit refused: HEAD moved while the hooks ran on builder; nothing was written";
    assert!(case.said().iter().any(|line| line == refused), "{:?}", case.said());
    assert_eq!(text_of(&case, "a.txt"), "a\n", "the worktree is as it was");
    assert_eq!(case.kept(0), Some(back), "the fixes are kept");
    case.remove();
}

#[test]
fn a_stage_whose_index_changed_refuses_and_writes_nothing() {
    let case = stage_case("stage-index", &[]);
    let back = case.plant(0, &[("a.txt", "fixed\n")]);
    let index = case.root(0).join(".git").join("index");
    let other = case.folder.join("other.index");
    std::fs::copy(&index, &other).expect("the index can be copied");
    put(&case.root(0).join("b.txt"), "b\n");
    asked(case.root(0), &[("GIT_INDEX_FILE", other.as_os_str())], &["add", "b.txt"]).expect("b.txt is staged in the other index");
    let shown = |path: &Path| path.to_string_lossy().replace('\\', "/");
    let through = on_fetch(&case, &format!("cp '{}' '{}'", shown(&other), shown(&index)));

    let (ended, staged) = staged_through(&case, &through, 0);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Refused));
    let refused = "gate: commit refused: the index changed while the hooks ran on builder; nothing was written";
    assert!(case.said().iter().any(|line| line == refused), "{:?}", case.said());
    assert_eq!(text_of(&case, "a.txt"), "a\n", "the worktree is as it was");
    assert_eq!(case.kept(0), Some(back), "the fixes are kept");
    case.remove();
}

#[test]
fn a_stage_whose_hooks_added_a_path_refuses_and_keeps_the_back_commit() {
    let case = stage_case("stage-added", &[]);
    let back = case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "b\n"), ("c.txt", "c\n")]);

    let (ended, staged) = staged_through(&case, &case.local(), 0);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Refused));
    let refused = format!("gate: commit refused: the hooks on builder added b.txt and 1 more; {STAGE_KEPT}");
    assert!(case.said().contains(&refused), "{:?}", case.said());
    assert!(!case.root(0).join("b.txt").exists(), "nothing is written");
    assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
    assert_eq!(case.kept(0), Some(back), "the back commit is kept");
    case.remove();
}

#[test]
fn a_stage_whose_fixes_clash_with_an_unstaged_edit_refuses_and_writes_nothing() {
    let case = stage_case("stage-clash", &[]);
    let back = case.plant(0, &[("a.txt", "fixed\n")]);
    put(&case.root(0).join("a.txt"), "mine\n");

    let (ended, staged) = staged_through(&case, &case.local(), 0);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Refused));
    let refused = format!("gate: commit refused: the hooks' fixes clash with unstaged edits; {STAGE_KEPT}");
    let see = format!("gate: see git diff {} {}", &case.snapshots[0].commit[..8], &back[..8]);
    assert!(case.said().contains(&refused) && case.said().contains(&see), "{:?}", case.said());
    assert!(crate::remote::log_texts(&case.log).contains("+fixed"), "the patch is in the log");
    assert_eq!(text_of(&case, "a.txt"), "mine\n", "the unstaged edit stands");
    assert_eq!(staged_names(&case), "", "nothing is staged");
    assert_eq!(case.kept(0), Some(back), "the fixes are kept");
    case.remove();
}

#[test]
fn a_stage_whose_hooks_failed_puts_its_fixes_in_the_worktree_only() {
    let case = stage_case("stage-failed", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);

    let (ended, staged, checked) = checked_through(&case, &case.local(), 3);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(3), .. })), "{ended:?}");
    assert_eq!(
        staged,
        Some(Staged::HooksFailed {
            status: 3,
            fixes: Fixes::Worktree
        })
    );
    assert_eq!(checked, None, "hooks that failed checked nothing");
    let said = "gate: the hooks failed on builder (status 3); their fixes are in the worktree, unstaged";
    assert!(case.said().iter().any(|line| line == said), "{:?}", case.said());
    assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
    assert_eq!(staged_names(&case), "", "nothing is staged");
    case.remove();
}

#[test]
fn a_stage_whose_hooks_failed_keeps_fixes_that_clash() {
    let case = stage_case("stage-failed-clash", &[]);
    let back = case.plant(0, &[("a.txt", "fixed\n")]);
    put(&case.root(0).join("a.txt"), "mine\n");

    let (ended, staged) = staged_through(&case, &case.local(), 3);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(3), .. })), "{ended:?}");
    assert_eq!(
        staged,
        Some(Staged::HooksFailed {
            status: 3,
            fixes: Fixes::Kept
        })
    );
    let said = format!("gate: the hooks failed on builder (status 3); their fixes clash with unstaged edits and are kept at {KEPT}");
    assert!(case.said().contains(&said), "{:?}", case.said());
    assert_eq!(text_of(&case, "a.txt"), "mine\n", "the unstaged edit stands");
    assert_eq!(case.kept(0), Some(back), "the fixes are kept");
    case.remove();
}

#[test]
fn a_stage_refusal_leaves_the_real_index_byte_identical() {
    let case = stage_case("stage-bytes", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);
    put(&case.root(0).join("a.txt"), "mine\n");
    let before = index_bytes(&case);

    let (_, staged) = staged_through(&case, &case.local(), 0);

    assert_eq!(staged, Some(Staged::Refused));
    assert!(index_bytes(&case) == before, "the real index is byte for byte as it was");
    assert!(!case.root(0).join(".git").join("index.lock").exists(), "no lock is left");
    case.remove();
}

/// app's `a.txt` is held open without delete sharing, as a scanner holds it: the checks read it, but the apply
/// cannot replace it.
#[test]
fn a_stage_apply_that_fails_partway_names_the_paths_and_both_restores() {
    let case = stage_case("stage-partway", &[("b.txt", "b\n")]);
    let back = case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "fixed\n")]);
    let handle = held_open(&case.root(0).join("a.txt"));

    let (ended, staged, checked) = checked_through(&case, &case.local(), 0);

    drop(handle);
    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::ApplyFailed { status: 0 }));
    assert_eq!(checked, None, "a failed apply checked nothing");
    let said = case.said();
    let failed = said
        .iter()
        .find(|line| line.starts_with("gate: commit refused: the hooks' fixes could not be written: "))
        .cloned()
        .unwrap_or_default();
    assert!(!failed.is_empty(), "the failure is said: {said:?}");
    for part in [
        "the index is unchanged, but these files may have been rewritten or removed: a.txt b.txt;",
        "to go back to what was staged: git restore --worktree -- a.txt b.txt;",
        &format!("to take the fixes: git restore --source={KEPT} --staged --worktree -- a.txt b.txt"),
    ] {
        assert!(failed.contains(part), "{part} is in {failed}");
    }
    assert_eq!(staged_names(&case), "", "nothing is staged");
    assert_eq!(case.kept(0), Some(back), "the fixes are kept");
    case.remove();
}

/// [`checked_through`] for passed hooks, app's index held open with no sharing while its checked tree is read.
fn checked_with_the_index_held(case: &PairCase) -> StagedChecked {
    let held: std::rc::Rc<std::cell::RefCell<Option<File>>> = std::rc::Rc::default();
    let holder = std::rc::Rc::clone(&held);
    super::BEFORE_CHECKED_TREE.set(Some(Box::new(move |root: &Path| {
        let index = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(root.join(".git").join("index"))
            .expect("the index can be held");
        holder.replace(Some(index));
    })));

    let through = checked_through(case, &case.local(), 0);

    super::BEFORE_CHECKED_TREE.set(None);
    drop(held.take().expect("the stage read its checked tree"));
    through
}

#[test]
fn a_clean_stage_whose_checked_tree_cannot_be_read_still_passes_and_carries_why() {
    let case = stage_case("stage-clean-unchecked", &[]);

    let (ended, staged, checked) = checked_with_the_index_held(&case);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Clean), "the stage's end stands");
    let why = checked
        .expect("a passed stage carries its checked tree or why")
        .expect_err("the copy failed");
    assert!(why.starts_with("cannot copy the index "), "{why}");
    case.remove();
}

#[test]
fn an_applied_stage_whose_checked_tree_cannot_be_read_still_applies_and_carries_why() {
    let case = stage_case("stage-applied-unchecked", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);

    let (ended, staged, checked) = checked_with_the_index_held(&case);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Applied(1)), "the stage's end stands");
    assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages the fix");
    let why = checked
        .expect("a passed stage carries its checked tree or why")
        .expect_err("the copy failed");
    assert!(why.starts_with("cannot copy the index "), "{why}");
    case.remove();
}

#[test]
fn an_interrupt_while_the_checked_tree_is_read_leaves_the_applied_stage_standing_and_nothing_checked() {
    let case = stage_case("stage-applied-interrupted", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);
    let interrupt = Interrupt::install().expect("the console handler is installed");
    super::BEFORE_CHECKED_TREE.set(Some(Box::new(move |_: &Path| interrupt.raise())));
    let target = Target::new(routed(PAIR[0], &case.roots[0]), PAIR[0], &case.snapshots[0], KEY);
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&case.roots[0], &case.log, &state);
    call.commit_stage = true;
    call.interrupt = Some(interrupt);
    let transport = case.local();
    let mut attempt = Attempt::for_tests(&call, &transport);

    let ended = sync_back(&mut attempt, &[target], None, 0, false);

    super::BEFORE_CHECKED_TREE.set(None);
    assert!(
        matches!(&ended, Ok(Synced { end: End::Status(0), .. })),
        "the stage's end stands: {ended:?}"
    );
    assert_eq!(attempt.staged, Some(Staged::Applied(1)), "the fixes are applied and staged");
    assert_eq!(attempt.checked, None, "nothing is checked");
    assert!(interrupt.is_raised(), "the interrupt is left for the run to see");
    assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages the fix");
    case.remove();
}

/// app's patch is held open once the fixes are written, as a scanner holds a file it reads: the fixes stay
/// applied, and the patch that cannot be removed is said.
#[test]
fn a_stage_whose_patch_cannot_be_removed_still_applies_and_says_so() {
    let case = stage_case("stage-patch-left", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);
    let held: std::rc::Rc<std::cell::RefCell<Option<(PathBuf, File)>>> = std::rc::Rc::default();
    let holder = std::rc::Rc::clone(&held);
    super::AFTER_STAGE_WRITE.set(Some(Box::new(move |patch: &Path| {
        holder.replace(Some((patch.to_owned(), held_open(patch))));
    })));

    let (ended, staged) = staged_through(&case, &case.local(), 0);

    super::AFTER_STAGE_WRITE.set(None);
    let (patch, handle) = held.take().expect("the stage wrote its fixes");
    drop(handle);
    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Applied(1)), "the fixes stay applied");
    assert_eq!(text_of(&case, "a.txt"), "fixed\n", "the worktree holds the fix");
    assert_eq!(staged_names(&case).trim_end(), "a.txt", "the index stages it");
    let said = format!("gate: cannot remove {}: ", patch.display());
    assert!(case.said().iter().any(|line| line.starts_with(&said)), "{:?}", case.said());
    case.remove();
}

/// The apply fails on app's `a.txt`, held open, and the keep fails on a lock another git process holds on the
/// `-back` ref: the failure's line still names the paths, and the keep's failure is said after it.
#[test]
fn a_stage_apply_failure_whose_keep_fails_still_names_the_paths() {
    let case = stage_case("stage-keep-fails", &[("b.txt", "b\n")]);
    case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "fixed\n")]);
    put(&case.root(0).join(".git").join(format!("{KEPT}.lock")), "");
    let handle = held_open(&case.root(0).join("a.txt"));

    let (ended, staged) = staged_through(&case, &case.local(), 0);

    drop(handle);
    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::ApplyFailed { status: 0 }));
    let said = case.said();
    let failed = said
        .iter()
        .position(|line| line.starts_with("gate: commit refused: the hooks' fixes could not be written: "));
    let unkept = said
        .iter()
        .position(|line| line.starts_with(&format!("gate: the fixes could not be kept at {KEPT}: ")));
    assert!(failed.is_some() && unkept.is_some() && failed < unkept, "{said:?}");
    assert!(
        failed.is_some_and(|at| said[at].contains("may have been rewritten or removed: a.txt b.txt;")),
        "{said:?}"
    );
    assert_eq!(case.kept(0), None, "nothing is kept");
    case.remove();
}

/// The hooks added paths, which refuses the stage, and the keep fails on a lock another git process holds on the
/// `-back` ref: the refusal is still said, then the keep's failure, and nothing is written.
#[test]
fn a_stage_refusal_whose_keep_fails_still_says_the_refusal() {
    let case = stage_case("stage-refusal-keep-fails", &[]);
    case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "b\n"), ("c.txt", "c\n")]);
    put(&case.root(0).join(".git").join(format!("{KEPT}.lock")), "");

    let (ended, staged) = staged_through(&case, &case.local(), 0);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::Refused));
    let said = case.said();
    let refused = said
        .iter()
        .position(|line| line.starts_with("gate: commit refused: the hooks on builder added b.txt and 1 more; "));
    let unkept = said
        .iter()
        .position(|line| line.starts_with(&format!("gate: the fixes could not be kept at {KEPT}: ")));
    assert!(refused.is_some() && unkept.is_some() && refused < unkept, "{said:?}");
    assert!(!case.root(0).join("b.txt").exists(), "nothing is written");
    assert_eq!(case.kept(0), None, "nothing is kept");
    case.remove();
}

#[test]
fn a_stage_whose_hooks_failed_and_whose_apply_fails_keeps_their_status() {
    let case = stage_case("stage-failed-apply-fails", &[("b.txt", "b\n")]);
    case.plant(0, &[("a.txt", "fixed\n"), ("b.txt", "fixed\n")]);
    let handle = held_open(&case.root(0).join("a.txt"));

    let (ended, staged) = staged_through(&case, &case.local(), 3);

    drop(handle);
    assert!(matches!(&ended, Ok(Synced { end: End::Status(3), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::ApplyFailed { status: 3 }));
    case.remove();
}

/// app and lib's hooks both changed their repository: lib's change refuses the stage before app's is checked, lib's
/// back commit kept at its `-back` ref, and nothing is written in either.
#[test]
fn a_stage_whose_sibling_s_hooks_changed_it_refuses_and_keeps_its_back_commit() {
    let case = stage_case("stage-sibling", &[]);
    case.plant(0, &[("a.txt", "fixed\n")]);
    let lib = case.plant(1, &[("a.txt", "fixed\n")]);
    let targets = [0, 1].map(|at| Target::new(routed(PAIR[at], &case.roots[at]), PAIR[at], &case.snapshots[at], KEY));
    let state = StateRoot::new(r"C:\gate-sync-back-tests", None);
    let mut call = call_in(&case.roots[0], &case.log, &state);
    call.commit_stage = true;
    let local = case.local();
    let mut attempt = Attempt::for_tests(&call, &local);

    let ended = sync_back(&mut attempt, &targets, None, 0, false);

    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(attempt.staged, Some(Staged::Refused));
    let refused = format!(
        "gate: commit refused: a sibling's hooks changed {}; the fixes are kept at {KEPT}",
        PAIR[1]
    );
    assert!(case.said().contains(&refused), "{:?}", case.said());
    assert_eq!(text_of(&case, "a.txt"), "a\n", "app's fixes are not written");
    assert_eq!(staged_names(&case), "", "nothing is staged in app");
    let lib_text = std::fs::read_to_string(case.root(1).join("a.txt")).expect("lib's a.txt is there");
    assert_eq!(lib_text, "a\n", "lib's change is not written");
    assert_eq!(case.kept(1), Some(lib), "lib's back commit is kept");
    case.remove();
}

/// Another git process takes app's `index.lock` once the stage fetched its fixes: the checks, all on a copy of the
/// index, pass, and the real write finds the lock held.
#[test]
fn a_stage_whose_index_lock_is_held_says_another_git_process_held_it() {
    let case = stage_case("stage-lock", &[]);
    let back = case.plant(0, &[("a.txt", "fixed\n")]);
    let lock = case.root(0).join(".git").join("index.lock");
    let through = on_fetch(&case, &format!("touch '{}'", lock.to_string_lossy().replace('\\', "/")));
    let before = index_bytes(&case);

    let (ended, staged) = staged_through(&case, &through, 0);

    assert!(lock.exists(), "the other process's lock is left as it is");
    std::fs::remove_file(&lock).expect("the lock can be removed");
    assert!(matches!(&ended, Ok(Synced { end: End::Status(1), .. })), "{ended:?}");
    assert_eq!(staged, Some(Staged::ApplyFailed { status: 0 }), "the checks passed and the write failed");
    let said = "gate: commit refused: another git process held the index; nothing was written";
    assert!(case.said().iter().any(|line| line == said), "{:?}", case.said());
    assert!(index_bytes(&case) == before, "the real index is byte for byte as it was");
    assert_eq!(text_of(&case, "a.txt"), "a\n", "nothing is written");
    assert_eq!(case.kept(0), Some(back), "the fixes are kept");
    case.remove();
}
