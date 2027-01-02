//! Godot runs: the installed version a repo pins and a version named with `--godot`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use gate_router::repo_name;
use serde_json::json;
use std::fs;

use super::client::{PC_SDKS_ANSWERING, Tuned, assert_missing, client_case, client_gate_tuned, dotnet_gate, fallbacks, finish_with_pid, own};
use super::repo::{HOST, write};
use super::runs::{FIRST_BUILDER, RAN, assert_handed_on, line_at, map_folders, next_builder_case, runs};
use super::toolchains::{
    BUILDER_SDK, MANIFEST, PARITY_LINE, box_path_with_tools, godot_csproj, godot_root, is_parity_line, listing, mismatch_of, no_pin_warning,
    set_godot_root,
};
use crate::support::{Case, Outcome, assert_in_order, calls, events, finish, log_texts, shown, ssh_steps, start, write_remote_json};

/// A routed run of `command` in a case whose builder's `GATE_GODOT_ROOT` is `root`, with no `GODOT_PATH` of its own: it
/// goes remote with no parity line and runs once, on the builder, and passes.
fn a_routed_godot_run(case: &Case, root: &Path, command: &[&str]) -> Outcome {
    a_routed_optioned_godot_run(case, root, &[], command)
}

/// The `gate run` command of [`dotnet_gate`] given `options` too.
fn optioned_gate(case: &Case, steps: &Path, folders: Option<&str>, options: &[&str], command: &[&str]) -> Command {
    let extra = [&PC_SDKS_ANSWERING[..], options].concat();
    let tuned = Tuned {
        extra: &extra,
        folders,
        ..Tuned::default()
    };
    client_gate_tuned(case, "out.log", steps, &tuned, command)
}

/// [`a_routed_godot_run`] of a run given `options`.
fn a_routed_optioned_godot_run(case: &Case, root: &Path, options: &[&str], command: &[&str]) -> Outcome {
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*", "Godot_console*"] }, "outputs": { &repo: [] } });
    write_remote_json(case, &routing.to_string());
    let box_path = box_path_with_tools(case, &listing(&[BUILDER_SDK]), &[], &[]);
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let mut words = command.to_vec();
    words.extend(["mark", RAN]);
    let mut gate = optioned_gate(case, &steps, None, options, &words);
    gate.env("PATH", box_path).env_remove("GODOT_PATH");
    set_godot_root(&mut gate, Some(root));

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.lines().any(is_parity_line), "{outcome:?}");
    assert_eq!(fallbacks(&own(case, pid)), Vec::<&str>::new(), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(runs(case), (0, 1), "the command ran once, on the builder: {outcome:?}");
    outcome
}

/// The Godot command a routed case runs: the install's answer, then the `GODOT_PATH` the command sees.
const GODOT_COMMAND: [&str; 4] = ["Godot_console.exe", "--version", "env", "GODOT_PATH"];

/// Whether the routed run's output holds the answer of the install `version` of `root` and a `GODOT_PATH` naming it.
fn ran_the_install(outcome: &Outcome, root: &Path, version: &str) -> bool {
    let install = root.join(version).join("Godot_console.exe").display().to_string();
    let answer = format!("{version}.stable.mono.official.x");
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    lines.contains(&answer.as_str()) && lines.contains(&install.as_str())
}

/// A routed Godot run of a repo pinning a version the builder has sends it, and the builder runs that install.
#[test]
fn a_routed_godot_run_sends_the_installed_version_its_repo_pins() {
    let case = client_case("client-godot-version-sent");
    write(&case, "src/App/Game.csproj", &godot_csproj("4.7.2"));
    let root = godot_root(
        &case,
        &[("4.3.0", "4.3.0.stable.mono.official.x\n"), ("4.7.2", "4.7.2.stable.mono.official.x\n")],
    );

    let outcome = a_routed_godot_run(&case, &root, &GODOT_COMMAND);

    assert!(ran_the_install(&outcome, &root, "4.7.2"), "{outcome:?}");
}

