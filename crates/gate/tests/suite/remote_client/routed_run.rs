//! A routed run as a whole: its output and status, its log, the worktree record and the env pairs it sends.

use std::path::Path;

use gate_router::{repo_name, work_folder_key};
use gate_wire::stamp::{Tag, is_process_line, unstamped};
use regex::Regex;
use serde_json::Value;
use std::fs;

use super::client::{Tuned, builder_ref, client_case, client_gate, client_gate_tuned, fallbacks, finish_with_pid, key_of, outputs_case, own};
use super::faults::work_folder;
use super::repo::{HOST, git_out, is_sha, write};
use super::runs::{Removed, assert_handed_on, map_folders, next_builder_case, pair_case, sibling_repository};
use crate::support::{Case, Outcome, calls, copy_tool, events, finish, git, log_texts, shown, ssh_steps};

#[test]
fn a_routed_run_runs_on_the_box_and_passes_its_output_and_status() {
    let case = client_case("client-through");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there", "exit", "3"]));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: pushed snapshot "), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.contains("ran there") && log.contains("gate: pushed snapshot "), "{log}");
    let events = events(&case);
    assert_eq!(fallbacks(&events), Vec::<&str>::new(), "{events:#?}");
    assert!(events.iter().all(|event| event["remote"] == true), "a remote run: {events:#?}");
    let key = key_of(&events);
    let snapshot = builder_ref(&case, &format!("refs/gate/{key}"));
    assert!(is_sha(&snapshot), "the builder holds the snapshot: {snapshot:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", &format!("refs/gate-remote/{key}")]), snapshot);
    assert!(log.contains(&format!("gate: pushed snapshot {} in ", &snapshot[..8])), "{log}");
}

#[test]
fn a_routed_run_whose_command_exits_256_fails_though_ssh_kept_only_its_low_byte() {
    let case = client_case("client-whole-256");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok-low-byte"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "exit", "256"]));

    assert_eq!(outcome.code, Some(256), "the command's whole status, not ssh's 0: {outcome:?}");
    assert!(outcome.stderr.contains("FAILED"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    let log = log_texts(&case.folder().join("out.log"));
    assert!(!log.contains("gate-remote-status:"), "the status line is hidden: {log}");
}

#[test]
fn a_routed_run_whose_command_crashes_ends_with_the_whole_crash_status() {
    let case = client_case("client-whole-crash");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok-low-byte"]);

    // 0xC0000005, an access violation, which ssh would cut to 5.
    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "exit", "-1073741819"]));

    assert_eq!(outcome.code, Some(-1_073_741_819), "the whole status a local run reports: {outcome:?}");
    assert!(!outcome.stderr.contains("gate-remote-status:"), "{outcome:?}");
}

#[test]
fn a_routed_run_says_the_box_s_checkout_and_its_duration() {
    let case = client_case("client-checkout-lines");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    let lines: Vec<&str> = log.lines().collect();
    let start = format!("gate: checking out on {HOST}");
    let done = checked_out_pattern();
    let checking = lines.iter().position(|line| *line == start);
    let checked = lines.iter().position(|line| done.is_match(line));
    let ran = lines.iter().position(|line| line.contains("ran there"));
    assert!(
        matches!((checking, checked, ran), (Some(checking), Some(checked), Some(ran)) if checking < checked && checked < ran),
        "the start line, then the done line, both before the command's output: {log}"
    );
    assert!(
        outcome.stderr.lines().any(|line| line == start) && outcome.stderr.lines().any(|line| done.is_match(line)),
        "said on stderr too: {outcome:?}"
    );
    assert!(!log.contains("gate-remote-checkout:"), "the box's lines are hidden from the log: {log}");
    assert!(!outcome.stderr.contains("gate-remote-checkout:"), "and from stderr: {outcome:?}");
}

