//! A routed run's outputs when the repo's own `.gate/routing.toml` declares them: what comes back is what the file lists
//! once `remote.json` lets it, and what `remote.json` lists before that; a set brought back under another list is never
//! trusted, nor are bins a build left on the builder by its repo's own list. And a run under the rules the file sets for a
//! command.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gate_router::repo_name;
use serde_json::{Value, json};

use crate::local_build_record::{BUILD_ALL, ROUTED, build_case, passes_here};
use crate::remote_client::{CLIENT_IGNORED, HOST, Tuned, client_case, client_gate, client_gate_tuned, work_folder, write};
use crate::routing::{consent_to_kinds, declarations_holding, has_line, name_declarations, routing_file};
use crate::support::{Case, Go, Outcome, beside, calls, finish, log_texts, shown, ssh_steps, start, write_remote_json};
use crate::warm::{warm_client, warm_client_case, warm_log};

/// What [`run_declaring`] left in the worktree, whose case it keeps, and the text of its log.
struct Ran {
    _case: Case,
    declared: PathBuf,
    listed: PathBuf,
    log: String,
}

/// A case whose repo leaves `bin/`, `out/` and `data/` out of git, whose `remote.json` lists the outputs `**/bin/**` and
/// lets its own file declare `kinds`.
fn listing_case(name: &str, kinds: &[&str]) -> Case {
    let case = client_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nout/\ndata/\n"));
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: ["**/bin/**"] },
    });
    write_remote_json(&case, &routing.to_string());
    consent_to_kinds(&case, kinds);
    case
}

/// Runs a command that writes a file under `.tmp/out` and one under `bin` on the builder, for a repo whose own file
/// declares the outputs `.tmp/out/**`, whose `remote.json` lists `**/bin/**` and lets the file declare `kinds`.
fn run_declaring(name: &str, kinds: &[&str]) -> Ran {
    let case = listing_case(name, kinds);
    routing_file(&case, "outputs = [\".tmp/out/**\"]\n");
    writes_both(case)
}

/// Runs the command of [`run_declaring`] in `case`, passing.
fn writes_both(case: Case) -> Ran {
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [
        r".\tool.exe",
        "write",
        r".tmp\out\declared.txt",
        "declared",
        "write",
        r"bin\listed.txt",
        "listed",
    ];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "{outcome:?}");
    Ran {
        declared: case.folder().join(".tmp").join("out").join("declared.txt"),
        listed: case.folder().join("bin").join("listed.txt"),
        log: log_texts(&case.folder().join("out.log")),
        _case: case,
    }
}

/// The passing routed run `name` of `.\tool.exe` with `words` in `case`; whether it asked for every output that differs from
/// the PC's.
fn sends_full(case: &Case, name: &str, words: &[&str]) -> bool {
    // The run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(case, name, &["ok", &fed, "ok"]);
    let command = [&[r".\tool.exe"], words].concat();
    let outcome = finish(client_gate(case, &format!("{name}.log"), &steps, &command));
    assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
    let input = fs::read_to_string(beside(&steps, ".input")).expect("the stand-in kept the call's input");
    let word = input.lines().next().expect("the input has a request line");
    let request: Value = serde_json::from_slice(&STANDARD.decode(word).expect("the request is base64")).expect("the request is JSON");
    request["OutputsFull"].as_bool().expect("the request says whether it is full")
}

/// The text of the case folder's file `name`; `None` when it is not there.
fn text_of(case: &Case, name: &str) -> Option<String> {
    fs::read_to_string(case.folder().join(name)).ok()
}

/// Writes `text` to the case folder's file `name`, last written an hour ago.
fn write_old(case: &Case, name: &str, text: &str) {
    write(case, name, text);
    fs::File::options()
        .write(true)
        .open(case.folder().join(name))
        .and_then(|file| file.set_modified(SystemTime::now() - Duration::from_hours(1)))
        .expect("the file's last write can be set");
}

#[test]
fn a_consented_routing_file_s_outputs_come_back_in_place_of_remote_json_s() {
    let ran = run_declaring("declared-outputs", &["outputs"]);

    let said = "gate: outputs from .gate/routing.toml (a builder with an entry of its own keeps its list)";
    assert!(has_line(&ran.log, said), "{}", ran.log);
    let text = fs::read_to_string(&ran.declared).expect("the declared output is installed");
    assert_eq!(text, "declared");
    assert!(!ran.listed.exists(), "the file remote.json's list matches stays on the builder");
}

#[test]
fn a_routing_file_s_outputs_without_their_kind_consented_are_said_not_used() {
    let ran = run_declaring("declared-outputs-unconsented", &["inputs"]);

    let said = "gate: .gate/routing.toml declares outputs, which remote.json's repoRouting does not let it set; remote.json's list is used";
    assert!(has_line(&ran.log, said), "{}", ran.log);
    let text = fs::read_to_string(&ran.listed).expect("the listed output is installed");
    assert_eq!(text, "listed");
    assert!(!ran.declared.exists(), "the file the declaration matches stays on the builder");
}

