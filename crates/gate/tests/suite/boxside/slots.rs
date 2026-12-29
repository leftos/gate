//! The builder's own slot pool: a routed run's preflight takes a slot for its drain session and its run lets it go, and
//! `gate box hold` holds one while its command runs, all under a root in the case's folder whose `slots.json` the case
//! writes, every session judged from the fixed clock `--test-box-now`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gate_wire::slots::{BOX_SLOTS_LINE, BoxSlots, Claim};
use jiff::Timestamp;
use proc_table::{ProcessTable, Win32ProcessTable};
use serde_json::{Value, json};

use super::{NO_LOCK_WAIT, ReadBack, bare_box_command, box_call, let_go, payload, refused_line, renamed, snapshot, started_line};
use crate::support::{
    Case, FAKE_TOOL, Outcome, UNTIL_KILLED, assert_in_order, box_payload, build_version, desktop_unique, shown, start_with_stdin, wait_until,
};

/// The fixed time every call of a case starts from, in Unix seconds.
pub(super) const T: u64 = 1_800_000_000;
/// The holder text of every hold of the suite.
const HOLDER: &str = "github-actions repo ci/test run 7";

/// The case's builder root, `remote` under its folder.
pub(super) fn root_of(case: &Case) -> PathBuf {
    case.folder().join("remote")
}

/// The payload of a run of `fake-tool out ran` in the work folder `k`, its root made and its snapshot pushed by a
/// preflight with no session, which takes no slot.
fn rooted(case: &Case) -> Value {
    let mut base = box_payload(case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(case, &mut base, &[("a.txt", "a\n")]);
    base
}

/// Writes the root's count file giving `slots` slots.
pub(super) fn counted(root: &Path, slots: u32) {
    fs::write(root.join("slots.json"), json!({ "v": 1, "slots": slots }).to_string()).expect("the count file can be written");
}

/// `payload` naming the drain session `id`.
fn sessioned(payload: &Value, id: &str) -> Value {
    let mut sessioned = payload.clone();
    sessioned["Session"] = json!(id);
    sessioned
}

/// `gate box <verb>` of `payload` at the Unix second `now` with `seams` before the verb, to its end.
fn verb_at(case: &Case, verb: &str, payload: &Value, now: u64, seams: &[&str]) -> Outcome {
    let now = now.to_string();
    let mut args = vec!["box", "--test-box-now", &now, "--test-box-drain-readable-only", "true"];
    args.extend_from_slice(seams);
    args.push(verb);
    box_call(case, &args, &self::payload(payload)).finish()
}

/// The JSON of slot `n`'s claim under `root`; `None` when it has none.
pub(super) fn claim(root: &Path, n: usize) -> Option<Value> {
    let text = fs::read_to_string(root.join("slots").join(format!("{n}.json"))).ok()?;
    Some(serde_json::from_str(&text).expect("a claim is JSON"))
}

/// The session slot `n`'s claim under `root` names.
fn claimed_by(root: &Path, n: usize) -> Option<String> {
    claim(root, n).and_then(|claim| claim["session"].as_str().map(str::to_owned))
}

/// `gate box hold` under `root` at the Unix second `now`, with `seams` before the verb, `options` after the holder
/// and its ceiling of `ceiling` s, then `--` and `command`; not started.
fn hold(case: &Case, root: &Path, now: u64, seams: &[&str], options: &[&str], command: &[&str]) -> Command {
    let (stop, now, root) = (shown(&case.folder()), now.to_string(), shown(root));
    let mut words = vec![
        "box",
        "--test-box-root-walk-stop",
        &stop,
        "--test-box-now",
        &now,
        "--test-box-drain-readable-only",
        "true",
    ];
    words.extend_from_slice(seams);
    words.extend_from_slice(&["hold", "--root", &root]);
    words.extend_from_slice(options);
    words.push("--");
    words.extend_from_slice(command);
    bare_box_command(case, &words)
}

/// The usual options of a hold: the suite's holder and a ceiling of 600 s.
const OPTIONS: [&str; 4] = ["--holder", HOLDER, "--ceiling", "600"];

/// A hold run to its end.
fn held(command: Command) -> Outcome {
    let (running, stdin) = start_with_stdin(command);
    drop(stdin);
    running.finish_read()
}

/// What a refused preflight says first.
fn version_line(case: &Case) -> String {
    format!("gate: remote version {}\n", build_version(case))
}

/// The box slots line a preflight at the Unix second `now` says of the root `root` with the count `count` and the
/// claims of `slots` as they are on disk now.
fn slots_line(root: &Path, now: u64, count: Option<u32>, slots: &[usize]) -> String {
    let now = Timestamp::from_second(i64::try_from(now).expect("a second")).expect("a time").to_string();
    let claims = slots
        .iter()
        .map(|n| {
            (
                *n,
                Some(fs::read_to_string(root.join("slots").join(format!("{n}.json"))).expect("the claim is there")),
            )
        })
        .collect();
    BoxSlots::looked(&now, Ok(count), claims).line()
}

/// The box slots line of `stdout`, the one line starting so; `None` when it has none.
fn said_slots(stdout: &str) -> Option<&str> {
    let mut said = stdout.lines().filter(|line| line.starts_with(BOX_SLOTS_LINE));
    let first = said.next();
    assert_eq!(said.next(), None, "one box slots line: {stdout}");
    first
}

#[test]
fn a_passing_preflight_says_the_builder_s_held_slots_naming_a_hold() {
    let case = Case::new("a_passing_preflight_says_the_builder_s_held_slots_naming_a_hold");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 2);
    let (running, stdin) = start_with_stdin(hold(&case, &root, T, &[], &OPTIONS, &[FAKE_TOOL, "sleep", UNTIL_KILLED]));
    drop(stdin);
    wait_until("the hold claims slot 0", || {
        claim(&root, 0).is_some_and(|claim| claim["kind"] == json!("hold"))
    });

    let passed = verb_at(&case, "preflight", &sessioned(&base, "s1"), T + 1, &[]);
    let expected = slots_line(&root, T + 1, Some(2), &[0, 1]);
    let killed = running.kill();

    assert!(killed.code != Some(0), "{killed:?}");
    assert_eq!(passed.code, Some(0), "{passed:?}");
    assert!(
        passed.stdout.ends_with(&format!("\n{expected}\n")),
        "said after every other line: {passed:?}"
    );
    let said = BoxSlots::of_line(&expected).expect("the line reads");
    assert!(
        matches!(&said.holders[0].claim, Claim::Hold(hold) if hold.holder == HOLDER && hold.ceiling == 600),
        "{expected}"
    );
    assert_eq!(said.holders[1].claim.session(), Some("s1"), "{expected}");
}

