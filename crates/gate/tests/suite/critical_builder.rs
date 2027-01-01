//! A critical run that holds a builder (`--slot critical --alone` with `--builder` or `--os`): where it goes, how it waits
//! for the builder to empty, what it takes of this PC, and how it ends when it did not run.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

use crate::nesting::{first_event, marked, test_marker};
use crate::remote_client::{Tuned, client_case, client_gate, client_gate_tuned, fallbacks};
use crate::routing::{
    CONTROL_C_EXIT, GIT_HANG_GUARDS, HOST, MAC, SECOND_MAC, assert_refusal_journaled, declare_desktop, has_line, has_line_once, has_ticket,
    held_builder_slot, hold_marker, hosts, let_go, names, own, polled_until, repo, routed_case, routed_words, seed_faster_here, stub,
};
use crate::support::{
    Case, FAKE_TOOL, GATE, Go, LOCAL_REASON, Outcome, Running, assert_in_order, calls, copy_tool, critical_words, finish, heavy_words, log_texts,
    run_words, shown, ssh_steps, start, write_counts, write_remote_json,
};

/// What the box says while one run of its own goes on, then while two do, as it refuses a critical run `going`.
const ONE_GOING: &str = "gate: waiting for the builder to empty: 1 still going: app: cargo test";
const TWO_GOING: &str = "gate: waiting for the builder to empty: 2 still going: app: cargo test; app: cargo build";
/// What the box says as it refuses a run `critical`.
const HELD: &str = "gate: remote builder is held for a measuring run of app since 2026-10-27T10:00:00Z: bench";
/// How the line of a run whose budget ended starts.
const NOT_EMPTIED: &str = "gate: not run: the builder did not empty within 30 minutes: ";

/// Sends the case's `*tool*` commands to the macOS builders `mac-1`, then `mac-2`, then to `host`, a Windows one, with
/// `critical` as its repo's list in the routing file's table.
fn route(case: &Case, critical: &[&str]) {
    let routing = json!({
        "host": HOST,
        "repos": { repo(case): ["*tool*"] },
        "critical": { repo(case): critical },
        "builders": [
            { "host": MAC, "os": "macos", "root": "/m", "repos": { repo(case): ["*tool*"] } },
            { "host": SECOND_MAC, "os": "macos", "root": "/n", "repos": { repo(case): ["*tool*"] } },
        ],
    });
    write_remote_json(case, &routing.to_string());
}

/// A case whose three builders a critical run of its `*tool*` commands may hold ([`route`]).
fn critical_case(name: &str) -> Case {
    let case = routed_case(name);
    route(&case, &["*tool*"]);
    case
}

/// The words of a critical, alone run logging to `out.log` that calls the scripted client of `stub`, polling every 20 ms,
/// `extra` before its command, which says `ran here` were it run here.
fn holding_words<'a>(stub: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
    let mut before = vec!["--alone", "--test-remote-client", stub, "--test-drain-poll-ms", "20"];
    before.extend(GIT_HANG_GUARDS);
    before.extend(extra);
    let mut words = critical_words("out.log", &before, &[r".\tool.exe", "out", "ran here"]);
    words[4] = "600";
    words
}

/// Starts the run of [`holding_words`] with the scripted client's `steps`.
fn holding(case: &Case, steps: &[&str], extra: &[&str]) -> Running {
    let steps = shown(&stub(case, steps));
    case.start(&holding_words(&steps, extra))
}

/// The `calls` step that has the scripted client append its calls to the case's `calls.jsonl`.
fn counting(case: &Case) -> String {
    format!("calls {}", shown(&case.folder().join("calls.jsonl")))
}

/// The calls the case's scripted client counted; none before the first. A line still being written counts once it is whole.
fn counted(case: &Case) -> Vec<Value> {
    let text = fs::read_to_string(case.folder().join("calls.jsonl")).unwrap_or_default();
    let whole = text.split_inclusive('\n').filter(|line| line.ends_with('\n'));
    whole.map(|line| serde_json::from_str(line).expect("a call is JSON")).collect()
}

/// Each counted call as its verb and its builder.
fn verbs(calls: &[Value]) -> Vec<(&str, &str)> {
    let text = |call: &'_ Value, key: &str| call[key].as_str().map(str::len).is_some();
    assert!(calls.iter().all(|call| text(call, "call") && text(call, "host")), "{calls:#?}");
    calls
        .iter()
        .map(|call| (call["call"].as_str().unwrap_or_default(), call["host"].as_str().unwrap_or_default()))
        .collect()
}

/// Asserts every counted call is critical, in one session, under one ceiling and in the worktree's own work folder.
fn assert_one_session(calls: &[Value]) {
    assert!(!calls.is_empty(), "the builder was called");
    for call in calls {
        assert_eq!(call["critical"], true, "{calls:#?}");
        for key in ["session", "timeout", "key"] {
            assert_eq!(call[key], calls[0][key], "{key}: {calls:#?}");
        }
    }
}

/// Asserts the run ended failed, not run: exit 1 with `line` once, nothing run here and no fallback here.
fn assert_not_run(outcome: &Outcome, line: &str) {
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(has_line_once(&outcome.stderr, line), "{line}: {outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "nothing ran here: {outcome:?}");
    assert!(!outcome.stderr.contains("running here"), "{outcome:?}");
}

#[test]
fn a_pinned_critical_run_an_empty_builder_admits_runs_there_at_once() {
    let case = critical_case("critical-builder-admitted");
    let running = holding(&case, &[&counting(&case), "out ran there", "status 0"], &["--builder", MAC]);
    let pid = running.id();
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    let calls = counted(&case);
    assert_eq!(verbs(&calls), [("run", MAC)]);
    assert_one_session(&calls);
    assert_eq!(calls[0]["timeout"], 600);
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "release"], "{own:#?}");
    assert_eq!(hosts(&own), [Some(MAC); 3], "{own:#?}");
    assert!(own.iter().all(|event| event["kind"] == "critical" && event["remote"] == true), "{own:#?}");
    assert!(own[1].get("machine").is_none(), "no snapshot of this PC: {own:#?}");
}

#[test]
fn a_pinned_critical_run_waits_in_one_session_and_slot_until_the_builder_is_empty() {
    let case = critical_case("critical-builder-going");
    let steps = [
        &counting(&case),
        &format!("refuse-at 1 going {TWO_GOING}"),
        &format!("refuse-at 2 going {TWO_GOING}"),
        &format!("refuse-at 3 going {ONE_GOING}"),
        "out ran there",
        "status 0",
    ];
    let running = holding(&case, &steps, &["--builder", MAC]);
    let pid = running.id();
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[TWO_GOING, ONE_GOING]);
    assert!(has_line_once(&outcome.stderr, TWO_GOING), "said when it changes: {outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    let calls = counted(&case);
    assert_eq!(verbs(&calls), [("run", MAC), ("poll", MAC), ("poll", MAC), ("poll", MAC), ("run", MAC)]);
    assert_one_session(&calls);
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "release"], "one slot throughout: {own:#?}");
}

#[test]
fn a_waiting_critical_run_says_the_box_s_line_again_every_heartbeat() {
    let case = critical_case("critical-builder-heartbeat");
    let go = case.folder().join("go");
    let refusals: Vec<String> = (1..=6).map(|call| format!("refuse-at {call} going {ONE_GOING}")).collect();
    let wait = format!("wait-at 7 {}", shown(&go));
    let mut steps: Vec<&str> = refusals.iter().map(String::as_str).collect();
    steps.extend([wait.as_str(), "status 0"]);
    let running = holding(&case, &steps, &["--builder", MAC, "--test-heartbeat-ms", "50"]);

    // Five 20 ms polls pass the 50 ms heartbeat whatever the load.
    running.wait_for_stderr_where("the line said again", |said| said.lines().filter(|line| *line == ONE_GOING).count() >= 2);
    let_go(&go);
    assert_eq!(running.finish().code, Some(0));
}

#[test]
fn a_pinned_critical_run_behind_another_measuring_run_waits_for_it() {
    let case = critical_case("critical-builder-held");
    let refusal = format!("refuse-at 1 critical {HELD}");
    let running = holding(&case, &[&counting(&case), &refusal, "out ran there", "status 0"], &["--builder", MAC]);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(has_line_once(&outcome.stderr, &waits_line(MAC, "app")), "{outcome:?}");
    let calls = counted(&case);
    assert_eq!(verbs(&calls), [("run", MAC), ("poll", MAC), ("run", MAC)]);
    assert_one_session(&calls);
}