/// A partial pin picks the highest install of the builder that meets it.
#[test]
fn a_routed_godot_run_of_a_partial_pin_picks_the_highest_matching_install() {
    let case = client_case("client-godot-partial-pin");
    write(&case, MANIFEST, "[tools]\ngodot = \"4.7\"\n");
    let root = godot_root(
        &case,
        &[
            ("4.7.1", "4.7.1.stable.mono.official.x\n"),
            ("4.7.2", "4.7.2.stable.mono.official.x\n"),
            ("4.8.0", "4.8.0.stable.mono.official.x\n"),
        ],
    );

    let outcome = a_routed_godot_run(&case, &root, &GODOT_COMMAND);

    assert!(ran_the_install(&outcome, &root, "4.7.2"), "{outcome:?}");
}

/// A case whose project files pin the differing Godot versions 4.7.2 and 4.3.0, and the root of a builder that has both.
fn several_pins_case(name: &str) -> (Case, PathBuf) {
    let case = client_case(name);
    write(&case, "src/A/Game.csproj", &godot_csproj("4.7.2"));
    write(&case, "src/B/Tool.csproj", &godot_csproj("4.3.0"));
    let root = godot_root(
        &case,
        &[("4.3.0", "4.3.0.stable.mono.official.x\n"), ("4.7.2", "4.7.2.stable.mono.official.x\n")],
    );
    (case, root)
}

/// A Godot command of a repo whose project files pin several differing Godot versions runs here, saying why before the
/// parity line, on the console and in the log, though the builder has both.
#[test]
fn a_godot_run_of_a_repo_pinning_several_godot_versions_falls_back_saying_why() {
    let (case, root) = several_pins_case("client-godot-several-pins");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["Godot_console*"] }, "outputs": { &repo: [] } });
    write_remote_json(&case, &routing.to_string());
    let box_path = box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]);
    let mut local_path = OsString::from(root.join("4.7.2"));
    local_path.push(";");
    local_path.push(&box_path);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = dotnet_gate(&case, "out.log", &steps, &["Godot_console.exe", "--version", "mark", RAN]);
    gate.env("PATH", &local_path).env_remove("GODOT_PATH");
    set_godot_root(&mut gate, Some(&root));

    let (pid, outcome) = finish_with_pid(gate);

    let why = "gate: the repo pins several Godot versions (4.7.2, 4.3.0); a routed run needs one";
    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["parity"], "{outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().filter(|line| *line == why || is_parity_line(line)).collect();
    assert_eq!(said, [why, PARITY_LINE], "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|line| line == why), "{log}");
    assert_eq!(calls(&steps), ["preflight"], "the preflight alone reached the builder");
    assert_eq!(runs(&case), (1, 0), "the command ran once, here: {outcome:?}");
}