#[test]
fn a_declarations_folder_s_outputs_are_used_when_the_worktree_has_no_routing_file() {
    let case = listing_case("declared-outputs-folder", &["outputs"]);
    let folder = declarations_holding(&case, &[("routing.toml", "outputs = ['.tmp/out/**']\n")]);
    name_declarations(&case, &folder);

    let ran = writes_both(case);

    let said = format!(
        "gate: outputs from {} (a builder with an entry of its own keeps its list)",
        folder.join("routing.toml").display()
    );
    assert!(has_line(&ran.log, &said), "{said}: {}", ran.log);
    assert!(ran.declared.exists(), "the file the folder's list matches is installed");
    assert!(!ran.listed.exists(), "the file remote.json's list matches stays on the builder");
}

/// The first run left `data/report.txt` on the builder alone, where no later command writes it again: only a run that asks
/// for every output brings it back once the list names it.
#[test]
fn a_run_under_a_widened_list_asks_for_every_output_and_replaces_a_stale_file() {
    let case = listing_case("declared-outputs-widened", &["outputs"]);
    routing_file(&case, "outputs = ['out/**']\n");
    write_old(&case, r"data\report.txt", "stale");
    let first = ["write", r"out\a.txt", "one", "write", r"data\report.txt", "fresh"];
    sends_full(&case, "first", &first);
    assert_eq!(text_of(&case, r"data\report.txt").as_deref(), Some("stale"), "no list names it yet");
    routing_file(&case, "outputs = ['out/**', 'data/**']\n");

    let full = sends_full(&case, "second", &["write", r"out\a.txt", "two"]);

    assert!(full, "the set on the PC came back under another list");
    assert_eq!(text_of(&case, r"data\report.txt").as_deref(), Some("fresh"));
    assert!(
        !sends_full(&case, "third", &["write", r"out\a.txt", "three"]),
        "the set is the new list's now"
    );
}

/// Whether the second of two runs under one list asks for every output: that of the worktree's own file `declared`, or
/// `remote.json`'s when there is none.
fn second_asks_for_all(name: &str, declared: Option<&str>) -> bool {
    let case = listing_case(name, &["outputs"]);
    if let Some(text) = declared {
        routing_file(&case, text);
    }
    let build = |text| ["write", r"out\a.txt", text, "write", r"bin\b.txt", text];
    assert!(sends_full(&case, "first", &build("one")), "no set stands before the first run");
    sends_full(&case, "second", &build("two"))
}

#[test]
fn a_second_run_under_the_same_declared_list_asks_for_no_more_than_changed() {
    assert!(!second_asks_for_all("declared-outputs-same", Some("outputs = ['out/**']\n")));
}

#[test]
fn a_second_run_under_the_pc_s_list_asks_for_no_more_than_changed() {
    assert!(!second_asks_for_all("declared-outputs-pc", None));
}

/// The run's globs and its list are those its route read: the edited list governs the next run alone, which asks for
/// every output under it.
#[test]
fn a_file_edited_while_the_box_holds_the_run_changes_nothing_of_that_run() {
    let case = listing_case("declared-outputs-edited", &["outputs"]);
    routing_file(&case, "outputs = ['out/**']\n");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "held", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let command = [r".\tool.exe", "write", r"out\a.txt", "one", "write", r"data\b.txt", "one"];
    let run = start(client_gate(&case, "held.log", &steps, &command));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    routing_file(&case, "outputs = ['data/**']\n");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(text_of(&case, r"out\a.txt").as_deref(), Some("one"), "{outcome:?}");
    assert_eq!(text_of(&case, r"data\b.txt"), None, "the run's own list does not name it: {outcome:?}");
    assert!(sends_full(&case, "next", &["out", "hi"]), "the set is the list's the route read");
    assert_eq!(text_of(&case, r"data\b.txt").as_deref(), Some("one"));
}

/// A stand-in dotnet.cmd whose build writes a file under `out` and one under `bin\Release` of its working folder.
const DOTNET: &str = "@echo off\r\nif \"%1\"==\"restore\" exit /b 0\r\n\
                      if not exist out mkdir out\r\nif not exist bin\\Release mkdir bin\\Release\r\n\
                      echo built> out\\app.txt\r\necho built> bin\\Release\\App.dll\r\nexit /b 0\r\n";