#[test]
fn a_critical_run_on_a_builder_with_no_slot_count_ends_at_once() {
    for (name, option, value) in [
        ("critical-builder-uncounted", "--builder", MAC),
        ("critical-builder-uncounted-os", "--os", "macos"),
    ] {
        let case = critical_case(name);
        let line = "gate: a critical run needs the builder's slot count; run gate push";
        let refusal = format!("refuse-at 1 uncounted {line}");
        let running = holding(&case, &[&counting(&case), &refusal, "status 0"], &[option, value]);
        let pid = running.id();
        let outcome = running.finish();

        assert_not_run(&outcome, "gate: not run: a critical run needs the builder's slot count; run gate push");
        assert_eq!(verbs(&counted(&case)), [("run", MAC)], "no other builder is tried");
        assert_eq!(names(&own(&case, pid)), ["queue", "take", "release"]);
    }
}

#[test]
fn a_critical_run_whose_budget_ends_while_the_builder_is_busy_is_not_run() {
    let case = critical_case("critical-builder-spent");
    // Polls 20 ms apart within a 200 ms budget make at most eleven calls besides the refused one.
    let refusals: Vec<String> = (1..=30).map(|call| format!("refuse-at {call} going {ONE_GOING}")).collect();
    let steps: Vec<&str> = refusals.iter().map(String::as_str).collect();
    let running = holding(&case, &steps, &["--os", "macos", "--test-remote-wait-ms", "200"]);
    let pid = running.id();
    let outcome = running.finish();

    let last = ONE_GOING.strip_prefix("gate: ").expect("a gate's line");
    assert_not_run(&outcome, &format!("{NOT_EMPTIED}{last}"));
    assert!(!outcome.stderr.contains("trying"), "it never left the builder: {outcome:?}");
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "release"], "{own:#?}");
}

#[test]
fn a_critical_run_whose_budget_ends_waiting_for_the_pc_s_slot_never_calls_the_builder() {
    let case = critical_case("critical-builder-pool");
    let go = case.folder().join("go");
    let wait = shown(&stub(&case, &[&format!("wait {}", shown(&go))]));
    let holder = case.start(&routed_words("holder.log", &wait, &["--builder", MAC], &[r".\tool.exe", "out", "hi"]));
    holder.wait_for_journal_event("take");
    // A drain marker of the builder, which holds any other run's budget off.
    let marker = hold_marker(&case, None);
    let running = holding(
        &case,
        &[&counting(&case), "status 0"],
        &["--builder", MAC, "--test-remote-wait-ms", "200"],
    );
    let pid = running.id();
    let outcome = running.finish();
    drop(marker);
    let_go(&go);
    assert_eq!(holder.finish().code, Some(0));

    assert_not_run(&outcome, &format!("{NOT_EMPTIED}this PC's other runs kept its remote slots"));
    assert_eq!(counted(&case), Vec::<Value>::new());
    assert!(!names(&own(&case, pid)).contains(&"take"), "it took no slot");
}

/// The last line of a run that waited behind measuring runs for as long as it may.
const NINETY_MINUTES: &str = "gate: not run: the builder was held for measuring runs for 90 minutes";

/// A [`client_case`] whose one builder a critical run may hold.
fn critical_client_case(name: &str) -> Case {
    let case = client_case(name);
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { repo(&case): ["*tool*"] },
        "critical": { repo(&case): ["*tool*"] },
        "outputs": { repo(&case): [] },
    });
    write_remote_json(&case, &routing.to_string());
    case
}

/// The critical run of a [`critical_client_case`] through the real client and the stand-in of `steps`, `extra` before its
/// command.
fn holding_gate(case: &Case, steps: &Path, extra: &[&str]) -> Command {
    let mut words = vec!["--alone", "--reason", "a measurement", "--builder", HOST, "--test-drain-poll-ms", "20"];
    words.extend(extra);
    let tuned = Tuned {
        slot: "critical",
        timeout: "600",
        extra: &words,
        ..Tuned::default()
    };
    client_gate_tuned(case, "critical.log", steps, &tuned, &[r".\tool.exe", "out", "ran there"])
}

#[test]
fn a_critical_run_whose_budget_ends_waiting_for_the_work_folder_never_calls_the_builder() {
    let case = critical_client_case("critical-builder-key");
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(go.path()))]);
    let first = start(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let marker = hold_marker(&case, None);
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);
    let outcome = finish(holding_gate(&case, &steps, &["--test-remote-wait-ms", "200"]));
    drop(marker);
    let_go(go.path());
    assert_eq!(first.finish().code, Some(0));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = format!("{NOT_EMPTIED}another run kept this worktree's work folder");
    assert!(has_line_once(&outcome.stderr, &line), "{outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "no later work folder was taken");
}

/// The real box, its one slot held: the run asks for the whole builder, waits with its claim there, and runs once the hold
/// ended, its new work folder raising no ceiling.
#[test]
fn a_critical_run_waits_for_a_real_box_to_empty_then_runs_alone_there() {
    let case = critical_client_case("critical-builder-box");
    let root = case.folder().join("builder");
    let hold = held_builder_slot(&case, &root);
    let go = case.folder().join("go");
    let answers = polled_until(&go);
    let steps = ssh_steps(&case, "ssh", &answers.iter().map(String::as_str).collect::<Vec<_>>());
    let running = start(holding_gate(&case, &steps, &[]));

    running.wait_for_stderr("gate: waiting for the builder to empty: 1 still going: ");
    assert!(
        root.join("slots").join("64.json").exists(),
        "the box keeps the critical claim while it waits"
    );
    hold.kill();
    let_go(&go);
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert!(!outcome.stderr.contains("the ceiling is raised"), "{outcome:?}");
    assert!(!root.join("slots").join("64.json").exists(), "its claim went with it");
}

#[test]
fn a_critical_run_on_a_real_box_logs_the_box_s_load_lines_and_says_none_on_the_console() {
    let case = critical_client_case("critical-builder-load");
    let root = case.folder().join("builder");
    fs::create_dir_all(&root).expect("the builder root can be made");
    fs::write(root.join("slots.json"), r#"{"v":1,"slots":1}"#).expect("the count file can be written");
    let steps = ssh_steps(&case, "ssh", &["ok"; 10]);

    let outcome = finish(holding_gate(&case, &steps, &[]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = log_texts(&case.folder().join("critical.log"));
    for start in ["gate: load at start", "gate: load at end"] {
        assert!(log.lines().any(|line| line.starts_with(start)), "no {start:?} in the log: {log}");
    }
    assert!(!outcome.stdout.contains("gate: load at"), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: load at"), "{outcome:?}");
}

/// Refused at its preflight, then at its run call, once the box had taken that call: the run waits again both times and
/// its command runs once.
#[test]
fn a_run_call_refused_going_or_critical_goes_back_to_the_wait() {
    for (name, reason, line) in [
        ("critical-builder-run-call-going", "going", TWO_GOING),
        ("critical-builder-run-call-critical", "critical", HELD),
    ] {
        let case = critical_case(name);
        let steps = [
            &counting(&case),
            &format!("refuse-at 1 going {ONE_GOING}"),
            &format!("refuse-at 3 {reason} {line}"),
            "run-called-at 3",
            "out ran there",
            "status 0",
        ];
        let outcome = holding(&case, &steps, &["--builder", MAC]).finish();

        assert_eq!(outcome.code, Some(0), "{outcome:?}");
        let calls = counted(&case);
        assert_eq!(
            verbs(&calls),
            [("run", MAC), ("poll", MAC), ("run", MAC), ("poll", MAC), ("run", MAC)],
            "{reason}"
        );
        assert_one_session(&calls);
        assert_eq!(outcome.stdout.matches("ran there").count(), 1, "{reason}: {outcome:?}");
        let listed = builders_listed(&case);
        assert!(listed.contains(MAC), "{reason}: the refused run call left a work folder there: {listed}");
    }
}

/// The texts of the case's worktree records, which list the builders that hold its work folder.
fn builders_listed(case: &Case) -> String {
    let entries = fs::read_dir(case.root().join("remote")).expect("the remote folder is there");
    let paths = entries.map(|entry| entry.expect("an entry can be read").path());
    let records = paths.filter(|path| path.extension().is_some_and(|extension| extension == "worktree"));
    records.map(|path| fs::read_to_string(path).expect("a record can be read")).collect()
}

#[test]
fn a_ctrl_c_ends_a_critical_run_s_wait() {
    let case = critical_case("critical-builder-ctrl-c");
    let refusals: Vec<String> = (1..=3).map(|call| format!("refuse-at {call} going {ONE_GOING}")).collect();
    let counting = counting(&case);
    let mut steps = vec![counting.as_str(), "interrupt-at 3"];
    steps.extend(refusals.iter().map(String::as_str));
    let outcome = holding(&case, &steps, &["--builder", MAC]).finish();

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "{outcome:?}");
    assert!(!outcome.stderr.contains(NOT_EMPTIED), "{outcome:?}");
    assert_eq!(counted(&case).len(), 3, "no call after it");
}

#[test]
fn an_os_critical_run_its_first_builder_makes_wait_never_tries_the_second() {
    let case = critical_case("critical-builder-os-going");
    let counting = counting(&case);
    let (going, held) = (format!("refuse-at 1 going {ONE_GOING}"), format!("refuse-at 2 critical {HELD}"));
    let steps = ["on mac-1", &counting, &going, &held, "status 0", "on mac-2", &counting, "status 0"];
    let outcome = holding(&case, &steps, &["--os", "macos"]).finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        verbs(&counted(&case)),
        [("run", MAC), ("poll", MAC), ("poll", MAC), ("run", MAC)],
        "a builder that answered going is never left"
    );
}

#[test]
fn an_os_critical_run_leaves_a_builder_another_run_holds_for_the_next() {
    let case = critical_case("critical-builder-os-next");
    let (counting, held) = (counting(&case), format!("refuse-at 1 critical {HELD}"));
    let steps = [
        "on mac-1",
        &counting,
        &held,
        "status 0",
        "on mac-2",
        &counting,
        "out ran there",
        "status 0",
    ];
    let running = holding(&case, &steps, &["--os", "macos"]);
    let pid = running.id();
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(has_line(&outcome.stderr, "gate: remote mac-1 critical; trying mac-2"), "{outcome:?}");
    let calls = counted(&case);
    assert_eq!(verbs(&calls), [("run", MAC), ("run", SECOND_MAC)]);
    assert_one_session(&calls);
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "fallback", "take", "release"], "{own:#?}");
    assert_eq!(own[2]["reason"], "critical", "{own:#?}");
}

