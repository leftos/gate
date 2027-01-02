//! Routed commit stages.

use gate_router::repo_name;
use serde_json::{Value, json};
use std::fs;

use super::client::{BUSY_LINE, Tuned, client_gate, finish_with_pid, key_of, own};
use super::faults::CONTROL_C_EXIT;
use super::repo::{HOST, git_out, write};
use super::runs::{
    HOLDER_QUEUED, KEY_INTERRUPTED, KEY_WAITING_UNCLAIMED, STAGE_COMMIT, base_key, hold_box_lock, incompressible, local_hooks_ran, logged_lines,
    pushed_bytes, stage_case, stage_gate, stage_gate_tuned, stage_gate_words, trying_the_folder_once, with_prek,
};
use crate::routing::routed_words;
use crate::support::{
    Case, FAKE_TOOL, Go, Outcome, assert_in_order, calls, events, finish, git, hold_folder_mutex, log_texts, shown, ssh_steps, start,
    write_remote_json,
};

/// The subject of [`SPOKEN_COMMIT`], which no other line holds.
const SPOKEN_SUBJECT: &str = "spoken-subject";
/// The words of a stage case's commit whose summary line git prints.
const SPOKEN_COMMIT: [&str; 5] = ["git", "commit", "--no-gpg-sign", "-m", SPOKEN_SUBJECT];
/// The line a commit stage says before its builder runs the hooks.
const STAGE_START: &str = "gate: running the commit's pre-commit hooks on builder";

/// How many lines of `text` hold `part`.
fn lines_holding(text: &str, part: &str) -> usize {
    text.lines().filter(|line| line.contains(part)).count()
}

/// Asserts each of `parts` is on one line over both of the run's streams.
fn said_once(outcome: &Outcome, parts: &[&str]) {
    for part in parts {
        let lines = lines_holding(&outcome.stdout, part) + lines_holding(&outcome.stderr, part);
        assert_eq!(lines, 1, "{part} is said once: {outcome:?}");
    }
}

/// The names in the case's state root's `hooks` folder, where a commit run keeps its forwarder hooks folder for the
/// sweep.
fn forwarder_folders(case: &Case) -> Vec<String> {
    let hooks = case.root().join("hooks");
    if !hooks.exists() {
        return Vec::new();
    }
    fs::read_dir(&hooks)
        .expect("the hooks folder lists")
        .map(|entry| entry.expect("an entry lists").file_name().to_string_lossy().into_owned())
        .collect()
}

/// Asserts a stage case's commit was made on `base` without its local hooks, and kept its one forwarder hooks folder,
/// named `{pid}-{start}` for the gate that wrote it, for the sweep.
fn committed_without_local_hooks(case: &Case, base: &str, outcome: &Outcome) {
    assert_eq!(
        git_out(case, &[], &["rev-parse", "HEAD~1"]),
        base,
        "the commit was made on the base: {outcome:?}"
    );
    assert!(!local_hooks_ran(case), "the hooks the builder ran do not run again here: {outcome:?}");
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let folders = forwarder_folders(case);
    let owned = folders
        .iter()
        .filter(|name| name.split_once('-').is_some_and(|(pid, start)| digits(pid) && digits(start)))
        .count();
    assert_eq!((folders.len(), owned), (1, 1), "the run's forwarder hooks folder is kept: {folders:?}");
}

/// A post-commit hook that amends the commit with one more file, once.
const AMENDING_HOOK: &str = "#!/bin/sh\n[ -n \"$SUITE_AMENDED\" ] && exit 0\necho more > more.txt\ngit add more.txt\n\
                             SUITE_AMENDED=1 git commit --amend --no-edit --no-verify --no-gpg-sign --quiet\n";

#[test]
fn a_routed_commit_stage_whose_hooks_cannot_be_forwarded_says_why_and_runs_the_local_hooks() {
    let case = stage_case("client-stage-no-skip", &["write", "a.txt", "fixed"]);
    let hooks = case.folder().join(".git").join("hooks");
    fs::write(hooks.join("it's-hook"), "#!/bin/sh\nexit 0\n").expect("a hook with a quote in its name can be written");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let outcome = finish(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = "gate: cannot skip the hooks the builder ran (the hook it's-hook holds a quote, a newline or a NUL); the local hooks run again";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert_in_order(&log, &[line, "fake-tool: hook-impl ran"]);
    assert!(local_hooks_ran(&case), "the local hooks ran again: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD~1"]), base, "the commit was made: {outcome:?}");
}

