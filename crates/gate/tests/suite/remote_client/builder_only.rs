//! Runs only a builder can do (`--lock`, `--godot`) and user tools that must match on the builder.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use gate_router::repo_name;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;

use super::client::{client_case, client_gate, fallbacks, finish_with_pid, own};
use super::repo::HOST;
use super::runs::{FIRST_BUILDER, last_request};
use crate::support::{Case, Outcome, calls, finish, git, log_texts, shown, ssh_steps, write_remote_json};

/// What a `--lock mac-signing` run says after its builder's fallback head when no builder ran it.
const LOCK_NOT_HERE: &str = "; a --lock mac-signing run never runs here";

/// A routed case of the scripted client (`crate::routing::routed_case`) sending its `*tool*` commands to `host`; with
/// `second`, the `builders` entry `builder-a`, a Windows builder, matches them too and is tried first.
fn lock_case(name: &str, second: bool) -> Case {
    let case = crate::routing::routed_case(name);
    if second {
        let repo = crate::routing::repo(&case);
        let routing = json!({
            "host": HOST,
            "repos": { &repo: ["*tool*"] },
            "builders": [{ "host": FIRST_BUILDER, "os": "windows", "repos": { &repo: ["*tool*"] } }],
        });
        write_remote_json(&case, &routing.to_string());
    }
    case
}

/// Runs `.\tool.exe mark <marker> out ran here` in `case` as a routed heavy gate given `options`, its scripted client
/// logging to `log` and taking `steps`: the gate's pid, its outcome and the marker file, which exists only once the
/// command ran here.
fn run_optioned_marking(case: &Case, options: &[&str], log: &str, steps: &[&str]) -> (u32, Outcome, PathBuf) {
    let marker = case.folder().join("marker.txt");
    let stub = shown(&crate::routing::stub(case, steps));
    let marked = shown(&marker);
    let command = [r".\tool.exe", "mark", &marked, "out", "ran here"];
    let words = crate::routing::routed_words(log, &stub, options, &command);
    let running = case.start(&words);
    let pid = running.id();
    (pid, running.finish(), marker)
}

/// [`run_optioned_marking`] of a run holding `--lock mac-signing`.
fn run_locked_marking(case: &Case, log: &str, steps: &[&str]) -> (u32, Outcome, PathBuf) {
    run_optioned_marking(case, &["--lock", "mac-signing"], log, steps)
}

/// The path of the case's one worktree record, `<root>\remote\<key>.worktree`, and what it holds.
fn lock_case_builders(case: &Case) -> (PathBuf, Value) {
    let remote = case.root().join("remote");
    let record = fs::read_dir(&remote)
        .expect("the remote folder can be listed")
        .map(|entry| entry.expect("an entry can be read").path())
        .find(|path| path.extension().is_some_and(|extension| extension == "worktree"))
        .expect("the run wrote its worktree record");
    let written: Value = serde_json::from_str(&fs::read_to_string(&record).expect("the record can be read")).expect("the record is JSON");
    (record, written)
}