#[test]
fn an_os_critical_run_waits_on_the_last_builder_when_others_hold_them_all() {
    let case = critical_case("critical-builder-os-all-held");
    let (counting, held) = (counting(&case), format!("refuse-at 1 critical {HELD}"));
    let steps = [
        "on mac-1",
        &counting,
        &held,
        "status 0",
        "on mac-2",
        &counting,
        "refuse-at 2 critical",
        "status 0",
    ];
    let outcome = holding(&case, &steps, &["--os", "macos"]).finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let calls = counted(&case);
    assert_eq!(verbs(&calls)[..2], [("run", MAC), ("run", SECOND_MAC)]);
    assert!(verbs(&calls)[2..].iter().all(|(_, host)| *host == SECOND_MAC), "{calls:#?}");
    assert_eq!(verbs(&calls).last(), Some(&("run", SECOND_MAC)), "{calls:#?}");
    assert_one_session(&calls);
}

#[test]
fn a_critical_run_the_repo_did_not_opt_in_is_refused_with_nothing_queued() {
    for (name, option, value) in [
        ("critical-builder-no-consent", "--builder", MAC),
        ("critical-builder-no-consent-os", "--os", "macos"),
    ] {
        let case = routed_case(name);
        route(&case, &["other *"]);
        let running = holding(&case, &[&counting(&case), "status 0"], &[option, value]);
        let pid = running.id();
        let outcome = running.finish();

        let line = format!(
            "gate: not routed: remote.json's critical table has no pattern of {} for this command; a critical run given --builder or --os \
             never runs here",
            repo(&case)
        );
        assert_eq!(outcome.code, Some(2), "{outcome:?}");
        assert!(has_line_once(&outcome.stderr, &line), "{outcome:?}");
        assert!(!outcome.stdout.contains("ran here"), "{outcome:?}");
        assert_eq!(counted(&case), Vec::<Value>::new());
        assert_refusal_journaled(&own(&case, pid), Some(&format!("{option} {value}")), &line, Some("no pattern"));
    }
}

#[test]
fn a_critical_run_on_a_builder_inside_a_heavy_gate_s_command_is_refused_as_any_alone_run() {
    let case = critical_case("critical-builder-nested");
    let steps = shown(&stub(&case, &[&counting(&case), "status 0"]));
    let words = holding_words(&steps, &["--builder", MAC]);
    let outcome = finish(marked(&case, &words, &test_marker(&case, "heavy")));

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    let line = "gate: --alone cannot hold the machine alone from inside a gate's command";
    assert!(has_line_once(&outcome.stderr, line), "{outcome:?}");
    assert_eq!(counted(&case), Vec::<Value>::new());
}

#[test]
fn a_critical_run_asking_for_no_builder_holds_this_pc_whatever_the_critical_table_lists() {
    let case = critical_case("critical-builder-local");
    let running = holding(&case, &[&counting(&case), "status 0"], &["--test-load-window-ms", "1"]);
    let pid = running.id();
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert!(outcome.stderr.contains("the machine alone (critical)"), "{outcome:?}");
    assert_eq!(counted(&case), Vec::<Value>::new());
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "release"], "{own:#?}");
    assert_eq!(hosts(&own), [None; 3], "{own:#?}");
    assert!(own[0].get("notRouted").is_none(), "{own:#?}");
    let slots = own[1]["slots"].as_array().expect("the take lists its slots");
    assert!(slots.iter().all(|slot| !slot.as_str().unwrap_or_default().contains("remote")), "{own:#?}");
    assert!(own[1].get("counts").is_some(), "with what it found of the machine: {own:#?}");
}

#[test]
fn a_critical_run_that_waits_for_a_builder_holds_nothing_of_this_pc() {
    let case = critical_case("critical-builder-beside");
    let (polling, running_there) = (case.folder().join("polling"), case.folder().join("there"));
    let steps = [
        &counting(&case),
        &format!("refuse-at 1 going {ONE_GOING}"),
        &format!("wait-at 2 {}", shown(&polling)),
        &format!("wait-at 3 {}", shown(&running_there)),
        "status 0",
    ];
    let running = holding(&case, &steps, &["--builder", MAC]);
    let pid = running.id();
    for (step, go) in [(2, &polling), (3, &running_there)] {
        running.wait_until("the held call", || counted(&case).len() == step);
        assert!(!has_ticket(&case, pid), "call {step}: no ticket holds this PC back");
        let slots = case.root().join("slots");
        let claims: Vec<Value> = fs::read_dir(&slots)
            .expect("the claims folder is there")
            .map(|entry| entry.expect("an entry can be read").path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "json"))
            .map(|path| serde_json::from_str(&fs::read_to_string(path).expect("a claim can be read")).expect("a claim is JSON"))
            .collect();
        assert_eq!(claims.len(), 1, "call {step}: {claims:#?}");
        assert_eq!((&claims[0]["kind"], &claims[0]["host"]), (&json!("remote"), &json!(MAC)), "{claims:#?}");
        let local = ["--local", LOCAL_REASON[0], LOCAL_REASON[1]];
        let beside = finish(case.gate(&heavy_words("beside.log", &local, &[r".\tool.exe", "out", "beside"])));
        assert_eq!(beside.code, Some(0), "{beside:?}");
        assert!(
            !beside.stderr.contains("gate: waiting for"),
            "call {step}: it started at once: {beside:?}"
        );
        let_go(go);
    }
    assert_eq!(running.finish().code, Some(0));
}

/// The repo the suite's measuring markers name, and what a line says a builder that one stands for is held for.
const MEASURED: &str = "measured";

/// What a run says as it starts to wait behind the measuring run of `repo` that holds `host`.
fn waits_line(host: &str, repo: &str) -> String {
    format!("gate: waiting for {host}: held for a measuring run of {repo}")
}

/// What a run says as a measuring run's marker sends it past `host` with no call.
fn passes_line(host: &str) -> String {
    format!("gate: not trying {host}: held for a measuring run of {MEASURED}")
}

/// The start of what a run waiting for `host` says every heartbeat.
fn still_waits(host: &str) -> String {
    format!("gate: still waiting for {host}: held for a measuring run of {MEASURED} (")
}

/// The folder of the case's markers of `kind` for the builder `host`.
fn markers_of(case: &Case, kind: &str, host: &str) -> PathBuf {
    let id = if host == HOST {
        "host".to_owned()
    } else {
        gate_router::builder_id(host)
    };
    case.root().join("remote").join(kind).join(id)
}

/// Stands for a run that waits for a measuring run to let `host` go, as such a run of this PC does, until the file is dropped.
fn hold_waiter(case: &Case, host: &str) -> fs::File {
    let folder = markers_of(case, "critical-waiting", host);
    fs::create_dir_all(&folder).expect("the marker folder can be made");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true).share_mode(0);
    options
        .open(folder.join("1-0123456789abcdef0123456789abcdef"))
        .expect("the marker can be held")
}

/// Starts a run pinned to `host` that a measuring run of another PC keeps off it: it waits with its slot of this PC's pool,
/// which it fills, until the case stops it.
fn slot_holding_waiter(case: &Case, host: &str) -> Running {
    let waiter = ordinary(case, &format!("{host}-waiter.log"), &["refuse critical"], &["--builder", host]);
    waiter.wait_for_stderr(&format!("gate: waiting for {host}: held for a measuring run"));
    waiter
}

