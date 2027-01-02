//! Fake Godot, Unreal and Blender installs, the tool stubs a preflight probes, and the box runs given an engine root.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::calls::{Folders, ReadBack, box_call, passed, path_for_run, path_with_git, payload};
use crate::support::{Case, FAKE_TOOL, Outcome};

/// A folder `stub` under the case folder holding each `(name, body)` of `tools` as `<name>.cmd`.
pub(super) fn tool_stubs(case: &Case, tools: &[(&str, &str)]) -> PathBuf {
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    for (name, body) in tools {
        fs::write(stub.join(format!("{name}.cmd")), body).expect("a tool stub can be written");
    }
    stub
}

/// The preflight payload of `folders` with `Needs` set to `needs`, as the remote client sends a manifest's tools.
pub(super) fn needing(folders: &Folders, needs: &Value) -> String {
    payload(&json!({
        "Key": "k",
        "Bare": folders.bare,
        "Work": folders.work,
        "Lock": format!("{}.lock", folders.work),
        "Job": "unused",
        "Needs": needs,
    }))
}

/// `gate box preflight` of a payload needing `needs`, its `PATH` the stubs of `tools` then git's folder, so no dotnet is
/// found and the sdks line says `none`.
pub(super) fn probed(case: &Case, needs: &Value, tools: &[(&str, &str)]) -> Outcome {
    let folders = Folders::new(case);
    let stub = tool_stubs(case, tools);
    let mut command = box_call(
        case,
        &[
            "box",
            "--test-probe-limit-ms",
            UNREACHED_PROBE_LIMIT_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &needing(&folders, needs),
    );
    command.env("PATH", path_with_git(&[stub]));
    command.finish_read()
}

/// The probe bound every probe case passes but the one about the bound: long enough that no probe of a case reaches it
/// however slow a loaded machine makes the run, so only that one case depends on a deadline.
pub(super) const UNREACHED_PROBE_LIMIT_MS: &str = "120000";

/// The drain every probe case but the one about the bound gives a probed tool's output, and dotnet's, after its exit,
/// and the limit the dotnet cases give dotnet's SDK read: an hour, which no case reaches however slow a loaded machine
/// makes the run.
pub(super) const UNREACHED_PROBE_DRAIN_MS: &str = "3600000";

/// The stdout lines of a passed preflight after its sdks line.
pub(super) fn after_sdks(outcome: &Outcome) -> Vec<&str> {
    let printed = passed(outcome);
    let sdks = printed.iter().position(|line| *line == "gate: remote sdks none");
    assert!(sdks.is_some(), "the preflight says its sdks line: {outcome:?}");
    printed[sdks.map_or(printed.len(), |sdks| sdks + 1)..].to_vec()
}

/// Puts a copy of fake-tool named `Godot_console.exe` in `folder`, answering `--version` with the line `line`, so the
/// folder stands in for a Godot install.
pub(super) fn fake_godot(folder: &Path, line: &str) {
    fs::create_dir_all(folder).expect("the fake godot's folder can be made");
    fs::copy(FAKE_TOOL, folder.join("Godot_console.exe")).expect("the fake godot can be copied");
    fs::write(folder.join("version.txt"), line).expect("the line the fake godot answers with can be written");
}

/// Has the fake Godot in `folder` run the fake-tool steps `steps` before it answers `--version`.
pub(super) fn fake_godot_first(folder: &Path, steps: &[&str]) {
    fs::write(folder.join("version-steps.txt"), steps.join("\n")).expect("the fake godot's steps can be written");
}

/// The folder a case's `GATE_GODOT_ROOT` names, made and holding no install: one goes in a subfolder of it, put there
/// with [`fake_godot`].
pub(super) fn godot_root(case: &Case) -> PathBuf {
    let root = case.folder().join("godot");
    fs::create_dir_all(&root).expect("the godot root can be made");
    root
}

/// Writes `text` as `Engine\Build\Build.version` under `folder`, so the folder stands in for an Unreal Engine install
/// whose version file holds it.
pub(super) fn fake_unreal_text(folder: &Path, text: &str) {
    let build = folder.join("Engine").join("Build");
    fs::create_dir_all(&build).expect("the fake engine's folders can be made");
    fs::write(build.join("Build.version"), text).expect("the fake engine's Build.version can be written");
}

/// Makes `folder` a fake Unreal Engine install whose `Build.version` reports `version`, `major.minor.patch`, beside the
/// other keys a real one holds.
pub(super) fn fake_unreal(folder: &Path, version: &str) {
    let parts: Vec<u64> = version
        .split('.')
        .map(|part| part.parse().expect("a fake engine's version is numbers"))
        .collect();
    let text = json!({
        "MajorVersion": parts[0],
        "MinorVersion": parts[1],
        "PatchVersion": parts[2],
        "Changelist": 0,
        "BranchName": "++UE5+Release-5.8",
    });
    fake_unreal_text(folder, &text.to_string());
}

/// The `Build.version` of the fake engine in `folder`.
pub(super) fn unreal_build_version(folder: &Path) -> PathBuf {
    folder.join("Engine").join("Build").join("Build.version")
}

/// The folder a case's `GATE_UNREAL_ROOT` names, made and holding no install: one goes in a subfolder of it, put there
/// with [`fake_unreal`].
pub(super) fn unreal_root(case: &Case) -> PathBuf {
    let root = case.folder().join("unreal");
    fs::create_dir_all(&root).expect("the unreal root can be made");
    root
}

/// Puts a copy of fake-tool named `blender.exe` in `folder`, answering `--version` with the line `line`, so the folder
/// stands in for a Blender install.
pub(super) fn fake_blender(folder: &Path, line: &str) {
    fs::create_dir_all(folder).expect("the fake blender's folder can be made");
    fs::copy(FAKE_TOOL, folder.join("blender.exe")).expect("the fake blender can be copied");
    fs::write(folder.join("version.txt"), line).expect("the line the fake blender answers with can be written");
}

/// The folder a case's `GATE_BLENDER_ROOT` names, made and holding no install: one goes in a subfolder of it, put there
/// with [`fake_blender`].
pub(super) fn blender_root(case: &Case) -> PathBuf {
    let root = case.folder().join("blender");
    fs::create_dir_all(&root).expect("the blender root can be made");
    root
}

/// `gate box run` of `payload` with the box's `GATE_GODOT_ROOT` the folder `root`, taken out of its environment when
/// there is none, its `PATH` the folders `stubs` first ([`path_for_run`]), and its own `GODOT_PATH` `inherited`, taken
/// out likewise.
pub(super) fn run_box_with_godot(case: &Case, payload: &Value, root: Option<&Path>, stubs: &[PathBuf], inherited: Option<&str>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_GODOT_ROOT", root);
    } else {
        command.env_remove("GATE_GODOT_ROOT");
    }
    command.env("PATH", path_for_run(stubs));
    if let Some(inherited) = inherited {
        command.env("GODOT_PATH", inherited);
    } else {
        command.env_remove("GODOT_PATH");
    }
    command.finish_read()
}

