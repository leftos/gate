//! The request the gate resolves, seen through `--test-print-request`: the absolute log, the defaults, and the state
//! root chosen from `--state-dir`, then `GATE_STATE_DIR`.

use std::fs;

use serde_json::{Value, json};

use crate::support::{Case, finish, print_run, shown};

fn assert_root_hash(request: &Value) {
    let hash = request["rootHash"].as_str().expect("a non-default root has a hash");
    assert_eq!(hash.len(), 8, "{hash}");
    assert!(
        hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "{hash} is lower-case hex"
    );
}

#[test]
fn print_request_shows_the_new_cli_request() {
    let case = Case::new("print_request_shows_the_new_cli_request");
    let outcome = case.run(&print_run(&["cmd", "/c", "echo hi"]));
    let request = outcome.request();

    assert_root_hash(&request);
    let test_seams = json!({
        "sampleMs": null,
        "heartbeatMs": null,
        "pollMs": null,
        "drainPollMs": null,
        "stallMs": null,
        "stallFromOutput": false,
        "loadWindowMs": null,
        "interruptAfterSamples": null,
        "interruptQueued": false,
        "interruptBeforeKey": false,
        "interruptBeforeLater": false,
        "interruptAfterFallback": false,
        "samplerFail": false,
        "diagnosticsFail": false,
        "remoteClient": null,
        "remoteWaitMs": null,
        "holdWaitMs": null,
        "keyWaitMs": null,
        "gitLimitMs": null,
        "gitDrainMs": null,
        "remoteSnapshot": false,
        "remoteTransport": null,
        "remoteSsh": null,
        "remoteRetryPauseMs": null,
        "remoteBoundMs": null,
        "remoteInterruptAt": null,
        "remoteWatchCall": null,
        "remoteTimeoutMs": null,
        "remoteBackstopMs": null,
        "remoteCutFromLine": null,
        "remoteOutputsBudgetBytes": null,
        "remoteInputsBudgetBytes": null,
        "remoteLfsBudgetBytes": null,
        "ownStartFails": false,
        "parentJobTrusted": false,
        "jobBreakaway": false,
        "hiddenDesktopFails": false,
    });
    let expected = json!({
        "mode": "run",
        "slot": "heavy",
        "timeout": 5,
        "timeoutAuto": false,
        "log": shown(&case.folder().join("out.log")),
        "stall": 120,
        "tail": 20,
        "noMarkers": false,
        "local": false,
        "builder": null,
        "os": null,
        "desktopHidden": false,
        "godot": null,
        "lock": null,
        "reason": null,
        "bringTracked": [],
        "env": [],
        "cd": null,
        "stateDir": shown(&case.root()),
        "defaultRoot": false,
        "rootHash": request["rootHash"],
        "command": ["cmd", "/c", "echo hi"],
        "testSeams": test_seams,
    });
    assert_eq!(outcome.stdout, format!("{expected}\n"), "the keys come in the published order");
    the_seams_given_are_printed(&case);
}

#[test]
fn print_request_shows_an_auto_ceiling_by_its_floor() {
    let case = Case::new("print_request_shows_an_auto_ceiling_by_its_floor");
    let mut words = print_run(&["cmd"]);
    words[4] = "auto:900";

    let request = case.run(&words).request();

    assert_eq!((&request["timeout"], &request["timeoutAuto"]), (&json!(900), &json!(true)), "{request}");
}

#[test]
fn print_request_shows_slot_none() {
    let case = Case::new("print_request_shows_slot_none");
    let mut words = print_run(&["cmd"]);
    words[2] = "none";

    assert_eq!(case.run(&words).request()["slot"], "none");
}

#[test]
fn print_request_shows_the_reason_as_given() {
    let case = Case::new("print_request_shows_the_reason_as_given");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--reason", "why"]);

    assert_eq!(case.run(&words).request()["reason"], "why");
}

#[test]
fn print_request_shows_the_lock() {
    let case = Case::new("print_request_shows_the_lock");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--lock", "mac-signing"]);

    assert_eq!(case.run(&words).request()["lock"], "mac-signing");
    assert_eq!(case.run(&print_run(&["cmd"])).request()["lock"], json!(null), "no lock is null");
}

#[test]
fn print_request_shows_the_os_in_lower_case() {
    let case = Case::new("print_request_shows_the_os_in_lower_case");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--os", "MacOS"]);

    assert_eq!(case.run(&words).request()["os"], "macos");
}

#[test]
fn print_request_shows_the_godot_option() {
    let case = Case::new("print_request_shows_the_godot_option");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--godot", "4.8.0"]);

    assert_eq!(case.run(&words).request()["godot"], "4.8.0");
    assert_eq!(case.run(&print_run(&["cmd"])).request()["godot"], json!(null), "no version is null");
}

#[test]
fn print_request_shows_cd_as_given() {
    let case = Case::new("print_request_shows_cd_as_given");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--cd", r"..\other"]);

    assert_eq!(case.run(&words).request()["cd"], r"..\other");
}

#[test]
fn print_request_reads_a_relative_log_against_cd() {
    let case = Case::new("print_request_reads_a_relative_log_against_cd");
    fs::create_dir_all(case.folder().join("sub")).expect("the --cd folder can be made");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--cd", "sub"]);

    assert_eq!(case.run(&words).request()["log"], shown(&case.folder().join("sub").join("out.log")));
}