/// Starts a run pinned to `host` that holds its slot of this PC's pool until `go` exists, and returns once the builder has its
/// call, after which no marker keeps it off.
fn slot_holder(case: &Case, host: &str, go: &Path) -> Running {
    let calls = case.folder().join(format!("{host}-holder.jsonl"));
    let steps = [format!("calls {}", shown(&calls)), format!("wait {}", shown(go)), "status 0".to_owned()];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    let holder = ordinary(case, &format!("{host}.log"), &steps, &["--builder", host]);
    holder.wait_until("the holder's call", || calls.exists());
    holder
}

/// The run calls among the case's counted ones: the builder of each.
fn run_calls(case: &Case) -> Vec<String> {
    let calls = counted(case);
    let runs = verbs(&calls).into_iter().filter(|(verb, _)| *verb == "run");
    runs.map(|(_, host)| host.to_owned()).collect()
}

/// Holds `host` for a measuring run of [`MEASURED`], as a critical run of this PC does, until the file is dropped.
pub(crate) fn measuring(case: &Case, host: &str) -> fs::File {
    let folder = markers_of(case, "critical", host);
    fs::create_dir_all(&folder).expect("the marker folder can be made");
    let next = fs::read_dir(&folder).expect("the marker folder can be listed").count();
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        // FILE_SHARE_READ
        .share_mode(1)
        .open(folder.join(format!("{next}-0123456789abcdef0123456789abcdef")))
        .expect("the marker can be held");
    let text = json!({ "repo": MEASURED, "command": "bench" }).to_string();
    file.write_all(text.as_bytes()).expect("the marker can be written");
    file
}

/// Starts an ordinary heavy run logging to `log` through the scripted client of `steps`, polling every 20 ms with a
/// heartbeat of 50 ms, that says `ran here` were it run here.
fn ordinary(case: &Case, log: &str, steps: &[&str], extra: &[&str]) -> Running {
    let steps = shown(&stub(case, steps));
    let mut before = vec!["--test-drain-poll-ms", "20", "--test-heartbeat-ms", "50"];
    before.extend(extra);
    case.start(&routed_words(log, &steps, &before, &[r".\tool.exe", "out", "ran here"]))
}

/// Steps that count each call to a builder and run the command there.
fn runs_there(counting: &str) -> [&str; 3] {
    [counting, "out ran there", "status 0"]
}

/// Asserts the run passed on a builder and nothing ran here.
fn assert_ran_there(outcome: &Outcome) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran here"), "{outcome:?}");
}

/// The options of each kind of run that may use more than one builder.
const FREE_KINDS: [&[&str]; 4] = [&[], &["--os", "macos"], &["--lock", "mac-signing"], &["--godot", "4.8.0"]];

#[test]
fn a_run_whose_builder_a_measuring_run_holds_goes_to_an_untried_one_with_no_call() {
    for (at, kind) in FREE_KINDS.iter().enumerate() {
        let case = critical_case(&format!("critical-hold-elsewhere-{at}"));
        let marker = measuring(&case, MAC);
        let counting = counting(&case);
        let running = ordinary(&case, "out.log", &runs_there(&counting), kind);
        let pid = running.id();
        let outcome = running.finish();
        drop(marker);

        assert_ran_there(&outcome);
        assert!(!outcome.stderr.contains(&passes_line(MAC)), "{kind:?}: {outcome:?}");
        assert_eq!(verbs(&counted(&case)), [("run", SECOND_MAC)], "{kind:?}");
        let own = own(&case, pid);
        assert_eq!(names(&own), ["queue", "take", "release"], "{kind:?}: {own:#?}");
    }
}

#[test]
fn a_run_with_every_builder_held_waits_for_the_first_and_calls_none() {
    let mut kinds: Vec<&[&str]> = FREE_KINDS.to_vec();
    kinds.push(&["--builder", MAC]);
    for (at, kind) in kinds.into_iter().enumerate() {
        let case = critical_case(&format!("critical-hold-waits-{at}"));
        let first = measuring(&case, MAC);
        let others = [measuring(&case, SECOND_MAC), measuring(&case, HOST)];
        let counting = counting(&case);
        let running = ordinary(&case, "out.log", &runs_there(&counting), kind);
        running.wait_for_stderr(&still_waits(MAC));
        assert_eq!(counted(&case), Vec::<Value>::new(), "{kind:?}: no call while the markers stand");
        drop(first);
        let outcome = running.finish();
        drop(others);

        assert_ran_there(&outcome);
        assert!(has_line_once(&outcome.stderr, &waits_line(MAC, MEASURED)), "{kind:?}: {outcome:?}");
        assert!(!outcome.stderr.contains(&waits_line(SECOND_MAC, MEASURED)), "{kind:?}: {outcome:?}");
        assert_eq!(verbs(&counted(&case)), [("run", MAC)], "{kind:?}");
    }
}

/// A locked desktop run and a hidden one, each on one of two Windows builders.
#[test]
fn a_desktop_run_behind_a_measuring_run_goes_elsewhere_or_waits() {
    const OTHER: &str = "win-2";
    for (at, hidden) in [false, true].into_iter().enumerate() {
        for held in [&[OTHER][..], &[OTHER, HOST]] {
            let case = routed_case(&format!("critical-hold-desktop-{at}-{}", held.len()));
            declare_desktop(&case, &["*tool* argv*"]);
            let routing = json!({
                "host": HOST,
                "repos": { repo(&case): ["*tool*"] },
                "desktop": { repo(&case): ["*tool* argv*"] },
                "builders": [{ "host": OTHER, "os": "windows", "repos": { repo(&case): ["*tool*"] } }],
            });
            write_remote_json(&case, &routing.to_string());
            let mut markers: Vec<fs::File> = held.iter().map(|host| measuring(&case, host)).collect();
            let counting = counting(&case);
            let steps = shown(&stub(&case, &runs_there(&counting)));
            let mut before = vec!["--test-drain-poll-ms", "20", "--test-heartbeat-ms", "50"];
            before.extend(hidden.then_some(["--desktop", "hidden"]).into_iter().flatten());
            let running = case.start(&routed_words("out.log", &steps, &before, &[r".\tool.exe", "argv", "ran here"]));
            let goes = if held.len() == 1 {
                HOST
            } else {
                running.wait_for_stderr(&still_waits(OTHER));
                assert_eq!(counted(&case), Vec::<Value>::new());
                drop(markers.remove(0));
                OTHER
            };
            let outcome = running.finish();

            assert_ran_there(&outcome);
            assert_eq!(verbs(&counted(&case)), [("run", goes)], "hidden {hidden}: {outcome:?}");
        }
    }
}

#[test]
fn a_run_a_box_refuses_critical_goes_to_an_untried_builder_at_once() {
    let case = critical_case("critical-hold-box-elsewhere");
    let (counting, held) = (counting(&case), format!("refuse-at 1 critical {HELD}"));
    let steps = [&counting, &held, "out ran there", "status 0"];
    let outcome = ordinary(&case, "out.log", &steps, &[]).finish();

    assert_ran_there(&outcome);
    assert!(has_line(&outcome.stderr, "gate: remote mac-1 critical; trying mac-2"), "{outcome:?}");
    assert_eq!(verbs(&counted(&case)), [("run", MAC), ("run", SECOND_MAC)]);
}

#[test]
fn a_pinned_run_a_box_refuses_critical_asks_until_it_is_admitted() {
    let case = critical_case("critical-hold-box-pinned");
    let refusals: Vec<String> = (1..=3).map(|call| format!("refuse-at {call} critical {HELD}")).collect();
    let counting = counting(&case);
    let mut steps = vec![counting.as_str()];
    steps.extend(refusals.iter().map(String::as_str));
    steps.extend(["out ran there", "status 0"]);
    let running = ordinary(&case, "out.log", &steps, &["--builder", MAC]);
    let pid = running.id();
    let outcome = running.finish();

    assert_ran_there(&outcome);
    assert!(has_line_once(&outcome.stderr, &waits_line(MAC, "app")), "{outcome:?}");
    assert!(!outcome.stderr.contains("its slots are all held"), "{outcome:?}");
    let calls = counted(&case);
    assert_eq!(verbs(&calls), [("run", MAC), ("poll", MAC), ("poll", MAC), ("poll", MAC), ("run", MAC)]);
    assert!(calls.iter().all(|call| call["critical"] == false), "{calls:#?}");
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "release"], "its slot is kept: {own:#?}");
}

