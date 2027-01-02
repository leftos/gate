//! The back commit of a routed run: when it is made, applied, kept or ignored.

use regex::Regex;
use std::fs;

use super::client::{
    BIN, BUSY_LINE, CLIENT_IGNORED, Tuned, builder_ref, client_case, client_gate, client_gate_through, client_gate_tuned, fallbacks, finish_with_pid,
    key_of, outputs_case, own, patch_files, plant_back, porcelain, pushed_snapshot,
};
use super::faults::TRANSFER_RETRY;
use super::outputs_fixtures::worktree_text;
use super::repo::{git_out, is_sha, write};
use super::runs::{RAN, hold_box_lock, runs, trying_the_folder_once};
use crate::support::{Case, Go, assert_in_order, calls, events, finish, git, log_texts, shown, ssh_steps, start};

#[test]
fn a_file_the_command_changes_on_the_box_is_synced_back() {
    let case = client_case("client-synced-back");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(case.folder().join("made-on-box.txt")).expect("the box's file is here"),
        "run\n",
        "the box's file, with the box's content: {outcome:?}"
    );
    assert!(outcome.stderr.contains("gate: synced back 1 file(s): made-on-box.txt"), "{outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.contains("gate: synced back 1 file(s): made-on-box.txt"), "{log}");
    assert!(!log.contains("refs/gate-back/"), "the sync-back's git output stays out of the log: {log}");
    assert_eq!(patch_files(&case), Vec::<String>::new(), "the patch is removed");
    let key = key_of(&events(&case));
    assert!(
        is_sha(&builder_ref(&case, &format!("refs/gate-back/{key}"))),
        "the box wrote the back commit"
    );
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// A run whose command leaves a file on the box says the sync-back's start before its own lines and its end after them,
/// every figure any.
#[test]
fn a_routed_run_with_a_back_commit_says_the_sync_back_s_start_and_end() {
    let case = client_case("client-sync-back-lines");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let started = outcome.stderr.lines().position(|line| line == "gate: syncing back from builder");
    let synced = outcome
        .stderr
        .lines()
        .position(|line| line == "gate: synced back 1 file(s): made-on-box.txt");
    let ended_line = Regex::new(r"^gate: sync-back from \S+ ended in \d+\.\d s\r?$").expect("the line's pattern");
    let ended = outcome.stderr.lines().position(|line| ended_line.is_match(line));
    assert!(
        started.is_some() && started < synced && synced < ended,
        "the start line, then the synced one, then the end line: {outcome:?}"
    );
    assert_eq!(outcome.stderr.matches("gate: syncing back from ").count(), 1, "said once: {outcome:?}");
}

/// The bytes of the file a fetch-cap case's command writes on the box, which no compression shrinks: 1 MiB.
const NOISE_BYTES: &str = "1048576";

/// The `incoming-gate-*` quarantine folders a sync-back left in the case's own `objects` folder.
fn quarantines(case: &Case) -> Vec<String> {
    fs::read_dir(case.folder().join(".git").join("objects"))
        .expect("the objects folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("incoming-gate-"))
        .collect()
}

/// The box's command writes 1 MiB that no compression shrinks, and the fetch's job may write 256 KiB: the fetch is
/// stopped, nothing is fetched into the worktree's refs or applied, and the passing run fails with the line saying the
/// changes stay on the builder.
#[test]
fn a_back_commit_over_the_fetch_cap_is_not_applied_and_fails_a_passing_run() {
    let case = client_case("client-fetch-over-cap");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let before = porcelain(&case);
    let tuned = Tuned {
        extra: &["--test-remote-fetch-cap-bytes", "262144"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "noise", "noise.bin", NOISE_BYTES],
    ));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let key = key_of(&events(&case));
    let line =
        format!("gate: remote sync-back stopped: the fetch wrote more than 256.0 KiB; the run's changes stay on the builder (refs/gate-back/{key})");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(!case.folder().join("noise.bin").exists(), "the box's file is not here: {outcome:?}");
    assert_eq!(porcelain(&case), before, "the worktree has no new file: {outcome:?}");
    let kept = git_out(&case, &[], &["for-each-ref", "--format=%(refname)", "refs/gate-remote/"]);
    assert!(
        !kept.lines().any(|name| name.ends_with("-back")),
        "nothing was kept in the worktree: {kept}"
    );
    assert_eq!(
        quarantines(&case),
        Vec::<String>::new(),
        "no quarantine, and so no part of the pack, is left"
    );
    assert!(
        is_sha(&builder_ref(&case, &format!("refs/gate-back/{key}"))),
        "the changes stay on the builder"
    );
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// The same 1 MiB under a 16 MiB cap syncs back: what a fetch writes besides the pack does not trip the cap.
#[test]
fn a_back_commit_under_the_fetch_cap_syncs_back() {
    let case = client_case("client-fetch-under-cap");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-fetch-cap-bytes", "16777216"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "noise", "noise.bin", NOISE_BYTES],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: synced back 1 file(s): noise.bin"), "{outcome:?}");
    let synced = fs::metadata(case.folder().join("noise.bin")).expect("the box's file is here").len();
    assert_eq!(synced.to_string(), NOISE_BYTES, "the whole file came back");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// The bytes of the file an apply-cap case's command writes on the box, all one byte, so its pack is a few KiB: 8 MiB.
const FILL_BYTES: &str = "8388608";

/// The box's command writes 8 MiB that pack to a few KiB, well under the fetch cap, and the sync-back may write 1 MiB
/// into the worktree: the back commit is kept at the key's -back ref, no patch is made and nothing is written, and the
/// passing run fails with the line saying how much the changes would write.
#[test]
fn a_back_commit_that_would_write_more_than_the_apply_cap_is_kept_and_fails_a_passing_run() {
    let case = client_case("client-apply-over-cap");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let before = porcelain(&case);
    let tuned = Tuned {
        extra: &["--test-remote-apply-cap-bytes", "1048576"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "fill", "big.bin", FILL_BYTES],
    ));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let events = events(&case);
    let key = key_of(&events);
    let back = builder_ref(&case, &format!("refs/gate-back/{key}"));
    assert!(is_sha(&back), "the box wrote the back commit: {back:?}");
    let line = format!(
        "gate: remote changes not applied: they would write 8.0 MiB into the worktree, more than 1.0 MiB; see git diff {} {}",
        pushed_snapshot(&case, "out.log"),
        &back[..8]
    );
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert_eq!(
        git_out(&case, &[], &["rev-parse", &format!("refs/gate-remote/{key}-back")]),
        back,
        "the changes are kept at the key's -back ref"
    );
    assert!(!case.folder().join("big.bin").exists(), "the box's file is not here: {outcome:?}");
    assert_eq!(porcelain(&case), before, "the worktree has no new file: {outcome:?}");
    assert_eq!(patch_files(&case), Vec::<String>::new(), "no patch was made");
    assert_eq!(fallbacks(&events), Vec::<&str>::new(), "the refusal is no fallback");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// 1 KiB of the same byte under the same 1 MiB cap syncs back.
#[test]
fn a_back_commit_under_the_apply_cap_syncs_back() {
    let case = client_case("client-apply-under-cap");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-apply-cap-bytes", "1048576"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "fill", "small.bin", "1024"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: synced back 1 file(s): small.bin"), "{outcome:?}");
    let synced = fs::metadata(case.folder().join("small.bin")).expect("the box's file is here").len();
    assert_eq!(synced, 1024, "the whole file came back");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

