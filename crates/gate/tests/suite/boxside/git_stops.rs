//! A stop or a gone client during the box's git steps, and the lock files an ended step leaves.

use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::calls::{Folders, ReadBack, box_call, ended_within, gate_box, lines, passed, path_for_run, payload};
use super::fixtures::{
    ARMED_LIMIT_MS, PAIR_KEY, PARKED_GIT_GUARD, canary, changing_two_of_three, field, has_ref, has_ref_in, hold_lock, let_go, renamed, run_box,
    sibling_bare, snapshot, spawned_pid, start_box_with_path, stopped_line_for, wait_until_gone,
};
use super::stubs::{Does, assert_gone_before_the_command, parked_pid, run_box_gone_while_parked, run_box_parked, run_with_git_doing, stub_git_doing};
use crate::support::{Case, FAKE_TOOL, box_payload, junction, shown, wait_until, wait_until_closed};

/// After a checkout that failed, a client gone while the clean of the tree's untracked files parks ends the run with
/// 255, not the checkout's status.
#[test]
fn box_run_ends_with_255_when_the_client_goes_during_the_clean_after_a_failed_checkout() {
    let case = Case::new("box_run_clean_gone");
    let parked = case.folder().join("parked");
    // The checkout fails and the tree's grep finds the LFS filter, so the clean runs.
    let rules = [
        ("checkout", Does::Exit(1)),
        ("--untracked", Does::Exit(0)),
        ("clean", Does::Park(&parked)),
    ];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// After a checkout that failed, the leftover-LFS check's `git grep` of the tree that does not answer is ended at its
/// bound and says its line, and the run fails with the checkout's own status.
#[test]
fn box_run_says_the_leftover_lfs_check_could_not_run_at_its_bound_before_the_command() {
    let case = Case::new("box_run_lfs_check_bound_before");
    let parked = case.folder().join("parked");
    let rules = [("checkout", Does::Exit(1)), ("--untracked", Does::Park(&parked))];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let outcome = run_box_parked(&case, &payload, &path, &["--test-box-git-limit", "grep:2000"]);

    assert_eq!(outcome.code, Some(1), "the checkout's own status: {outcome:?}");
    let said = lines(&outcome.stderr);
    assert!(
        said.contains(&"gate: remote leftover-LFS check could not run: git did not answer within 2 s"),
        "{outcome:?}"
    );
    assert!(said.contains(&"gate: remote checkout failed (status 1)"), "{outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
}

/// After the command, an `add -A` that failed has the leftover-LFS check's `git grep` of the tree run; one that does
/// not answer is ended at its bound and says its line, and the back commit fails with `add`'s own line.
#[test]
fn box_run_says_the_leftover_lfs_check_could_not_run_at_its_bound_after_the_command() {
    let case = Case::new("box_run_lfs_check_bound_after");
    let parked = case.folder().join("parked");
    let rules = [("-A", Does::Exit(1)), ("--untracked", Does::Park(&parked))];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let outcome = run_box_parked(&case, &payload, &path, &["--test-box-git-limit", "grep:2000"]);

    assert!(outcome.stdout.contains("command-ran"), "the command ran: {outcome:?}");
    let said = lines(&outcome.stderr);
    assert!(
        said.contains(&"gate: remote leftover-LFS check could not run: git did not answer within 2 s"),
        "{outcome:?}"
    );
    assert!(outcome.stderr.contains("add failed (status 1)"), "{outcome:?}");
}

/// A write of the shared bare repository runs on past a gone client to its bound, which ends it with its tree; the run
/// then exits 255 as a lost connection does, not 1 as for a step its bound alone ended. The bound is armed by the file
/// the box makes once it has seen the client gone, so it can only fire after that, whatever the load.
#[test]
fn box_run_exits_255_when_a_bare_write_s_bound_ends_it_after_the_client_went() {
    let case = Case::new("box_run_bare_bound_gone");
    let parked = case.folder().join("parked");
    let gone = case.folder().join("gone");
    let (payload, path) = run_with_git_doing(&case, &[("update-ref", Does::Park(&parked))]);
    let limit = format!("back ref reset:{ARMED_LIMIT_MS}");
    let gone_word = shown(&gone);
    let seams = ["--test-box-git-limit", limit.as_str(), "--test-box-git-armed-by", gone_word.as_str()];

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&seams, &parked), Some(&gone));

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// A pair run whose second push the bound ends after the client went still deletes every back ref it pushed: the
/// undo's `update-ref -d`, writes of the shared bare repository, start though the client is gone, and the run exits 255.
/// The bound is armed by the file the box makes once it has seen the client gone, so it can only fire after that,
/// whatever the load.
#[test]
fn box_run_undoes_its_pushes_when_the_client_went_during_a_failed_push() {
    let case = Case::new("box_run_undo_after_gone");
    let payload = changing_two_of_three(&case);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    let gone = case.folder().join("gone");
    stub_git_doing(&stub, &[("push", Does::ParkSecond(&parked))]);
    let path = path_for_run(&[stub]);
    let limit = format!("push lib:{ARMED_LIMIT_MS}");
    let gone_word = shown(&gone);
    let seams = ["--test-box-git-limit", limit.as_str(), "--test-box-git-armed-by", gone_word.as_str()];

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&seams, &parked), Some(&gone));

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    assert!(!has_ref(&payload, &back), "the main repo's pushed back ref was deleted: {outcome:?}");
    assert!(
        !has_ref_in(&sibling_bare(&payload, "lib"), &back),
        "the sibling's back ref is gone: {outcome:?}"
    );
    wait_until_gone(pid);
}

