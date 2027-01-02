//! The outputs manifest, its hash cache and the pending marker.

use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::json;
use std::fs;

use super::client::{
    BIN, BOOTED, BUSY_LINE, HOUR, LOST_LINE, RETRY_LINE, Tuned, backdate, client_gate, client_gate_tuned, fallbacks, finish_with_pid, hashes,
    hashes_file, key_of, outputs_case, own, pending_marker, plant, plant_outputs_from, sha256_hex, written_at,
};
use super::faults::{VOLUME_STEP_VARIABLE, WATCHED_MS, lost_gate, never};
use super::outputs_fixtures::{aged_snapshot_gate, first_run, install_from_the_box};
use super::repo::{HOST, write};
use super::runs::{hold_box_lock, trying_the_folder_once};
use super::toolchains::{PARITY_LINE, box_path_with_dotnet};
use crate::support::{Go, calls, copy_tool, events, finish, log_texts, shown, ssh_steps, start};

/// The PC holds `bin/same.txt` as the command writes it on the builder and `bin/differs.txt` otherwise: only the second
/// comes back, which the box can tell only from the manifest the run call carried on its standard input.
#[test]
fn a_routed_run_sends_its_outputs_manifest() {
    let case = outputs_case("client-outputs-manifest", &BIN);
    write(&case, r"bin\same.txt", "same");
    write(&case, r"bin\differs.txt", "pc");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\same.txt", "same", "write", r"bin\differs.txt", "box"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 1 "), "one file comes back: {outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.contains("gate-remote-outputs: 1 "), "the box's line is in the log: {log}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
    let differs = fs::read_to_string(case.folder().join("bin").join("differs.txt")).expect("the file is there");
    assert_eq!(differs, "box", "the file that came back is installed: {outcome:?}");
    assert!(!pending_marker(&case).exists(), "the outputs step completed: {outcome:?}");
}

#[test]
fn outputs_zero_clears_the_pending_marker() {
    let case = outputs_case("client-outputs-zero", &BIN);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    let marker = pending_marker(&case);
    assert!(marker.exists(), "the marker is written before the run call");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "{outcome:?}");
    assert!(!marker.exists(), "nothing to bring back completes the outputs step: {outcome:?}");
}

/// The first run builds `bin/built.txt` on the builder and fails, so nothing comes back, and the builder's work folder
/// keeps the ignored file. The second run leaves it as it is, so only `OutputsFull` brings it back: the PC holds another.
#[test]
fn a_failing_run_leaves_the_marker_and_the_next_run_sends_outputs_full() {
    let case = outputs_case("client-outputs-full", &BIN);
    write(&case, r"bin\built.txt", "pc");
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let failed = finish(client_gate(
        &case,
        "first.log",
        &first,
        &[r".\tool.exe", "write", r"bin\built.txt", "box", "exit", "3"],
    ));
    assert_eq!(failed.code, Some(3), "{failed:?}");
    assert!(!failed.stderr.contains("gate-remote-outputs:"), "a failing run packs nothing: {failed:?}");
    assert!(pending_marker(&case).exists(), "a failing run leaves the marker: {failed:?}");
    // The record names the builder the next run goes to, so the marker alone makes it full: a worktree with no record
    // sends full on its first run whether a marker is there or not.
    plant_outputs_from(&case, HOST);
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 1 "),
        "the file this run left alone comes back: {outcome:?}"
    );
}