/// The box checks out the snapshot, then its `dotnet` fails the restore of the snapshot's tool manifest, so it refuses
/// the run `tools` after the checkout: the log of the run here still says the checkout, before the fallback line.
#[test]
fn a_run_refused_after_its_checkout_keeps_the_checkout_lines_in_the_log_of_its_run_here() {
    let case = client_case("client-checkout-then-refused");
    write(&case, ".config/dotnet-tools.json", "{\n  \"version\": 1\n}\n");
    let stub = case.folder().join("ssh").join("stub");
    fs::create_dir_all(&stub).expect("the stub's folder can be made");
    fs::write(stub.join("dotnet.cmd"), "@exit /b 1\r\n").expect("the stub dotnet can be written");
    let own_path = std::env::var_os("PATH").expect("PATH is set");
    let path = std::env::join_paths(std::iter::once(stub).chain(std::env::split_paths(&own_path))).expect("the folders join into a PATH");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran"]);
    gate.env("PATH", path);

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["tools"], "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    let lines: Vec<&str> = log.lines().collect();
    let start = format!("gate: checking out on {HOST}");
    let done = checked_out_pattern();
    let fallback = format!("gate: remote {HOST} tools; running here");
    let checking = lines.iter().position(|line| *line == start);
    let checked = lines.iter().position(|line| done.is_match(line));
    let fell_back = lines.iter().position(|line| *line == fallback);
    assert!(
        matches!((checking, checked, fell_back), (Some(checking), Some(checked), Some(fell_back)) if checking < checked && checked < fell_back),
        "the start line, then the done line, then the fallback line: {log}"
    );
}

/// The PC's line saying the box checked out the snapshot on [`HOST`], with the seconds it took to one decimal.
fn checked_out_pattern() -> Regex {
    Regex::new(&format!(r"^gate: checked out on {} in [0-9]+\.[0-9] s$", regex::escape(HOST))).expect("the line's pattern")
}

/// A routed run whose builder has a slot count caches the builder's held slots its preflight said, its own session's
/// among them, in `remote\host.box-slots` of its state root, stamped with the time the PC read them.
#[test]
fn a_routed_run_caches_the_builder_s_held_slots_its_preflight_said() {
    let case = client_case("client-box-slots");
    let builder = case.folder().join("builder");
    fs::create_dir_all(&builder).expect("the builder root can be made");
    fs::write(builder.join("slots.json"), r#"{"v":1,"slots":2}"#).expect("the count file can be written");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let before = jiff::Timestamp::now();
    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));
    let after = jiff::Timestamp::now();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    let cache = gate_state::v1::box_slots_path(&case.root(), None);
    let record = gate_state::v1::box_slots(&fs::read(&cache).expect("the run wrote the cache")).expect("the cache reads");
    assert!(before <= record.at && record.at <= after, "read during the run: {record:?}");
    assert_eq!(record.count, Some(2), "{record:?}");
    assert!(
        matches!(record.holders.as_slice(), [gate_state::v1::BoxSlotHolder::Session { slot: 0, .. }]),
        "the run's own session holds slot 0: {record:?}"
    );
}

/// The words of each `gat` process line of `log` that starts with `start`, its text split at spaces.
fn process_words<'l>(log: &'l str, start: &str) -> Vec<Vec<&'l str>> {
    log.lines()
        .map(unstamped)
        .filter(|line| line.tag == Some(Tag::Gat) && is_process_line(line.text) && line.text.starts_with(start))
        .map(|line| line.text.split(' ').collect())
        .collect()
}

/// The box stamps its lines at the source and the PC writes them to its log as they came: the command's own as
/// `out` and `err`, which no PC stamp would tag, and the box's process lines, its root and the command's spawn naming
/// the box as its parent, then the command's exit.
#[test]
#[expect(
    clippy::panic,
    reason = "a log without the command's spawn fails the case with the log, so its shape shows"
)]
fn a_routed_run_logs_the_box_s_stamped_lines_and_its_process_lines_as_they_came() {
    let case = client_case("client-stamped");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(
        &case,
        "out.log",
        &steps,
        &[r".\tool.exe", "out", "ran there", "err", "said there"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = fs::read_to_string(case.folder().join("out.log")).expect("the log was written");
    let read: Vec<_> = log.lines().map(unstamped).collect();
    assert!(read.iter().all(|line| line.stamp.is_some()), "every line is stamped: {log}");
    assert!(read.iter().any(|line| line.tag == Some(Tag::Out) && line.text == "ran there"), "{log}");
    assert!(read.iter().any(|line| line.tag == Some(Tag::Err) && line.text == "said there"), "{log}");
    let spawns = process_words(&log, "spawn pid=");
    let tool = spawns
        .iter()
        .find(|words| words.last() == Some(&"tool.exe"))
        .unwrap_or_else(|| panic!("the command's spawn is logged: {log}"));
    let parent = tool[2].strip_prefix("ppid=").expect("a spawn names its parent");
    assert!(
        process_words(&log, "gate pid=").iter().any(|words| words[1] == format!("pid={parent}")),
        "the command's parent is the box, whose root line is logged: {log}"
    );
    assert!(
        process_words(&log, "exit pid=")
            .iter()
            .any(|words| words[1] == tool[1] && words[2] == "code=0"),
        "the command's exit is logged: {log}"
    );
}

/// What a routed run says on the console, the log's tail of a failed run among it, carries no stamp and no process
/// line.
#[test]
fn a_routed_run_s_console_shows_no_stamp_and_no_process_line() {
    let case = client_case("client-stamped-console");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(
        &case,
        "out.log",
        &steps,
        &[r".\tool.exe", "out", "ran there", "err", "said there", "exit", "3"],
    ));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    assert!(outcome.stdout.lines().any(|line| line == "ran there"), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == "said there"), "{outcome:?}");
    for line in outcome.stdout.lines().chain(outcome.stderr.lines()) {
        assert_eq!(unstamped(line).stamp, None, "no stamp on the console: {line}");
        assert!(!is_process_line(line), "no process line on the console: {line}");
    }
}

