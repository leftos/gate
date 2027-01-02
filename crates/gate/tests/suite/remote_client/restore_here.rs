//! The restore on this PC after a routed build, and the stale folders it names.

use std::path::{Path, PathBuf};

use gate_router::repo_name;
use serde_json::json;
use std::fs;

use super::client::{CLIENT_IGNORED, Tuned, client_gate, client_gate_tuned, fallbacks, finish_with_pid, own};
use super::outputs_fixtures::{
    RELEASE, RELEASE_RECORD, STAND_IN_DOTNET, WRITE_NEW, assert_expected, build_case, no_globs_case, passing_build, worktree_text, wrapped_build,
};
use super::repo::{HOST, write};
use super::runs::{pair_case, sibling_repository};
use crate::support::{Case, LOCAL_REASON, Outcome, copy_tool, finish, git, nothing_back, run_words, ssh_steps, write_remote_json};

/// The project a restore-here case's routed build names.
const RESTORED_PROJECT: &str = "app/App.csproj";
/// The start of the line a restore here that passed says.
const RESTORED_LINE: &str = "gate: restored app/App.csproj here in ";
/// The end of the line a restore here that passed says.
const RESTORED_END: &str = " s, so a --no-build run here can use the routed build's outputs";
/// The file whose presence makes the stand-in dotnet's restore fail ([`restore_case`]).
const RESTORE_FAILS: &str = "restore-fails";
/// The file whose presence makes the stand-in dotnet's restore wait about a minute first ([`restore_case`]).
const RESTORE_SLEEPS: &str = "restore-sleeps";
/// The file whose presence makes the stand-in dotnet's build write no output ([`restore_case`]).
const NO_OUTPUTS: &str = "no-outputs";
/// The start of the line of a restore here that could not run.
const CANNOT_RESTORE: &str = "gate: cannot run dotnet restore here: ";
/// The file the stand-in dotnet's restore writes its environment to ([`STAND_IN_DOTNET`]).
const RESTORE_ENV: &str = "restore.env";

/// A [`build_case`] holding [`RESTORED_PROJECT`], with its `obj\project.assets.json` when `restored`, and the stand-in
/// dotnet [`STAND_IN_DOTNET`] as `dotnet.cmd`, which its snapshot sends, so the builder runs it too.
fn restore_case(name: &str, restored: bool) -> Case {
    let case = build_case(name);
    write(&case, RESTORED_PROJECT, "<Project />\n");
    if restored {
        write(&case, r"app\obj\project.assets.json", "{}\n");
    }
    write(&case, "dotnet.cmd", STAND_IN_DOTNET);
    case
}

/// The words of a routed `dotnet build` of `target` through the stand-in dotnet, run directly.
fn direct_build(target: &str) -> Vec<&str> {
    vec![r".\dotnet.cmd", "build", target]
}

/// Whether the run said a line of a restore here.
fn says_a_restore(outcome: &Outcome) -> bool {
    outcome
        .stderr
        .lines()
        .any(|line| line.starts_with("gate: restored ") || line.starts_with("gate: not restoring ") || line.contains("dotnet restore"))
}

/// The side file a restore here of a run logging to `out.log` writes its output to.
fn restore_log(case: &Case) -> PathBuf {
    case.folder().join("out.log.restore.log")
}

/// `path` as the gate's lines show it.
fn escaped_path(path: &Path) -> String {
    gate_router::escaped(&path.to_string_lossy())
}

#[test]
fn restore_here_after_a_routed_build_that_brought_everything_back_keeps_a_later_no_build() {
    let case = restore_case("client-restore-here", false);

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build(RESTORED_PROJECT));
    // The no-build run matches the case's routing file, so `--local` keeps it here.
    let here = finish(case.gate(&run_words(
        "here.log",
        &["--local", LOCAL_REASON[0], LOCAL_REASON[1]],
        &[r".\dotnet.cmd", "test", RESTORED_PROJECT, "--no-build"],
    )));

    assert!(case.folder().join(r"bin\new.txt").is_file(), "{outcome:?}");
    let said = outcome.stderr.lines().find(|line| line.starts_with(RESTORED_LINE));
    assert!(said.is_some_and(|line| line.ends_with(RESTORED_END)), "{outcome:?}");
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let restoring = lines.iter().position(|line| *line == "gate: restoring here");
    let restored = lines.iter().position(|line| line.starts_with(RESTORED_LINE));
    assert!(
        matches!((restoring, restored), (Some(restoring), Some(restored)) if restoring < restored),
        "the restore says its start before it ends: {outcome:?}"
    );
    assert!(restore_log(&case).is_file(), "{outcome:?}");
    assert!(case.folder().join(r"app\obj\project.assets.json").is_file(), "{outcome:?}");
    assert_eq!(here.code, Some(0), "{here:?}");
    assert!(!here.stderr.contains("gate: dropped --no-build"), "{here:?}");
}

