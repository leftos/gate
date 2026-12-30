//! The Godot, Unreal and Blender a box run chooses for its command, and the environment names it sets for them.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::calls::{ReadBack, box_call, path_for_run, payload};
use super::engine_fixtures::{
    ENGINE_ENV_NAME, STALE_UE_ROOT, blender_root, engine_env, fake_blender, fake_godot, fake_unreal, godot_root, path_godot, run_box_with_engine_env,
    run_box_with_godot, run_box_with_unreal, unreal_build_version, unreal_root,
};
use super::fixtures::{field, renamed, run_box, snapshot, work_entries};
use crate::support::{Case, FAKE_TOOL, Outcome, box_payload, junction};

/// A run payload of `words`, snapshotted, with the `GodotVersion` `version` when given.
fn godot_payload(case: &Case, words: &[&str], version: Option<&str>) -> Value {
    let mut payload = box_payload(case, "k", words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    if let Some(version) = version {
        payload["GodotVersion"] = json!(version);
    }
    payload
}

/// A run with a `GodotVersion` runs a bare Godot console word as the install of that version from a root of two, and
/// the command sees `GODOT_PATH` naming it.
#[test]
fn box_run_runs_the_godot_install_of_the_chosen_version() {
    let case = Case::new("box_run_godot_chosen");
    let root = godot_root(&case);
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    let payload = godot_payload(&case, &["godot_CONSOLE.exe", "--version", "env", "GODOT_PATH"], Some("4.7.2"));

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[path_godot(&case)], None);

    let install = root.join("4.7.2").join("Godot_console.exe");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("4.7.2.stable.mono.official.x\n{}\n", install.display()),
        "{outcome:?}"
    );
    assert!(!root.join("4.3.0").join("ran").exists(), "the other install ran");
}

/// Every command of a run with a `GodotVersion` sees `GODOT_PATH`, whatever its first word, naming the install of that
/// version over the value the box inherited.
#[test]
fn box_run_sets_godot_path_over_an_inherited_one_for_any_command() {
    let case = Case::new("box_run_godot_path_inherited");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    let payload = godot_payload(&case, &[FAKE_TOOL, "env", "GODOT_PATH"], Some("4.7.2"));

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[], Some(r"C:\stale\Godot_console.exe"));

    let install = root.join("4.7.2").join("Godot_console.exe");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", install.display()), "{outcome:?}");
}

/// A run with no `GodotVersion` sets no `GODOT_PATH` and finds a Godot console word on the `PATH`, as any other word,
/// though the root holds an install.
#[test]
fn box_run_without_a_godot_version_sets_no_godot_path_and_reads_the_path() {
    let case = Case::new("box_run_godot_none");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    let payload = godot_payload(&case, &["Godot_console.exe", "--version", "env", "GODOT_PATH"], None);

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[path_godot(&case)], None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "1.1.1.stable.mono.official.p\nfake-tool: GODOT_PATH is not set\n",
        "{outcome:?}"
    );
    assert!(!root.join("4.7.2").join("ran").exists(), "the root's install ran");
}

/// A Godot console word of a run whose chosen version the root holds no plain install of fails to start, status 127,
/// and nothing runs: neither the Godot the `PATH` holds nor any install behind the root's folder.
fn assert_no_godot_started(outcome: &Outcome, path_godot: &Path) {
    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with("gate: could not start Godot_console.exe")),
        "{outcome:?}"
    );
    assert!(!path_godot.join("ran").exists(), "the Godot on the PATH ran");
}

/// An install of the chosen version behind a junction is never run, and with a root set nothing falls back to the
/// `PATH`: the command fails to start.
#[test]
fn box_run_never_runs_a_godot_install_behind_a_junction() {
    let case = Case::new("box_run_godot_junction");
    let root = godot_root(&case);
    let behind = case.folder().join("behind");
    fake_godot(&behind, "4.7.2.stable.mono.official.x\n");
    junction(&root.join("4.7.2"), &behind);
    let payload = godot_payload(&case, &["Godot_console.exe", "--version"], Some("4.7.2"));
    let path_godot = path_godot(&case);

    let outcome = run_box_with_godot(&case, &payload, Some(&root), std::slice::from_ref(&path_godot), None);

    assert_no_godot_started(&outcome, &path_godot);
    assert!(!behind.join("ran").exists(), "the install behind the junction ran");
}

