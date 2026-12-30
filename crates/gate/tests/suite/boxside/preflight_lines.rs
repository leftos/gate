//! The lines a preflight says of the volume's free space, the commit charge and git, and the prune it starts under the
//! low mark.

use std::fs;
use std::path::{Path, PathBuf};

use gate_wire::slots::BOX_SLOTS_LINE;
use regex::Regex;
use serde_json::json;

use super::calls::{Folders, gate_box, passed};
use super::fixtures::{after_boot, field, preflight_seamed, renamed, run_box, snapshot};
use super::stubs::preflight_with_git_bin;
use crate::support::{Case, FAKE_TOOL, box_payload, shown, wait_until_closed};

/// A volume's size the free-space cases give, whose floor's low mark is 200 GiB.
const SPACE_TOTAL: u64 = 1000 << 30;

/// The `--test-box-space` value of `free` bytes free of [`SPACE_TOTAL`].
fn space_of(free: u64) -> String {
    format!("{free}:{SPACE_TOTAL}")
}

#[test]
fn preflight_over_the_low_mark_says_the_free_line_and_starts_no_prune() {
    let case = Case::new("preflight_over_the_low_mark_says_the_free_line_and_starts_no_prune");
    let folders = Folders::new(&case);
    let record = case.folder().join("prune-start.record");
    let (space, start) = (space_of(300 << 30), format!("record:{}", shown(&record)));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-space", &space, "--test-box-prune-start", &start]);

    let printed = passed(&outcome);
    let (free, next) = after_boot(&printed);
    assert_eq!(
        free,
        Some(format!("gate: remote free {} {SPACE_TOTAL}", 300u64 << 30).as_str()),
        "{outcome:?}"
    );
    assert!(next.is_none_or(|line| !line.starts_with("gate: remote prune")), "{outcome:?}");
    assert!(!record.exists(), "nothing is started over the low mark");
    assert!(!case.folder().join("remote").join("prune-started").exists(), "no stamp is written");
}

/// The committed memory lines a preflight said.
fn commit_lines<'o>(printed: &[&'o str]) -> Vec<&'o str> {
    printed
        .iter()
        .copied()
        .filter(|line| line.starts_with("gate: remote committed memory "))
        .collect()
}

#[test]
fn preflight_says_a_given_commit_line_right_before_the_box_slots_line() {
    let case = Case::new("preflight_says_a_given_commit_line_right_before_the_box_slots_line");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));
    fs::write(case.folder().join("remote").join("slots.json"), json!({ "v": 1, "slots": 2 }).to_string()).expect("the count file can be written");

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "12345:67890"]);

    let printed = passed(&outcome);
    assert_eq!(commit_lines(&printed), ["gate: remote committed memory 12345 67890"], "{outcome:?}");
    assert!(
        matches!(printed.as_slice(), [.., commit, slots] if *commit == "gate: remote committed memory 12345 67890" && slots.starts_with(BOX_SLOTS_LINE)),
        "{outcome:?}"
    );
}

#[test]
fn preflight_says_a_given_commit_line_last_under_a_root_without_slots() {
    let case = Case::new("preflight_says_a_given_commit_line_last_under_a_root_without_slots");
    let folders = Folders::new(&case);

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "12345:67890"]);

    let printed = passed(&outcome);
    assert_eq!(commit_lines(&printed), ["gate: remote committed memory 12345 67890"], "{outcome:?}");
    assert_eq!(printed.last(), Some(&"gate: remote committed memory 12345 67890"), "{outcome:?}");
}

#[test]
fn preflight_with_an_unreadable_commit_charge_says_no_commit_line_and_passes() {
    let case = Case::new("preflight_with_an_unreadable_commit_charge_says_no_commit_line_and_passes");
    let folders = Folders::new(&case);

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "unreadable"]);

    let printed = passed(&outcome);
    assert_eq!(commit_lines(&printed), Vec::<&str>::new(), "{outcome:?}");
}

#[test]
fn preflight_says_the_system_s_real_commit_charge_within_its_limit() {
    let case = Case::new("preflight_says_the_system_s_real_commit_charge_within_its_limit");
    let folders = Folders::new(&case);

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "real"]);

    let printed = passed(&outcome);
    let lines = commit_lines(&printed);
    assert_eq!(lines.len(), 1, "{outcome:?}");
    let (used, limit) = lines[0]
        .strip_prefix("gate: remote committed memory ")
        .and_then(|counts| counts.split_once(' '))
        .and_then(|(used, limit)| Some((used.parse::<u64>().ok()?, limit.parse::<u64>().ok()?)))
        .expect("two counts of bytes");
    assert!(used > 0 && limit >= used, "{used} of {limit}");
}