#[test]
fn restore_here_that_fails_says_so_and_keeps_the_run_s_pass() {
    let case = restore_case("client-restore-here-fails", false);
    write(&case, RESTORE_FAILS, "");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build(RESTORED_PROJECT));

    let failed = format!(
        "gate: dotnet restore of app/App.csproj here failed with exit 1 ({}); a --no-build run here builds first",
        escaped_path(&restore_log(&case))
    );
    assert!(outcome.stderr.lines().any(|line| line == failed), "{outcome:?}");
    assert!(restore_log(&case).is_file(), "{outcome:?}");
}

#[test]
fn no_restore_here_when_the_project_has_its_assets_file() {
    let case = restore_case("client-restore-here-present", true);

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build(RESTORED_PROJECT));

    assert!(!says_a_restore(&outcome), "{outcome:?}");
    assert!(!restore_log(&case).exists(), "{outcome:?}");
}

/// The PC holds no output and the build packs none, so it did not bring everything back.
#[test]
fn no_restore_here_after_a_routed_build_that_did_not_bring_everything_back() {
    let case = restore_case("client-restore-here-not-back", false);
    write(&case, NO_OUTPUTS, "");

    let outcome = passing_build(&case, &["ok", "ok"], &direct_build(RESTORED_PROJECT));

    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "{outcome:?}");
    assert!(!says_a_restore(&outcome), "{outcome:?}");
    assert!(!restore_log(&case).exists(), "{outcome:?}");
}

/// The build names the folder `tests/X`, which has its assets file; another project of the worktree lacks its own.
#[test]
fn no_restore_here_for_a_project_the_build_does_not_name() {
    let case = restore_case("client-restore-here-named", false);
    write(&case, r"tools\Gen\Gen.csproj", "<Project />\n");
    write(&case, r"tests\X\X.csproj", "<Project />\n");
    write(&case, r"tests\X\obj\project.assets.json", "{}\n");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build("tests/X"));

    assert!(!says_a_restore(&outcome), "{outcome:?}");
    assert!(!restore_log(&case).exists(), "{outcome:?}");
}

#[test]
fn a_wrapped_dotnet_build_gets_no_restore_here() {
    let case = restore_case("client-restore-here-wrapped", false);
    let wrapped = [
        r".\pwsh.exe",
        "write",
        r"bin\new.txt",
        "built",
        "argv",
        "--",
        r".\dotnet.cmd",
        "build",
        RESTORED_PROJECT,
    ];

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped);

    assert!(!says_a_restore(&outcome), "{outcome:?}");
    assert!(!restore_log(&case).exists(), "{outcome:?}");
}

#[test]
fn restore_here_past_its_limit_is_stopped_and_keeps_the_run_s_pass() {
    let case = restore_case("client-restore-here-stopped", false);
    write(&case, RESTORE_SLEEPS, "");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-restore-limit-ms", "500"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &direct_build(RESTORED_PROJECT)));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let stopped = format!(
        "gate: dotnet restore of app/App.csproj here ran past 500 ms and was stopped ({}); a --no-build run here builds first",
        escaped_path(&restore_log(&case))
    );
    assert!(outcome.stderr.lines().any(|line| line == stopped), "{outcome:?}");
}

#[test]
fn restore_here_whose_side_file_name_is_a_folder_cannot_run() {
    let case = restore_case("client-restore-here-side-folder", false);
    fs::create_dir_all(restore_log(&case)).expect("the folder can be made");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build(RESTORED_PROJECT));

    let line = outcome.stderr.lines().find(|line| line.starts_with(CANNOT_RESTORE));
    let earlier = format!("cannot remove the earlier {}", escaped_path(&restore_log(&case)));
    assert!(line.is_some_and(|line| line.contains(&earlier)), "{outcome:?}");
    assert!(restore_log(&case).is_dir(), "{outcome:?}");
}