#[test]
fn a_full_refusal_says_the_builder_s_held_slots_before_the_refusal() {
    let case = Case::new("a_full_refusal_says_the_builder_s_held_slots_before_the_refusal");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);

    let refused = verb_at(&case, "preflight", &sessioned(&base, "s2"), T + 1, &[]);

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(refused.code, Some(75), "{refused:?}");
    assert_eq!(
        refused.stdout,
        format!("{}{}\n", version_line(&case), slots_line(&root, T + 1, Some(1), &[0])),
        "{refused:?}"
    );
    assert_eq!(
        refused.stderr,
        format!("{}\ngate: remote builder is full: 1 of 1 slots held\n", refused_line(&base, "full")),
        "{refused:?}"
    );
}

#[test]
fn a_sessionless_preflight_says_the_builder_s_held_slots_and_takes_none() {
    let case = Case::new("a_sessionless_preflight_says_the_builder_s_held_slots_and_takes_none");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);

    let checked = verb_at(&case, "preflight", &base, T, &[]);

    assert_eq!(checked.code, Some(0), "{checked:?}");
    assert_eq!(
        said_slots(&checked.stdout),
        Some(slots_line(&root, T, Some(1), &[]).as_str()),
        "{checked:?}"
    );
    assert_eq!(claim(&root, 0), None, "a preflight with no session takes no slot");
}

#[test]
fn a_stray_claim_name_beside_a_live_claim_is_no_holder_of_the_look() {
    let case = Case::new("a_stray_claim_name_beside_a_live_claim_is_no_holder_of_the_look");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);
    let slots = root.join("slots");
    fs::copy(slots.join("0.json"), slots.join("00.json")).expect("the stray claim name is written");

    let checked = verb_at(&case, "preflight", &base, T + 1, &[]);

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(checked.code, Some(0), "{checked:?}");
    assert_eq!(
        said_slots(&checked.stdout),
        Some(slots_line(&root, T + 1, Some(1), &[0]).as_str()),
        "one holder: {checked:?}"
    );
}

#[test]
fn a_claim_named_in_upper_case_is_a_holder_of_the_look_as_the_judge_reads_it() {
    let case = Case::new("a_claim_named_in_upper_case_is_a_holder_of_the_look_as_the_judge_reads_it");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);
    let slots = root.join("slots");
    fs::rename(slots.join("0.json"), slots.join("0.JSON")).expect("the claim is renamed");

    let checked = verb_at(&case, "preflight", &base, T + 1, &[]);

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(checked.code, Some(0), "{checked:?}");
    assert_eq!(
        said_slots(&checked.stdout),
        Some(slots_line(&root, T + 1, Some(1), &[0]).as_str()),
        "the claim is a holder: {checked:?}"
    );
}

#[test]
fn a_preflight_under_a_root_without_slots_says_no_box_slots_line() {
    let case = Case::new("a_preflight_under_a_root_without_slots_says_no_box_slots_line");
    let base = sessioned(&rooted(&case), "s1");

    let passed = verb_at(&case, "preflight", &base, T, &[]);

    assert_eq!(passed.code, Some(0), "{passed:?}");
    assert_eq!(said_slots(&passed.stdout), None, "{passed:?}");
}

#[test]
fn with_no_count_file_a_preflight_and_its_run_take_no_slot() {
    let case = Case::new("with_no_count_file_a_preflight_and_its_run_take_no_slot");
    let root = root_of(&case);
    let base = sessioned(&rooted(&case), "s1");

    let preflight = verb_at(&case, "preflight", &base, T, &[]);
    let run = verb_at(&case, "run", &base, T + 1, &[]);

    assert_eq!(preflight.code, Some(0), "{preflight:?}");
    assert_eq!(run.code, Some(0), "{run:?}");
    assert!(!root.join("slots").exists(), "no slot folder is made: {preflight:?}");
}

#[test]
fn a_full_builder_refuses_a_second_session_until_the_first_run_ends() {
    let case = Case::new("a_full_builder_refuses_a_second_session_until_the_first_run_ends");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);

    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);
    let refused = verb_at(&case, "preflight", &sessioned(&base, "s2"), T + 1, &[]);
    let refused_slots = slots_line(&root, T + 1, Some(1), &[0]);
    let claim_while_held = claim(&root, 0);
    let run = verb_at(&case, "run", &sessioned(&base, "s1"), T + 2, &[]);
    let after_run = claim(&root, 0);
    let second = verb_at(&case, "preflight", &sessioned(&base, "s2"), T + 3, &[]);

    assert_eq!(first.code, Some(0), "{first:?}");
    let held = claim_while_held.expect("the first session holds slot 0");
    assert_eq!(held["kind"], json!("session"), "{held}");
    assert_eq!(held["session"], json!("s1"), "{held}");
    assert_eq!(refused.code, Some(75), "{refused:?}");
    assert_eq!(refused.stdout, format!("{}{refused_slots}\n", version_line(&case)), "{refused:?}");
    assert_eq!(
        refused.stderr,
        format!("{}\ngate: remote builder is full: 1 of 1 slots held\n", refused_line(&base, "full")),
        "{refused:?}"
    );
    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(after_run, None, "the run's end lets its slot go");
    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(claimed_by(&root, 0).as_deref(), Some("s2"));
}

#[test]
fn a_session_s_slot_is_free_once_its_lease_lapses() {
    let case = Case::new("a_session_s_slot_is_free_once_its_lease_lapses");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let lease = ["--test-box-drain-lease-ms", "500"];

    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &lease);
    let second = verb_at(&case, "preflight", &sessioned(&base, "s2"), T + 1, &lease);

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(second.code, Some(0), "s1's lease lapsed: {second:?}");
    assert_eq!(claimed_by(&root, 0).as_deref(), Some("s2"));
}

