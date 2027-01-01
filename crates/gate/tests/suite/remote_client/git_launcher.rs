//! Routed runs whose git is Git for Windows' launcher: the gate starts the real git behind it, on the PC and on the box.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::git_repo::{first_git_folder, launcher_folder};
use crate::remote_client::{client_case, client_gate, fallbacks, git_starts};
use crate::support::{calls, events, finish, launcher_path, ssh_steps};

/// The `argv` of each git no other git started, of those that wrote a trace into the folder `traces`, with the name of the
/// program that started it: the first of its `cmd_ancestry` record. Such a git's session id is of one part.
fn top_level_starters(traces: &Path) -> Vec<(String, String)> {
    let mut starters = Vec::new();
    for entry in fs::read_dir(traces).expect("the trace folder can be listed") {
        let text = fs::read_to_string(entry.expect("a trace file can be named").path()).expect("a trace file can be read");
        let records: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).expect("a trace record is JSON"))
            .collect();
        let first = |event: &str| records.iter().find(|record| record["event"] == event);
        let Some(start) = first("start") else { continue };
        if start["sid"].as_str().expect("a trace record has a session id").contains('/') {
            continue;
        }
        let ancestry = first("cmd_ancestry").expect("git records what started it");
        let starter = ancestry["ancestry"][0].as_str().expect("the ancestry names its first program");
        starters.push((start["argv"].to_string(), starter.to_owned()));
    }
    starters
}

/// A gate outside the suite finds git through Git for Windows' launcher, which every other case's `PATH` keeps behind the
/// real git: here both the client's git and the box's are found as the launcher, and the gate starts the real git in its
/// place, so no git it starts was started by a `git.exe`.
#[test]
#[expect(clippy::print_stderr, reason = "a case this machine cannot run says why it skipped")]
fn a_routed_run_goes_through_the_git_launcher_on_path() {
    let case = client_case("client-git-launcher");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let Some(path) = launcher_path() else {
        eprintln!("skipped: this machine has no launcher of Git for Windows");
        return;
    };
    assert_eq!(first_git_folder(&path), launcher_folder(), "the launcher is the git the gate finds");
    let traces = case.folder().join(".tmp").join("git-trace2");
    fs::create_dir_all(&traces).expect("the trace folder can be made");
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]);
    gate.env("PATH", path).env("GIT_TRACE2_EVENT", &traces);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "{outcome:?}");
    let starts = git_starts(&traces).join("\n");
    assert!(starts.contains(r#""push","--no-verify""#), "the PC's git is traced:\n{starts}");
    assert!(
        starts.contains(r#""init","-q""#) || starts.contains(r#""cat-file","-e""#),
        "the box's git is traced:\n{starts}"
    );
    let starters = top_level_starters(&traces);
    assert!(!starters.is_empty(), "the gate's own git calls are traced:\n{starts}");
    let launched: Vec<&(String, String)> = starters.iter().filter(|(_, starter)| starter.eq_ignore_ascii_case("git.exe")).collect();
    assert!(
        launched.is_empty(),
        "{} of {} git calls went through the launcher: {launched:#?}",
        launched.len(),
        starters.len()
    );
}
