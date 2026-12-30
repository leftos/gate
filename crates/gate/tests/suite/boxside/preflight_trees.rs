//! The boot line, and the trees a preflight and a run make, settle and repair: the bare repository, the work folder and
//! their git config.

use std::fs;
use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use regex::Regex;
use serde_json::json;

use super::calls::{Folders, gate_box, git, lines, passed, path_for_run, payload};
use super::fixtures::{ARMED_LIMIT_MS, field, renamed, run_box, run_box_with_env, snapshot};
use super::stubs::{preflight_with_git_bin, run_box_parked, stub_git_on};
use crate::support::{Case, FAKE_TOOL, box_payload, build_version, shown, wait_until_closed};

#[test]
fn boot_prints_one_round_trip_utc_line() {
    let case = Case::new("boot_prints_one_round_trip_utc_line");
    let shape = Regex::new(r"^gate: remote boot (\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{7}Z)$").expect("the pattern compiles");
    let mut times = Vec::new();
    for _ in 0..2 {
        let outcome = gate_box(&case, "boot", &payload(&json!({})), None);

        assert_eq!(outcome.code, Some(0), "{outcome:?}");
        assert_eq!(outcome.stderr, "");
        let printed = lines(&outcome.stdout);
        assert_eq!(printed.len(), 1, "one line: {outcome:?}");
        let captures = shape
            .captures(printed[0])
            .expect("the boot line is round-trip UTC with seven fractional digits");
        times.push(captures[1].parse::<Timestamp>().expect("the boot time parses"));
    }

    assert!(
        times[1].duration_since(times[0]).abs() <= SignedDuration::from_secs(30),
        "two boot times of one boot are within the client's slack: {times:?}"
    );
}