#[test]
fn a_command_that_changes_nothing_syncs_nothing_back() {
    let case = client_case("client-nothing-back");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let unchanged = "gate: the command changed no tracked file on builder; nothing to bring back";

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: synced back "), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: syncing back"),
        "a run with nothing to sync back says no start line: {outcome:?}"
    );
    assert_eq!(
        outcome.stderr.matches(unchanged).count(),
        1,
        "the run says once that the command changed nothing on the builder: {outcome:?}"
    );
    let passed = Regex::new(r"(?m)^gate: passed in \d+ s on builder ").expect("the pattern is valid");
    assert!(passed.is_match(&outcome.stdout), "the run passed, and says so: {outcome:?}");
    assert_in_order(&log_texts(&case.folder().join("out.log")), &[unchanged, "gate: passed in "]);
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "the box's line saying it made no back commit is the run's protocol line: {outcome:?}"
    );
    assert!(
        !log_texts(&case.folder().join("out.log")).contains("gate-remote-back-none:"),
        "nor does the log keep the box's protocol line"
    );
    let key = key_of(&events(&case));
    assert_eq!(builder_ref(&case, &format!("refs/gate-back/{key}")), "", "the box wrote no back commit");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// Through `local-ssh`, a command that changed nothing on the builder, whose box says so on its own protocol line: the