#[test]
fn a_lock_run_the_builder_refuses_never_runs_here() {
    let case = lock_case("client-lock-refused", false);
    let call = case.folder().join("call.json");
    let record = format!("record {}", shown(&call));

    let (pid, outcome, marker) = run_locked_marking(
        &case,
        "out.log",
        &[&record, "err gate: a Windows builder holds no --lock locks", "refuse lock"],
    );

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: a Windows builder holds no --lock locks\n"), "{outcome:?}");
    let line = format!("gate: remote {HOST} lock{LOCK_NOT_HERE}");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(!outcome.stderr.contains("; running here"), "{outcome:?}");
    assert!(!marker.exists(), "the command never ran here: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "the end journals no fallback");
    let recorded: Value = serde_json::from_str(&fs::read_to_string(&call).expect("the client recorded its call")).expect("the record is JSON");
    assert_eq!(recorded["lock"], json!("mac-signing"), "the call carries the lock: {recorded}");
}

#[test]
fn a_lock_refusal_tries_the_next_builder_and_forgets_none() {
    let case = lock_case("client-lock-next-builder", true);
    let (first_on, host_on) = (format!("on {FIRST_BUILDER}"), format!("on {HOST}"));
    let (_, outcome, _) = run_locked_marking(&case, "first.log", &["status 0"]);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let (record, mut written) = lock_case_builders(&case);
    written["builders"] = json!([FIRST_BUILDER, HOST]);
    fs::write(&record, written.to_string()).expect("the record can be rewritten");

    let (pid, outcome, marker) = run_locked_marking(&case, "second.log", &[&first_on, "refuse lock", &host_on, "status 0"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: remote {FIRST_BUILDER} lock; trying {HOST}");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(!outcome.stderr.contains("; running here"), "{outcome:?}");
    assert!(!marker.exists(), "the command never ran here: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["lock"], "the hop is journaled lock");
    let (_, written) = lock_case_builders(&case);
    let builders = written["builders"].as_array().expect("the record lists its builders");
    assert!(builders.contains(&json!(FIRST_BUILDER)), "a lock refusal forgets no builder: {written}");
}

/// A `--godot` run no builder ran ends failed and never runs here, as a `--lock` run does; one given both names its
/// lock.
#[test]
fn a_godot_option_run_the_builder_refuses_never_runs_here() {
    let runs: [(&str, &[&str], &str); 2] = [
        ("client-godot-option-refused", &["--godot", "4.8.0"], "--godot 4.8.0"),
        (
            "client-godot-option-lock-refused",
            &["--godot", "4.8.0", "--lock", "mac-signing"],
            "--lock mac-signing",
        ),
    ];
    for (name, options, named) in runs {
        let case = lock_case(name, false);
        let call = case.folder().join("call.json");
        let record = format!("record {}", shown(&call));

        let (pid, outcome, marker) = run_optioned_marking(&case, options, "out.log", &[&record, "refuse parity"]);

        assert_eq!(outcome.code, Some(1), "{outcome:?}");
        let line = format!("gate: remote {HOST} parity; a {named} run never runs here");
        assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
        assert!(!outcome.stderr.contains("; running here"), "{outcome:?}");
        assert!(!marker.exists(), "the command never ran here: {outcome:?}");
        assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "the end journals no fallback");
        let recorded: Value = serde_json::from_str(&fs::read_to_string(&call).expect("the client recorded its call")).expect("the record is JSON");
        assert_eq!(recorded["godot"], json!("4.8.0"), "the call carries the version: {recorded}");
    }
}

/// A `--godot` run a builder refuses tries the next one, whose call carries the same version.
#[test]
fn a_godot_option_run_carries_its_version_to_the_next_builder() {
    let case = lock_case("client-godot-option-next-builder", true);
    let (first_on, host_on) = (format!("on {FIRST_BUILDER}"), format!("on {HOST}"));
    let (first_call, host_call) = (case.folder().join("a.json"), case.folder().join("host.json"));
    let (first_record, host_record) = (format!("record {}", shown(&first_call)), format!("record {}", shown(&host_call)));
    let steps = [
        first_on.as_str(),
        first_record.as_str(),
        "refuse parity",
        host_on.as_str(),
        host_record.as_str(),
        "status 0",
    ];

    let (pid, outcome, marker) = run_optioned_marking(&case, &["--godot", "4.8.0"], "out.log", &steps);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: remote {FIRST_BUILDER} parity; trying {HOST}");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(!marker.exists(), "the command never ran here: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["parity"], "the hop is journaled parity");
    for call in [first_call, host_call] {
        let recorded: Value = serde_json::from_str(&fs::read_to_string(&call).expect("the client recorded its call")).expect("the record is JSON");
        assert_eq!(recorded["godot"], json!("4.8.0"), "every attempt carries the version: {recorded}");
    }
}

/// The `userTools` path every user-tool case names.
const USER_TOOL: &str = "~/tools/t";

/// A [`client_case`] whose routing file gives its repo the user tool [`USER_TOOL`] for the commands `commands`, with
/// its scratch home, `.tmp\home` in the case folder, which no snapshot sends: the PC and the builder share it, so the
/// record planted there is the builder copy's.
fn user_tool_case(name: &str, commands: &[&str]) -> (Case, PathBuf) {
    let case = client_case(name);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: [] },
        "userTools": { &repo: [{ "path": USER_TOOL, "commands": commands }] },
    });
    write_remote_json(&case, &routing.to_string());
    let home = case.folder().join(".tmp").join("home");
    (case, home)
}

