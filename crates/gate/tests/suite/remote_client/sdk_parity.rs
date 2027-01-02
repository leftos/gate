//! The .NET SDK parity check: the pins read and how the PC's SDK list is read.

use std::ffi::OsString;

use gate_router::repo_name;
use serde_json::json;
use std::fs;

use super::client::{
    PC_SDKS_ANSWERING, Tuned, assert_missing, builder_ref, client_case, client_gate, client_gate_tuned, dotnet_gate, fallbacks, finish_with_pid,
    key_of, own,
};
use super::faults::CONTROL_C_EXIT;
use super::repo::{is_sha, write};
use super::runs::{RAN, runs};
use super::toolchains::{BUILDER_SDK, PARITY_LINE, box_path_with_dotnet, box_path_with_pc_dotnet, listing, pc_dotnet};
use crate::support::{Case, FAKE_TOOL, Go, Junction, Outcome, calls, events, finish, log_texts, ssh_steps, wait_until_closed};

/// This PC's SDK list a parity case gives the client: a major no machine has.
const LOCAL_SDKS: [&str; 2] = ["--test-local-sdks", "999.0.100"];

/// The system folder as `%CD%` says it, with no trailing backslash: where this PC's gate runs its dotnet.
fn system_folder() -> String {
    let folder = gate_win32::system_directory().expect("the system folder can be read");
    folder.to_string_lossy().trim_end_matches('\\').to_owned()
}