/// run asks the builder for no back commit, so its last call is the run call.
#[test]
fn a_run_whose_box_made_no_back_commit_makes_no_sync_back_call() {
    let case = client_case("client-none-no-ls-remote");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "out", "ran there"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("; nothing to bring back"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "git-receive-pack", "run"]);
}

/// Through `local-ssh`, a command that adds a file and leaves a clean filter in the work tree's git
/// config printing the old "nothing changed" line and a guess at the new one on standard error, passing its input
/// through: neither is this run's own line, so the change syncs back.
#[test]
fn a_filter_that_prints_the_no_back_commit_line_hides_no_change() {
    let case = client_case("client-filter-no-back-none");
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}.gitattributes\n"));
    let script = [
        "@echo off",
        "git config filter.x.clean \"./tool.exe err 'gate: remote back commit: none' err 'gate-remote-back-none: 0' echo\"",
        "echo a.txt filter=x> .gitattributes",
        "echo changed> a.txt",
        "",
    ]
    .join("\r\n");
    write(&case, "tool.cmd", &script);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok", "ok"]);

    let outcome = finish(client_gate_through(&case, "local-ssh", "out.log", &steps, &[r".\tool.cmd"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-back-none: 0"),
        "the filter ran and printed its guess: {outcome:?}"
    );
    assert!(outcome.stderr.contains("gate: synced back"), "{outcome:?}");
    assert!(!outcome.stderr.contains("nothing to bring back"), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "git-receive-pack", "run", "git-upload-pack", "git-upload-pack"]
    );
}

