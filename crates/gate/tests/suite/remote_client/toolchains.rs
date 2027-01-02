//! Stub toolchains, manifests and engine installs on the builder and on this PC.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

use gate_router::repo_name;
use serde_json::json;
use std::fs;

use super::client::{PC_SDKS_ANSWERING, Tuned, builder_ref, client_gate_tuned, dotnet_gate, fallbacks, finish_with_pid, key_of, own};
use super::repo::HOST;
use super::runs::{RAN, runs};
use crate::support::{Case, FAKE_TOOL, Outcome, calls, log_texts, ssh_steps};

/// The line a run the builder lacks the toolchain for falls back under.
pub(super) const PARITY_LINE: &str = "gate: remote builder parity; running here";

/// A folder holding a `dotnet.cmd` that lists `versions` for `--list-sdks`, one to a line as dotnet does, and this
/// PC's own `PATH` with it first and every folder holding a real `dotnet` dropped, so the builder's `dotnet` is this
/// stub and no other: what a case that fixes the SDKs the builder serves passes to its run. The folder is inside the
/// worktree, where this PC's gate never looks for its own dotnet, so it serves a case whose tree has a pin.
pub(super) fn box_path_with_dotnet(case: &Case, versions: &[&str]) -> OsString {
    path_with_stub(&case.folder().join("ssh").join("stub-dotnet"), &listing(versions))
}

/// A stub dotnet beside the case folder, outside its worktree, so this PC's gate finds it as the builder's does, and
/// the `PATH` that names it; the folder is removed when it drops.
pub(super) struct PcDotnet {
    pub(super) path: OsString,
    pub(super) folder: PathBuf,
}

impl Drop for PcDotnet {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.folder) {
            // A folder left under the target directory harms no later case, and a panic in drop would abort the run.
            let _ = writeln!(io::stderr(), "could not remove the stub folder {}: {error}", self.folder.display());
        }
    }
}

/// A [`PcDotnet`] whose `dotnet.cmd` runs `body` after `@echo off`.
pub(super) fn pc_dotnet(case: &Case, body: &str) -> PcDotnet {
    let mut folder = case.folder().into_os_string();
    folder.push("-dotnet");
    let folder = PathBuf::from(folder);
    let path = path_with_stub(&folder, body);
    PcDotnet { path, folder }
}

/// A [`PcDotnet`] that runs `pc`, lines of a batch file, for this PC's gate, behind a `dotnet.cmd` that lists
/// `versions` for the builder's `gate box`: that one is in a folder inside the worktree that `PATH` names first, which
/// this PC's gate skips and the builder's, which skips no folder, takes. Both read their list in the system folder, so
/// the folder each stub sits in is what lets this PC's SDK list and the builder's differ.
pub(super) fn box_path_with_pc_dotnet(case: &Case, versions: &[&str], pc: &str) -> PcDotnet {
    let mut dotnet = pc_dotnet(case, pc);
    let builder = case.folder().join("ssh").join("builder-dotnet");
    fs::create_dir_all(&builder).expect("the builder's stub folder can be made");
    fs::write(builder.join("dotnet.cmd"), format!("@echo off\r\n{}", listing(versions))).expect("the builder's stub dotnet can be written");
    let folders = std::iter::once(builder).chain(std::env::split_paths(&dotnet.path));
    dotnet.path = std::env::join_paths(folders).expect("the folders join into a PATH");
    dotnet
}

/// The batch lines that list `versions` as `dotnet --list-sdks` does, one to a line.
pub(super) fn listing(versions: &[&str]) -> String {
    let mut listed = String::new();
    for version in versions {
        write!(listed, "echo {version} [C:\\stub]\r\n").expect("a String writes");
    }
    listed
}

/// The folder `stub`, made to hold a `dotnet.cmd` that runs `body` after `@echo off`, and this PC's own `PATH` with it
/// first and every folder holding a real `dotnet` dropped, so every `dotnet` the run finds is this stub.
pub(super) fn path_with_stub(stub: &Path, body: &str) -> OsString {
    fs::create_dir_all(stub).expect("the stub's folder can be made");
    fs::write(stub.join("dotnet.cmd"), format!("@echo off\r\n{body}")).expect("the stub dotnet can be written");
    let own = std::env::var_os("PATH").expect("PATH is set");
    let without_dotnet = std::env::split_paths(&own).filter(|folder| !holds_dotnet(folder));
    std::env::join_paths(std::iter::once(stub.to_path_buf()).chain(without_dotnet)).expect("the folders join into a PATH")
}