#[test]
fn a_run_whose_lapsed_slot_another_session_took_is_refused_full() {
    let case = Case::new("a_run_whose_lapsed_slot_another_session_took_is_refused_full");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let lease = ["--test-box-drain-lease-ms", "500"];

    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &lease);
    let second = verb_at(&case, "preflight", &sessioned(&base, "s2"), T + 1, &lease);
    let run = verb_at(&case, "run", &sessioned(&base, "s1"), T + 2, &[]);

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(second.code, Some(0), "s1's lease lapsed: {second:?}");
    assert_eq!(run.code, Some(75), "{run:?}");
    assert!(
        run.stderr.ends_with(&format!(
            "{}\ngate: remote builder is full: 1 of 1 slots held\n",
            refused_line(&base, "full")
        )),
        "{run:?}"
    );
    assert!(!run.stdout.contains("ran"), "the command never ran: {run:?}");
    assert_eq!(claimed_by(&root, 0).as_deref(), Some("s2"), "s2 keeps its slot");
}

#[test]
fn a_preflight_refused_full_leaves_no_work_tree_and_no_bare_repository() {
    let case = Case::new("a_preflight_refused_full_leaves_no_work_tree_and_no_bare_repository");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let cold = sessioned(&box_payload(&case, "k2", &[FAKE_TOOL, "out", "ran"]), "s2");

    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);
    let refused = verb_at(&case, "preflight", &cold, T + 1, &[]);

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(refused.code, Some(75), "{refused:?}");
    assert_eq!(
        refused.stdout,
        format!("{}{}\n", version_line(&case), slots_line(&root, T + 1, Some(1), &[0])),
        "{refused:?}"
    );
    assert!(!root.join("work").join("k2").exists(), "no work tree is made: {refused:?}");
    assert!(!root.join("k2.git").exists(), "no bare repository is made: {refused:?}");
    assert_eq!(claimed_by(&root, 0).as_deref(), Some("s1"), "s1 keeps its slot");
}

#[test]
fn a_preflight_that_fails_after_its_slot_take_leaves_no_claim() {
    let case = Case::new("a_preflight_that_fails_after_its_slot_take_leaves_no_claim");
    let root = root_of(&case);
    rooted(&case);
    counted(&root, 1);
    let broken = sessioned(&box_payload(&case, "k2", &[FAKE_TOOL, "out", "ran"]), "s1");
    // A file where the bare repository goes keeps `git init --bare` from making it, after the slot is taken.
    fs::write(root.join("k2.git"), "a file where the bare goes").expect("a file can be written where the bare goes");

    let failed = verb_at(&case, "preflight", &broken, T, &[]);

    assert!(failed.code.is_some_and(|code| code != 0 && code != 75), "{failed:?}");
    assert!(failed.stderr.contains("gate: remote git "), "the git step's line: {failed:?}");
    assert_eq!(claim(&root, 0), None, "the failed preflight's slot is let go: {failed:?}");
}

#[test]
fn a_preflight_that_makes_the_root_and_fails_with_no_count_file_says_no_slot_release() {
    let case = Case::new("a_preflight_that_makes_the_root_and_fails_with_no_count_file_says_no_slot_release");
    let fresh = sessioned(&box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]), "s1");
    // With no git on its PATH the preflight's first git step, the bare repository's init, cannot start.
    let empty = case.folder().join("empty");
    fs::create_dir_all(&empty).expect("the empty folder can be made");
    let mut call = box_call(&case, &["box", "preflight"], &payload(&fresh));
    call.env("PATH", &empty);

    let failed = call.finish_read();

    assert_eq!(failed.code, Some(1), "{failed:?}");
    assert!(failed.stderr.starts_with("gate: remote git init --bare failed: "), "{failed:?}");
    assert!(!failed.stderr.contains("slot release failed"), "no slot was taken to let go: {failed:?}");
}

#[test]
fn a_second_run_call_of_a_session_refused_busy_leaves_the_live_run_s_claim() {
    let case = Case::new("a_second_run_call_of_a_session_refused_busy_leaves_the_live_run_s_claim");
    let root = root_of(&case);
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut base = box_payload(&case, "k", &[FAKE_TOOL, "err", "started", "wait", &go_word]);
    snapshot(&case, &mut base, &[("a.txt", "a\n")]);
    counted(&root, 1);
    let live = sessioned(&base, "s1");
    let first = verb_at(&case, "preflight", &live, T, &[]);
    assert_eq!(first.code, Some(0), "{first:?}");
    let now = (T + 1).to_string();
    let running = box_call(
        &case,
        &["box", "--test-box-now", &now, "--test-box-drain-readable-only", "true", "run"],
        &payload(&live),
    )
    .start();
    running.wait_for_stderr("started");
    let held = claim(&root, 0);

    let again = renamed(&live, 1);
    let second = verb_at(&case, "run", &again, T + 2, &NO_LOCK_WAIT);
    let after = claim(&root, 0);
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(second.code, Some(75), "{second:?}");
    assert_eq!(
        second.stderr,
        format!("{}\ngate: remote work folder k is busy\n", refused_line(&again, "busy")),
        "{second:?}"
    );
    assert!(held.as_ref().is_some_and(|held| held["session"] == json!("s1")), "{held:?}");
    assert_eq!(after, held, "the live run's claim is still there");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
}

#[test]
fn a_session_s_second_preflight_takes_no_second_slot() {
    let case = Case::new("a_session_s_second_preflight_takes_no_second_slot");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 2);

    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);
    let again = verb_at(&case, "preflight", &sessioned(&base, "s1"), T + 1, &[]);
    let after_again = claim(&root, 1);
    let other = verb_at(&case, "preflight", &sessioned(&base, "s2"), T + 2, &[]);

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(after_again, None, "the second preflight takes no slot");
    assert_eq!(other.code, Some(0), "a second session finds slot 1 free: {other:?}");
    assert_eq!(claimed_by(&root, 0).as_deref(), Some("s1"));
    assert_eq!(claimed_by(&root, 1).as_deref(), Some("s2"));
}

#[test]
fn a_hold_runs_its_command_passes_its_output_through_and_exits_with_its_status() {
    let case = Case::new("a_hold_runs_its_command_passes_its_output_through_and_exits_with_its_status");
    let root = root_of(&case);
    rooted(&case);
    counted(&root, 1);

    let outcome = held(hold(
        &case,
        &root,
        T,
        &[],
        &OPTIONS,
        &[FAKE_TOOL, "out", "held", "err", "oops", "exit", "3"],
    ));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    assert_eq!(outcome.stdout, "held\n", "{outcome:?}");
    assert_eq!(outcome.stderr, "oops\n", "{outcome:?}");
    assert_eq!(claim(&root, 0), None, "the hold's claim goes with it");
    assert!(!root.join("slots").join("0.lock").exists(), "and its lock");
}