/// Through `local-ssh`, a command that commits a new file on the builder: the file comes back uncommitted, this PC's
/// `HEAD` stays, and the box says the commit does not come back.
#[test]
fn a_routed_command_s_commit_comes_back_as_uncommitted_files() {
    let case = client_case("client-command-commits");
    let commit = "@git -c user.name=suite -c user.email=suite@example.invalid -c commit.gpgsign=false commit -q --no-verify -m made";
    write(&case, "tool.cmd", &format!("@echo made>new.txt\r\n@git add new.txt\r\n{commit}\r\n"));
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok", "ok"]);

    let outcome = finish(client_gate_through(&case, "local-ssh", "out.log", &steps, &[r".\tool.cmd"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let made = fs::read_to_string(case.folder().join("new.txt")).expect("the file came back");
    assert_eq!(made.trim(), "made");
    assert_eq!(
        git(&case, &["status", "--porcelain", "new.txt"]),
        "?? new.txt",
        "uncommitted: {outcome:?}"
    );
    assert_eq!(git(&case, &["rev-parse", "HEAD"]), head, "this PC's HEAD stays");
    assert!(outcome.stderr.contains(&gate_wire::back_uncommitted_line(None)), "{outcome:?}");
}

/// Through `local-ssh`, a command that leaves the builder on an unborn branch with a changed file: the run ends with the
/// command's status and this PC ignores the back commit as stale, never saying no tracked file changed.
#[test]
fn a_routed_command_left_on_an_unborn_branch_has_its_changes_ignored_as_stale() {
    let case = client_case("client-command-unborn");
    write(&case, "a.txt", "a\n");
    write(
        &case,
        "tool.cmd",
        "@git checkout -q --orphan other\r\n@echo changed>a.txt\r\n@exit /b 3\r\n",
    );
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok", "ok"]);

    let outcome = finish(client_gate_through(&case, "local-ssh", "out.log", &steps, &[r".\tool.cmd"]));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: ignored stale remote changes "), "{outcome:?}");
    assert!(!outcome.stderr.contains("changed no tracked file"), "{outcome:?}");
    assert!(!outcome.stderr.contains("nothing to bring back"), "{outcome:?}");
    let kept = fs::read_to_string(case.folder().join("a.txt")).expect("the file is here");
    assert_eq!(kept, "a\n", "this PC's file is untouched");
}

/// The box clears `refs/gate-back/<key>` as it checks the snapshot out, before the command runs, so a ref planted while
/// the run call parks on a `hold` step is gone before the client looks for one. The stale ref is planted between two
/// runs instead, and the second run's call runs nothing (`exit 0`), so nothing clears it before the client reads it.
#[test]
fn a_back_commit_not_made_from_this_snapshot_is_ignored() {
    let case = client_case("client-stale-back");
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let pushed = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(pushed.code, Some(0), "{pushed:?}");
    let key = key_of(&events(&case));
    let stale = plant_back(&case, &key);
    let before = porcelain(&case);

    let second = ssh_steps(&case, "second", &["ok", "exit 0"]);
    let outcome = finish(client_gate(&case, "second.log", &second, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "the run's status stands: {outcome:?}");
    let line = format!(
        "gate: ignored stale remote changes {}: not made from snapshot {}",
        &stale[..8],
        pushed_snapshot(&case, "second.log")
    );
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_eq!(porcelain(&case), before, "the worktree is untouched: {outcome:?}");
    let kept = git_out(
        &case,
        &[],
        &["for-each-ref", "--format=%(objectname)", &format!("refs/gate-remote/{key}-back")],
    );
    assert_eq!(kept, "", "nothing was kept in the worktree");
    assert_eq!(calls(&second), ["preflight", "run"]);
}

#[test]
fn a_worktree_changed_during_the_run_keeps_the_changes_and_fails_a_passing_run() {
    let case = client_case("client-worktree-changed");
    write(&case, "a.txt", "before\n");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, "made-on-box.txt", "after\n");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let key = key_of(&events(&case));
    let back = builder_ref(&case, &format!("refs/gate-back/{key}"));
    assert!(is_sha(&back), "the box wrote the back commit: {back:?}");
    let line = format!(
        "gate: remote changes not applied: the worktree changed during the run: made-on-box.txt; see git diff {} {}",
        pushed_snapshot(&case, "out.log"),
        &back[..8]
    );
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_eq!(
        git_out(&case, &[], &["rev-parse", &format!("refs/gate-remote/{key}-back")]),
        back,
        "the changes are kept at the key's -back ref"
    );
    assert_eq!(
        fs::read_to_string(case.folder().join("made-on-box.txt")).expect("the file is there"),
        "after\n",
        "the worktree's own change stands"
    );
    assert_eq!(
        fs::read_to_string(case.folder().join("a.txt")).expect("the file is there"),
        "before\n",
        "the worktree's untouched file stands"
    );
}

#[test]
fn a_failing_run_keeps_its_status_when_the_worktree_changed_during_it() {
    let case = client_case("client-worktree-changed-failing");
    write(&case, "a.txt", "before\n");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(
        &case,
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt", "exit", "3"],
    ));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, "made-on-box.txt", "after\n");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(3), "a failing run keeps its own status: {outcome:?}");
    let key = key_of(&events(&case));
    let back = builder_ref(&case, &format!("refs/gate-back/{key}"));
    assert!(is_sha(&back), "the box wrote the back commit: {back:?}");
    let line = format!(
        "gate: remote changes not applied: the worktree changed during the run: made-on-box.txt; see git diff {} {}",
        pushed_snapshot(&case, "out.log"),
        &back[..8]
    );
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(case.folder().join("made-on-box.txt")).expect("the file is there"),
        "after\n",
        "the worktree's own change stands"
    );
}