#[test]
#[expect(clippy::print_stderr, reason = "a case this machine cannot run says why it skipped")]
fn restore_here_replaces_a_link_at_its_side_file_name_and_leaves_its_target() {
    let case = restore_case("client-restore-here-side-link", false);
    let other = case.folder().join("other.txt");
    fs::write(&other, "keep").expect("the other file can be written");
    if let Err(error) = std::os::windows::fs::symlink_file(&other, restore_log(&case)) {
        eprintln!("skipped: this process cannot make a symbolic link: {error}");
        return;
    }

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build(RESTORED_PROJECT));

    assert!(outcome.stderr.lines().any(|line| line.starts_with(RESTORED_LINE)), "{outcome:?}");
    assert_eq!(fs::read_to_string(&other).expect("the other file is there"), "keep", "{outcome:?}");
    let side = fs::symlink_metadata(restore_log(&case)).expect("the side file is there");
    assert!(side.is_file() && !side.file_type().is_symlink(), "{outcome:?}");
}

/// A publish may put its outputs elsewhere, so the assets check after a restore could not find what it restored.
#[test]
fn a_routed_publish_restores_nothing_here() {
    let case = restore_case("client-restore-here-publish", false);

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &[r".\dotnet.cmd", "publish", RESTORED_PROJECT]);

    assert!(case.folder().join(r"bin\new.txt").is_file(), "{outcome:?}");
    assert!(!says_a_restore(&outcome), "{outcome:?}");
    assert!(!restore_log(&case).exists(), "{outcome:?}");
}

/// A build with an artifacts path writes its assets outside the project's `obj` folder.
#[test]
fn a_routed_build_with_an_artifacts_path_restores_nothing_here() {
    let case = restore_case("client-restore-here-artifacts", false);

    let outcome = passing_build(
        &case,
        &["ok", "ok", "ok"],
        &[r".\dotnet.cmd", "build", RESTORED_PROJECT, "--artifacts-path", "out"],
    );

    assert!(case.folder().join(r"bin\new.txt").is_file(), "{outcome:?}");
    assert!(!says_a_restore(&outcome), "{outcome:?}");
    assert!(!restore_log(&case).exists(), "{outcome:?}");
}

#[test]
fn a_routed_build_of_a_folder_with_one_project_restores_it_here() {
    let case = restore_case("client-restore-here-folder", false);
    write(&case, r"tests\X\X.csproj", "<Project />\n");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build("tests/X"));

    let line = "gate: restored tests/X here in ";
    let said = outcome.stderr.lines().find(|said| said.starts_with(line));
    assert!(said.is_some_and(|said| said.ends_with(RESTORED_END)), "{outcome:?}");
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let restoring = lines.iter().position(|said| *said == "gate: restoring here");
    let restored = lines.iter().position(|said| said.starts_with(line));
    assert!(
        matches!((restoring, restored), (Some(restoring), Some(restored)) if restoring < restored),
        "the restore says its start before it ends: {outcome:?}"
    );
    assert!(restore_log(&case).is_file(), "{outcome:?}");
    assert!(case.folder().join(r"tests\X\obj\project.assets.json").is_file(), "{outcome:?}");
}

#[test]
fn a_routed_build_of_a_folder_with_two_projects_says_it_is_not_restored_here() {
    let case = restore_case("client-restore-here-folder-two", false);
    write(&case, r"tests\X\X.csproj", "<Project />\n");
    write(&case, r"tests\X\Y.csproj", "<Project />\n");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build("tests/X"));

    let line = "gate: not restoring tests/X here: it is not a project or solution file; a --no-build run here builds first";
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: restoring here"),
        "a skipped restore says no start line: {outcome:?}"
    );
    assert!(!restore_log(&case).exists(), "{outcome:?}");
    assert!(!case.folder().join(r"tests\X\obj\project.assets.json").exists(), "{outcome:?}");
}

#[test]
fn a_routed_build_of_a_folder_with_one_solution_restores_it_here() {
    let case = restore_case("client-restore-here-folder-solution", false);
    write(&case, r"all\app\App.csproj", "<Project />\n");
    write(&case, r"all\All.slnx", "<Solution><Project Path=\"app/App.csproj\" /></Solution>");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build("all"));

    let line = "gate: restored all here in ";
    let said = outcome.stderr.lines().find(|said| said.starts_with(line));
    assert!(said.is_some_and(|said| said.ends_with(RESTORED_END)), "{outcome:?}");
}