/// With a root set and no install of the chosen version in it, a Godot console word fails to start rather than run the
/// Godot the `PATH` holds.
#[test]
fn box_run_with_a_root_lacking_the_chosen_godot_never_reads_the_path() {
    let case = Case::new("box_run_godot_missing_install");
    let root = godot_root(&case);
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    let payload = godot_payload(&case, &["Godot_console.exe", "--version"], Some("4.7.2"));
    let path_godot = path_godot(&case);

    let outcome = run_box_with_godot(&case, &payload, Some(&root), std::slice::from_ref(&path_godot), None);

    assert_no_godot_started(&outcome, &path_godot);
    assert!(!root.join("4.3.0").join("ran").exists(), "the other install ran");
}

/// A run with a chosen version for which no Godot program is found anywhere gives its command no `GODOT_PATH` at all,
/// the box's own inherited value removed rather than passed on as if the gate had set it.
#[test]
fn box_run_with_no_godot_found_unsets_an_inherited_godot_path() {
    let case = Case::new("box_run_godot_path_unset");
    let root = godot_root(&case);
    let payload = godot_payload(&case, &[FAKE_TOOL, "env", "GODOT_PATH"], Some("4.7.2"));

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[], Some(r"C:\stale\Godot_console.exe"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "fake-tool: GODOT_PATH is not set\n", "{outcome:?}");
}

/// With no root, a run with a chosen version finds a Godot console word on the `PATH`, and every command sees
/// `GODOT_PATH` naming the Godot found there, a Godot word's own program or the `PATH`'s `Godot_console.exe`.
#[test]
fn box_run_without_a_root_takes_the_godot_on_the_path() {
    for (name, words, answer) in [
        (
            "box_run_godot_no_root_word",
            &["Godot_console.exe", "--version", "env", "GODOT_PATH"][..],
            "1.1.1.stable.mono.official.p\n",
        ),
        ("box_run_godot_no_root_other", &[FAKE_TOOL, "env", "GODOT_PATH"][..], ""),
    ] {
        let case = Case::new(name);
        let path_godot = path_godot(&case);
        let payload = godot_payload(&case, words, Some("4.7.2"));

        let outcome = run_box_with_godot(&case, &payload, None, std::slice::from_ref(&path_godot), None);

        let found = path_godot.join("Godot_console.exe");
        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        assert_eq!(outcome.stdout, format!("{answer}{}\n", found.display()), "{name}: {outcome:?}");
    }
}

/// A `GodotVersion` that is not three runs of digits is refused with the usage line before anything is checked out,
/// as it would be joined into a path.
#[test]
fn box_run_refuses_a_godot_version_that_is_no_version() {
    let case = Case::new("box_run_godot_version_refused");
    let long = "9".repeat(250);
    let long_line = format!("gate: box payload GodotVersion is not a version: '{}…'", "9".repeat(200));
    let refusing = [
        (json!("4.7"), "gate: box payload GodotVersion is not a version: '4.7'".to_owned()),
        (json!("4.7.2.1"), "gate: box payload GodotVersion is not a version: '4.7.2.1'".to_owned()),
        (
            json!(r"..\4.7.2"),
            r"gate: box payload GodotVersion is not a version: '..\4.7.2'".to_owned(),
        ),
        (json!("4.7.x"), "gate: box payload GodotVersion is not a version: '4.7.x'".to_owned()),
        (json!("4..2"), "gate: box payload GodotVersion is not a version: '4..2'".to_owned()),
        (json!(""), "gate: box payload GodotVersion is not a version: ''".to_owned()),
        (
            json!("4.7.2\u{1b}"),
            "gate: box payload GodotVersion is not a version: '4.7.2\\u{1b}'".to_owned(),
        ),
        (json!(4), "gate: box payload GodotVersion is not a version: '4'".to_owned()),
        (json!(long), long_line),
    ];
    let payload = godot_payload(&case, &[FAKE_TOOL, "exit", "0"], None);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);

    for (version, line) in refusing {
        let mut refused = payload.clone();
        refused["GodotVersion"] = version;

        let outcome = run_box(&case, &refused);

        assert_eq!(outcome.code, Some(2), "{line}: {outcome:?}");
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, format!("{line}\n"), "{outcome:?}");
        assert_eq!(work_entries(&payload), laid, "nothing is checked out or run");
    }
}

