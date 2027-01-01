//! What a passing build here does to the record of its worktree's outputs: its new id while a routed run holds the work
//! folder's key, and which unfinished installs it clears, the ones that stood as it started and its build made good.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gate_router::{repo_name, work_folder_key};
use gate_state::v1::{OutputsFrom, OutputsFromRead, Unfinished, Whole, built_here_path, outputs_from_path, outputs_from_read, write_outputs_from};
use gate_state::{KernelObject, StateRoot, key_hash};
use gate_win32::{NamedMutex, OwnedMutexGuard};
use serde_json::{Value, json};

use crate::remote_client::{CLIENT_IGNORED, HOST, Tuned, client_case, client_gate_tuned, write};
use crate::routing::{BUSY_LINE, routed_words, stub};
use crate::support::{
    Case, GATE, Go, Outcome, Running, beside, copy_tool, events, finish, git, heavy_words, hold_folder_mutex, shown, ssh_steps, start,
    write_remote_json,
};

/// A stand-in dotnet.cmd whose build writes two files under the `bin\Release` beside what it names, or of its working
/// folder when it names nothing, the same text each time, so a copy made here is no newer build than the builder's.
/// With `HOLD_BUILD` set it first makes the file `%HOLD_BUILD%.started`, then waits for the file at `%HOLD_BUILD%`.
/// Its restore passes and writes nothing.
const DOTNET: &str = "@echo off\r\nif \"%1\"==\"restore\" exit /b 0\r\n\
                      if not defined HOLD_BUILD goto build\r\n\
                      type nul> \"%HOLD_BUILD%.started\"\r\n\
                      \"%~dp0tool.exe\" wait \"%HOLD_BUILD%\" || exit /b 1\r\n\
                      :build\r\n\
                      if not exist \"%~dp2bin\\Release\" mkdir \"%~dp2bin\\Release\"\r\n\
                      echo built> \"%~dp2bin\\Release\\%~n2.dll\"\r\n\
                      echo built> \"%~dp2bin\\Release\\%~n2.pdb\"\r\nexit /b 0\r\n";

/// A solution of the projects A and B.
const APP_SLN: &str = "Microsoft Visual Studio Solution File, Format Version 12.00\r\n\
                       Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"A\", \"A\\A.csproj\", \
                       \"{11111111-1111-1111-1111-111111111111}\"\r\nEndProject\r\n\
                       Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"B\", \"B\\B.csproj\", \
                       \"{22222222-2222-2222-2222-222222222222}\"\r\nEndProject\r\n";

/// The build of project A, and of project B.
const BUILD_A: [&str; 5] = [r".\dotnet.cmd", "build", r"A\A.csproj", "-c", "Release"];
const BUILD_B: [&str; 5] = [r".\dotnet.cmd", "build", r"B\B.csproj", "-c", "Release"];
/// The build of the whole worktree.
pub(crate) const BUILD_ALL: [&str; 5] = [r".\dotnet.cmd", "build", "App.sln", "-c", "Release"];
/// The words of a build that runs here.
const HERE: [&str; 3] = ["--local", "--reason", "built here"];
/// The words of a routed run that waits as long as any holder runs, and reads this PC's SDKs however long that takes.
pub(crate) const ROUTED: [&str; 6] = [
    "--test-key-wait-ms",
    "600000",
    "--test-remote-wait-ms",
    "3600000",
    "--test-dotnet-limit-ms",
    "3600000",
];
/// The id of a record a case plants.
const PLANTED: &str = "00000000000000000000000000000000";

