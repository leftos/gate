//! What the install leaves here: PC copies edited during the run, rewritten paths and the hash cache.

use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

use serde_json::{Value, json};
use std::fs;

use super::client::{BIN, Tuned, client_gate, client_gate_tuned, hashes, hashes_file, key_of, outputs_case, pending_marker, plant, sha256_hex};
use super::faults::CONTROL_C_EXIT;
use super::outputs_fixtures::{
    BOTH_AND_NEW, ONE_INSTALLED, SNAPSHOT_AN_HOUR_BACK, aged_snapshot_gate, first_run, install_bytes_from_the_box, install_from_the_box,
    outputs_leftovers, worktree_text,
};
use super::repo::{git_out, write};
use crate::support::{Case, Go, Junction, Outcome, calls, events, finish, shown, ssh_steps, start};

/// The line saying a passing run whose only refused outputs the PC changed ends 0 with nothing brought back.
const PC_CHANGES_KEPT: &str =
    "gate: the command passed; none of its outputs were brought back, since the PC changed the files named above during the run";

/// Asserts an install refused only because the PC changed its own file, `outcome`, saying `reason`: the passing run
/// stays 0 and says the summary line after the reason, the PC's `bin/both.txt` keeps `kept`, `bin/new.txt`, which the
/// archive held after it, is not moved, the archive and the stage are removed, and the marker stays.
fn assert_pc_copies_kept(case: &Case, outcome: &Outcome, reason: &str, kept: &str) {
    assert_eq!(
        outcome.code,
        Some(0),
        "a passing run whose only refusals are PC changes stays 0: {outcome:?}"
    );
    let line = format!("gate: remote outputs not brought back: {reason}");
    let said = outcome.stderr.lines().position(|said| said == line);
    let kept_at = outcome.stderr.lines().position(|said| said == PC_CHANGES_KEPT);
    assert!(
        matches!((said, kept_at), (Some(said), Some(kept_at)) if kept_at > said),
        "the reason is said, then the summary line: {outcome:?}"
    );
    assert_eq!(worktree_text(case, r"bin\both.txt"), kept);
    assert!(!case.folder().join("bin").join("new.txt").exists(), "nothing is moved: {outcome:?}");
    assert_eq!(outputs_leftovers(case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(pending_marker(case).exists(), "{outcome:?}");
}

/// The PC's `bin/both.txt` is edited while the run call is held, after the manifest recorded it.
#[test]
fn a_pc_output_edited_during_the_run_is_not_overwritten() {
    let case = outputs_case("client-outputs-install-changed", &BIN);
    write(&case, r"bin\both.txt", "pc");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let run = start(client_gate(&case, "out.log", &steps, &BOTH_AND_NEW));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, r"bin\both.txt", "edited during the run");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_pc_copies_kept(&case, &outcome, "bin/both.txt changed during the run", "edited during the run");
}

/// The PC's `bin/both.txt` is rewritten while the run call is held with the bytes the builder writes, as a local build of
/// the same sources would: it is already in place, so the pass stands, only `bin/new.txt` is moved, and the marker is
/// cleared.
#[test]
fn a_pc_output_rewritten_with_the_same_bytes_during_the_run_counts_as_brought_back() {
    let case = outputs_case("client-outputs-install-same-bytes", &BIN);
    write(&case, r"bin\both.txt", "pc");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let run = start(client_gate(&case, "out.log", &steps, &BOTH_AND_NEW));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, r"bin\both.txt", "box");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    assert!(!outcome.stderr.contains("not brought back"), "{outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\both.txt"), "box", "the file holds the builder's bytes");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "the other file is installed");
    let line = regex::Regex::new(ONE_INSTALLED).expect("the line's pattern");
    assert!(line.is_match(&outcome.stderr), "only the moved file is counted: {outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(!pending_marker(&case).exists(), "the marker is cleared: {outcome:?}");
}