#[test]
fn a_file_changed_here_that_the_run_does_not_touch_lets_its_changes_and_outputs_in() {
    let case = outputs_case("client-disjoint-local-edit", &BIN);
    write(&case, "local.txt", "before\n");
    write(&case, "made-on-box.txt", "before\n");
    git(&case, &["add", "local.txt", "made-on-box.txt"]);
    git(&case, &["commit", "--quiet", "-m", "local"]);
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let run = start(client_gate(
        &case,
        "out.log",
        &steps,
        &[r".\tool.exe", "write", "made-on-box.txt", "box", "write", r"bin\new.txt", "built"],
    ));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    write(&case, "local.txt", "after\n");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(worktree_text(&case, "made-on-box.txt"), "box", "the box's change is applied");
    assert_eq!(worktree_text(&case, "local.txt"), "after\n", "the local edit is kept");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "the output is brought back");
    let line = "gate: 1 other file(s) changed here during the run; the remote changes touch none of them";
    let log = log_texts(&case.folder().join("out.log"));
    assert_eq!(log.lines().filter(|said| *said == line).count(), 1, "the line is logged once: {log}");
    assert!(!outcome.stderr.contains(line), "the line is in the log alone: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
}

#[test]
fn a_back_commit_that_touches_a_git_file_is_kept_and_fails_a_passing_run() {
    let case = client_case("client-back-git-file");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", ".gitignore"]));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let key = key_of(&events(&case));
    let back = builder_ref(&case, &format!("refs/gate-back/{key}"));
    assert!(is_sha(&back), "the box wrote the back commit: {back:?}");
    let line = format!(
        "gate: remote changes not applied: they touch .gitignore, which a sync-back never writes; see git diff {} {}",
        pushed_snapshot(&case, "out.log"),
        &back[..8]
    );
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_eq!(
        git_out(&case, &[], &["rev-parse", &format!("refs/gate-remote/{key}-back")]),
        back,
        "the changes are kept at the key's -back ref"
    );
    assert_eq!(
        fs::read_to_string(case.folder().join(".gitignore")).expect("the .gitignore is there"),
        CLIENT_IGNORED,
        "the worktree's .gitignore is untouched"
    );
    assert!(!outcome.stderr.contains("gate: synced back "), "{outcome:?}");
}