#[test]
fn a_run_every_box_refuses_critical_returns_to_the_first_and_never_runs_here() {
    let case = critical_case("critical-hold-box-all");
    let counting = counting(&case);
    let refusals: Vec<String> = (1..=5).map(|call| format!("refuse-at {call} critical {HELD}")).collect();
    let mut steps = vec![counting.as_str()];
    steps.extend(refusals.iter().map(String::as_str));
    steps.extend(["out ran there", "status 0"]);
    let outcome = ordinary(&case, "out.log", &steps, &[]).finish();

    assert_ran_there(&outcome);
    assert!(has_line(&outcome.stderr, "gate: remote builder critical; trying mac-1"), "{outcome:?}");
    assert_eq!(
        verbs(&counted(&case)),
        [
            ("run", MAC),
            ("run", SECOND_MAC),
            ("run", HOST),
            ("run", MAC),
            ("poll", MAC),
            ("poll", MAC),
            ("run", MAC)
        ]
    );
}

/// The others refuse for reasons of their own, so the run goes back to the one that held it back rather than run here.
#[test]
fn a_run_whose_other_builders_cannot_take_it_goes_back_to_the_held_one() {
    let case = critical_case("critical-hold-others-refuse");
    let marker = measuring(&case, MAC);
    let counting = counting(&case);
    let steps = [
        "on mac-1",
        &counting,
        "out ran there",
        "status 0",
        "on mac-2",
        &counting,
        "refuse version",
        "on builder",
        &counting,
        "refuse tools",
    ];
    let running = ordinary(&case, "out.log", &steps, &[]);
    running.wait_for_stderr(&still_waits(MAC));
    drop(marker);
    let outcome = running.finish();

    assert_ran_there(&outcome);
    assert!(has_line(&outcome.stderr, "gate: remote builder tools; trying mac-1"), "{outcome:?}");
    assert_eq!(verbs(&counted(&case)), [("run", SECOND_MAC), ("run", HOST), ("run", MAC)]);
}

#[test]
fn a_run_behind_holds_for_the_whole_limit_is_not_run() {
    for (at, kind) in [&[][..], &["--builder", MAC]].into_iter().enumerate() {
        let case = critical_case(&format!("critical-hold-limit-{at}"));
        let markers = [MAC, SECOND_MAC, HOST].map(|host| measuring(&case, host));
        let mut extra = vec!["--test-hold-wait-ms", "200"];
        extra.extend(kind);
        let counting = counting(&case);
        let running = ordinary(&case, "out.log", &runs_there(&counting), &extra);
        let pid = running.id();
        let outcome = running.finish();
        drop(markers);

        assert_not_run(&outcome, NINETY_MINUTES);
        assert_eq!(counted(&case), Vec::<Value>::new());
        assert!(!names(&own(&case, pid)).contains(&"take"), "it took no slot");
    }
}

/// With a slot in hand and no marker, as for a measuring run of another PC.
#[test]
fn a_run_a_box_refuses_critical_for_the_whole_limit_is_not_run() {
    let case = critical_case("critical-hold-limit-box");
    let running = ordinary(&case, "out.log", &["refuse critical"], &["--builder", MAC, "--test-hold-wait-ms", "200"]);
    let pid = running.id();
    let outcome = running.finish();

    assert_not_run(&outcome, NINETY_MINUTES);
    assert_eq!(names(&own(&case, pid)), ["queue", "take", "release"]);
}

#[test]
fn a_marker_no_process_holds_keeps_nobody_off_and_is_removed() {
    let case = critical_case("critical-hold-dead");
    drop(measuring(&case, MAC));
    let counting = counting(&case);
    let outcome = ordinary(&case, "out.log", &runs_there(&counting), &[]).finish();

    assert_ran_there(&outcome);
    assert_eq!(verbs(&counted(&case)), [("run", MAC)]);
    let left = fs::read_dir(markers_of(&case, "critical", MAC)).expect("the folder is there").count();
    assert_eq!(left, 0, "the dead marker is gone");
}

#[test]
fn with_no_hold_a_refused_run_walks_its_builders_then_runs_here() {
    let case = critical_case("critical-hold-none");
    let counting = counting(&case);
    let running = ordinary(&case, "out.log", &[&counting, "refuse full"], &["--test-remote-wait-ms", "1"]);
    let pid = running.id();
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert!(!outcome.stderr.contains("measuring run"), "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["full"; 3]);
}

#[test]
fn a_run_queued_for_a_pool_leaves_it_as_a_measuring_run_takes_the_builder() {
    let case = critical_case("critical-hold-queued");
    let go = case.folder().join("go");
    let wait = format!("wait {}", shown(&go));
    let holder = ordinary(&case, "holder.log", &[&wait, "status 0"], &["--builder", MAC]);
    holder.wait_for_journal_event("take");
    let counting = counting(&case);
    let running = ordinary(
        &case,
        "out.log",
        &runs_there(&counting),
        &["--builder", MAC, "--test-poll-ms", "20", "--test-remote-wait-ms", "3600000"],
    );
    running.wait_for_stderr("gate: waiting for a remote slot on mac-1");
    let pid = running.id();
    let marker = measuring(&case, MAC);
    running.wait_for_stderr(&still_waits(MAC));
    assert!(!has_ticket(&case, pid), "it left the queue");
    drop(marker);
    let_go(&go);
    assert_eq!(holder.finish().code, Some(0));
    let outcome = running.finish();

    assert_ran_there(&outcome);
    assert_eq!(verbs(&counted(&case)), [("run", MAC)]);
}

/// The run waits for either Mac's pool past its budget, which a hold on the first keeps from counting, and takes the other's
/// slot while a measuring run holds the first.
#[test]
fn a_run_queued_for_two_pools_stays_for_both_while_one_is_held_and_takes_the_free_one() {
    let case = critical_case("critical-hold-two-pools");
    let go = case.folder().join("go");
    let holders = [MAC, SECOND_MAC].map(|host| slot_holder(&case, host, &go));
    let waiter = hold_waiter(&case, MAC);
    let counting = counting(&case);
    // The still-waiting line comes 50 ms in, past the budget.
    let extra = ["--os", "macos", "--test-poll-ms", "20", "--test-remote-wait-ms", "1"];
    let running = ordinary(&case, "out.log", &runs_there(&counting), &extra);
    running.wait_for_stderr("gate: still waiting for a remote slot on mac-1 or mac-2 (");
    let marker = measuring(&case, MAC);
    drop(waiter);
    let_go(&go);
    for holder in holders {
        assert_eq!(holder.finish().code, Some(0));
    }
    let outcome = running.finish();
    drop(marker);

    assert_ran_there(&outcome);
    assert_eq!(verbs(&counted(&case)), [("run", SECOND_MAC)], "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: waiting for mac-1: held"),
        "it never left the queue: {outcome:?}"
    );
}

/// The second builder's pool is full of runs that wait for a measuring run to let it go when the run comes to it: it queues
/// for the third, which has room, too, though a full pool alone would have it queue there and nowhere else.
#[test]
fn a_run_whose_builder_s_pool_is_full_of_waiters_takes_another_builder_s_slot() {
    let case = critical_case("critical-hold-full-of-waiters");
    let go = case.folder().join("go");
    let (counting, wait) = (counting(&case), format!("wait-at 1 {}", shown(&go)));
    let steps = [
        "on mac-1",
        &counting,
        &wait,
        "refuse version",
        "on mac-2",
        &counting,
        "status 0",
        "on builder",
        &counting,
        "out ran there",
        "status 0",
    ];
    let extra = ["--test-poll-ms", "20", "--test-hold-wait-ms", "3000"];
    let running = ordinary(&case, "out.log", &steps, &extra);
    running.wait_until("the first call", || counted(&case).len() == 1);
    let waiter = slot_holding_waiter(&case, SECOND_MAC);
    let_go(&go);
    let outcome = running.finish();
    waiter.kill();

    assert_ran_there(&outcome);
    assert_eq!(run_calls(&case), [MAC, HOST], "{outcome:?}");
}

/// The run comes to a builder whose pool is full while a measuring run holds the only other one left: it queues for both, and
/// takes the held one's slot once the hold ended, the full pool as full as ever.
#[test]
fn a_run_queued_for_a_full_pool_waits_for_a_held_builder_too_and_never_runs_here() {
    let case = critical_case("critical-hold-listed");
    let (first_go, holder_go) = (case.folder().join("first-go"), case.folder().join("holder-go"));
    let (counting, wait) = (counting(&case), format!("wait-at 1 {}", shown(&first_go)));
    let steps = [
        "on mac-1",
        &counting,
        &wait,
        "refuse version",
        "on mac-2",
        &counting,
        "status 0",
        "on builder",
        &counting,
        "out ran there",
        "status 0",
    ];
    let extra = ["--test-poll-ms", "20", "--test-remote-wait-ms", "60000", "--test-hold-wait-ms", "60000"];
    let running = ordinary(&case, "out.log", &steps, &extra);
    running.wait_until("the first call", || counted(&case).len() == 1);
    let hold = format!("wait {}", shown(&holder_go));
    let holder = ordinary(&case, "holder.log", &[&hold, "status 0"], &["--builder", SECOND_MAC]);
    holder.wait_for_journal_event("take");
    let marker = measuring(&case, HOST);
    let_go(&first_go);
    running.wait_for_stderr("gate: waiting for a remote slot on mac-2 or builder");
    drop(marker);
    let outcome = running.finish();
    let_go(&holder_go);
    assert_eq!(holder.finish().code, Some(0));

    assert_ran_there(&outcome);
    assert_eq!(run_calls(&case), [MAC, HOST], "{outcome:?}");
}