/// A routed run of a case whose tree the builder lacks the toolchain for, the client given `extra` and the `PATH`
/// `box_path`, else one whose builder's dotnet lists [`BUILDER_SDK`] alone: it falls back `parity` after the preflight
/// alone, so nothing is pushed, says the whole mismatch line, `need` and then [`BUILDER_SDK`], on the console and in the
/// log, so a builder that found no dotnet cannot pass for one that did, and runs the command here once.
fn a_parity_refusal(case: &Case, extra: &[&str], need: &str, box_path: Option<&OsString>) -> Outcome {
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let tuned = Tuned { extra, ..Tuned::default() };
    let command = [r".\tool.exe", "mark", RAN, "out", "ran"];

    let mut gate = client_gate_tuned(case, "out.log", &steps, &tuned, &command);
    gate.env("PATH", box_path.cloned().unwrap_or_else(|| box_path_with_dotnet(case, &[BUILDER_SDK])));
    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    let events = own(case, pid);
    assert_eq!(fallbacks(&events), ["parity"], "{outcome:?}");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let mismatch = format!("gate: remote toolchain mismatch: {repo} needs {need}; builder has {BUILDER_SDK}");
    assert!(outcome.stderr.lines().any(|said| said == mismatch), "{mismatch}: {outcome:?}");
    assert!(outcome.stderr.contains(PARITY_LINE), "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|said| said == mismatch), "{mismatch}: {log}");
    assert_eq!(calls(&steps), ["preflight"], "the preflight alone reached the builder");
    assert_eq!(builder_ref(case, &format!("refs/gate/{}", key_of(&events))), "", "nothing was pushed");
    assert_eq!(runs(case), (1, 0), "the command ran once, here: {outcome:?}");
    outcome
}

/// A root `global.json` named in another letter case is the file dotnet reads, as Windows opens it: its pin is read,
/// so the mismatch line names the pin and not the major.
#[test]
fn a_global_json_named_in_another_case_is_read() {
    let case = client_case("client-parity-global-case");
    write(&case, "Global.json", r#"{"sdk": {"version": "999.0.0"}}"#);
    write(&case, "src/App/App.csproj", "<Project />\n");

    let outcome = a_parity_refusal(&case, &[], ".NET SDK 999.0.0 (rollForward patch)", None);

    assert!(!outcome.stderr.contains("gate: global.json has no readable sdk pin"), "{outcome:?}");
}

#[test]
fn a_pin_no_builder_sdk_serves_falls_back_parity_before_the_push() {
    let case = client_case("client-parity-pin");
    write(&case, "global.json", r#"{"sdk": {"version": "999.0.0"}}"#);
    let box_path = box_path_with_dotnet(&case, &["8.0.404"]);

    let outcome = a_parity_refusal(&case, &[], ".NET SDK 999.0.0 (rollForward patch)", Some(&box_path));

    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let line = format!("gate: remote toolchain mismatch: {repo} needs .NET SDK 999.0.0 (rollForward patch); builder has 8.0.404");
    assert!(outcome.stderr.lines().any(|said| said == line), "{line}: {outcome:?}");
    assert!(!outcome.stderr.contains("gate: global.json has no readable sdk pin"), "{outcome:?}");
}

/// The journal says what the builder lacked for a repo of its own: the SDK its pin needs and the SDKs the builder has, with
/// no repository named.
#[test]
fn a_parity_fallback_journals_the_sdk_the_builder_lacks() {
    let case = client_case("client-parity-journaled");
    write(&case, "global.json", r#"{"sdk": {"version": "999.0.0"}}"#);

    a_parity_refusal(&case, &[], ".NET SDK 999.0.0 (rollForward patch)", None);

    let entry = json!({ "need": ".NET SDK 999.0.0 (rollForward patch)", "has": BUILDER_SDK });
    assert_missing(&events(&case), &entry);
}

/// The builder serves the pin the worktree names: its own stub `dotnet` lists it, so the parity check passes and the
/// run goes remote. A second run of the worktree whose builder lists another SDK is refused, which only a check that
/// read the builder's SDK line shows.
#[test]
fn a_pin_the_builder_serves_goes_remote() {
    let case = client_case("client-parity-served");
    write(&case, "global.json", r#"{"sdk": {"version": "999.0.100"}}"#);
    write(&case, "src/App/App.csproj", "<Project />\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", RAN, "out", "ran there"]);
    gate.env("PATH", box_path_with_dotnet(&case, &["999.0.100"]));

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: remote toolchain mismatch: "), "{outcome:?}");
    assert!(!outcome.stderr.contains(PARITY_LINE), "{outcome:?}");
    let events = own(&case, pid);
    assert_eq!(fallbacks(&events), Vec::<&str>::new(), "{events:#?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(
        is_sha(&builder_ref(&case, &format!("refs/gate/{}", key_of(&events)))),
        "the snapshot was pushed"
    );
    assert_eq!(runs(&case), (0, 1), "the command ran once, on the builder: {outcome:?}");

    let other = ssh_steps(&case, "other", &["ok", "ok"]);
    let mut other_gate = client_gate(&case, "other.log", &other, &[r".\tool.exe", "out", "ran here"]);
    other_gate.env("PATH", box_path_with_dotnet(&case, &["8.0.404"]));
    let (other_pid, refused) = finish_with_pid(other_gate);

    assert_eq!(refused.code, Some(0), "{refused:?}");
    assert_eq!(fallbacks(&own(&case, other_pid)), ["parity"], "{refused:?}");
    assert!(refused.stderr.contains(PARITY_LINE), "{refused:?}");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let line = format!("gate: remote toolchain mismatch: {repo} needs .NET SDK 999.0.100 (rollForward patch); builder has 8.0.404");
    assert!(refused.stderr.lines().any(|said| said == line), "{line}: {refused:?}");
    assert_eq!(calls(&other), ["preflight"], "the preflight alone reached the builder");
}

#[test]
fn a_dotnet_tree_without_a_pin_needs_the_pcs_newest_major() {
    let case = client_case("client-parity-major");
    write(&case, "src/App/App.csproj", "<Project />\n");

    let outcome = a_parity_refusal(&case, &LOCAL_SDKS, "a .NET 999 SDK", None);

    assert!(
        !outcome.stderr.contains("gate: global.json has no readable sdk pin"),
        "no global.json: {outcome:?}"
    );
}

/// A `dotnet.cmd` in the repo root, the gate's working folder, is never run for this PC's SDK list: dotnet is found
/// along `PATH` alone, so the mismatch names the major the `PATH` stub lists for this PC, and the decoy leaves no mark.
#[test]
fn a_dotnet_in_the_repo_root_is_not_run_for_the_sdk_list() {
    let case = client_case("client-parity-root-dotnet");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let marker = case.folder().join("ssh").join("decoy-ran");
    write(
        &case,
        "dotnet.cmd",
        &format!("@echo off\r\n>\"{}\" echo ran\r\necho 997.0.100 [C:\\decoy]\r\n", marker.display()),
    );
    let dotnet = box_path_with_pc_dotnet(&case, &["8.0.404"], "echo 999.0.100 [C:\\stub]\r\n");

    a_parity_refusal(&case, &PC_SDKS_ANSWERING, "a .NET 999 SDK", Some(&dotnet.path));

    assert!(!marker.exists(), "the repo root's dotnet.cmd ran");
}

/// This PC's `dotnet --list-sdks` that never answers is ended with its job at the bound `--test-dotnet-limit-ms` sets:
/// the list counts as unreadable, the run checks no SDK major and goes remote, and nothing the stub started is left
/// running. Only the bound ends the call, so no load changes what the run says.
#[test]
fn a_dotnet_that_does_not_answer_counts_as_an_unreadable_sdk_list() {
    let case = client_case("client-parity-dotnet-hangs");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let go = Go(case.folder().join("ssh").join("dotnet-go"));
    let held = case.folder().join("ssh").join("dotnet-held");
    let hang = format!("\"{FAKE_TOOL}\" wait \"{}\" >\"{}\"\r\n", go.path().display(), held.display());
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-dotnet-limit-ms", "2000"],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "mark", RAN, "out", "ran there"]);
    let dotnet = box_path_with_pc_dotnet(&case, &["8.0.404"], &hang);
    gate.env("PATH", &dotnet.path);

    let (pid, outcome) = finish_with_pid(gate);

    let unreadable = "gate: cannot read this PC's SDK list: dotnet --list-sdks did not answer in 2 s; checking no SDK major";
    assert!(outcome.stderr.lines().any(|said| said == unreadable), "{unreadable}: {outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: remote toolchain mismatch: "), "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(runs(&case), (0, 1), "the command ran once, on the builder: {outcome:?}");
    // A stub that started holds its output file open until its job's kill ends it; one the kill came first never made it.
    if held.exists() {
        wait_until_closed(&held);
    }
}

/// A `dotnet.cmd` in a folder inside the worktree that `PATH` names first, as an `npm run` or an activated venv puts
/// one, is skipped for this PC's SDK list: the stub later on `PATH` is read, so this PC lists 999. The builder's
/// `gate box`, which skips no folder, takes the one inside, which lists `8.0.404` for it and notes each run: it ran
/// once, for the builder alone.
#[test]
fn a_dotnet_on_path_inside_the_worktree_is_not_run_for_the_sdk_list() {
    let case = client_case("client-parity-path-in-worktree");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let inside = case.folder().join("ssh").join("repo-bin");
    fs::create_dir_all(&inside).expect("the folder inside the worktree can be made");
    let marker = case.folder().join("ssh").join("inside-ran");
    let decoy = format!("@echo off\r\n>>\"{}\" echo ran\r\n{}", marker.display(), listing(&["8.0.404"]));
    fs::write(inside.join("dotnet.cmd"), decoy).expect("the dotnet inside the worktree can be written");
    let later = pc_dotnet(&case, "echo 999.0.100 [C:\\stub]\r\n");
    let path = std::env::join_paths(std::iter::once(inside).chain(std::env::split_paths(&later.path))).expect("the folders join into a PATH");

    a_parity_refusal(&case, &PC_SDKS_ANSWERING, "a .NET 999 SDK", Some(&path));

    let ran = fs::read_to_string(&marker).expect("the builder ran the dotnet.cmd inside the worktree");
    assert_eq!(
        ran.lines().count(),
        1,
        "the dotnet.cmd inside the worktree ran for the builder alone: {ran:?}"
    );
}

/// A junction outside the worktree that leads into a folder inside it, first on `PATH`, is skipped for this PC's SDK
/// list as that folder is, each `PATH` folder compared by its canonical path: the stub later on `PATH` is read, so this
/// PC lists 999. The builder's `gate box`, which skips no folder, takes the `dotnet.cmd` behind the junction, which
/// notes each run: it ran once, for the builder alone.
#[test]
fn a_junction_on_path_into_the_worktree_is_not_run_for_the_sdk_list() {
    let case = client_case("client-parity-path-junction");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let inside = case.folder().join("ssh").join("repo-bin");
    fs::create_dir_all(&inside).expect("the folder inside the worktree can be made");
    let marker = case.folder().join("ssh").join("inside-ran");
    let decoy = format!("@echo off\r\n>>\"{}\" echo ran\r\n{}", marker.display(), listing(&[BUILDER_SDK]));
    fs::write(inside.join("dotnet.cmd"), decoy).expect("the dotnet inside the worktree can be written");
    let junction = Junction::to(&case, &inside);
    let later = pc_dotnet(&case, "echo 999.0.100 [C:\\stub]\r\n");
    let folders = std::iter::once(junction.0.clone()).chain(std::env::split_paths(&later.path));
    let path = std::env::join_paths(folders).expect("the folders join into a PATH");

    a_parity_refusal(&case, &PC_SDKS_ANSWERING, "a .NET 999 SDK", Some(&path));

    let ran = fs::read_to_string(&marker).expect("the builder ran the dotnet.cmd behind the junction");
    assert_eq!(
        ran.lines().count(),
        1,
        "the dotnet.cmd behind the junction ran for the builder alone: {ran:?}"
    );
}

/// A `PATH` with an unmatched quote reads every folder after it as one, so the `dotnet` there would not be found and
/// this PC's SDK list would read as empty: the list counts as unreadable instead, the run says so and checks no SDK
/// major.
#[test]
fn a_path_with_an_unmatched_quote_is_an_unreadable_sdk_list() {
    let case = client_case("client-parity-path-quote");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", RAN, "out", "ran there"]);
    let dotnet = pc_dotnet(&case, "echo 999.0.100 [C:\\stub]\r\n");
    let mut folders = std::env::split_paths(&dotnet.path);
    let stub = folders.next().expect("the stub's folder is first");
    let mut path = std::env::join_paths(folders).expect("the folders join into a PATH");
    path.push(format!(";\"C:\\gate-no-such-folder;{}", stub.display()));
    gate.env("PATH", &path);

    let outcome = finish(gate);

    let unreadable = "gate: cannot read this PC's SDK list: PATH holds an unmatched quote, so the folders after it read as one; \
                      checking no SDK major";
    assert!(outcome.stderr.lines().any(|said| said == unreadable), "{unreadable}: {outcome:?}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: remote toolchain mismatch: "), "{outcome:?}");
}

/// A Ctrl+C raised just before this PC's SDK list is read ends the run as an interrupt: no `cannot read` line, nothing
/// pushed, and no call after the preflight reaches the builder.
#[test]
fn a_ctrl_c_before_the_sdk_list_read_ends_the_run_as_an_interrupt() {
    let case = client_case("client-parity-dotnet-ctrl-c");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "sdks"],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "mark", RAN, "out", "ran"]);
    let dotnet = box_path_with_pc_dotnet(&case, &["8.0.404"], "echo 999.0.100 [C:\\stub]\r\n");
    gate.env("PATH", &dotnet.path);

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: cannot read this PC's SDK list"), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: remote toolchain mismatch: "), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "nothing after the preflight reached the builder");
    let events = own(&case, pid);
    assert_eq!(builder_ref(&case, &format!("refs/gate/{}", key_of(&events))), "", "nothing was pushed");
    assert_eq!(runs(&case), (0, 0), "the command ran nowhere: {outcome:?}");
}

