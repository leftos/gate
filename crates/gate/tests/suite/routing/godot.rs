//! A Godot play after builds of its project here and on the builder: it runs where the newest known Debug build is.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gate_win32::NamedMutex;
use serde_json::json;

use crate::routing::{
    BUSY_LINE, HOST, KEPT_HERE, built_here, built_here_path, command_lines, dotnet_cmd, key_lock, let_go, own, repo, routed_case, routed_words, stub,
    tracked_project,
};
use crate::support::{Case, Outcome, finish, run_words, shown, write_remote_json};

const PROJECT: &str = "src/Game.Client/Game.Client.csproj";
const GODOT: &str = r".\Godot_console.cmd";
/// A play of the project.
const PLAY: [&str; 6] = [GODOT, "--headless", "--path", "src/Game.Client", "--scene", "res://A.tscn"];
/// A Debug build of the project by Godot itself.
const SOLUTIONS: [&str; 6] = [GODOT, "--headless", "--path", "src/Game.Client", "--build-solutions", "--quit"];
const DEBUG_BUILD: [&str; 5] = [r".\dotnet.cmd", "build", PROJECT, "-c", "Debug"];
/// Why a play stays here after a Debug build here.
const AHEAD: &str = "the last Debug build of src/game.client ran here; the builder's copy is older";
/// A solution at the case root listing the project.
const APP_SLN: &str = "Microsoft Visual Studio Solution File, Format Version 12.00\r\n\
                       Project(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"Game.Client\", \
                       \"src\\Game.Client\\Game.Client.csproj\", \"{11111111-1111-1111-1111-111111111111}\"\r\n\
                       EndProject\r\n";

/// A case whose routing file sends its dotnet, Godot and script commands to the builder, with a stand-in for each that
/// says its words, the solution `App.sln` and the built Godot project of [`PROJECT`].
fn godot_case(name: &str) -> Case {
    let case = routed_case(name);
    let routing = json!({ "host": HOST, "repos": { repo(&case): ["*dotnet.cmd*", "*Godot*", "*play.cmd*"] } });
    write_remote_json(&case, &routing.to_string());
    dotnet_cmd(&case);
    for stand_in in ["Godot_console.cmd", "play.cmd"] {
        fs::write(case.folder().join(stand_in), "@echo off\r\necho %*\r\n").expect("the stand-in can be written");
    }
    fs::write(case.folder().join("App.sln"), APP_SLN).expect("the solution can be written");
    godot_project(&case, PROJECT);
    case
}

/// Writes the Godot project of the project file `project` with its Debug build on this PC.
fn godot_project(case: &Case, project: &str) {
    tracked_project(case, project, true);
    let file = case.folder().join(project);
    let folder = file.parent().expect("a project has a folder");
    fs::write(folder.join("project.godot"), "config_version=5\n").expect("the Godot project can be written");
    let bin = bin_folder(folder);
    fs::create_dir_all(&bin).expect("the bin folder can be made");
    fs::write(bin.join("Game.dll"), "here").expect("the build can be written");
}

/// The Debug bin folder of the Godot project in `folder`.
fn bin_folder(folder: &Path) -> PathBuf {
    folder.join(".godot/mono/temp/bin/Debug")
}

/// The path of the case worktree's Godot built-here record.
fn marks_path(case: &Case) -> PathBuf {
    built_here_path(case).with_extension("godot-built-here")
}

/// The text of the case worktree's Godot built-here record; `None` when there is none.
fn marks(case: &Case) -> Option<String> {
    let path = marks_path(case);
    path.exists().then(|| fs::read_to_string(&path).expect("the record can be read"))
}

/// Writes `text` as the case worktree's Godot built-here record.
fn seed_marks(case: &Case, text: &str) {
    let path = marks_path(case);
    fs::create_dir_all(path.parent().expect("the record has a folder")).expect("the record's folder can be made");
    fs::write(path, text).expect("the record can be written");
}

/// Runs `command` here, which passes.
fn passes_here(case: &Case, log: &str, command: &[&str]) {
    let ran = finish(case.gate(&run_words(log, &KEPT_HERE, command)));
    assert_eq!(ran.code, Some(0), "{ran:?}");
}

/// Runs `command` on the builder, where the scripted client ends it with `status`.
fn ends_there(case: &Case, log: &str, command: &[&str], status: i32) {
    let call = case.folder().join(format!("{log}.json"));
    let steps = shown(&stub(case, &[&format!("record {}", shown(&call)), &format!("status {status}")]));
    let ran = finish(case.gate(&routed_words(log, &steps, &[], command)));
    assert_eq!(ran.code, Some(status), "{ran:?}");
    assert!(call.exists(), "the builder runs it: {ran:?}");
}

/// A gate that may route, and whether the builder was called for it.
struct Played {
    outcome: Outcome,
    pid: u32,
    there: bool,
}