/// The run spends its budget at a builder whose slots are all held while a measuring run holds another. It waits that hold
/// out with the budget it had before it, in place or once a third builder refused it too: it then still waits for a slot
/// there, which a run with nothing left would not.
#[test]
fn a_run_that_spent_its_budget_beside_a_hold_has_it_back_at_the_held_builder() {
    for (at, kind) in [&["--os", "macos"][..], &[]].into_iter().enumerate() {
        let case = critical_case(&format!("critical-hold-budget-back-{at}"));
        let go = case.folder().join("go");
        let hold = format!("wait {}", shown(&go));
        let holder = ordinary(&case, "holder.log", &[&hold, "status 0"], &["--builder", SECOND_MAC]);
        holder.wait_for_journal_event("take");
        let marker = measuring(&case, SECOND_MAC);
        let counting = counting(&case);
        let steps = [
            "on mac-1",
            &counting,
            "refuse full",
            "on mac-2",
            &counting,
            "out ran there",
            "status 0",
            "on builder",
            &counting,
            "refuse version",
        ];
        let mut extra = vec!["--test-poll-ms", "20", "--test-remote-wait-ms", "100"];
        extra.extend(kind);
        let running = ordinary(&case, "out.log", &steps, &extra);
        running.wait_for_stderr(&still_waits(SECOND_MAC));
        // Another waiter's marker keeps the wait for the pool from counting, however slow the case is.
        let waiter = hold_waiter(&case, SECOND_MAC);
        drop(marker);
        running.wait_for_stderr("gate: waiting for a remote slot on mac-2");
        let_go(&go);
        assert_eq!(holder.finish().code, Some(0));
        let outcome = running.finish();
        drop(waiter);

        assert_ran_there(&outcome);
        assert_eq!(run_calls(&case).last().map(String::as_str), Some(SECOND_MAC), "{outcome:?}");
    }
}

/// The run spends its budget in a full pool, then the box of the last builder refuses it for a measuring run of another PC,
/// which leaves no marker here. It waits in place, and with its budget back it waits for a slot there too, as the builder is
/// full once that hold ended.
#[test]
fn a_run_that_spent_its_budget_has_it_back_where_a_box_holds_it_back_with_no_marker() {
    let case = critical_case("critical-hold-budget-box");
    let (first_go, holder_go) = (case.folder().join("first-go"), case.folder().join("holder-go"));
    let counting = counting(&case);
    let wait = format!("wait-at 1 {}", shown(&first_go));
    let held = [2, 3].map(|call| format!("refuse-at {call} critical {HELD}"));
    let steps = [
        "on mac-1",
        &counting,
        &wait,
        "refuse version",
        "on mac-2",
        &counting,
        "status 0",
        "on builder",
        &counting,
        &held[0],
        &held[1],
        "refuse-at 5 full",
        "refuse-at 6 full",
        "out ran there",
        "status 0",
    ];
    let extra = ["--test-poll-ms", "20", "--test-remote-wait-ms", "2000"];
    let running = ordinary(&case, "out.log", &steps, &extra);
    running.wait_until("the first call", || counted(&case).len() == 1);
    let hold = format!("wait {}", shown(&holder_go));
    let holder = ordinary(&case, "holder.log", &[&hold, "status 0"], &["--builder", SECOND_MAC]);
    holder.wait_for_journal_event("take");
    let_go(&first_go);
    let outcome = running.finish();
    let_go(&holder_go);
    assert_eq!(holder.finish().code, Some(0));

    assert_ran_there(&outcome);
    assert_eq!(
        verbs(&counted(&case)),
        [
            ("run", MAC),
            ("run", HOST),
            ("poll", HOST),
            ("poll", HOST),
            ("run", HOST),
            ("poll", HOST),
            ("poll", HOST),
            ("run", HOST)
        ],
        "{outcome:?}"
    );
}

/// The run spends its budget at a builder whose slots are all held, then comes to one whose pool a run that waits for a
/// measuring run of another PC fills. With its budget back it queues there until that one lets the slot go.
#[test]
fn a_run_that_spent_its_budget_has_it_back_at_a_pool_full_of_held_back_runs() {
    let case = critical_case("critical-hold-budget-waiters");
    let waiter = slot_holding_waiter(&case, SECOND_MAC);
    let counting = counting(&case);
    let steps = [
        "on mac-1",
        &counting,
        "refuse full",
        "on mac-2",
        &counting,
        "out ran there",
        "status 0",
        "on builder",
        &counting,
        "refuse version",
    ];
    let extra = ["--test-poll-ms", "20", "--test-remote-wait-ms", "2000"];
    let running = ordinary(&case, "out.log", &steps, &extra);
    running.wait_for_stderr("gate: waiting for a remote slot on mac-2");
    waiter.kill();
    let outcome = running.finish();

    assert_ran_there(&outcome);
    assert_eq!(run_calls(&case), [MAC, HOST, SECOND_MAC], "{outcome:?}");
}

/// A critical run lets the runs that wait for a measuring run go first once that one ended, which a run queued for its
/// builder's pool would not: it queues for the other pool alone.
#[test]
fn a_critical_run_queued_for_a_full_pool_does_not_queue_for_a_held_builder() {
    let case = critical_case("critical-hold-critical-listed");
    let go = case.folder().join("go");
    let holders = [MAC, SECOND_MAC].map(|host| slot_holder(&case, host, &go));
    let marker = measuring(&case, SECOND_MAC);
    let counting = counting(&case);
    let running = holding(&case, &runs_there(&counting), &["--os", "macos", "--test-poll-ms", "20"]);
    running.wait_for_stderr("gate: waiting for a remote slot on mac-1");
    let_go(&go);
    for holder in holders {
        assert_eq!(holder.finish().code, Some(0));
    }
    let outcome = running.finish();
    drop(marker);

    assert_ran_there(&outcome);
    assert!(!outcome.stderr.contains("mac-1 or mac-2"), "{outcome:?}");
    assert_eq!(run_calls(&case), [MAC], "{outcome:?}");
}

/// Both Macs are held. The first refuses the run once its hold ended, for a reason of its own or as full past the budget:
/// it then waits at the second in place, with the budget it had before the holds, and never runs here.
#[test]
fn a_run_two_holds_kept_off_waits_at_each_in_turn_and_never_runs_here() {
    for refusal in ["tools", "full"] {
        let case = critical_case(&format!("critical-hold-in-turn-{refusal}"));
        let (first, second) = (measuring(&case, MAC), measuring(&case, SECOND_MAC));
        let (counting, refuse) = (counting(&case), format!("refuse {refusal}"));
        let steps = [
            "on mac-1",
            &counting,
            &refuse,
            "on mac-2",
            &counting,
            "out ran there",
            "status 0",
            "on builder",
            &counting,
            "refuse version",
        ];
        let running = ordinary(&case, "out.log", &steps, &["--test-remote-wait-ms", "50"]);
        running.wait_for_stderr(&still_waits(MAC));
        drop(first);
        running.wait_for_stderr(&still_waits(SECOND_MAC));
        drop(second);
        let outcome = running.finish();

        assert_ran_there(&outcome);
        assert!(
            has_line(&outcome.stderr, &format!("gate: remote mac-1 {refusal}; trying mac-2")),
            "{outcome:?}"
        );
        assert_eq!(run_calls(&case), [HOST, MAC, SECOND_MAC], "{refusal}: {outcome:?}");
    }
}

/// The box admits each poll and refuses each run call, as when measuring runs of another PC follow one another: the waits
/// between are one sum, which ends the run long before the box would take it.
#[test]
fn a_run_held_back_again_at_each_call_waits_one_sum() {
    let case = critical_case("critical-hold-one-sum");
    let counting = counting(&case);
    let refusals: Vec<String> = (0..500).map(|cycle| format!("refuse-at {} critical {HELD}", 2 * cycle + 1)).collect();
    let mut steps = vec![counting.as_str()];
    steps.extend(refusals.iter().map(String::as_str));
    steps.extend(["out ran there", "status 0"]);
    let outcome = ordinary(&case, "out.log", &steps, &["--builder", MAC, "--test-hold-wait-ms", "200"]).finish();

    assert_not_run(&outcome, NINETY_MINUTES);
    assert!(!outcome.stdout.contains("ran there"), "{outcome:?}");
}

