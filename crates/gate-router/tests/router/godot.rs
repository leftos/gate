//! What a Godot command does with its project's Debug build, and the plays that stay here on this PC's newer one.

use gate_router::{
    BuilderOs, Config, GodotAhead, GodotRun, Inputs, LocalReason, RemoteRun, Route, decide, godot_run, is_godot_build, later_run,
    misses_godot_s_build,
};

use crate::support::{FakeFacts, heavy, words};

fn play(folder: &str) -> GodotRun {
    GodotRun::Play { folder: folder.to_owned() }
}

fn build(folder: &str) -> GodotRun {
    GodotRun::Build { folder: folder.to_owned() }
}

/// What `command`, its words split at spaces, is at the worktree root.
fn at_root(command: &str) -> Option<GodotRun> {
    at("", command)
}

/// What `command`, its words split at spaces, is in the folder `prefix` below the worktree root.
fn at(prefix: &str, command: &str) -> Option<GodotRun> {
    let command: Vec<String> = command.split(' ').map(str::to_owned).collect();
    godot_run(&command, prefix)
}

#[test]
fn a_godot_command_is_a_play_a_build_or_neither() {
    let scene = "Godot_console.exe --headless --audio-driver Dummy --path src/Game.Client --scene res://Scratch/X.xscn -- --scratch-steps=28-28";
    for (command, expected) in [
        (scene, Some(play("src/Game.Client"))),
        (
            "Godot_console --headless --path src/Game.Client --import --quit",
            Some(play("src/Game.Client")),
        ),
        (
            "Godot_console --headless --path src/Game.Client --script ../../tools/theme/Check.gd",
            Some(play("src/Game.Client")),
        ),
        ("Godot_console --headless --path demo --build-solutions --quit", Some(build("demo"))),
        ("Godot_console --headless --path src/Game.Client --export-pack Windows out.pck", None),
        ("Godot_console --headless res://A.tscn -- --path src/X", Some(play("."))),
        ("godot-mcp.exe --run-scratches src/Game.Client", None),
        ("pwsh -File godot/checks.ps1", None),
        ("pwsh tools/render/render.ps1", None),
        ("pwsh tools/scratch-checks.ps1", None),
        (
            "Godot_console --path src/Game.Client --build-solutions --export-pack Windows out.pck",
            None,
        ),
    ] {
        assert_eq!(at_root(command), expected, "{command}");
    }
}

#[test]
fn the_program_is_godot_by_its_file_stem() {
    for program in [
        "godot",
        "Godot.exe",
        "Godot_console",
        r"C:\tools\GODOT_V4.7-stable_mono_win64_console.exe",
        "tools/GODOT_V4.7-stable_mono_win64_console.exe",
    ] {
        assert_eq!(at_root(&format!("{program} --path demo")), Some(play("demo")), "{program}");
    }
    for program in ["godotenv", "godotenv.exe", "my-godot.exe", "godot/run.exe", ""] {
        assert_eq!(at_root(&format!("{program} --path demo")), None, "{program}");
    }
    assert_eq!(godot_run(&[], ""), None, "no words");
}

#[test]
fn the_last_path_before_the_game_s_own_words_names_the_project() {
    for (command, expected) in [
        ("godot --path a --path b", Some(play("b"))),
        ("godot --path a -- --path b", Some(play("a"))),
        ("godot --path a ++ --path b", Some(play("a"))),
        ("godot --path a -- --build-solutions", Some(play("a"))),
        ("godot --path a ++ --export-pack", Some(play("a"))),
        ("godot --path a --path", Some(play("a"))),
        ("godot --path=a", Some(play("."))),
    ] {
        assert_eq!(at_root(command), expected, "{command}");
    }
}

