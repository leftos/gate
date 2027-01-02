//! The ssh calls of a run: retries before the banner, refusals, the lines each step says and the log cap.

use std::os::windows::fs::OpenOptionsExt;

use gate_router::repo_name;
use proc_table::{ProcessTable as _, ProcessTree, Win32ProcessTable};
use regex::Regex;
use std::fs;

use super::client::{
    BOOTED, LOST_LINE, RETRY_LINE, Tuned, UNREACHABLE_LINE, client_case, client_gate, client_gate_through, client_gate_tuned, fallbacks,
    finish_with_pid, key_of, own, pushed_snapshot,
};
use super::faults::{lost_gate, out_log};
use super::repo::{HOST, write};
use super::runs::{
    DRAIN_WAITING, FIRST_BUILDER, LOG_CAP, LOG_CUT, POLLS, RAN, assert_waited_then_ran, builder_drain, cuts, drain_gate, line_at, map_folders,
    next_builder_case, pair_case, runs, sibling_repository,
};
use crate::remote_inputs::inputs_case;
use crate::support::{Go, Outcome, assert_in_order, calls, events, finish, log_texts, shown, ssh_steps, start, wait_until};

/// The running stand-in whose parent is the gate `pid`, with its start, once there is exactly one.
fn ssh_child_of(pid: u32) -> (u32, jiff::Timestamp) {
    let mut found = None;
    wait_until(&format!("one fake-ssh under gate {pid}"), || {
        let children: Vec<u32> = ProcessTree::new(Win32ProcessTable.snapshot())
            .iter()
            .filter(|process| process.parent_pid == pid && process.name.eq_ignore_ascii_case("fake-ssh.exe"))
            .map(|process| process.pid)
            .collect();
        found = match children[..] {
            [child] => gate_win32::process_start_of(child).ok().flatten().map(|at| (child, at)),
            _ => None,
        };
        found.is_some()
    });
    found.expect("checked by the wait")
}

#[test]
fn gate_stop_tree_reaches_the_ssh_client() {
    let case = client_case("client-stop-tree");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path()))]);
    let running = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));
    running.wait_until("the run call", || calls(&steps).len() == 2);
    let gate_pid = running.id();
    let (ssh, at) = ssh_child_of(gate_pid);

    let stopped = case.run(&["stop-tree", &gate_pid.to_string()]);
    let outcome = running.finish();

    assert_eq!((stopped.code, stopped.stderr.as_str()), (Some(0), ""), "{stopped:?}");
    // The ssh call's job is anonymous, so stop-tree finds no gate job: it ends the tree under the gate, the gate and the
    // ssh it holds, by their pids.
    assert_eq!(
        stopped.stdout,
        format!("gate: stopped 0 gate job(s) and 2 process(es) under {gate_pid}\n"),
        "{stopped:?}"
    );
    // A gate whose ssh ended before it did ends its run with status 1, never here.
    assert!(matches!(outcome.code, Some(124 | 1)), "the gate ends stopped: {outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "the command never ran here: {outcome:?}");
    let takes = events(&case).iter().filter(|event| event["event"] == "take").count();
    assert_eq!(takes, 1, "no take after the remote one: {:?}", events(&case));
    wait_until(
        &format!("fake-ssh {ssh} ending"),
        || !matches!(gate_win32::process_start_of(ssh), Ok(Some(start)) if start == at),
    );
    assert_eq!(calls(&steps), ["preflight", "run"], "the held call was the last");
}