#[test]
fn a_hold_with_no_free_slot_exits_full_at_once() {
    let case = Case::new("a_hold_with_no_free_slot_exits_full_at_once");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);
    assert_eq!(first.code, Some(0), "{first:?}");

    let outcome = held(hold(&case, &root, T + 1, &[], &OPTIONS, &[FAKE_TOOL, "out", "never"]));

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran: {outcome:?}");
    assert_eq!(
        outcome.stderr, "gate-remote-refused: hold full\ngate: remote builder is full: 1 of 1 slots held\n",
        "{outcome:?}"
    );
}

#[test]
fn a_waiting_hold_takes_the_slot_when_the_session_s_run_ends() {
    let case = Case::new("a_waiting_hold_takes_the_slot_when_the_session_s_run_ends");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let poll = ["--test-box-hold-poll-ms", "50"];
    let first = verb_at(&case, "preflight", &sessioned(&base, "s1"), T, &[]);
    assert_eq!(first.code, Some(0), "{first:?}");
    let none = [&OPTIONS[..], &["--wait", "0"]].concat();
    let long = [&OPTIONS[..], &["--wait", "600"]].concat();

    let gave_up = held(hold(&case, &root, T + 1, &poll, &none, &[FAKE_TOOL, "out", "never"]));
    let (waiting, stdin) = start_with_stdin(hold(&case, &root, T + 1, &poll, &long, &[FAKE_TOOL, "out", "took"]));
    drop(stdin);
    waiting.wait_for_stderr("gate: waiting for a builder slot: 1 of 1 held\n");
    let run = verb_at(&case, "run", &sessioned(&base, "s1"), T + 2, &[]);
    let took = waiting.finish_read();

    assert_eq!(gave_up.code, Some(75), "{gave_up:?}");
    assert_eq!(
        gave_up.stderr, "gate-remote-refused: hold full\ngate: remote builder is full: 1 of 1 slots held\n",
        "a wait of 0 refuses at once, never waiting: {gave_up:?}"
    );
    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(took.code, Some(0), "{took:?}");
    assert_eq!(took.stdout, "took\n", "{took:?}");
}

#[test]
fn a_killed_hold_frees_its_slot_for_the_next_taker() {
    let case = Case::new("a_killed_hold_frees_its_slot_for_the_next_taker");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let (running, stdin) = start_with_stdin(hold(&case, &root, T, &[], &OPTIONS, &[FAKE_TOOL, "sleep", UNTIL_KILLED]));
    drop(stdin);
    wait_until("the hold claims slot 0", || {
        claim(&root, 0).is_some_and(|claim| claim["kind"] == json!("hold"))
    });
    let holding = claim(&root, 0).expect("the hold's claim");

    let killed = running.kill();
    let next = verb_at(&case, "preflight", &sessioned(&base, "s1"), T + 1, &[]);

    assert_eq!(holding["holder"], json!(HOLDER), "{holding}");
    assert_eq!(holding["ceiling"], json!(600), "{holding}");
    assert!(killed.code != Some(0), "{killed:?}");
    assert_eq!(next.code, Some(0), "the killed hold's slot is free: {next:?}");
    assert_eq!(claimed_by(&root, 0).as_deref(), Some("s1"));
}

#[test]
fn a_hold_past_its_ceiling_exits_124_and_ends_its_command() {
    let case = Case::new("a_hold_past_its_ceiling_exits_124_and_ends_its_command");
    let root = root_of(&case);
    rooted(&case);
    counted(&root, 1);
    let pid_file = case.folder().join("pid");
    let pid_path = shown(&pid_file);

    let outcome = held(hold(
        &case,
        &root,
        T,
        &[],
        &["--holder", HOLDER, "--ceiling", "1"],
        &[FAKE_TOOL, "pid-to", &pid_path, "sleep", UNTIL_KILLED],
    ));

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(outcome.stderr.ends_with("gate: hold ended at its ceiling of 1 s\n"), "{outcome:?}");
    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("the command wrote its pid")
        .trim()
        .parse()
        .expect("a pid");
    assert!(
        !Win32ProcessTable
            .snapshot()
            .iter()
            .any(|process| process.pid == pid && process.name.contains("fake-tool")),
        "the command was ended"
    );
    assert_eq!(claim(&root, 0), None, "the slot is let go");
}

#[test]
fn a_holder_with_a_control_character_is_a_usage_error() {
    let case = Case::new("a_holder_with_a_control_character_is_a_usage_error");
    let root = root_of(&case);
    rooted(&case);
    counted(&root, 1);

    let outcome = held(hold(
        &case,
        &root,
        T,
        &[],
        &["--holder", "ci\u{1b}[2J", "--ceiling", "60"],
        &[FAKE_TOOL, "out", "never"],
    ));

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(
        outcome.stderr, "gate box: the holder 'ci\\u{1b}[2J' holds a control character\n",
        "{outcome:?}"
    );
    assert!(!root.join("slots").exists(), "no slot is taken");
}

#[test]
fn a_hold_on_a_builder_with_no_count_file_exits_2_with_its_line() {
    let case = Case::new("a_hold_on_a_builder_with_no_count_file_exits_2_with_its_line");
    let root = root_of(&case);
    rooted(&case);

    let outcome = held(hold(&case, &root, T, &[], &OPTIONS, &[FAKE_TOOL, "out", "never"]));

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, "gate box: this builder has no slot count; run gate push\n", "{outcome:?}");
}

/// `payload` naming the critical drain session `id` of the repository `bench`.
pub(super) fn critical(payload: &Value, id: &str) -> Value {
    let mut critical = sessioned(payload, id);
    critical["Critical"] = json!(true);
    critical["Repo"] = json!("bench");
    critical
}

/// `payload` naming the ordinary drain session `id` of the repository `repo1`.
fn ordinary(payload: &Value, id: &str) -> Value {
    let mut ordinary = sessioned(payload, id);
    ordinary["Repo"] = json!("repo1");
    ordinary
}