/// Whether `folder` holds a `dotnet` under any of the extensions a `PATHEXT` search tries, so [`box_path_with_dotnet`]
/// drops it.
pub(super) fn holds_dotnet(folder: &Path) -> bool {
    ["exe", "cmd", "bat", "com"]
        .iter()
        .any(|extension| folder.join(format!("dotnet.{extension}")).is_file())
}

/// The one SDK the builder of every parity refusal lists, which its mismatch line ends in.
pub(super) const BUILDER_SDK: &str = "8.0.404";

/// The repo's toolchain manifest, as a tool case writes it.
pub(super) const MANIFEST: &str = ".gate/toolchain.toml";

/// Whether `folder` holds the program `program` under any of the extensions a `PATHEXT` search tries.
pub(super) fn holds(folder: &Path, program: &str) -> bool {
    ["exe", "cmd", "bat", "com"]
        .iter()
        .any(|extension| folder.join(format!("{program}.{extension}")).is_file())
}

/// The `PATH` of a tool case's builder: a folder in the case's `ssh` folder first, holding a `dotnet.cmd` that runs
/// `dotnet` and a `<program>.cmd` for each `(program, body)` of `tools`, each after `@echo off`; then this PC's own
/// `PATH` without the folders holding a `dotnet` or a program of `missing`, so the builder finds none of those. A
/// folder it would drop for a missing tool that also holds a `git`, a `pwsh` or an `ssh` the run itself needs fails the
/// case with why, since taking the tool off the builder's `PATH` would take those too.
pub(super) fn box_path_with_tools(case: &Case, dotnet: &str, tools: &[(&str, &str)], missing: &[&str]) -> OsString {
    let stub = case.folder().join("ssh").join("stub-tools");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(stub.join("dotnet.cmd"), format!("@echo off\r\n{dotnet}")).expect("the stub dotnet can be written");
    for (program, body) in tools {
        fs::write(stub.join(format!("{program}.cmd")), format!("@echo off\r\n{body}")).expect("a tool stub can be written");
    }
    let own = std::env::var_os("PATH").expect("PATH is set");
    #[expect(
        clippy::panic,
        reason = "a folder that would take a git, a pwsh or an ssh off the builder's PATH fails the case saying so"
    )]
    let kept = std::env::split_paths(&own).filter(|folder| {
        if holds_dotnet(folder) {
            return false;
        }
        let Some(program) = missing.iter().find(|program| holds(folder, program)) else {
            return true;
        };
        if let Some(other) = ["git", "pwsh", "ssh"].into_iter().find(|other| holds(folder, other)) {
            panic!(
                "{} holds both {program} and {other}: the case cannot take {program} off the builder's PATH without taking {other}",
                folder.display()
            );
        }
        false
    });
    std::env::join_paths(std::iter::once(stub).chain(kept)).expect("the folders join into a PATH")
}

/// The mismatch line of a case whose builder lacks `need` and has `has` of it.
pub(super) fn mismatch_of(case: &Case, need: &str, has: &str) -> String {
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    format!("gate: remote toolchain mismatch: {repo} needs {need}; builder has {has}")
}

/// Whether `line` is a mismatch line or the parity line.
pub(super) fn is_parity_line(line: &str) -> bool {
    line.starts_with("gate: remote toolchain mismatch: ") || line == PARITY_LINE
}

/// A routed run of a case whose builder, given the `PATH` `box_path` and the `GATE_GODOT_ROOT` `godot`, lacks what the
/// case's tree needs: it falls back `parity` after the preflight alone, so nothing is pushed, says the mismatch lines
/// `said` and no other, in their order, then the one parity line, on the console and, but the parity line, in the log,
/// and runs the command here once.
pub(super) fn a_toolchain_refusal(case: &Case, box_path: &OsString, said: &[String], godot: Option<&Path>) -> Outcome {
    a_toolchain_refusal_with(case, box_path, said, |gate| set_godot_root(gate, godot))
}