#[test]
fn preflight_under_the_low_mark_starts_the_prune_once_and_a_fresh_stamp_starts_none() {
    let case = Case::new("preflight_under_the_low_mark_starts_the_prune_once");
    let folders = Folders::new(&case);
    let record = case.folder().join("prune-start.record");
    let (space, start) = (space_of(50 << 30), format!("record:{}", shown(&record)));
    let seams = ["--test-box-space", space.as_str(), "--test-box-prune-start", start.as_str()];

    let first = preflight_seamed(&case, &folders, &seams);

    let printed = passed(&first);
    assert_eq!(
        after_boot(&printed),
        (
            Some(format!("gate: remote free {} {SPACE_TOTAL}", 50u64 << 30).as_str()),
            Some("gate: remote prune started")
        ),
        "{first:?}"
    );
    assert!(case.folder().join("remote").join("prune-started").is_file(), "the stamp is written");
    assert_eq!(fs::read_to_string(&record).expect("the start is recorded"), "start\n");

    let second = preflight_seamed(&case, &folders, &seams);

    let printed = passed(&second);
    let ago = Regex::new(r"^gate: remote prune started \d+ s ago$").expect("the pattern compiles");
    assert!(after_boot(&printed).1.is_some_and(|line| ago.is_match(line)), "{second:?}");
    assert_eq!(
        fs::read_to_string(&record).expect("the start is recorded"),
        "start\n",
        "a fresh stamp starts none"
    );
}

#[test]
fn a_failed_prune_start_removes_the_stamp_and_says_not_started() {
    let case = Case::new("a_failed_prune_start_removes_the_stamp_and_says_not_started");
    let folders = Folders::new(&case);
    let space = space_of(50 << 30);

    let outcome = preflight_seamed(
        &case,
        &folders,
        &["--test-box-space", &space, "--test-box-prune-start", "fail:the scheduler is away"],
    );

    let printed = passed(&outcome);
    assert_eq!(
        after_boot(&printed).1,
        Some("gate: remote prune not started: the scheduler is away"),
        "{outcome:?}"
    );
    assert!(!case.folder().join("remote").join("prune-started").exists(), "the stamp is removed");
}

#[test]
fn an_unreadable_free_space_says_neither_line_and_starts_nothing() {
    let case = Case::new("an_unreadable_free_space_says_neither_line_and_starts_nothing");
    let folders = Folders::new(&case);
    let record = case.folder().join("prune-start.record");
    let start = format!("record:{}", shown(&record));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-space", "unreadable", "--test-box-prune-start", &start]);

    let printed = passed(&outcome);
    assert!(
        !printed
            .iter()
            .any(|line| line.starts_with("gate: remote free ") || line.starts_with("gate: remote prune")),
        "{outcome:?}"
    );
    assert!(!record.exists(), "nothing is started");
}

#[test]
fn a_real_free_space_read_says_the_volume_s_free_line() {
    let case = Case::new("a_real_free_space_read_says_the_volume_s_free_line");
    let folders = Folders::new(&case);
    let start = format!("record:{}", shown(&case.folder().join("prune-start.record")));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-space", "real", "--test-box-prune-start", &start]);

    let printed = passed(&outcome);
    let (free, total) = after_boot(&printed)
        .0
        .and_then(|line| line.strip_prefix("gate: remote free "))
        .and_then(|counts| counts.split_once(' '))
        .and_then(|(free, total)| Some((free.parse::<u64>().ok()?, total.parse::<u64>().ok()?)))
        .expect("the line after the boot line is the free line");
    assert!(total > 0 && free <= total, "{free} of {total}");
}