/// The Unix second `second` as a claim says it.
fn utc(second: u64) -> String {
    Timestamp::from_second(i64::try_from(second).expect("a second"))
        .expect("a time")
        .to_string()
}

/// A passed preflight of `payload` at `now`.
pub(super) fn preflight_passes(case: &Case, payload: &Value, now: u64) {
    let passed = verb_at(case, "preflight", payload, now, &[]);
    assert_eq!(passed.code, Some(0), "{passed:?}");
}

/// Asserts `outcome` is the refused preflight of `payload` at `now`: the version line and the box slots line of the
/// claims of `slots` with the count `count`, then the tag `word` and `line`.
fn refused_preflight(case: &Case, outcome: &Outcome, payload: &Value, (word, line): (&str, &str), said: &str) {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}{said}\n", version_line(case)), "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{}\n{line}\n", refused_line(payload, word)), "{outcome:?}");
}

/// The line a refusal says of the critical claim `bench` made at `T` and naming no command.
fn held_line() -> String {
    format!("gate: remote builder is held for a measuring run of bench since {}", utc(T))
}

/// Sets when the critical claim under `root` got the builder to the Unix second `second`.
pub(super) fn set_admitted(root: &Path, second: u64) {
    let mut held = claim(root, 64).expect("the critical claim");
    held["admitted"] = json!(utc(second));
    fs::write(root.join("slots").join("64.json"), held.to_string()).expect("the claim can be written");
}

#[test]
fn a_critical_preflight_on_an_idle_builder_gets_it_and_its_run_lets_it_go() {
    let case = Case::new("a_critical_preflight_on_an_idle_builder_gets_it_and_its_run_lets_it_go");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);

    preflight_passes(&case, &critical(&base, "c1"), T);
    let held = claim(&root, 64).expect("the critical claim");
    let run = verb_at(&case, "run", &critical(&base, "c1"), T + 1, &[]);

    assert_eq!(held["critical"], json!(true), "{held}");
    assert_eq!(held["admitted"], json!(utc(T)), "{held}");
    assert_eq!(claim(&root, 0), None, "it takes no numbered slot");
    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(run.stdout, "ran\n", "{run:?}");
    assert_eq!(claim(&root, 64), None, "the run's end lets the builder go");
}

#[test]
fn a_critical_preflight_with_work_going_is_refused_going_and_keeps_its_claim_until_it_gets_the_builder() {
    let case = Case::new("a_critical_preflight_with_work_going_is_refused_going_and_keeps_its_claim");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 2);
    preflight_passes(&case, &ordinary(&base, "s1"), T);

    let going = verb_at(&case, "preflight", &critical(&base, "c1"), T, &[]);
    let said = slots_line(&root, T, Some(2), &[0, 64]);
    let waiting = claim(&root, 64).expect("the refused preflight's claim stays");
    let second = verb_at(&case, "preflight", &ordinary(&base, "s2"), T + 1, &[]);
    let said_second = slots_line(&root, T + 1, Some(2), &[0, 64]);
    let own = verb_at(&case, "preflight", &ordinary(&base, "s1"), T + 2, &[]);
    let run = verb_at(&case, "run", &ordinary(&base, "s1"), T + 3, &[]);
    let after_run = claim(&root, 64);
    let got = verb_at(&case, "preflight", &critical(&base, "c1"), T + 4, &[]);

    refused_preflight(
        &case,
        &going,
        &base,
        ("going", "gate: waiting for the builder to empty: 1 still going: repo1"),
        &said,
    );
    assert_eq!(waiting["critical"], json!(true), "{waiting}");
    assert!(waiting.get("admitted").is_none(), "it has not got the builder: {waiting}");
    refused_preflight(&case, &second, &base, ("critical", &held_line()), &said_second);
    assert_eq!(own.code, Some(0), "a session with a live claim passes: {own:?}");
    assert_eq!(run.code, Some(0), "and runs: {run:?}");
    assert_eq!(after_run, Some(waiting), "neither changes the critical claim");
    assert_eq!(got.code, Some(0), "{got:?}");
    assert_eq!(claim(&root, 64).expect("the critical claim")["admitted"], json!(utc(T + 4)));
}

#[test]
fn the_going_line_names_the_command_of_a_session_s_record_when_its_claim_has_none() {
    let case = Case::new("the_going_line_names_the_command_of_a_session_s_record_when_its_claim_has_none");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 2);
    preflight_passes(&case, &ordinary(&base, "s1"), T);
    let run = verb_at(&case, "run", &ordinary(&base, "s1"), T + 1, &[]);
    assert_eq!(run.code, Some(0), "{run:?}");
    preflight_passes(&case, &ordinary(&base, "s1"), T + 2);
    let held = claim(&root, 0).expect("the ordinary claim");

    let going = verb_at(&case, "preflight", &critical(&base, "c1"), T + 3, &[]);

    assert_eq!(held["command"], json!(""), "a preflight's claim names no command: {held}");
    let record = fs::read_to_string(root.join("drain").join("sessions").join("s1")).expect("the session's record");
    let record: Value = serde_json::from_str(&record).expect("a record is JSON");
    let command = gate_wire::escaped(record["Command"].as_str().expect("the record's command"));
    assert!(!command.is_empty(), "the run call recorded its command: {record}");
    let line = format!("gate: waiting for the builder to empty: 1 still going: repo1: {command}");
    let said = slots_line(&root, T + 3, Some(2), &[0, 64]);
    refused_preflight(&case, &going, &base, ("going", &line), &said);
    assert_eq!(claim(&root, 0), Some(held), "the claim is only read");
}

#[test]
fn a_critical_session_s_second_preflight_keeps_its_first_stamp() {
    let case = Case::new("a_critical_session_s_second_preflight_keeps_its_first_stamp");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);

    preflight_passes(&case, &critical(&base, "c1"), T);
    preflight_passes(&case, &critical(&base, "c1"), T + 9);

    assert_eq!(claim(&root, 64).expect("the critical claim")["admitted"], json!(utc(T)));
}

#[test]
fn a_critical_preflight_behind_another_s_claim_is_refused_critical_and_writes_none() {
    let case = Case::new("a_critical_preflight_behind_another_s_claim_is_refused_critical_and_writes_none");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    preflight_passes(&case, &critical(&base, "c1"), T);
    let held = claim(&root, 64);

    let refused = verb_at(&case, "preflight", &critical(&base, "c2"), T + 1, &[]);

    let said = slots_line(&root, T + 1, Some(1), &[64]);
    refused_preflight(&case, &refused, &base, ("critical", &held_line()), &said);
    assert_eq!(claim(&root, 64), held);
}