#[test]
fn no_restore_here_for_a_folder_whose_solution_projects_have_their_assets_file() {
    let case = restore_case("client-restore-here-folder-solution-restored", false);
    write(&case, r"all\app\App.csproj", "<Project />\n");
    write(&case, r"all\app\obj\project.assets.json", "{}\n");
    write(&case, r"all\All.slnx", "<Solution><Project Path=\"app/App.csproj\" /></Solution>");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build("all"));

    assert!(!says_a_restore(&outcome), "{outcome:?}");
    assert!(!restore_log(&case).exists(), "{outcome:?}");
}

/// One cold routed build makes the key, `seed_warm` making its five warm samples a load-adjusted 100 s, so `auto:10`
/// resolves to a 300 s ceiling on the run under test, a warm one. Counted from the run's arrival against the floor,
/// under 10 s would be left and the restore skipped; counted from the routed call's start against the ceiling, nearly
/// 300 s are.
#[test]
fn a_restore_after_an_auto_ceiling_raised_by_history_gets_the_time_left() {
    let case = restore_case("client-restore-here-auto", false);
    let steps = ssh_steps(&case, "ssh", &["ok"; 30]);
    // The one routed build is cold and warms the builder's work folder, and `seed_warm` makes the five warm samples
    // from its cold sample.
    let outcome = finish(client_gate(&case, "history.log", &steps, &direct_build(RESTORED_PROJECT)));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    crate::durations::seed_warm(&case, "App.csproj", 1.0, Some(100.0));
    fs::remove_file(case.folder().join(r"app\obj\project.assets.json")).expect("the first run's restore wrote the assets file");
    let tuned = Tuned {
        timeout: "auto:10",
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &direct_build(RESTORED_PROJECT)));

    assert_expected(&outcome.stderr);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains(", ceiling 300 s; command "), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line.starts_with(RESTORED_LINE)), "{outcome:?}");
}

/// A routed build in a commit run's hooks, under the commit's marker, which this test process stands in for: the commit
/// still holds its slot while the restore runs, so the restore is handed the commit's marker.
#[test]
fn a_restore_under_a_commit_run_keeps_the_commit_s_marker() {
    let case = restore_case("client-restore-here-commit", false);
    let marker = crate::nesting::test_marker(&case, "heavy");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-parent-job-trusted"],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &direct_build(RESTORED_PROJECT));
    gate.env("GATE_SLOT_HELD", &marker).env("GATE_COMMIT_SLOT", &marker);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line.starts_with(RESTORED_LINE)), "{outcome:?}");
    let environment = fs::read_to_string(case.folder().join(RESTORE_ENV)).expect("the restore wrote its environment");
    let handed = format!("GATE_SLOT_HELD={marker}");
    assert!(environment.lines().any(|line| line == handed), "{outcome:?}\n{environment}");
}

#[test]
fn a_restore_here_gets_no_slot_marker() {
    let case = restore_case("client-restore-here-marker", false);

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &direct_build(RESTORED_PROJECT));

    assert!(outcome.stderr.lines().any(|line| line.starts_with(RESTORED_LINE)), "{outcome:?}");
    let environment = fs::read_to_string(case.folder().join(RESTORE_ENV)).expect("the restore wrote its environment");
    assert!(
        !environment.lines().any(|line| line.to_ascii_uppercase().starts_with("GATE_SLOT_HELD=")),
        "{environment}"
    );
}

/// A routed dotnet build of a repo with no output globs brings nothing back, so the PC's own stale `bin` folder is
/// named; the nothing-back record is written as it was before the line.
#[test]
fn a_passing_routed_build_with_no_output_globs_names_the_folders_it_left_stale() {
    let case = no_globs_case("client-stale-no-globs");
    write(&case, r"bin\app.txt", "stale");

    let outcome = passing_build(&case, &["ok", "ok"], &wrapped_build(&[], &RELEASE));

    assert!(
        outcome.stderr.lines().any(|line| line == "gate: routed build left stale: bin"),
        "{outcome:?}"
    );
    assert_eq!(
        nothing_back(&case).as_deref(),
        Some(RELEASE_RECORD),
        "the record is written as before: {outcome:?}"
    );
}

