//! Later work folders of one worktree, installs and sends that overlap, and what a run declares it brings back.

use gate_router::{DECLARED_NO_OUTPUTS_LINE, DROPPED_NO_BUILD_LINE, repo_name};
use serde_json::json;
use std::fs;

use super::client::{
    BIN, BUSY_LINE, PC_SDKS_ANSWERING, Tuned, builder_ref, client_case, client_case_of, client_gate, client_gate_tuned, fallbacks, finish_with_pid,
    outputs_case, own, pending_marker, plant_outputs_from,
};
use super::outputs_fixtures::{SENT_DLL, SENT_TEST, build_not_sent, sent_build_case, worktree_text};
use super::repo::HOST;
use super::runs::{
    KEY_WAITING, KEY_WAITING_UNCLAIMED, KEY_WAITING_WARM_UP, PATIENT, base_key, held_run, held_warm_up, last_request, park_reached, taken_key,
    worktree_waiting,
};
use crate::support::{Case, Go, assert_in_order, calls, finish, hold_folder_mutex, shown, ssh_steps, start, write_remote_json};

#[test]
fn three_routed_runs_of_one_worktree_that_bring_no_outputs_each_run_in_a_work_folder_of_their_own() {
    let case = client_case_of("client-lanes", 3);
    let gos = [1, 2].map(|lane| Go(case.folder().join("ssh").join(format!("go-{lane}"))));
    let (first, first_steps) = held_run(&case, "first", &gos[0]);
    let (second, second_steps) = held_run(&case, "second", &gos[1]);
    let third_steps = ssh_steps(&case, "third", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };

    let (third_pid, third) = finish_with_pid(client_gate_tuned(
        &case,
        "third.log",
        &third_steps,
        &tuned,
        &[r".\tool.exe", "out", "third"],
    ));
    for go in &gos {
        fs::write(go.path(), "").expect("the go file can be made");
    }
    let (first_pid, second_pid) = (first.id(), second.id());
    let (first, second) = (first.finish(), second.finish());

    let runs = [
        (&first, &first_steps, first_pid),
        (&second, &second_steps, second_pid),
        (&third, &third_steps, third_pid),
    ];
    for (outcome, steps, pid) in runs {
        assert_eq!(outcome.code, Some(0), "{outcome:?}");
        assert!(!outcome.stderr.contains(BUSY_LINE), "{outcome:?}");
        assert!(!outcome.stderr.contains(KEY_WAITING), "a free work folder is no wait: {outcome:?}");
        assert_eq!(calls(steps), ["preflight", "run"], "{outcome:?}");
        assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "{outcome:?}");
    }
    let key = base_key(&case);
    let work = case.folder().join("builder").join("work");
    for folder in [key.clone(), format!("{key}-2"), format!("{key}-3")] {
        assert!(work.join(&folder).is_dir(), "the builder holds the work folder {folder}");
    }
    for lane in [2, 3] {
        assert!(
            !builder_ref(&case, &format!("refs/gate/{key}-{lane}")).is_empty(),
            "lane {lane} has its snapshot ref"
        );
    }
}

#[test]
fn a_fourth_routed_run_of_one_worktree_takes_the_first_work_folder_let_go() {
    let case = client_case_of("client-lanes-fourth", 3);
    let gos = [1, 2, 3].map(|lane| Go(case.folder().join("ssh").join(format!("go-{lane}"))));
    let (first, _) = held_run(&case, "first", &gos[0]);
    let (second, _) = held_run(&case, "second", &gos[1]);
    let (third, _) = held_run(&case, "third", &gos[2]);
    let fourth_steps = ssh_steps(&case, "fourth", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let fourth = start(client_gate_tuned(
        &case,
        "fourth.log",
        &fourth_steps,
        &tuned,
        &[r".\tool.exe", "out", "fourth"],
    ));
    let pid = fourth.id();
    fourth.wait_for_stderr(KEY_WAITING);

    fs::write(gos[1].path(), "").expect("the go file can be made");
    let second = second.finish();
    let fourth = fourth.finish();
    for go in [&gos[0], &gos[2]] {
        fs::write(go.path(), "").expect("the go file can be made");
    }
    let (first, third) = (first.finish(), third.finish());

    assert_eq!(
        (first.code, second.code, third.code),
        (Some(0), Some(0), Some(0)),
        "{first:?}\n{second:?}\n{third:?}"
    );
    assert_eq!(fourth.code, Some(0), "{fourth:?}");
    assert!(!fourth.stderr.contains(BUSY_LINE), "{fourth:?}");
    assert_eq!(calls(&fourth_steps), ["preflight", "run"]);
    let own = own(&case, pid);
    assert_eq!(fallbacks(&own), Vec::<&str>::new(), "{own:#?}");
    let take = own.iter().find(|event| event["event"] == "take").expect("the run took a remote slot");
    assert_eq!(
        take["key"],
        format!("{}-2", base_key(&case)).as_str(),
        "the second work folder was let go first: {own:#?}"
    );
}

#[test]
fn a_routed_run_that_brings_outputs_back_keeps_its_one_work_folder_and_falls_back_busy() {
    let case = outputs_case("client-lanes-outputs", &BIN);
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100"],
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[KEY_WAITING_UNCLAIMED, BUSY_LINE]);
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "the run made no ssh call");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
}

