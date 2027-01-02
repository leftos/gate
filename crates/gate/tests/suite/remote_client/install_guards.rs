//! A fetch or archive that fails or is refused: nothing it should not write is installed.

use std::path::PathBuf;

use std::fs;

use super::client::{BIN, RETRY_LINE, Tuned, client_gate, client_gate_tuned, key_of, outputs_case, pending_marker, plant_outputs_from, sha256_hex};
use super::faults::{
    CONTROL_C_EXIT, STALLED_LINE, TRANSFER_RETRY, WATCHED_MS, builder_stuck_line, builder_stuck_lines, finished_on_a_wedged_volume, made_but_maybe,
    never, verdict,
};
use super::outputs_fixtures::{
    FETCH_STOPPED_LINE, ONE_INSTALLED, WRITE_BUILT, box_output_archive, crafted_archive, failing_with_a_report, fetch_stopped_at, fetched_archives,
    named_archive, outputs_leftovers, reports_case, worktree_text,
};
use super::repo::{HOST, write};
use crate::support::{Case, Go, Outcome, calls, events, finish, git, shown, ssh_steps, start};

/// Runs `command` on `case`, whose outputs call sends a few bytes, then nothing, on a builder whose work volume
/// check finds its write stuck, and asserts that it ends as such a fetch does on any builder: 124 and `stalled` with its STALLED
/// line, then the line starting `not_back`, then the builder's line, once; one fetch and one check.
fn fetch_stopped_on_a_wedged_volume(case: &Case, command: &[&str], not_back: &str) {
    let steps = ssh_steps(case, "ssh", &["ok", "ok", &format!("bytes-hold 100 {}", never(case))]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "outputs", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let gate = client_gate_tuned(case, "out.log", &steps, &tuned, command);

    let outcome = finished_on_a_wedged_volume(case, gate, "");

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(case), "stalled", "{outcome:?}");
    assert_eq!(builder_stuck_lines(&outcome), 1, "{outcome:?}");
    let stalled = outcome.stderr.find(STALLED_LINE);
    let stopped = outcome.stderr.find(not_back);
    let stuck = outcome.stderr.find(&builder_stuck_line());
    assert!(
        stalled.is_some() && stalled < stopped && stopped < stuck,
        "the fetch's own lines, then the builder's: {outcome:?}"
    );
    let made = calls(&steps);
    assert!(
        made_but_maybe(&made, &["preflight", "run", "outputs", "volume"], "outputs"),
        "one fetch, then the volume check: {made:?}"
    );
    assert!(pending_marker(case).exists(), "{outcome:?}");
}

#[test]
fn a_passing_run_s_fetch_stopped_on_a_wedged_volume_names_the_builder_after_its_own_lines() {
    let case = outputs_case("client-outputs-fetch-wedged", &BIN);

    fetch_stopped_on_a_wedged_volume(&case, &WRITE_BUILT, FETCH_STOPPED_LINE);
}

#[test]
fn a_failing_run_s_fetch_stopped_on_a_wedged_volume_names_the_builder_after_its_own_lines() {
    let case = reports_case("client-outputs-failing-reports-wedged");
    let not_back = "gate: the failed run's test reports not brought back: the fetch was stopped by the watchdog";

    fetch_stopped_on_a_wedged_volume(&case, &failing_with_a_report(), not_back);
}

#[test]
fn ctrl_c_during_the_fetch_ends_as_an_interrupt() {
    let case = outputs_case("client-outputs-fetch-ctrl-c", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("bytes-hold 100 {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "outputs"],
        ..Tuned::default()
    };
    let command = [r".\tool.exe", "write", r"bin\new.txt", "built"];

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    // The interrupt comes once the outputs call wrote its first byte, by when the stand-in has logged its call.
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "no stop: the command had ended");
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new(), "the partial archive is removed");
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}