/// The created line shows the bare repository's path escaped, as the Unix box says it, so a bidi mark in the folder
/// holding it can neither reorder the line nor reach the PC raw.
#[test]
fn preflight_says_a_bare_holding_a_bidi_mark_escaped() {
    let case = Case::new("preflight_says_a_bare_holding_a_bidi_mark_escaped");
    let remote = case.folder().join("re\u{202e}mote");
    let text = |path: PathBuf| path.to_str().expect("the case folder is Unicode").to_owned();
    let folders = Folders {
        bare: text(remote.join("k.git")),
        work: text(remote.join("work").join("k")),
    };

    let outcome = preflight_with_git_bin(&case, &folders.payload(), &case.folder().join("fake-git").join("bin"));

    let printed = passed(&outcome);
    assert_eq!(
        printed[0],
        format!("gate: remote created {}", folders.bare.replace('\u{202e}', r"\u{202e}")),
        "{outcome:?}"
    );
    assert!(!outcome.stdout.contains('\u{202e}'), "no mark of the path reaches the line: {outcome:?}");
    assert!(Path::new(&folders.bare).is_dir(), "the bare repository is made where the payload says");
}

#[test]
fn preflight_of_a_trusted_git_bin_says_no_path_line() {
    let case = Case::new("preflight_git_bin_trusted");
    let folders = Folders::new(&case);

    let outcome = preflight_with_git_bin(&case, &folders.payload(), &case.folder().join("fake-git").join("bin"));

    passed(&outcome);
    assert!(
        !outcome.stdout.contains("gate: remote path:") && !outcome.stderr.contains("gate: remote path:"),
        "a trusted Git bin says nothing of the PATH: {outcome:?}"
    );
}

/// A run of one repo readies its tree again when the alternates file names another bare's objects or is empty.
#[test]
fn box_run_rewrites_alternates_with_other_content_and_an_empty_one() {
    let case = Case::new("run_rewrites_alternates");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let alternates = Path::new(field(&payload, "Work")).join(r".git\objects\info\alternates");
    let written = format!("{}/objects\n", field(&payload, "Bare").replace('\\', "/"));

    fs::write(&alternates, "C:/other/objects\n").expect("the alternates file can be written");
    let other = run_box(&case, &renamed(&payload, 1));
    assert_eq!(other.code, Some(0), "{other:?}");
    assert_eq!(
        fs::read_to_string(&alternates).expect("the alternates file can be read"),
        written,
        "other content names the tree's own bare again"
    );

    fs::write(&alternates, "").expect("the alternates file can be emptied");
    let empty = run_box(&case, &renamed(&payload, 2));
    assert_eq!(empty.code, Some(0), "{empty:?}");
    assert_eq!(
        fs::read_to_string(&alternates).expect("the alternates file can be read"),
        written,
        "an empty file is written again"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run whose git step on a `.git` folder holding only an empty `HEAD` fails exits with the status its failure line
/// names.
#[test]
fn box_run_a_failing_git_step_exits_with_its_status() {
    let case = Case::new("run_a_failing_git_step");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let git_folder = Path::new(field(&payload, "Work")).join(".git");
    fs::create_dir_all(&git_folder).expect("an empty .git folder can be made");
    fs::write(git_folder.join("HEAD"), "").expect("an empty HEAD can be written");
    let shape = Regex::new(r"(?m)^gate: remote git [a-z .-]+ failed \(status (-?\d+)\)$").expect("the pattern compiles");

    let outcome = run_box(&case, &payload);

    let captures = shape.captures(&outcome.stderr).expect("a git step's failure line");
    let status: i32 = captures[1].parse().expect("the status is a number");
    assert_ne!(status, 0, "{outcome:?}");
    assert_eq!(outcome.code, Some(status), "the run exits with the status it printed: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn preflight_without_git_says_the_step_could_not_start() {
    let case = Case::new("preflight_without_git");
    let folders = Folders::new(&case);
    let empty = case.folder().join("empty");
    fs::create_dir_all(&empty).expect("the empty folder can be made");

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&empty.into_os_string()));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    let line = outcome.stderr.trim_end();
    let message = line
        .strip_prefix("gate: remote git init --bare failed: ")
        .expect("the start failure names the step");
    assert!(!message.is_empty() && !message.contains("(status"), "{outcome:?}");
}

#[test]
fn preflight_cannot_create_the_folder_above_work() {
    let case = Case::new("preflight_cannot_create_the_folder_above_work");
    let folders = Folders::new(&case);
    let above = case.folder().join("remote").join("work");
    fs::create_dir_all(case.folder().join("remote")).expect("the work root can be made");
    fs::write(&above, "a file where the folder goes").expect("the blocking file can be written");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome
            .stderr
            .starts_with(&format!("gate: remote could not create the folder {}: ", above.display())),
        "{outcome:?}"
    );
}