#[test]
fn print_request_keeps_an_absolute_log_with_cd() {
    let case = Case::new("print_request_keeps_an_absolute_log_with_cd");
    fs::create_dir_all(case.folder().join("sub")).expect("the --cd folder can be made");
    let log = shown(&case.folder().join("elsewhere.log"));
    let mut words: Vec<&str> = print_run(&["cmd"]);
    words[6] = &log;
    words.splice(7..7, ["--cd", "sub"]);

    assert_eq!(case.run(&words).request()["log"], log);
}

#[test]
fn print_request_shows_env_pairs_in_order() {
    let case = Case::new("print_request_shows_env_pairs_in_order");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--env", "NuGetAudit=false", "--env=EMPTY="]);

    assert_eq!(case.run(&words).request()["env"], json!([["NuGetAudit", "false"], ["EMPTY", ""]]));
}

#[test]
fn print_request_shows_the_load_window_seam() {
    let case = Case::new("print_request_shows_the_load_window_seam");
    let mut words = print_run(&["cmd"]);
    words.splice(7..7, ["--test-load-window-ms", "250"]);

    assert_eq!(case.run(&words).request()["testSeams"]["loadWindowMs"], json!(250));
}

/// The seams the case's runs give are printed as given.
fn the_seams_given_are_printed(case: &Case) {
    let mut seams = print_run(&["cmd"]);
    seams.splice(
        7..7,
        [
            "--test-remote-client",
            r"steps\client.txt",
            "--test-remote-wait-ms",
            "5",
            "--test-git-limit-ms",
            "7",
            "--test-git-drain-ms",
            "8",
            "--test-remote-snapshot",
            "--test-job-breakaway",
            "--test-hidden-desktop-fails",
        ],
    );
    let request = case.run(&seams).request();
    assert_eq!(
        (
            &request["testSeams"]["remoteClient"],
            &request["testSeams"]["remoteWaitMs"],
            &request["testSeams"]["gitLimitMs"],
            &request["testSeams"]["remoteSnapshot"],
        ),
        (&json!(r"steps\client.txt"), &json!(5), &json!(7), &json!(true))
    );
    assert_eq!(request["testSeams"]["gitDrainMs"], json!(8));
    assert_eq!(request["testSeams"]["jobBreakaway"], json!(true));
    assert_eq!(request["testSeams"]["hiddenDesktopFails"], json!(true));
    // The snapshot-only client and the Rust client's transport are refused together, so the transport's seams are
    // printed by a run of their own.
    let mut seams = print_run(&["cmd"]);
    seams.splice(
        7..7,
        [
            "--test-remote-transport",
            r"local:target\builder",
            "--test-remote-ssh",
            "fake-ssh.exe",
            "--test-remote-retry-pause-ms",
            "9",
            "--test-remote-bound-ms",
            "11",
            "--test-remote-interrupt-at",
            "run",
            "--test-remote-watch-call",
            "push",
            "--test-remote-timeout-ms",
            "13",
            "--test-remote-cut-from-line",
            "dumped",
        ],
    );
    let request = case.run(&seams).request();
    assert_eq!(
        (
            &request["testSeams"]["remoteTransport"],
            &request["testSeams"]["remoteSsh"],
            &request["testSeams"]["remoteRetryPauseMs"],
            &request["testSeams"]["remoteBoundMs"],
            &request["testSeams"]["remoteInterruptAt"],
        ),
        (
            &json!(r"local:target\builder"),
            &json!("fake-ssh.exe"),
            &json!(9),
            &json!(11),
            &json!("run")
        )
    );
    assert_eq!(
        (&request["testSeams"]["remoteWatchCall"], &request["testSeams"]["remoteTimeoutMs"]),
        (&json!("push"), &json!(13))
    );
    assert_eq!(request["testSeams"]["remoteCutFromLine"], json!("dumped"));
}

#[test]
fn print_request_shows_the_stop_tree_request() {
    let case = Case::new("print_request_shows_the_stop_tree_request");
    let stop = case.run(&["stop-tree", "--test-print-request", "123"]).request();

    assert_root_hash(&stop);
    assert_eq!(
        stop,
        json!({
            "mode": "stop-tree",
            "pid": 123,
            "stateDir": shown(&case.root()),
            "defaultRoot": false,
            "rootHash": stop["rootHash"],
        })
    );
}

#[test]
fn default_root_is_recognised_through_dots_and_doubled_separators() {
    let case = Case::new("default_root_through_dots");
    let mut command = case.gate_without_state_dir(&["stop-tree", "--test-print-request", "1"]);
    let local_app_data = format!(r"{}\appdata\..\appdata\\local", case.root().display());
    command.env("LOCALAPPDATA", &local_app_data);

    let request = finish(command).request();

    assert_eq!(
        request["stateDir"],
        shown(&case.root().join("appdata").join("local").join("gate").join("v1"))
    );
    assert_eq!(request["defaultRoot"], true, "LOCALAPPDATA {local_app_data}");
    assert_eq!(request["rootHash"], Value::Null);
}

#[test]
fn state_dir_flag_beats_env() {
    let case = Case::new("state_dir_flag_beats_env");
    let other = Case::new("state_dir_flag_beats_env_other");
    let mut command = case.gate(&print_run(&["cmd"]));
    command.env("GATE_STATE_DIR", other.root());

    let request = finish(command).request();

    assert_eq!(request["stateDir"], shown(&case.root()));
}

#[test]
fn state_dir_env_used_without_flag() {
    let case = Case::new("state_dir_env_used_without_flag");
    let mut command = case.gate_without_state_dir(&print_run(&["cmd"]));
    command.env("GATE_STATE_DIR", case.root());

    let request = finish(command).request();

    assert_eq!(request["stateDir"], shown(&case.root()));
    assert_eq!(request["defaultRoot"], false);
    assert_root_hash(&request);
}