/// The PC's coverage roots file is rewritten while the run call is held, as a local build in the same worktree would: it
/// already records the PC's roots, so it is kept as the PC wrote it, the pass stands, only `bin/new.txt` is moved, and
/// the marker is cleared.
#[test]
fn a_coverage_roots_file_a_pc_build_rewrote_during_the_run_is_kept() {
    let case = outputs_case("client-outputs-install-roots-kept", &BIN);
    write(&case, r"bin\.msCoverageSourceRootsMapping_App", "pc");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let command = [
        r".\tool.exe",
        "write",
        r"bin\.msCoverageSourceRootsMapping_App",
        "the builder's roots",
        "write",
        r"bin\new.txt",
        "built",
    ];
    let run = start(client_gate(&case, "out.log", &steps, &command));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, r"bin\.msCoverageSourceRootsMapping_App", "the PC build's roots");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    assert!(!outcome.stderr.contains("not brought back"), "{outcome:?}");
    assert_eq!(
        worktree_text(&case, r"bin\.msCoverageSourceRootsMapping_App"),
        "the PC build's roots",
        "the PC's file is kept"
    );
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "the other file is installed");
    let line = regex::Regex::new(ONE_INSTALLED).expect("the line's pattern");
    assert!(line.is_match(&outcome.stderr), "only the moved file is counted: {outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(!pending_marker(&case).exists(), "the marker is cleared: {outcome:?}");
}

/// The PC's `bin/both.txt` and `bin/new.txt` are both edited while the run call is held: the refusal names each, one
/// line apiece in archive order, and neither is overwritten.
#[test]
fn every_pc_output_changed_during_the_run_is_named() {
    let case = outputs_case("client-outputs-install-changed-all", &BIN);
    write(&case, r"bin\both.txt", "pc");
    write(&case, r"bin\new.txt", "pc");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let run = start(client_gate(&case, "out.log", &steps, &BOTH_AND_NEW));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, r"bin\both.txt", "edited during the run");
    write(&case, r"bin\new.txt", "edited too");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(
        outcome.code,
        Some(0),
        "a passing run whose only refusals are PC changes stays 0: {outcome:?}"
    );
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let first = lines
        .iter()
        .position(|line| line.starts_with("gate: remote outputs not brought back:"))
        .expect("the refusals are said");
    assert_eq!(
        &lines[first..first + 3],
        &[
            "gate: remote outputs not brought back: bin/both.txt changed during the run",
            "gate: remote outputs not brought back: bin/new.txt changed during the run",
            PC_CHANGES_KEPT,
        ][..],
        "{outcome:?}"
    );
    assert_eq!(worktree_text(&case, r"bin\both.txt"), "edited during the run");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "edited too");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(pending_marker(&case).exists(), "the marker stays: {outcome:?}");
}

/// The PC's `bin/both.txt` is held open, sharing nothing, from the run call to the run's end: it alone is skipped, the
/// pass stands, and the marker stays for the next run to ask for every output.
#[test]
fn a_pc_output_held_open_is_skipped_and_the_rest_installed() {
    let case = outputs_case("client-outputs-install-in-use", &BIN);
    write(&case, r"bin\both.txt", "pc");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let run = start(client_gate(&case, "out.log", &steps, &BOTH_AND_NEW));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(case.folder().join("bin").join("both.txt"))
        .expect("the file can be held");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();
    drop(held);

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    let skipped = "gate: remote outputs not fully brought back: bin/both.txt is in use or read-only";
    assert!(outcome.stderr.contains(skipped), "{outcome:?}");
    assert!(!outcome.stderr.contains("not brought back:"), "{outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\both.txt"), "pc", "the held file is not overwritten");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "the other file is installed");
    let line = regex::Regex::new(ONE_INSTALLED).expect("the line's pattern");
    assert!(line.is_match(&outcome.stderr), "only the installed file is counted: {outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(pending_marker(&case).exists(), "the marker stays: {outcome:?}");
}

