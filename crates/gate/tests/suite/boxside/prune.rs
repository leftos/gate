//! `gate box prune --root <folder> [--keys <key>...]`. The age prune, which a builder's scheduled task runs: a work
//! folder no run has used for over 12 hours goes with its records, its lock and its refs left in place; one a run holds,
//! one a run fetched into lately, one that is a link and a name that is no key all stay; and under the volume's
//! free-space floor, which the `GATE_BOX_TEST_FREE_BYTES` and `GATE_BOX_TEST_TOTAL_BYTES` seams give, a recent one
//! goes too. Every other age prune is given plenty of free space, so the floor never acts. The keyed prune: each named
//! key goes with its refs whatever its age, unless its lock is held or its folder is a link, and no other key is
//! touched. Each case
//! builds its builder root by hand under the case's folder, and its bare repositories with real git.

use std::fs::{self, File};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use serde_json::json;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE};

use super::{bare_box_command, box_call, hold_lock, icacls, payload};
use crate::support::{Case, Outcome, finish, git, junction, shown};

/// How long ago an idle work folder and its records were last written: two days, well past the sweep's one.
const AGED: Duration = Duration::from_hours(48);
/// The records beside a work folder `k`, as `k.<record>`.
const RECORDS: [&str; 10] = [
    "lock", "warm", "layout", "inputs", "tools", "packages", "index", "ceiling", "command", "ran",
];
/// The summary line of a sweep that removed nothing and saw no work folder.
const NOTHING: &str = "gate: remote prune removed 0 of 0 work folders\n";

/// `gate box prune --root <root>`, run to its end.
fn prune(case: &Case, root: &Path) -> Outcome {
    finish(plenty_free(bare_box_command(case, &["box", "prune", "--root", &shown(root)])))
}

/// The seams of the free space of the root's volume: the free bytes, then the volume's size.
const FREE_SEAMS: [&str; 2] = ["GATE_BOX_TEST_FREE_BYTES", "GATE_BOX_TEST_TOTAL_BYTES"];
/// A gibibyte.
const GIB: u64 = 1 << 30;

/// `command`, an age prune, told its root's volume has 1000 GiB free of 1000 GiB, so its floor pass never acts.
fn plenty_free(mut command: Command) -> Command {
    let plenty = (1000 * GIB).to_string();
    command.env(FREE_SEAMS[0], &plenty).env(FREE_SEAMS[1], &plenty);
    command
}

/// `gate box prune --root <root>`, told its root's volume has `free` bytes free of 500 GiB, run to its end: a comma
/// list gives each read of the free space the next value, the last one past the end.
fn prune_with_free(case: &Case, root: &Path, free: &str) -> Outcome {
    let mut command = bare_box_command(case, &["box", "prune", "--root", &shown(root)]);
    command.env(FREE_SEAMS[0], free).env(FREE_SEAMS[1], (500 * GIB).to_string());
    finish(command)
}

/// Sets the last write of the file or folder at `path` to `age` ago.
fn age(path: &Path, age: Duration) {
    File::options()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .and_then(|opened| opened.set_modified(SystemTime::now() - age))
        .expect("the last write can be set");
}

/// A builder root under the case's folder holding the work folder `k`, its `.git\FETCH_HEAD`, and every record beside
/// it, all just written.
fn root_with_k(case: &Case) -> PathBuf {
    let root = case.folder().join("remote");
    let folder = root.join(r"work\k");
    fs::create_dir_all(folder.join(".git")).expect("the work folder can be made");
    fs::write(folder.join(r".git\FETCH_HEAD"), "").expect("the fetch stamp can be written");
    for record in RECORDS {
        fs::write(root.join(format!(r"work\k.{record}")), "").expect("a record can be written");
    }
    root
}

/// Ages the work folder `k` under `root`, its `.git\FETCH_HEAD` and every record by [`AGED`], the folder last, since a
/// change inside it moves its own last write.
fn age_k(root: &Path) {
    age_k_by(root, AGED);
}

/// Ages the work folder `k` under `root`, its `.git\FETCH_HEAD` and every record by `by`, the folder last.
fn age_k_by(root: &Path, by: Duration) {
    let work = root.join("work");
    age(&work.join(r"k\.git\FETCH_HEAD"), by);
    for record in RECORDS {
        age(&work.join(format!("k.{record}")), by);
    }
    age(&work.join("k"), by);
}

/// Asserts the work folder `k` under `root` and every record but its lock are gone, its lock and an empty `pruned`
/// folder left.
fn assert_k_gone(root: &Path, outcome: &Outcome) {
    let work = root.join("work");
    assert!(!work.join("k").exists(), "the work folder is gone: {outcome:?}");
    for record in &RECORDS[1..] {
        assert!(!work.join(format!("k.{record}")).exists(), "k.{record} is gone: {outcome:?}");
    }
    assert!(work.join("k.lock").is_file(), "the lock stays: {outcome:?}");
    let left = fs::read_dir(root.join("pruned")).expect("the pruned folder is there").count();
    assert_eq!(left, 0, "nothing is left in the pruned folder: {outcome:?}");
}

/// Asserts the work folder `k` under `root` and every record are all still there.
fn assert_k_kept(root: &Path, outcome: &Outcome) {
    let work = root.join("work");
    assert!(work.join(r"k\.git\FETCH_HEAD").is_file(), "the work folder stays: {outcome:?}");
    for record in RECORDS {
        assert!(work.join(format!("k.{record}")).is_file(), "k.{record} stays: {outcome:?}");
    }
}

#[test]
fn an_idle_work_folder_and_its_records_are_removed() {
    let case = Case::new("prune_idle");
    let root = root_with_k(&case);
    age_k(&root);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 48 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
}

#[test]
fn a_work_folder_idle_13_hours_is_removed() {
    let case = Case::new("prune_idle_13_h");
    let root = root_with_k(&case);
    age_k_by(&root, Duration::from_hours(13));

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 13 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
}

#[test]
fn a_work_folder_idle_11_hours_stays() {
    let case = Case::new("prune_idle_11_h");
    let root = root_with_k(&case);
    age_k_by(&root, Duration::from_hours(11));

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
}