#[test]
fn a_connection_dropped_before_the_banner_is_retried_once() {
    let case = client_case("client-retry");
    let steps = ssh_steps(&case, "ssh", &["fail-banner", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 1, "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "preflight", "run"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_dropped_preflight_logs_no_line_saying_its_input_was_not_sent() {
    let case = client_case("client-preflight-drop-fed");
    let steps = ssh_steps(&case, "ssh", &["drop"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    let log = log_texts(&case.folder().join("out.log"));
    assert!(!log.contains("input was not sent"), "the call's own end says why: {log}");
}

#[test]
fn a_preflight_that_never_answers_before_the_banner_falls_back_unreachable() {
    let case = client_case("client-preflight-drops");
    let steps = ssh_steps(&case, "ssh", &["fail-banner", "fail-banner", "fail-banner", "fail-banner"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 3, "{outcome:?}");
    assert!(outcome.stderr.contains(UNREACHABLE_LINE), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "preflight", "preflight", "preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

#[test]
fn a_run_call_that_never_answers_before_the_banner_falls_back_unreachable() {
    let case = client_case("client-run-drops");
    let steps = ssh_steps(&case, "ssh", &["ok", "fail-banner", "fail-banner", "fail-banner", "fail-banner"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 3, "{outcome:?}");
    assert!(outcome.stderr.contains(UNREACHABLE_LINE), "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.contains("ran here"), "it ran here: {log}");
    assert_eq!(calls(&steps), ["preflight", "run", "run", "run", "run"]);
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

#[test]
fn a_drop_after_output_is_not_retried() {
    let case = client_case("client-drop-after-output");
    let booted = format!("boot {BOOTED}");
    let steps = ssh_steps(&case, "ssh", &[&booted, "out-then-drop", "ok", &booted]);

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(!outcome.stderr.contains(RETRY_LINE), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "a lost connection: {outcome:?}");
    assert!(!outcome.stderr.contains("gate: synced back"), "nothing is synced back: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"], "the stop, then the boot query");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_drop_with_another_first_line_is_not_retried() {
    let case = client_case("client-drop-other");
    let steps = ssh_steps(&case, "ssh", &["fail-other"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains(RETRY_LINE), "{outcome:?}");
    assert!(outcome.stderr.contains(UNREACHABLE_LINE), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

#[test]
fn a_command_that_prints_the_banner_words_and_exits_255_runs_once() {
    let case = client_case("client-own-banner-words");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok"]);
    let command = [
        r".\tool.exe",
        "mark",
        RAN,
        "err",
        "Connection timed out during banner exchange",
        "exit",
        "255",
    ];

    let outcome = finish(lost_gate(&case, "local", &steps, &command));

    assert_eq!(outcome.code, Some(255), "a lost connection's status: {outcome:?}");
    assert!(!outcome.stderr.contains(RETRY_LINE), "no retry: {outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "a lost connection: {outcome:?}");
    assert!(!outcome.stderr.contains(UNREACHABLE_LINE), "{outcome:?}");
    assert_eq!(runs(&case), (0, 1), "the command ran once, on the builder: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"], "the stop, then the boot query");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// A run whose command says the box's human refusal line for its work folder, `line` of the key, and exits 75, after a
/// first run that names the key: the 75 is the command's own, with no fallback and no run here.
fn a_command_s_own_refusal_line_is_no_refusal(name: &str, line: fn(&str) -> String) {
    let case = client_case(name);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let named = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(named.code, Some(0), "{named:?}");
    let said = line(&key_of(&events(&case)));
    let second = ssh_steps(&case, "second", &["ok", "ok"]);

    let command = [r".\tool.exe", "mark", RAN, "err", &said, "exit", "75"];
    let (pid, outcome) = finish_with_pid(client_gate(&case, "second.log", &second, &command));

    assert_eq!(outcome.code, Some(75), "the command's own status: {outcome:?}");
    assert!(outcome.stderr.contains(&said), "the command's line is passed on: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "no fallback: {outcome:?}");
    assert_eq!(runs(&case), (0, 1), "the command ran once, on the builder: {outcome:?}");
    assert_eq!(calls(&second), ["preflight", "run"]);
}

#[test]
fn a_command_that_prints_the_busy_line_and_exits_75_is_not_a_refusal() {
    a_command_s_own_refusal_line_is_no_refusal("client-own-busy-line", |key| format!("gate: remote work folder {key} is busy"));
}

#[test]
fn a_command_that_prints_the_tools_line_and_exits_75_is_not_a_refusal() {
    a_command_s_own_refusal_line_is_no_refusal("client-own-tools-line", |key| {
        format!("gate: remote work folder {key} could not restore its dotnet tools")
    });
}

/// The builder's `dotnet` fails the restore of the snapshot's tool manifest, so the box refuses the run `tools`.
#[test]
fn a_tools_refusal_of_the_box_falls_back_and_runs_the_command_here_once() {
    let case = client_case("client-tools-refused");
    write(&case, ".config/dotnet-tools.json", "{\n  \"version\": 1\n}\n");
    let stub = case.folder().join("ssh").join("stub");
    fs::create_dir_all(&stub).expect("the stub's folder can be made");
    fs::write(stub.join("dotnet.cmd"), "@exit /b 1\r\n").expect("the stub dotnet can be written");
    let own_path = std::env::var_os("PATH").expect("PATH is set");
    let path = std::env::join_paths(std::iter::once(stub).chain(std::env::split_paths(&own_path))).expect("the folders join into a PATH");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", RAN, "out", "ran"]);
    gate.env("PATH", path);

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["tools"], "{outcome:?}");
    assert_eq!(runs(&case), (1, 0), "the command ran once, here: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// The box cannot clear the work folder, whose record says another layout, for a file held open in it, so it refuses
/// the run `layout`.
#[test]
fn a_layout_refusal_of_the_box_falls_back_with_its_line_and_runs_the_command_here_once() {
    let case = client_case("client-layout-refused");
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let named = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(named.code, Some(0), "{named:?}");
    let work = case.folder().join("builder").join("work").join(key_of(&events(&case)));
    fs::write(format!("{}.layout", shown(&work)), "pair app lib").expect("the record can be written");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(work.join("held.txt"))
        .expect("a file in the work folder can be held");
    let second = ssh_steps(&case, "second", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(client_gate(&case, "second.log", &second, &[r".\tool.exe", "mark", RAN, "out", "ran"]));
    drop(held);

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["layout"], "{outcome:?}");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let line = format!("gate: not routed: the builder could not clear {repo}'s work folder: ");
    assert!(
        outcome.stderr.lines().any(|said| said.starts_with(&line) && said.contains("held.txt")),
        "the box's line is passed on: {outcome:?}"
    );
    assert!(outcome.stderr.contains("gate: remote builder layout; running here"), "{outcome:?}");
    assert_eq!(runs(&case), (1, 0), "the command ran once, here: {outcome:?}");
    assert_eq!(calls(&second), ["preflight", "run"]);
}

#[test]
fn a_routed_run_whose_command_is_longer_than_cmd_s_line_runs_on_the_box() {
    let case = client_case("client-long-command");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let long = "x".repeat(9000);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", &long, "out", "end"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.contains(&format!("{long}\n")),
        "the word reached the tool whole: {outcome:?}"
    );
    assert!(outcome.stdout.contains("end"), "the word after it too: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "the command ran on the box");
    let events = events(&case);
    assert_eq!(fallbacks(&events), Vec::<&str>::new(), "{events:#?}");
    assert!(events.iter().all(|event| event["remote"] == true), "a remote run: {events:#?}");
}

/// A builder whose preflight ends with cmd's 9009, or a Unix shell's 126 or 127 with no line of the box's own, has no
/// gate box that takes the run: the run is not routed and falls back, here to the PC. A shell's line of its own, which
/// says why it could not run the box, is kept after the status.
#[test]
fn a_builder_without_a_usable_gate_box_is_not_routed() {
    let cases = [
        (
            "client-no-box",
            "exit 9009",
            "gate: not routed: builder has no gate box that takes this run (preflight status 9009)",
        ),
        (
            "client-no-box-127",
            "say-exit 127 zsh: command not found: gate-box",
            "gate: not routed: builder has no gate box that takes this run (preflight status 127): zsh: command not found: gate-box",
        ),
        (
            "client-no-box-126",
            "say-exit 126 zsh: permission denied: gate-box",
            "gate: not routed: builder has no gate box that takes this run (preflight status 126): zsh: permission denied: gate-box",
        ),
    ];
    for (name, step, line) in cases {
        let case = client_case(name);
        let steps = ssh_steps(&case, "ssh", &[step]);

        let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        assert!(outcome.stderr.contains(line), "{name}: {outcome:?}");
        assert!(
            outcome.stderr.contains("gate: remote builder version; running here"),
            "{name}: {outcome:?}"
        );
        assert!(outcome.stdout.contains("ran here"), "{name}: {outcome:?}");
        assert_eq!(calls(&steps), ["preflight"], "{name}");
        assert_eq!(fallbacks(&events(&case)), ["version"], "{name}");
        assert!(!case.folder().join("builder").exists(), "{name}: nothing reached the builder");
    }
}

/// A routed run says its preflight as it starts and, once it passed, how long it took, both before its snapshot push.
#[test]
fn a_routed_run_says_its_preflight_as_it_starts_and_its_duration_when_it_passed() {
    let case = inputs_case("client-preflight-said");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = out_log(&case);
    let started = format!("gate: preflighting {HOST}");
    let ended = format!("gate: preflighted {HOST} in ");
    assert!(said.lines().any(|line| line == started), "{said}");
    let took = said
        .lines()
        .find(|line| line.starts_with(&ended))
        .expect("the preflight said how long it took");
    assert!(
        Regex::new(&format!(r"^gate: preflighted {HOST} in \d+\.\d s$"))
            .expect("the pattern is valid")
            .is_match(took),
        "{took}"
    );
    assert_in_order(&said, &[&started, &ended, "gate: pushing snapshot "]);
}

/// A refused preflight says its start and no end line: the refusal it says is the whole of what it says.
#[test]
fn a_refused_preflight_says_its_start_and_no_preflighted_line() {
    let case = client_case("client-preflight-refused-said");
    let steps = ssh_steps(&case, "ssh", &["exit 9009"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = out_log(&case);
    assert!(said.lines().any(|line| line == format!("gate: preflighting {HOST}")), "{said}");
    assert!(!said.contains(&format!("gate: preflighted {HOST}")), "{said}");
    assert!(said.contains("(preflight status 9009)"), "the refusal as before: {said}");
}

/// A routed run says its snapshot push as it starts, once, naming the snapshot its end line names, before that line.
#[test]
fn a_routed_run_says_its_snapshot_push_as_it_starts_once_before_the_pushed_line() {
    let case = inputs_case("client-push-said");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = out_log(&case);
    let short = pushed_snapshot(&case, "out.log");
    let starts: Vec<&str> = said.lines().filter(|line| line.starts_with("gate: pushing snapshot ")).collect();
    let start = format!("gate: pushing snapshot {short} to {HOST}");
    assert_eq!(starts.len(), 1, "one start line for the run's push: {said}");
    assert_eq!(starts[0], start);
    assert_in_order(&said, &[&start, "gate: pushed snapshot "]);
}

/// The drain's polls are log-only calls: they say no preflight line. Each of the run's own attempts says its own once,
/// and an attempt the drain refuses says its start and its refusal alone, with no end line.
#[test]
fn a_run_waiting_behind_the_drain_says_each_attempt_s_preflight_once_and_no_poll_s() {
    let case = client_case("client-drain-preflight-once");
    builder_drain(&case, "raise");
    let steps = ssh_steps(&case, "ssh", &POLLS);
    let running = start(drain_gate(&case, "out.log", &steps));

    running.wait_for_stderr(DRAIN_WAITING);
    builder_drain(&case, "lift");
    let outcome = running.finish();

    assert_waited_then_ran(&case, &outcome, &steps);
    let said = out_log(&case);
    let start = format!("gate: preflighting {HOST}");
    assert_eq!(
        said.lines().filter(|line| *line == start).count(),
        2,
        "an attempt each, the polls saying none: {said}"
    );
    let ended = format!("gate: preflighted {HOST} in ");
    let ends: Vec<&str> = said.lines().filter(|line| line.starts_with(&ended)).collect();
    assert_eq!(ends.len(), 1, "the refused attempt says no end line, the admitted one does: {said}");
    assert_in_order(&said, &[&start, &start, ends[0]]);
}

/// A pair's two pushes say one start line between them, before either end line.
#[test]
fn a_pair_run_says_its_snapshot_push_once_before_both_pushed_lines() {
    let (case, _leaf, _name, sibling) = pair_case("client-pair-push-said", &[], sibling_repository);
    let steps = ssh_steps(&case, "ssh", &["ok"; 2]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran"]));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = out_log(&case);
    let starts: Vec<&str> = said.lines().filter(|line| line.starts_with("gate: pushing snapshots to ")).collect();
    assert_eq!(
        starts,
        vec![format!("gate: pushing snapshots to {HOST}")],
        "one start line for the pair: {said}"
    );
    let pushed: Vec<&str> = said.lines().filter(|line| line.starts_with("gate: remote pushed snapshot ")).collect();
    assert_eq!(pushed.len(), 2, "one end line a repo: {said}");
    assert_in_order(&said, &[starts[0], pushed[0], pushed[1]]);
}

/// A preflight retried before the banner says its start and its end once: the retry repeats the call, not the lines.
#[test]
fn a_preflight_retried_before_the_banner_says_its_lines_once() {
    let case = client_case("client-preflight-retry-said-once");
    let steps = ssh_steps(&case, "ssh", &["fail-banner", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 1, "the preflight was retried: {outcome:?}");
    let said = out_log(&case);
    let start = format!("gate: preflighting {HOST}");
    assert_eq!(said.lines().filter(|line| *line == start).count(), 1, "{said}");
    let ended = said
        .lines()
        .filter(|line| line.starts_with(&format!("gate: preflighted {HOST} in ")))
        .count();
    assert_eq!(ended, 1, "{said}");
    // The start line is said before the retry, so it cannot be a line the retried call said.
    assert_in_order(&said, &[&start, RETRY_LINE, "gate: remote version"]);
}

/// A push retried before the banner says its start once, and its end once.
#[test]
fn a_push_retried_before_the_banner_says_its_start_once() {
    let case = client_case("client-push-retry-said-once");
    let steps = ssh_steps(&case, "ssh", &["ok", "fail-banner", "ok", "ok", "ok", "ok", "ok", "ok"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "out", "ran there"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 1, "the push was retried: {outcome:?}");
    let said = out_log(&case);
    let starts: Vec<&str> = said.lines().filter(|line| line.starts_with("gate: pushing snapshot ")).collect();
    assert_eq!(starts.len(), 1, "{said}");
    let pushed = said.lines().filter(|line| line.starts_with("gate: pushed snapshot ")).count();
    assert_eq!(pushed, 1, "{said}");
    // The start line is said before the retry, so it cannot be a line the retried push said.
    assert_in_order(&said, &[starts[0], RETRY_LINE, "gate: pushed snapshot "]);
}

/// A run handed on to a second builder says each builder's own lines: each once, and the push of the one that pushed.
#[test]
fn a_run_handed_to_the_next_builder_says_each_builder_s_lines_once() {
    let case = next_builder_case("client-next-builder-start-lines");
    let (first_on, host_on) = (format!("on {FIRST_BUILDER}"), format!("on {HOST}"));
    let steps = ssh_steps(&case, "ssh", &[&first_on, "version 0.0.0-other", &host_on, "ok", "ok"]);
    let folders = map_folders(&case);
    let tuned = Tuned {
        folders: Some(&folders),
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = out_log(&case);
    let count = |needle: &str| said.lines().filter(|line| *line == needle).count();
    assert_eq!(count(&format!("gate: preflighting {FIRST_BUILDER}")), 1, "{said}");
    assert_eq!(count(&format!("gate: preflighting {HOST}")), 1, "{said}");
    let refused = format!("gate: preflighted {FIRST_BUILDER}");
    assert!(!said.contains(&refused), "the first builder refused, so it said no end line: {said}");
    let preflighted = format!("gate: preflighted {HOST} in ");
    assert_eq!(said.lines().filter(|line| line.starts_with(&preflighted)).count(), 1, "{said}");
    let started: Vec<&str> = said.lines().filter(|line| line.starts_with("gate: pushing snapshot ")).collect();
    assert_eq!(started.len(), 1, "the push said once, by the builder that pushed: {said}");
    assert_eq!(
        started[0],
        format!("gate: pushing snapshot {} to {HOST}", pushed_snapshot(&case, "out.log"))
    );
}

/// A preflight that ended with a shell's status after the box said its own `gate: remote … failed (status …)` line on
/// standard error, as both boxes do, has a gate box that takes the run: the run ends with that status, and the PC does
/// not run the command instead.
#[test]
fn a_builder_whose_box_said_a_git_step_failed_is_not_fallen_back_from() {
    let case = client_case("client-box-said-127");
    let steps = ssh_steps(&case, "ssh", &["say-exit 127 gate: remote git init failed (status 127)"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: preparing "), "{outcome:?}");
    assert!(outcome.stderr.contains("failed (status 127)"), "{outcome:?}");
    assert!(!outcome.stderr.contains("not routed"), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "{:?}", events(&case));
}

/// The same when the box said its line on standard output instead: a `gate:` line on either stream is the box speaking.
#[test]
fn a_builder_whose_box_said_a_git_step_failed_on_its_output_is_not_fallen_back_from() {
    let case = client_case("client-box-said-127-out");
    let steps = ssh_steps(&case, "ssh", &["out-exit 127 gate: remote git init failed (status 127)"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: preparing "), "{outcome:?}");
    assert!(outcome.stderr.contains("failed (status 127)"), "{outcome:?}");
    assert!(!outcome.stderr.contains("not routed"), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "{:?}", events(&case));
}

/// The output of the command a log cap case runs on the builder, after the flood the stand-in writes.
const RAN_THERE: &str = "ran there";

/// A routed run of a [`client_case`] whose ssh calls take `steps` and whose log cap is [`LOG_CAP`]: what it said, and its
/// log. The run passes, and its command ran once, on the builder.
fn log_capped(name: &str, steps: &[&str]) -> (Outcome, String) {
    log_capped_at(name, steps, LOG_CAP)
}

/// [`log_capped`] with the log cap `cap`, in bytes.
fn log_capped_at(name: &str, steps: &[&str], cap: &str) -> (Outcome, String) {
    let case = client_case(name);
    let steps = ssh_steps(&case, "ssh", steps);
    let tuned = Tuned {
        extra: &["--test-remote-log-cap-bytes", cap],
        ..Tuned::default()
    };
    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "mark", RAN, "out", RAN_THERE],
    ));
    assert_eq!(outcome.code, Some(0), "the run keeps its status: {outcome:?}");
    assert_eq!(runs(&case), (0, 1), "the command ran once, on the builder: {outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    (outcome, log)
}

/// The bytes of the stand-in's `lines` flood `log` holds, line ends counted.
fn flood_logged(log: &str) -> usize {
    log.lines().filter(|line| line.starts_with("line ")).map(|line| line.len() + 1).sum()
}

/// A preflight that floods the log is logged up to the cap and then says so once, and none of it reaches the console:
/// the run goes on, and the run call, counted afresh, is logged whole after it.
#[test]
fn a_flooded_preflight_writes_at_most_the_cap_to_the_log() {
    let (outcome, log) = log_capped("client-log-cap-preflight", &["lines 200 1000", "ok"]);

    assert_eq!(cuts(&log), 1, "{log}");
    assert!(flood_logged(&log) <= 65_536, "{} bytes of the flood were logged", flood_logged(&log));
    assert!(!log.contains("line 199 "), "the flood's end is not logged");
    assert!(
        !outcome.stdout.contains("line 0 ") && !outcome.stderr.contains("line 1 "),
        "the preflight is not echoed: {outcome:?}"
    );
    let (cut, ran) = (line_at(&log, LOG_CUT), line_at(&log, RAN_THERE));
    assert!(cut.is_some() && cut < ran, "the run call is logged after the preflight's cut: {log}");
}

/// A run call that floods the log is logged up to the cap and then says so once, while the console keeps echoing it to
/// its end, so the end of the run is still seen live; nothing past the cap reaches the log.
#[test]
fn a_flooded_run_call_is_echoed_whole_and_logged_to_the_cap() {
    let (outcome, log) = log_capped("client-log-cap-run", &["ok", "lines 200 1000"]);

    let said = format!("{}{}", outcome.stdout, outcome.stderr);
    assert!(
        said.contains("line 198 ") && said.contains("line 199 "),
        "the console shows the whole flood"
    );
    assert!(
        outcome.stdout.lines().any(|line| line == RAN_THERE),
        "the end of the run is seen live: {outcome:?}"
    );
    assert_eq!(cuts(&log), 1, "{log}");
    assert!(flood_logged(&log) <= 65_536, "{} bytes of the flood were logged", flood_logged(&log));
    assert!(!log.contains("line 199 "), "the flood's end is not logged");
    assert_eq!(line_at(&log, RAN_THERE), None, "the command's output past the cap is not logged");
}

/// Each stream of the run call carries 50 of the flood's lines, about 50 KB, under the 64 KiB cap; together they pass
/// it, so the cap counts a call's two streams together.
#[test]
fn the_log_cap_counts_a_calls_two_streams_together() {
    let (_, log) = log_capped("client-log-cap-streams", &["ok", "lines 100 1000"]);

    assert_eq!(cuts(&log), 1, "{log}");
    assert!(flood_logged(&log) <= 65_536, "{} bytes of the flood were logged", flood_logged(&log));
    assert_eq!(line_at(&log, RAN_THERE), None, "the command's output past the cap is not logged");
}

/// A run call that floods one line with no line end, 4 MiB passed on in pieces past the 64 KiB line cap, is logged in
/// pieces up to its 1 MiB cap, which a cut line of its own then says once, while the console shows the whole flood.
#[test]
fn a_run_call_flooding_one_endless_line_is_logged_to_the_cap() {
    const FLOOD: usize = 4 << 20;
    let (outcome, log) = log_capped_at("client-log-cap-one-line", &["ok", &format!("flood-ok {FLOOD}")], "1048576");

    let cut = "gate: the builder's output passed 1 MiB; the rest is not logged";
    assert_eq!(log.lines().filter(|line| *line == cut).count(), 1, "one cut line of its own");
    let flood: usize = log.lines().filter(|line| line.starts_with("xxxx")).map(str::len).sum();
    assert!(flood > 0 && flood <= 1 << 20, "{flood} bytes of the flood were logged");
    assert!(outcome.stdout.matches('x').count() >= FLOOD, "the console shows the whole flood");
    assert!(outcome.stdout.contains(RAN_THERE), "the end of the run is seen live");
}

/// A run call whose output stays under the cap is logged whole, with no cut line.
#[test]
fn a_call_under_the_log_cap_is_logged_whole() {
    let (_, log) = log_capped("client-log-cap-under", &["ok", "lines 20 1000"]);

    assert_eq!(cuts(&log), 0, "{log}");
    for number in 0..20 {
        let start = format!("line {number} ");
        assert!(log.lines().any(|line| line.starts_with(&start)), "{start}is logged");
    }
    assert!(line_at(&log, RAN_THERE).is_some(), "the command's output is logged: {log}");
}