/// A run payload of `words`, snapshotted, with the `UnrealVersion` `version` when given.
fn unreal_payload(case: &Case, words: &[&str], version: Option<&str>) -> Value {
    let mut payload = box_payload(case, "k", words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    if let Some(version) = version {
        payload["UnrealVersion"] = json!(version);
    }
    payload
}

/// Every command of a run with an `UnrealVersion` sees `UE_ROOT` naming the root's engine of that version, out of a
/// root of two, over the value the box inherited.
#[test]
fn box_run_sets_ue_root_to_the_chosen_unreal_over_an_inherited_one() {
    let case = Case::new("box_run_unreal_chosen");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.7.3"), "5.7.3");
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), Some(STALE_UE_ROOT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", root.join("5.8.0").display()), "{outcome:?}");
}

/// A run with no `UnrealVersion` gives its command no `UE_ROOT`, the box's inherited one removed, though the root
/// holds an engine.
#[test]
fn box_run_without_an_unreal_version_removes_an_inherited_ue_root() {
    let case = Case::new("box_run_unreal_none");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], None);

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), Some(STALE_UE_ROOT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "fake-tool: UE_ROOT is not set\n", "{outcome:?}");
}

/// A run whose `EngineEnv` names a variable gives its command that variable naming the chosen engine, the same folder
/// `UE_ROOT` names, over the value the box inherited and over the caller's own `Env` pair for it.
#[test]
fn box_run_sets_an_engine_env_name_to_the_chosen_unreal_over_an_inherited_one() {
    let case = Case::new("box_run_engine_env_chosen");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.7.3"), "5.7.3");
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", ENGINE_ENV_NAME], Some("5.8.0"));
    payload["EngineEnv"] = engine_env();
    payload["Env"] = json!({ ENGINE_ENV_NAME: r"C:\pc\UE_5.8" });

    let outcome = run_box_with_engine_env(&case, &payload, Some(&root));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", root.join("5.8.0").display()), "{outcome:?}");
}

/// A run with an `EngineEnv` but no `UnrealVersion` gives its command none of the variable, the box's inherited one
/// removed, though the root holds an engine.
#[test]
fn box_run_without_an_unreal_version_removes_an_inherited_engine_env_name() {
    let case = Case::new("box_run_engine_env_none");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", ENGINE_ENV_NAME], None);
    payload["EngineEnv"] = engine_env();

    let outcome = run_box_with_engine_env(&case, &payload, Some(&root));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("fake-tool: {ENGINE_ENV_NAME} is not set\n"), "{outcome:?}");
}

/// An `EngineEnv` naming a variable the gate owns is refused with the usage line before anything is checked out.
#[test]
fn box_run_refuses_an_engine_env_name_the_gate_owns() {
    let case = Case::new("box_run_engine_env_refused");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));
    let mut laid = renamed(&payload, 1);
    laid.as_object_mut().expect("the payload is an object").remove("UnrealVersion");
    assert_eq!(run_box(&case, &laid).code, Some(0), "the first run lays the folder out");
    let entries = work_entries(&payload);
    payload["EngineEnv"] = json!({ "UE_ROOT": "unreal" });

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr, "gate: box payload EngineEnv sets UE_ROOT, a name the gate sets or refuses\n",
        "{outcome:?}"
    );
    assert_eq!(work_entries(&payload), entries, "nothing is checked out or run");
}

/// Checks a run whose `UnrealVersion` 5.8.0 did not resolve failed to start, status 127, with the one line saying why
/// `why` and nothing run.
fn assert_unreal_not_resolved(outcome: &Outcome, why: &str) {
    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    let said = format!("gate: could not resolve unreal 5.8.0: {why}");
    assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
}

/// A run whose chosen engine the root does not hold, whose root is unset, or whose engine folder reports another version
/// fails to start, status 127, saying why.
#[test]
fn box_run_with_a_root_lacking_the_chosen_unreal_fails_127_saying_why() {
    let case = Case::new("box_run_unreal_missing");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.7.3"), "5.7.3");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), Some(STALE_UE_ROOT));

    let file = unreal_build_version(&root.join("5.8.0"));
    assert_unreal_not_resolved(&outcome, &format!("{} is not a file", file.display()));

    let outcome = run_box_with_unreal(&case, &payload, None, Some(STALE_UE_ROOT));

    assert_unreal_not_resolved(&outcome, "GATE_UNREAL_ROOT is not set");

    fake_unreal(&root.join("5.8.0"), "5.7.3");

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    assert_unreal_not_resolved(&outcome, "named 5.8.0 but reports 5.7.3");
}

/// A name a repo's toolchain manifest `[env]` sets to the chosen Blender's `blender.exe`, as `EngineEnv` names it.
const BLENDER_ENV_NAME: &str = "BLENDER_EXE";