/// An [`outputs_case`] bringing back [`BIN`] whose routing file lists the commands with the word `listed` in `noOutputs`.
fn declared_case(name: &str) -> Case {
    let case = outputs_case(name, &BIN);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST, "slots": 2, "repos": { &repo: ["*tool*"] }, "outputs": { &repo: BIN }, "noOutputs": { &repo: ["*tool* out listed*"] },
    });
    write_remote_json(&case, &routing.to_string());
    case
}

#[test]
fn a_command_declared_to_bring_nothing_back_takes_a_later_work_folder_and_leaves_no_marker() {
    let case = declared_case("client-lanes-declared");
    let key = base_key(&case);
    let held = hold_folder_mutex(&case, &key);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    // A run that kept the one folder would fall back busy at once rather than wait out its own bound.
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100"],
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "listed"]));

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == DECLARED_NO_OUTPUTS_LINE), "{outcome:?}");
    assert!(!outcome.stderr.contains(BUSY_LINE), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    assert_eq!(taken_key(&case, pid), format!("{key}-2").as_str(), "{outcome:?}");
    assert!(
        !pending_marker(&case).exists(),
        "the marker stands for the worktree's own work folder alone: {outcome:?}"
    );
}

/// A run that brings `bin` back installs over the build another run is sending: the install waits until the send has read
/// that build, so the builder gets the files the send's manifest names.
#[test]
fn an_install_waits_for_a_send_that_reads_this_pc_s_build() {
    let case = sent_build_case("client-install-behind-send", None);
    let go = Go(case.folder().join("ssh").join("go"));
    let park = Go(case.folder().join("ssh").join("park"));
    let parked = format!("send-packing:{}", shown(park.path()));
    let install_steps = ssh_steps(&case, "install", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let send_steps = ssh_steps(&case, "send", &["ok"; 4]);
    let install_tuned = Tuned {
        extra: &[&PATIENT[..], &PC_SDKS_ANSWERING].concat(),
        ..Tuned::default()
    };
    let send_tuned = Tuned {
        extra: &[&PATIENT[..], &PC_SDKS_ANSWERING, &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };

    // The run that brings outputs back keeps the worktree's own work folder, so it starts first and the send's takes the
    // second.
    let builds = [r".\tool.exe", "write", SENT_DLL, "the builder's build"];
    let install = start(client_gate_tuned(&case, "install.log", &install_steps, &install_tuned, &builds));
    install.wait_until("the installing run's run call", || calls(&install_steps).len() == 2);
    let send = start(client_gate_tuned(&case, "send.log", &send_steps, &send_tuned, &SENT_TEST));
    send.wait_until("the send's pack", || park_reached(&park).exists());
    fs::write(go.path(), "").expect("the go file can be made");
    install.wait_for_stderr(&worktree_waiting(&case));
    assert_eq!(worktree_text(&case, SENT_DLL), "the PC's build", "the install moved nothing yet");
    fs::write(park.path(), "").expect("the go file can be made");
    let (install, send) = (install.finish(), send.finish());

    assert_eq!((install.code, send.code), (Some(0), Some(0)), "{install:?}\n{send:?}");
    assert_in_order(&install.stderr, &["gate: installing outputs", &worktree_waiting(&case)]);
    assert!(!send.stderr.contains(DROPPED_NO_BUILD_LINE), "the send landed: {send:?}");
    assert_eq!(calls(&send_steps), ["preflight", "inputs", "inputs", "run"], "{send:?}");
    let sent = case
        .folder()
        .join("builder")
        .join("work")
        .join(format!("{}-2", base_key(&case)))
        .join(SENT_DLL);
    assert_eq!(
        fs::read_to_string(&sent).ok().as_deref(),
        Some("the PC's build"),
        "the builder holds the build whose hashes the manifest names"
    );
    assert_eq!(
        worktree_text(&case, SENT_DLL),
        "the builder's build",
        "the install went on once the send had read it"
    );
}

/// A send holds the worktree for its reads alone, never while the builder answers its diff: another run's install goes on
/// meanwhile, and the send, whose files it changed, then takes the drop.
#[test]
fn an_install_goes_on_while_a_send_waits_for_the_builder_s_diff() {
    let case = sent_build_case("client-install-beside-diff", None);
    let install_go = Go(case.folder().join("ssh").join("go-install"));
    let diff_go = Go(case.folder().join("ssh").join("go-diff"));
    let install_steps = ssh_steps(&case, "install", &["ok", &format!("hold {}", shown(install_go.path())), "ok"]);
    let send_steps = ssh_steps(&case, "send", &["ok", &format!("hold {}", shown(diff_go.path())), "ok"]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &PC_SDKS_ANSWERING].concat(),
        ..Tuned::default()
    };

    // The run that brings outputs back keeps the worktree's own work folder, so it starts first.
    let builds = [r".\tool.exe", "write", SENT_DLL, "the builder's build"];
    let install = start(client_gate_tuned(&case, "install.log", &install_steps, &tuned, &builds));
    install.wait_until("the installing run's run call", || calls(&install_steps).len() == 2);
    let send = start(client_gate_tuned(&case, "send.log", &send_steps, &tuned, &SENT_TEST));
    send.wait_until("the send's diff call", || calls(&send_steps).len() == 2);
    fs::write(install_go.path(), "").expect("the go file can be made");
    let install = install.finish();
    assert_eq!(calls(&send_steps), ["preflight", "inputs"], "the diff is still held");
    fs::write(diff_go.path(), "").expect("the go file can be made");
    let send = send.finish();

    assert_eq!((install.code, send.code), (Some(0), Some(0)), "{install:?}\n{send:?}");
    assert!(!install.stderr.contains("gate: remote waiting for the worktree"), "{install:?}");
    assert_eq!(worktree_text(&case, SENT_DLL), "the builder's build", "the install went on");
    assert!(send.stderr.contains(DROPPED_NO_BUILD_LINE), "the send's files changed: {send:?}");
    assert_eq!(calls(&send_steps), ["preflight", "inputs", "run"], "nothing was put: {send:?}");
    assert!(build_not_sent(&case, "send.log", "changed after it was hashed"), "{send:?}");
}

/// Whether a run's stderr `text` says it waits for the worktree, or that its sync-back or the run ended.
fn waited_or_ended(text: &str, waiting: &str) -> bool {
    text.contains(waiting) || text.contains("gate: sync-back from builder ended in ") || text.contains("gate: FAILED")
}

/// A sync-back holds the worktree for its checks and writes alone, never while the builder sends the back commit:
/// another run of the worktree syncs back meanwhile, and both runs' changes are applied.
#[test]
fn a_run_syncs_back_while_another_s_fetch_is_held() {
    let case = client_case("client-sync-back-beside-fetch");
    let go = Go(case.folder().join("ssh").join("go"));
    let first_steps = ssh_steps(&case, "first", &["ok", "ok", "ok", "ok", &format!("hold {}", shown(go.path()))]);
    let second_steps = ssh_steps(&case, "second", &["ok"; 5]);
    let tuned = Tuned {
        kind: "local-ssh",
        extra: &PATIENT,
        ..Tuned::default()
    };
    let waiting = worktree_waiting(&case);

    let marks = |name| [r".\tool.exe", "mark", name];
    let first = start(client_gate_tuned(&case, "first.log", &first_steps, &tuned, &marks("first.txt")));
    first.wait_until("the first run's fetch", || calls(&first_steps).len() == 5);
    let second = start(client_gate_tuned(&case, "second.log", &second_steps, &tuned, &marks("second.txt")));
    second.wait_for_stderr_where("the second run's end or its wait", |text| waited_or_ended(text, &waiting));
    fs::write(go.path(), "").expect("the go file can be made");
    let (first, second) = (first.finish(), second.finish());

    assert!(!second.stderr.contains(&waiting), "the second run waits for no fetch: {second:?}");
    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?}\n{second:?}");
    for name in ["first.txt", "second.txt"] {
        assert!(case.folder().join(name).exists(), "{name} is applied: {first:?}\n{second:?}");
    }
}