/// The whole routed build [`BUILD_ALL`] under the outputs `out/**`, which bring everything they name back and no bins: of the
/// repo's own file when `own`, else of `remote.json`. Then the outcome of a `--no-build` test of it here.
fn tested_after_a_build_without_its_bins(name: &str, own: bool) -> Outcome {
    let case = build_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\nout/\n"));
    write(&case, "dotnet.cmd", DOTNET);
    if own {
        consent_to_kinds(&case, &["outputs"]);
        routing_file(&case, "outputs = ['out/**']\n");
    } else {
        let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
        let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*dotnet*"] }, "outputs": { &repo: ["out/**"] } });
        write_remote_json(&case, &routing.to_string());
    }
    let steps = ssh_steps(&case, "routed", &["ok"; 4]);
    let tuned = Tuned {
        extra: &ROUTED,
        ..Tuned::default()
    };
    let routed = finish(client_gate_tuned(&case, "routed.log", &steps, &tuned, &BUILD_ALL));
    assert_eq!(routed.code, Some(0), "{routed:?}");
    assert_eq!(text_of(&case, r"out\app.txt").as_deref(), Some("built\r\n"), "{routed:?}");
    assert_eq!(text_of(&case, r"bin\Release\App.dll"), None, "{routed:?}");
    let test = [r".\dotnet.cmd", "test", "App.sln", "-c", "Release", "--no-build"];
    passes_here(&case, "tested", &[], &test)
}

#[test]
fn a_no_build_run_builds_after_a_routed_build_whose_own_list_left_its_bins() {
    let tested = tested_after_a_build_without_its_bins("declared-outputs-no-bins", true);

    let said = format!("gate: dropped --no-build: the last build ran on {HOST} and brought nothing back; building on a heavy slot");
    assert!(has_line(&tested.stderr, &said), "{tested:?}");
}

#[test]
fn a_no_build_run_keeps_its_word_after_a_routed_build_whose_pc_list_left_its_bins() {
    let tested = tested_after_a_build_without_its_bins("declared-outputs-pc-no-bins", false);

    assert!(!tested.stderr.contains("dropped --no-build"), "{tested:?}");
}

/// How often `line` is a whole line of `log`.
fn times(log: &str, line: &str) -> usize {
    log.lines().filter(|said| *said == line).count()
}

#[test]
fn a_command_the_routing_file_s_no_outputs_lists_brings_nothing_back_and_says_so_once() {
    let case = listing_case("declared-no-outputs", &["noOutputs"]);
    routing_file(&case, "noOutputs = ['*tool* write*']\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(
        &case,
        "out.log",
        &steps,
        &[r".\tool.exe", "write", r"bin\listed.txt", "listed"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no outputs call: {outcome:?}");
    assert_eq!(text_of(&case, r"bin\listed.txt"), None, "{outcome:?}");
    let line = "gate: the repo's own routing.toml declares that this command brings nothing back (noOutputs)";
    assert_eq!(times(&outcome.stderr, line), 1, "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert_eq!(times(&log, "gate: noOutputs from .gate/routing.toml"), 1, "{log}");
}

#[test]
fn a_routing_file_s_no_outputs_without_its_kind_consented_is_said_not_used_once() {
    let case = listing_case("declared-no-outputs-unconsented", &["inputs"]);
    routing_file(&case, "noOutputs = ['*tool* write*']\n");

    let ran = writes_both(case);

    let said = "gate: .gate/routing.toml declares noOutputs, which remote.json's repoRouting does not let it set; remote.json's list is used";
    assert_eq!(times(&ran.log, said), 1, "{}", ran.log);
    assert!(ran.listed.exists(), "remote.json lists the command nowhere, so its outputs come back");
}

#[test]
fn a_folder_the_routing_file_carries_is_sent_whole_when_a_word_names_a_file_in_it() {
    let case = listing_case("declared-carried-folders", &["carriedFolders"]);
    routing_file(&case, "carriedFolders = ['data/*-src']\n");
    for name in ["index.html", "m.glb"] {
        write(&case, &format!("data/a-src/{name}"), name);
    }
    let steps = ssh_steps(&case, "ssh", &["ok"; 5]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "data/a-src/index.html"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let sent = work_folder(&case).join("data").join("a-src").join("m.glb");
    assert!(sent.exists(), "the folder's other file is sent: {outcome:?}");
}

#[test]
fn a_warm_up_s_log_says_no_list_of_what_a_run_brings_back() {
    let case = warm_client_case("declared-outputs-warm");
    consent_to_kinds(&case, &["inputs", "outputs"]);
    routing_file(
        &case,
        "inputs = ['data/**']\noutputs = ['out/**']\nfailureOutputs = ['out/*.dmp']\nsendBuild = true\n",
    );
    // The input globs make the warm-up ask for the inputs the builder lacks before its run call.
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(warm_client(&case, &steps, &[]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = warm_log(&case);
    assert!(has_line(&log, "gate: inputs from .gate/routing.toml"), "{log}");
    assert!(!log.contains("outputs from .gate") && !log.contains(" declares "), "{log}");
}