#[test]
fn under_the_floor_recent_work_folders_go_least_recently_used_first_each_with_the_free_space_before_it() {
    let case = Case::new("prune_floor_two");
    let root = root_with_k(&case);
    age_k_by(&root, Duration::from_hours(10));
    let j = root.join(r"work\j");
    fs::create_dir_all(&j).expect("the second work folder can be made");
    fs::write(root.join(r"work\j.lock"), "").expect("its lock can be written");
    // Each read of the free space takes the next value: 10 GiB, then 30, then 300, over the high mark of 150.
    let free = [10, 30, 300].map(|gib| (gib * GIB).to_string()).join(",");

    let outcome = prune_with_free(&case, &root, &free);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: 10 GiB free\ngate: remote pruned j: 30 GiB free\ngate: remote prune removed 2 of 2 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
    assert!(!j.exists(), "the second folder goes too: {outcome:?}");
}

#[test]
fn under_the_floor_with_no_folder_left_to_remove_the_floor_is_said_not_reached() {
    let case = Case::new("prune_floor");
    let root = root_with_k(&case);

    // One byte free, which the removal does not change: with no folder left, the pass ends under the high mark.
    let outcome = prune_with_free(&case, &root, "1");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: 0 GiB free\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(
        outcome.stderr, "gate: remote prune could not reach the free-space floor: 0 GiB free\n",
        "{outcome:?}"
    );
    assert_k_gone(&root, &outcome);
}

#[test]
fn a_free_space_that_cannot_be_read_is_said_and_a_recent_work_folder_stays() {
    let case = Case::new("prune_floor_unread");
    let root = root_with_k(&case);

    let outcome = prune_with_free(&case, &root, "plenty");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        format!(
            "gate: remote could not read the free space of {}: GATE_BOX_TEST_FREE_BYTES is not a count of bytes\n",
            shown(&root)
        ),
        "{outcome:?}"
    );
    assert_k_kept(&root, &outcome);
}

/// The seam of the measured size of named work folders, as `<key>=<bytes>[,<key>=<bytes>...]`.
const FOLDER_BYTES_SEAM: &str = "GATE_BOX_TEST_FOLDER_BYTES";

/// `gate box prune --root <root>`, told its root's volume has `free` bytes free of 500 GiB and the work folders
/// `sizes` names measure as given, run to its end.
fn prune_sized(case: &Case, root: &Path, free: &str, sizes: &str) -> Outcome {
    let mut command = bare_box_command(case, &["box", "prune", "--root", &shown(root)]);
    command
        .env(FREE_SEAMS[0], free)
        .env(FREE_SEAMS[1], (500 * GIB).to_string())
        .env(FOLDER_BYTES_SEAM, sizes);
    finish(command)
}

#[test]
fn a_recent_work_folder_over_the_cap_is_removed_and_said() {
    let case = Case::new("prune_cap_over");
    let root = root_with_k(&case);
    let plenty = (1000 * GIB).to_string();

    let outcome = prune_sized(&case, &root, &plenty, &format!("k={}", 61 * GIB));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: 61 GiB, over the 60 GiB cap\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
}

#[test]
fn a_recent_work_folder_at_the_cap_stays() {
    let case = Case::new("prune_cap_at");
    let root = root_with_k(&case);
    let plenty = (1000 * GIB).to_string();

    let outcome = prune_sized(&case, &root, &plenty, &format!("k={}", 60 * GIB));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
}

#[test]
fn a_work_folder_the_cap_removed_is_not_counted_again_by_the_floor_pass() {
    let case = Case::new("prune_cap_floor");
    let root = root_with_k(&case);
    let j = root.join(r"work\j");
    fs::create_dir_all(&j).expect("the second work folder can be made");
    fs::write(root.join(r"work\j.lock"), "").expect("its lock can be written");

    // 10 GiB free whatever goes: the floor pass takes every folder the cap pass left.
    let outcome = prune_sized(&case, &root, &(10 * GIB).to_string(), &format!("k={}", 61 * GIB));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        "gate: remote pruned k: 61 GiB, over the 60 GiB cap\ngate: remote pruned j: 10 GiB free\n\
         gate: remote prune removed 2 of 2 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(
        outcome.stderr, "gate: remote prune could not reach the free-space floor: 10 GiB free\n",
        "{outcome:?}"
    );
    assert_k_gone(&root, &outcome);
    assert!(!j.exists(), "the floor pass takes the other folder: {outcome:?}");
}

#[test]
fn a_work_folder_whose_size_cannot_be_read_is_said_and_stays() {
    let case = Case::new("prune_cap_unsized");
    let root = root_with_k(&case);
    let plenty = (1000 * GIB).to_string();

    let outcome = prune_sized(&case, &root, &plenty, "k=lots");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        format!("gate: remote could not size k: {FOLDER_BYTES_SEAM} is not a list of key=bytes pairs\n"),
        "{outcome:?}"
    );
    assert_k_kept(&root, &outcome);
}

#[test]
fn an_idle_work_folder_s_sent_build_record_goes_with_it() {
    let case = Case::new("prune_sent_build");
    let root = root_with_k(&case);
    let sent = root.join(r"work\k.sent-build");
    fs::write(&sent, "").expect("the sent-build record can be written");
    age(&sent, AGED);
    age_k(&root);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 48 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert!(!sent.exists(), "k.sent-build is gone: {outcome:?}");
    assert_k_gone(&root, &outcome);
}

#[test]
fn a_work_folder_whose_fetch_head_is_fresh_stays() {
    let case = Case::new("prune_fresh_fetch");
    let root = root_with_k(&case);
    age_k(&root);
    age(&root.join(r"work\k\.git\FETCH_HEAD"), Duration::ZERO);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
}

#[test]
fn a_pair_work_folder_whose_tree_fetched_recently_stays() {
    let case = Case::new("prune_pair_fresh_fetch");
    let root = root_with_k(&case);
    let leaf_git = root.join(r"work\k\leaf\.git");
    fs::create_dir_all(&leaf_git).expect("the pair's tree can be made");
    fs::write(leaf_git.join("FETCH_HEAD"), "").expect("the tree's fetch stamp can be written");
    age_k(&root);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
}

#[test]
fn a_work_folder_whose_lock_a_run_holds_stays() {
    let case = Case::new("prune_held");
    let root = root_with_k(&case);
    age_k(&root);
    let held = hold_lock(&root.join("work"), "k.lock");

    let outcome = prune(&case, &root);

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "a held lock is no failure: {outcome:?}");
    assert_k_kept(&root, &outcome);
}