/// `dotnet --list-sdks` runs in the system folder, not the repo root nor the folder the builder's `gate box` starts in:
/// the `PATH` stub writes the folder it runs in, first for the builder's call, made by the preflight, then for this PC's.
#[test]
fn the_pcs_dotnet_runs_in_the_system_folder() {
    let case = client_case("client-parity-dotnet-folder");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let folders = case.folder().join("ssh").join("dotnet-folders");
    let body = format!(">>\"{}\" echo %CD%\r\n{}", folders.display(), listing(&["999.0.100"]));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = dotnet_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", RAN, "out", "ran there"]);
    let dotnet = pc_dotnet(&case, &body);
    gate.env("PATH", &dotnet.path);

    let (_, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let ran_in = fs::read_to_string(&folders).expect("the stub wrote the folders it ran in");
    let ran_in: Vec<&str> = ran_in.lines().map(str::trim_end).collect();
    let want = [system_folder(), system_folder()];
    assert!(
        ran_in.len() == want.len() && ran_in.iter().zip(&want).all(|(ran, want)| ran.eq_ignore_ascii_case(want)),
        "{want:?}, the builder's then this PC's: {ran_in:?}"
    );
}

#[test]
fn a_global_json_without_a_readable_pin_checks_the_major_only() {
    let case = client_case("client-parity-no-pin");
    write(&case, "global.json", r#"{"test": {"runner": "Microsoft.Testing.Platform"}}"#);

    let outcome = a_parity_refusal(&case, &LOCAL_SDKS, "a .NET 999 SDK", None);

    let no_pin = "gate: global.json has no readable sdk pin; checking the SDK major only";
    let (said, mismatch) = (outcome.stderr.find(no_pin), outcome.stderr.find("gate: remote toolchain mismatch: "));
    assert!(said.is_some() && said < mismatch, "the no-pin line, then the mismatch: {outcome:?}");
}

/// A `global.json` that is not UTF-8 is read lossily, and the byte that could not be read is no readable pin: the
/// no-pin line, then the major rule.
#[test]
fn a_global_json_that_is_not_utf8_checks_the_major_only() {
    let case = client_case("client-parity-not-utf8");
    write(&case, "src/App/App.csproj", "<Project />\n");
    let mut global_json = b"{\"sdk\":{\"version\":\"9".to_vec();
    global_json.push(0xff);
    global_json.extend_from_slice(b"\"}}");
    fs::write(case.folder().join("global.json"), global_json).expect("the global.json can be written");

    let outcome = a_parity_refusal(&case, &LOCAL_SDKS, "a .NET 999 SDK", None);

    let no_pin = "gate: global.json has no readable sdk pin; checking the SDK major only";
    let (said, mismatch) = (outcome.stderr.find(no_pin), outcome.stderr.find("gate: remote toolchain mismatch: "));
    assert!(said.is_some() && said < mismatch, "the no-pin line, then the mismatch: {outcome:?}");
}

#[test]
fn a_tree_that_is_not_dotnet_skips_the_parity_check() {
    let case = client_case("client-parity-not-dotnet");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &LOCAL_SDKS,
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "mark", RAN, "out", "ran"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: remote toolchain mismatch: "), "{outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), Vec::<&str>::new(), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(runs(&case), (0, 1), "the command ran once, on the builder: {outcome:?}");
}
