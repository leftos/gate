//! A critical run that holds a builder (`--slot critical --alone` with `--builder` or `--os`): where it goes, how it waits
//! for the builder to empty, what it takes of this PC, and how it ends when it did not run.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

use crate::nesting::{marked, test_marker};
use crate::remote_client::{Tuned, client_case, client_gate, client_gate_tuned, fallbacks};
use crate::routing::{
    CONTROL_C_EXIT, GIT_HANG_GUARDS, HOST, MAC, SECOND_MAC, assert_refusal_journaled, has_line, has_line_once, has_ticket, held_builder_slot,
    hold_marker, hosts, let_go, names, own, polled_until, repo, routed_case, routed_words, stub,
};
use crate::support::{
    Case, Go, LOCAL_REASON, Outcome, Running, assert_in_order, calls, critical_words, finish, heavy_words, shown, ssh_steps, start, write_remote_json,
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

/// The calls the case's scripted client counted; none before the first.
fn counted(case: &Case) -> Vec<Value> {
    fs::read_to_string(case.folder().join("calls.jsonl")).map_or_else(
        |_| Vec::new(),
        |text| text.lines().map(|line| serde_json::from_str(line).expect("a call is JSON")).collect(),
    )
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
    assert!(has_line_once(&outcome.stderr, HELD), "{outcome:?}");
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
fn a_run_call_refused_going_goes_back_to_the_wait() {
    let case = critical_case("critical-builder-run-call");
    let steps = [
        &counting(&case),
        &format!("refuse-at 1 going {ONE_GOING}"),
        &format!("refuse-at 3 going {TWO_GOING}"),
        "out ran there",
        "status 0",
    ];
    let outcome = holding(&case, &steps, &["--builder", MAC]).finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let calls = counted(&case);
    assert_eq!(verbs(&calls), [("run", MAC), ("poll", MAC), ("run", MAC), ("poll", MAC), ("run", MAC)]);
    assert_one_session(&calls);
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

#[test]
fn an_ordinary_run_a_held_builder_refuses_waits_and_falls_back_as_from_a_full_one() {
    let case = critical_case("critical-builder-ordinary");
    let refusals: Vec<String> = (1..=3).map(|call| format!("refuse-at {call} critical {HELD}")).collect();
    let counting = counting(&case);
    let mut steps = vec![counting.as_str()];
    steps.extend(refusals.iter().map(String::as_str));
    steps.extend(["out ran there", "status 0"]);
    let steps = shown(&stub(&case, &steps));
    let words = routed_words(
        "waits.log",
        &steps,
        &["--builder", MAC, "--test-drain-poll-ms", "20"],
        &[r".\tool.exe", "out", "ran here"],
    );
    let outcome = finish(case.gate(&words));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        has_line_once(&outcome.stderr, "gate: waiting for a slot on the builder mac-1 (its slots are all held)"),
        "{outcome:?}"
    );
    let calls = counted(&case);
    assert_eq!(verbs(&calls), [("run", MAC), ("poll", MAC), ("poll", MAC), ("poll", MAC), ("run", MAC)]);
    assert!(calls.iter().all(|call| call["critical"] == false), "{calls:#?}");

    let steps = shown(&stub(&case, &["refuse critical"]));
    let running = case.start(&routed_words(
        "falls.log",
        &steps,
        &["--test-remote-wait-ms", "1"],
        &[r".\tool.exe", "out", "ran here"],
    ));
    let pid = running.id();
    let outcome = running.finish();
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert!(has_line(&outcome.stderr, "gate: remote mac-1 critical; trying mac-2"), "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["critical"; 3]);
}