/// The tool folder of [`USER_TOOL`] under `home`, holding two files, made a real git repository's tracked files when
/// `tracked`; the fingerprint of those files by the rule: SHA-256 over each path in byte order, a NUL, its length, a
/// NUL and its bytes.
fn user_tool_files(case: &Case, home: &Path, tracked: bool) -> String {
    let tool = home.join("tools").join("t");
    fs::create_dir_all(tool.join("src")).expect("the tool's folders can be made");
    fs::write(tool.join("cli.ts"), "run\n").expect("a tool file can be written");
    fs::write(tool.join("src").join("lib.ts"), "export {};\n").expect("a tool file can be written");
    if tracked {
        git(case, &["-C", &shown(home), "init", "--quiet"]);
        git(case, &["-C", &shown(home), "add", "tools/t"]);
    }
    let mut hasher = Sha256::new();
    for (path, bytes) in [("cli.ts", "run\n"), ("src/lib.ts", "export {};\n")] {
        hasher.update(format!("{path}\0{}\0{bytes}", bytes.len()).as_bytes());
    }
    hasher.finalize().iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// Writes `fingerprint` as the record of the builder's copy of [`USER_TOOL`] under `home`, as `gate push` writes it.
fn plant_user_tool_record(home: &Path, fingerprint: &str) {
    fs::write(home.join("tools").join("t").join(".installed-from"), format!("{fingerprint} -\n")).expect("the record can be written");
}

/// [`client_gate`] with `USERPROFILE` the scratch `home`, which the stand-in's box inherits.
fn user_tool_gate(case: &Case, home: &Path, steps: &Path) -> Command {
    let mut gate = client_gate(case, "out.log", steps, &[r".\tool.exe", "out", "ran"]);
    gate.env("USERPROFILE", home);
    gate
}

#[test]
fn a_routed_run_whose_builder_copy_of_a_user_tool_matches_routes() {
    let (case, home) = user_tool_case("client-user-tool-matches", &["*tool*"]);
    let fingerprint = user_tool_files(&case, &home, true);
    plant_user_tool_record(&home, &fingerprint);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(user_tool_gate(&case, &home, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: not routed:"), "{outcome:?}");
}

#[test]
fn a_routed_run_whose_builder_copy_of_a_user_tool_differs_stays_here() {
    let (case, home) = user_tool_case("client-user-tool-differs", &["*tool*"]);
    user_tool_files(&case, &home, true);
    plant_user_tool_record(&home, &"0".repeat(64));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(user_tool_gate(&case, &home, &steps));

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    let line = format!("gate: not routed: {HOST}'s copy of {USER_TOOL} differs from this PC's; run gate push");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["tools"], "{outcome:?}");
}

/// A [`user_tool_case`] whose user tool [`USER_TOOL`] is an installed godot-mcp folder, written there with no git:
/// its launcher, `VERSION`, `current` and the version folder `current` names; the fingerprint by the installed rule:
/// SHA-256 over `installed godot-mcp`, a NUL, then for `VERSION` and `current` its name, a NUL, its length, a NUL and
/// its bytes.
fn installed_tool_case(name: &str) -> (Case, PathBuf, String) {
    let (case, home) = user_tool_case(name, &["*tool*"]);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: [] },
        "userTools": { &repo: [{ "path": USER_TOOL, "installed": "godot-mcp", "commands": ["*tool*"] }] },
    });
    write_remote_json(&case, &routing.to_string());
    let tool = home.join("tools").join("t");
    let (version, current) = ("0.42.0+736e8ee\n", "0.42.0-736e8ee\n");
    fs::create_dir_all(tool.join("versions").join("0.42.0-736e8ee")).expect("the version folder can be made");
    for (path, bytes) in [
        (r"versions\0.42.0-736e8ee\godot-mcp.exe", "server"),
        (r"versions\0.42.0-736e8ee\VERSION", version),
        ("godot-mcp.exe", "launcher"),
        ("VERSION", version),
        ("current", current),
    ] {
        fs::write(tool.join(path), bytes).expect("an install file can be written");
    }
    let mut hasher = Sha256::new();
    hasher.update(b"installed godot-mcp\0");
    for (file, bytes) in [("VERSION", version), ("current", current)] {
        hasher.update(format!("{file}\0{}\0{bytes}", bytes.len()).as_bytes());
    }
    let fingerprint = hasher.finalize().iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    (case, home, fingerprint)
}