/// A run of the case `name` whose ssh call after the steps `before` is held, beside another of its worktree whose
/// command ends meanwhile: the other run syncs back without a wait, and both runs' changes are applied.
fn synced_back_beside_a_held_send(name: &str, before: &[&str]) {
    let case = client_case(name);
    let command_go = Go(case.folder().join("ssh").join("go-command"));
    let send_go = Go(case.folder().join("ssh").join("go-send"));
    let ending_steps = ssh_steps(&case, "ending", &["ok", "ok", &format!("hold {}", shown(command_go.path())), "ok", "ok"]);
    let held = format!("hold {}", shown(send_go.path()));
    let mut steps = before.to_vec();
    steps.push(&held);
    let parked = steps.len();
    steps.resize(5, "ok");
    let sending_steps = ssh_steps(&case, "sending", &steps);
    let tuned = Tuned {
        kind: "local-ssh",
        extra: &PATIENT,
        ..Tuned::default()
    };
    let waiting = worktree_waiting(&case);

    let marks = |name| [r".\tool.exe", "mark", name];
    let ending = start(client_gate_tuned(&case, "ending.log", &ending_steps, &tuned, &marks("ending.txt")));
    ending.wait_until("the ending run's run call", || calls(&ending_steps).len() == 3);
    let sending = start(client_gate_tuned(&case, "sending.log", &sending_steps, &tuned, &marks("sending.txt")));
    sending.wait_until("the sending run's held call", || calls(&sending_steps).len() == parked);
    fs::write(command_go.path(), "").expect("the go file can be made");
    ending.wait_for_stderr_where("the ending run's end or its wait", |text| waited_or_ended(text, &waiting));
    fs::write(send_go.path(), "").expect("the go file can be made");
    let (ending, sending) = (ending.finish(), sending.finish());

    assert!(!ending.stderr.contains(&waiting), "the ending run waits for no send: {ending:?}");
    assert_eq!((ending.code, sending.code), (Some(0), Some(0)), "{ending:?}\n{sending:?}");
    for name in ["ending.txt", "sending.txt"] {
        assert!(case.folder().join(name).exists(), "{name} is applied: {ending:?}\n{sending:?}");
    }
}

