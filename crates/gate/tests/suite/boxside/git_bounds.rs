//! The bounds on the box's git steps: a step that does not answer is ended at its limit or when the client goes.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::calls::{
    Folders, QUIET_HEARTBEAT_MS, ReadBack, Unread, bare_box_call, box_call, ended_while_unread, ended_within, first_flooded, gate_box, passed,
    path_for_run, path_with_git, payload, unflooded,
};
use super::fixtures::{ARMED_LIMIT_MS, PARKED_GIT_GUARD, field, pair_payload, pair_snapshot, renamed, run_box, snapshot, wait_until_gone};
use super::stubs::{
    Does, PNPM_LOCKFILE, PNPM_LOCKFILE_PATH, assert_gone_before_the_command, parked_pid, path_for_pnpm, pnpm_calls, run_box_gone_while_parked,
    run_box_parked, run_with_git_doing, stub_git_on, stub_pnpm,
};
use crate::support::{Case, FAKE_TOOL, box_payload, shown, wait_until_closed};

/// The preflight's first git step, the bare repository's `init`, never answers: it is ended with its tree at the bound
/// `--test-box-git-limit` sets for it, armed by the pid file the stub's child writes, and the preflight fails with
/// status 1 and the bound line naming the step. Only the bound ends the step, so no load changes what the preflight
/// says.
#[test]
fn preflight_ends_a_git_step_that_does_not_answer_within_its_limit() {
    let case = Case::new("preflight_git_bound");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "init", &parked);
    let limit = format!("git init --bare:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);
    let words = [
        "box",
        "--test-box-git-limit",
        limit.as_str(),
        "--test-box-git-armed-by",
        armed.as_str(),
        "preflight",
    ];
    let mut call = box_call(&case, &words, &folders.payload());
    call.env("PATH", path_with_git(&[stub]));

    let outcome = call.start().finish_read();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = format!(
        "gate: remote git init --bare failed: git did not answer within {} s",
        ARMED_LIMIT_MS / 1000
    );
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    wait_until_gone(parked_pid_ended(&parked));
}

/// The preflight's only git step, the bare repository's `init`, is a write of the shared bare repository: a parked one
/// runs on past a gone client to its bound, which is armed by the pid file the stub's child writes, and the preflight
/// then exits 255 as a lost connection does, ending the parked tree with it.
#[test]
fn preflight_ends_a_parked_git_step_when_the_client_goes() {
    let case = Case::new("preflight_git_gone");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "init", &parked);
    let limit = format!("git init --bare:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);
    let words = [
        "box",
        "--test-box-git-limit",
        limit.as_str(),
        "--test-box-git-armed-by",
        armed.as_str(),
        "preflight",
    ];
    let mut call = box_call(&case, &words, &folders.payload());
    call.env("PATH", path_with_git(std::slice::from_ref(&stub)));
    let (running, stderr) = call.start_with_closable_stderr();
    let pid = parked_pid(&running, &stub, &parked);

    stderr.close();
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    wait_until_gone(pid);
}

/// A bare repository an `init` cut short left without its `HEAD` is initialised by the next preflight, which says it
/// created it, rather than taken as made.
#[test]
fn preflight_initialises_a_bare_repository_left_without_its_head() {
    let case = Case::new("preflight_half_made_bare");
    let folders = Folders::new(&case);
    fs::create_dir_all(Path::new(&folders.bare).join("objects")).expect("a half-made bare repository can be made");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    let printed = passed(&outcome);
    assert!(
        Path::new(&folders.bare).join("HEAD").is_file(),
        "the bare repository has its HEAD: {outcome:?}"
    );
    let created = format!("gate: remote created {}", folders.bare);
    assert!(printed.contains(&created.as_str()), "{created}: {outcome:?}");
}