/// A folder of the case holding a fake `Godot_console.exe` answering `1.1.1`, for the box's `PATH`: what a word the
/// root does not serve resolves to.
pub(super) fn path_godot(case: &Case) -> PathBuf {
    let stub = case.folder().join("path-godot");
    fake_godot(&stub, "1.1.1.stable.mono.official.p\n");
    stub
}

/// `gate box run` of `payload` with the box's `GATE_UNREAL_ROOT` the folder `root` and its own `UE_ROOT` `inherited`,
/// each taken out of its environment when there is none.
pub(super) fn run_box_with_unreal(case: &Case, payload: &Value, root: Option<&Path>, inherited: Option<&str>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_UNREAL_ROOT", root);
    } else {
        command.env_remove("GATE_UNREAL_ROOT");
    }
    command.env("PATH", path_for_run(&[]));
    if let Some(inherited) = inherited {
        command.env("UE_ROOT", inherited);
    } else {
        command.env_remove("UE_ROOT");
    }
    command.finish_read()
}

/// A stale `UE_ROOT` the box inherited, which no run's command may see.
pub(super) const STALE_UE_ROOT: &str = r"C:\stale\UE_5.0";

/// A name a repo's toolchain manifest `[env]` sets to the chosen engine's root, as the payload's `EngineEnv` names it.
pub(super) const ENGINE_ENV_NAME: &str = "UE_MCP_TEST_ENGINE_ROOT";

/// A stale value of [`ENGINE_ENV_NAME`] the box inherited, which no run's command may see.
pub(super) const STALE_ENGINE_ENV: &str = r"C:\stale\engine";

/// `gate box run` of `payload` as [`run_box_with_unreal`] runs it, with no `UE_ROOT` of its own and the stale
/// [`ENGINE_ENV_NAME`] the box inherited.
pub(super) fn run_box_with_engine_env(case: &Case, payload: &Value, root: Option<&Path>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_UNREAL_ROOT", root);
    } else {
        command.env_remove("GATE_UNREAL_ROOT");
    }
    command.env("PATH", path_for_run(&[]));
    command.env_remove("UE_ROOT");
    command.env(ENGINE_ENV_NAME, STALE_ENGINE_ENV);
    command.finish_read()
}

/// The `EngineEnv` naming [`ENGINE_ENV_NAME`].
pub(super) fn engine_env() -> Value {
    json!({ ENGINE_ENV_NAME: "unreal" })
}
