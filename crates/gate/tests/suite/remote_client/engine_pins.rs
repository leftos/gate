//! Godot and Unreal pins, the engine env a run sends, and escaped builder text.

use std::path::{Path, PathBuf};
use std::process::Command;

use gate_router::repo_name;
use serde_json::json;
use std::fs;

use super::client::{Tuned, client_case, client_gate, client_gate_tuned, fallbacks, finish_with_pid, own};
use super::faults::CONTROL_C_EXIT;
use super::repo::{HOST, write};
use super::runs::{RAN, runs};
use super::toolchains::{
    BUILDER_SDK, MANIFEST, a_toolchain_refusal, a_toolchain_refusal_with, a_toolchain_served, box_path_with_tools, fake_unreal_install, godot_csproj,
    godot_root, is_parity_line, listing, mismatch_of,
};
use crate::support::{
    ANSWERING, Case, NetfxKey, Outcome, PREFLIGHT_SEAMS_VARIABLE, build_version, calls, events, finish, ssh_steps, write_remote_json,
};

/// A repo whose project file pins a Godot the builder has goes remote, with no line about godot: the builder probed the
/// install the root names for its version.
#[test]
fn a_repo_pinning_a_godot_the_builder_has_routes() {
    let case = client_case("client-godot-served");
    write(&case, "src/App/Game.csproj", &godot_csproj("4.7.2"));
    let root = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.abc\n")]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);

    let outcome = a_toolchain_served(&case, &box_path, ANSWERING, Some(&root));

    assert!(
        root.join("4.7.2").join("ran").exists(),
        "the builder probed the Godot the project file pins"
    );
    assert!(!outcome.stderr.contains("godot"), "{outcome:?}");
}

/// A repo whose project file pins a Godot the builder has not runs here, saying the versions it has.
#[test]
fn a_repo_pinning_a_godot_the_builder_lacks_runs_here_saying_the_mismatch() {
    let case = client_case("client-godot-lacking");
    write(&case, "src/App/Game.csproj", &godot_csproj("4.7.2"));
    let root = godot_root(&case, &[("4.3.0", "4.3.stable.mono.official.y\n")]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);

    a_toolchain_refusal(&case, &box_path, &[mismatch_of(&case, "godot 4.7.2 exactly", "4.3.0")], Some(&root));
}

/// A repo that pins no Godot asks the builder for none: the run goes remote though the case's root names an install no
/// project file pins, and the builder's probe never runs it.
#[test]
fn a_repo_with_no_godot_pin_sends_no_godot_need() {
    let case = client_case("client-godot-unpinned");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let root = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.abc\n")]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);

    let outcome = a_toolchain_served(&case, &box_path, ANSWERING, Some(&root));

    assert!(!outcome.stderr.lines().any(|line| line.contains("godot")), "{outcome:?}");
    assert!(
        !root.join("4.7.2").join("ran").exists(),
        "the builder probed a godot the repo never pinned"
    );
}

/// A `GATE_UNREAL_ROOT` for a case, under its `ssh` folder, holding one fake engine per version of `versions`, each in
/// the folder named for it. The folder is left out of the case's snapshot, and lies outside the builder's own work
/// folders, where a root would be refused.
fn unreal_root(case: &Case, versions: &[&str]) -> PathBuf {
    let root = case.folder().join("ssh").join("unreal");
    fs::create_dir_all(&root).expect("the unreal root can be made");
    for version in versions {
        fake_unreal_install(&root.join(version), version);
    }
    root
}

/// Sets the gate's `GATE_UNREAL_ROOT` to `root` — which the builder's unreal probe and its run read — or takes it out of
/// the environment when the case gives none, so a machine with one set cannot serve a case by accident.
fn set_unreal_root(gate: &mut Command, root: Option<&Path>) {
    if let Some(root) = root {
        gate.env("GATE_UNREAL_ROOT", root);
    } else {
        gate.env_remove("GATE_UNREAL_ROOT");
    }
}