#[test]
fn a_junction_inside_an_idle_folder_goes_without_its_target() {
    let case = Case::new("prune_inner_junction");
    let root = root_with_k(&case);
    let outside = case.folder().join("outside");
    fs::create_dir_all(&outside).expect("the outside folder can be made");
    fs::write(outside.join("file"), "kept").expect("the outside file can be written");
    junction(&root.join(r"work\k\linked"), &outside);
    age_k(&root);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 48 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
    assert_eq!(
        fs::read_to_string(outside.join("file")).expect("the junction's target is left"),
        "kept",
        "{outcome:?}"
    );
}

#[test]
fn a_work_entry_that_is_a_junction_is_left_and_named() {
    let case = Case::new("prune_work_junction");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let outside = case.folder().join("outside");
    fs::create_dir_all(&outside).expect("the outside folder can be made");
    fs::write(outside.join("file"), "kept").expect("the outside file can be written");
    let link = root.join(r"work\k");
    junction(&link, &outside);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "{outcome:?}");
    assert_eq!(
        outcome.stderr, "gate: remote could not prune k: its work folder is not a plain folder\n",
        "{outcome:?}"
    );
    let kind = fs::symlink_metadata(&link).expect("the junction stays").file_type();
    assert!(kind.is_symlink(), "the junction is left as it is: {outcome:?}");
    assert_eq!(
        fs::read_to_string(outside.join("file")).expect("the junction's target is left"),
        "kept",
        "{outcome:?}"
    );
}

#[test]
fn a_leftover_pruned_folder_goes_at_the_next_sweep() {
    let case = Case::new("prune_leftover");
    let root = case.folder().join("remote");
    let leftover = root.join(r"pruned\old-1");
    fs::create_dir_all(&leftover).expect("a leftover can be made");
    fs::write(leftover.join("file"), "").expect("a leftover's file can be written");

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(!leftover.exists(), "the leftover is removed: {outcome:?}");
}

#[test]
fn the_records_of_a_key_without_a_folder_are_removed() {
    let case = Case::new("prune_records_alone");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    fs::write(work.join("k.layout"), "pair x").expect("a layout record can be written");
    fs::write(work.join("k.tools"), "").expect("a tools record can be written");

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(!work.join("k.layout").exists(), "the layout record is gone: {outcome:?}");
    assert!(!work.join("k.tools").exists(), "the tools record is gone: {outcome:?}");
}

#[test]
fn a_missing_work_folder_prunes_nothing() {
    let case = Case::new("prune_no_work");
    let root = case.folder().join("remote");
    fs::create_dir_all(&root).expect("a root without a work folder can be made");
    let nowhere = case.folder().join("nowhere");

    for (what, at) in [("a root without a work folder", &root), ("a root that is not there", &nowhere)] {
        let outcome = prune(&case, at);

        assert_eq!(outcome.code, Some(0), "{what}: {outcome:?}");
        assert_eq!(outcome.stdout, NOTHING, "{what}: {outcome:?}");
        assert_eq!(outcome.stderr, "", "{what}: {outcome:?}");
    }
}

#[test]
fn a_name_that_is_not_a_key_is_left_alone() {
    let case = Case::new("prune_not_a_key");
    let root = case.folder().join("remote");
    let folder = root.join(r"work\not a key");
    fs::create_dir_all(&folder).expect("a folder that is no key can be made");
    age(&folder, AGED);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(folder.is_dir(), "the folder stays: {outcome:?}");
    assert!(!root.join(r"work\not a key.lock").exists(), "no lock is made for it: {outcome:?}");
}

/// A folder `outside` beside the case's builder root holding `file`, reading `kept`, for a junction to lead to.
fn outside_folder(case: &Case) -> PathBuf {
    let outside = case.folder().join("outside");
    fs::create_dir_all(&outside).expect("the outside folder can be made");
    fs::write(outside.join("file"), "kept").expect("the outside file can be written");
    outside
}

/// Asserts the file `file` in the folder `outside` still reads `kept`.
fn assert_outside_kept(outside: &Path, outcome: &Outcome) {
    assert_eq!(
        fs::read_to_string(outside.join("file")).expect("the junction's target is left"),
        "kept",
        "{outcome:?}"
    );
}

#[test]
fn a_pruned_folder_that_is_a_junction_is_refused() {
    let case = Case::new("prune_pruned_junction");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let outside = outside_folder(&case);
    junction(&root.join("pruned"), &outside);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    let pruned = shown(&root.join("pruned"));
    assert_eq!(
        outcome.stderr,
        format!("gate: remote could not prune: {pruned} is not a plain folder\n"),
        "{outcome:?}"
    );
    assert_outside_kept(&outside, &outcome);
}

#[test]
fn a_work_folder_that_is_a_junction_is_refused_and_its_target_left() {
    let case = Case::new("prune_work_is_junction");
    let elsewhere = root_with_k(&case);
    age_k(&elsewhere);
    let root = case.folder().join("linked");
    fs::create_dir_all(&root).expect("the builder root can be made");
    junction(&root.join("work"), &elsewhere.join("work"));

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    let work = shown(&root.join("work"));
    assert_eq!(
        outcome.stderr,
        format!("gate: remote could not prune: {work} is not a plain folder\n"),
        "{outcome:?}"
    );
    assert_k_kept(&elsewhere, &outcome);
}

#[test]
fn an_idle_folder_whose_git_is_a_junction_to_a_fresh_fetch_goes() {
    let case = Case::new("prune_git_junction");
    let root = root_with_k(&case);
    let git = root.join(r"work\k\.git");
    fs::remove_file(git.join("FETCH_HEAD")).expect("the fetch stamp can be removed");
    fs::remove_dir(&git).expect("the .git folder can be removed");
    let outside = outside_folder(&case);
    fs::write(outside.join("FETCH_HEAD"), "").expect("the outside fetch stamp can be written");
    junction(&git, &outside);
    age_k(&root);
    age(&outside.join("FETCH_HEAD"), Duration::ZERO);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 48 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
    assert_outside_kept(&outside, &outcome);
    assert!(outside.join("FETCH_HEAD").is_file(), "the outside fetch stamp is left: {outcome:?}");
}