/// A Godot command of a case runs here, saying `why` before the parity line, on the console and in the log: the
/// command it then runs here is the fake Godot console of the install folder `local`, and `root` is the builder's
/// `GATE_GODOT_ROOT`.
fn a_godot_run_refused_saying_why(case: &Case, root: &Path, local: &Path, why: &str) -> Outcome {
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["Godot_console*"] }, "outputs": { &repo: [] } });
    write_remote_json(case, &routing.to_string());
    let box_path = box_path_with_tools(case, &listing(&[BUILDER_SDK]), &[], &[]);
    let mut local_path = OsString::from(local);
    local_path.push(";");
    local_path.push(&box_path);
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let mut gate = dotnet_gate(case, "out.log", &steps, &["Godot_console.exe", "--version", "mark", RAN]);
    gate.env("PATH", &local_path).env_remove("GODOT_PATH");
    set_godot_root(&mut gate, Some(root));

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert_eq!(fallbacks(&own(case, pid)), ["parity"], "{outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().filter(|line| *line == why || is_parity_line(line)).collect();
    assert_eq!(said, [why, PARITY_LINE], "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|line| line == why), "{log}");
    assert_eq!(calls(&steps), ["preflight"], "the preflight alone reached the builder");
    assert_eq!(runs(case), (1, 0), "the command ran once, here: {outcome:?}");
    outcome
}

/// A Godot command of a repo pinning no Godot version runs on the builder's newest install, warning that it chose it.
#[test]
fn a_godot_run_of_a_repo_pinning_no_godot_version_runs_on_the_newest_and_warns() {
    let case = client_case("client-godot-no-pin-newest");
    write(&case, "src/App/Game.csproj", "<Project />\n");
    let root = godot_root(
        &case,
        &[("4.3.0", "4.3.0.stable.mono.official.x\n"), ("4.7.2", "4.7.2.stable.mono.official.x\n")],
    );

    let outcome = a_routed_godot_run(&case, &root, &GODOT_COMMAND);

    let warning = no_pin_warning("4.7.2");
    assert!(ran_the_install(&outcome, &root, "4.7.2"), "{outcome:?}");
    assert_eq!(outcome.stderr.lines().filter(|line| *line == warning).count(), 1, "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    let warning_at = line_at(&log, &warning).expect("the warning is logged");
    let output_at = line_at(&log, "4.7.2.stable.mono.official.x").expect("the command's own output is logged");
    assert!(warning_at < output_at, "the warning comes before the command's own output: {log}");
}

/// A Godot command of a repo taking any Godot version runs on the builder's newest install, with no warning.
#[test]
fn a_godot_run_of_a_repo_taking_any_godot_version_runs_on_the_newest() {
    let case = client_case("client-godot-any-newest");
    write(&case, MANIFEST, "[tools]\ngodot = \"\"\n");
    let root = godot_root(
        &case,
        &[("4.3.0", "4.3.0.stable.mono.official.x\n"), ("4.7.2", "4.7.2.stable.mono.official.x\n")],
    );

    let outcome = a_routed_godot_run(&case, &root, &GODOT_COMMAND);

    assert!(ran_the_install(&outcome, &root, "4.7.2"), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: warning:"), "{outcome:?}");
}

/// A Godot command of a repo pinning no Godot version stays here, refused `parity` with its own line, when the builder
/// lists no Godot install.
#[test]
fn a_godot_run_of_an_unpinned_repo_falls_back_when_the_builder_lists_no_godot() {
    let case = client_case("client-godot-no-pin-no-install");
    write(&case, "src/App/Game.csproj", "<Project />\n");
    let local = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.x\n")]);
    let root = case.folder().join("ssh").join("godot-empty");
    fs::create_dir_all(&root).expect("the builder's empty Godot root can be made");

    a_godot_run_refused_saying_why(
        &case,
        &root,
        &local.join("4.7.2"),
        "gate: the repo pins no Godot version and builder lists no Godot install; a routed run needs one",
    );
}

/// The journal says that the builder lacked a Godot install when a Godot command stays here because it lists none.
#[test]
fn a_godot_run_refused_for_no_install_journals_what_was_missing() {
    let case = client_case("client-godot-no-install-journaled");
    write(&case, "src/App/Game.csproj", "<Project />\n");
    let local = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.x\n")]);
    let root = case.folder().join("ssh").join("godot-empty");
    fs::create_dir_all(&root).expect("the builder's empty Godot root can be made");

    a_godot_run_refused_saying_why(
        &case,
        &root,
        &local.join("4.7.2"),
        "gate: the repo pins no Godot version and builder lists no Godot install; a routed run needs one",
    );

    assert_missing(&events(&case), &json!({ "need": "a Godot install", "has": "none" }));
}

/// A Godot command of a repo whose pin no listed install meets stays here, refused `parity` as the mismatch it is, with
/// no warning and no line of its own.
#[test]
fn a_godot_run_of_a_repo_whose_pin_no_install_meets_falls_back_parity() {
    let case = client_case("client-godot-pin-unmet");
    write(&case, "src/App/Game.csproj", &godot_csproj("4.7.2"));
    let root = godot_root(&case, &[("4.3.0", "4.3.0.stable.mono.official.y\n")]);

    let outcome = a_godot_run_refused_saying_why(&case, &root, &root.join("4.3.0"), &mismatch_of(&case, "godot 4.7.2 exactly", "4.3.0"));

    assert!(!outcome.stderr.contains("gate: warning:"), "{outcome:?}");
    assert!(!outcome.stderr.contains("pins no Godot version"), "{outcome:?}");
}

/// A Godot command of a repo whose Godot pins could not be read stays here, refused `parity` with its own line, though
/// the builder has an install it could have run.
#[test]
fn a_godot_run_of_a_repo_whose_godot_pins_cannot_be_read_falls_back_parity() {
    let case = client_case("client-godot-pins-unreadable");
    write(&case, MANIFEST, "[tools\npnpm = \"10\"\n");
    let root = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.x\n")]);

    let outcome = a_godot_run_refused_saying_why(
        &case,
        &root,
        &root.join("4.7.2"),
        "gate: the repo's Godot pins could not be read; a routed run needs one",
    );

    assert!(!outcome.stderr.contains("gate: warning:"), "{outcome:?}");
}

/// A refused Godot run of an unpinned repo says the mismatch and the parity line, and no warning about a version it will
/// not use: the warning is said only for a run that goes remote.
#[test]
fn a_refused_godot_run_of_an_unpinned_repo_says_no_pin_warning() {
    let case = client_case("client-godot-no-pin-refused");
    write(&case, "global.json", r#"{"sdk": {"version": "999.0.0"}}"#);
    write(&case, "src/App/Game.csproj", "<Project />\n");
    let root = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.x\n")]);

    let outcome = a_godot_run_refused_saying_why(
        &case,
        &root,
        &root.join("4.7.2"),
        &mismatch_of(&case, ".NET SDK 999.0.0 (rollForward patch)", BUILDER_SDK),
    );

    assert!(!outcome.stderr.contains("gate: warning:"), "{outcome:?}");
}

/// A Godot run of a repo taking any Godot version, on a builder that reports no Godot at all, stays here on the judge's
/// mismatch line alone: no second line says the install is missing.
#[test]
fn a_godot_run_of_a_repo_taking_any_godot_version_on_a_builder_without_godot_falls_back_with_the_mismatch_alone() {
    let case = client_case("client-godot-any-without-godot");
    write(&case, MANIFEST, "[tools]\ngodot = \"\"\n");
    let local = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.x\n")]);
    let root = case.folder().join("ssh").join("godot-empty");
    fs::create_dir_all(&root).expect("the builder's empty Godot root can be made");

    let outcome = a_godot_run_refused_saying_why(&case, &root, &local.join("4.7.2"), &mismatch_of(&case, "godot", "none"));

    assert!(!outcome.stderr.contains("lists no Godot install"), "{outcome:?}");
    assert!(!outcome.stderr.contains("did not list its Godot installs"), "{outcome:?}");
}

/// Any other command of a repo pinning several differing Godot versions routes as it would with no pin, sending no
/// version: the builder's command sees no `GODOT_PATH`.
#[test]
fn another_command_of_a_repo_pinning_several_godot_versions_routes_with_no_version() {
    let (case, root) = several_pins_case("client-godot-several-pins-other");

    let outcome = a_routed_godot_run(&case, &root, &[r".\tool.exe", "env", "GODOT_PATH"]);

    assert!(
        outcome.stdout.lines().any(|line| line == "fake-tool: GODOT_PATH is not set"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains("several Godot versions"), "{outcome:?}");
}

/// A repo requiring any Godot, or pinning none, sends no version: the builder's command sees no `GODOT_PATH`.
#[test]
fn a_routed_run_of_any_godot_or_no_pin_sends_no_version() {
    for (name, file, text) in [
        ("client-godot-any", MANIFEST, "[tools]\ngodot = \"\"\n"),
        ("client-godot-no-pin", "src/App/App.csproj", "<Project />\n"),
    ] {
        let case = client_case(name);
        write(&case, file, text);
        let root = godot_root(&case, &[("4.7.2", "4.7.2.stable.mono.official.x\n")]);

        let outcome = a_routed_godot_run(&case, &root, &[r".\tool.exe", "env", "GODOT_PATH"]);

        assert!(
            outcome.stdout.lines().any(|line| line == "fake-tool: GODOT_PATH is not set"),
            "{name}: {outcome:?}"
        );
    }
}

/// The option of a run naming the builder's Godot 4.8.0.
const NAMED_4_8_0: [&str; 2] = ["--godot", "4.8.0"];

/// A `GATE_GODOT_ROOT` for `case` holding an install of each of `versions` ([`godot_root`]).
fn installs(case: &Case, versions: &[&str]) -> PathBuf {
    let answers: Vec<String> = versions.iter().map(|version| format!("{version}.stable.mono.official.x\n")).collect();
    let held: Vec<(&str, &str)> = versions.iter().copied().zip(answers.iter().map(String::as_str)).collect();
    godot_root(case, &held)
}

/// The line a `--godot` run says before its push, naming the `version` it uses.
fn named_godot_line(version: &str) -> String {
    format!("gate: using Godot {version} on {HOST}, as --godot asks")
}

/// Asserts the run said it uses the `version` `--godot` names, once, and nothing of the versions its repo pins.
fn assert_uses_the_named(outcome: &Outcome, version: &str) {
    let line = named_godot_line(version);
    assert_eq!(outcome.stderr.lines().filter(|said| *said == line).count(), 1, "{outcome:?}");
    for unsaid in [
        "gate: warning: the repo pins no Godot",
        "several Godot versions",
        "Godot pins could not be read",
    ] {
        assert!(!outcome.stderr.contains(unsaid), "{outcome:?}");
    }
}

#[test]
fn a_named_godot_replaces_the_version_the_repo_pins() {
    let case = client_case("client-named-godot-over-pin");
    write(&case, "src/App/Game.csproj", &godot_csproj("4.7.2"));
    let root = installs(&case, &["4.7.2", "4.8.0"]);

    let outcome = a_routed_optioned_godot_run(&case, &root, &NAMED_4_8_0, &GODOT_COMMAND);

    assert!(ran_the_install(&outcome, &root, "4.8.0"), "{outcome:?}");
    assert_uses_the_named(&outcome, "4.8.0");
}

/// A command that is no Godot console, as a suite script is, sees `GODOT_PATH` naming the version, though it is not the
/// newest and the repo pins none.
#[test]
fn a_named_godot_is_the_godot_path_of_any_command() {
    let case = client_case("client-named-godot-any-command");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let root = installs(&case, &["4.7.2", "4.8.0"]);

    let outcome = a_routed_optioned_godot_run(&case, &root, &["--godot", "4.7.2"], &[r".\tool.exe", "env", "GODOT_PATH"]);

    let install = shown(&root.join("4.7.2").join("Godot_console.exe"));
    assert!(outcome.stdout.lines().any(|line| line == install), "{outcome:?}");
    assert_uses_the_named(&outcome, "4.7.2");
}

#[test]
fn a_named_godot_runs_a_repo_pinning_several_versions() {
    let (case, _) = several_pins_case("client-named-godot-several-pins");
    let root = installs(&case, &["4.8.0"]);

    let outcome = a_routed_optioned_godot_run(&case, &root, &NAMED_4_8_0, &GODOT_COMMAND);

    assert!(ran_the_install(&outcome, &root, "4.8.0"), "{outcome:?}");
    assert_uses_the_named(&outcome, "4.8.0");
}

/// A builder without the named version is refused `parity` though it has the one the repo pins, and the run ends failed
/// with its command run nowhere.
#[test]
fn a_named_godot_the_builder_lacks_ends_the_run() {
    let case = client_case("client-named-godot-lacking");
    write(&case, MANIFEST, "[tools]\ngodot = \"4.7.2\"\n");
    let root = installs(&case, &["4.7.2"]);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["Godot_console*"] }, "outputs": { &repo: [] } });
    write_remote_json(&case, &routing.to_string());
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let command = ["Godot_console.exe", "--version", "mark", RAN];
    let mut gate = optioned_gate(&case, &steps, None, &NAMED_4_8_0, &command);
    gate.env("PATH", box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]))
        .env_remove("GODOT_PATH");
    set_godot_root(&mut gate, Some(&root));

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let mismatch = mismatch_of(&case, "godot 4.8.0 exactly", "4.7.2");
    let ended = format!("gate: remote {HOST} parity; a --godot 4.8.0 run never runs here");
    assert_in_order(&outcome.stderr, &[mismatch.as_str(), ended.as_str()]);
    assert!(!outcome.stderr.contains(&named_godot_line("4.8.0")), "{outcome:?}");
    assert!(!outcome.stderr.contains("; running here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "the preflight alone reached the builder");
    assert_eq!(runs(&case), (0, 0), "the command ran nowhere: {outcome:?}");
}

/// A manifest that does not parse still says its own problem, and keeps no run that names its Godot here.
#[test]
fn a_named_godot_runs_a_repo_whose_manifest_does_not_parse() {
    let case = client_case("client-named-godot-unreadable");
    write(&case, MANIFEST, "[tools\npnpm = \"10\"\n");
    let root = installs(&case, &["4.8.0"]);

    let outcome = a_routed_optioned_godot_run(&case, &root, &NAMED_4_8_0, &GODOT_COMMAND);

    assert!(ran_the_install(&outcome, &root, "4.8.0"), "{outcome:?}");
    assert_uses_the_named(&outcome, "4.8.0");
    let problem = |line: &str| line.starts_with("gate: .gate/toolchain.toml: ") && line.ends_with("; skipping it");
    assert_eq!(outcome.stderr.lines().filter(|line| problem(line)).count(), 1, "{outcome:?}");
}

/// A builder without the named version hands the run to the next one, which has it. Both stand-in builders read one
/// `GATE_GODOT_ROOT`, so the install is added once the first was refused, while the second's preflight is held.
#[test]
fn a_named_godot_the_first_builder_lacks_runs_on_the_second() {
    let case = next_builder_case("client-named-godot-next-builder");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["Godot_console*"] },
        "outputs": { &repo: [] },
        "builders": [{ "host": FIRST_BUILDER, "os": "windows", "repos": { &repo: ["Godot_console*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    let root = installs(&case, &["4.7.2"]);
    let go = case.folder().join("go");
    let held = format!("hold {}", shown(&go));
    let steps = ssh_steps(&case, "ssh", &["on builder-a", "ok", "on builder", &held, "ok"]);
    let mut command = GODOT_COMMAND.to_vec();
    command.extend(["out", "ran there"]);
    let mut gate = optioned_gate(&case, &steps, Some(&map_folders(&case)), &NAMED_4_8_0, &command);
    gate.env("PATH", box_path_with_tools(&case, &listing(&[BUILDER_SDK]), &[], &[]))
        .env_remove("GODOT_PATH");
    set_godot_root(&mut gate, Some(&root));

    let running = start(gate);
    let pid = running.id();
    running.wait_for_stderr(&format!("gate: remote {FIRST_BUILDER} parity; trying {HOST}"));
    installs(&case, &["4.8.0"]);
    fs::write(&go, "").expect("the go file can be written");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_handed_on(&case, pid, &outcome, &steps, "parity");
    assert!(ran_the_install(&outcome, &root, "4.8.0"), "{outcome:?}");
    assert_uses_the_named(&outcome, "4.8.0");
}