#[test]
fn a_critical_preflight_on_a_builder_with_no_count_is_refused_uncounted_and_changes_nothing() {
    let case = Case::new("a_critical_preflight_on_a_builder_with_no_count_is_refused_uncounted_and_changes_nothing");
    let root = root_of(&case);
    let base = rooted(&case);

    let bare = verb_at(&case, "preflight", &critical(&base, "c1"), T, &[]);
    let made = root.join("slots").exists();
    counted(&root, 1);
    preflight_passes(&case, &critical(&base, "c1"), T + 1);
    let held = claim(&root, 64);
    fs::remove_file(root.join("slots.json")).expect("the count file can be removed");
    let own = verb_at(&case, "preflight", &critical(&base, "c1"), T + 2, &[]);
    let ordinary = verb_at(&case, "preflight", &ordinary(&base, "s1"), T + 3, &[]);

    assert_eq!(bare.code, Some(75), "{bare:?}");
    assert_eq!(bare.stdout, version_line(&case), "a root without slots says no slots line: {bare:?}");
    let uncounted = "gate: a critical run needs the builder's slot count; run gate push";
    assert_eq!(bare.stderr, format!("{}\n{uncounted}\n", refused_line(&base, "uncounted")), "{bare:?}");
    assert!(!made, "no slots folder is made");
    assert!(own.stderr.contains(&refused_line(&base, "uncounted")), "{own:?}");
    assert_eq!(ordinary.code, Some(75), "no count admits nobody beside a critical claim: {ordinary:?}");
    assert!(ordinary.stderr.contains(&refused_line(&base, "critical")), "{ordinary:?}");
    assert_eq!(claim(&root, 64), held, "the claim is as it was");
}

#[test]
fn a_critical_run_call_whose_claim_lapsed_gets_the_builder_anew() {
    let case = Case::new("a_critical_run_call_whose_claim_lapsed_gets_the_builder_anew");
    let root = root_of(&case);
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut base = box_payload(&case, "k", &[FAKE_TOOL, "err", "started", "wait", &go_word]);
    snapshot(&case, &mut base, &[("a.txt", "a\n")]);
    counted(&root, 1);
    let now = (T + 9).to_string();

    let words = ["box", "--test-box-now", &now, "--test-box-drain-readable-only", "true", "run"];
    let running = box_call(&case, &words, &payload(&critical(&base, "c1"))).start();
    running.wait_for_stderr("started");
    let held = claim(&root, 64).expect("the run takes the critical claim");
    let again = renamed(&critical(&base, "c1"), 1);
    let busy = verb_at(&case, "run", &again, T + 10, &NO_LOCK_WAIT);
    let after_busy = claim(&root, 64);
    let_go(&go);
    let ran = running.finish_read();

    assert_eq!(held["admitted"], json!(utc(T + 9)), "{held}");
    assert!(
        held["command"].as_str().is_some_and(|command| command.contains("started")),
        "a run call names its command: {held}"
    );
    assert_eq!(busy.code, Some(75), "{busy:?}");
    assert!(busy.stderr.contains(&refused_line(&again, "busy")), "{busy:?}");
    assert_eq!(after_busy, Some(held), "a call refused busy leaves the live run's claim");
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(claim(&root, 64), None, "the run's end lets the builder go");
}

#[test]
fn a_critical_run_call_with_work_going_is_refused_going() {
    let case = Case::new("a_critical_run_call_with_work_going_is_refused_going");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 2);
    preflight_passes(&case, &ordinary(&base, "s1"), T);

    let refused = verb_at(&case, "run", &critical(&base, "c1"), T + 1, &[]);

    assert_eq!(refused.code, Some(75), "{refused:?}");
    assert!(
        refused.stderr.ends_with(&format!(
            "{}\ngate: waiting for the builder to empty: 1 still going: repo1\n",
            refused_line(&base, "going")
        )),
        "{refused:?}"
    );
    assert_eq!(refused.stdout, "", "the command never ran: {refused:?}");
    let held = claim(&root, 64).expect("its claim stays");
    assert!(held.get("admitted").is_none(), "{held}");
}

#[test]
fn an_ordinary_run_whose_claim_lapsed_is_refused_critical() {
    let case = Case::new("an_ordinary_run_whose_claim_lapsed_is_refused_critical");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let lease = ["--test-box-drain-lease-ms", "500"];
    preflight_passes(&case, &ordinary(&base, "s1"), T - 1);
    let first = verb_at(&case, "preflight", &critical(&base, "c1"), T, &lease);
    assert_eq!(first.code, Some(0), "s1's lease lapsed: {first:?}");
    let held = claim(&root, 64);

    let run = verb_at(&case, "run", &ordinary(&base, "s1"), T + 1, &[]);

    assert_eq!(run.code, Some(75), "{run:?}");
    assert!(
        run.stderr.ends_with(&format!("{}\n{}\n", refused_line(&base, "critical"), held_line())),
        "{run:?}"
    );
    assert_eq!(run.stdout, "", "the command never ran: {run:?}");
    assert_eq!(claim(&root, 64), held);
    assert_eq!(claim(&root, 0), None, "it takes no slot");
}

#[test]
fn a_hold_waits_behind_a_critical_claim_and_exits_75_at_its_wait_s_end() {
    let case = Case::new("a_hold_waits_behind_a_critical_claim_and_exits_75_at_its_wait_s_end");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 4);
    preflight_passes(&case, &critical(&base, "c1"), T);
    let poll = ["--test-box-hold-poll-ms", "50"];
    let long = [&OPTIONS[..], &["--wait", "600"]].concat();

    let gave_up = held(hold(&case, &root, T + 1, &poll, &OPTIONS, &[FAKE_TOOL, "out", "never"]));
    let (waiting, stdin) = start_with_stdin(hold(&case, &root, T + 1, &poll, &long, &[FAKE_TOOL, "out", "took"]));
    drop(stdin);
    waiting.wait_for_stderr("gate: waiting for a builder slot: held for a measuring run of bench\n");
    let run = verb_at(&case, "run", &critical(&base, "c1"), T + 2, &[]);
    let took = waiting.finish_read();

    assert_eq!(gave_up.code, Some(75), "{gave_up:?}");
    assert_eq!(
        gave_up.stderr,
        format!("gate-remote-refused: hold full\n{}\n", held_line()),
        "{gave_up:?}"
    );
    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(took.code, Some(0), "{took:?}");
    assert_eq!(took.stdout, "took\n", "{took:?}");
}