#[test]
fn a_key_whose_lock_is_a_link_stays_and_is_named() {
    let case = Case::new("prune_lock_junction");
    let root = root_with_k(&case);
    let lock = root.join(r"work\k.lock");
    fs::remove_file(&lock).expect("the lock can be removed");
    let outside = outside_folder(&case);
    junction(&lock, &outside);
    age_k(&root);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert!(
        outcome.stderr.starts_with("gate: remote could not open the work folder lock ") && outcome.stderr.lines().count() == 1,
        "{outcome:?}"
    );
    let work = root.join("work");
    assert!(work.join(r"k\.git\FETCH_HEAD").is_file(), "the work folder stays: {outcome:?}");
    for record in &RECORDS[1..] {
        assert!(work.join(format!("k.{record}")).is_file(), "k.{record} stays: {outcome:?}");
    }
    assert!(
        fs::symlink_metadata(&lock).expect("the link stays").file_type().is_symlink(),
        "{outcome:?}"
    );
    assert_outside_kept(&outside, &outcome);
}

#[test]
fn a_fresh_record_keeps_an_idle_folder() {
    let case = Case::new("prune_fresh_record");
    let root = root_with_k(&case);
    age_k(&root);
    age(&root.join(r"work\k.warm"), Duration::ZERO);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
}

#[test]
fn a_failed_rename_leaves_the_folder_marked_changing() {
    let case = Case::new("prune_rename_fails");
    let root = root_with_k(&case);
    let held_path = root.join(r"work\k\held");
    fs::write(&held_path, "").expect("a file in the work folder can be written");
    age_k(&root);
    // A file held open with no sharing keeps its folder from being renamed.
    let held = File::options().read(true).share_mode(0).open(&held_path).expect("the file can be held");

    let outcome = prune(&case, &root);

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert!(
        outcome.stderr.starts_with("gate: remote could not prune k: ") && outcome.stderr.lines().count() == 1,
        "{outcome:?}"
    );
    let work = root.join("work");
    assert!(work.join(r"k\.git\FETCH_HEAD").is_file(), "the work folder stays: {outcome:?}");
    assert_eq!(
        fs::read_to_string(work.join("k.layout")).expect("the layout record stays"),
        "changing",
        "the next run clears the folder: {outcome:?}"
    );
    assert!(work.join("k.index").is_file(), "the index record stays: {outcome:?}");
}

/// The work folder `k` under `root` held open sharing reading and writing but not deletion, as a process whose working
/// folder it is holds it; held until the caller drops it.
fn hold_folder_k(root: &Path) -> File {
    File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root.join(r"work\k"))
        .expect("the work folder can be held")
}

#[test]
fn a_folder_not_idle_held_without_delete_sharing_stays_without_a_line() {
    let case = Case::new("prune_held_folder");
    let root = root_with_k(&case);
    let held = hold_folder_k(&root);

    let outcome = prune(&case, &root);

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "a folder in use is no failure: {outcome:?}");
    assert_k_kept(&root, &outcome);
}

#[test]
fn an_idle_folder_held_without_delete_sharing_stays_with_its_line() {
    let case = Case::new("prune_held_idle_folder");
    let root = root_with_k(&case);
    age_k(&root);
    let held = hold_folder_k(&root);

    let outcome = prune(&case, &root);

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote prune removed 0 of 1 work folders\n", "{outcome:?}");
    assert!(
        outcome.stderr.starts_with("gate: remote could not prune k: ") && outcome.stderr.lines().count() == 1,
        "a process lingering in an idle folder is named: {outcome:?}"
    );
    assert_k_kept(&root, &outcome);
}

#[test]
fn a_record_that_is_a_junction_goes_without_its_target() {
    let case = Case::new("prune_record_junction");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    let outside = outside_folder(&case);
    junction(&work.join("k.warm"), &outside);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(
        fs::symlink_metadata(work.join("k.warm")).is_err(),
        "the record's name is gone: {outcome:?}"
    );
    assert_outside_kept(&outside, &outcome);
}

#[test]
fn a_junction_left_in_pruned_goes_without_its_target() {
    let case = Case::new("prune_leftover_junction");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("pruned")).expect("the pruned folder can be made");
    let outside = outside_folder(&case);
    let left = root.join(r"pruned\k-1-1");
    junction(&left, &outside);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(fs::symlink_metadata(&left).is_err(), "the junction is removed: {outcome:?}");
    assert_outside_kept(&outside, &outcome);
}

#[test]
fn an_idle_folder_without_a_lock_goes_in_the_first_sweep() {
    let case = Case::new("prune_no_lock");
    let root = root_with_k(&case);
    age_k(&root);
    fs::remove_file(root.join(r"work\k.lock")).expect("the lock can be removed");
    age(&root.join(r"work\k"), AGED);

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 48 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
}

/// git's empty tree, which every repository has without storing it.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// `gate box prune --root <root> --keys <keys>...`, run to its end.
/// The walk above the root ends at the case folder, unjudged, as the preflight cases' does.
fn prune_keys(case: &Case, root: &Path, keys: &[&str]) -> Outcome {
    let (root, stop) = (shown(root), shown(&case.folder()));
    let mut words = vec!["box", "--test-box-root-walk-stop", &stop, "prune", "--root", &root, "--keys"];
    words.extend_from_slice(keys);
    finish(bare_box_command(case, &words))
}

/// The refs a builder's bare repository holds for the key `key`: its snapshot, bridge and back refs, and the PC's
/// default branch and `HEAD`.
fn key_refs(key: &str) -> Vec<String> {
    ["gate", "gate-bridge", "gate-back", "gate-base", "gate-head"]
        .iter()
        .map(|kind| format!("refs/{kind}/{key}"))
        .collect()
}

/// The bare repository at `bare`, made with real git, holding each of `refs` at one commit of the empty tree.
fn bare_with(case: &Case, bare: &Path, refs: &[String]) {
    let shown_bare = shown(bare);
    git(case, &["init", "--bare", "--quiet", &shown_bare]);
    let git_dir = format!("--git-dir={shown_bare}");
    let commit = git(case, &[&git_dir, "commit-tree", EMPTY_TREE, "-m", "a snapshot"]);
    for name in refs {
        git(case, &[&git_dir, "update-ref", name, &commit]);
    }
}

/// The refs the bare repository at `bare` holds, in name order.
fn refs_of(case: &Case, bare: &Path) -> Vec<String> {
    let git_dir = format!("--git-dir={}", shown(bare));
    let listed = git(case, &[&git_dir, "for-each-ref", "--format=%(refname)"]);
    let mut refs: Vec<String> = listed.lines().map(str::to_owned).collect();
    refs.sort();
    refs
}