/// Each of the outputs call's three attempts is made again before the banner until its own retries run out: the run
/// that passed ends TRANSFER FAILED.
#[test]
fn a_fetch_dropped_before_any_byte_ends_transfer_failed_once_every_retry_ran_out() {
    let case = outputs_case("client-outputs-fetch-banner", &BIN);
    let mut all = vec!["ok", "ok"];
    all.extend(["fail-banner"; 12]);
    let steps = ssh_steps(&case, "ssh", &all);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(74), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 9, "{outcome:?}");
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 2, "{outcome:?}");
    let mut expected = vec!["preflight", "run"];
    expected.extend(["outputs"; 12]);
    assert_eq!(calls(&steps), expected);
    let line = "gate: TRANSFER FAILED: the command exited 0 on builder; remote outputs not brought back: Connection timed out \
                during banner exchange";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new(), "nothing is left of any attempt");
    assert!(pending_marker(&case).exists(), "{outcome:?}");
    assert_eq!(verdict(&case), "transfer-failed");
}

/// The stand-in passes 8 bytes of the stream, then exits 255 as a connection dropped mid-stream does: the box still
/// holds its archive, so the call is made again after the pause and brings the outputs back whole.
#[test]
fn a_passing_run_whose_outputs_fetch_fails_once_retries_it_and_brings_them_back() {
    let case = outputs_case("client-outputs-fetch-retried", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "bytes-exit 8 255", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains(RETRY_LINE), "no pre-banner retry: {outcome:?}");
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 1, "{outcome:?}");
    let retry = "gate: bringing the results back from builder failed (remote outputs not brought back: the outputs call \
                 failed (status 255)); trying again (1 of 2)";
    assert!(outcome.stderr.contains(retry), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs", "outputs"]);
    let installed = fs::read_to_string(case.folder().join("bin").join("new.txt"));
    assert_eq!(installed.ok().as_deref(), Some("built"), "{outcome:?}");
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new(), "no archive is left");
}

/// The outputs call exits 1 with an error line of its own, no failure of ssh's: it is not made again, and the run that
/// passed fails as before.
#[test]
fn a_fetch_failure_that_is_not_ssh_s_is_not_retried() {
    let case = outputs_case("client-outputs-fetch-not-ssh", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "say-exit 1 fatal: the archive cannot be read"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    assert!(!outcome.stderr.contains(TRANSFER_RETRY), "{outcome:?}");
    assert!(!outcome.stderr.contains("TRANSFER FAILED"), "{outcome:?}");
    let line = "gate: remote outputs not brought back: fatal: the archive cannot be read";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
    assert_eq!(verdict(&case), "failed");
}

/// The outputs call sends a few bytes, then nothing, past the transfer ceiling `--test-remote-watch-call outputs` gives
/// it alone.
#[test]
fn an_outputs_fetch_past_its_transfer_ceiling_is_transfer_timed_out() {
    let case = outputs_case("client-outputs-fetch-ceiling", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("bytes-hold 100 {}", never(&case))]);
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "outputs", "--test-remote-timeout-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let command = [r".\tool.exe", "write", r"bin\new.txt", "built"];

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let line = "gate: TRANSFER TIMED OUT after 1 s fetching the outputs";
    let timed_out = outcome.stderr.find(line).expect("the TRANSFER TIMED OUT line");
    let stopped = fetch_stopped_at(&outcome.stderr, 100);
    assert!(timed_out < stopped, "the kill line comes first: {outcome:?}");
    assert_eq!(verdict(&case), "transfer-timed-out");
    let made = calls(&steps);
    assert!(made_but_maybe(&made, &["preflight", "run", "outputs"], "outputs"), "no stop: {made:?}");
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new(), "the partial archive is removed");
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}

/// The outputs call writes a standard error line past 64 KiB: a cut, but not the watchdog's.
#[test]
fn an_outputs_call_with_a_line_past_the_cap_fails_a_pass() {
    let case = outputs_case("client-outputs-fetch-long-line", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "flood 70000"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let line = "gate: remote outputs not brought back: the outputs call sent a line longer than 64 KiB";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("TIMED OUT") && !outcome.stderr.contains("STALLED"),
        "{outcome:?}"
    );
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new(), "the empty archive file is removed");
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}

