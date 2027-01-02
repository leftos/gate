//! The Godot, Unreal and Blender installs a preflight lists, the .NET Framework SDKs, and a pending reboot.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::calls::{BoxCall, Folders, ReadBack, box_call, gate_box, lines, passed, path_with_git};
use super::engine_fixtures::{
    UNREACHED_PROBE_DRAIN_MS, UNREACHED_PROBE_LIMIT_MS, after_sdks, blender_root, fake_blender, fake_godot, fake_godot_first, fake_unreal,
    fake_unreal_text, godot_root, needing, probed, tool_stubs, unreal_build_version, unreal_root,
};
use super::fixtures::{after_boot, preflight_seamed};
use crate::support::{Case, NetfxKey, Outcome, RebootKey, junction};

/// A `gate box preflight` needing `needs`, its `PATH` the stub folders `stubs` then git's folder, so no dotnet is
/// found and the sdks line says `none`, not yet started.
fn preflight_call(case: &Case, needs: &Value, stubs: &[PathBuf]) -> BoxCall {
    let folders = Folders::new(case);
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
    command.env("PATH", path_with_git(stubs));
    command
}

/// A `gate box preflight` as [`preflight_call`] makes it, and its `GATE_GODOT_ROOT` the folder `root`, taken out of
/// the box's environment when there is none.
fn probed_with_root(case: &Case, needs: &Value, stubs: &[PathBuf], root: Option<&Path>) -> Outcome {
    let mut command = preflight_call(case, needs, stubs);
    if let Some(root) = root {
        command.env("GATE_GODOT_ROOT", root);
    } else {
        command.env_remove("GATE_GODOT_ROOT");
    }
    command.finish_read()
}

/// Every Godot the root names is probed, and the line carries every version found, by number and without repeats.
#[test]
fn preflight_says_every_godot_the_root_names() {
    let case = Case::new("preflight_godot_root");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.3.0,4.7.2"], "{outcome:?}");
}

/// A probe bound a case reaches with an install that never answers; what the case's line says does not depend on
/// whether another install answers within it.
const REACHED_PROBE_LIMIT_MS: &str = "3000";

/// A `gate box preflight` needing Godot under the root `root`, its probes given `limit_ms`.
fn godot_within(case: &Case, root: &Path, limit_ms: &str) -> Outcome {
    let folders = Folders::new(case);
    let mut command = box_call(
        case,
        &[
            "box",
            "--test-probe-limit-ms",
            limit_ms,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &needing(&folders, &json!({"godot": "4.7.2"})),
    );
    command.env("PATH", path_with_git(&[])).env("GATE_GODOT_ROOT", root);
    command.finish_read()
}

/// An install that gives no answer by the deadline is listed as the version its folder is named for, as a run finds it
/// by that name.
#[test]
fn preflight_lists_a_godot_that_gives_no_answer_by_its_folder_s_name() {
    let case = Case::new("preflight_godot_no_answer");
    let root = godot_root(&case);
    let never = case.folder().join("never").display().to_string();
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    fake_godot_first(&root.join("4.3.0"), &["wait", &never]);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");

    let outcome = godot_within(&case, &root, REACHED_PROBE_LIMIT_MS);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.3.0,4.7.2"], "{outcome:?}");
}

/// The installs of a root are asked at once: the first by name answers only once the second's program has started.
#[test]
fn preflight_asks_its_godot_installs_at_once() {
    let case = Case::new("preflight_godot_at_once");
    let root = godot_root(&case);
    let started = case.folder().join("started");
    let marker = started.display().to_string();
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    fake_godot_first(&root.join("4.3.0"), &["wait", &marker]);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    fake_godot_first(&root.join("4.7.2"), &["write", &marker, "started"]);

    let outcome = godot_within(&case, &root, UNREACHED_PROBE_LIMIT_MS);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.3.0,4.7.2"], "{outcome:?}");
    assert!(started.exists(), "the second install ran: {outcome:?}");
}

/// An install that gives no answer and whose folder is not named a full version is left out.
#[test]
fn preflight_leaves_out_an_unanswering_godot_whose_folder_is_no_full_version() {
    let case = Case::new("preflight_godot_no_answer_misnamed");
    let root = godot_root(&case);
    let never = case.folder().join("never").display().to_string();
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    fake_godot(&root.join("4.7"), "4.7.2.stable.mono.official.x\n");
    fake_godot_first(&root.join("4.7"), &["wait", &never]);

    let outcome = godot_within(&case, &root, REACHED_PROBE_LIMIT_MS);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.3.0"], "{outcome:?}");
}

/// A root that names no Godot install is missing, as any other tool the box does not find.
#[test]
fn preflight_says_a_root_holding_no_godot_is_missing() {
    let case = Case::new("preflight_godot_root_empty");
    let root = godot_root(&case);

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot missing"], "{outcome:?}");
}

/// With no `GATE_GODOT_ROOT` the probe runs the `Godot_console.exe` the box's `PATH` holds.
#[test]
fn preflight_says_the_godot_on_the_path_without_a_root() {
    let case = Case::new("preflight_godot_on_path");
    let stub = case.folder().join("stub");
    fake_godot(&stub, "4.7.2.stable.mono.official.x\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[stub], None);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.7.2"], "{outcome:?}");
}