/// Runs `command` as a gate that may route, `extra` before it, on a builder that would pass it.
fn plays(case: &Case, extra: &[&str], command: &[&str]) -> Played {
    let call = case.folder().join("play.json");
    let steps = shown(&stub(case, &[&format!("record {}", shown(&call)), "status 0"]));
    let running = case.start(&routed_words("play.log", &steps, extra, command));
    let pid = running.id();
    let outcome = running.finish();
    let there = call.exists();
    if there {
        fs::remove_file(&call).expect("the recorded call can be removed");
    }
    Played { outcome, pid, there }
}

/// Asserts that `command` runs here, passing, and says `reason`; its gate's pid.
fn assert_here(case: &Case, command: &[&str], reason: &str) -> u32 {
    let Played { outcome, pid, there } = plays(case, &[], command);
    assert!(!there, "the builder is never called: {outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.lines().any(|line| line == format!("gate: not routed: {reason}")),
        "{outcome:?}"
    );
    assert_eq!(command_lines(&outcome.stdout), [command[1..].join(" ")], "{outcome:?}");
    pid
}

/// Asserts that `command` runs on the builder.
fn assert_there(case: &Case, command: &[&str]) {
    let Played { outcome, there, .. } = plays(case, &[], command);
    assert!(there, "the builder runs it: {outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: not routed"), "{outcome:?}");
}

#[test]
fn a_play_after_a_debug_build_that_fell_back_here_runs_here() {
    let case = godot_case("routing-godot-fell-back");
    let steps = shown(&stub(&case, &["refuse busy"]));
    let build = finish(case.gate(&routed_words("build.log", &steps, &[], &DEBUG_BUILD)));
    assert_eq!(build.code, Some(0), "{build:?}");
    assert!(build.stderr.contains(BUSY_LINE), "{build:?}");

    let pid = assert_here(&case, &PLAY, AHEAD);

    let events = own(&case, pid);
    assert_eq!(events[0]["notRouted"], "built here", "{events:#?}");
}