/// A run's `config --get` of an existing tree's origin that does not answer fails at its bound with its own line, and
/// is never read as a tree with no origin: no `remote add` follows it.
#[test]
fn box_run_a_config_read_at_its_bound_fails_with_its_own_line() {
    let case = Case::new("run_config_bound");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the pair out");
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "--get", &parked);
    let limit = format!("git config for app:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);
    let again = renamed(&payload, 1);
    let outcome = run_box_parked(
        &case,
        &again,
        &path_for_run(&[stub]),
        &["--test-box-git-limit", &limit, "--test-box-git-armed-by", &armed],
    );

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = "gate: remote git config failed for app: git did not answer within 2 s";
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    assert!(!outcome.stderr.contains("remote add"), "no remote add follows: {outcome:?}");
    wait_until_gone(parked_pid_ended(&parked));
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The client closes the box's stderr while a second pair run's `config --get` of a tree's origin parks: the box exits
/// 255, never reading the gone client as a tree with no origin, which a `remote add` would then fail on with its own
/// status.
#[test]
fn box_run_ends_a_parked_config_read_when_the_client_goes() {
    let case = Case::new("run_config_gone");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the pair out");
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "--get", &parked);
    let again = renamed(&payload, 1);
    let mut call = box_call(&case, &["box", "run"], &self::payload(&again));
    call.env("PATH", path_with_git(std::slice::from_ref(&stub)));
    let (running, stderr) = call.start_with_closable_stderr();
    let pid = parked_pid(&running, &stub, &parked);

    stderr.close();
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The pid of the fake-tool a [`stub_git_on`] stub parked on, read once the box call has ended: the file is there, the
/// step's bound having been armed by it.
fn parked_pid_ended(parked: &Path) -> u32 {
    fs::read_to_string(parked)
        .expect("the parked pid file was written before the bound it armed")
        .trim()
        .parse()
        .expect("the parked pid file holds a pid")
}

/// The payload of a run of one file, its snapshot pushed, and a `PATH` whose git parks on the run's `checkout`
/// ([`stub_git_on`]), the pid of the parked step written to the case's `parked` file.
fn parking_checkout(case: &Case) -> (Value, OsString, PathBuf) {
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(case, &[("checkout", Does::Park(&parked))]);
    (payload, path, parked)
}

/// The run's checkout never answers: it is ended at the bound `--test-box-git-limit` sets for it, and the run fails
/// with status 1 and the bound line naming the step, before its command. Only the bound ends the step, and every other
/// step keeps its own bound, so no load changes what the run says.
#[test]
fn box_run_ends_a_git_step_that_does_not_answer_within_its_limit() {
    let case = Case::new("box_run_git_bound");
    let (payload, path, _parked) = parking_checkout(&case);

    let outcome = run_box_parked(&case, &payload, &path, &["--test-box-git-limit", "checkout:2000"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = "gate: remote checkout failed: git did not answer within 2 s";
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A git step the bound ends is ended with everything it started: the parked stub's own child, fake-tool, is gone once
/// the run ends, as git for Windows' launcher would leave its inner git otherwise. The bound is armed by the child's
/// own pid file, so it starts only once the child has written it, and no load can end the step before that.
#[test]
fn box_run_ends_the_git_tree_of_a_step_it_bounded() {
    let case = Case::new("box_run_git_bound_tree");
    let (payload, path, parked) = parking_checkout(&case);
    let limit = format!("checkout:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);

    let outcome = run_box_parked(
        &case,
        &payload,
        &path,
        &["--test-box-git-limit", &limit, "--test-box-git-armed-by", &armed],
    );

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    wait_until_gone(parked_pid_ended(&parked));
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A git step the bound ends names, before it ends them, the processes its job still ran: the parked stub's own child,
/// fake-tool, is named with its pid, so a hung step says which process hung. The bound is armed by the child's pid
/// file, as in [`box_run_ends_the_git_tree_of_a_step_it_bounded`], so no load can end the step before the child runs.
#[test]
fn box_run_names_the_processes_a_bounded_git_step_still_ran() {
    let case = Case::new("box_run_git_bound_named");
    let (payload, path, parked) = parking_checkout(&case);
    let limit = format!("checkout:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);

    let outcome = run_box_parked(
        &case,
        &payload,
        &path,
        &["--test-box-git-limit", &limit, "--test-box-git-armed-by", &armed],
    );

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let pid = parked_pid_ended(&parked);
    let named = format!("gate: remote git checkout still ran at its bound: fake-tool.exe pid {pid}, ");
    assert!(outcome.stderr.lines().any(|line| line.starts_with(&named)), "{named}: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// Asserts that a box run with `seams` before its verb, its stderr unread while its checkout floods it, has the checkout
/// ended at its bound, and says what it still ran and then the step's failure once the output moves again.
fn assert_bound_ends_a_flooding_checkout(name: &str, seams: &[&str]) {
    let (outcome, pid) = first_flooded(|| {
        let case = Case::new(name);
        let flooding = case.folder().join("flooding");
        let (payload, path) = run_with_git_doing(&case, &[("checkout", Does::Flood(&flooding))]);
        let limit = format!("checkout:{ARMED_LIMIT_MS}");
        let armed = shown(&flooding);
        let mut words = vec!["box", "--test-box-git-limit", &limit, "--test-box-git-armed-by", &armed];
        words.extend_from_slice(seams);
        words.push("run");
        let mut call = box_call(&case, &words, &self::payload(&payload));
        call.env("PATH", path);
        let outcome = ended_while_unread(&case, call, (Unread::Stderr, &flooding), || ())?;
        Some((outcome, parked_pid_ended(&flooding)))
    });

    let said = unflooded(&outcome);
    assert_eq!(outcome.code, Some(1), "{said}");
    let place = |start: &str| said.lines().position(|line| line.starts_with(start));
    let named = place(&format!("gate: remote git checkout still ran at its bound: fake-tool.exe pid {pid}, "));
    let failed = place("gate: remote checkout failed: git did not answer within 2 s");
    assert!(named.is_some() && named < failed, "what still ran, then the step's failure: {said}");
    assert!(!said.contains("could not stop job"), "the step was ended: {said}");
}

/// A git step the bound ends is ended while the box's stderr is unread: what the step still ran is listed before the end
/// and said after it, so a client that takes no more output keeps no hung step running.
#[test]
fn a_git_step_s_bound_ends_it_while_the_box_s_stderr_is_unread() {
    assert_bound_ends_a_flooding_checkout("box_run_git_bound_unread", &[]);
}

/// A git step whose first ending failed is ended once more at once, not after the drain and its lines, which wait for a
/// client that takes no more output.
#[test]
fn a_git_step_s_second_end_waits_on_no_write_while_the_box_s_stderr_is_unread() {
    assert_bound_ends_a_flooding_checkout("box_run_git_kill_misses", &["--test-box-kill-misses", "true"]);
}

/// `--test-box-git-long-ms` bounds a long git step no `--test-box-git-limit` names: the parked checkout is ended at
/// that bound, says what it still ran, and the run fails with status 1 before its command. The run's real `fetch`, the
/// one long step before the checkout, is named by `--test-box-git-limit` and keeps that limit in place of the long
/// bound, so no load can end it at the short bound the checkout takes. The case gives the long seam itself, in place
/// of the suite's [`SUITE_GIT_LONG_MS`].
#[test]
fn a_long_git_step_takes_the_test_long_bound() {
    let case = Case::new("box_run_git_long_bound");
    let (payload, path, _parked) = parking_checkout(&case);
    let stop = shown(&case.folder());
    let long = ARMED_LIMIT_MS.to_string();
    let words = [
        "box",
        "--test-heartbeat-ms",
        QUIET_HEARTBEAT_MS,
        "--test-box-root-walk-stop",
        &stop,
        "--test-box-git-long-ms",
        &long,
        "--test-box-git-limit",
        "fetch:600000",
        "run",
    ];
    let mut call = bare_box_call(&case, &words, &self::payload(&payload));
    call.env("PATH", &path);

    let outcome = call.start().finish_read();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = format!("gate: remote checkout failed: git did not answer within {} s", ARMED_LIMIT_MS / 1000);
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    let named = "gate: remote git checkout still ran at its bound: ";
    assert!(outcome.stderr.lines().any(|line| line.starts_with(named)), "{named}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A bound armed by a file waits for that file: the parked checkout runs on past its bound until the case makes the
/// arm file, and only then does the bound end it with its tree. Without the file the bound cannot fire at all, so no
/// load can end the step early, and the one wait here is on the clock the case itself starts.
#[test]
fn a_git_bound_armed_by_a_file_does_not_end_the_step_before_the_file_exists() {
    let case = Case::new("box_run_git_armed");
    let (payload, path, parked) = parking_checkout(&case);
    let armed = case.folder().join("armed");
    let limit = "checkout:200";
    let armed_word = shown(&armed);
    let words = ["box", "--test-box-git-limit", limit, "--test-box-git-armed-by", &armed_word, "run"];
    let mut call = box_call(&case, &words, &self::payload(&payload));
    call.env("PATH", &path);

    let running = call.start();
    let stub = case.folder().join("stub");
    let pid = parked_pid(&running, &stub, &parked);
    let two_seconds = Instant::now() + Duration::from_secs(2);
    running.wait_until("two seconds with the parked step bound by no clock", || Instant::now() >= two_seconds);
    assert!(
        gate_win32::process_start_of(pid).expect("the process can be looked for").is_some(),
        "the parked step ended before its bound's arm file existed: {pid}"
    );

    fs::write(&armed, "").expect("the arm file can be made");
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = "gate: remote checkout failed: git did not answer within 200 ms";
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The client closes the box's stderr while the run's checkout parks: the heartbeat's probe finds it gone, the wait ends
/// git's tree, and the box exits 255 as a lost connection does.
#[test]
fn box_run_ends_a_parked_git_step_when_the_client_goes() {
    let case = Case::new("box_run_git_gone");
    let (payload, path, parked) = parking_checkout(&case);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A client gone while the run's `cat-file -e` after the fetch parks ends the run with 255, never read as a snapshot
/// the fetch did not bring.
#[test]
fn box_run_ends_a_parked_cat_file_when_the_client_goes() {
    let case = Case::new("box_run_cat_file_gone");
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(&case, &[("cat-file", Does::Park(&parked))]);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// A client gone while the run's `git grep` of the snapshot's attributes, the LFS listing, parks ends the run with 255,
/// never read as a snapshot that names no LFS filter.
#[test]
fn box_run_ends_a_parked_lfs_listing_when_the_client_goes() {
    let case = Case::new("box_run_listing_gone");
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(&case, &[("grep", Does::Park(&parked))]);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// A client gone while a pnpm run's `check-ignore` of `node_modules` parks ends the run with 255, and no install
/// starts: the gone client is never read as a folder git does not ignore.
#[test]
fn box_run_ends_a_parked_check_ignore_when_the_client_goes() {
    let case = Case::new("box_run_check_ignore_gone");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "check-ignore", &parked);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, ""), stub]);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    assert!(pnpm_calls(&case).is_empty(), "no install and no command: {outcome:?}");
    wait_until_gone(pid);
}