#[test]
fn a_routed_commit_stage_whose_commit_tree_differs_from_the_checked_tree_fails_the_run_with_the_commit_kept() {
    let case = stage_case("client-stage-amended", &["write", "a.txt", "fixed"]);
    let hooks = case.folder().join(".git").join("hooks");
    fs::write(hooks.join("post-commit"), AMENDING_HOOK).expect("the amending hook can be written");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let outcome = finish(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let head = git_out(&case, &[], &["rev-parse", "HEAD"]);
    // The commit the child made before its post-commit hook amended it holds the staged index, the checked tree.
    let checked = git_out(&case, &[], &["rev-parse", "HEAD@{1}^{tree}"]);
    let parent = git_out(&case, &[], &["rev-parse", "HEAD^"]);
    let tree = git_out(&case, &[], &["rev-parse", "HEAD^{tree}"]);
    let said = format!(
        "gate: commit {} is not what the routed hooks checked: expected parent {base} and tree {checked}, got parent {parent} and tree {tree}",
        &head[..12]
    );
    assert!(outcome.stderr.contains(&said), "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert_in_order(&log, &[said.as_str(), "gate: FAILED"]);
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD~1"]), base, "the commit is kept: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["show", "HEAD:more.txt"]), "more", "the amend's file is in it");
    assert!(!local_hooks_ran(&case), "the pre-commit hooks were still skipped: {outcome:?}");
}

/// The refs the case's worktree keeps that end in `-back`.
fn kept_backs(case: &Case) -> Vec<String> {
    let refs = git_out(case, &[], &["for-each-ref", "--format=%(refname)", "refs/gate-remote/"]);
    refs.lines().filter(|name| name.ends_with("-back")).map(str::to_owned).collect()
}