/// A stale `UE_ROOT` the builder inherits from the gate's environment, which no routed command may see.
const STALE_UE_ROOT: &str = r"C:\stale\UE_5.0";

/// A routed run of a command printing its `UE_ROOT`, in a case whose builder's `GATE_UNREAL_ROOT` is `root` and whose
/// inherited `UE_ROOT` is `inherited`, none when not given: it goes remote with no parity line and runs once, on the
/// builder, and passes.
fn a_routed_unreal_run(case: &Case, root: &Path, inherited: Option<&str>) -> Outcome {
    a_routed_unreal_run_of(case, root, &[r".\tool.exe", "env", "UE_ROOT", "mark", RAN], inherited, &[])
}

/// A routed run of the command `words`, as [`a_routed_unreal_run`] runs it, with each of the variables `also` the
/// builder inherits beside `UE_ROOT`.
fn a_routed_unreal_run_of(case: &Case, root: &Path, words: &[&str], inherited: Option<&str>, also: &[(&str, &str)]) -> Outcome {
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*"] }, "outputs": { &repo: [] } });
    write_remote_json(case, &routing.to_string());
    let box_path = box_path_with_tools(case, &listing(&[BUILDER_SDK]), &[], &[]);
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let key = netfx_present(case);
    let seams = netfx_seams(&key);
    let tuned = Tuned {
        preflight_seams: &seams,
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(case, "out.log", &steps, &tuned, words);
    gate.env("PATH", box_path);
    match inherited {
        Some(value) => gate.env("UE_ROOT", value),
        None => gate.env_remove("UE_ROOT"),
    };
    for (name, value) in also {
        gate.env(name, value);
    }
    set_unreal_root(&mut gate, Some(root));

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.lines().any(is_parity_line), "{outcome:?}");
    assert_eq!(fallbacks(&own(case, pid)), Vec::<&str>::new(), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(runs(case), (0, 1), "the command ran once, on the builder: {outcome:?}");
    outcome
}

/// A stand-in for the builder's .NET Framework SDK list that lists a 4.8 SDK in a folder of the case's, which an
/// Unreal-pinned repo's run needs, so no case reads this machine's own list.
fn netfx_present(case: &Case) -> NetfxKey {
    NetfxKey::new().with_sdk("4.8", &case.folder().join("ssh").join("netfx").join("4.8"))
}

/// The preflight seams of a tool case whose builder lists the .NET Framework SDKs of the stand-in `key`.
fn netfx_seams(key: &NetfxKey) -> String {
    format!("{ANSWERING} {}", key.seam())
}

/// Whether the routed command printed a `UE_ROOT` naming the engine `version` of `root`.
fn saw_the_engine(outcome: &Outcome, root: &Path, version: &str) -> bool {
    let engine = root.join(version).display().to_string();
    outcome.stdout.lines().any(|line| line == engine)
}

/// A repo whose manifest pins an Unreal Engine the builder has goes remote, with no line about unreal, and its command
/// sees the engine of that version.
#[test]
fn a_repo_pinning_an_unreal_the_builder_has_routes_and_sends_its_version() {
    let case = client_case("client-unreal-served");
    write(&case, MANIFEST, "[tools]\nunreal = \"5.8.0\"\n");
    let root = unreal_root(&case, &["5.7.3", "5.8.0"]);

    let outcome = a_routed_unreal_run(&case, &root, None);

    assert!(saw_the_engine(&outcome, &root, "5.8.0"), "{outcome:?}");
    assert!(!outcome.stderr.contains("unreal"), "{outcome:?}");
}

/// A repo whose manifest pins an Unreal Engine the builder has not runs here, saying the versions it has.
#[test]
fn a_repo_pinning_an_unreal_the_builder_lacks_runs_here_saying_the_mismatch() {
    let case = client_case("client-unreal-lacking");
    write(&case, MANIFEST, "[tools]\nunreal = \"5.8\"\n");
    let root = unreal_root(&case, &["5.7.3"]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);
    let key = netfx_present(&case);

    a_toolchain_refusal_with(&case, &box_path, &[mismatch_of(&case, "unreal 5.8 exactly", "5.7.3")], |gate| {
        set_unreal_root(gate, Some(&root));
        gate.env(PREFLIGHT_SEAMS_VARIABLE, netfx_seams(&key));
    });
}

/// A repo pinning an Unreal Engine the builder has runs here when the builder lists no .NET Framework SDK, which
/// `UnrealBuildTool` needs, saying the SDK the builder lacks.
#[test]
fn a_repo_pinning_an_unreal_runs_here_when_the_builder_lacks_a_netfx_sdk() {
    let case = client_case("client-unreal-no-netfx");
    write(&case, MANIFEST, "[tools]\nunreal = \"5.8\"\n");
    let root = unreal_root(&case, &["5.8.0"]);
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);
    let key = NetfxKey::new();

    a_toolchain_refusal_with(&case, &box_path, &[mismatch_of(&case, "netfx-sdk 4.6.0 or later", "none")], |gate| {
        set_unreal_root(gate, Some(&root));
        gate.env(PREFLIGHT_SEAMS_VARIABLE, netfx_seams(&key));
    });
}