/// A preflight makes the bare repository alone, saying the work folder's tree is new; the run after it makes the work
/// folder's tree with its origin, line-ending config and alternates.
#[test]
fn preflight_creates_the_bare_repo_and_the_run_creates_the_work_folder() {
    let case = Case::new("preflight_creates_the_bare_repo_and_work_folder");
    let folders = Folders::new(&case);

    let outcome = preflight_with_git_bin(&case, &folders.payload(), &case.folder().join("fake-git").join("bin"));

    let printed = passed(&outcome);
    assert_eq!(printed.len(), 6, "{outcome:?}");
    assert_eq!(printed[0], format!("gate: remote created {}", folders.bare));
    assert_eq!(printed[1], format!("gate: remote version {}", build_version(&case)));
    assert_eq!(printed[2], "gate: remote warm none", "a folder not made yet is not warm: {outcome:?}");
    assert_eq!(printed[3], "gate: remote new work tree", "{outcome:?}");
    assert!(printed[4].starts_with("gate: remote boot "), "{outcome:?}");
    assert!(printed[5].starts_with("gate: remote sdks "), "{outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "the preflight makes no work folder: {outcome:?}");
    assert_eq!(case.folder_entries(), ["remote"], "the box writes only where the payload says");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let ran = run_box(&case, &payload);

    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(
        Path::new(&folders.work).join(".git").is_dir(),
        "the run makes the work folder's tree: {ran:?}"
    );
    assert_eq!(git(&["-C", &folders.work, "config", "--get", "remote.origin.url"]), folders.bare);
    assert_eq!(git(&["-C", &folders.work, "config", "--local", "--get", "core.autocrlf"]), "false");
    assert_eq!(git(&["-C", &folders.work, "config", "--local", "--get", "core.eol"]), "lf");
    assert_eq!(folders.alternates(), folders.written_alternates());
    assert!(!case.local_app_data().exists(), "the box reads and writes nothing under LOCALAPPDATA");
}

/// A preflight beside a stale `.git\config.lock` that an ended git step left passes and leaves both the lock and a
/// changed origin alone: it writes nothing in the work folder and runs no git there.
#[test]
fn a_preflight_beside_a_stale_config_lock_passes_and_leaves_it_and_the_config_alone() {
    let case = Case::new("preflight_stale_config_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the run lays the tree out");
    let work = field(&payload, "Work");
    let config = Path::new(work).join(r".git\config");
    let lock = Path::new(work).join(r".git\config.lock");
    git(&["-C", work, "config", "remote.origin.url", "C:/other/x.git"]);
    fs::write(&lock, "held").expect("a stale config lock can be planted");
    let before = fs::read(&config).expect("the config can be read");

    let outcome = gate_box(&case, "preflight", &self::payload(&payload), None);

    passed(&outcome);
    assert_eq!(
        fs::read(&config).expect("the config can still be read"),
        before,
        "the config is left as it was"
    );
    assert_eq!(
        fs::read(&lock).expect("the stale lock still stands"),
        b"held",
        "the lock is left as it was"
    );
}

/// A passing run, then a preflight and a run after a killed git step left `.git\config.lock`: both pass and the run
/// sweeps the lock away before its layout.
#[test]
fn a_run_after_a_killed_git_config_sweeps_its_lock_and_passes() {
    let case = Case::new("run_after_killed_config_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run passes");
    let lock = Path::new(field(&payload, "Work")).join(r".git\config.lock");
    fs::write(&lock, "held").expect("a stale config lock can be planted");

    let preflight = gate_box(&case, "preflight", &self::payload(&payload), None);
    let again = run_box(&case, &renamed(&payload, 1));

    passed(&preflight);
    assert_eq!(again.code, Some(0), "{again:?}");
    assert!(!lock.exists(), "the run's sweep removed the stale lock");
}

/// A run of one repo after a git init killed before its HEAD had been written makes the tree again.
#[test]
fn a_run_after_a_killed_git_init_makes_the_tree_again() {
    let case = Case::new("run_after_killed_git_init");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let head = Path::new(field(&payload, "Work")).join(r".git\HEAD");
    fs::remove_file(&head).expect("HEAD can be removed");

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert!(head.is_file(), "the run made the tree again: {again:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts back the line-ending config a command unset, before its checkout: a text file the first run
/// did not have is checked out with its LF bytes.
#[test]
fn a_run_puts_back_a_missing_line_end_config() {
    let case = Case::new("run_puts_back_line_end_config");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    git(&["-C", field(&payload, "Work"), "config", "--unset", "core.autocrlf"]);
    git(&["-C", field(&payload, "Work"), "config", "--unset", "core.eol"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let home = case.folder().join("home");
    fs::create_dir_all(&home).expect("the home folder can be made");
    fs::write(home.join(".gitconfig"), "[core]\n\tautocrlf = true\n\teol = crlf\n").expect("the global config can be written");
    let work = field(&payload, "Work");

    let again = run_box_with_env(&case, &renamed(&payload, 1), "HOME", &shown(&home));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(git(&["-C", work, "config", "--local", "--get", "core.autocrlf"]), "false");
    assert_eq!(git(&["-C", work, "config", "--local", "--get", "core.eol"]), "lf");
    let bytes = fs::read(Path::new(work).join("b.txt")).expect("the new text file is checked out");
    assert_eq!(bytes, b"b\n", "the checkout kept the snapshot's LF bytes: {again:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts an origin with two urls back to the bare repository alone.
#[test]
fn a_run_puts_back_an_origin_with_two_urls() {
    let case = Case::new("run_origin_two_urls");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    git(&["-C", work, "config", "--unset-all", "remote.origin.url"]);
    git(&["-C", work, "config", "--add", "remote.origin.url", "C:/other/one.git"]);
    git(&["-C", work, "config", "--add", "remote.origin.url", "C:/other/two.git"]);

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    let urls = git(&["-C", work, "config", "--local", "--get-all", "remote.origin.url"]);
    assert_eq!(
        urls.lines().collect::<Vec<_>>(),
        [field(&payload, "Bare")],
        "one url, the bare: {again:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts line-ending config set twice back to one `core.autocrlf = false`.
#[test]
fn a_run_puts_back_line_end_config_set_twice() {
    let case = Case::new("run_line_end_config_twice");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    git(&["-C", work, "config", "--add", "core.autocrlf", "true"]);

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    let autocrlf = git(&["-C", work, "config", "--local", "--get-all", "core.autocrlf"]);
    assert_eq!(autocrlf.lines().collect::<Vec<_>>(), ["false"], "once, false: {again:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts another url in an old-style dotted `[remote.origin]` section back to the bare repository.
#[test]
fn a_run_puts_back_a_dotted_remote_origin_url() {
    let case = Case::new("run_dotted_remote_origin");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    let config = Path::new(work).join(r".git\config");
    git(&["-C", work, "config", "remote.origin.url", "C:/other/x.git"]);
    let text = fs::read_to_string(&config)
        .expect("the config reads")
        .replace("[remote \"origin\"]", "[remote.origin]");
    fs::write(&config, text).expect("the dotted section can be written");

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(
        git(&["-C", work, "config", "--get", "remote.origin.url"]),
        field(&payload, "Bare"),
        "the run pointed the dotted remote at its own bare again"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo points `origin` at its own bare repository again and rewrites its alternates file when its
/// command changed both.
#[test]
fn a_run_puts_back_another_origin_and_alternates() {
    let case = Case::new("run_puts_back_origin_alternates");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    let alternates = Path::new(work).join(r".git\objects\info\alternates");
    git(&["-C", work, "config", "remote.origin.url", "C:/other/x.git"]);
    fs::write(&alternates, "C:/other/objects\n").expect("the alternates file can be written");

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(
        git(&["-C", work, "config", "--get", "remote.origin.url"]),
        field(&payload, "Bare"),
        "the run pointed origin at its own bare again"
    );
    assert_eq!(
        fs::read_to_string(&alternates).expect("the alternates file can be read"),
        format!("{}/objects\n", field(&payload, "Bare").replace('\\', "/")),
        "the run rewrote the alternates file"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo on a tree an earlier run settled starts no `git config` step: a parked step named `git config`
/// never fires and the run passes.
#[test]
fn a_run_of_a_settled_tree_starts_no_config_git() {
    let case = Case::new("run_settled_no_config_git");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "config", &parked);
    let limit = format!("git config:{ARMED_LIMIT_MS}");

    let outcome = run_box_parked(&case, &renamed(&payload, 1), &path_for_run(&[stub]), &["--test-box-git-limit", &limit]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!parked.exists(), "no git config step is started: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A first preflight makes the bare repository and neither the work folder nor the key's work lock: the work folder
/// and its lock are the run's, inputs' and LFS verbs' alone.
#[test]
fn a_preflight_makes_no_work_folder_and_no_work_lock() {
    let case = Case::new("preflight_no_work_folder_no_lock");
    let folders = Folders::new(&case);

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    passed(&outcome);
    assert!(
        Path::new(&folders.bare).join("HEAD").is_file(),
        "the bare repository is made: {outcome:?}"
    );
    assert!(!Path::new(&folders.work).exists(), "no work folder is made: {outcome:?}");
    assert!(
        !Path::new(&format!("{}.lock", folders.work)).exists(),
        "no work lock is made: {outcome:?}"
    );
}