#[test]
fn a_routed_commit_stage_stages_the_hooks_fixes_then_commits() {
    let case = stage_case("client-stage-applies", &["write", "a.txt", "fixed"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let outcome = finish(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(
        &outcome.stderr,
        &[STAGE_START, "gate: staged the hooks' fixes to 1 files from builder; committing"],
    );
    assert_eq!(
        git_out(&case, &[], &["rev-parse", "HEAD~1"]),
        base,
        "the commit was made on the base: {outcome:?}"
    );
    assert_eq!(git_out(&case, &[], &["show", "HEAD:a.txt"]), "fixed", "the commit's tree holds the fix");
    assert_eq!(fs::read_to_string(case.folder().join("a.txt")).expect("a.txt is there"), "fixed");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    committed_without_local_hooks(&case, &base, &outcome);
    assert!(!outcome.stderr.contains("cannot skip the hooks"), "{outcome:?}");
}

/// A commit stage and the run after it send only what changed: the run before the stage sends the 2 MiB file once, and
/// neither the stage's snapshot, which no ref of the PC's names, nor the run after it sends it back.
#[test]
fn a_commit_stage_and_the_run_after_it_push_only_what_changed() {
    let case = stage_case("client-stage-push-size", &["write", "a.txt", "fixed"]);
    fs::write(case.folder().join("big.bin"), incompressible(2 << 20)).expect("the big file can be written");
    git(&case, &["add", "big.bin"]);
    let first_log = case.folder().join("first.log");
    let first_steps = ssh_steps(&case, "first", &["ok", "ok"]);
    let stage_steps = ssh_steps(&case, "stage", &["ok", "ok"]);
    let last_log = case.folder().join("last.log");
    let last_steps = ssh_steps(&case, "last", &["ok", "ok"]);

    let first = finish(client_gate(&case, &shown(&first_log), &first_steps, &[r".\tool.exe", "out", "a"]));
    let stage = finish(stage_gate(&case, &stage_steps));
    let last = finish(client_gate(&case, &shown(&last_log), &last_steps, &[r".\tool.exe", "out", "b"]));

    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(stage.code, Some(0), "{stage:?}");
    assert_eq!(last.code, Some(0), "{last:?}");
    let (sent_first, sent_stage, sent_last) = (
        pushed_bytes(&first_log),
        pushed_bytes(&case.folder().join("out.log")),
        pushed_bytes(&last_log),
    );
    assert!(
        sent_first > 2.0 * 1024.0 * 1024.0,
        "the first push sends the big file: {sent_first} bytes"
    );
    assert!(sent_stage < 64.0 * 1024.0, "the stage sends only its fix: {sent_stage} bytes");
    assert!(sent_last < 64.0 * 1024.0, "the run after it sends only what changed: {sent_last} bytes");
}

#[test]
fn a_routed_commit_stage_whose_fixes_clash_refuses_the_commit() {
    let case = stage_case("client-stage-clash", &["write", "a.txt", "fixed"]);
    write(&case, "a.txt", "c\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let head = git_out(&case, &[], &["rev-parse", "HEAD"]);
    let index = fs::read(case.folder().join(".git").join("index")).expect("the index can be read");

    let outcome = finish(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let backs = kept_backs(&case);
    assert_eq!(backs.len(), 1, "the fixes are kept at the key's -back ref: {backs:?}");
    let line = format!(
        "gate: commit refused: the hooks' fixes clash with unstaged edits; the fixes are kept at {}",
        backs[0]
    );
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD"]), head, "no commit was made");
    let after = fs::read(case.folder().join(".git").join("index")).expect("the index can be read");
    assert!(after == index, "the index is byte for byte as it was");
    assert_eq!(fs::read_to_string(case.folder().join("a.txt")).expect("a.txt is there"), "c\n");
    assert!(!local_hooks_ran(&case), "no commit started here: {outcome:?}");
    assert!(!outcome.stderr.contains("; committing"), "{outcome:?}");
}

#[test]
fn a_routed_commit_stage_whose_hooks_fail_ends_with_their_status() {
    let case = stage_case("client-stage-hooks-fail", &["write", "a.txt", "fixed", "exit", "3"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let head = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let (pid, outcome) = finish_with_pid(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(3), "the commit ends with the hooks' status: {outcome:?}");
    let own = own(&case, pid);
    let release = own
        .iter()
        .find(|event| event["event"] == "release")
        .expect("the commit released its slot");
    assert_eq!(release["stage"]["status"], 3, "the journal keeps the hooks' status: {release}");
    assert_eq!(release["stage"]["outcome"], "hooksFailed", "{release}");
    let line = "gate: the hooks failed on builder (status 3); their fixes are in the worktree, unstaged";
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD"]), head, "no commit was made");
    assert_eq!(git_out(&case, &[], &["show", ":a.txt"]), "b", "the index keeps what was staged");
    assert_eq!(fs::read_to_string(case.folder().join("a.txt")).expect("a.txt is there"), "fixed");
    assert!(!local_hooks_ran(&case), "the hooks never run again here: {outcome:?}");
}

#[test]
fn a_routed_commit_stage_s_lines_are_said_once_and_the_commit_s_own_output_is_its_tail() {
    let hook_line = "suite-hook-line";
    let case = stage_case("client-stage-said-once", &["out", hook_line, "write", "a.txt", "fixed"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(stage_gate_words(&case, &steps, &Tuned::default(), &SPOKEN_COMMIT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    said_once(&outcome, &[hook_line, "staged the hooks' fixes", SPOKEN_SUBJECT]);
    assert_eq!(
        lines_holding(&outcome.stdout, SPOKEN_SUBJECT),
        1,
        "git's summary is in the tail: {outcome:?}"
    );
}

#[test]
fn a_commit_stage_that_falls_back_before_its_command_runs_the_local_hooks() {
    let case = stage_case("client-stage-falls-back", &["write", "a.txt", "fixed"]);
    // The stand-in fails the preflight, which finds no gate box that takes the run: a fallback before the command.
    let steps = ssh_steps(&case, "ssh", &["refuse busy"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let (pid, outcome) = finish_with_pid(stage_gate_words(&case, &steps, &Tuned::default(), &SPOKEN_COMMIT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[STAGE_START, "gate: remote builder version; running here"]);
    said_once(&outcome, &[STAGE_START, "gate: remote builder version; running here"]);
    assert_eq!(
        lines_holding(&outcome.stdout, SPOKEN_SUBJECT),
        1,
        "git's summary is in the tail: {outcome:?}"
    );
    assert!(local_hooks_ran(&case), "the commit ran its hooks here: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD~1"]), base, "the commit was made: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["show", "HEAD:a.txt"]), "b", "the commit holds what was staged");
    assert_eq!(calls(&steps), ["preflight"]);
    let own = own(&case, pid);
    assert!(
        own.iter().all(|event| event["event"] != "fallback"),
        "a stage's fallback is no remote fact of the commit: {own:#?}"
    );
    assert!(own.iter().all(|event| event.get("fellBack").is_none()), "{own:#?}");
    let release = own
        .iter()
        .find(|event| event["event"] == "release")
        .expect("the commit released its slot");
    assert_eq!(release["stage"]["outcome"], "fellBack", "{release}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.contains(STAGE_START), "the commit's log keeps its lines from before the stage: {log}");
}

/// The first builder of a two-builder stage case.
const STAGE_FIRST: &str = "win-2";
/// The ceiling, in seconds, of a two-builder stage case's commit.
const TWO_BUILDER_CEILING: u64 = 7200;

/// Runs the commit of a [`stage_case`] whose stage goes to `win-2`, then to `builder`, through the scripted client: the
/// first performs `first` and refuses `version`, the second records its call and refuses too, so the commit runs its
/// hooks here. Asserts the commit was made with them; its outcome, and the ceiling the second builder was sent, `None`
/// when it was never called.
fn two_builder_stage(name: &str, first: &[&str]) -> (Outcome, Option<u64>) {
    two_builder_stage_on(name, first, ("60000", |_| ()))
}

/// [`two_builder_stage`] with the stage's budget for remote waits `wait_ms`, once `before` readied the case.
fn two_builder_stage_on(name: &str, first: &[&str], (wait_ms, before): (&str, impl FnOnce(&Case))) -> (Outcome, Option<u64>) {
    let case = stage_case(name, &["write", "a.txt", "fixed"]);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["*tool*"] },
        "commits": [&repo],
        "builders": [{ "host": STAGE_FIRST, "os": "windows", "repos": { &repo: ["*tool*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    let call = case.folder().join("ssh").join("call.json");
    let record = format!("record {}", shown(&call));
    let mut script = vec!["on win-2"];
    script.extend(first);
    script.extend(["refuse version", "on builder", record.as_str(), "refuse version"]);
    let steps = case.folder().join("ssh").join("scripted.txt");
    fs::write(&steps, script.join("\n")).expect("the step file can be written");
    let steps = shown(&steps);
    let ceiling = TWO_BUILDER_CEILING.to_string();
    let extra = ["--test-remote-wait-ms", wait_ms, "--test-drain-poll-ms", "20"];
    let mut words = routed_words("out.log", &steps, &extra, &STAGE_COMMIT);
    assert_eq!(words[3], "--timeout", "the ceiling's value follows it");
    words[4] = &ceiling;
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);
    before(&case);

    let outcome = finish(with_prek(&case, case.gate(&words)));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(local_hooks_ran(&case), "the commit ran its hooks here: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD~1"]), base, "the commit was made: {outcome:?}");
    let sent = call.exists().then(|| {
        let text = fs::read_to_string(&call).expect("the record can be read");
        let call: Value = serde_json::from_str(&text).expect("the record is JSON");
        call["timeout"].as_u64().expect("the call has a ceiling")
    });
    (outcome, sent)
}

#[test]
fn a_commit_stage_refused_early_tries_the_next_builder() {
    let (outcome, sent) = two_builder_stage("client-stage-refused-early", &[]);

    assert_in_order(
        &outcome.stderr,
        &["gate: remote win-2 version; trying builder", "gate: remote builder version; running here"],
    );
    let sent = sent.expect("the second builder is called");
    assert!(sent <= TWO_BUILDER_CEILING, "it is sent no more than the commit's ceiling: {sent}");
}

#[test]
fn a_commit_stage_refused_late_keeps_the_time_left_for_the_hooks_here() {
    let (outcome, sent) = two_builder_stage("client-stage-refused-late", &["spent 4000"]);

    let line = "gate: remote win-2 version; running here, builder not tried: the hooks here need the time left";
    said_once(&outcome, &[line]);
    assert_eq!(sent, None, "the second builder is never called: {outcome:?}");
}

#[test]
fn a_commit_stage_sends_the_next_builder_the_ceiling_that_is_left() {
    let (outcome, sent) = two_builder_stage("client-stage-ceiling-left", &["spent 600"]);

    assert!(outcome.stderr.contains("gate: remote win-2 version; trying builder"), "{outcome:?}");
    let sent = sent.expect("the second builder is called");
    // The commit's own time so far comes off too, so the ceiling is bounded and not exact; more than half of it was left
    // when the stage went on.
    assert!(
        sent <= TWO_BUILDER_CEILING - 600 && sent > TWO_BUILDER_CEILING / 2,
        "it is sent the ceiling less the time spent: {sent}"
    );
}

/// Holds `host` in the case's state root as a critical run's measuring marker does, until the file is dropped.
fn measured(case: &Case, host: &str) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;

    let id = if host == HOST {
        "host".to_owned()
    } else {
        gate_router::builder_id(host)
    };
    let folder = case.root().join("remote").join("critical").join(id);
    fs::create_dir_all(&folder).expect("the marker folder can be made");
    let path = folder.join("1-0123456789abcdef0123456789abcdef");
    fs::write(&path, r#"{"repo":"measured","command":"bench"}"#).expect("the marker can be written");
    // FILE_SHARE_READ
    let held = fs::OpenOptions::new().read(true).write(true).share_mode(1).open(&path);
    held.expect("the marker can be held")
}

/// A commit's stage whose first builder a measuring run holds goes to the other first, and to the held one once that
/// refused it; with both held it waits at the first. Either way it waits its short budget and runs its hooks here.
#[test]
fn a_critical_hold_sends_a_commit_stage_to_the_next_builder_then_here() {
    let first = "gate: not trying win-2: held for a measuring run of measured";
    let (first_here, second_here) = (
        format!("{first}; running here"),
        "gate: not trying builder: held for a measuring run of measured; running here",
    );
    for (name, held, not_tried) in [
        ("client-stage-held-elsewhere", &[STAGE_FIRST][..], &[first_here.as_str()][..]),
        ("client-stage-held-here", &[STAGE_FIRST, HOST], &[first, second_here]),
    ] {
        let mut markers = Vec::new();
        let (outcome, sent) = two_builder_stage_on(name, &[], ("200", |case| markers.extend(held.iter().map(|host| measured(case, host)))));
        drop(markers);

        let said: Vec<&str> = outcome.stderr.lines().filter(|line| line.starts_with("gate: not trying ")).collect();
        assert_eq!(said, not_tried, "said only once the stage's budget is spent: {outcome:?}");
        assert_eq!(sent.is_some(), held.len() == 1, "{outcome:?}");
        let waits = lines_holding(&outcome.stderr, "gate: waiting for win-2: held for a measuring run of measured");
        assert!(waits >= 1 && !outcome.stderr.contains("not run"), "{outcome:?}");
    }
}

/// A commit's stage keeps its own bounds beside a hold: the run that holds the work folder waits behind a measuring run, and
/// the stage's bound ends its wait for it, so the commit runs its hooks here.
#[test]
fn a_commit_stage_behind_the_work_folder_of_a_held_back_run_keeps_its_bound() {
    let case = stage_case("client-stage-held-key", &["write", "a.txt", "fixed"]);
    let marker = measured(&case, HOST);
    let first_steps = ssh_steps(&case, "first", &["ok", "ok"]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_for_stderr("gate: waiting for builder: held for a measuring run of measured");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100", "--test-remote-wait-ms", "3600000"],
        ..Tuned::default()
    };

    let outcome = finish(stage_gate_tuned(&case, &steps, &tuned));
    first.kill();
    drop(marker);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[STAGE_START, BUSY_LINE]);
    assert!(!outcome.stderr.contains("this time does not count"), "{outcome:?}");
    assert!(local_hooks_ran(&case), "the commit ran its hooks here: {outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "the stage made no ssh call: {outcome:?}");
}

/// Both builders' pools are full of runs that wait for a measuring run: the stage waits its short budget for a slot, and the
/// commit runs its hooks here.
#[test]
fn a_commit_stage_behind_pools_full_of_held_back_runs_keeps_its_bound() {
    let mut waiters = Vec::new();
    let (outcome, sent) = two_builder_stage_on(
        "client-stage-held-pool",
        &[],
        ("200", |case| {
            for host in [STAGE_FIRST, HOST] {
                let steps = shown(&crate::routing::stub(case, &["refuse critical"]));
                let log = format!("{host}.log");
                let waiter = case.start(&routed_words(&log, &steps, &["--builder", host], &[r".\tool.exe", "out", "hi"]));
                waiter.wait_for_stderr(&format!("gate: waiting for {host}: held for a measuring run"));
                waiters.push(waiter);
            }
        }),
    );
    for waiter in waiters {
        waiter.kill();
    }

    assert_eq!(sent, None, "{outcome:?}");
    assert!(outcome.stderr.contains(" full; running here"), "{outcome:?}");
}

/// The box refuses the stage `tools` after its checkout, the repo's stage preparation failed, before the command starts:
/// the commit runs its hooks here and lands.
#[test]
fn a_commit_stage_whose_box_refuses_tools_runs_the_local_hooks() {
    let case = stage_case("client-stage-refused-tools", &["write", "a.txt", "fixed"]);
    write(&case, ".gate/stage.toml", &format!("commands = [['{FAKE_TOOL}', 'exit', '3']]\n"));
    git(&case, &["add", "-A"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let (pid, outcome) = finish_with_pid(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let refusal = "gate: the stage's preparation failed on this builder; the hooks will not run here";
    assert!(outcome.stderr.lines().any(|said| said.ends_with(refusal)), "{outcome:?}");
    assert!(local_hooks_ran(&case), "the commit ran its hooks here: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD~1"]), base, "the commit was made: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["show", "HEAD:a.txt"]), "b", "the commit holds what was staged");
    let own = own(&case, pid);
    let release = own
        .iter()
        .find(|event| event["event"] == "release")
        .expect("the commit released its slot");
    assert_eq!(release["stage"]["outcome"], "fellBack", "{release}");
}

/// The box refuses the stage's run call busy, its work folder's lock held, before the command starts: the commit runs
/// its hooks here, as with no stage.
#[test]
fn a_commit_stage_the_box_refuses_at_the_run_call_falls_back_to_the_local_hooks() {
    let case = stage_case("client-stage-run-refused", &["write", "a.txt", "fixed"]);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let pushed = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(pushed.code, Some(0), "{pushed:?}");
    let held = hold_box_lock(&case, &key_of(&events(&case)));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let outcome = finish(trying_the_folder_once(stage_gate(&case, &steps)));

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[STAGE_START, BUSY_LINE]);
    assert!(!outcome.stderr.contains("could not be brought back"), "{outcome:?}");
    assert!(local_hooks_ran(&case), "the commit ran its hooks here: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD~1"]), base, "the commit was made: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["show", "HEAD:a.txt"]), "b", "the commit holds what was staged");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// A commit's stage behind a holder no claim names falls back at its own bound, however long the remote wait is.
#[test]
fn a_commit_stage_behind_a_holder_with_no_claim_keeps_its_bound() {
    let case = stage_case("client-stage-key-bound", &["write", "a.txt", "fixed"]);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100", "--test-remote-wait-ms", "3600000"],
        ..Tuned::default()
    };

    let outcome = finish(stage_gate_tuned(&case, &steps, &tuned));
    drop(held);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[STAGE_START, BUSY_LINE]);
    assert!(!outcome.stderr.contains(HOLDER_QUEUED), "{outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "the stage made no ssh call: {outcome:?}");
}

/// A commit's stage says its waits in the commit's log as it says them. The waiting line is said before the first
/// still-waiting one, so it must be in the log once that one is on stderr.
#[test]
fn a_commit_stage_behind_a_held_work_folder_has_its_waiting_line_in_its_log_while_it_waits() {
    let case = stage_case("client-stage-key-logged", &["write", "a.txt", "fixed"]);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &[
            "--test-key-wait-ms",
            "600000",
            "--test-remote-wait-ms",
            "3600000",
            "--test-heartbeat-ms",
            "50",
        ],
        ..Tuned::default()
    };
    let running = start(stage_gate_tuned(&case, &steps, &tuned));

    running.wait_for_stderr("gate: still waiting for this worktree's work folder");
    assert_eq!(
        logged_lines(&case, "out.log", KEY_WAITING_UNCLAIMED),
        1,
        "the log has the line while the stage waits"
    );
    drop(held);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "the stage went to the builder: {outcome:?}");
    assert_eq!(
        logged_lines(&case, "out.log", KEY_WAITING_UNCLAIMED),
        1,
        "the finished log has it once: {outcome:?}"
    );
}

/// A Ctrl+C while the stage waits for the worktree's work folder, which a routed run holds, ends the commit before it
/// starts: its own slot is released, with its release line, and no claim is left.
#[test]
fn a_ctrl_c_during_a_commit_stage_s_wait_releases_the_commit_s_slot() {
    let case = stage_case("client-stage-ctrl-c-wait", &["write", "a.txt", "fixed"]);
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    // The seam raises the console interrupt once the gate has said it waits for the work folder.
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "3600000", "--test-interrupt-queued"],
        ..Tuned::default()
    };
    let commit = start(stage_gate_tuned(&case, &steps, &tuned));
    let pid = commit.id();
    let outcome = commit.finish();

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[STAGE_START, &format!("{KEY_INTERRUPTED}\n")]);
    let own = own(&case, pid);
    let names: Vec<&str> = own.iter().map(|event| event["event"].as_str().expect("an event has a name")).collect();
    assert_eq!(names.last(), Some(&"release"), "the commit's slot is released: {own:#?}");
    assert!(!names.contains(&"abandon"), "the stage journals no wait of its own: {own:#?}");
    assert!(own.last().is_some_and(|release| release.get("stage").is_none()), "{own:#?}");
    let claim = gate_state::v1::claim_path(&case.root(), gate_state::KernelObject::HeavySlot(0)).expect("a heavy slot has a claim path");
    assert!(!claim.exists(), "no claim is left: {}", claim.display());
    assert!(!local_hooks_ran(&case), "no commit started: {outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "the stage made no ssh call");
    fs::write(go.path(), "").expect("the go file can be made");
    assert_eq!(first.finish().code, Some(0));
}

/// A Ctrl+C the seam raises during the stage's preflight, before the box could start the command, ends the commit
/// before it starts: no fallback is said, and the release carries no stage.
#[test]
fn a_ctrl_c_during_a_commit_stage_s_call_before_its_start_says_no_fallback() {
    let case = stage_case("client-stage-ctrl-c-preflight", &["write", "a.txt", "fixed"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let head = git_out(&case, &[], &["rev-parse", "HEAD"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "preflight"],
        ..Tuned::default()
    };

    let commit = start(stage_gate_tuned(&case, &steps, &tuned));
    let pid = commit.id();
    let outcome = commit.finish();

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert!(!outcome.stderr.contains("running here"), "{outcome:?}");
    let own = own(&case, pid);
    let release = own
        .iter()
        .find(|event| event["event"] == "release")
        .expect("the commit released its slot");
    assert!(release.get("stage").is_none(), "{release}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD"]), head, "no commit was made");
    assert!(!local_hooks_ran(&case), "no commit started: {outcome:?}");
}

/// A Ctrl+C the seam raises once the stage's fixes are written ends the commit before it starts, with the fixes
/// applied and staged.
#[test]
fn a_ctrl_c_after_a_commit_stage_s_apply_starts_no_commit() {
    let case = stage_case("client-stage-ctrl-c-applied", &["write", "a.txt", "fixed"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let head = git_out(&case, &[], &["rev-parse", "HEAD"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "apply"],
        ..Tuned::default()
    };

    let outcome = finish(stage_gate_tuned(&case, &steps, &tuned));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert_in_order(
        &outcome.stderr,
        &[
            "gate: staged the hooks' fixes to 1 files from builder; committing",
            "gate: the run was interrupted; the hooks' fixes are applied and staged",
        ],
    );
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD"]), head, "no commit was made");
    assert!(!local_hooks_ran(&case), "no commit started: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["show", ":a.txt"]), "fixed", "the fixes are staged");
}

/// The local snapshot refs a routed run keeps under `refs/gate-remote/`, each with the commit it names, but the kept
/// back commits.
fn snapshot_refs(case: &Case) -> Vec<String> {
    let refs = git_out(case, &[], &["for-each-ref", "--format=%(refname) %(objectname)", "refs/gate-remote/"]);
    refs.lines()
        .filter(|line| !line.split(' ').next().unwrap_or_default().ends_with("-back"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_commit_stage_saves_no_snapshot_ref_for_later_runs() {
    let case = stage_case("client-stage-no-bridge", &["write", "a.txt", "fixed"]);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let pushed = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(pushed.code, Some(0), "{pushed:?}");
    let saved = snapshot_refs(&case);
    assert!(!saved.is_empty(), "the routed run saved its snapshot ref");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let outcome = finish(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(snapshot_refs(&case), saved, "the stage's staged tree is no bridge for a later run");
    committed_without_local_hooks(&case, &base, &outcome);
}

/// Through the stand-in as git's own ssh, the preflight, the push and the run call pass, and every call after the
/// command ran drops: the commit is refused, nothing written.
#[test]
fn a_commit_stage_whose_result_cannot_be_brought_back_refuses_the_commit() {
    let case = stage_case("client-stage-not-back", &["write", "a.txt", "fixed"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "drop", "drop", "drop", "drop", "drop", "drop"]);
    let head = git_out(&case, &[], &["rev-parse", "HEAD"]);
    let index = fs::read(case.folder().join(".git").join("index")).expect("the index can be read");
    let tuned = Tuned {
        kind: "local-ssh",
        ..Tuned::default()
    };

    let outcome = finish(stage_gate_tuned(&case, &steps, &tuned));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = "gate: commit refused: the hooks ran on builder but their result could not be brought back; nothing was written";
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD"]), head, "no commit was made");
    let after = fs::read(case.folder().join(".git").join("index")).expect("the index can be read");
    assert!(after == index, "the index is byte for byte as it was");
    assert_eq!(fs::read_to_string(case.folder().join("a.txt")).expect("a.txt is there"), "b\n");
    assert!(!local_hooks_ran(&case), "the hooks never run again here: {outcome:?}");
}

#[test]
fn a_routed_commit_stage_journals_its_stage() {
    let case = stage_case("client-stage-journal", &["write", "a.txt", "fixed"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let outcome = finish(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    committed_without_local_hooks(&case, &base, &outcome);
    let events = events(&case);
    let names: Vec<&str> = events.iter().map(|event| event["event"].as_str().unwrap_or_default()).collect();
    assert_eq!(
        names,
        ["queue", "take", "release"],
        "no take or release of the stage's remote slot: {events:#?}"
    );
    assert!(
        events.iter().all(|event| event.get("remote").is_none()),
        "the commit is no remote run: {events:#?}"
    );
    let stage = &events[2]["stage"];
    assert_eq!(stage["host"], HOST, "{stage}");
    assert!(stage["key"].as_str().is_some_and(|key| !key.is_empty()), "{stage}");
    assert_eq!(stage["status"], 0, "{stage}");
    assert_eq!(stage["outcome"], "applied", "{stage}");
    assert!(stage["seconds"].as_f64().is_some_and(|seconds| seconds >= 0.0), "{stage}");
}