/// A worktree with the restored projects A and B, their solution and the folder `src` with no project, whose routed builds
/// bring every `bin` folder back and whose stand-in dotnet is [`DOTNET`].
pub(crate) fn build_case(name: &str) -> Case {
    let case = client_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\n"));
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*", "*dotnet*"] }, "outputs": { &repo: ["**/bin/**"] } });
    write_remote_json(&case, &routing.to_string());
    copy_tool(&case, "pwsh.exe");
    write(&case, "dotnet.cmd", DOTNET);
    write(&case, "App.sln", APP_SLN);
    fs::create_dir_all(case.folder().join("src")).expect("the folder can be made");
    write(&case, r"src\notes.txt", "no project\n");
    for project in ["A", "B"] {
        fs::create_dir_all(case.folder().join(project).join("obj")).expect("the project's folders can be made");
        write(&case, &format!(r"{project}\{project}.csproj"), "<Project />\n");
        write(&case, &format!(r"{project}\obj\project.assets.json"), "{}\n");
    }
    git(&case, &["add", ".gitignore"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    case
}

/// The case worktree's own work-folder key.
fn base_key(case: &Case) -> String {
    work_folder_key(&git(case, &["rev-parse", "--show-toplevel"]))
}

/// The path of the record of the case worktree's outputs.
fn record_path(case: &Case) -> PathBuf {
    outputs_from_path(&case.root(), &base_key(case))
}

/// The record of the case worktree's outputs.
fn record(case: &Case) -> OutputsFrom {
    let record = match outputs_from_read(&record_path(case)) {
        OutputsFromRead::Record(record) => Some(record),
        _ => None,
    };
    record.expect("the record is there and of its format")
}

/// The case worktree's records lock, held as a run or a build here holds it.
fn hold_records(case: &Case) -> OwnedMutexGuard {
    let hash = key_hash(&base_key(case));
    let name = StateRoot::new(&shown(&case.root()), None).object_name(KernelObject::Records { hash });
    let lock = NamedMutex::open(&name).expect("the records lock opens");
    lock.acquire_owned(Duration::from_secs(600)).expect("the records lock is free")
}

/// The unfinished install `id` of project A under `-c Release`.
fn unfinished(id: &str) -> Unfinished {
    Unfinished {
        id: id.to_owned(),
        host: HOST.to_owned(),
        build: "project a".to_owned(),
        configuration: Some("Release".to_owned()),
        framework: None,
        runtime: None,
    }
}

/// Plants the record of the case worktree's outputs, brought back whole, with the installs `mixed` unfinished.
fn plant(case: &Case, mixed: Vec<Unfinished>) {
    let path = record_path(case);
    fs::create_dir_all(path.parent().expect("the record has a folder")).expect("the record's folder can be made");
    let whole = Whole {
        builder: HOST.to_owned(),
        folder: base_key(case),
        list: None,
    };
    let record = OutputsFrom {
        id: PLANTED.to_owned(),
        whole: Some(whole),
        mixed,
    };
    write_outputs_from(&path, &record).expect("the record can be written");
}

/// Whether a build here recorded a project as built here.
fn built_here(case: &Case) -> bool {
    built_here_path(&case.root(), &base_key(case)).exists()
}

/// A build here of `command` in `case`, logging to `{name}.log`, with the options `extra`.
fn here(case: &Case, name: &str, extra: &[&str], command: &[&str]) -> Command {
    let tuned = Tuned {
        extra: &[&HERE[..], extra].concat(),
        ..Tuned::default()
    };
    client_gate_tuned(case, &format!("{name}.log"), &ssh_steps(case, name, &[]), &tuned, command)
}

/// The passing build here [`here`] starts.
pub(crate) fn passes_here(case: &Case, name: &str, extra: &[&str], command: &[&str]) -> Outcome {
    let outcome = finish(here(case, name, extra, command));
    assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
    outcome
}

/// The file a case makes to let the build `name` go that [`started_here`] holds.
fn go_of(case: &Case, name: &str) -> Go {
    Go(case.folder().join("ssh").join(format!("go-{name}")))
}

/// Starts `gate`, whose command waits for `go`, and returns it once that command runs.
fn held(mut gate: Command, go: &Go) -> Running {
    gate.env("HOLD_BUILD", go.path());
    let run = start(gate);
    let started = beside(go.path(), ".started");
    run.wait_until("the held build's start", || started.exists());
    run
}

/// Lets the build `run` go that waits for `go`; its passing outcome.
fn let_go(run: Running, go: &Go) -> Outcome {
    fs::write(go.path(), "").expect("the go file can be made");
    let outcome = run.finish();
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    outcome
}

/// The routed run of `gate`'s words, parked once its install is at a point.
struct Parked {
    run: Running,
    /// Lets the install go on once the case ends, should the run still stand.
    _park: Go,
}

/// The routed run of `command` in `case`'s folder `folder`, logging to `{name}.log`, parked once its install is at `point`.
fn parked_at(case: &Case, name: &str, point: &str, (folder, command): (&Path, &[&str])) -> Parked {
    let park = Go(case.folder().join("ssh").join(format!("park-{name}")));
    let parked = format!("{point}:{}", shown(park.path()));
    let steps = ssh_steps(case, name, &["ok"; 4]);
    let tuned = Tuned {
        extra: &[&ROUTED[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(case, &format!("{name}.log"), &steps, &tuned, command);
    gate.current_dir(folder);
    let run = start(gate);
    let reached = beside(park.path(), ".reached");
    run.wait_until("the parked install", || reached.exists());
    Parked { run, _park: park }
}

/// Whether the passing routed run of `command` in `case` asked for every output that differs from the PC's.
fn sends_full(case: &Case, name: &str, command: &[&str]) -> bool {
    // The run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(case, name, &["ok", &fed, "ok", "ok"]);
    let tuned = Tuned {
        extra: &ROUTED,
        ..Tuned::default()
    };
    let outcome = finish(client_gate_tuned(case, &format!("{name}.log"), &steps, &tuned, command));
    assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
    let input = fs::read_to_string(beside(&steps, ".input")).expect("the stand-in kept the call's input");
    let word = input.lines().next().expect("the input has a request line");
    let request: Value = serde_json::from_slice(&STANDARD.decode(word).expect("the request is base64")).expect("the request is JSON");
    request["OutputsFull"].as_bool().expect("the request says whether it is full")
}

/// Asserts that the record has an id other than `before`, names no whole set, and holds the unfinished installs `mixed`.
fn assert_moved(case: &Case, before: &str, mixed: &[Unfinished]) {
    let record = record(case);
    assert_ne!(record.id, before, "{record:?}");
    assert_eq!(record.id.len(), 32, "{record:?}");
    assert_eq!((&record.whole, record.mixed.as_slice()), (&None, mixed), "{record:?}");
}

#[test]
fn a_build_here_moves_the_record_s_id_and_ends_while_a_routed_run_holds_the_work_folder() {
    let case = build_case("local-record-key-held");
    plant(&case, Vec::new());
    let key = hold_folder_mutex(&case, &base_key(&case));

    passes_here(&case, "built", &["--test-key-wait-ms", "200"], &BUILD_A);

    assert_moved(&case, PLANTED, &[]);
    assert!(!built_here(&case), "the key is still held");
    drop(key);
}

/// A build here of project A runs while a routed build of it is parked with its install at `point`, and passes once that
/// run was killed: the unfinished install stands, as the build cannot say which of its files the install moved after it.
fn assert_an_install_killed_during_a_build_here_stands(name: &str, point: &str) {
    let case = build_case(name);
    let routed = parked_at(&case, "routed", point, (&case.folder(), &BUILD_A));
    let opened = record(&case);
    assert_eq!(opened.mixed.len(), 1, "the install is open: {opened:?}");
    let go = go_of(&case, "built");
    let build = held(here(&case, "built", &[], &BUILD_A), &go);
    routed.run.kill();

    let_go(build, &go);

    assert_moved(&case, &opened.id, &opened.mixed);
    assert!(!built_here(&case), "the build says nothing of itself");
    let tested = passes_here(
        &case,
        "tested",
        &[],
        &[r".\dotnet.cmd", "test", r"A\A.csproj", "-c", "Release", "--no-build"],
    );
    let said = format!("gate: dropped --no-build: an outputs install from {HOST} did not finish; building on a heavy slot");
    assert!(tested.stderr.lines().any(|line| line == said), "{tested:?}");
}

#[test]
fn an_install_killed_between_its_moves_during_a_build_here_stands() {
    assert_an_install_killed_during_a_build_here_stands("local-record-killed-moved", "install-moved");
}

#[test]
fn an_install_killed_before_its_first_move_during_a_build_here_stands() {
    assert_an_install_killed_during_a_build_here_stands("local-record-killed-opened", "install-opened");
}

#[test]
fn a_build_here_clears_the_killed_install_of_its_own_build_that_stood_as_it_started() {
    let case = build_case("local-record-cleared");
    parked_at(&case, "routed", "install-moved", (&case.folder(), &BUILD_A)).run.kill();
    let opened = record(&case);
    assert_eq!(opened.mixed.len(), 1, "{opened:?}");

    passes_here(&case, "built", &[], &BUILD_A);

    assert_moved(&case, &opened.id, &[]);
    assert!(built_here(&case));
    // Were the entry still there, a build of another project would leave it and the next would be full again.
    assert!(sends_full(&case, "first", &BUILD_B), "no whole set stands");
    assert!(!sends_full(&case, "second", &BUILD_B), "nothing is left to ask for");
}

/// The second build is a light run, so it waits for no slot of the first's.
#[test]
fn two_builds_here_at_once_clear_the_install_that_stood_as_they_started_and_no_later_one() {
    let case = build_case("local-record-two-builds");
    plant(&case, vec![unfinished(&"1".repeat(32))]);
    let (first_go, second_go) = (go_of(&case, "first"), go_of(&case, "second"));
    let first = held(here(&case, "first", &[], &BUILD_A), &first_go);
    let light = Tuned {
        slot: "light",
        extra: &HERE,
        ..Tuned::default()
    };
    let steps = ssh_steps(&case, "second", &[]);
    let second = held(client_gate_tuned(&case, "second.log", &steps, &light, &BUILD_A), &second_go);
    let later = unfinished(&"2".repeat(32));
    let records = hold_records(&case);
    let mut both = record(&case);
    both.mixed.push(later.clone());
    write_outputs_from(&record_path(&case), &both).expect("the record can be written");
    drop(records);

    let_go(first, &first_go);
    let_go(second, &second_go);

    assert_moved(&case, PLANTED, &[later]);
    assert!(!built_here(&case), "the later install may have left its bins half installed");
}

#[test]
fn a_build_here_moves_the_id_before_it_has_the_work_folder_and_clears_once_it_has() {
    let case = build_case("local-record-between");
    let stood = unfinished(&"1".repeat(32));
    plant(&case, vec![stood.clone()]);
    let go = go_of(&case, "built");
    let reached = case.folder().join("ssh").join("key-reached");
    let extra = ["--test-key-wait-ms", "600000", "--test-built-here-key-reached", &shown(&reached)];
    let build = held(here(&case, "built", &extra, &BUILD_A), &go);
    let key = hold_folder_mutex(&case, &base_key(&case));
    fs::write(go.path(), "").expect("the go file can be made");
    build.wait_until("the build's take of the work folder", || reached.exists());

    assert_moved(&case, PLANTED, &[stood]);
    assert!(!built_here(&case), "the key is still held");
    drop(key);
    let build = build.finish();

    assert_eq!(build.code, Some(0), "{build:?}");
    assert_moved(&case, PLANTED, &[]);
    assert!(built_here(&case), "{build:?}");
}

/// A gate its parent's slot covers, given `--local`, asks git for nothing before its command, so neither its route nor its
/// durations know its worktree.
#[test]
fn a_build_here_under_another_gate_s_slot_clears_the_install_that_stood_as_it_started() {
    let case = build_case("local-record-covered");
    let tree = Unfinished {
        build: "tree".to_owned(),
        ..unfinished(&"1".repeat(32))
    };
    plant(&case, vec![tree]);
    let inner = [&[GATE][..], &heavy_words("inner.log", &HERE, &BUILD_ALL)].concat();

    let outer = finish(case.gate(&heavy_words("outer.log", &HERE, &inner)));

    assert_eq!(outer.code, Some(0), "{outer:?}");
    assert!(events(&case).iter().any(|event| event["event"] == "covered"), "{outer:?}");
    assert_moved(&case, PLANTED, &[]);
    assert!(built_here(&case), "{outer:?}");
    let tested = passes_here(&case, "tested", &[], &[r".\dotnet.cmd", "test", "App.sln", "-c", "Release", "--no-build"]);
    assert!(!tested.stderr.contains("dropped --no-build"), "{tested:?}");
}

#[test]
fn a_build_that_fell_back_from_a_builder_clears_an_install_that_stood_as_it_started_here() {
    let case = build_case("local-record-fell-back");
    plant(&case, vec![unfinished(&"1".repeat(32))]);
    let steps = shown(&stub(&case, &["refuse busy"]));

    let build = finish(case.gate(&routed_words("built.log", &steps, &[], &BUILD_A)));

    assert_eq!(build.code, Some(0), "{build:?}");
    assert!(build.stderr.contains(BUSY_LINE), "{build:?}");
    assert_moved(&case, PLANTED, &[]);
}

/// In `src` the build names no project, so its entry says its words and folder alone: the routed run names the folder `src`,
/// and git names it `src/` to the build here.
#[test]
fn a_build_here_of_the_same_words_in_a_folder_below_the_root_clears_the_install_they_left() {
    let case = build_case("local-record-below-root");
    let folder = case.folder().join("src");
    let words = [r"..\dotnet.cmd", "build", "-c", "Release"];
    parked_at(&case, "routed", "install-moved", (&folder, &words)).run.kill();
    let opened = record(&case);
    assert!(
        matches!(opened.mixed.as_slice(), [entry] if entry.build.starts_with("command ")),
        "{opened:?}"
    );

    let build = finish(here_in(&folder, here(&case, "built", &[], &words)));

    assert_eq!(build.code, Some(0), "{build:?}");
    assert_moved(&case, &opened.id, &[]);
}

/// `gate`, run in `folder`.
fn here_in(folder: &Path, mut gate: Command) -> Command {
    gate.current_dir(folder);
    gate
}

#[test]
fn a_record_that_cannot_be_read_is_kept_by_a_project_build_and_written_fresh_by_a_build_of_the_whole_tree() {
    let case = build_case("local-record-unreadable");
    plant(&case, Vec::new());
    let path = record_path(&case);
    fs::write(&path, r#"{"v":1,"id":"#).expect("the record can be written over");

    passes_here(&case, "project", &[], &BUILD_A);
    let kept = fs::read_to_string(&path).expect("the record is there");
    passes_here(&case, "whole", &[], &BUILD_ALL);

    assert_eq!(kept, r#"{"v":1,"id":"#);
    assert_moved(&case, PLANTED, &[]);
}