/// [`a_toolchain_refusal`] with the builder's install roots set by `roots` on the gate's command.
pub(super) fn a_toolchain_refusal_with(case: &Case, box_path: &OsString, said: &[String], roots: impl FnOnce(&mut Command)) -> Outcome {
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let mut gate = dotnet_gate(case, "out.log", &steps, &[r".\tool.exe", "mark", RAN, "out", "ran"]);
    gate.env("PATH", box_path);
    roots(&mut gate);

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    let events = own(case, pid);
    assert_eq!(fallbacks(&events), ["parity"], "{outcome:?}");
    let want: Vec<&str> = said.iter().map(String::as_str).chain([PARITY_LINE]).collect();
    let console: Vec<&str> = outcome.stderr.lines().filter(|line| is_parity_line(line)).collect();
    assert_eq!(console, want, "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    let logged: Vec<&str> = log.lines().filter(|line| line.starts_with("gate: remote toolchain mismatch: ")).collect();
    assert_eq!(logged, said, "{log}");
    assert_eq!(calls(&steps), ["preflight"], "the preflight alone reached the builder");
    assert_eq!(builder_ref(case, &format!("refs/gate/{}", key_of(&events))), "", "nothing was pushed");
    assert_eq!(runs(case), (1, 0), "the command ran once, here: {outcome:?}");
    outcome
}

/// A routed run of a case whose builder, given the `PATH` `box_path`, the preflight seams `seams` and the
/// `GATE_GODOT_ROOT` `godot`, serves what the case's tree needs: it goes remote with no mismatch line, and runs the
/// command once, on the builder.
pub(super) fn a_toolchain_served(case: &Case, box_path: &OsString, seams: &str, godot: Option<&Path>) -> Outcome {
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &PC_SDKS_ANSWERING,
        preflight_seams: seams,
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(case, "out.log", &steps, &tuned, &[r".\tool.exe", "mark", RAN, "out", "ran there"]);
    gate.env("PATH", box_path);
    set_godot_root(&mut gate, godot);

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.lines().any(is_parity_line), "{outcome:?}");
    assert_eq!(fallbacks(&own(case, pid)), Vec::<&str>::new(), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(runs(case), (0, 1), "the command ran once, on the builder: {outcome:?}");
    outcome
}

/// Sets the gate's `GATE_GODOT_ROOT` to `root` — which the builder's godot probe reads, and no run of this PC's own —
/// or takes it out of the environment when the case gives none, so a machine with one set cannot serve a case by
/// accident.
pub(super) fn set_godot_root(gate: &mut Command, root: Option<&Path>) {
    if let Some(root) = root {
        gate.env("GATE_GODOT_ROOT", root);
    } else {
        gate.env_remove("GATE_GODOT_ROOT");
    }
}

/// A project file naming the Godot SDK version `version`, as a Godot .NET repo's does.
pub(crate) fn godot_csproj(version: &str) -> String {
    format!(
        "<Project Sdk=\"Godot.NET.Sdk/{version}\">\n  <PropertyGroup>\n    <TargetFramework>net10.0</TargetFramework>\n  \
         </PropertyGroup>\n</Project>\n"
    )
}

/// A `GATE_GODOT_ROOT` for a case, under its `ssh` folder, holding one Godot install per `(folder, line)`: a copy of the
/// fake tool named `Godot_console.exe` answering `--version` with the line beside it, as step A's box reads one. The
/// folder is left out of the case's snapshot, and lies outside the builder's own work folders, where a program would be
/// refused.
pub(crate) fn godot_root(case: &Case, installs: &[(&str, &str)]) -> PathBuf {
    let root = case.folder().join("ssh").join("godot");
    for (folder, line) in installs {
        let install = root.join(folder);
        fs::create_dir_all(&install).expect("an install folder can be made");
        fs::copy(FAKE_TOOL, install.join("Godot_console.exe")).expect("the fake godot can be copied");
        fs::write(install.join("version.txt"), line).expect("the line the fake godot answers with can be written");
    }
    root
}

/// Makes `folder` a fake Unreal Engine install whose `Engine\Build\Build.version` reports `version`,
/// `major.minor.patch`, as the box's unreal probe reads one.
pub(crate) fn fake_unreal_install(folder: &Path, version: &str) {
    let parts: Vec<u64> = version
        .split('.')
        .map(|part| part.parse().expect("a fake engine's version is numbers"))
        .collect();
    let build = folder.join("Engine").join("Build");
    fs::create_dir_all(&build).expect("the fake engine's folders can be made");
    let text = json!({ "MajorVersion": parts[0], "MinorVersion": parts[1], "PatchVersion": parts[2], "Changelist": 0 });
    fs::write(build.join("Build.version"), text.to_string()).expect("the fake engine's Build.version can be written");
}

/// The warning a Godot command of a repo pinning no Godot version says, naming the install `version` the run uses.
pub(crate) fn no_pin_warning(version: &str) -> String {
    format!(
        "gate: warning: the repo pins no Godot version, so this run uses {version}, the newest on {HOST}; pin the \
         version it needs in .gate/toolchain.toml ([tools] godot = \"x.y.z\") or as the .csproj's Godot.NET.Sdk version"
    )
}