/// `gate box desktop-hold` on the desktop lock of `case` alone, its `--root` the work folder under `root`, at the
/// Unix second `now` and waiting up to `wait` seconds; not started.
fn desktop_hold(case: &Case, root: &Path, now: u64, wait: &str) -> Command {
    let (unique, now, work) = (desktop_unique(case), now.to_string(), shown(&root.join("work")));
    let words = [
        "box",
        "--test-box-desktop-mutex",
        &unique,
        "--test-box-now",
        &now,
        "--test-box-drain-readable-only",
        "true",
        "--test-box-hold-poll-ms",
        "50",
        "desktop-hold",
        "--root",
        &work,
        "--holder",
        "an agent",
        "--ceiling",
        "600",
        "--wait",
        wait,
    ];
    bare_box_command(case, &words)
}

/// The desktop markers under `root`.
fn desktop_markers(root: &Path) -> Vec<String> {
    fs::read_dir(root.join("slots")).map_or_default(|entries| {
        entries
            .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("desktop-"))
            .collect()
    })
}

/// What a desktop hold says once it holds the desktop.
const DESKTOP_HELD: &str = "gate: holding the builder's desktop as an agent";

#[test]
fn a_desktop_hold_keeps_a_marker_that_refuses_a_critical_preflight_going() {
    let case = Case::new("a_desktop_hold_keeps_a_marker_that_refuses_a_critical_preflight_going");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);

    let (holding, input) = start_with_stdin(desktop_hold(&case, &root, T, "0"));
    holding.wait_for_stdout(DESKTOP_HELD);
    let markers = desktop_markers(&root);
    let refused = verb_at(&case, "preflight", &critical(&base, "c1"), T + 1, &[]);
    let claimed = claim(&root, 64);
    let said = slots_line(&root, T + 1, Some(1), &[]);
    preflight_passes(&case, &ordinary(&base, "s1"), T + 2);
    drop(input);
    let released = holding.finish_read();

    assert_eq!(markers.len(), 1, "{markers:?}");
    refused_preflight(
        &case,
        &refused,
        &base,
        (
            "going",
            "gate: waiting for the builder to empty: 1 still going: the desktop, held by an agent",
        ),
        &said,
    );
    assert_eq!(claimed, None, "it bars nobody while it waits for the desktop");
    assert_eq!(released.code, Some(0), "{released:?}");
    assert_eq!(desktop_markers(&root), Vec::<String>::new(), "the marker goes with its hold");
}

#[test]
fn a_dead_desktop_marker_is_removed_and_holds_nothing_back() {
    let case = Case::new("a_dead_desktop_marker_is_removed_and_holds_nothing_back");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    preflight_passes(&case, &ordinary(&base, "s1"), T);
    let run = verb_at(&case, "run", &ordinary(&base, "s1"), T + 1, &[]);
    assert_eq!(run.code, Some(0), "{run:?}");
    fs::write(root.join("slots").join("desktop-7.lock"), "").expect("the marker can be written");

    preflight_passes(&case, &critical(&base, "c1"), T + 2);

    assert_eq!(desktop_markers(&root), Vec::<String>::new());
}

#[test]
fn a_desktop_hold_waits_behind_a_critical_claim_and_exits_75_at_its_wait_s_end() {
    let case = Case::new("a_desktop_hold_waits_behind_a_critical_claim_and_exits_75_at_its_wait_s_end");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    preflight_passes(&case, &critical(&base, "c1"), T);
    let behind = "gate: desktop hold: waiting for a measuring run of bench to end\n";

    let (at_once, open) = start_with_stdin(desktop_hold(&case, &root, T + 1, "0"));
    let gave_up = at_once.finish_read();
    drop(open);
    let (ending, ended_input) = start_with_stdin(desktop_hold(&case, &root, T + 1, "600"));
    ending.wait_for_stderr(behind);
    drop(ended_input);
    let ended = ending.finish_read();
    let (waiting, input) = start_with_stdin(desktop_hold(&case, &root, T + 1, "600"));
    waiting.wait_for_stderr(behind);
    let markers = desktop_markers(&root);
    let run = verb_at(&case, "run", &critical(&base, "c1"), T + 2, &[]);
    waiting.wait_for_stdout(DESKTOP_HELD);
    drop(input);
    let took = waiting.finish_read();

    assert_eq!(gave_up.code, Some(75), "{gave_up:?}");
    assert_eq!(
        gave_up.stderr, "gate: desktop hold: the builder's desktop stayed busy for 0 s\n",
        "{gave_up:?}"
    );
    assert_eq!(ended.code, Some(0), "{ended:?}");
    assert!(
        ended.stderr.ends_with("gate: desktop hold ended before it held the desktop\n"),
        "{ended:?}"
    );
    assert_eq!(markers, Vec::<String>::new(), "a hold that waits has no marker");
    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(took.code, Some(0), "{took:?}");
}

#[test]
fn a_desktop_hold_on_a_builder_without_slots_takes_no_marker() {
    let case = Case::new("a_desktop_hold_on_a_builder_without_slots_takes_no_marker");
    let root = root_of(&case);
    rooted(&case);

    let (holding, input) = start_with_stdin(desktop_hold(&case, &root, T, "0"));
    holding.wait_for_stdout(DESKTOP_HELD);
    let made = root.join("slots").exists();
    drop(input);
    let released = holding.finish_read();

    assert!(!made, "no slots folder is made");
    assert_eq!(released.code, Some(0), "{released:?}");
}

#[test]
fn a_critical_claim_past_660_s_is_removed_whatever_its_session() {
    let case = Case::new("a_critical_claim_past_660_s_is_removed_whatever_its_session");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    preflight_passes(&case, &critical(&base, "c1"), T);
    set_admitted(&root, T + 10 - 660);
    let at_660 = verb_at(&case, "preflight", &ordinary(&base, "s1"), T + 10, &[]);
    let kept = claim(&root, 64);

    let past = verb_at(&case, "preflight", &ordinary(&base, "s1"), T + 11, &[]);

    assert_eq!(at_660.code, Some(75), "{at_660:?}");
    assert!(kept.is_some(), "at 660 s it stands");
    assert_eq!(past.code, Some(0), "{past:?}");
    assert_eq!(claim(&root, 64), None);
    assert_eq!(claimed_by(&root, 0).as_deref(), Some("s1"));
}