/// A repo that pins no Unreal Engine asks the builder for none: the run goes remote though the builder has an engine,
/// and its command sees no `UE_ROOT`, the builder's inherited one removed.
#[test]
fn a_repo_with_no_unreal_pin_sends_no_unreal_need_or_version() {
    let case = client_case("client-unreal-unpinned");
    let root = unreal_root(&case, &["5.8.0"]);

    let outcome = a_routed_unreal_run(&case, &root, Some(STALE_UE_ROOT));

    assert!(outcome.stdout.lines().any(|line| line == "fake-tool: UE_ROOT is not set"), "{outcome:?}");
    assert!(!outcome.stderr.contains("unreal"), "{outcome:?}");
}

/// A repo whose manifest takes any Unreal Engine, `unreal = ""`, routes with the newest engine the builder has, and its
/// command sees that engine over the `UE_ROOT` the builder inherited.
#[test]
fn a_repo_with_an_any_version_unreal_entry_routes_with_the_newest_engine_in_ue_root() {
    let case = client_case("client-unreal-any");
    write(&case, MANIFEST, "[tools]\nunreal = \"\"\n");
    let root = unreal_root(&case, &["5.7.3", "5.10.0", "5.8.0"]);

    let outcome = a_routed_unreal_run(&case, &root, Some(STALE_UE_ROOT));

    assert!(saw_the_engine(&outcome, &root, "5.10.0"), "{outcome:?}");
}

/// A partial pin sends the highest engine of the builder that meets it.
#[test]
fn a_partial_unreal_pin_sends_the_highest_matching_install() {
    let case = client_case("client-unreal-partial-pin");
    write(&case, MANIFEST, "[tools]\nunreal = \"5.8\"\n");
    let root = unreal_root(&case, &["5.8.0", "5.8.2", "5.9.0"]);

    let outcome = a_routed_unreal_run(&case, &root, None);

    assert!(saw_the_engine(&outcome, &root, "5.8.2"), "{outcome:?}");
}

/// A routed run of a repo pinning an Unreal Engine reaches its command, through the box, with `UE_ROOT` naming the
/// engine chosen, over the `UE_ROOT` the builder inherited.
#[test]
fn a_routed_run_of_an_unreal_pinned_repo_reaches_its_command_with_ue_root() {
    let case = client_case("client-unreal-ue-root");
    write(&case, MANIFEST, "[tools]\nunreal = \"5.8.0\"\n");
    let root = unreal_root(&case, &["5.8.0"]);

    let outcome = a_routed_unreal_run(&case, &root, Some(STALE_UE_ROOT));

    assert!(saw_the_engine(&outcome, &root, "5.8.0"), "{outcome:?}");
    assert!(!outcome.stdout.contains(STALE_UE_ROOT), "{outcome:?}");
}