#[test]
fn a_back_commit_that_touches_the_routing_file_is_not_applied() {
    let case = client_case("client-back-routing-file");
    write(&case, ".gate/routing.toml", "inputs = []\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let command = [r".\tool.exe", "write", ".gate/routing.toml", "box", "write", "made-on-box.txt", "box"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(1), "a passing run becomes 1: {outcome:?}");
    let line = "gate: remote changes not applied: they touch .gate/routing.toml, which a sync-back never writes; see git diff ";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(
        worktree_text(&case, ".gate/routing.toml"),
        "inputs = []\n",
        "the worktree's file is untouched"
    );
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing of the back commit is applied");
}

/// The box makes `made-on-box.txt`, which this worktree holds already but excludes in its own `.git/info/exclude`: the
/// snapshot leaves it out, so the worktree still matches it, and `git apply` refuses to make a file that is there.
#[test]
fn a_back_commit_that_cannot_be_applied_is_kept_and_fails_the_run() {
    let case = client_case("client-back-apply-fails");
    fs::write(case.folder().join(".git").join("info").join("exclude"), "made-on-box.txt\n").expect("the exclude file can be written");
    write(&case, "made-on-box.txt", "here\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let failed = outcome
        .stderr
        .lines()
        .find(|line| line.starts_with("gate: the remote run failed: git -c core.protectNTFS=true apply "))
        .unwrap_or_default();
    let key = key_of(&events(&case));
    let back = builder_ref(&case, &format!("refs/gate-back/{key}"));
    assert!(is_sha(&back), "the box wrote the back commit: {back:?}");
    let ending = format!(
        "made-on-box.txt: already exists in working directory; the changes are kept: see git diff {} {}",
        pushed_snapshot(&case, "out.log"),
        &back[..8]
    );
    assert!(
        failed.ends_with(&ending),
        "the run failed in git apply, its line ending with apply's reason and where the changes are: {outcome:?}"
    );
    assert_eq!(
        git_out(&case, &[], &["rev-parse", &format!("refs/gate-remote/{key}-back")]),
        back,
        "the changes are kept at the key's -back ref"
    );
    assert_eq!(
        fs::read_to_string(case.folder().join("made-on-box.txt")).expect("the worktree's file is there"),
        "here\n",
        "the worktree's own file stands"
    );
    assert_eq!(patch_files(&case), Vec::<String>::new(), "the patch is removed");
}

/// The worktree's `held.slow` runs through a required clean filter that passes while the case's `broken` file is
/// absent and fails once it is there; the case writes it while the run call parks, so the snapshot's `git add -A`
/// passes and the sync-back's check of the worktree, before any apply, fails.
#[test]
fn a_back_commit_whose_worktree_check_fails_is_kept_and_fails_the_run() {
    let case = client_case("client-back-check-fails");
    let broken = case.folder().join("ssh").join("broken");
    git(&case, &["config", "filter.slow.clean", &format!("test ! -e '{}' && cat", shown(&broken))]);
    git(&case, &["config", "filter.slow.required", "true"]);
    write(&case, ".gitattributes", "*.slow filter=slow\n");
    write(&case, "held.slow", "held\n");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path()))]);
    let run = start(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    fs::write(&broken, "").expect("the broken file can be made");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let key = key_of(&events(&case));
    let back = builder_ref(&case, &format!("refs/gate-back/{key}"));
    assert!(is_sha(&back), "the box wrote the back commit: {back:?}");
    let failed = outcome
        .stderr
        .lines()
        .find(|line| line.starts_with("gate: the remote run failed: git ") && line.contains(" add -A "))
        .unwrap_or_default();
    let ending = format!(
        "; the changes are kept: see git diff {} {}",
        pushed_snapshot(&case, "out.log"),
        &back[..8]
    );
    assert!(
        failed.contains("held.slow: clean filter 'slow' failed") && failed.ends_with(&ending),
        "the worktree check failed, its line ending with where the changes are: {outcome:?}"
    );
    assert_eq!(
        git_out(&case, &[], &["rev-parse", &format!("refs/gate-remote/{key}-back")]),
        back,
        "the changes are kept at the key's -back ref"
    );
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing was applied");
}

/// The case plants a back commit between two runs, as the stale-back case does; the second run's call is the box's own
/// busy refusal, so a sync-back after it would find the planted commit and say it ignored it.
#[test]
fn a_refused_run_call_syncs_nothing_back() {
    let case = client_case("client-refused-back");
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let pushed = finish(client_gate(&case, "first.log", &first, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(pushed.code, Some(0), "{pushed:?}");
    let key = key_of(&events(&case));
    plant_back(&case, &key);
    let held = hold_box_lock(&case, &key);
    let second = ssh_steps(&case, "second", &["ok", "ok"]);

    let command = [r".\tool.exe", "mark", RAN, "out", "ran here"];
    let (pid, outcome) = finish_with_pid(trying_the_folder_once(client_gate(&case, "second.log", &second, &command)));

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains(BUSY_LINE), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "it ran here: {outcome:?}");
    assert_eq!(runs(&case), (1, 0), "the command ran once, here: {outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: ignored stale remote changes"),
        "no sync-back: {outcome:?}"
    );
    assert_eq!(fallbacks(&own(&case, pid)), ["busy"]);
    assert_eq!(calls(&second), ["preflight", "run"]);
}

/// Through `local-ssh`, the box's run succeeds, then the sync-back's `ls-remote` is refused by ssh on each of its three
/// attempts: the run ends TRANSFER FAILED with no fallback, and nothing after that call runs.
#[test]
fn a_git_failure_of_the_sync_back_on_every_attempt_ends_transfer_failed_with_no_fallback() {
    let case = client_case("client-back-git-failure");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "fail-other", "fail-other", "fail-other"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt"],
    ));

    assert_eq!(outcome.code, Some(74), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains("gate: TRANSFER FAILED: the command exited 0 on builder; git ls-remote"),
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 2, "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
    assert_eq!(
        calls(&steps),
        [
            "preflight",
            "git-receive-pack",
            "run",
            "git-upload-pack",
            "git-upload-pack",
            "git-upload-pack"
        ]
    );
}