/// What the fetch wrote, ending 0, is no archive at all: the install cannot open it.
#[test]
fn a_garbage_fetch_cannot_be_opened_and_fails_a_pass() {
    let case = outputs_case("client-outputs-fetch-garbage", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "garbage 64"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let name = named_archive(&outcome.stderr);
    let line = format!("gate: remote outputs not brought back: the outputs archive {name} cannot be opened: ");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert!(!case.folder().join("bin").join("new.txt").exists(), "nothing is installed");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(pending_marker(&case).exists(), "{outcome:?}");
}

/// A `.tar.zst` outputs archive holding one symlink member `path` and the `.gate-outputs.json` list agreeing with an
/// empty file, as a hostile builder would send: the reader refuses a member that is not a file, for what it is.
fn crafted_link_archive(path: &str) -> Vec<u8> {
    let list = format!(r#"[{{"path":"{path}","size":0,"sha256":"{}"}}]"#, sha256_hex(""));
    let mut tar = tar::Builder::new(Vec::new());
    let members: [(&str, tar::EntryType, &[u8]); 2] = [
        (path, tar::EntryType::Symlink, &b""[..]),
        (".gate-outputs.json", tar::EntryType::Regular, list.as_bytes()),
    ];
    for (name, kind, data) in members {
        let mut header = tar::Header::new_gnu();
        header.as_gnu_mut().expect("a GNU header").name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_entry_type(kind);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_link_name("bin/target").expect("the link's target is set");
        header.set_cksum();
        tar.append(&header, data).expect("the member can be appended");
    }
    zstd::encode_all(&tar.into_inner().expect("the tar ends")[..], 3).expect("the tar compresses")
}

/// A hostile builder's archive carries a root `.lfsconfig`, which a sync-back never writes: the install refuses it, so
/// nothing of it reaches the worktree, the run becomes 1, and the refusal, decided by the archive's own members, clears
/// the pending marker, as the worktree's outputs came back whole from the run's builder before.
#[test]
fn an_archive_member_that_is_an_lfsconfig_is_refused_by_the_install() {
    let case = outputs_case("client-outputs-lfsconfig", &["**"]);
    plant_outputs_from(&case, HOST);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\a.txt", "built"]));
    run.wait_until("the outputs call", || calls(&steps).len() == 3);
    // The box's own archive is swapped for one carrying the `.lfsconfig`, before the call reads it.
    fs::write(box_output_archive(&case), crafted_archive(".lfsconfig", "lfs")).expect("the archive can be replaced");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let line = "gate: remote outputs not brought back: the archive member .lfsconfig is not under the output globs";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(!case.folder().join(".lfsconfig").exists(), "nothing of it is installed: {outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(
        !pending_marker(&case).exists(),
        "a refusal of the archive's own members clears the marker: {outcome:?}"
    );
}

/// A refusal the archive's own members decide still ends the run 1, but leaves the pending marker cleared where the
/// worktree's outputs came back whole from the run's builder before, so the next routed run of the worktree sends its
/// normal manifest: a file the builder's work folder holds from an earlier run that this run leaves alone comes back
/// only under `OutputsFull`, and so it stays where it is.
#[test]
fn a_refused_install_of_a_member_outside_the_globs_clears_the_pending_marker() {
    let case = outputs_case("client-outputs-refusal-marker", &BIN);
    write(&case, r"bin\left.txt", "pc");
    plant_outputs_from(&case, HOST);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\a.txt", "built"]));
    run.wait_until("the outputs call", || calls(&steps).len() == 3);
    fs::write(box_output_archive(&case), crafted_archive(".lfsconfig", "lfs")).expect("the archive can be replaced");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let line = "gate: remote outputs not brought back: the archive member .lfsconfig is not under the output globs";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(
        !pending_marker(&case).exists(),
        "a refusal of the archive's own members clears the marker: {outcome:?}"
    );
    // The run refused its archive whole, so the PC keeps no `bin/a.txt`; the builder's work folder, which holds it, gains
    // a file an earlier run built and this run leaves alone.
    let key = key_of(&events(&case));
    write(&case, &format!(r"builder\work\{key}\bin\left.txt"), "box");
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 1 "),
        "the file only this run's own delta holds comes back: {outcome:?}"
    );
    assert_eq!(
        worktree_text(&case, r"bin\left.txt"),
        "pc",
        "the file only a full send would bring back stays: {outcome:?}"
    );
}

/// A builder's archive carries a member that is not a file: the install's reader refuses it for what it is, so the run
/// becomes 1, nothing of it is installed, and the refusal clears the pending marker, as the worktree's outputs came back
/// whole from the run's builder before.
#[test]
fn an_archive_with_a_link_member_is_refused_and_the_pending_marker_cleared() {
    let case = outputs_case("client-outputs-link", &BIN);
    plant_outputs_from(&case, HOST);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\a.txt", "built"]));
    run.wait_until("the outputs call", || calls(&steps).len() == 3);
    fs::write(box_output_archive(&case), crafted_link_archive("bin/link")).expect("the archive can be replaced");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let refused = "cannot be opened: the outputs archive member 'bin/link' is not a file";
    assert!(outcome.stderr.contains(refused), "{outcome:?}");
    assert!(
        !case.folder().join("bin").join("link").exists(),
        "nothing of it is installed: {outcome:?}"
    );
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(
        !pending_marker(&case).exists(),
        "a refusal of the archive's own members clears the marker: {outcome:?}"
    );
}

/// A builder's archive arrives cut short: the install cannot read the stream, a fault a refetch may clear, so the run
/// becomes 1 and the pending marker stays for the next run's full send.
#[test]
fn a_truncated_archive_keeps_the_pending_marker() {
    let case = outputs_case("client-outputs-cut", &BIN);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\a.txt", "built"]));
    run.wait_until("the outputs call", || calls(&steps).len() == 3);
    let whole = crafted_archive("bin/a.txt", "box");
    fs::write(box_output_archive(&case), &whole[..whole.len() / 2]).expect("the archive can be cut short");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    assert!(outcome.stderr.contains("cannot be opened: "), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("is not a file"),
        "the stream, not a member, is what failed: {outcome:?}"
    );
    assert!(
        pending_marker(&case).exists(),
        "a fault a refetch may clear keeps the marker: {outcome:?}"
    );
}

/// A routed run, the gate given `extra` before the command, whose PC's `bin/kept.txt` (`pc`) is committed though `bin/`
/// is ignored, and whose box's archive is swapped, before the outputs call reads it, for one carrying `bin/kept.txt` as
/// `box`; its case and outcome.
fn tracked_member_run(name: &str, extra: &[&str]) -> (Case, Outcome) {
    let case = outputs_case(name, &BIN);
    write(&case, r"bin\kept.txt", "pc");
    git(&case, &["add", "--force", "bin/kept.txt"]);
    git(&case, &["commit", "--quiet", "-m", "check in an output"]);
    let outcome = swapped_archive_run(&case, extra, "bin/kept.txt");
    (case, outcome)
}

/// A routed run of `case`, the gate given `extra` before the command, whose box's archive is swapped, before the
/// outputs call reads it, for one carrying `member` as `box`.
fn swapped_archive_run(case: &Case, extra: &[&str], member: &str) -> Outcome {
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(case, "ssh", &["ok", "ok", &format!("hold {}", shown(go.path()))]);
    let tuned = Tuned { extra, ..Tuned::default() };
    let run = start(client_gate_tuned(
        case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "write", r"bin\new.txt", "built"],
    ));
    run.wait_until("the outputs call", || calls(&steps).len() == 3);
    fs::write(box_output_archive(case), crafted_archive(member, "box")).expect("the archive can be replaced");
    fs::write(go.path(), "").expect("the go file can be made");
    run.finish()
}