/// A routed run with output globs that the parity check refuses is refused before the push, so the builder's work
/// folder is never reached: it must leave no outputs pending marker, which would make the next run of the worktree ask
/// for every output that differs from the PC's (`OutputsFull`). That next run carries the PC's manifest as `Outputs`: a
/// file under the globs the builder's work folder held from an earlier run and this run leaves alone comes back only
/// under `OutputsFull`, so it stays where it is.
#[test]
fn a_parity_refusal_leaves_no_outputs_pending_marker_and_the_next_run_sends_outputs() {
    let case = outputs_case("client-outputs-parity-refusal", &BIN);
    write(&case, "global.json", r#"{"sdk": {"version": "999.0.100"}}"#);
    write(&case, "src/App/App.csproj", "<Project />\n");
    write(&case, r"bin\left.txt", "pc");
    let refused_steps = ssh_steps(&case, "refused", &["ok"]);
    let mut refused_gate = client_gate(&case, "refused.log", &refused_steps, &[r".\tool.exe", "out", "ran here"]);
    refused_gate.env("PATH", box_path_with_dotnet(&case, &["8.0.404"]));

    let (pid, refused) = finish_with_pid(refused_gate);

    assert_eq!(refused.code, Some(0), "the run here passed: {refused:?}");
    assert_eq!(fallbacks(&own(&case, pid)), ["parity"], "{refused:?}");
    assert!(refused.stderr.contains(PARITY_LINE), "{refused:?}");
    assert_eq!(calls(&refused_steps), ["preflight"], "the preflight alone reached the builder");
    // Read now and asserted at the end, so the red case shows the marker the refusal leaves and the run it makes.
    let refused_left_the_marker = pending_marker(&case).exists();
    // The builder's work folder keeps an earlier run's build output, as `hold_box_lock` and `plant_back` stand in for
    // an earlier run's files on the builder: the next run leaves it alone, and only the pre-command listing tells such
    // a file from one the run made.
    let key = key_of(&events(&case));
    // The record names the builder the next run goes to, so the run is held to the marker alone: a worktree with no
    // record sends full on its first run.
    plant_outputs_from(&case, HOST);
    write(&case, &format!(r"builder\work\{key}\bin\left.txt"), "box");
    let served_steps = ssh_steps(&case, "served", &["ok", "ok", "ok"]);
    let mut served_gate = client_gate(&case, "served.log", &served_steps, &[r".\tool.exe", "out", "ran there"]);
    served_gate.env("PATH", box_path_with_dotnet(&case, &["999.0.100"]));

    let outcome = finish(served_gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate-remote-outputs: 1 "),
        "the file this run left alone comes back only under OutputsFull: {outcome:?}"
    );
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 0"),
        "the run brought nothing back: {outcome:?}"
    );
    assert!(!refused_left_the_marker, "a parity refusal leaves no marker: {refused:?}");
}