/// A stale value of [`BLENDER_ENV_NAME`] the box inherited, which no run's command may see.
const STALE_BLENDER_EXE: &str = r"C:\stale\blender.exe";

/// A run payload of `words`, snapshotted, whose `EngineEnv` names [`BLENDER_ENV_NAME`] as blender, with the
/// `BlenderVersion` `version` when given.
fn blender_payload(case: &Case, words: &[&str], version: Option<&str>) -> Value {
    let mut payload = box_payload(case, "k", words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    if let Some(version) = version {
        payload["BlenderVersion"] = json!(version);
    }
    payload["EngineEnv"] = json!({ BLENDER_ENV_NAME: "blender" });
    payload
}

/// `gate box run` of `payload` with the box's `GATE_BLENDER_ROOT` the folder `root` and its own [`BLENDER_ENV_NAME`]
/// `inherited`, each taken out of its environment when there is none.
fn run_box_with_blender(case: &Case, payload: &Value, root: Option<&Path>, inherited: Option<&str>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_BLENDER_ROOT", root);
    } else {
        command.env_remove("GATE_BLENDER_ROOT");
    }
    command.env("PATH", path_for_run(&[]));
    if let Some(inherited) = inherited {
        command.env(BLENDER_ENV_NAME, inherited);
    } else {
        command.env_remove(BLENDER_ENV_NAME);
    }
    command.finish_read()
}

/// A run with a `BlenderVersion` gives each blender `EngineEnv` name the `blender.exe` of the root's folder that
/// version meets, out of a root of two, over the value the box inherited.
#[test]
fn box_run_sets_a_blender_engine_env_name_to_the_chosen_blender_exe() {
    let case = Case::new("box_run_blender_chosen");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.1"), "Blender 5.1.0\n");
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n", root.join("Blender 5.2").join("blender.exe").display()),
        "{outcome:?}"
    );
}

/// A run takes the install the probe keeps for its `BlenderVersion`: a folder naming more of the version's parts that
/// holds no `blender.exe` is passed over for one naming fewer that does.
#[test]
fn box_run_takes_the_blender_the_probe_keeps_over_a_broken_folder_naming_more_parts() {
    let case = Case::new("box_run_blender_broken_full");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    fs::create_dir_all(root.join("5.2.2")).expect("the empty folder can be made");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n", root.join("Blender 5.2").join("blender.exe").display()),
        "{outcome:?}"
    );
}

/// A run takes the install the probe keeps for its `BlenderVersion`: a folder naming the version whose `blender.exe`
/// reports another is passed over for one that reports the version.
#[test]
fn box_run_takes_the_blender_the_probe_keeps_over_a_folder_reporting_another_version() {
    let case = Case::new("box_run_blender_misreporting");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    fake_blender(&root.join("5.2.2"), "Blender 5.2.1\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n", root.join("Blender 5.2").join("blender.exe").display()),
        "{outcome:?}"
    );
}

/// A run whose chosen Blender the root holds no folder for, or whose root is unset, fails to start, as a run whose
/// chosen engine does not resolve does, saying why.
#[test]
fn box_run_with_a_root_lacking_the_chosen_blender_fails_saying_why() {
    let case = Case::new("box_run_blender_missing");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.1"), "Blender 5.1.0\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));
    let assert_not_resolved = |outcome: &Outcome, why: &str| {
        assert_eq!(outcome.code, Some(127), "{outcome:?}");
        assert_eq!(outcome.stdout, "", "{outcome:?}");
        let said = format!("gate: could not resolve blender 5.2.2: {why}");
        assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
    };

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_not_resolved(
        &outcome,
        &format!("GATE_BLENDER_ROOT {} holds no folder for blender 5.2.2", root.display()),
    );

    let outcome = run_box_with_blender(&case, &payload, None, Some(STALE_BLENDER_EXE));

    assert_not_resolved(&outcome, "GATE_BLENDER_ROOT is not set");
}

/// A run whose chosen Blender's one matching folder reports another version fails to start, saying that folder's
/// reason rather than that the root holds no folder for it.
#[test]
fn box_run_with_the_one_blender_folder_reporting_another_version_fails_saying_so() {
    let case = Case::new("box_run_blender_one_misreporting");
    let root = blender_root(&case);
    fake_blender(&root.join("5.2.2"), "Blender 5.2.1\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    let said = "gate: could not resolve blender 5.2.2: named 5.2.2 but reports 5.2.1";
    assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
}

/// A run with a blender `EngineEnv` name but no `BlenderVersion` gives its command none of the variable, the box's
/// inherited one removed, though the root holds an install.
#[test]
fn box_run_removes_an_inherited_blender_engine_env_name_with_no_blender_version() {
    let case = Case::new("box_run_blender_none");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], None);

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("fake-tool: {BLENDER_ENV_NAME} is not set\n"), "{outcome:?}");
}

