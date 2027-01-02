//! Outputs that differ between builders: a macOS builder, full manifests after another builder, and newer files kept.

use std::path::Path;
use std::time::{Duration, SystemTime};

use gate_router::repo_name;
use regex::Regex;
use serde_json::json;
use std::fs;

use super::client::{
    BIN, CLIENT_IGNORED, HOUR, PC_SDKS_ANSWERING, Tuned, backdate, client_case, client_gate, client_gate_tuned, key_of, outputs_case, outputs_from,
    pending_marker, written_at,
};
use super::faults::work_folder;
use super::outputs_fixtures::{dotnet_here, two_projects_case, worktree_text};
use super::repo::{HOST, write};
use super::runs::{FIRST_BUILDER, builder_folder, last_request, map_folders};
use crate::support::{Case, Outcome, beside, calls, events, finish, shown, ssh_steps, write_remote_json};

/// The id of the `builders` entry `mac-1`: the first 8 hex digits of the SHA-256 of its alias.
const MAC_ID: &str = "1f0efc62";

/// A command a macOS `builders` entry picks is sent that builder's Unix wire: its `gate-box` line under its root, a
/// payload laid out with `/` under that root and a job with no `Local\`; the run's per-worktree caches go in the
/// builder's own PC folder, `remote\<id>`. The PC's stand-in box reads Windows paths only, so it refuses the preflight
/// and the run falls back here.
#[test]
fn a_command_a_macos_builder_picks_is_sent_its_unix_wire_and_caches_in_its_own_folder() {
    let case = client_case("client-macos-wire");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["*never*"] },
        "builders": [{
            "host": "mac-1",
            "os": "macos",
            "root": "/Users/b/gate-remote",
            "repos": { &repo: ["*tool*"] },
            "outputs": { &repo: BIN },
        }],
    });
    write_remote_json(&case, &routing.to_string());
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\n"));
    write(&case, r"bin\old.txt", "built before");
    backdate(&case, r"bin\old.txt", HOUR);
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(&case, "ssh", &[&fed]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    let refused = "gate: not routed: mac-1's gate box did not take this run (preflight status 2): \
                   box payload Bare is not an absolute path on a drive";
    assert!(outcome.stderr.contains(refused), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    let lines = fs::read_to_string(beside(&steps, ".lines")).expect("the stand-in kept the call's line");
    assert_eq!(
        lines.lines().collect::<Vec<_>>(),
        ["mac-1 /Users/b/gate-remote/bin/gate-box box preflight --stdin"]
    );
    let key = key_of(&events(&case));
    let sent = last_request(&steps);
    let work = format!("/Users/b/gate-remote/work/{key}");
    assert_eq!(sent["Bare"], json!(format!("/Users/b/gate-remote/{repo}.git")), "{sent}");
    assert_eq!(sent["Work"], json!(work), "{sent}");
    assert_eq!(sent["Lock"], json!(format!("{work}.lock")), "{sent}");
    assert_eq!(sent["OutputFolder"], json!("/Users/b/gate-remote/outputs"), "{sent}");
    let job = Regex::new(&format!("^gate-remote-{key}-[0-9a-f]{{12}}$")).expect("the pattern is valid");
    assert!(sent["Job"].as_str().is_some_and(|said| job.is_match(said)), "{sent}");
    let remote = case.root().join("remote");
    let hashes = format!("{key}.outputs-hashes");
    let listed = |folder: &Path| fs::read_dir(folder).map(|entries| entries.flatten().map(|entry| entry.file_name()).collect::<Vec<_>>());
    assert!(
        remote.join(MAC_ID).join(&hashes).is_file(),
        "the cache is in mac-1's folder: {:?} {:?}",
        listed(&remote),
        listed(&remote.join(MAC_ID))
    );
    assert!(!remote.join(&hashes).exists(), "host's folder holds no cache of mac-1's");
}

/// The record of a work folder's last complete outputs pull names the builder that made it, so a run on another builder
/// asks for every output that differs from the PC's (`OutputsFull`), and the next run on that same builder does not: a
/// worktree whose runs go host, `builder-a`, `builder-a` sends full on the switch and changed only on the builder's next run.
#[test]
fn a_run_after_another_builder_s_run_sends_outputs_full_and_the_next_on_the_same_builder_does_not() {
    let case = outputs_case("client-outputs-builder-switch", &BIN);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["*tool* out b*"] },
        "outputs": { &repo: BIN },
        "builders": [{ "host": FIRST_BUILDER, "os": "windows", "repos": { &repo: ["*tool* out a*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    // The builders' own folders are laid out under the case's, which must be there for them to be made in.
    fs::create_dir_all(case.folder().join("builder")).expect("the builders' folder can be made");
    let folders = map_folders(&case);
    let tuned = Tuned {
        folders: Some(&folders),
        ..Tuned::default()
    };
    // The run call's request is kept for the assertions below, which only `fed-hold` does: it feeds the call its
    // standard input and returns at once, the case folder being there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let run = |name: &str, letter: &str| {
        let log = case.folder().join(format!("{name}.log"));
        let steps = ssh_steps(&case, name, &["ok", &fed, "ok"]);
        let outcome = finish(client_gate_tuned(&case, &shown(&log), &steps, &tuned, &[r".\tool.exe", "out", letter]));
        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        last_request(&steps)
    };

    let first = run("first", "b");
    assert_eq!(
        first["OutputsFull"],
        json!(true),
        "a worktree with no record sends full on its first run: {first}"
    );
    let switched = run("second", "a");
    assert_eq!(
        switched["OutputsFull"],
        json!(true),
        "a run after another builder's complete pull asks for every output: {switched}"
    );
    let same = run("third", "a");
    assert_eq!(
        same["OutputsFull"],
        json!(false),
        "the next run on that builder sends changed only: {same}"
    );
}

/// The output of project B in a [`two_projects_case`].
const B_DLL: &str = r"B\bin\Release\B.dll";

/// A passing routed build of `project` alone in `case`, logging to `{name}.log`, with the words `tuned` changes and `settings` last.
fn routed_project(case: &Case, name: &str, tuned: &Tuned<'_>, project: &str, settings: &[&str]) -> Outcome {
    let steps = ssh_steps(case, name, &["ok"; 3]);
    let project = format!(r"{project}\{project}.csproj");
    let mut command = vec![r".\dotnet.cmd", "build", project.as_str(), "-c", "Release"];
    command.extend_from_slice(settings);
    let outcome = finish(client_gate_tuned(case, &format!("{name}.log"), &steps, tuned, &command));
    assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
    assert_eq!(
        calls(&steps).get(1).map(String::as_str),
        Some("run"),
        "{name} ran on the builder: {outcome:?}"
    );
    outcome
}

/// Asserts the run `outcome` on `builder` kept the PC's newer B and did not count the install whole: the line naming it
/// once and no other line about it, the pending marker standing, and an outputs-from record naming no whole set of `builder`.
fn assert_kept_b(case: &Case, outcome: &Outcome, builder: &str) {
    let line = "gate: outputs: kept B/bin/Release/B.dll, newer here than the builder's copy";
    assert_eq!(outcome.stderr.matches(line).count(), 1, "{outcome:?}");
    assert!(
        !outcome.stderr.contains("not fully brought back"),
        "the line is the only one: {outcome:?}"
    );
    assert!(pending_marker(case).exists(), "keeping the file leaves the install short: {outcome:?}");
    let record = outputs_from(case).expect("the run left a record");
    let named = record.whole.map(|whole| whole.builder);
    assert_ne!(named.as_deref(), Some(builder), "the run records no complete pull: {outcome:?}");
}

/// A [`two_projects_case`] whose builder built B before it changed, an hour ago, and whose PC built it here after.
fn b_built_here_case(name: &str) -> Case {
    let case = two_projects_case(name);
    let tuned = Tuned {
        extra: &PC_SDKS_ANSWERING,
        ..Tuned::default()
    };
    routed_project(&case, "first", &tuned, "B", &[]);
    assert_eq!(worktree_text(&case, B_DLL), "old", "the builder's build of B came back");
    write(&case, r"B\B.cs", "new");
    let local = dotnet_here(&case, "local", &["build", r"B\B.csproj", "-c", "Release"]);
    assert_eq!(worktree_text(&case, B_DLL), "new", "the build here made B anew: {local:?}");
    // The builder's copy is made an hour old, so the PC's is later by more than the second the install compares in.
    backdate(&case, &shown(&work_folder(&case).join(B_DLL)), HOUR);
    case
}

/// A build here through the gate leaves the outputs-from record naming no whole set, so the next routed run asks for every
/// output that differs (`OutputsFull`), and the builder still holds the output of B it built before B changed. A routed build of A
/// alone does not write it, so the PC's newer one stays.
#[test]
fn a_routed_build_of_one_project_keeps_the_newer_output_a_build_here_made_of_another() {
    let case = b_built_here_case("client-outputs-newer-here");
    let record = outputs_from(&case).expect("the build here keeps the record");
    assert_eq!((record.whole, record.mixed), (None, Vec::new()));
    let tuned = Tuned {
        extra: &PC_SDKS_ANSWERING,
        ..Tuned::default()
    };

    let outcome = routed_project(&case, "second", &tuned, "A", &[]);

    let there = fs::read_to_string(work_folder(&case).join(B_DLL)).ok();
    assert_eq!(
        there.as_deref(),
        Some("old"),
        "the builder keeps its older B, which this run did not build"
    );
    assert_eq!(worktree_text(&case, r"A\bin\Release\A.dll"), "old", "A's output came back: {outcome:?}");
    assert_eq!(worktree_text(&case, B_DLL), "new", "the PC's newer B stays: {outcome:?}");
    assert_kept_b(&case, &outcome, HOST);
}

/// A PC file kept as newer may be built from an edit undone since, so the routed build that kept it leaves the
/// nothing-back record: a `--no-build` run of B here drops the word and builds the code as it is now.
#[test]
fn a_no_build_run_here_after_a_kept_newer_output_builds_first() {
    let case = b_built_here_case("client-outputs-newer-undone");
    let tuned = Tuned {
        extra: &PC_SDKS_ANSWERING,
        ..Tuned::default()
    };
    write(&case, r"B\B.cs", "old");
    let kept = routed_project(&case, "second", &tuned, "A", &[]);
    assert_eq!(worktree_text(&case, B_DLL), "new", "the PC's newer B stays: {kept:?}");

    let outcome = dotnet_here(&case, "test", &["test", r"B\B.csproj", "-c", "Release", "--no-build"]);

    let line = format!("gate: dropped --no-build: the last build ran on {HOST} and brought nothing back");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_eq!(worktree_text(&case, B_DLL), "old", "B is built from its code as it is now: {outcome:?}");
}

/// Asserts that a package file v1 installed here is replaced by the later v2 a failing run left on the builder, in the
/// case `name`, with `between` done, given the case and its words, once v1 was installed.
fn assert_newer_package_installed(name: &str, between: impl FnOnce(&Case, &Tuned<'_>)) {
    let case = two_projects_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\npackages/\n"));
    let packages = shown(&case.folder().join("packages"));
    let dotnet = format!(
        "@echo off\r\nif \"%1\"==\"restore\" exit /b 0\r\n\
         if not exist \"%~dp2bin\\Release\" mkdir \"%~dp2bin\\Release\"\r\n\
         if exist \"{packages}\\Pkg.dll\" copy /y \"{packages}\\Pkg.dll\" \"%~dp2bin\\Release\\Pkg.dll\" >nul\r\n\
         if exist \"{packages}\\fail\" exit /b 1\r\nexit /b 0\r\n"
    );
    write(&case, "dotnet.cmd", &dotnet);
    let (package, installed) = (r"packages\Pkg.dll", r"A\bin\Release\Pkg.dll");
    let tuned = Tuned {
        extra: &PC_SDKS_ANSWERING,
        ..Tuned::default()
    };
    write(&case, package, "v1");
    written_at(&case, package, SystemTime::UNIX_EPOCH + Duration::from_secs(1_660_000_000));
    let first = routed_project(&case, "first", &tuned, "A", &[]);
    assert_eq!(worktree_text(&case, installed), "v1", "the package came back: {first:?}");
    between(&case, &tuned);

    write(&case, package, "v2");
    written_at(&case, package, SystemTime::UNIX_EPOCH + Duration::from_secs(1_690_000_000));
    write(&case, r"packages\fail", "");
    let steps = ssh_steps(&case, "failing", &["ok", "ok"]);
    let command = [r".\dotnet.cmd", "build", r"A\A.csproj", "-c", "Release"];
    let failed = finish(client_gate_tuned(&case, "failing.log", &steps, &tuned, &command));
    assert_eq!(failed.code, Some(1), "{failed:?}");
    let there = fs::read_to_string(work_folder(&case).join(installed)).ok();
    assert_eq!(there.as_deref(), Some("v2"), "the failing run left v2 on the builder: {failed:?}");
    assert_eq!(worktree_text(&case, installed), "v1", "a failing run brings no outputs back: {failed:?}");
    fs::remove_dir_all(case.folder().join("packages")).expect("the packages can be removed");

    let outcome = routed_project(&case, "third", &tuned, "A", &[]);

    assert_eq!(
        worktree_text(&case, installed),
        "v2",
        "the builder's newer package is installed: {outcome:?}"
    );
}

/// A package file a build copies keeps its source's old last write on the builder, while the install stamps it here with
/// the run's snapshot time. A later package a failing run left on the builder is newer than the one installed here by the
/// builder's own times, so the next run installs it, old as both are.
#[test]
fn a_newer_package_file_a_failed_run_left_on_the_builder_replaces_the_one_installed_here() {
    assert_newer_package_installed("client-outputs-package-file", |_, _| {});
}

/// The same when the installed record was lost after the package was installed and a build of B made a new one, which
/// lacks the package: the file here is no later than that record, so it is not taken for one built here.
#[test]
fn a_newer_package_file_replaces_one_installed_here_before_the_installed_record_was_made() {
    assert_newer_package_installed("client-outputs-package-unrecorded", |case, tuned| {
        let record = case.root().join("remote").join(format!("{}.outputs-installed", key_of(&events(case))));
        fs::remove_file(&record).expect("the first run left a record");
        routed_project(case, "other", tuned, "B", &[]);
        let made = fs::read_to_string(&record).expect("the build of B made a new record");
        assert!(made.contains("B/bin/Release/Pkg.dll"), "{made}");
        assert!(!made.contains("A/bin/Release/Pkg.dll"), "{made}");
    });
}

/// The same after a builder switch: `builder-a` built B before it changed and `host` after, so a build of A back on
/// `builder-a` asks for every output that differs, and that builder's older B must not replace the newer one `host` sent.
#[test]
fn a_run_back_on_an_earlier_builder_keeps_the_newer_output_another_builder_made() {
    let case = two_projects_case("client-outputs-newer-elsewhere");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["*On=b*"] },
        "outputs": { &repo: BIN },
        "builders": [{ "host": FIRST_BUILDER, "os": "windows", "repos": { &repo: ["*On=a*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    fs::create_dir_all(case.folder().join("builder")).expect("the builders' folder can be made");
    let folders = map_folders(&case);
    let tuned = Tuned {
        folders: Some(&folders),
        extra: &PC_SDKS_ANSWERING,
        ..Tuned::default()
    };
    routed_project(&case, "first", &tuned, "B", &["-p:On=a"]);
    write(&case, r"B\B.cs", "new");
    // The snapshot is made two hours old, so B's copy here is stamped earlier than `builder-a`'s older B below: only the
    // time host itself wrote it says which is newer.
    let aged = Tuned {
        extra: &[PC_SDKS_ANSWERING[0], PC_SDKS_ANSWERING[1], "--test-remote-snapshot-age-ms", "7200000"],
        ..tuned
    };
    routed_project(&case, "second", &aged, "B", &["-p:On=b"]);
    assert_eq!(worktree_text(&case, B_DLL), "new", "host's build of the changed B came back");

    let key = key_of(&events(&case));
    let older = builder_folder(&case, "a").join("work").join(key).join(B_DLL);
    // Made an hour old, so host's write of B is later by more than the second the install compares in.
    backdate(&case, &shown(&older), HOUR);
    let written = |path: &Path| fs::metadata(path).and_then(|metadata| metadata.modified()).expect("a last write");
    assert!(
        written(&case.folder().join(B_DLL)) < written(&older),
        "the copy here is stamped earlier than the older one"
    );

    let outcome = routed_project(&case, "third", &tuned, "A", &["-p:On=a"]);

    assert_eq!(worktree_text(&case, r"A\bin\Release\A.dll"), "old", "A's output came back: {outcome:?}");
    assert_eq!(worktree_text(&case, B_DLL), "new", "the newer B stays: {outcome:?}");
    assert_kept_b(&case, &outcome, FIRST_BUILDER);
}