/// A routed run shows its command's last line once: what the box streamed live is not said again as the verdict's tail,
/// even when `--tail` names enough lines to hold the command's own.
#[test]
fn a_routed_run_shows_its_command_s_output_once_with_a_tail() {
    let case = client_case("client-routed-tail-once");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--tail", "15"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there", "exit", "0"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let shown = outcome.stdout.lines().filter(|line| *line == "ran there").count();
    assert_eq!(shown, 1, "the command's line is shown once: {outcome:?}");
}

/// A failed routed run shows its command's last line once too, and still says the verdict line.
#[test]
fn a_failed_routed_run_shows_its_command_s_output_once_with_a_tail() {
    let case = client_case("client-routed-failed-tail-once");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--tail", "15"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there", "exit", "3"],
    ));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    let said = outcome.stdout.lines().filter(|line| *line == "ran there").count();
    assert_eq!(said, 1, "the command's line is shown once: {outcome:?}");
    let failed = format!(
        "gate: FAILED (status 3) on builder. Full output: {}",
        shown(&case.folder().join("out.log"))
    );
    assert!(outcome.stderr.lines().any(|line| line == failed), "{failed}: {outcome:?}");
}

/// The case's worktree root as git gives it, which routing hashes into the work-folder key.
fn git_root(case: &Case) -> String {
    git_out(case, &[], &["rev-parse", "--show-toplevel"])
}

/// A routed run leaves `remote\<key>.worktree` in the state root: the worktree root the key was made from, the repo's
/// git common folder, the repo name and when it was routed.
#[test]
fn a_routed_run_records_which_worktree_its_key_came_from() {
    let case = client_case("client-worktree-record");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there", "exit", "0"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let root = git_root(&case);
    let key = key_of(&events(&case));
    assert_eq!(key, work_folder_key(&root), "the key is the root's");
    let path = case.root().join("remote").join(format!("{key}.worktree"));
    let text = fs::read_to_string(&path).expect("the worktree record was written");
    let record: Value = serde_json::from_str(&text).expect("the record is JSON");
    assert_eq!(record["v"], 1, "{text}");
    assert_eq!(record["root"], root.as_str(), "{text}");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    assert_eq!(record["repo"], repo.as_str(), "{text}");
    let common = record["commonDir"].as_str().expect("the common folder is text");
    assert!(Path::new(common).ends_with(".git"), "{text}");
    assert_eq!(
        fs::canonicalize(common).expect("the common folder exists"),
        fs::canonicalize(case.folder().join(".git")).expect("the case's git folder exists"),
        "{text}"
    );
    let routed = record["lastRouted"].as_str().expect("the time is text");
    routed.parse::<jiff::Timestamp>().expect("lastRouted is a time");
}

/// A worktree record that cannot be written is said once, and the routed run ends as it would have.
#[test]
fn a_record_that_cannot_be_written_leaves_the_routed_run_as_it_was() {
    let case = client_case("client-worktree-unwritable");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let blocker = case.root().join("remote").join(format!("{}.worktree", work_folder_key(&git_root(&case))));
    fs::create_dir_all(&blocker).expect("a folder can stand at the record's path");

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there", "exit", "0"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(record_unwritten_lines(&outcome), 1, "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
    assert!(blocker.is_dir(), "the folder is left as it was");
}