/// The line the build says as it gives up its built-here entry comes after its mark, so the case reads the mark while it
/// still holds the key.
#[test]
fn a_debug_build_here_marks_its_project_while_another_run_holds_the_work_folder() {
    let case = godot_case("routing-godot-key-held");
    let (key, name) = key_lock(&case);
    let mutex = NamedMutex::open(&name).expect("the key's mutex opens");
    let held = mutex.acquire(Duration::from_secs(5)).expect("the key's mutex is free");
    let line = format!("gate: built-here record not written: work folder {key} is held");

    let words = [&KEPT_HERE[..], &["--test-lanes", "1"]].concat();
    let build = case.start(&run_words("build.log", &words, &DEBUG_BUILD));
    build.wait_until("the skipped write's line", || {
        fs::read_to_string(case.folder().join("build.log")).is_ok_and(|text| text.contains(&line))
    });
    let marked_while_held = marks(&case);
    drop(held);
    let build = build.finish();

    assert_eq!(build.code, Some(0), "{build:?}");
    assert_eq!(built_here(&case), None, "{build:?}");
    assert!(
        marked_while_held.is_some_and(|text| text.starts_with(r#"{"v":1,"projects":{"src/game.client":""#)),
        "{build:?}"
    );
    assert_here(&case, &PLAY, AHEAD);
}

#[test]
fn an_import_after_a_debug_build_here_runs_here_though_a_release_build_ran_on_the_builder() {
    let case = godot_case("routing-godot-release-there");
    passes_here(&case, "debug.log", &DEBUG_BUILD);
    ends_there(&case, "release.log", &[r".\dotnet.cmd", "build", "App.sln", "-c", "Release"], 0);

    assert_here(&case, &[GODOT, "--headless", "--path", "src/Game.Client", "--import"], AHEAD);
}

#[test]
fn a_play_after_a_debug_build_here_runs_here_though_a_release_build_followed() {
    let case = godot_case("routing-godot-release-here");
    passes_here(&case, "debug.log", &DEBUG_BUILD);
    passes_here(&case, "release.log", &[r".\dotnet.cmd", "build", PROJECT, "-c", "Release"]);

    assert_here(&case, &PLAY, AHEAD);
}

#[test]
fn a_play_after_godot_built_its_solutions_here_runs_here() {
    let case = godot_case("routing-godot-solutions-here");
    passes_here(&case, "build.log", &SOLUTIONS);

    assert_here(&case, &PLAY, AHEAD);
}

#[test]
fn a_failed_debug_build_on_the_builder_leaves_a_play_here() {
    let case = godot_case("routing-godot-failed-there");
    passes_here(&case, "here.log", &DEBUG_BUILD);
    ends_there(&case, "there.log", &DEBUG_BUILD, 1);

    assert_here(&case, &PLAY, AHEAD);
}

/// The routed build reads the first build's mark before it takes its slot, so the build here, started after that take,
/// marks the project anew and unseen. The scripted client holds no work folder, so the build here ends while the routed one still runs.
#[test]
fn a_debug_build_here_while_one_runs_on_the_builder_leaves_a_play_here() {
    let case = godot_case("routing-godot-in-flight");
    passes_here(&case, "before.log", &DEBUG_BUILD);
    let go = case.folder().join("go");
    let steps = shown(&stub(&case, &[&format!("wait {}", shown(&go)), "status 0"]));
    let there = case.start(&routed_words("there.log", &steps, &[], &DEBUG_BUILD));
    there.wait_for_journal_event("take");
    passes_here(&case, "here.log", &DEBUG_BUILD);
    let_go(&go);
    let there = there.finish();

    assert_eq!(there.code, Some(0), "{there:?}");
    assert_here(&case, &PLAY, AHEAD);
}

/// Godot loads none of these builds: each lands below the Debug folder or in another.
#[test]
fn a_debug_build_on_the_builder_that_godot_does_not_load_leaves_a_play_here() {
    let case = godot_case("routing-godot-unloaded-there");
    passes_here(&case, "here.log", &DEBUG_BUILD);
    for moved in [
        &["-r", "win-x64"][..],
        &["--runtime=win-x64"],
        &["-r:win-x64"],
        &["-p:UseCurrentRuntimeIdentifier=true"],
        &["-p:GodotProjectDir=other"],
    ] {
        ends_there(&case, "there.log", &[&DEBUG_BUILD[..], moved].concat(), 0);

        assert_here(&case, &PLAY, AHEAD);
    }
}

#[test]
fn a_play_pinned_to_a_builder_after_a_debug_build_here_is_refused() {
    let case = godot_case("routing-godot-pinned");
    passes_here(&case, "build.log", &DEBUG_BUILD);

    let Played { outcome, there, .. } = plays(&case, &["--builder", HOST], &PLAY);

    assert!(!there, "the builder is never called: {outcome:?}");
    assert_ne!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains(AHEAD), "{outcome:?}");
    assert!(!outcome.stdout.contains("--scene"), "nothing runs here: {outcome:?}");
}

#[test]
fn a_play_whose_record_cannot_be_read_runs_here_naming_the_file() {
    let case = godot_case("routing-godot-unreadable");
    seed_marks(&case, r#"{"v":1,"proj"#);

    let why = format!(
        "{} cannot be read, so which machine built src/game.client last is not known; delete it to let the play route",
        shown(&marks_path(&case))
    );
    assert_here(&case, &PLAY, &why);
}

#[test]
fn a_debug_build_on_the_builder_sends_the_next_play_there_again() {
    for (name, command) in [
        ("project", &DEBUG_BUILD[..]),
        ("solution", &[r".\dotnet.cmd", "build", "App.sln"]),
        ("godot", &SOLUTIONS),
    ] {
        let case = godot_case(&format!("routing-godot-cleared-{name}"));
        passes_here(&case, "here.log", &DEBUG_BUILD);
        ends_there(&case, "there.log", command, 0);

        assert_eq!(marks(&case), None, "{name}: the record goes with its last mark");
        assert_there(&case, &PLAY);
    }
}

#[test]
fn a_mark_keeps_only_a_play_of_its_own_project_with_a_build_on_this_pc() {
    let case = godot_case("routing-godot-unmoved");
    godot_project(&case, "src/Other/Other.csproj");
    passes_here(&case, "other.log", &[r".\dotnet.cmd", "build", "src/Other/Other.csproj"]);
    assert_there(&case, &PLAY);

    passes_here(&case, "own.log", &DEBUG_BUILD);
    assert_there(
        &case,
        &[GODOT, "--headless", "--path", "src/Game.Client", "--export-pack", "Windows", "out.pck"],
    );
    assert_there(&case, &[r".\play.cmd", "--path", "src/Game.Client"]);

    fs::remove_dir_all(bin_folder(&case.folder().join("src/Game.Client"))).expect("the build can be removed");
    assert_there(&case, &PLAY);
}

#[test]
fn a_failed_build_here_marks_nothing_and_the_play_routes() {
    let case = godot_case("routing-godot-failed-here");
    // The stand-in dotnet fails a command whose second word is `bad`, here the folder of a project.
    godot_project(&case, "bad/Bad.csproj");
    let failed = finish(case.gate(&run_words("failed.log", &KEPT_HERE, &[r".\dotnet.cmd", "build", "bad"])));

    assert_eq!(failed.code, Some(1), "{failed:?}");
    assert_eq!(marks(&case), None, "{failed:?}");
    assert_there(&case, &[GODOT, "--headless", "--path", "bad", "--scene", "res://A.tscn"]);
}