/// A stop while the run's fetch parks ends the fetch and its tree at once, through the stop signal its wait looks at,
/// and the run fails with status 1 naming the stop, before its command.
#[test]
fn box_run_a_stop_during_a_parked_fetch_ends_it_and_its_tree() {
    let case = Case::new("box_run_stop_fetch");
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(&case, &[("fetch", Does::Park(&parked))]);
    let running = start_box_with_path(&case, &payload, Some(&path));
    let stub = case.folder().join("stub");
    let pid = parked_pid(&running, &stub, &parked);

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = format!("gate: remote fetch failed: the job {} was stopped", field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|said| said == line), "{line}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A stop while the run's `update-ref -d` in the bare repository waits lets it run to its end: the write of the shared
/// bare repository is not cut short, and the run then ends for the stop before its command.
#[test]
fn box_run_a_stop_during_a_bare_write_lets_it_run_to_its_end() {
    let case = Case::new("box_run_stop_bare_write");
    let go = case.folder().join("go");
    let (payload, path) = run_with_git_doing(&case, &[("update-ref", Does::WaitFor(&go))]);
    let running = start_box_with_path(&case, &payload, Some(&path));
    wait_until("the back ref reset waits for its go", || go.with_extension("parked").exists());

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let_go(&go);
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert!(
        go.with_extension("ran").exists(),
        "the bare write ran on to its end after the stop: {outcome:?}"
    );
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let said = stopped_line_for(field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
}

/// The lock files a git step the box ended can leave, which the next run removes before its first git step: the
/// tree's `.git\index.lock`, `.git\HEAD.lock` and `.git\config.lock`, `{Work}.index.lock`, and the key's own back ref's
/// lock in the bare repository.
fn left_locks(payload: &Value) -> [PathBuf; 5] {
    let git_folder = Path::new(field(payload, "Work")).join(".git");
    let gate_back = Path::new(field(payload, "Bare")).join(r"refs\gate-back");
    [
        git_folder.join("index.lock"),
        git_folder.join("HEAD.lock"),
        git_folder.join("config.lock"),
        PathBuf::from(format!("{}.index.lock", field(payload, "Work"))),
        gate_back.join(format!("{}.lock", field(payload, "Key"))),
    ]
}

/// Each lock file an ended git step can leave is removed by the next run before its first git step, which then passes.
#[test]
fn box_run_removes_the_lock_files_an_ended_git_step_left() {
    let case = Case::new("box_run_sweeps_locks");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    for lock in left_locks(&payload) {
        fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
        fs::write(&lock, "").expect("a lock file can be left");
    }

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("command-ran"), "{outcome:?}");
    for lock in left_locks(&payload) {
        assert!(fs::symlink_metadata(&lock).is_err(), "{} was removed: {outcome:?}", lock.display());
    }
}

/// The sweep removes nothing else in the bare repository: its `packed-refs.lock` and another key's back ref lock may
/// be another work folder's run's, and stay.
#[test]
fn box_run_leaves_the_bare_repository_s_other_locks_alone() {
    let case = Case::new("box_run_keeps_bare_locks");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let bare = Path::new(field(&payload, "Bare"));
    let kept = [bare.join("packed-refs.lock"), bare.join(r"refs\gate-back\other.lock")];
    for lock in &kept {
        fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
        fs::write(lock, "").expect("a lock file can be left");
    }

    // The run's own ref writes may refuse while another's lock stands; only what the sweep leaves is looked at.
    let outcome = run_box(&case, &payload);

    for lock in &kept {
        assert!(lock.is_file(), "{} stays: {outcome:?}", lock.display());
    }
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A junction named `index.lock` in the tree's `.git` is removed as itself: the folder it leads to and the file in it
/// stay, and the run passes.
#[test]
fn box_run_removes_a_junction_named_index_lock_without_following_it() {
    let case = Case::new("box_run_sweeps_junction_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let lock = Path::new(field(&payload, "Work")).join(r".git\index.lock");
    let target = canary(&case, "lock-target");
    junction(&lock, &target);

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(fs::symlink_metadata(&lock).is_err(), "the junction was removed: {outcome:?}");
    assert_eq!(
        fs::read_to_string(target.join("keep.txt")).expect("the junction's target keeps its file"),
        "keep"
    );
}

/// A `.git` that is a junction leads the sweep nowhere: the `index.lock` in the folder it leads to stays.
#[test]
fn box_run_leaves_the_index_lock_behind_a_git_junction_alone() {
    let case = Case::new("box_run_sweep_git_junction");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let target = canary(&case, "git-target");
    let held_lock = target.join("index.lock");
    fs::write(&held_lock, "").expect("a lock can be left in the junction's target");
    let git_folder = Path::new(field(&payload, "Work")).join(".git");
    if git_folder.exists() {
        fs::remove_dir_all(&git_folder).expect("the tree's .git can be removed");
    }
    fs::create_dir_all(field(&payload, "Work")).expect("the work folder can be made");
    junction(&git_folder, &target);

    let outcome = run_box(&case, &payload);

    assert!(held_lock.is_file(), "the lock behind the junction stays: {outcome:?}");
    assert_eq!(
        fs::read_to_string(target.join("keep.txt")).expect("the junction's target keeps its file"),
        "keep"
    );
    assert_eq!(
        outcome.code,
        Some(0),
        "the junction is no repository of the tree's, and the run readies one: {outcome:?}"
    );
}

/// A folder where git's `index.lock` goes is no lock git left: the run is refused as a lay-out, and the folder stays.
#[test]
fn box_run_refuses_a_folder_named_index_lock_and_leaves_it() {
    let case = Case::new("box_run_sweep_lock_folder");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let lock = Path::new(field(&payload, "Work")).join(r".git\index.lock");
    fs::create_dir_all(&lock).expect("a folder can be put where the lock goes");
    fs::write(lock.join("inside.txt"), "inside").expect("a file can be put in it");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(outcome.stderr.contains("is a folder where git's lock file goes"), "{outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    assert!(lock.join("inside.txt").is_file(), "the folder stays whole: {outcome:?}");
}

/// A lock another handle holds open, a live git's or preflight's, is left to it: the sweep neither removes it nor
/// refuses the run for it.
#[test]
fn box_run_leaves_a_lock_another_handle_holds_open() {
    let case = Case::new("box_run_sweep_held_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let lock = PathBuf::from(format!("{}.index.lock", field(&payload, "Work")));
    fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
    let held = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&lock)
        .expect("the lock is made and held with no sharing");

    let outcome = run_box(&case, &payload);
    drop(held);

    assert_ne!(outcome.code, Some(75), "the sweep refuses nothing for a held lock: {outcome:?}");
    assert!(!outcome.stderr.contains("where git's lock file goes"), "{outcome:?}");
    assert!(lock.is_file(), "the held lock stays: {outcome:?}");
}

/// A stop during the command keeps the back commit from starting: the stopped command makes none, so its first step,
/// `add -A`, never runs, it leaves no `{Work}.index.lock` behind, and no sync-back failure is said.
#[test]
fn box_run_after_a_stop_during_the_command_starts_no_back_commit_step() {
    let case = Case::new("box_run_stop_no_back_commit");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "spawn-wait", &go_word, "wait", &go_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let stub = case.folder().join("stub");
    let added = case.folder().join("added");
    stub_git_doing(&stub, &[("-A", Does::Mark(&added))]);
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    wait_until_gone(helper);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert!(
        !outcome.stderr.contains("gate: remote sync-back failed"),
        "a stopped run makes no back commit to fail: {outcome:?}"
    );
    assert!(!added.exists(), "no add was started: {outcome:?}");
    let index_lock = PathBuf::from(format!("{}.index.lock", field(&payload, "Work")));
    assert!(!index_lock.exists(), "no index lock is left: {outcome:?}");
}

/// A bare repository an `init` cut short left with its `objects` and `refs` and the `HEAD.lock` and `config.lock` it
/// was writing, but no `HEAD`, is initialised by the next preflight: the locks are removed first, so `init` does not
/// fail on them.
#[test]
fn preflight_initialises_a_bare_left_with_its_init_s_locks() {
    let case = Case::new("preflight_half_made_bare_locks");
    let folders = Folders::new(&case);
    let bare = Path::new(&folders.bare);
    for folder in ["objects", "refs"] {
        fs::create_dir_all(bare.join(folder)).expect("a half-made bare repository can be made");
    }
    for lock in ["HEAD.lock", "config.lock"] {
        fs::write(bare.join(lock), "").expect("an init's lock can be left");
    }

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    passed(&outcome);
    assert!(bare.join("HEAD").is_file(), "the bare repository has its HEAD: {outcome:?}");
}

/// A half-made bare repository beside a lock `{bare}.lock` another process held and let go is readied, and the
/// preflight passes. The `lock_waited` unit tests in `preflight.rs` prove the wait itself.
#[test]
fn a_preflight_readies_a_half_made_bare_beside_a_bare_lock_another_held() {
    let case = Case::new("preflight_half_made_bare_held");
    let folders = Folders::new(&case);
    let bare = Path::new(&folders.bare);
    for folder in ["objects", "refs"] {
        fs::create_dir_all(bare.join(folder)).expect("a half-made bare repository can be made");
    }
    let remote = bare.parent().expect("a bare repository has a folder");
    let held = hold_lock(remote, "k.git.lock");
    let running = box_call(&case, &["box", "preflight"], &folders.payload()).start();
    let work_root = Path::new(&folders.work).parent().expect("a work folder has a folder").to_path_buf();
    wait_until("the preflight making the work root before the bare", || work_root.is_dir());

    drop(held);
    let outcome = running.finish_read();

    passed(&outcome);
    assert!(bare.join("HEAD").is_file(), "the bare repository has its HEAD: {outcome:?}");
}

/// A `git clean` after a failed checkout that exits 255 itself, the client still there, is the clean's own failure:
/// the run ends with the checkout's status, never read as a gone client.
#[test]
fn box_run_a_clean_that_exits_255_is_no_gone_client() {
    let case = Case::new("box_run_clean_255");
    let rules = [("checkout", Does::Exit(1)), ("--untracked", Does::Exit(0)), ("clean", Does::Exit(255))];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let outcome = run_box_parked(&case, &payload, &path, &[]);

    assert_eq!(outcome.code, Some(1), "the checkout's own status: {outcome:?}");
    assert!(outcome.stderr.contains("clean failed (status 255)"), "the clean's own line: {outcome:?}");
}