/// How many of the run's error lines say a worktree record could not be written.
fn record_unwritten_lines(outcome: &Outcome) -> usize {
    outcome
        .stderr
        .lines()
        .filter(|line| line.starts_with("gate: cannot write ") && line.contains(".worktree"))
        .count()
}

/// A routed run of a linked worktree records the linked worktree's root and the main checkout's git folder, which
/// every worktree of the clone shares.
#[test]
fn a_routed_run_from_a_linked_worktree_records_its_main_checkouts_git_folder() {
    let case = client_case("client-worktree-linked");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let mut name = case.folder().file_name().expect("the case folder has a name").to_owned();
    name.push("-wt2");
    // Outside the case folder, so the main checkout's snapshot does not take it for a repository inside it.
    let linked = Removed(case.folder().with_file_name(name));
    git(&case, &["worktree", "add", "--quiet", "--detach", &shown(&linked.0)]);
    let root = git_out(&case, &[], &["-C", &shown(&linked.0), "rev-parse", "--show-toplevel"]);
    let log = linked.0.join("out.log");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = client_gate(&case, &shown(&log), &steps, &[r".\tool.exe", "out", "ran there"]);
    gate.current_dir(&linked.0);

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let key = key_of(&own(&case, pid));
    assert_eq!(key, work_folder_key(&root), "the key is the linked worktree's");
    let text = fs::read_to_string(case.root().join("remote").join(format!("{key}.worktree"))).expect("the record was written");
    let record: Value = serde_json::from_str(&text).expect("the record is JSON");
    assert_eq!(record["root"], root.as_str(), "{text}");
    let common = record["commonDir"].as_str().expect("the common folder is text");
    assert_eq!(
        fs::canonicalize(common).expect("the common folder exists"),
        fs::canonicalize(case.folder().join(".git")).expect("the main checkout's git folder exists"),
        "{text}"
    );
}

/// A second routed run of a worktree within the hour of the first, with nothing changed, leaves the record's bytes, its
/// `lastRouted` among them, as the first wrote them.
#[test]
fn a_second_routed_run_within_the_hour_leaves_the_record_as_it_was() {
    let case = client_case("client-worktree-fresh");
    let first_steps = ssh_steps(&case, "first", &["ok", "ok"]);
    let first = finish(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "a"]));
    assert_eq!(first.code, Some(0), "{first:?}");
    let path = case.root().join("remote").join(format!("{}.worktree", work_folder_key(&git_root(&case))));
    let written = fs::read(&path).expect("the first run wrote the record");
    let second_steps = ssh_steps(&case, "second", &["ok", "ok"]);

    let second = finish(client_gate(&case, "second.log", &second_steps, &[r".\tool.exe", "out", "b"]));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(calls(&second_steps), ["preflight", "run"], "the second run was routed");
    assert_eq!(
        fs::read(&path).expect("the record is still there"),
        written,
        "the record is as the first run wrote it"
    );
}