#[test]
fn a_critical_preflight_that_fails_after_it_got_the_builder_lets_it_go() {
    let case = Case::new("a_critical_preflight_that_fails_after_it_got_the_builder_lets_it_go");
    let root = root_of(&case);
    rooted(&case);
    counted(&root, 1);
    let broken = critical(&box_payload(&case, "k2", &[FAKE_TOOL, "out", "ran"]), "c1");
    fs::write(root.join("k2.git"), "a file where the bare goes").expect("a file can be written where the bare goes");

    let failed = verb_at(&case, "preflight", &broken, T, &[]);

    assert!(failed.code.is_some_and(|code| code != 0 && code != 75), "{failed:?}");
    assert!(failed.stderr.contains("gate: remote git "), "the git step's line: {failed:?}");
    assert_eq!(claim(&root, 64), None, "{failed:?}");
}

#[test]
fn a_critical_preflight_on_a_full_disk_starts_no_prune() {
    let case = Case::new("a_critical_preflight_on_a_full_disk_starts_no_prune");
    let root = root_of(&case);
    let base = rooted(&case);
    counted(&root, 1);
    let record = case.folder().join("prune-start.record");
    let start = format!("record:{}", shown(&record));
    let seams = ["--test-box-space", "1000:1000000000000", "--test-box-prune-start", &start];

    let passed = verb_at(&case, "preflight", &critical(&base, "c1"), T, &seams);

    assert_eq!(passed.code, Some(0), "{passed:?}");
    assert!(passed.stdout.contains("gate: remote free 1000 1000000000000\n"), "{passed:?}");
    assert!(!passed.stdout.contains("gate: remote prune"), "{passed:?}");
    assert!(!record.exists(), "no prune is started");
}

#[test]
fn a_critical_that_is_not_a_bool_is_a_usage_error() {
    let case = Case::new("a_critical_that_is_not_a_bool_is_a_usage_error");
    let base = rooted(&case);
    let mut wrong = sessioned(&base, "c1");
    wrong["Critical"] = json!("yes");

    for verb in ["preflight", "run"] {
        let refused = verb_at(&case, verb, &wrong, T, &[]);

        assert_eq!(refused.code, Some(2), "{verb}: {refused:?}");
        assert!(
            refused.stderr.ends_with("gate: box payload Critical is not true or false\n"),
            "{verb}: {refused:?}"
        );
    }
}

/// The kill tag of the run of `payload` its box ended at a ceiling.
pub(super) fn timed_out_tag(payload: &Value) -> String {
    format!("gate-remote-killed: {} timed-out\n", payload["Nonce"].as_str().expect("a nonce"))
}

/// A command that never ends by itself, its snapshot made and its root counted, held by the critical session `c1`.
fn endless(case: &Case) -> Value {
    let mut base = box_payload(case, "k", &[FAKE_TOOL, "err", "started", "sleep", UNTIL_KILLED]);
    snapshot(case, &mut base, &[("a.txt", "a\n")]);
    counted(&root_of(case), 1);
    let measured = critical(&base, "c1");
    preflight_passes(case, &measured, T);
    measured
}

#[test]
fn a_critical_run_with_no_timeout_is_ended_at_the_hold_s_limit_and_lets_the_builder_go() {
    let case = Case::new("a_critical_run_with_no_timeout_is_ended_at_the_hold_s_limit_and_lets_the_builder_go");
    let root = root_of(&case);
    let measured = endless(&case);

    // The box's clock stands still, so the limit counts from the command's start however long the checkout took.
    let ended = verb_at(&case, "run", &measured, T, &["--test-box-critical-limit-ms", "300"]);

    assert_eq!(ended.code, Some(124), "{ended:?}");
    assert_in_order(
        &ended.stderr,
        &[
            &started_line(&measured),
            "gate: a critical run may hold a builder for 600 s; ended\n",
            "gate: TIMED OUT",
            " after 1 s (wall ",
            &timed_out_tag(&measured),
        ],
    );
    assert_eq!(claim(&root, 64), None, "the claim goes as the box run ends");
}

#[test]
fn a_critical_run_s_timeout_counts_wall_time_on_a_busy_builder() {
    let case = Case::new("a_critical_run_s_timeout_counts_wall_time_on_a_busy_builder");
    let mut measured = endless(&case);
    measured["Timeout"] = json!(1);

    // With 1% of the machine free the load-adjusted clock never gets there: only the backstop would end it.
    let ended = verb_at(
        &case,
        "run",
        &measured,
        T,
        &["--test-box-sample-ms", "20", "--test-box-free-percent", "1"],
    );

    assert_eq!(ended.code, Some(124), "{ended:?}");
    assert!(ended.stderr.contains(&timed_out_tag(&measured)), "a ceiling kill, no backstop: {ended:?}");
    assert!(
        ended.stderr.contains(" after 1 s (wall "),
        "its line says no load-adjusted time: {ended:?}"
    );
    assert!(!ended.stderr.contains("may hold a builder"), "its own timeout ended it: {ended:?}");
}

#[test]
fn a_critical_run_whose_limit_passed_before_its_command_starts_nothing_and_fails() {
    let case = Case::new("a_critical_run_whose_limit_passed_before_its_command_starts_nothing_and_fails");
    let root = root_of(&case);
    let measured = endless(&case);
    set_admitted(&root, T - 600);

    let failed = verb_at(&case, "run", &measured, T, &[]);

    assert_eq!(failed.code, Some(1), "{failed:?}");
    assert!(
        failed
            .stderr
            .contains("gate: a critical run may hold a builder for 600 s; they passed before the command started\n"),
        "{failed:?}"
    );
    assert!(!failed.stderr.lines().any(|line| line == "started"), "the command never ran: {failed:?}");
    assert!(!failed.stderr.contains(&started_line(&measured)), "and no marker says it did: {failed:?}");
    assert_eq!(claim(&root, 64), None, "the builder is let go");
}