/// Everything the run built came back under its one glob, so the only judging glob left is the Godot default, which no
/// file of this PC matches.
#[test]
fn a_routed_build_that_brought_everything_back_says_nothing_stale() {
    let case = build_case("client-stale-all-back");
    write(&case, r"bin\same.txt", "same");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped_build(&WRITE_NEW, &RELEASE));

    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "the output came back: {outcome:?}");
    assert!(!outcome.stderr.contains("gate: routed build left stale"), "{outcome:?}");
}

/// A routed build that failed says nothing of what it left stale: its failure is the news.
#[test]
fn a_failed_routed_build_prints_no_stale_line() {
    let case = no_globs_case("client-stale-failed");
    write(&case, r"bin\app.txt", "stale");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &wrapped_build(&["exit", "1"], &RELEASE)));

    assert_eq!(outcome.code, Some(1), "the build failed: {outcome:?}");
    assert!(!outcome.stderr.contains("gate: routed build left stale"), "{outcome:?}");
}

/// The command exited 0 but wrote a failure marker in its log, so the gate's verdict is FAILED: the stale line is said
/// of a run whose verdict passed, and this one's did not.
#[test]
fn a_routed_build_whose_log_reports_a_failure_prints_no_stale_line() {
    let case = no_globs_case("client-stale-marker");
    write(&case, r"bin\app.txt", "stale");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(
        &case,
        "out.log",
        &steps,
        &wrapped_build(&["err", "error CS0001: boom"], &RELEASE),
    ));

    assert_eq!(outcome.code, Some(1), "the marker fails the run: {outcome:?}");
    assert!(
        outcome.stderr.contains("gate: command exited 0 but its log reports a failure"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains("gate: routed build left stale"), "{outcome:?}");
}

/// A routed command that is no build writes no output a glob of a build's shape names, so nothing is called stale.
#[test]
fn a_routed_command_that_is_not_a_build_prints_no_stale_line() {
    let case = no_globs_case("client-stale-not-a-build");
    write(&case, r"bin\app.txt", "stale");

    let outcome = passing_build(&case, &["ok", "ok"], &[r".\tool.exe", "out", "ran there"]);

    assert!(!outcome.stderr.contains("gate: routed build left stale"), "{outcome:?}");
}

/// A build the builder turned away ran here and passed, so the run's own status would let the line print: nothing on the
/// builder is stale of it, and the fallback's own path returns before the line is even computed.
#[test]
fn a_routed_build_that_fell_back_prints_no_stale_line() {
    let case = no_globs_case("client-stale-fallback");
    write(&case, r"bin\app.txt", "stale");
    let steps = ssh_steps(&case, "ssh", &["fail-other"]);

    let (pid, outcome) = finish_with_pid(client_gate(&case, "out.log", &steps, &wrapped_build(&[], &RELEASE)));

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["unreachable"], "the build ran here: {outcome:?}");
    assert!(!outcome.stderr.contains("gate: routed build left stale"), "{outcome:?}");
}

/// A sibling's output is never brought back, so a routed pair build names the sibling's stale folders on the same line
/// as the main's, after them, each relative to the main worktree and judged by the same globs.
#[test]
fn a_passing_pair_build_names_a_sibling_s_stale_output_after_the_main_s() {
    let (case, leaf, name, sibling) = pair_case("client-stale-pair", &[], |case, sibling| {
        sibling_repository(case, sibling);
        fs::write(sibling.join(".gitignore"), "bin/\n").expect("the sibling's ignore file can be written");
        let folder = sibling.join("src").join("Lib").join("bin").join("Debug");
        fs::create_dir_all(&folder).expect("the sibling's output folder can be made");
        fs::write(folder.join("lib.dll"), "stale").expect("the sibling's output can be written");
    });
    copy_tool(&case, "pwsh.exe");
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\n"));
    git(&case, &["add", ".gitignore"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let repo = repo_name(&leaf);
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*", "*dotnet*"] },
        "outputs": { &repo: [] },
        "siblings": { &repo: [&name] },
    });
    write_remote_json(&case, &routing.to_string());
    write(&case, r"bin\app.txt", "stale");

    let outcome = finish(client_gate(
        &case,
        "out.log",
        &ssh_steps(&case, "ssh", &["ok", "ok"]),
        &wrapped_build(&[], &RELEASE),
    ));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: routed build left stale: bin, ../{name}/src/Lib/bin");
    let said: Vec<&str> = outcome.stderr.lines().filter(|said| said.starts_with("gate: routed build")).collect();
    assert_eq!(said, [line.as_str()], "{outcome:?}");
}