/// An engine of the chosen version behind a junction is never taken: the run fails to start.
#[test]
fn box_run_never_resolves_an_unreal_behind_a_junction() {
    let case = Case::new("box_run_unreal_junction");
    let root = unreal_root(&case);
    let behind = case.folder().join("behind");
    fake_unreal(&behind, "5.8.0");
    junction(&root.join("5.8.0"), &behind);
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    let linked = root.join("5.8.0");
    let why = format!(
        "cannot read {}: {} is a link or a junction",
        unreal_build_version(&linked).display(),
        linked.display()
    );
    assert_unreal_not_resolved(&outcome, &why);
}

/// A run refuses a root inside its own folders, as the preflight's probe does, though the engine there is plain.
#[test]
fn box_run_refuses_an_unreal_root_overlapping_the_run_s_folders() {
    let case = Case::new("box_run_unreal_root_inside");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));
    let above = Path::new(field(&payload, "Work"))
        .parent()
        .expect("the work folder has a parent")
        .to_path_buf();
    let root = above.join("unreal");
    fake_unreal(&root.join("5.8.0"), "5.8.0");

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    let why = format!("GATE_UNREAL_ROOT {} overlaps {}, which a run writes", root.display(), above.display());
    assert_unreal_not_resolved(&outcome, &why);
}

/// A run refuses a root that is itself a junction, though the engine behind it is plain.
#[test]
fn box_run_refuses_an_unreal_root_that_is_a_junction() {
    let case = Case::new("box_run_unreal_root_junction");
    let behind = unreal_root(&case);
    fake_unreal(&behind.join("5.8.0"), "5.8.0");
    let root = case.folder().join("linked-root");
    junction(&root, &behind);
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    let why = format!("GATE_UNREAL_ROOT {}: {} is a link or a junction", root.display(), root.display());
    assert_unreal_not_resolved(&outcome, &why);
}

/// An `UnrealVersion` that is not three runs of digits is refused with the usage line before anything is checked out,
/// as it would be joined into a path; a null one is no version at all.
#[test]
fn box_run_refuses_an_unreal_version_that_is_no_version() {
    let case = Case::new("box_run_unreal_version_refused");
    let refusing = [
        (json!("5.8"), "gate: box payload UnrealVersion is not a version: '5.8'"),
        (json!("5.8.0.1"), "gate: box payload UnrealVersion is not a version: '5.8.0.1'"),
        (json!(r"..\5.8.0"), r"gate: box payload UnrealVersion is not a version: '..\5.8.0'"),
        (json!("05.8.0"), "gate: box payload UnrealVersion is not a version: '05.8.0'"),
        (json!(""), "gate: box payload UnrealVersion is not a version: ''"),
        (json!(5), "gate: box payload UnrealVersion is not a version: '5'"),
    ];
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], None);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);

    for (version, line) in refusing {
        let mut refused = payload.clone();
        refused["UnrealVersion"] = version;

        let outcome = run_box(&case, &refused);

        assert_eq!(outcome.code, Some(2), "{line}: {outcome:?}");
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, format!("{line}\n"), "{outcome:?}");
        assert_eq!(work_entries(&payload), laid, "nothing is checked out or run");
    }

    let mut null = payload.clone();
    null["UnrealVersion"] = Value::Null;

    let outcome = run_box_with_unreal(&case, &null, None, Some(STALE_UE_ROOT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "fake-tool: UE_ROOT is not set\n", "{outcome:?}");
}

/// `UE_ROOT` is the engine a run resolves, so a caller's value for it is refused as a machine path the builder keeps.
#[test]
fn box_run_refuses_ue_root_as_a_caller_env_pair() {
    let case = Case::new("box_run_ue_root_env");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], None);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);
    payload["Env"] = json!({"UE_ROOT": r"C:\x\UE_5.8"});

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr, "gate: box payload Env sets UE_ROOT, a machine path the builder keeps\n",
        "{outcome:?}"
    );
    assert_eq!(work_entries(&payload), laid, "nothing is checked out or run");
}