#[test]
fn a_run_syncs_back_while_another_s_preflight_is_held() {
    synced_back_beside_a_held_send("client-sync-back-beside-preflight", &[]);
}

#[test]
fn a_run_syncs_back_while_another_s_push_is_held() {
    synced_back_beside_a_held_send("client-sync-back-beside-push", &["ok"]);
}

/// The record names the builder both runs go to, so the marker alone makes the second run ask for every output.
#[test]
fn a_command_declared_to_bring_nothing_back_marks_the_first_work_folder_and_the_next_pull_asks_for_all() {
    let case = declared_case("client-declared-marker");
    let steps = ssh_steps(&case, "first", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(client_gate(&case, "first.log", &steps, &[r".\tool.exe", "out", "listed"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    assert_eq!(taken_key(&case, pid), base_key(&case).as_str(), "{outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");

    plant_outputs_from(&case, HOST);
    // The run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let next_steps = ssh_steps(&case, "next", &["ok", &fed, "ok"]);
    let next = finish(client_gate(&case, "next.log", &next_steps, &[r".\tool.exe", "out", "pulls"]));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!next.stderr.contains(DECLARED_NO_OUTPUTS_LINE), "{next:?}");
    let request = last_request(&next_steps);
    assert_eq!(request["OutputsFull"], json!(true), "{request}");
}

#[test]
fn a_command_not_declared_in_a_repo_that_declares_others_still_falls_back_busy() {
    let case = declared_case("client-lanes-undeclared");
    let held = hold_folder_mutex(&case, &base_key(&case));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100"],
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[KEY_WAITING_UNCLAIMED, BUSY_LINE]);
    assert_eq!(calls(&steps), Vec::<String>::new(), "the run made no ssh call");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
}

/// A warm-up holds the worktree's own work folder: a run that waits its ceiling waits for that folder as it did, and
/// never goes to a later, cold one.
#[test]
fn a_patient_run_behind_a_warm_up_keeps_to_the_worktree_s_own_work_folder() {
    let case = client_case("client-warm-lane");
    let key = base_key(&case);
    let held = hold_folder_mutex(&case, &key);
    let warm = held_warm_up(&case, &key);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "100"],
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    drop(warm);
    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_in_order(&outcome.stderr, &[KEY_WAITING_WARM_UP, BUSY_LINE]);
    assert_eq!(calls(&steps), Vec::<String>::new(), "the run made no ssh call");
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
    let later = case.folder().join("builder").join("work").join(format!("{key}-2"));
    assert!(!later.exists(), "the run never took a later work folder: {outcome:?}");
}

#[test]
fn a_routed_run_in_a_later_work_folder_journals_that_folder_s_key() {
    let case = client_case("client-lane-journal");
    let key = base_key(&case);
    let held = hold_folder_mutex(&case, &key);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    let own = own(&case, pid);
    assert_eq!(own[0]["key"], key.as_str(), "the queue line comes before the pick: {own:#?}");
    let lane = format!("{key}-2");
    for name in ["take", "release"] {
        let event = own.iter().find(|event| event["event"] == name).expect("the run journalled the event");
        assert_eq!(event["key"], lane.as_str(), "{own:#?}");
    }
}