/// The refs of every key of `keys`, in name order.
fn refs_of_keys(keys: &[&str]) -> Vec<String> {
    let mut refs: Vec<String> = keys.iter().flat_map(|key| key_refs(key)).collect();
    refs.sort();
    refs
}

#[test]
fn a_named_fresh_key_goes_with_its_records_and_refs() {
    let case = Case::new("prune_keys_fresh");
    let root = root_with_k(&case);
    let bare = root.join("a.git");
    bare_with(&case, &bare, &key_refs("k"));

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
    assert_eq!(refs_of(&case, &bare), Vec::<String>::new(), "its refs are gone: {outcome:?}");
}

#[test]
fn a_key_not_named_is_left_alone_even_when_idle() {
    let case = Case::new("prune_keys_not_named");
    let root = root_with_k(&case);
    age_k(&root);
    fs::create_dir_all(root.join(r"work\j")).expect("a second work folder can be made");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &refs_of_keys(&["k", "j"]));

    let outcome = prune_keys(&case, &root, &["j"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned j (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(!root.join(r"work\j").exists(), "the named key's folder is gone: {outcome:?}");
    assert_k_kept(&root, &outcome);
    assert_eq!(refs_of(&case, &bare), refs_of_keys(&["k"]), "only the named key's refs go: {outcome:?}");
}

#[test]
fn a_named_key_whose_lock_is_held_is_kept_in_use() {
    let case = Case::new("prune_keys_held");
    let root = root_with_k(&case);
    let bare = root.join("a.git");
    bare_with(&case, &bare, &key_refs("k"));
    let held = hold_lock(&root.join("work"), "k.lock");

    let outcome = prune_keys(&case, &root, &["k"]);

    drop(held);
    assert_eq!(outcome.code, Some(0), "a held lock is no failure: {outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote kept k: in use\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
    assert_eq!(refs_of(&case, &bare), refs_of_keys(&["k"]), "its refs stay: {outcome:?}");
}

#[test]
fn a_named_key_whose_work_folder_is_a_junction_is_refused() {
    let case = Case::new("prune_keys_junction");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let outside = outside_folder(&case);
    let link = root.join(r"work\k");
    junction(&link, &outside);
    let bare = root.join("a.git");
    bare_with(&case, &bare, &key_refs("k"));

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(
        outcome.stderr, "gate: remote could not prune k: its work folder is not a plain folder\n",
        "{outcome:?}"
    );
    assert!(
        fs::symlink_metadata(&link).expect("the junction stays").file_type().is_symlink(),
        "{outcome:?}"
    );
    assert_outside_kept(&outside, &outcome);
    assert_eq!(refs_of(&case, &bare), refs_of_keys(&["k"]), "its refs stay: {outcome:?}");
}

#[test]
fn a_named_key_without_a_folder_loses_its_records_and_refs() {
    let case = Case::new("prune_keys_no_folder");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    fs::write(work.join("k.layout"), "pair x").expect("a layout record can be written");
    fs::write(work.join("k.tools"), "").expect("a tools record can be written");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &key_refs("k"));

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(!work.join("k.layout").exists(), "the layout record is gone: {outcome:?}");
    assert!(!work.join("k.tools").exists(), "the tools record is gone: {outcome:?}");
    assert_eq!(refs_of(&case, &bare), Vec::<String>::new(), "its refs are gone: {outcome:?}");
}

#[test]
fn only_the_named_key_s_refs_go_in_every_bare_repository() {
    let case = Case::new("prune_keys_two_repos");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let (a, b) = (root.join("a.git"), root.join("b.git"));
    for bare in [&a, &b] {
        bare_with(&case, bare, &refs_of_keys(&["k", "j"]));
    }

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    for bare in [&a, &b] {
        assert_eq!(refs_of(&case, bare), refs_of_keys(&["j"]), "{}: {outcome:?}", bare.display());
    }
}

/// A key with only some of its refs is pruned: a `delete` of a ref the repository lacks is no failure.
#[test]
fn a_named_key_with_only_some_of_its_refs_is_pruned() {
    let case = Case::new("prune_keys_some_refs");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &["refs/gate/k".to_owned()]);

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(refs_of(&case, &bare), Vec::<String>::new(), "its ref is gone: {outcome:?}");
}

#[test]
fn a_bare_repository_that_is_a_junction_is_not_followed() {
    let case = Case::new("prune_keys_bare_junction");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let real = case.folder().join(r"elsewhere\real.git");
    bare_with(&case, &real, &key_refs("k"));
    junction(&root.join("c.git"), &real);

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(
        refs_of(&case, &real),
        refs_of_keys(&["k"]),
        "the junction's target keeps its refs: {outcome:?}"
    );
}

#[test]
fn the_age_prune_of_an_idle_key_keeps_its_refs() {
    let case = Case::new("prune_idle_refs");
    let root = root_with_k(&case);
    age_k(&root);
    let bare = root.join("a.git");
    bare_with(&case, &bare, &refs_of_keys(&["k", "j"]));

    let outcome = prune(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 48 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
    assert_eq!(
        refs_of(&case, &bare),
        refs_of_keys(&["k", "j"]),
        "a live worktree may have pushed them just now: {outcome:?}"
    );
}

/// Asserts the keyed prune's outcome failed for the key `key` alone: status 1, nothing on stdout and one line on
/// stderr saying it could not be pruned.
fn assert_failed_once(outcome: &Outcome, key: &str) {
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert!(
        outcome.stderr.starts_with(&format!("gate: remote could not prune {key}: ")) && outcome.stderr.lines().count() == 1,
        "{outcome:?}"
    );
}

#[test]
fn a_named_symbolic_ref_is_deleted_without_what_it_points_to() {
    let case = Case::new("prune_keys_symref");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &["refs/heads/main".to_owned()]);
    let git_dir = format!("--git-dir={}", shown(&bare));
    git(&case, &[&git_dir, "symbolic-ref", "refs/gate/k", "refs/heads/main"]);

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(refs_of(&case, &bare), ["refs/heads/main"], "only the symbolic ref goes: {outcome:?}");
}

/// The NULL SID, which has no members, stands for another account, as the preflight's own case of it.
#[test]
fn a_root_another_account_may_write_in_keeps_the_refs_but_not_the_folder() {
    let case = Case::new("prune_keys_unsafe_root");
    let root = root_with_k(&case);
    let bare = root.join("a.git");
    bare_with(&case, &bare, &key_refs("k"));
    icacls(&case.folder(), &["/grant", "*S-1-0-0:(OI)(CI)M", "/q"]);

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        format!(
            "gate: remote could not prune k: its refs could not be removed: {} lets S-1-0-0 add files to it\n",
            root.display()
        ),
        "{outcome:?}"
    );
    assert_k_gone(&root, &outcome);
    assert_eq!(refs_of(&case, &bare), refs_of_keys(&["k"]), "no git runs in the root: {outcome:?}");
}