#[test]
fn the_project_s_folder_is_read_from_the_gate_s_and_normalised() {
    for (prefix, command, expected) in [
        ("", r"godot --path .\src\Game.Client\", Some(play("src/Game.Client"))),
        ("src/Game.Client/", "godot res://A.tscn", Some(play("src/Game.Client"))),
        ("src/Game.Client/", "godot --path .", Some(play("src/Game.Client"))),
        ("tools/", "godot --path ../src/./Game.Client", Some(play("src/Game.Client"))),
        ("tools/", "godot --path ..", Some(play("."))),
        ("", "godot --path ..", None),
        ("tools/", "godot --path ../../other", None),
        ("tools/", r"godot --path X:\dev\app\src\..\demo", Some(play("X:/dev/app/demo"))),
        ("tools/", "godot --path X:/..", None),
    ] {
        assert_eq!(at(prefix, command), expected, "{prefix} {command}");
    }
}

#[test]
fn a_godot_build_is_told_wherever_its_project_is() {
    assert!(is_godot_build(&words(&["godot", "--path", "../demo", "--build-solutions"])));
    assert!(!is_godot_build(&words(&["godot", "--path", "demo", "--import"])));
    assert!(!is_godot_build(&words(&["dotnet", "build"])));
}

#[test]
fn a_dotnet_build_with_a_runtime_or_a_moving_property_misses_godot_s_build() {
    for (option, expected) in [
        (&["-r", "win-x64"][..], true),
        (&["--runtime", "win-x64"], true),
        (&["--runtime=win-x64"], true),
        (&["-r:win-x64"], true),
        (&["-p:GodotProjectDir=other"], true),
        (&["-p", "UseCurrentRuntimeIdentifier=true"], true),
        (&["/p:Deterministic=true;AppendTargetFrameworkToOutputPath=true"], true),
        (&["--property:assemblyname=Other"], true),
        (&["-p:TargetName=Other"], true),
        (&[], false),
        (&["-c", "Debug"], false),
        (&["-f", "net9.0"], false),
        (&["-p:TreatWarningsAsErrors=true"], false),
    ] {
        let command = words(&[&["dotnet", "build", "src/Game.Client"], option].concat());
        assert_eq!(misses_godot_s_build(&command), expected, "{option:?}");
    }
}

/// A routing file that sends the repo's Godot commands to two Windows builders.
fn two_builders() -> FakeFacts {
    FakeFacts::with_config(
        Config::parse(
            r#"{"host": "builder-1", "slots": 2, "repos": {"yaat": ["Godot*"]},
                "builders": [{"host": "win-2", "os": "windows", "repos": {"yaat": ["Godot*"]}}]}"#,
        )
        .expect("the fixture is usable"),
    )
}

fn marked() -> GodotAhead {
    GodotAhead::Marked {
        project: "src/game.client".to_owned(),
    }
}

/// The facts of [`two_builders`] on a PC whose Debug build of the played project is the newer one.
fn built_here() -> FakeFacts {
    FakeFacts {
        godot_built_here: Some(marked()),
        ..two_builders()
    }
}

fn scene() -> Vec<String> {
    words(&["Godot_console", "--headless", "--path", "src/Game.Client", "--scene", "res://A.tscn"])
}

fn routed(route: Route) -> RemoteRun {
    let Route::Routed(run) = route else { unreachable!("asserted to route") };
    *run
}

const REASON: &str = "the last Debug build of src/game.client ran here; the builder's copy is older";

/// The line of a refused run.
fn refused(inputs: &Inputs<'_>) -> String {
    match decide(inputs, &built_here()) {
        Route::Refused(refusal) => refusal.line(),
        Route::Local { .. } | Route::Routed(_) | Route::Stage(_) => unreachable!("asserted to be refused"),
    }
}

#[test]
fn a_play_of_a_project_built_here_runs_here_saying_why() {
    let facts = built_here();
    let route = decide(&heavy(&scene()), &facts);

    let reason = LocalReason::GodotBuiltHere(marked());
    assert_eq!(reason.line(), format!("gate: not routed: {REASON}"));
    assert_eq!(route, Route::Local { reason: Some(reason) });
    assert_eq!(*facts.godot_built_here_asked.borrow(), ["src/Game.Client"]);
}

#[test]
fn an_unreadable_record_is_named_as_the_reason() {
    let ahead = GodotAhead::Unreadable {
        file: "app.godot-built-here".to_owned(),
        project: "demo".to_owned(),
    };
    assert_eq!(
        LocalReason::GodotBuiltHere(ahead).reason(),
        "app.godot-built-here cannot be read, so which machine built demo last is not known; delete it to let the play route"
    );
}

#[test]
fn a_godot_build_routes_and_asks_nothing() {
    let facts = built_here();
    routed(decide(
        &heavy(&words(&["Godot_console", "--path", "src/Game.Client", "--build-solutions"])),
        &facts,
    ));
    assert!(facts.godot_built_here_asked.borrow().is_empty());
}

#[test]
fn a_later_builder_is_skipped_once_the_project_was_built_here() {
    let command = scene();
    let run = routed(decide(&heavy(&command), &two_builders()));

    let skipped = later_run(&heavy(&command), &built_here(), &run.later[0]).expect_err("it is skipped");

    assert!(skipped.as_deref().is_some_and(|why| why.contains(REASON)), "{skipped:?}");
}

#[test]
fn a_play_given_an_os_is_refused_once_the_project_was_built_here() {
    let command = scene();
    let line = refused(&Inputs {
        os: Some(BuilderOs::Windows),
        ..heavy(&command)
    });
    assert!(line.contains(REASON), "{line}");
}

#[test]
fn a_play_pinned_to_a_builder_is_refused_once_the_project_was_built_here() {
    let command = scene();
    let line = refused(&Inputs {
        pin: Some("win-2"),
        ..heavy(&command)
    });
    assert!(line.contains(REASON), "{line}");
}