#[test]
fn a_routed_run_whose_builder_copy_of_an_installed_user_tool_matches_routes() {
    let (case, home, fingerprint) = installed_tool_case("client-installed-tool-matches");
    plant_user_tool_record(&home, &fingerprint);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(user_tool_gate(&case, &home, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: not routed:"), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("userTools cannot be used"),
        "the installed entry is a usable one: {outcome:?}"
    );
}

#[test]
fn a_routed_run_whose_builder_copy_of_an_installed_user_tool_differs_stays_here() {
    let (case, home, _) = installed_tool_case("client-installed-tool-differs");
    plant_user_tool_record(&home, &"0".repeat(64));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(user_tool_gate(&case, &home, &steps));

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    let line = format!("gate: not routed: {HOST}'s copy of {USER_TOOL} differs from this PC's; run gate push");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["tools"], "{outcome:?}");
}

#[test]
fn a_routed_run_whose_builder_has_no_copy_of_a_user_tool_stays_here() {
    let (case, home) = user_tool_case("client-user-tool-missing", &["*tool*"]);
    user_tool_files(&case, &home, true);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(user_tool_gate(&case, &home, &steps));

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    let line = format!("gate: not routed: {HOST} has no copy of {USER_TOOL}; run gate push");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["tools"], "{outcome:?}");
}

#[test]
fn a_routed_run_whose_pc_copy_of_a_user_tool_cannot_be_read_stays_here() {
    let (case, home) = user_tool_case("client-user-tool-unreadable", &["*tool*"]);
    // A second builder that routes the repo too: a failure on this PC is not one another builder can help with.
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: [] },
        "builders": [{ "host": "win-2", "os": "windows", "repos": { &repo: ["*tool*"] }, "outputs": { &repo: [] } }],
        "userTools": { &repo: [{ "path": USER_TOOL, "commands": ["*tool*"] }] },
    });
    write_remote_json(&case, &routing.to_string());
    let fingerprint = user_tool_files(&case, &home, false);
    plant_user_tool_record(&home, &fingerprint);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let (pid, outcome) = finish_with_pid(user_tool_gate(&case, &home, &steps));

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    let prefix = format!("gate: not routed: cannot read this PC's {USER_TOOL}: ");
    let said: Vec<&str> = outcome.stderr.lines().filter(|said| said.starts_with(&prefix)).collect();
    assert_eq!(said.len(), 1, "said once, no second builder tried: {outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "no preflight: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["client"], "{outcome:?}");
}

#[test]
fn a_routed_run_no_user_tool_pattern_matches_checks_no_user_tool() {
    let (case, home) = user_tool_case("client-user-tool-unmatched", &["*nomatch*"]);
    user_tool_files(&case, &home, true);
    // The preflight keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(&case, "ssh", &[&fed, "ok"]);

    let outcome = finish(user_tool_gate(&case, &home, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    let request = last_request(&steps);
    assert!(request.get("UserTools").is_none(), "{request}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(!log.contains("gate: remote user tool"), "{log}");
}