/// The run's whole time behind holds goes by at the first builder, whose last poll outlasts it; that one then refuses it for
/// a reason of its own, and a measuring run still holds the other.
#[test]
fn a_run_with_no_time_left_behind_holds_that_is_held_back_again_is_not_run() {
    const LIMIT: Duration = Duration::from_secs(2);
    let case = critical_case("critical-hold-sum-spent");
    let marker = measuring(&case, SECOND_MAC);
    let go = case.folder().join("go");
    let (counting, wait) = (counting(&case), format!("wait-at 4 {}", shown(&go)));
    let refusals = [1, 3].map(|call| format!("refuse-at {call} critical {HELD}"));
    let steps = [
        "on mac-1",
        &counting,
        &refusals[0],
        &refusals[1],
        &wait,
        "refuse tools",
        "on mac-2",
        &counting,
        "status 0",
        "on builder",
        &counting,
        "refuse version",
    ];
    let limit = LIMIT.as_millis().to_string();
    let running = ordinary(&case, "out.log", &steps, &["--test-hold-wait-ms", &limit]);
    let pid = running.id();
    running.wait_for_journal_event("queue");
    // A run too slow to make that poll in time ends as not run just the same.
    let ended = || names(&own(&case, pid)).contains(&"release");
    running.wait_until("the last poll", || counted(&case).len() == 4 || ended());
    std::thread::sleep(LIMIT);
    let_go(&go);
    let outcome = running.finish();
    drop(marker);

    assert_not_run(&outcome, NINETY_MINUTES);
    assert!(!run_calls(&case).contains(&SECOND_MAC.to_owned()), "{outcome:?}");
}

/// The box admitted the run's preflight before it refused the call `replaced`, so its claim is there: the retry is made
/// though a measuring run came meanwhile, not parked behind that run's marker.
#[test]
fn a_replaced_run_calls_again_whatever_marker_stands() {
    let case = critical_case("critical-hold-replaced");
    let go = case.folder().join("go");
    let steps = [
        &counting(&case),
        &format!("wait-at 1 {}", shown(&go)),
        "refuse-at 1 replaced",
        "out ran there",
        "status 0",
    ];
    let running = ordinary(&case, "out.log", &steps, &["--builder", MAC, "--test-hold-wait-ms", "2000"]);
    running.wait_until("the first call", || counted(&case).len() == 1);
    let marker = measuring(&case, MAC);
    let_go(&go);
    let outcome = running.finish();
    drop(marker);

    assert_ran_there(&outcome);
    assert_eq!(verbs(&counted(&case)), [("run", MAC), ("run", MAC)]);
}

/// A real critical run's own marker: it stands from its first call to its end, names its repo and command, and keeps an
/// ordinary run and a second critical run off the builder.
#[test]
fn a_critical_run_s_marker_keeps_this_pc_s_other_runs_off_its_builder() {
    let case = critical_case("critical-hold-own-marker");
    let go = case.folder().join("go");
    let wait = format!("wait {}", shown(&go));
    let measures = holding(&case, &[&wait, "status 0"], &["--builder", MAC]);
    let folder = markers_of(&case, "critical", MAC);
    let said = || {
        let entry = fs::read_dir(&folder).ok()?.next()?.ok()?;
        serde_json::from_str::<Value>(&fs::read_to_string(entry.path()).ok()?).ok()
    };
    measures.wait_until("the marker", || said().is_some());
    let marker = said().expect("the marker stands while the run is there");
    assert_eq!(marker["repo"], json!(repo(&case)), "{marker}");
    assert!(marker["command"].as_str().is_some_and(|command| command.contains("tool.exe")), "{marker}");

    let counting = counting(&case);
    let elsewhere = ordinary(&case, "elsewhere.log", &runs_there(&counting), &[]).finish();
    assert_ran_there(&elsewhere);
    assert_eq!(verbs(&counted(&case)), [("run", SECOND_MAC)]);

    let second = shown(&stub(&case, &runs_there(&counting)));
    let mut words = holding_words(&second, &["--builder", MAC]);
    let log = words.iter().position(|word| *word == "out.log").expect("the run has a log");
    words[log] = "second.log";
    let second = case.start(&words);
    second.wait_for_stderr(&waits_line(MAC, &repo(&case)));
    assert_eq!(counted(&case).len(), 1, "the second critical run makes no call");
    let_go(&go);
    assert_eq!(measures.finish().code, Some(0));
    assert_ran_there(&second.finish());
    assert_eq!(verbs(&counted(&case)), [("run", SECOND_MAC), ("run", MAC)]);
    assert_eq!(
        fs::read_dir(&folder).expect("the folder is there").count(),
        0,
        "each marker went with its run"
    );
}

#[test]
fn an_os_critical_run_whose_builder_a_marker_holds_goes_to_the_next() {
    let case = critical_case("critical-hold-critical-os");
    let marker = measuring(&case, MAC);
    let counting = counting(&case);
    let running = holding(&case, &runs_there(&counting), &["--os", "macos"]);
    let pid = running.id();
    let outcome = running.finish();
    drop(marker);

    assert_ran_there(&outcome);
    assert!(has_line_once(&outcome.stderr, &passes_line(MAC)), "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["critical"], "{outcome:?}");
    assert_eq!(verbs(&counted(&case)), [("run", SECOND_MAC)]);
}

/// A run of the same worktree that waits for the work folder of a run held back does not time out: the time does not count,
/// and it goes on once it has the folder, here as the first run is stopped.
#[test]
fn a_run_behind_a_held_back_run_s_work_folder_waits_past_its_bound() {
    let case = critical_client_case("critical-hold-key");
    let marker = measuring(&case, HOST);
    let gate = |log: &'static str, name: &str| {
        let steps = ssh_steps(&case, name, &["ok", "ok"]);
        let extra = [
            "--test-lanes",
            "1",
            "--test-key-wait-ms",
            "1",
            "--test-drain-poll-ms",
            "20",
            "--test-heartbeat-ms",
            "50",
            "--builder",
            HOST,
        ];
        let tuned = Tuned {
            extra: &extra,
            ..Tuned::default()
        };
        (
            start(client_gate_tuned(&case, log, &steps, &tuned, &[r".\tool.exe", "out", "ran there"])),
            steps,
        )
    };
    let (first, first_steps) = gate("first.log", "first");
    first.wait_for_stderr(&waits_line(HOST, MEASURED));
    let (second, second_steps) = gate("second.log", "second");
    second.wait_for_stderr_where("two heartbeats past its bound", |said| {
        said.matches("gate: still waiting for this worktree's work folder").count() >= 2
    });
    for steps in [&first_steps, &second_steps] {
        assert_eq!(calls(steps), Vec::<String>::new(), "no call while the marker stands");
    }
    first.kill();
    second.wait_for_stderr(&waits_line(HOST, MEASURED));
    drop(marker);
    let second = second.finish();
    assert_ran_there(&second);
    let line = "gate: still waiting for the worktree's key: a measuring run holds a builder, so this time does not count";
    assert!(has_line_once(&second.stderr, line), "{second:?}");
    assert!(!second.stderr.contains("its drain or a pending gate push"), "{second:?}");
    assert_eq!(calls(&second_steps), ["preflight", "run"]);
}

/// Sends the case's `*tool*` commands, those of a commit's hooks too, to `mac-1`, then to `host`.
fn route_hooks(case: &Case) {
    let routing = json!({
        "host": HOST,
        "repos": { repo(case): ["*tool*"] },
        "hooks": [repo(case)],
        "builders": [{ "host": MAC, "os": "macos", "root": "/m", "repos": { repo(case): ["*tool*"] } }],
    });
    write_remote_json(case, &routing.to_string());
}

/// Starts a gate in the hooks of a heavy commit run ([`in_hooks`]), routed as [`route_hooks`] says, through the scripted
/// client of `steps` with `extra`, its log `inner.log`; returns that log once both ended.
fn hook_gate(case: &Case, steps: &[&str], extra: &[&str]) -> String {
    route_hooks(case);
    let steps = shown(&stub(case, steps));
    in_hooks(case, &routed_words("inner.log", &steps, extra, &[r".\tool.exe", "out", "ran here"]), &[])
}