#[test]
fn a_git_folder_that_is_no_whole_bare_repository_is_skipped() {
    let case = Case::new("prune_keys_stray_git");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join(r"work")).expect("the work folder can be made");
    fs::create_dir_all(root.join("a.git")).expect("a stray folder can be made");
    let bare = root.join("b.git");
    bare_with(&case, &bare, &key_refs("k"));

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(refs_of(&case, &bare), Vec::<String>::new(), "{outcome:?}");
}

#[test]
fn a_bare_repository_whose_refs_cannot_be_deleted_does_not_stop_the_next() {
    let case = Case::new("prune_keys_one_bare_fails");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let (a, b) = (root.join("a.git"), root.join("b.git"));
    for bare in [&a, &b] {
        bare_with(&case, bare, &key_refs("k"));
    }
    // git's own lock on the ref, as a write in flight leaves it, makes its update fail.
    fs::write(a.join(r"refs\gate\k.lock"), "").expect("a ref lock can be written");

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_failed_once(&outcome, "k");
    assert!(
        outcome
            .stderr
            .starts_with("gate: remote could not prune k: its refs could not be removed: "),
        "{outcome:?}"
    );
    assert_eq!(refs_of(&case, &a), refs_of_keys(&["k"]), "{outcome:?}");
    assert_eq!(refs_of(&case, &b), Vec::<String>::new(), "the next bare loses its refs: {outcome:?}");
}

#[test]
fn a_named_key_whose_lock_cannot_be_opened_is_one_could_not_line() {
    let case = Case::new("prune_keys_lock_junction");
    let root = root_with_k(&case);
    let lock = root.join(r"work\k.lock");
    fs::remove_file(&lock).expect("the lock can be removed");
    let outside = outside_folder(&case);
    junction(&lock, &outside);

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_failed_once(&outcome, "k");
    assert!(root.join(r"work\k\.git\FETCH_HEAD").is_file(), "the work folder stays: {outcome:?}");
    assert_outside_kept(&outside, &outcome);
}

#[test]
fn a_record_left_after_the_rename_fails_the_named_key() {
    let case = Case::new("prune_keys_records_after");
    let root = root_with_k(&case);
    // Held without delete sharing, the index record cannot be removed once the folder is aside.
    let held = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(root.join(r"work\k.index"))
        .expect("the index record can be held");

    let outcome = prune_keys(&case, &root, &["k"]);

    drop(held);
    assert_failed_once(&outcome, "k");
    assert!(!root.join(r"work\k").exists(), "the folder is aside and gone: {outcome:?}");
}

#[test]
fn a_keyed_prune_says_one_line_per_key_in_order_and_fails_for_one() {
    let case = Case::new("prune_keys_mixed");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(work.join("a")).expect("a work folder can be made");
    fs::create_dir_all(work.join("b")).expect("a work folder can be made");
    let outside = outside_folder(&case);
    junction(&work.join("c"), &outside);
    let held = hold_lock(&work, "b.lock");

    let outcome = prune_keys(&case, &root, &["a", "b", "c"]);

    drop(held);
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned a (worktree gone)\ngate: remote kept b: in use\n",
        "{outcome:?}"
    );
    assert_eq!(
        outcome.stderr, "gate: remote could not prune c: its work folder is not a plain folder\n",
        "{outcome:?}"
    );
    assert!(!work.join("a").exists(), "{outcome:?}");
    assert!(work.join("b").is_dir(), "{outcome:?}");
}

#[test]
fn a_key_the_builder_never_had_leaves_no_lock() {
    let case = Case::new("prune_keys_never_had");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert!(!root.join(r"work\k.lock").exists(), "no lock is left behind: {outcome:?}");
}

#[test]
fn a_root_on_a_drive_that_is_not_there_is_unknown_not_gone() {
    let case = Case::new("prune_keys_no_drive");
    // Skipped, passing, on a machine where every letter from D to Z names a drive: no root can be on an absent one.
    let Some(letter) = ('D'..='Z').rev().find(|letter| !Path::new(&format!(r"{letter}:\")).exists()) else {
        return;
    };
    let root = PathBuf::from(format!(r"{letter}:\gate-remote"));

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(
        outcome.stderr, "gate: remote could not prune k: the root's drive is not there\n",
        "{outcome:?}"
    );
}

#[test]
fn a_named_key_whose_folder_cannot_be_renamed_keeps_its_refs() {
    let case = Case::new("prune_keys_rename_fails");
    let root = root_with_k(&case);
    let held_path = root.join(r"work\k\held");
    fs::write(&held_path, "").expect("a file in the work folder can be written");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &key_refs("k"));
    // A file held open with no sharing keeps its folder from being renamed.
    let held = File::options().read(true).share_mode(0).open(&held_path).expect("the file can be held");

    let outcome = prune_keys(&case, &root, &["k"]);

    drop(held);
    assert_failed_once(&outcome, "k");
    assert!(root.join(r"work\k\.git\FETCH_HEAD").is_file(), "the work folder stays: {outcome:?}");
    assert_eq!(refs_of(&case, &bare), refs_of_keys(&["k"]), "its refs stay: {outcome:?}");
}

#[test]
fn a_named_key_s_packed_refs_are_deleted() {
    let case = Case::new("prune_keys_packed");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &refs_of_keys(&["k", "j"]));
    let git_dir = format!("--git-dir={}", shown(&bare));
    git(&case, &[&git_dir, "pack-refs", "--all"]);

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(refs_of(&case, &bare), refs_of_keys(&["j"]), "{outcome:?}");
}