/// The PC's index holds a submodule `lib`, never initialised (a gitlink and an empty folder), whose files no index the
/// install reads lists: a member under it is not installed.
#[test]
fn an_archive_member_under_a_submodule_is_not_installed() {
    let case = outputs_case("client-outputs-submodule", &BIN);
    fs::create_dir_all(case.folder().join("lib")).expect("the submodule's folder can be made");
    let gitlink = format!("160000,{},lib", "1".repeat(40));
    git(&case, &["update-index", "--add", "--cacheinfo", &gitlink]);
    git(&case, &["commit", "--quiet", "-m", "add a submodule"]);

    let outcome = swapped_archive_run(&case, &[], "lib/bin/a.txt");

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    let skipped = "gate: remote outputs not fully brought back: lib/bin/a.txt is tracked by git";
    assert!(outcome.stderr.contains(skipped), "{outcome:?}");
    assert!(!case.folder().join("lib").join("bin").exists(), "nothing is installed: {outcome:?}");
    assert!(pending_marker(&case).exists(), "the marker stays: {outcome:?}");
}

/// A builder's archive carries a file the worktree's git index holds: the install skips it and says so, the pass
/// stands, and the marker stays.
#[test]
fn an_archive_member_git_tracks_is_not_installed() {
    let (case, outcome) = tracked_member_run("client-outputs-tracked", &[]);

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    let skipped = "gate: remote outputs not fully brought back: bin/kept.txt is tracked by git";
    assert!(outcome.stderr.contains(skipped), "{outcome:?}");
    assert!(!outcome.stderr.contains("not brought back:"), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: outputs: 0 file(s)"), "nothing is counted: {outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\kept.txt"), "pc", "the tracked file is not overwritten");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(pending_marker(&case).exists(), "the marker stays: {outcome:?}");
}

/// `--bring-tracked BIN/**` matches the tracked file's folder, though its letter case differs: the file is installed as
/// before, and the marker cleared.
#[test]
fn a_tracked_member_a_bring_tracked_glob_matches_is_installed() {
    let (case, outcome) = tracked_member_run("client-outputs-bring-tracked", &["--bring-tracked", "BIN/**"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("brought back"), "{outcome:?}");
    let line = regex::Regex::new(ONE_INSTALLED).expect("the line's pattern");
    assert!(line.is_match(&outcome.stderr), "{outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\kept.txt"), "box", "the tracked file is installed");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(!pending_marker(&case).exists(), "the marker is cleared: {outcome:?}");
}

/// What the PC holds at `.gate/routing.toml` before a run whose box's archive carries that file.
#[derive(Clone, Copy)]
enum Declaration {
    None,
    Untracked,
    Committed,
}

/// Whatever the output globs and `--bring-tracked` reach, a builder's archive never brings the repo's routing
/// declaration: a file the PC does not hold is not made, one it holds keeps its text, the skip is said under the
/// member's own spelling, and the marker clears.
#[test]
fn an_archive_never_brings_a_repo_s_routing_declaration() {
    let rows: [(&str, Declaration, &[&str], &str); 3] = [
        ("none", Declaration::None, &[], ".gate/routing.toml"),
        ("untracked", Declaration::Untracked, &[], ".GATE/Routing.toml"),
        ("tracked", Declaration::Committed, &["--bring-tracked", "**/*.toml"], ".gate/routing.toml"),
    ];
    for (name, held, extra, member) in rows {
        let case = outputs_case(&format!("client-outputs-declaration-{name}"), &["**/*.toml", "bin/**"]);
        if !matches!(held, Declaration::None) {
            write(&case, r".gate\routing.toml", "inputs = []\n");
        }
        if matches!(held, Declaration::Committed) {
            git(&case, &["add", "--force", ".gate/routing.toml"]);
            git(&case, &["commit", "--quiet", "-m", "check in the routing declaration"]);
        }

        let outcome = swapped_archive_run(&case, extra, member);

        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        let skipped = format!("gate: remote outputs not fully brought back: {member} is the repo's routing declaration");
        assert!(outcome.stderr.contains(&skipped), "{name}: {outcome:?}");
        assert!(!outcome.stderr.contains("not brought back:"), "{name}: {outcome:?}");
        if matches!(held, Declaration::None) {
            assert!(!case.folder().join(".gate").join("routing.toml").exists(), "{name}: no file is made");
        } else {
            assert_eq!(
                worktree_text(&case, r".gate\routing.toml"),
                "inputs = []\n",
                "{name}: the PC's text stands"
            );
        }
        assert_eq!(
            outputs_leftovers(&case),
            Vec::<PathBuf>::new(),
            "{name}: the archive and the stage are removed"
        );
        assert!(!pending_marker(&case).exists(), "{name}: the marker is cleared: {outcome:?}");
    }
}

/// The box's command writes a coverage file in its `.tmp`, which a glob names: the install moves it into the PC's
/// `.tmp` while the fetched archive and the stage sit there, and removes both after.
#[test]
fn a_routed_run_brings_back_a_tmp_file_a_glob_names() {
    let case = outputs_case("client-outputs-named-tmp", &["**/bin/**", ".tmp/taxi-*.json"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [
        r".\tool.exe",
        "write",
        r".tmp\taxi-coverage-1.json",
        "coverage",
        "write",
        r"bin\new.txt",
        "built",
    ];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
    assert_eq!(
        worktree_text(&case, r".tmp\taxi-coverage-1.json"),
        "coverage",
        "the file the glob names in .tmp is installed: {outcome:?}"
    );
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "beside the build");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(!pending_marker(&case).exists(), "the outputs step completed: {outcome:?}");
    assert!(!outcome.stderr.contains("brought back"), "{outcome:?}");
}

/// A hostile builder's archive carries a member at one of the gate's own `.tmp` names: the install refuses it whatever
/// the glob, nothing of it reaches the worktree, and the refusal, decided by the archive's own members, clears the marker,
/// as the worktree's outputs came back whole from the run's builder before.
#[test]
fn a_routed_run_never_installs_over_the_gate_s_own_tmp_files() {
    let case = outputs_case("client-outputs-gate-tmp", &[".tmp/**", "**/bin/**"]);
    plant_outputs_from(&case, HOST);
    let member = ".tmp/client-1a2b3c4d-0123456789abcdef0123456789abcdef.tar.zst";

    let outcome = swapped_archive_run(&case, &[], member);

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let line = format!("gate: remote outputs not brought back: the archive member {member} is not under the output globs");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert!(!case.folder().join(member).exists(), "nothing of it is installed: {outcome:?}");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(
        !pending_marker(&case).exists(),
        "a refusal of the archive's own members clears the marker: {outcome:?}"
    );
}

/// The run logs to `.tmp\gate-own.log`, and the box's command writes a file of that name, which a glob names: the
/// install skips it, says so, keeps the pass and clears the marker, and the PC's log holds the run's own output.
#[test]
fn a_routed_run_never_installs_over_its_own_log() {
    let case = outputs_case("client-outputs-own-log", &[".tmp/*.log", "**/bin/**"]);
    fs::create_dir_all(case.folder().join(".tmp")).expect("the worktree's .tmp can be made");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r".tmp\gate-own.log", "box", "write", r"bin\new.txt", "built"];

    let outcome = finish(client_gate(&case, ".tmp/gate-own.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    let skipped = "gate: remote outputs not fully brought back: .tmp/gate-own.log is this run's own log";
    assert!(outcome.stderr.contains(skipped), "{outcome:?}");
    assert_ne!(
        worktree_text(&case, r".tmp\gate-own.log"),
        "box",
        "the log is not overwritten: {outcome:?}"
    );
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "the rest is installed");
    assert_eq!(outputs_leftovers(&case), Vec::<PathBuf>::new(), "the archive and the stage are removed");
    assert!(!pending_marker(&case).exists(), "the skip leaves the install whole: {outcome:?}");
}