/// A routed run saves the hash of each file under its globs last written well before it: one line in the state root, no
/// temporary file left beside it. A file written ahead of the run's start is not saved, and one the run brought back
/// holds the hash of the file the outputs step put in place, not the PC's hash of the file it replaced. The builder's
/// file was written after a first run named its work folder, and the seam puts the run's snapshot time, which the
/// install stamps it with, an hour back, so the install keeps its hash; the pending marker has the box bring it back
/// though the run did not write it.
#[test]
fn a_routed_run_saves_the_hashes_of_its_stable_files() {
    let case = outputs_case("client-hashes-saved", &BIN);
    write(&case, r"bin\same.txt", "same");
    write(&case, r"bin\differs.txt", "pc");
    write(&case, r"bin\ahead.txt", "ahead");
    backdate(&case, r"bin\same.txt", HOUR);
    backdate(&case, r"bin\differs.txt", HOUR);
    written_at(&case, r"bin\ahead.txt", SystemTime::now() + HOUR);
    first_run(&case);
    install_from_the_box(&case, "bin/differs.txt", "box");
    fs::write(pending_marker(&case), "").expect("the pending marker can be made");
    let steps = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\same.txt", "same"];

    let outcome = finish(aged_snapshot_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 1 "), "one file comes back: {outcome:?}");
    let text = fs::read_to_string(hashes_file(&case)).expect("the hash cache was saved");
    assert!(text.ends_with('\n') && text.matches('\n').count() == 1, "one line: {text}");
    let files = &hashes(&case)["files"];
    assert_eq!(files["bin/same.txt"]["size"], 4, "{text}");
    assert_eq!(files["bin/same.txt"]["sha256"], sha256_hex("same"), "{text}");
    assert_eq!(
        files["bin/differs.txt"]["sha256"],
        sha256_hex("box"),
        "the file the outputs step put in place: {text}"
    );
    assert!(files.get("bin/ahead.txt").is_none(), "a file written ahead of the run: {text}");
    let temps: Vec<PathBuf> = fs::read_dir(case.root().join("remote"))
        .expect("the state root's remote folder can be listed")
        .map(|entry| entry.expect("an entry can be read").path())
        .filter(|path| path.extension().is_some_and(|kind| kind.eq_ignore_ascii_case("tmp")))
        .collect();
    assert_eq!(temps, Vec::<PathBuf>::new(), "no temporary file is left");
}

/// The second run takes the PC's hash of a file whose size and last write match the saved ones from the cache, not
/// from the file: a cache saying the PC holds what the builder writes makes the box bring nothing back.
#[test]
fn a_second_run_uses_the_cached_hash_not_the_file() {
    let case = outputs_case("client-hashes-used", &BIN);
    write(&case, r"bin\differs.txt", "pc");
    backdate(&case, r"bin\differs.txt", HOUR);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let seeded = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(seeded.code, Some(0), "{seeded:?}");
    plant(&case, "bin/differs.txt", &sha256_hex("box"));
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(
        &case,
        "second.log",
        &second,
        &[r".\tool.exe", "write", r"bin\differs.txt", "box"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 0"),
        "the manifest carried the cached hash: {outcome:?}"
    );
    let differs = fs::read_to_string(case.folder().join("bin").join("differs.txt")).expect("the file is there");
    assert_eq!(differs, "pc", "{outcome:?}");
}

/// A file whose size or last write differs from the saved stamp is read again, its cached hash not taken: with the
/// cache saying the PC holds what the builder writes, both files still come back.
#[test]
fn a_rewritten_file_is_hashed_again() {
    let case = outputs_case("client-hashes-stale", &BIN);
    write(&case, r"bin\longer.txt", "pc");
    write(&case, r"bin\older.txt", "pc");
    backdate(&case, r"bin\longer.txt", HOUR);
    backdate(&case, r"bin\older.txt", HOUR);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let seeded = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(seeded.code, Some(0), "{seeded:?}");
    plant(&case, "bin/longer.txt", &sha256_hex("box"));
    plant(&case, "bin/older.txt", &sha256_hex("box"));
    write(&case, r"bin\longer.txt", "pc!");
    backdate(&case, r"bin\longer.txt", HOUR);
    backdate(&case, r"bin\older.txt", 2 * HOUR);
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\longer.txt", "box", "write", r"bin\older.txt", "box"];

    let outcome = finish(client_gate(&case, "second.log", &second, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 2 "), "both files come back: {outcome:?}");
    for name in ["longer.txt", "older.txt"] {
        let text = fs::read_to_string(case.folder().join("bin").join(name)).expect("the file is there");
        assert_eq!(text, "box", "{name}: {outcome:?}");
    }
}

/// A hash cache that is not an outputs manifest counts as empty, says nothing, and the run saves a good one over it,
/// even one that keeps no hash: the only file under the globs is written ahead of the run.
#[test]
fn a_corrupt_hashes_file_is_ignored_and_replaced() {
    let case = outputs_case("client-hashes-corrupt", &BIN);
    write(&case, r"bin\ahead.txt", "ahead");
    written_at(&case, r"bin\ahead.txt", SystemTime::now() + HOUR);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let seeded = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(seeded.code, Some(0), "{seeded:?}");
    assert!(
        !hashes_file(&case).exists(),
        "a run that keeps no hash saves no cache over none: {seeded:?}"
    );
    fs::write(hashes_file(&case), "not json").expect("the hash cache can be spoiled");
    let second = ssh_steps(&case, "second", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "{outcome:?}");
    assert!(!outcome.stderr.contains("outputs-hashes"), "the cache is not said: {outcome:?}");
    assert_eq!(hashes(&case)["files"], json!({}), "{outcome:?}");
}

/// While the pending marker stands the manifest still takes a file's hash from the cache at a matching stamp, exactly
/// as a manifest without the marker does: a cache saying the PC holds what the builder writes makes the box bring
/// nothing back, so the file stays as the PC wrote it.
#[test]
fn a_pending_marker_s_manifest_takes_its_hashes_from_the_cache() {
    let case = outputs_case("client-hashes-full", &BIN);
    write(&case, r"bin\differs.txt", "pc");
    backdate(&case, r"bin\differs.txt", HOUR);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let seeded = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(seeded.code, Some(0), "{seeded:?}");
    plant(&case, "bin/differs.txt", &sha256_hex("box"));
    fs::write(pending_marker(&case), "").expect("the pending marker can be made");
    install_from_the_box(&case, "bin/differs.txt", "box");
    let second = ssh_steps(&case, "second", &["ok", "ok"]);
    let command = [r".\tool.exe", "out", "ran there"];

    let outcome = finish(client_gate(&case, "second.log", &second, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 0"),
        "the manifest carried the cached hash: {outcome:?}"
    );
    let differs = fs::read_to_string(case.folder().join("bin").join("differs.txt")).expect("the file is there");
    assert_eq!(differs, "pc", "{outcome:?}");
}

/// A build that fails saves no hash cache, not even the hash of a settled file it read before the file it could not.
#[test]
fn a_manifest_that_cannot_be_built_saves_no_hashes() {
    let case = outputs_case("client-hashes-unbuilt", &BIN);
    write(&case, r"bin\kept.txt", "kept");
    write(&case, r"bin\locked.txt", "pc");
    backdate(&case, r"bin\kept.txt", HOUR);
    backdate(&case, r"bin\locked.txt", HOUR);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(case.folder().join("bin").join("locked.txt"))
        .expect("the file can be held");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));
    drop(held);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome.stderr.contains("the manifest could not be built: "),
        "the build failed: {outcome:?}"
    );
    assert!(!hashes_file(&case).exists(), "no cache is saved: {outcome:?}");
}

/// A run whose build finds every file as the cache holds it does not write the cache again: the file keeps the last
/// write the test gave it.
#[test]
fn a_run_that_changes_no_hash_leaves_the_cache_file_alone() {
    let case = outputs_case("client-hashes-unchanged", &BIN);
    write(&case, r"bin\same.txt", "same");
    backdate(&case, r"bin\same.txt", HOUR);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let seeded = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(seeded.code, Some(0), "{seeded:?}");
    let path = hashes_file(&case);
    let saved = fs::read_to_string(&path).expect("the first run saves the cache");
    fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_modified(SystemTime::now() - HOUR))
        .expect("the cache's last write can be set");
    let aged = fs::metadata(&path).and_then(|held| held.modified()).expect("the cache's last write");
    let second = ssh_steps(&case, "second", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let now = fs::metadata(&path).and_then(|held| held.modified()).expect("the cache's last write");
    assert_eq!(now, aged, "the cache is not written again: {outcome:?}");
    assert_eq!(fs::read_to_string(&path).expect("the cache can be read"), saved, "{outcome:?}");
}

/// The hash cache is saved once the manifest is built, whatever the run's end: a failing run leaves it beside the
/// pending marker, and the next run's `OutputsFull` still brings back the file that run left alone.
#[test]
fn a_failed_run_still_leaves_the_pcs_valid_hashes() {
    let case = outputs_case("client-hashes-failed", &BIN);
    write(&case, r"bin\built.txt", "pc");
    backdate(&case, r"bin\built.txt", HOUR);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let failed = finish(client_gate(
        &case,
        "first.log",
        &first,
        &[r".\tool.exe", "write", r"bin\built.txt", "box", "exit", "3"],
    ));
    assert_eq!(failed.code, Some(3), "{failed:?}");
    assert!(pending_marker(&case).exists(), "a failing run leaves the marker: {failed:?}");
    assert_eq!(hashes(&case)["files"]["bin/built.txt"]["sha256"], sha256_hex("pc"), "{failed:?}");
    // The record names the builder the next run goes to, so the marker alone makes it full: a worktree with no record
    // sends full on its first run whether a marker is there or not.
    plant_outputs_from(&case, HOST);
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 1 "),
        "the file this run left alone comes back: {outcome:?}"
    );
    let built = fs::read_to_string(case.folder().join("bin").join("built.txt")).expect("the file is there");
    assert_eq!(built, "box", "{outcome:?}");
}

/// A file gone from the worktree drops out of the hash cache at its next save.
#[test]
fn a_deleted_file_drops_out_of_the_hashes() {
    let case = outputs_case("client-hashes-deleted", &BIN);
    write(&case, r"bin\same.txt", "same");
    write(&case, r"bin\kept.txt", "kept");
    backdate(&case, r"bin\same.txt", HOUR);
    backdate(&case, r"bin\kept.txt", HOUR);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let seeded = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(seeded.code, Some(0), "{seeded:?}");
    assert!(hashes(&case)["files"].get("bin/same.txt").is_some(), "the first run saves it: {seeded:?}");
    fs::remove_file(case.folder().join("bin").join("same.txt")).expect("the file can be removed");
    let second = ssh_steps(&case, "second", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let files = &hashes(&case)["files"];
    assert!(files.get("bin/same.txt").is_none(), "{files}");
    assert_eq!(files["bin/kept.txt"]["sha256"], sha256_hex("kept"), "{files}");
}

/// Three worktrees: a run the box refuses, as `a_refused_run_call_syncs_nothing_back` does once a first run named the
/// key; one the watchdog kills; and one whose connection is lost.
#[test]
fn a_refused_killed_or_lost_run_leaves_the_marker() {
    let refused = outputs_case("client-outputs-refused", &BIN);
    let first = ssh_steps(&refused, "first", &["ok", "ok"]);
    let cleared = finish(client_gate(&refused, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(cleared.code, Some(0), "{cleared:?}");
    let marker = pending_marker(&refused);
    assert!(!marker.exists(), "the first run brought nothing back: {cleared:?}");
    let held = hold_box_lock(&refused, &key_of(&events(&refused)));
    let second = ssh_steps(&refused, "second", &["ok", "ok"]);
    let gate = client_gate(&refused, "second.log", &second, &[r".\tool.exe", "out", "ran here"]);
    let outcome = finish(trying_the_folder_once(gate));
    drop(held);
    assert!(outcome.stderr.contains(BUSY_LINE), "{outcome:?}");
    assert!(marker.exists(), "a refused run leaves the marker: {outcome:?}");

    let killed = outputs_case("client-outputs-killed", &BIN);
    let steps = ssh_steps(&killed, "ssh", &["ok", &format!("hold {}", never(&killed)), "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "run", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(&killed, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]);
    gate.env(VOLUME_STEP_VARIABLE, "ok");
    let outcome = finish(gate);
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(pending_marker(&killed).exists(), "a killed run leaves the marker: {outcome:?}");

    let lost = outputs_case("client-outputs-lost", &BIN);
    let booted = format!("boot {BOOTED}");
    let steps = ssh_steps(&lost, "ssh", &[&booted, "drop", "ok", &booted]);
    let outcome = finish(lost_gate(&lost, "local", &steps, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert!(pending_marker(&lost).exists(), "a lost run leaves the marker: {outcome:?}");
}

#[test]
fn a_run_whose_worktree_changed_says_outputs_were_not_brought_back() {
    let case = outputs_case("client-outputs-worktree-changed", &BIN);
    write(&case, "a.txt", "before\n");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, "made-on-box.txt", "after\n");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let line = "gate: remote outputs not brought back: the remote changes were not applied";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(
        pending_marker(&case).exists(),
        "the box packed nothing, but the run did not pass: {outcome:?}"
    );
}

/// The PC's `bin/locked.txt` is held open, sharing nothing, while the run hashes it.
#[test]
fn a_manifest_that_cannot_be_built_still_runs_and_fails_a_pass() {
    let case = outputs_case("client-outputs-unbuilt", &BIN);
    write(&case, r"bin\locked.txt", "pc");
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(case.folder().join("bin").join("locked.txt"))
        .expect("the file can be held");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));
    drop(held);

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "the run still runs: {outcome:?}");
    let line = "gate: remote outputs not brought back: the manifest could not be built: ";
    assert!(outcome.stderr.contains(line) && outcome.stderr.contains("locked.txt"), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate-remote-outputs:"), "no globs were sent: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(pending_marker(&case).exists(), "the marker is still written: {outcome:?}");
}

/// The command prints `gate-remote-outputs: 0` on both its streams, then builds a file the PC lacks, so the box's own
/// line, naming its archive, comes last.
#[test]
fn a_forged_outputs_line_from_the_command_is_not_accepted() {
    let case = outputs_case("client-outputs-forged", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let forged = "gate-remote-outputs: 0";
    let command = [r".\tool.exe", "err", forged, "out", forged, "write", r"bin\new.txt", "built"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains(forged), "the command's line is passed on: {outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 1 "), "the box's own line: {outcome:?}");
    let installed = fs::read_to_string(case.folder().join("bin").join("new.txt"));
    assert_eq!(installed.ok().as_deref(), Some("built"), "only the box's last line counts: {outcome:?}");
}

/// The stand-in writes `gate-remote-outputs: 0` on standard output once the box has said its own line on standard error.
#[test]
fn an_outputs_line_on_stdout_after_the_box_is_ignored() {
    let case = outputs_case("client-outputs-stdout", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok-then-out gate-remote-outputs: 0", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 1 "), "the box's own line: {outcome:?}");
    assert!(outcome.stdout.contains("gate-remote-outputs: 0"), "the stand-in's line: {outcome:?}");
    let installed = fs::read_to_string(case.folder().join("bin").join("new.txt"));
    assert_eq!(
        installed.ok().as_deref(),
        Some("built"),
        "a line on standard output never counts: {outcome:?}"
    );
}

/// A dotnet `--no-build` command brings no outputs back, though its repo has globs and it builds a file under them, and
/// leaves the pending marker for the outputs it left on the builder.
#[test]
fn a_no_build_command_sends_no_manifest() {
    let case = outputs_case("client-outputs-no-build", &BIN);
    copy_tool(&case, "dotnet.exe");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let command = [
        r".\dotnet.exe",
        "test",
        "out",
        "ran there",
        "write",
        r"bin\new.txt",
        "built",
        "--no-build",
        "argv",
    ];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line.starts_with("-p:PathMap=")),
        "the box's build gets the path map, printed after argv: {outcome:?}"
    );
    assert!(
        outcome.stderr.contains("gate: outputs: bins not brought back for a --no-build command"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains("gate-remote-outputs:"), "no globs were sent: {outcome:?}");
    assert!(!outcome.stderr.contains("gate: remote outputs not brought back"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
}

/// The run call runs nothing and exits 0 (`exit 0`), so no box says an outputs line.
#[test]
fn a_pass_without_an_outputs_line_fails() {
    let case = outputs_case("client-outputs-no-line", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "exit 0"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let line = "gate: remote outputs not brought back: the box printed no 'gate-remote-outputs: <n> <archive>' line";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(outcome.stderr.matches("gate: remote outputs not brought back").count(), 1, "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(pending_marker(&case).exists(), "the marker stays: {outcome:?}");
}

/// The run call's first attempt fails before the banner; the second is fed the manifest again, so the PC's identical
/// `bin/same.txt` stays out of the archive and only `bin/differs.txt` comes back.
#[test]
fn a_pre_banner_retry_feeds_the_manifest_again() {
    let case = outputs_case("client-outputs-retry", &BIN);
    write(&case, r"bin\same.txt", "same");
    write(&case, r"bin\differs.txt", "pc");
    let steps = ssh_steps(&case, "ssh", &["ok", "fail-banner", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\same.txt", "same", "write", r"bin\differs.txt", "box"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 1, "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 1 "), "one file comes back: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "run", "outputs"]);
}