#[test]
fn ctrl_c_during_the_install_says_how_many_files_were_installed() {
    let case = outputs_case("client-outputs-install-ctrl-c", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "install"],
        ..Tuned::default()
    };
    let command = [r".\tool.exe", "write", r"bin\a.txt", "a", "write", r"bin\b.txt", "b"];

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    let line = "gate: remote outputs not brought back: 1 of 2 files were installed before the interrupt";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "no stop: the command had ended");
    assert_eq!(worktree_text(&case, r"bin\a.txt"), "a", "the file moved before the interrupt stays");
    assert!(!case.folder().join("bin").join("b.txt").exists(), "{outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}

/// A first run names the work-folder key, so the second's command can write the builder's work folder, in another
/// case, into the test host's manifest it builds.
#[test]
fn an_installed_test_host_manifest_names_the_worktree() {
    let case = outputs_case("client-outputs-install-rewrite", &BIN);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let cleared = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(cleared.code, Some(0), "{cleared:?}");
    let builder = std::path::absolute(case.folder().join("builder")).expect("the builder root has a full path");
    let work = format!(r"{}\work\{}", builder.display(), key_of(&events(&case)));
    // After a `_`, the path is not one the router rewrites into the work folder: the builder sits in the worktree here.
    let recorded = format!(r"Root_{}\src\App", work.to_uppercase());
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\MvcTestingAppManifest.json", &recorded];

    let outcome = finish(client_gate(&case, "second.log", &second, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let root = std::path::absolute(git_out(&case, &[], &["rev-parse", "--show-toplevel"])).expect("git names the worktree by a full path");
    let expected = format!(r"Root_{}\src\App", root.display());
    assert_eq!(worktree_text(&case, r"bin\MvcTestingAppManifest.json"), expected, "{outcome:?}");
}

/// A gate whose folder is spelled through a junction to the case folder, as it is through a `subst` drive, still names
/// the worktree by git's real spelling in the manifest it installs.
#[test]
fn an_installed_test_host_manifest_names_the_worktree_from_a_junction() {
    let case = outputs_case("client-outputs-install-rewrite-junction", &BIN);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let cleared = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(cleared.code, Some(0), "{cleared:?}");
    let builder = std::path::absolute(case.folder().join("builder")).expect("the builder root has a full path");
    let work = format!(r"{}\work\{}", builder.display(), key_of(&events(&case)));
    let recorded = format!(r"Root_{}\src\App", work.to_uppercase());
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\MvcTestingAppManifest.json", &recorded];
    let junction = Junction::to(&case, &case.folder());
    let mut gate = client_gate(&case, "second.log", &second, &command);
    gate.current_dir(&junction.0);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let root = std::path::absolute(git_out(&case, &[], &["rev-parse", "--show-toplevel"])).expect("git names the worktree by a full path");
    let expected = format!(r"Root_{}\src\App", root.display());
    assert_eq!(worktree_text(&case, r"bin\MvcTestingAppManifest.json"), expected, "{outcome:?}");
}

/// A web project's runtime assets file names the folders it was built from: the install rewrites the builder's work
/// folder to the worktree and the builder's `NuGet` folder to the one this PC's caller names.
#[test]
fn an_installed_runtime_assets_file_names_the_worktree_and_this_pc_s_nuget_folder() {
    let case = outputs_case("client-outputs-install-runtime-assets", &BIN);
    first_run(&case);
    let builder = std::path::absolute(case.folder().join("builder")).expect("the builder root has a full path");
    let work = format!(r"{}\work\{}", builder.display(), key_of(&events(&case)));
    let assets =
        |root: &str, nuget: &str| json!({ "ContentRoots": [format!(r"{root}\wwwroot\"), format!(r"{nuget}\x\1.0\staticwebassets\")] }).to_string();
    install_from_the_box(
        &case,
        "bin/App.staticwebassets.runtime.json",
        &assets(&work, r"C:\Users\b\.nuget\packages"),
    );
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let packages = case.folder().join("pc-packages");
    let mut gate = client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]);
    gate.env("NUGET_PACKAGES", &packages);

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let root = std::path::absolute(git_out(&case, &[], &["rev-parse", "--show-toplevel"])).expect("git names the worktree by a full path");
    let expected = assets(&root.display().to_string(), &packages.display().to_string());
    assert_eq!(worktree_text(&case, r"bin\App.staticwebassets.runtime.json"), expected, "{outcome:?}");
}

/// The coverage collector writes its mapping in UTF-16, unlike the test host's manifest: the install reads it in that
/// encoding, rewrites the builder's work folder to the worktree, and writes it back as UTF-16 with its byte order mark.
#[test]
fn an_installed_utf16_coverage_mapping_names_the_worktree() {
    let case = outputs_case("client-outputs-install-utf16", &BIN);
    first_run(&case);
    let builder = std::path::absolute(case.folder().join("builder")).expect("the builder root has a full path");
    let work = format!(r"{}\work\{}", builder.display(), key_of(&events(&case)));
    // After a `_`, the path is not one the router rewrites into the work folder: the builder sits in the worktree here.
    let recorded = utf16_le(&format!(r"Root_{}\src\App", work.to_uppercase()));
    install_bytes_from_the_box(&case, "bin/.msCoverageSourceRootsMapping_App", &recorded);
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let root = std::path::absolute(git_out(&case, &[], &["rev-parse", "--show-toplevel"])).expect("git names the worktree by a full path");
    let expected = utf16_le(&format!(r"Root_{}\src\App", root.display()));
    let installed = fs::read(case.folder().join("bin").join(".msCoverageSourceRootsMapping_App")).expect("the file is installed");
    assert_eq!(installed, expected, "UTF-16 LE, its BOM kept, the worktree named: {outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(!pending_marker(&case).exists(), "the install completed: {outcome:?}");
}

/// A fetched `.msCoverageSourceRootsMapping_*` whose bytes are not text the install can read is skipped, not installed:
/// the pass stands, the file beside it is installed, the skip is said, and the marker is cleared, since a refetch of the
/// same bytes would be skipped the same way.
#[test]
fn a_coverage_file_that_cannot_be_rewritten_is_skipped_and_the_marker_cleared() {
    let case = outputs_case("client-outputs-install-not-text", &BIN);
    first_run(&case);
    install_bytes_from_the_box(&case, "bin/.msCoverageSourceRootsMapping_App", b"\xEF\xBB\xBF\xFF\xFE");
    install_from_the_box(&case, "bin/x.dll", "built");
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(aged_snapshot_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    assert!(
        outcome.stderr.contains("not fully brought back: bin/.msCoverageSourceRootsMapping_App"),
        "{outcome:?}"
    );
    assert!(
        outcome
            .stderr
            .contains("cannot be rewritten (it is not UTF-8 or UTF-16 with a byte order mark)"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains("not brought back:"), "{outcome:?}");
    assert!(
        !case.folder().join("bin").join(".msCoverageSourceRootsMapping_App").exists(),
        "the unrewritable file is not installed: {outcome:?}"
    );
    assert_eq!(worktree_text(&case, r"bin\x.dll"), "built", "the other file is installed: {outcome:?}");
    let line = regex::Regex::new(ONE_INSTALLED).expect("the line's pattern");
    assert!(line.is_match(&outcome.stderr), "only the installed file is counted: {outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(
        !pending_marker(&case).exists(),
        "a skip a refetch would repeat clears the marker: {outcome:?}"
    );
    // The install counts as whole, so it caches what it moved: the next run reads no file it put in place. The
    // nothing-back record is not observable here, since only a routed dotnet build writes one.
    assert!(
        hashes(&case)["files"].get("bin/x.dll").is_some(),
        "a skip a refetch would repeat still caches what it installed: {outcome:?}"
    );
}

/// `text` as UTF-16 little-endian bytes, the byte order mark first, as the .NET coverage collector writes it.
fn utf16_le(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

/// A run whose snapshot time the seam puts an hour back installs a file and keeps its hash at the stamp the installed
/// file's own handle reads: the next run then takes that hash instead of reading the file.
#[test]
fn an_installed_file_is_cached_at_its_installed_stamp() {
    let case = outputs_case("client-outputs-cached", &BIN);
    first_run(&case);
    install_from_the_box(&case, "bin/x.dll", "built");
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(aged_snapshot_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let installed = case.folder().join("bin").join("x.dll");
    assert_eq!(
        fs::read_to_string(&installed).expect("the built file is installed"),
        "built",
        "{outcome:?}"
    );
    let held = hashes(&case)["files"]
        .get("bin/x.dll")
        .cloned()
        .expect("the install caches what it installed");
    let stamp = fs::metadata(&installed).expect("the installed file is there");
    assert_eq!(held["sha256"], json!(sha256_hex("built")), "the box's hash: {outcome:?}");
    assert_eq!(held["size"], json!(stamp.len()), "the installed file's size: {outcome:?}");
    assert_eq!(
        held["modified"],
        json!(stamp.last_write_time()),
        "the installed file's own stamp: {outcome:?}"
    );
}

/// The builder's outputs hold one content twice and another the PC already holds under another path: the archive packs
/// the first once and the second not at all, and the install makes every path, the copies from the staged member and
/// from the PC's own file.
#[test]
fn a_routed_run_installs_a_deduplicated_archive_with_every_path() {
    let case = outputs_case("client-outputs-deduplicated", &BIN);
    first_run(&case);
    let held = case.folder().join("bin").join("held.txt");
    fs::create_dir_all(held.parent().expect("a file has a folder")).expect("the PC's folder can be made");
    fs::write(&held, "kept").expect("the PC's file can be written");
    install_from_the_box(&case, "bin/a.txt", "same");
    install_from_the_box(&case, "bin/b.txt", "same");
    install_from_the_box(&case, "bin/new.txt", "kept");
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 3 "), "every path is listed: {outcome:?}");
    for (path, text) in [("a.txt", "same"), ("b.txt", "same"), ("new.txt", "kept"), ("held.txt", "kept")] {
        let installed = fs::read_to_string(case.folder().join("bin").join(path)).expect("every path is installed");
        assert_eq!(installed, text, "{path}: {outcome:?}");
    }
    let line = regex::Regex::new(r"(?m)^gate: outputs: 3 file\(s\), ").expect("the line's pattern");
    assert!(line.is_match(&outcome.stderr), "{outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
}

/// The run after an install takes the hash the cache holds at the installed file's stamp, not the file's: a hash
/// planted in the cache changes what the box brings back, where reading the file again would bring nothing.
#[test]
fn a_run_after_an_install_does_not_rehash_what_it_installed() {
    let case = outputs_case("client-outputs-installed-hash", &BIN);
    first_run(&case);
    install_from_the_box(&case, "bin/x.dll", "built");
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let installed = finish(aged_snapshot_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(installed.code, Some(0), "{installed:?}");
    plant(&case, "bin/x.dll", &sha256_hex("sentinel"));
    let third = ssh_steps(&case, "third", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\x.dll", "built"];

    let outcome = finish(client_gate(&case, "third.log", &third, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 1 "),
        "the manifest carried the cache's hash, not the file's: {outcome:?}"
    );
}

/// An install the Ctrl+C stops keeps no hash, not even of the settled file it moved before the interrupt: the seam puts
/// the snapshot time the install stamps it with an hour back, so the interrupt is the only reason it is not kept.
#[test]
fn an_interrupted_install_caches_nothing() {
    let case = outputs_case("client-outputs-install-ctrl-c-cache", &BIN);
    first_run(&case);
    install_from_the_box(&case, "bin/a.txt", "a");
    install_from_the_box(&case, "bin/b.txt", "b");
    let steps = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let extra = [&SNAPSHOT_AN_HOUR_BACK[..], &["--test-remote-interrupt-at", "install"]].concat();
    let tuned = Tuned {
        extra: &extra,
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "second.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "out", "ran there"],
    ));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert_eq!(
        worktree_text(&case, r"bin\a.txt"),
        "a",
        "the file moved before the interrupt stays: {outcome:?}"
    );
    let cache = fs::read_to_string(hashes_file(&case)).map_or(Value::Null, |text| serde_json::from_str(&text).expect("the hash cache is JSON"));
    assert!(cache["files"].get("bin/a.txt").is_none(), "an interrupted install keeps no hash: {cache}");
}