/// A run whose first builder turns it away and whose second runs it says once that the record cannot be written:
/// the record is the worktree's, written once a run, not once a builder.
#[test]
fn an_unwritable_record_is_said_once_when_the_run_tries_two_builders() {
    let case = next_builder_case("client-worktree-two-builders");
    let blocker = case.root().join("remote").join(format!("{}.worktree", work_folder_key(&git_root(&case))));
    fs::create_dir_all(&blocker).expect("a folder can stand at the record's path");
    let steps = ssh_steps(&case, "ssh", &["on builder-a", "version 0.0.0-other", "on builder", "ok", "ok"]);
    let folders = map_folders(&case);
    let tuned = Tuned {
        folders: Some(&folders),
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_handed_on(&case, pid, &outcome, &steps, "version");
    assert_eq!(record_unwritten_lines(&outcome), 1, "{outcome:?}");
}

/// A routed run's `--env` pairs travel in the run call's `Env`: the command on the box sees the value the PC gave, a
/// variable the box's own environment does not hold.
#[test]
fn a_routed_run_sends_its_env_pairs() {
    let case = client_case("client-env");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--env", "ZZ_GATE_ENV_SENT=from the PC", "--env", "ZZ_GATE_ENV_EMPTY="],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "env", "ZZ_GATE_ENV_SENT"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(outcome.stdout.lines().any(|line| line == "from the PC"), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// A routed run's `--env` value naming a path in the worktree reaches the builder's command as that file's path in the
/// builder's work folder, its line naming the variable only, while a value outside the worktree goes as given.
#[test]
fn a_routed_run_sends_an_env_path_in_the_worktree_as_its_place_in_the_work_folder() {
    let case = client_case("client-env-path");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let inside = format!("ZZ_GATE_ENV_PATH={}\\.tmp\\r.json", case.folder().display());
    let tuned = Tuned {
        extra: &["--env", inside.as_str(), "--env", r"ZZ_GATE_ENV_OUTSIDE=C:\elsewhere\r.json"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "env", "ZZ_GATE_ENV_PATH", "env", "ZZ_GATE_ENV_OUTSIDE"],
    ));
    let value = format!(r"{}\.tmp\r.json", case.folder().display());
    let expected = work_folder(&case).join(r".tmp\r.json").display().to_string();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(
        outcome.stdout.lines().any(|line| line == expected.as_str()),
        "the command sees the work folder's path {expected}: {outcome:?}"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == r"C:\elsewhere\r.json"),
        "the value outside the worktree goes as given: {outcome:?}"
    );
    let said = "gate: remote: --env ZZ_GATE_ENV_PATH named a path in the worktree and was sent as its place in the builder's work folder";
    let lines = outcome.stderr.lines().filter(|line| *line == said).count();
    assert_eq!(lines, 1, "the line is said once: {outcome:?}");
    assert!(
        !outcome.stderr.lines().any(|line| line.starts_with("gate: ") && line.contains(&value)),
        "no line names the value: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// A routed run's `--env APPDATA` naming a folder in the worktree, a profile of the run's own, reaches the builder's
/// command as that folder's path in the builder's work folder, its line naming the variable.
#[test]
fn a_routed_run_sends_an_appdata_folder_in_the_worktree_as_its_place_in_the_work_folder() {
    let case = client_case("client-env-appdata");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let profile = format!("APPDATA={}\\.tmp\\profile", case.folder().display());
    let tuned = Tuned {
        extra: &["--env", profile.as_str()],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "env", "APPDATA"]));
    let expected = work_folder(&case).join(r".tmp\profile").display().to_string();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(
        outcome.stdout.lines().any(|line| line == expected.as_str()),
        "the command sees the work folder's path {expected}: {outcome:?}"
    );
    let said = "gate: remote: --env APPDATA named a path in the worktree and was sent as its place in the builder's work folder";
    let lines = outcome.stderr.lines().filter(|line| *line == said).count();
    assert_eq!(lines, 1, "the line is said once: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// A pair routed run's `--env` values naming paths in the main worktree and in a sibling's tree reach the builder's
/// command as their places in the pair's trees in the builder's work folder: the main tree in `{work}\{leaf}`, the
/// sibling's beside it.
#[test]
fn a_pair_run_sends_env_paths_in_the_main_tree_and_the_sibling_as_their_places_in_the_work_folder() {
    let (case, leaf, name, sibling) = pair_case("pair-env-path", &[], sibling_repository);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let sibling_value = format!("ZZ_GATE_ENV_PATH={}\\lib.txt", sibling.display());
    let main_value = format!("ZZ_GATE_ENV_MAIN={}\\main.txt", case.folder().display());
    let tuned = Tuned {
        extra: &["--env", sibling_value.as_str(), "--env", main_value.as_str()],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "env", "ZZ_GATE_ENV_PATH", "env", "ZZ_GATE_ENV_MAIN"],
    ));
    let expected_sibling = work_folder(&case).join(&name).join("lib.txt").display().to_string();
    let expected_main = work_folder(&case).join(&leaf).join("main.txt").display().to_string();
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(
        outcome.stdout.lines().any(|line| line == expected_sibling.as_str()),
        "the command sees the sibling's place {expected_sibling}: {outcome:?}"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == expected_main.as_str()),
        "the command sees the main tree's place {expected_main}: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// The box's command sees the worktree's HEAD as `SourceRevisionId`, not the snapshot commit the box checks out.
#[test]
fn a_routed_command_sees_the_worktree_head_as_its_source_revision() {
    let case = client_case("client-env-source-revision");
    git(&case, &["commit", "--quiet", "--allow-empty", "-m", "a"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "env", "SourceRevisionId"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(
        outcome.stdout.lines().any(|line| line == head),
        "the command on the box sees the worktree's HEAD {head}: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// A routed dotnet build gets its source revision, then the path map of the work folder the box checked it out in, on
/// the transport's builder root, to the worktree root as this PC spells it.
#[test]
fn a_routed_dotnet_build_maps_the_box_work_folder_to_the_worktree_root() {
    let case = outputs_case("client-path-map", &[]);
    copy_tool(&case, "dotnet.exe");
    git(&case, &["commit", "--quiet", "--allow-empty", "-m", "a"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    let root = std::path::absolute(git_out(&case, &[], &["rev-parse", "--show-toplevel"])).expect("git names the worktree by a full path");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\dotnet.exe", "test", "argv"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let path_map = format!(r"-p:PathMap={}\={}", work_folder(&case).display(), root.display());
    let words: Vec<&str> = outcome.stdout.lines().filter(|line| line.starts_with("-p:")).take(2).collect();
    assert_eq!(words, [format!("-p:SourceRevisionId={head}"), path_map], "{outcome:?}");
}

/// A forwarded `--env NAME`: the box's command sees the value the PC's environment held, and no line of the gate's or
/// the journal says it.
#[test]
fn a_routed_run_sends_a_forwarded_env_pair() {
    let case = client_case("client-env-forwarded");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--env", "ZZ_GATE_ENV_FORWARDED"],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "env", "ZZ_GATE_ENV_FORWARDED"]);
    gate.env("ZZ_GATE_ENV_FORWARDED", "from the caller's environment");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(
        outcome.stdout.lines().any(|line| line == "from the caller's environment"),
        "the command on the box sees the value: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
    assert!(
        !outcome
            .stderr
            .lines()
            .any(|line| line.starts_with("gate: ") && line.contains("from the caller's environment")),
        "no line of the gate's says the value: {outcome:?}"
    );
    let journal = fs::read_to_string(case.root().join("events.jsonl")).expect("the journal was written");
    assert!(
        !journal.contains("from the caller's environment"),
        "the journal holds no value: {journal}"
    );
}

/// The builder's command gets the gate's `UseSharedCompilation=false`, whatever the PC's own environment holds
/// (GATE-383): a command that waits for every process in its job never ends while the run's own compiler server idles in
/// it.
#[test]
fn a_routed_run_gives_the_builder_s_command_shared_compilation_off() {
    let case = client_case("client-shared-compilation");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "env", "UseSharedCompilation"]);
    gate.env("UseSharedCompilation", "true");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "the run went to the builder: {outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line == "false"),
        "the builder's command read the gate's value, not the PC's `true`: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// A routed dotnet command that sets its framework by a property and says `--no-restore` reaches the builder with the
/// `PreRestore` words, which the box runs with its own `dotnet` before the command, and the command keeps its
/// `--no-restore` (GATE-1256).
#[test]
fn a_routed_framework_override_reaches_the_builder_with_its_pre_restore_and_keeps_no_restore() {
    let case = outputs_case("client-pre-restore", &[]);
    copy_tool(&case, "dotnet.exe");
    git(&case, &["commit", "--quiet", "--allow-empty", "-m", "a"]);
    let stub = case.folder().join("stub-dotnet");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    let log = case.folder().join("dotnet-words.txt");
    let script = format!("@echo off\r\necho %*>>\"{}\"\r\nexit /b 0\r\n", log.display());
    fs::write(stub.join("dotnet.cmd"), script).expect("the dotnet stub can be written");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let command = [r".\dotnet.exe", "test", "argv", "p.csproj", "-p:TargetFramework=net8.0", "--no-restore"];
    let mut gate = client_gate(&case, "out.log", &steps, &command);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![stub.clone()];
    paths.extend(std::env::split_paths(&path));
    gate.env("PATH", std::env::join_paths(paths).expect("the PATH can be joined"));

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "the run went to the builder: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
    let restored = fs::read_to_string(&log).expect("the box ran its dotnet for the pre-restore");
    // The stub is a batch file, so the box quotes a word holding `=` for cmd; the preflight's `--list-sdks` is no restore.
    assert_eq!(
        restored
            .lines()
            .map(str::trim_end)
            .filter(|line| line.starts_with("restore"))
            .collect::<Vec<_>>(),
        [r#"restore p.csproj "-p:TargetFramework=net8.0""#],
        "the PreRestore words: {outcome:?}"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == "--no-restore"),
        "the builder's command keeps its --no-restore: {outcome:?}"
    );
}