/// Runs a gate of `words`, logging to `inner.log`, in the hooks of a heavy commit run, which holds the heavy pool's one slot,
/// with the variables `env`; returns that log once both ended.
fn in_hooks(case: &Case, words: &[&str], env: &[(OsString, OsString)]) -> String {
    write_counts(&case.root(), r#"{"v":1,"heavy":1}"#);
    copy_tool(case, "git.exe");
    let (pid_file, release) = (case.folder().join("inner.pid"), case.folder().join("outer.release"));
    let (pid_text, release_text) = (shown(&pid_file), shown(&release));
    let mut command = vec![r".\git.exe", "commit", "spawn-pid", &pid_text, &release_text, GATE];
    command.extend(words);
    let mut outer = case.gate(&heavy_words("outer.log", &[], &command));
    outer.envs(env.iter().map(|(name, value)| (name, value))).env("GIT_INDEX_FILE", "x");
    let outer = start(outer);
    let (inner, _) = first_event(case, &pid_file);
    assert_eq!(inner.ended(), 0);
    let_go(&release);
    assert_eq!(outer.finish().code, Some(0));
    log_texts(&case.folder().join("inner.log"))
}

/// The run that holds the work folder waits behind a measuring run for as long as that lasts, which the commit's clock does
/// not: its gate's bound ends that wait and it runs here.
#[test]
fn a_gate_in_a_commit_s_hooks_ends_its_wait_for_the_work_folder_of_a_held_back_run_and_runs_here() {
    let case = critical_client_case("critical-hold-hook-key");
    let routing = json!({ "host": HOST, "slots": 2, "repos": { repo(&case): ["*tool*"] }, "hooks": [repo(&case)] });
    write_remote_json(&case, &routing.to_string());
    let marker = measuring(&case, HOST);
    let steps = ssh_steps(&case, "first", &["ok", "ok"]);
    let first = start(client_gate(&case, "first.log", &steps, &[r".\tool.exe", "out", "ran there"]));
    first.wait_for_stderr(&waits_line(HOST, MEASURED));

    let steps = ssh_steps(&case, "inner", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100"],
        ..Tuned::default()
    };
    let gate = client_gate_tuned(&case, "inner.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]);
    let words: Vec<&str> = gate.get_args().map(|word| word.to_str().expect("a word is Unicode")).collect();
    let env = gate.get_envs().filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())));
    let log = in_hooks(&case, &words, &env.collect::<Vec<_>>());
    first.kill();
    drop(marker);

    assert_in_order(&log, &["gate: waiting for this worktree's work folder", "busy; running here", "ran here"]);
    assert!(!log.contains("this time does not count"), "{log}");
    assert_eq!(calls(&steps), Vec::<String>::new());
}

/// Every pool is full of runs that wait for a measuring run: a commit's gate waits its short budget for a slot and runs here.
#[test]
fn a_gate_in_a_commit_s_hooks_ends_its_wait_for_a_pool_full_of_held_back_runs_and_runs_here() {
    let case = routed_case("critical-hold-hook-pool");
    route_hooks(&case);
    let waiters = [MAC, HOST].map(|host| slot_holding_waiter(&case, host));
    let counting = counting(&case);
    let extra = ["--test-remote-wait-ms", "200", "--test-poll-ms", "20"];
    let log = hook_gate(&case, &runs_there(&counting), &extra);
    for waiter in waiters {
        waiter.kill();
    }

    assert_in_order(
        &log,
        &["gate: waiting for a remote slot on mac-1 or builder", "full; running here", "ran here"],
    );
    assert_eq!(counted(&case), Vec::<Value>::new());
}

#[test]
fn a_gate_in_a_commit_s_hooks_tries_another_builder_then_waits_its_short_budget_and_runs_here() {
    let case = routed_case("critical-hold-hook-elsewhere");
    let marker = measuring(&case, MAC);
    let counting_steps = counting(&case);
    let log = hook_gate(&case, &runs_there(&counting_steps), &[]);
    assert_eq!(verbs(&counted(&case)), [("run", HOST)], "{log}");
    drop(marker);

    let case = routed_case("critical-hold-hook-here");
    let markers = [MAC, HOST].map(|host| measuring(&case, host));
    let counting_steps = counting(&case);
    let log = hook_gate(
        &case,
        &runs_there(&counting_steps),
        &["--test-remote-wait-ms", "200", "--test-drain-poll-ms", "20"],
    );
    drop(markers);
    assert!(log.contains("ran here") && log.contains(&waits_line(MAC, MEASURED)), "{log}");
    assert!(!log.contains("not run"), "{log}");
    assert_eq!(counted(&case), Vec::<Value>::new());
}

/// A light run a local critical request sent to a builder: another builder takes it, or it goes back to its wait here,
/// waiting for no hold.
#[test]
fn a_light_run_rerouted_by_a_local_critical_run_tries_another_builder_or_goes_back_to_its_wait() {
    for (name, held) in [
        ("critical-hold-rerouted-elsewhere", &[MAC][..]),
        ("critical-hold-rerouted-back", &[MAC, SECOND_MAC, HOST]),
    ] {
        let case = critical_case(name);
        write_counts(&case.root(), r#"{"v":1,"heavy":1,"light":3}"#);
        let mut routing: Value = json!({
            "host": HOST, "slots": 2, "repos": { repo(&case): ["*tool*"] }, "builders": [],
        });
        routing["builders"] = json!([MAC, SECOND_MAC].map(|host| json!({
            "host": host, "os": "macos", "root": "/m", "slots": 2, "repos": { repo(&case): ["*tool*"] },
        })));
        write_remote_json(&case, &routing.to_string());
        seed_faster_here(&case, &[r".\tool.exe", "out", "ran here"], &[MAC, SECOND_MAC, HOST], 1.0, 100.0);
        let (go, light_go) = (case.folder().join("go"), case.folder().join("light-go"));
        let (go_word, light_word) = (shown(&go), shown(&light_go));
        let critical = case.start(&critical_words(
            "critical.log",
            &["--test-poll-ms", "20"],
            &[FAKE_TOOL, "wait", &go_word, "exit", "0"],
        ));
        critical.wait_for_journal_event("take");
        let local = ["--local", LOCAL_REASON[0], LOCAL_REASON[1]];
        let lights = ["light-0.log", "light-1.log"].map(|log| {
            let light = case.start(&run_words(log, &local, &[FAKE_TOOL, "wait", &light_word, "exit", "0"]));
            light.wait_for_journal_event("take");
            light
        });
        let markers: Vec<fs::File> = held.iter().map(|host| measuring(&case, host)).collect();
        let counting = counting(&case);
        let steps = shown(&stub(&case, &runs_there(&counting)));
        let mut before = vec!["--test-remote-client", steps.as_str(), "--test-poll-ms", "20"];
        before.extend(GIT_HANG_GUARDS);
        let running = case.start(&run_words("out.log", &before, &[r".\tool.exe", "out", "ran here"]));
        let back = held.len() == 3;
        if back {
            running.wait_for_stderr("; running here");
        }
        let (elsewhere, waiting) = if back { (None, Some(running)) } else { (Some(running.finish()), None) };
        let_go(&light_go);
        for light in lights {
            assert_eq!(light.finish().code, Some(0));
        }
        let_go(&go);
        assert_eq!(critical.finish().code, Some(0));
        drop(markers);
        if let Some(outcome) = elsewhere {
            assert_ran_there(&outcome);
            assert_eq!(counted(&case).len(), 1, "{outcome:?}");
            assert_ne!(verbs(&counted(&case)), [("run", MAC)]);
        }
        if let Some(running) = waiting {
            // Its one ask is made: it runs here once it has a light slot, never having called or waited for a builder.
            let outcome = running.finish();
            assert_eq!(outcome.code, Some(0), "{outcome:?}");
            assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
            assert!(!outcome.stderr.contains("gate: waiting for mac-1"), "{outcome:?}");
            assert_eq!(counted(&case), Vec::<Value>::new());
        }
    }
}

#[test]
fn a_warm_up_whose_builder_a_measuring_run_holds_ends_refused_with_no_call() {
    let case = routed_case("critical-hold-warm");
    let routing = json!({ "host": HOST, "repos": { repo(&case): ["*tool*"] }, "warmup": [repo(&case)] });
    write_remote_json(&case, &routing.to_string());
    fs::create_dir_all(case.folder().join(".gate")).expect("the .gate folder can be made");
    fs::write(
        case.folder().join(".gate").join("warmup.toml"),
        "commands = [['./tool.exe', 'exit', '0']]\n",
    )
    .expect("the file can be written");
    let marker = measuring(&case, HOST);
    let (root, steps) = (shown(&case.root()), shown(&stub(&case, &[&counting(&case), "warmed"])));
    let mut words = vec!["warm", "--state-dir", &root, "--test-remote-client", &steps];
    words.extend(GIT_HANG_GUARDS);
    let outcome = finish(case.gate(&words));
    drop(marker);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = format!("gate: warm-up of builder failed: the builder is held for a measuring run of {MEASURED}");
    assert!(has_line_once(&outcome.stderr, &line), "{outcome:?}");
    assert_eq!(counted(&case), Vec::<Value>::new());
}