/// An install that answers with no version is skipped with the line it wrote, not said as one the box has.
#[test]
fn preflight_says_a_godot_answering_with_no_version_is_skipped() {
    let case = Case::new("preflight_godot_no_version");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "hello\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool godot skipped: Godot_console.exe --version gave no version: hello"],
        "{outcome:?}"
    );
}

/// A root that is no absolute path on a drive is refused with its path, so a relative one is never listed in one
/// folder and run from another.
#[test]
fn preflight_skips_a_godot_root_that_is_no_drive_path() {
    let case = Case::new("preflight_godot_root_no_drive");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(Path::new("godot")));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool godot skipped: GATE_GODOT_ROOT godot is not an absolute path on a drive"],
        "{outcome:?}"
    );
}

/// A root naming no folder the box can read is skipped with the folder and why it cannot be read.
#[test]
fn preflight_skips_a_godot_root_it_cannot_read() {
    let case = Case::new("preflight_godot_root_unreadable");
    let root = case.folder().join("no-such-root");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    let unreadable = fs::read_dir(&root).expect_err("the root is no folder");
    let said = format!(
        "gate: remote tool godot skipped: cannot read GATE_GODOT_ROOT {}: {unreadable}",
        root.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
}

/// An install inside the run's own folders is refused, as a program of any other probe found inside a worktree is,
/// and never runs.
#[test]
fn preflight_refuses_a_godot_inside_the_run_s_folders() {
    let case = Case::new("preflight_godot_inside_the_run");
    let folders = Folders::new(&case);
    let root = Path::new(&folders.work).parent().expect("the work folder has a parent").to_path_buf();
    let install = root.join("inst");
    fake_godot(&install, "9.9.9.stable.mono.official.x\n");

    let outcome = probed_with_root(&case, &json!({"godot": "9.9.9"}), &[], Some(&root));

    let program = install.join("Godot_console.exe");
    let said = format!(
        "gate: remote tool godot skipped: cannot run {}: {} lies inside the worktree",
        program.display(),
        program.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
    assert!(!install.join("ran").exists(), "the refused install ran");
}

/// A subfolder of the root that is a junction is not followed: the install behind it is neither probed nor run.
#[test]
fn preflight_skips_a_godot_behind_a_junction() {
    let case = Case::new("preflight_godot_behind_a_junction");
    let root = godot_root(&case);
    let behind = case.folder().join("behind");
    fake_godot(&behind, "9.9.9.stable.mono.official.x\n");
    junction(&root.join("linked"), &behind);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.7.2"], "{outcome:?}");
    assert!(!behind.join("ran").exists(), "the install behind the junction ran");

    // A root whose only install is behind a junction is skipped with its reason, not said missing.
    let only = Case::new("preflight_godot_only_a_junction");
    let root = godot_root(&only);
    let behind = only.folder().join("behind");
    fake_godot(&behind, "9.9.9.stable.mono.official.x\n");
    junction(&root.join("linked"), &behind);

    let outcome = probed_with_root(&only, &json!({"godot": "4.7.2"}), &[], Some(&root));

    let linked = root.join("linked");
    let said = format!(
        "gate: remote tool godot skipped: cannot run {}: {} is a link or a junction",
        linked.join("Godot_console.exe").display(),
        linked.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
    assert!(!behind.join("ran").exists(), "the install behind the junction ran");
}

/// An install whose folder is not named the version it answers with is left out of the line, as a run finds an install
/// by its folder's name; a root whose only install is misnamed is skipped with that reason.
#[test]
fn preflight_leaves_out_a_godot_whose_folder_is_named_another_version() {
    let case = Case::new("preflight_godot_misnamed");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7"), "4.7.2.stable.mono.official.x\n");
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.3.0"], "{outcome:?}");

    let only = Case::new("preflight_godot_only_misnamed");
    let root = godot_root(&only);
    fake_godot(&root.join("4.7"), "4.7.2.stable.mono.official.x\n");

    let outcome = probed_with_root(&only, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool godot skipped: named 4.7 but reports 4.7.2"],
        "{outcome:?}"
    );
}

/// A `gate box preflight` needing `unreal`, its `GATE_UNREAL_ROOT` the folder `root`, taken out of the box's
/// environment when there is none.
fn probed_with_unreal_root(case: &Case, root: Option<&Path>) -> Outcome {
    let mut command = preflight_call(case, &json!({"unreal": "5.8.0"}), &[]);
    if let Some(root) = root {
        command.env("GATE_UNREAL_ROOT", root);
    } else {
        command.env_remove("GATE_UNREAL_ROOT");
    }
    command.finish_read()
}

/// Every engine the root names is read, and the line carries every version found, by number and without repeats.
#[test]
fn preflight_says_every_unreal_the_root_names() {
    let case = Case::new("preflight_unreal_root");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.10.0"), "5.10.0");
    fake_unreal(&root.join("5.7.3"), "5.7.3");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.7.3,5.10.0"], "{outcome:?}");
}

/// A root that holds no engine, a subfolder with no `Build.version` among its entries, is missing.
#[test]
fn preflight_says_a_root_holding_no_unreal_is_missing() {
    let case = Case::new("preflight_unreal_root_empty");
    let root = unreal_root(&case);
    fs::create_dir_all(root.join("5.8.0").join("Engine")).expect("a folder with no Build.version can be made");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal missing"], "{outcome:?}");
}

/// A `gate box preflight` needing `blender`, its `GATE_BLENDER_ROOT` the folder `root`, taken out of the box's
/// environment when there is none.
fn probed_with_blender_root(case: &Case, root: Option<&Path>) -> Outcome {
    let mut command = preflight_call(case, &json!({"blender": "5.2.2"}), &[]);
    if let Some(root) = root {
        command.env("GATE_BLENDER_ROOT", root);
    } else {
        command.env_remove("GATE_BLENDER_ROOT");
    }
    command.finish_read()
}

/// Every Blender the root names is run, a folder named for a minor or a full version alike, and the line carries every
/// version found, by number.
#[test]
fn preflight_says_every_blender_the_root_names() {
    let case = Case::new("preflight_blender_root");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    fake_blender(&root.join("5.1.0"), "Blender 5.1.0\n");

    let outcome = probed_with_blender_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool blender 5.1.0,5.2.2"], "{outcome:?}");
}

/// An install whose folder names a version the one it reports does not meet is left out, as a run finds an install by
/// its folder's name; a root whose only install is misnamed is skipped with that reason.
#[test]
fn preflight_leaves_out_a_blender_whose_folder_is_named_another_version() {
    let case = Case::new("preflight_blender_misnamed");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.3"), "Blender 5.2.2 LTS\n");

    let outcome = probed_with_blender_root(&case, Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool blender skipped: named Blender 5.3 but reports 5.2.2"],
        "{outcome:?}"
    );
}

/// With no `GATE_BLENDER_ROOT` blender is missing: nothing is looked for along the `PATH`.
#[test]
fn preflight_says_blender_missing_with_no_root() {
    let case = Case::new("preflight_blender_no_root");
    let stub = case.folder().join("stub");
    fake_blender(&stub, "Blender 5.2.2 LTS\n");

    let mut command = preflight_call(&case, &json!({"blender": "5.2.2"}), &[stub]);
    command.env_remove("GATE_BLENDER_ROOT");
    let outcome = command.finish_read();

    assert_eq!(after_sdks(&outcome), ["gate: remote tool blender missing"], "{outcome:?}");
}

/// A `gate box preflight` needing `netfx-sdk`, its probe pointed at the key `key` by `--test-netfx-key`.
fn probed_netfx(case: &Case, key: &NetfxKey) -> Outcome {
    let folders = Folders::new(case);
    let mut command = box_call(
        case,
        &[
            "box",
            "--test-probe-limit-ms",
            UNREACHED_PROBE_LIMIT_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "--test-netfx-key",
            key.path(),
            "preflight",
        ],
        &needing(&folders, &json!({"netfx-sdk": "4.6.0"})),
    );
    command.env("PATH", path_with_git(&[]));
    command.finish_read()
}

/// Every .NET Framework SDK the key lists with a folder that exists is said, by number.
#[test]
fn preflight_says_every_netfx_sdk_the_key_lists() {
    let case = Case::new("preflight_netfx_sdk");
    let sdks = case.folder().join("netfx");
    let key = NetfxKey::new().with_sdk("4.8", &sdks.join("4.8")).with_sdk("4.6.2", &sdks.join("4.6.2"));

    let outcome = probed_netfx(&case, &key);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool netfx-sdk 4.6.2,4.8"], "{outcome:?}");
}

/// A key that is not there lists no SDK, so the SDK is missing.
#[test]
fn preflight_says_netfx_sdk_is_missing_with_no_key() {
    let case = Case::new("preflight_netfx_sdk_missing");
    let key = NetfxKey::new();

    let outcome = probed_netfx(&case, &key);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool netfx-sdk missing"], "{outcome:?}");
}

/// A preflight whose reboot key exists says a reboot is pending, exactly once, right after the boot line.
#[test]
fn preflight_says_a_pending_reboot() {
    let case = Case::new("preflight_reboot_pending");
    let folders = Folders::new(&case);
    let key = RebootKey::new();

    let outcome = preflight_seamed(&case, &folders, &["--test-box-reboot-key", key.path()]);

    let printed = passed(&outcome);
    assert_eq!(after_boot(&printed).0, Some("gate: remote reboot pending"), "{outcome:?}");
    assert_eq!(
        printed.iter().filter(|line| **line == "gate: remote reboot pending").count(),
        1,
        "the reboot line is said once: {outcome:?}"
    );
}

/// A preflight whose reboot key does not exist says no reboot line.
#[test]
fn preflight_says_no_reboot_with_no_key() {
    let case = Case::new("preflight_reboot_none");
    let folders = Folders::new(&case);
    let key = RebootKey::new().absent();

    let outcome = preflight_seamed(&case, &folders, &["--test-box-reboot-key", key.path()]);

    let printed = passed(&outcome);
    assert!(
        after_boot(&printed).0.is_some_and(|line| line.starts_with("gate: remote sdks ")),
        "{outcome:?}"
    );
    assert!(!printed.iter().any(|line| line.contains("reboot pending")), "{outcome:?}");
}

/// A preflight whose reboot key cannot be read says so on stderr and still passes, its stdout holding no reboot line:
/// the key's last component is longer than a registry key name may be, so the open fails.
#[test]
fn preflight_says_an_unreadable_reboot_key_on_stderr_and_still_passes() {
    let case = Case::new("preflight_reboot_unreadable");
    let folders = Folders::new(&case);
    let key = format!(r"Software\gate-tests\{}", "x".repeat(300));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-reboot-key", &key]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!lines(&outcome.stdout).contains(&"gate: remote reboot pending"), "{outcome:?}");
    let failures: Vec<&str> = outcome
        .stderr
        .lines()
        .filter(|line| line.starts_with("gate: remote could not read the reboot keys: "))
        .collect();
    assert_eq!(failures.len(), 1, "{outcome:?}");
}

/// With no `GATE_UNREAL_ROOT` the engine is missing: nothing is looked for along the `PATH`.
#[test]
fn preflight_says_unreal_is_missing_with_no_root() {
    let case = Case::new("preflight_unreal_no_root");

    let outcome = probed_with_unreal_root(&case, None);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal missing"], "{outcome:?}");
}

/// A root that is no absolute path on a drive is refused with its path.
#[test]
fn preflight_skips_an_unreal_root_that_is_no_drive_path() {
    let case = Case::new("preflight_unreal_root_no_drive");

    let outcome = probed_with_unreal_root(&case, Some(Path::new("unreal")));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool unreal skipped: GATE_UNREAL_ROOT unreal is not an absolute path on a drive"],
        "{outcome:?}"
    );
}

/// A root that overlaps a folder a run writes is refused, though it holds an engine: one inside the folder the box
/// keeps its work folders in, and one holding that folder; the line names the folder it overlaps.
#[test]
fn preflight_skips_an_unreal_root_overlapping_the_run_s_folders() {
    for (name, inside) in [("inside", true), ("holding", false)] {
        let case = Case::new(&format!("preflight_unreal_root_overlap_{name}"));
        let folders = Folders::new(&case);
        let above = Path::new(&folders.work).parent().expect("the work folder has a parent").to_path_buf();
        let root = if inside { above.join("unreal") } else { case.folder().clone() };
        fake_unreal(&root.join("5.8.0"), "5.8.0");

        let outcome = probed_with_unreal_root(&case, Some(&root));

        let said = format!(
            "gate: remote tool unreal skipped: GATE_UNREAL_ROOT {} overlaps {}, which a run writes",
            root.display(),
            above.display()
        );
        assert_eq!(after_sdks(&outcome), [said.as_str()], "{name}: {outcome:?}");
    }
}

/// An engine whose folder, or whose `Engine` folder, is a junction is left out; a root whose only engine is behind a
/// junction is skipped with that reason.
#[test]
fn preflight_leaves_out_an_unreal_behind_a_junction() {
    let case = Case::new("preflight_unreal_behind_a_junction");
    let root = unreal_root(&case);
    let behind = case.folder().join("behind");
    fake_unreal(&behind.join("9.9.9"), "9.9.9");
    junction(&root.join("9.9.9"), &behind.join("9.9.9"));
    fs::create_dir_all(root.join("5.7.3")).expect("an engine folder can be made");
    junction(&root.join("5.7.3").join("Engine"), &behind.join("9.9.9").join("Engine"));
    fake_unreal(&root.join("5.8.0"), "5.8.0");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.8.0"], "{outcome:?}");

    let only = Case::new("preflight_unreal_only_a_junction");
    let root = unreal_root(&only);
    let behind = only.folder().join("behind");
    fake_unreal(&behind, "9.9.9");
    junction(&root.join("9.9.9"), &behind);

    let outcome = probed_with_unreal_root(&only, Some(&root));

    let linked = root.join("9.9.9");
    let said = format!(
        "gate: remote tool unreal skipped: cannot read {}: {} is a link or a junction",
        unreal_build_version(&linked).display(),
        linked.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
}

/// An engine whose folder is not named the version its `Build.version` reports is left out of the line, as a run finds
/// an engine by its folder's name; a root whose only engine is misnamed is skipped with that reason.
#[test]
fn preflight_leaves_out_an_unreal_whose_folder_is_named_another_version() {
    let case = Case::new("preflight_unreal_misnamed");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.8"), "5.8.0");
    fake_unreal(&root.join("5.7.3"), "5.7.3");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.7.3"], "{outcome:?}");

    let only = Case::new("preflight_unreal_only_misnamed");
    let root = unreal_root(&only);
    fake_unreal(&root.join("5.8"), "5.8.0");

    let outcome = probed_with_unreal_root(&only, Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool unreal skipped: named 5.8 but reports 5.8.0"],
        "{outcome:?}"
    );
}

/// An engine whose `Build.version` is not the JSON object of three integer parts is left out; a root whose only
/// engine is one such is skipped with the file it read.
#[test]
fn preflight_leaves_out_an_unreal_whose_build_version_is_not_json() {
    let case = Case::new("preflight_unreal_not_json");
    let root = unreal_root(&case);
    fake_unreal_text(&root.join("5.8.0"), "not json");
    fake_unreal(&root.join("5.7.3"), "5.7.3");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.7.3"], "{outcome:?}");

    for (name, text) in [
        ("not_json", "not json"),
        ("text_parts", r#"{"MajorVersion": "5", "MinorVersion": 8, "PatchVersion": 0}"#),
        ("no_patch", r#"{"MajorVersion": 5, "MinorVersion": 8}"#),
        ("negative", r#"{"MajorVersion": 5, "MinorVersion": -8, "PatchVersion": 0}"#),
        ("array", "[5, 8, 0]"),
    ] {
        let only = Case::new(&format!("preflight_unreal_only_{name}"));
        let root = unreal_root(&only);
        fake_unreal_text(&root.join("5.8.0"), text);

        let outcome = probed_with_unreal_root(&only, Some(&root));

        let said = format!(
            "gate: remote tool unreal skipped: {} gives no integer MajorVersion, MinorVersion and PatchVersion",
            unreal_build_version(&root.join("5.8.0")).display()
        );
        assert_eq!(after_sdks(&outcome), [said.as_str()], "{name}: {outcome:?}");
    }
}

#[test]
fn preflight_without_needs_says_nothing_after_the_sdks_line() {
    for (name, needs) in [("empty", json!({})), ("null", Value::Null)] {
        let case = Case::new(&format!("preflight_no_needs_{name}"));

        let outcome = probed(&case, &needs, &[("node", "@echo v24.19.0\r\n")]);

        assert_eq!(after_sdks(&outcome), Vec::<&str>::new(), "{name}: {outcome:?}");
    }
    let case = Case::new("preflight_no_needs_absent");
    let folders = Folders::new(&case);
    let stub = tool_stubs(&case, &[("node", "@echo v24.19.0\r\n")]);

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[stub])));

    assert_eq!(after_sdks(&outcome), Vec::<&str>::new(), "absent: {outcome:?}");
}