/// A routed run of a repo whose manifest pins an Unreal Engine and names a variable in its `[env]` reaches its command,
/// through the box, with that variable naming the same engine `UE_ROOT` names, over the value the builder inherited.
#[test]
fn a_routed_run_whose_manifest_names_an_engine_env_reaches_its_command_with_it() {
    let case = client_case("client-unreal-engine-env");
    write(
        &case,
        MANIFEST,
        "[tools]\nunreal = \"5.8.0\"\n[env]\nUE_MCP_TEST_ENGINE_ROOT = \"unreal\"\n",
    );
    let root = unreal_root(&case, &["5.8.0"]);
    let words = [r".\tool.exe", "env", "UE_ROOT", "env", "UE_MCP_TEST_ENGINE_ROOT", "mark", RAN];
    let stale = r"C:\stale\engine";

    let outcome = a_routed_unreal_run_of(&case, &root, &words, Some(STALE_UE_ROOT), &[("UE_MCP_TEST_ENGINE_ROOT", stale)]);

    // The command prints `UE_ROOT`, then the manifest's variable, each on its own line: both name the engine.
    let engine = root.join("5.8.0").display().to_string();
    assert!(outcome.stdout.contains(&format!("{engine}\n{engine}\n")), "{outcome:?}");
    assert!(!outcome.stdout.contains("UE_MCP_TEST_ENGINE_ROOT is not set"), "{outcome:?}");
    assert!(!outcome.stdout.contains(stale), "the inherited value is gone: {outcome:?}");
    assert!(
        !outcome.stderr.contains("toolchain.toml"),
        "the manifest reads without a problem: {outcome:?}"
    );
}

/// A Ctrl+C raised just before the manifest is read ends the run as an interrupt before the preflight: nothing reaches
/// the builder, and the command runs nowhere.
#[test]
fn a_ctrl_c_at_the_manifest_read_ends_the_run_before_the_preflight() {
    let case = client_case("client-tool-ctrl-c");
    write(&case, MANIFEST, "[tools]\npnpm = \"10\"\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "manifest"],
        ..Tuned::default()
    };
    let gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "mark", RAN, "out", "ran"]);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "nothing reached the builder, so nothing was pushed");
    assert!(!outcome.stderr.contains("gate: .gate/toolchain.toml"), "{outcome:?}");
    assert_eq!(runs(&case), (0, 0), "the command ran nowhere: {outcome:?}");
}

#[test]
fn a_builder_version_holding_escapes_is_refused_in_an_escaped_line() {
    let case = client_case("client-version-escaped");
    let steps = ssh_steps(&case, "ssh", &["version 9.9.9\u{1b}[2J\u{202e}"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!(
        r"gate: not routed: builder runs gate 9.9.9\u{{1b}}[2J\u{{202e}}, this PC {}",
        build_version(&case)
    );
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert!(!outcome.stderr.contains(['\u{1b}', '\u{202e}']), "no raw escape: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["version"]);
}

/// A preflight that fails as ssh does, with status 255 and a line that is no failure before the banner, so it is not
/// made again; the line holds ESC, BEL and a carriage return.
#[test]
fn a_preflight_s_failure_line_is_shown_escaped_as_its_last_update() {
    let case = client_case("client-preflight-escaped");
    let steps = ssh_steps(
        &case,
        "ssh",
        &["say-exit 255 \u{1b}[31mearlier-update\rlater \u{1b}]8;;http://x\u{7}link"],
    );

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains(r"gate: remote builder unreachable: later \u{1b}]8;;http://x\u{7}link"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains('\u{1b}'), "no raw ESC: {outcome:?}");
    assert!(
        !outcome.stderr.contains("earlier-update"),
        "only the line's last update is shown: {outcome:?}"
    );
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}