#[test]
fn a_keyed_prune_of_a_root_without_a_work_folder_still_deletes_the_refs() {
    let case = Case::new("prune_keys_no_work");
    let root = case.folder().join("remote");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &key_refs("k"));

    let outcome = prune_keys(&case, &root, &["k"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote pruned k (worktree gone)\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(refs_of(&case, &bare), Vec::<String>::new(), "{outcome:?}");
    assert!(!root.join(r"work\k.lock").exists(), "no lock is left behind: {outcome:?}");
}

/// The fixed time a case's drain barrier is raised at, in Unix seconds; it stands for the default 30 minutes.
const T: u64 = 1_800_000_000;
/// The line of an age prune that found the barrier standing.
const SKIPPED: &str = "gate: remote prune skipped: the builder is drained\n";
/// Two blob contents whose ids start with `17`: `git gc --auto` counts the loose objects in `objects\17` alone.
const LOOSE_IN_17: [&str; 2] = ["loose 134", "loose 331"];

/// Raises the drain barrier under `root` at [`T`], as `gate box drain` does.
fn raise(case: &Case, root: &Path) {
    let now = T.to_string();
    let args = ["box", "--test-box-now", &now, "--test-box-drain-readable-only", "true", "drain"];
    let raised = box_call(case, &args, &payload(&json!({ "Root": shown(root), "Action": "raise" }))).finish();
    assert_eq!(raised.code, Some(0), "the barrier is raised: {raised:?}");
}

/// `gate box prune --root <root>` with the drain judged at the Unix second `now`, run to its end.
fn prune_at(case: &Case, root: &Path, now: u64) -> Outcome {
    let now = now.to_string();
    finish(plenty_free(bare_box_command(
        case,
        &["box", "--test-box-now", &now, "prune", "--root", &shown(root)],
    )))
}

/// The bare repository at `bare`, made with real git, with `gc.auto` 1 and the two loose objects of [`LOOSE_IN_17`],
/// each reachable from a tag, so `git gc --auto` packs them.
pub(super) fn bare_due_gc(case: &Case, bare: &Path) {
    let shown_bare = shown(bare);
    git(case, &["init", "--bare", "--quiet", &shown_bare]);
    let git_dir = format!("--git-dir={shown_bare}");
    git(case, &[&git_dir, "config", "gc.auto", "1"]);
    for (number, content) in LOOSE_IN_17.iter().enumerate() {
        let file = case.folder().join(format!("blob-{number}"));
        fs::write(&file, content).expect("the blob's content can be written");
        let id = git(case, &[&git_dir, "hash-object", "-w", "--no-filters", &shown(&file)]);
        git(case, &[&git_dir, "update-ref", &format!("refs/tags/t{number}"), &id]);
    }
}

/// The loose objects of the bare repository at `bare`, as `git count-objects` counts them.
fn loose_objects(case: &Case, bare: &Path) -> String {
    let git_dir = format!("--git-dir={}", shown(bare));
    git(case, &[&git_dir, "count-objects", "-v"])
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn an_age_prune_under_a_standing_barrier_prunes_nothing() {
    let case = Case::new("prune_drained");
    let root = root_with_k(&case);
    age_k(&root);
    let bare = root.join("a.git");
    bare_due_gc(&case, &bare);
    raise(&case, &root);

    let outcome = prune_at(&case, &root, T + 10);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, SKIPPED, "{outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
    assert!(!root.join("pruned").exists(), "nothing is made: {outcome:?}");
    assert_eq!(loose_objects(&case, &bare), "count: 2", "no gc runs: {outcome:?}");
}

#[test]
fn a_keyed_prune_under_a_standing_barrier_keeps_every_key() {
    let case = Case::new("prune_keys_drained");
    let root = root_with_k(&case);
    fs::create_dir_all(root.join(r"work\j")).expect("a second work folder can be made");
    let bare = root.join("a.git");
    bare_with(&case, &bare, &refs_of_keys(&["k", "j"]));
    raise(&case, &root);
    let (shown_root, stop, now) = (shown(&root), shown(&case.folder()), (T + 10).to_string());
    let words = [
        "box",
        "--test-box-now",
        &now,
        "--test-box-root-walk-stop",
        &stop,
        "prune",
        "--root",
        &shown_root,
        "--keys",
        "k",
        "j",
    ];

    let outcome = finish(bare_box_command(&case, &words));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote kept k: the builder is drained\ngate: remote kept j: the builder is drained\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_kept(&root, &outcome);
    assert!(root.join(r"work\j").is_dir(), "{outcome:?}");
    assert!(!root.join("pruned").exists(), "nothing is made: {outcome:?}");
    assert_eq!(refs_of(&case, &bare), refs_of_keys(&["j", "k"]), "every ref stays: {outcome:?}");
}

#[test]
fn an_age_prune_after_the_barrier_lapsed_sweeps() {
    let case = Case::new("prune_lapsed");
    let root = root_with_k(&case);
    age_k(&root);
    raise(&case, &root);

    let outcome = prune_at(&case, &root, T + 1800);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote pruned k: idle 48 h\ngate: remote prune removed 1 of 1 work folders\n",
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_k_gone(&root, &outcome);
}

#[test]
fn an_age_prune_runs_gc_in_each_bare_repository() {
    let case = Case::new("prune_gc");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let (a, b) = (root.join("a.git"), root.join("b.git"));
    for bare in [&a, &b] {
        bare_due_gc(&case, bare);
    }

    let outcome = prune_judged(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "a passing gc says nothing: {outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    for bare in [&a, &b] {
        assert_eq!(loose_objects(&case, bare), "count: 0", "{}: {outcome:?}", bare.display());
    }
}

#[test]
fn a_bare_repository_whose_gc_fails_is_named_and_the_next_is_collected() {
    let case = Case::new("prune_gc_fails");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let (a, b) = (root.join("a.git"), root.join("b.git"));
    git(&case, &["init", "--bare", "--quiet", &shown(&a)]);
    // git refuses to read a `gc.auto` that is no number, so its gc exits 128.
    git(&case, &[&format!("--git-dir={}", shown(&a)), "config", "gc.auto", "bogus"]);
    bare_due_gc(&case, &b);

    let outcome = prune_judged(&case, &root);

    assert_eq!(outcome.code, Some(0), "a failed gc fails no prune: {outcome:?}");
    let failed = outcome.stdout.strip_prefix(NOTHING).unwrap_or_default();
    assert!(
        failed.starts_with("gate: remote prune gc failed: a.git: fatal: bad numeric config value 'bogus' for 'gc.auto'")
            && failed.lines().count() == 1,
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(loose_objects(&case, &b), "count: 0", "the next bare is collected: {outcome:?}");
}

/// `gate box prune --root <root>`, run to its end, its root's check walking above it only up to the case folder, as
/// the keyed cases' does.
fn prune_judged(case: &Case, root: &Path) -> Outcome {
    let (root, stop) = (shown(root), shown(&case.folder()));
    finish(plenty_free(bare_box_command(
        case,
        &["box", "--test-box-root-walk-stop", &stop, "prune", "--root", &root],
    )))
}

/// The NULL SID, which has no members, stands for another account, as the keyed prune's own case of it.
#[test]
fn a_root_another_account_may_write_in_gets_no_gc() {
    let case = Case::new("prune_gc_unsafe_root");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let bare = root.join("a.git");
    bare_due_gc(&case, &bare);
    icacls(&case.folder(), &["/grant", "*S-1-0-0:(OI)(CI)M", "/q"]);

    let outcome = prune_judged(&case, &root);

    assert_eq!(outcome.code, Some(0), "a refused gc fails no prune: {outcome:?}");
    let failed = outcome.stdout.strip_prefix(NOTHING).unwrap_or_default();
    assert!(
        failed.starts_with(&format!("gate: remote prune gc failed: {}: ", shown(&root)))
            && failed.ends_with(" lets S-1-0-0 add files to it\n")
            && failed.lines().count() == 1,
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(loose_objects(&case, &bare), "count: 2", "no gc runs: {outcome:?}");
}

#[test]
fn a_junction_named_as_a_bare_repository_gets_no_gc() {
    let case = Case::new("prune_gc_junction");
    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let real = case.folder().join(r"elsewhere\real.git");
    bare_due_gc(&case, &real);
    junction(&root.join("c.git"), &real);

    let outcome = prune_judged(&case, &root);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, NOTHING, "a skipped bare says nothing: {outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
    assert_eq!(
        loose_objects(&case, &real),
        "count: 2",
        "the junction's target is not collected: {outcome:?}"
    );
}

#[test]
fn a_relative_root_is_refused() {
    let case = Case::new("prune_relative_root");

    let outcome = finish(bare_box_command(&case, &["box", "prune", "--root", "work"]));

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(
        outcome.stderr, "gate: box prune --root is not an absolute path on a drive: \"work\"\n",
        "{outcome:?}"
    );
}

/// Makes a critical claim of the session `c1` under `root` that got the builder at the Unix second [`T`], its session
/// last called then.
fn held_for_measuring(root: &Path) {
    let admitted = jiff::Timestamp::from_second(i64::try_from(T).expect("a second"))
        .expect("a time")
        .to_string();
    fs::create_dir_all(root.join("slots")).expect("the slots folder can be made");
    fs::create_dir_all(root.join(r"drain\sessions")).expect("the sessions folder can be made");
    let claim = json!({
        "v": 1, "kind": "session", "session": "c1", "pc": "pc1", "repo": "bench", "command": "bench", "taken": admitted,
        "critical": true, "admitted": admitted,
    });
    fs::write(root.join(r"slots\64.json"), claim.to_string()).expect("the claim can be written");
    fs::write(root.join(r"drain\sessions\c1"), json!({ "Called": T }).to_string()).expect("the record can be written");
}

/// The holder of the session `c1` under `root` as its box run holds it: open, shared with no one.
fn session_holder(root: &Path) -> File {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .share_mode(0)
        .open(root.join(r"drain\sessions\c1.7"))
        .expect("the holder can be held")
}

/// The keyed prune of `k` under `root` with its judgements at the Unix second `now`, run to its end.
fn prune_k_at(case: &Case, root: &Path, now: u64) -> Outcome {
    let (root, stop, now) = (shown(root), shown(&case.folder()), now.to_string());
    let words = [
        "box",
        "--test-box-now",
        &now,
        "--test-box-root-walk-stop",
        &stop,
        "prune",
        "--root",
        &root,
        "--keys",
        "k",
    ];
    finish(bare_box_command(case, &words))
}

#[test]
fn no_prune_sweeps_while_a_critical_claim_s_session_is_held_open_past_its_last_call() {
    let case = Case::new("prune_critical_held");
    let root = root_with_k(&case);
    age_k(&root);
    let bare = root.join("a.git");
    bare_due_gc(&case, &bare);
    held_for_measuring(&root);
    let holder = session_holder(&root);

    let aged = prune_at(&case, &root, T + 500);
    let keyed = prune_k_at(&case, &root, T + 500);
    drop(holder);

    assert_eq!(aged.code, Some(0), "{aged:?}");
    assert_eq!(
        aged.stdout, "gate: remote prune skipped: the builder is held for a measuring run\n",
        "{aged:?}"
    );
    assert_eq!(keyed.code, Some(0), "{keyed:?}");
    assert_eq!(
        keyed.stdout, "gate: remote kept k: the builder is held for a measuring run\n",
        "{keyed:?}"
    );
    assert_k_kept(&root, &aged);
    assert!(!root.join("pruned").exists(), "nothing is made: {aged:?}");
    assert!(!root.join(r"drain\lock").exists(), "no drain lock is taken: {aged:?}");
    assert_eq!(loose_objects(&case, &bare), "count: 2", "no gc runs: {aged:?}");
}

#[test]
fn a_prune_sweeps_beside_a_critical_claim_that_is_dead_and_leaves_its_files() {
    for (name, now, held) in [("prune_critical_lapsed", T + 500, false), ("prune_critical_old", T + 661, true)] {
        let case = Case::new(name);
        let root = root_with_k(&case);
        age_k(&root);
        held_for_measuring(&root);
        fs::write(root.join(r"drain\sessions\c1.7"), "").expect("a dead holder can be written");
        let holder = held.then(|| session_holder(&root));

        let outcome = prune_at(&case, &root, now);
        drop(holder);

        assert_eq!(outcome.code, Some(0), "{outcome:?}");
        assert_k_gone(&root, &outcome);
        for file in [r"slots\64.json", r"drain\sessions\c1", r"drain\sessions\c1.7"] {
            assert!(root.join(file).is_file(), "the prune only reads: {file}: {outcome:?}");
        }
    }
}
