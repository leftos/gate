//! A sync-back transfer that fails: its retries, ceilings, lost connection and reboot.

use std::path::PathBuf;

use std::fs;

use super::client::{BIN, RETRY_LINE, Tuned, client_case, client_gate, client_gate_through, client_gate_tuned, fallbacks, outputs_case, patch_files};
use super::faults::{TRANSFER_RETRY, WATCHED_MS, never, out_log, verdict};
use super::outputs_fixtures::fetched_archives;
use super::repo::write;
use super::runs::{pair_case, sibling_repository};
use crate::support::{Case, Outcome, calls, events, finish, ssh_steps};

/// Through `local-ssh`, the sync-back's first `ls-remote` exits 255 with nothing said, a connection dropped after the
/// banner: it is made again after the pause, and the run passes with the box's change brought back.
#[test]
fn a_passing_run_whose_ls_remote_fails_once_retries_it_and_passes() {
    let case = client_case("client-back-ls-remote-retried");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "drop", "ok", "ok"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 1, "{outcome:?}");
    assert!(outcome.stderr.contains("); trying again (1 of 2)"), "{outcome:?}");
    assert!(!outcome.stderr.contains(RETRY_LINE), "no pre-banner retry: {outcome:?}");
    assert!(outcome.stderr.contains("gate: synced back 1 file(s): made-on-box.txt"), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(case.folder().join("made-on-box.txt")).expect("the box's file is here"),
        "run\n"
    );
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

/// Through `local-ssh`, a command that made a file on the builder and exited 3, then every attempt of the sync-back's
/// `ls-remote` exits 255: the run says the transfer failed and keeps the command's own status and verdict.
#[test]
fn a_failing_run_whose_transfer_fails_keeps_the_command_s_status() {
    let case = client_case("client-back-failed-transfer");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "drop", "drop", "drop"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt", "exit", "3"],
    ));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(
        outcome
            .stderr
            .contains("gate: TRANSFER FAILED: the command exited 3 on builder; git ls-remote"),
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 2, "{outcome:?}");
    assert!(outcome.stderr.contains("gate: FAILED (status 3)"), "{outcome:?}");
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing was applied: {outcome:?}");
    assert_eq!(verdict(&case), "failed");
}

/// Through `local-ssh`, the sync-back's first fetch drops with git's 128 and ssh's words of a lost connection, said
/// beside it as git's own error text: the retry line carries that text into the log, and the run still passes, not
/// failing as a log that reports an error.
#[test]
fn a_retried_fetch_whose_reason_reads_as_an_error_still_passes() {
    let case = client_case("client-fetch-retry-error-text");
    let dropped = "say-exit 255 fatal: the remote end hung up unexpectedly: error in libcrypto";
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok", dropped, "ok"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 1, "{outcome:?}");
    assert!(outcome.stderr.contains("error in libcrypto"), "the reason is said: {outcome:?}");
    assert!(out_log(&case).contains("error in libcrypto"), "the reason is logged");
    assert!(outcome.stderr.contains("gate: synced back 1 file(s): made-on-box.txt"), "{outcome:?}");
}

/// The transfer ceiling `--test-remote-watch-call fetch` gives the sync-back's fetch, and the pause before its retry,
/// the same: a fetch that drops always has less than the pause left of the ceiling it shares with its retries, however
/// long the machine took to get there. Ten minutes, so no attempt that ends is cut by it.
const SHARED_CEILING_MS: &str = "600000";

/// Through `local-ssh`, the sync-back's fetch drops once less than the pause before a retry is left of its transfer
/// ceiling, which every attempt shares: it is not made again, and the run ends as a fetch past its ceiling does.
#[test]
fn a_fetch_that_drops_near_its_transfer_ceiling_is_not_retried_past_it() {
    let case = client_case("client-fetch-retry-past-ceiling");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok", "drop", "drop", "drop"]);
    let tuned = Tuned {
        kind: "local-ssh",
        extra: &["--test-remote-watch-call", "fetch", "--test-remote-timeout-ms", SHARED_CEILING_MS],
        pause: SHARED_CEILING_MS,
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "mark", "made-on-box.txt"],
    ));

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(!outcome.stderr.contains(TRANSFER_RETRY), "no retry: {outcome:?}");
    assert!(
        outcome.stderr.contains("gate: TRANSFER TIMED OUT after 600 s fetching the sync-back"),
        "{outcome:?}"
    );
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing was applied: {outcome:?}");
    assert_eq!(verdict(&case), "transfer-timed-out");
    assert_eq!(
        calls(&steps),
        ["preflight", "git-receive-pack", "run", "git-upload-pack", "git-upload-pack"]
    );
}

/// The case's own exclude file leaves `made-on-box.txt` out of the snapshot, so the box's command makes it anew while
/// the worktree holds a file of that name: the worktree still matches the snapshot, and the patch cannot apply.
#[test]
fn a_patch_that_does_not_apply_fails_the_run_and_is_removed() {
    let case = client_case("client-apply-fails");
    let exclude = case.folder().join(".git").join("info").join("exclude");
    fs::create_dir_all(exclude.parent().expect("the exclude file has a folder")).expect("the info folder can be made");
    let excluded = if exclude.exists() {
        fs::read_to_string(&exclude).expect("the exclude file can be read")
    } else {
        String::new()
    };
    fs::write(&exclude, format!("{excluded}\nmade-on-box.txt\n")).expect("the exclude file can be written");
    write(&case, "made-on-box.txt", "here\n");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "mark", "made-on-box.txt"]));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains("gate: the remote run failed: git -c core.protectNTFS=true apply "),
        "{outcome:?}"
    );
    assert_eq!(patch_files(&case), Vec::<String>::new(), "the patch is removed");
    assert_eq!(
        fs::read_to_string(case.folder().join("made-on-box.txt")).expect("the worktree's file is there"),
        "here\n",
        "the worktree's own file stands"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// Through `local-ssh`, git's own ssh is the stand-in, so its `ls-remote` can be dropped before the banner: the
/// preflight, the push's receive-pack and the run call, then the sync-back's ls-remote twice and its fetch.
#[test]
fn a_banner_drop_of_the_sync_back_s_ls_remote_is_retried_once() {
    let case = client_case("client-back-retry");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "fail-banner", "ok", "ok"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 1, "{outcome:?}");
    assert!(outcome.stderr.contains("gate: synced back 1 file(s): made-on-box.txt"), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(case.folder().join("made-on-box.txt")).expect("the box's file is here"),
        "run\n"
    );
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

/// The preflight, the push's receive-pack and the run call through `local-ssh`, then the sync-back's `ls-remote` and,
/// as `last` says, its fetch: a run whose command made a file on the builder, ended by a sync-back call. A last call
/// that `--test-remote-watch-call` names may be killed before the stand-in has logged it.
fn a_failed_sync_back(name: &str, last: fn(&Case) -> Vec<String>, tuned: &Tuned<'_>) -> Outcome {
    let case = client_case(name);
    let mut all = vec!["ok".to_owned(), "ok".to_owned(), "ok".to_owned()];
    all.extend(last(&case));
    let all: Vec<&str> = all.iter().map(String::as_str).collect();
    let steps = ssh_steps(&case, "ssh", &all);
    let tuned = Tuned { kind: "local-ssh", ..*tuned };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "mark", "made-on-box.txt"],
    ));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing was applied: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
    // Both sync-back calls, the `ls-remote` and the fetch, reach the stand-in as `git-upload-pack`.
    let mut expected = vec!["preflight", "git-receive-pack", "run"];
    expected.resize(all.len(), "git-upload-pack");
    let held = &expected[..expected.len() - 1];
    let made = calls(&steps);
    let watched = tuned.extra.contains(&"--test-remote-watch-call");
    assert!(made == expected || (watched && made == held), "{made:?}");
    outcome
}

#[test]
fn a_sync_back_fetch_that_sends_nothing_for_the_stall_window_fails_the_run() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "fetch", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };

    let outcome = a_failed_sync_back(
        "client-fetch-stalls",
        |case| vec!["ok".to_owned(), format!("hold {}", never(case))],
        &tuned,
    );

    assert!(
        outcome
            .stderr
            .contains("gate: the remote run failed: git fetch did not answer for 300 ms"),
        "{outcome:?}"
    );
}

/// The sync-back's fetch, through `local-ssh`, held past the transfer ceiling `--test-remote-watch-call fetch` gives it
/// alone, after a command that made a file on the builder and exited `exit`: the case and how its run ended, the
/// TRANSFER TIMED OUT line said and nothing applied.
fn a_sync_back_held_past_its_transfer_ceiling(name: &str, exit: &str) -> (Case, Outcome) {
    let case = client_case(name);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", "ok", &format!("hold {}", never(&case))]);
    let tuned = Tuned {
        kind: "local-ssh",
        extra: &["--test-remote-watch-call", "fetch", "--test-remote-timeout-ms", WATCHED_MS],
        ..Tuned::default()
    };
    let command = [r".\tool.exe", "mark", "made-on-box.txt", "exit", exit];

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));

    let line = "gate: TRANSFER TIMED OUT after 1 s fetching the sync-back";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing was applied: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
    (case, outcome)
}

#[test]
fn a_sync_back_fetch_past_its_transfer_ceiling_after_a_pass_is_transfer_timed_out() {
    let (case, outcome) = a_sync_back_held_past_its_transfer_ceiling("client-fetch-ceiling", "0");

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(verdict(&case), "transfer-timed-out");
}

#[test]
fn a_sync_back_fetch_past_its_transfer_ceiling_keeps_a_failed_command_s_status() {
    let (case, outcome) = a_sync_back_held_past_its_transfer_ceiling("client-fetch-ceiling-failed", "3");

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(outcome.stderr.contains("gate: FAILED (status 3)"), "{outcome:?}");
    assert_eq!(verdict(&case), "failed");
}

/// Through `local-ssh`, every attempt of the sync-back's `ls-remote` is held past the deadline
/// `--test-remote-watch-call ls-remote` gives it alone, after a command that exited 0.
#[test]
fn a_passing_run_whose_ls_remote_never_answers_ends_74_saying_the_command_passed() {
    let case = client_case("client-ls-remote-late");
    let hold = format!("hold {}", never(&case));
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok", &hold, &hold, &hold]);
    let tuned = Tuned {
        kind: "local-ssh",
        extra: &["--test-remote-watch-call", "ls-remote", "--test-remote-timeout-ms", WATCHED_MS],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(
        &case,
        "out.log",
        &steps,
        &tuned,
        &[r".\tool.exe", "mark", "made-on-box.txt"],
    ));

    assert_eq!(outcome.code, Some(74), "{outcome:?}");
    let line = "gate: TRANSFER FAILED: the command exited 0 on builder; git ls-remote did not answer within 300 ms";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 2, "{outcome:?}");
    let last = "gate: bringing the results back from builder failed (git ls-remote did not answer within 300 ms); trying \
                again (2 of 2)";
    assert!(outcome.stderr.contains(last), "{outcome:?}");
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing was applied: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
    assert_eq!(verdict(&case), "transfer-failed");
}

/// The sync-back's fetch is answered with bytes that are no protocol: git exits 128 for its own error, with no word of
/// a lost connection, so the fetch is not made again and the run fails as any git failure does.
#[test]
fn a_sync_back_fetch_that_git_fails_with_128_on_its_own_is_not_retried() {
    let outcome = a_failed_sync_back(
        "client-fetch-not-network",
        |_| vec!["ok".to_owned(), "garbage 8".to_owned()],
        &Tuned::default(),
    );

    assert!(outcome.stderr.contains("gate: the remote run failed: git "), "{outcome:?}");
    assert!(outcome.stderr.contains("(status 128)"), "{outcome:?}");
    assert!(!outcome.stderr.contains(TRANSFER_RETRY), "{outcome:?}");
    assert!(!outcome.stderr.contains("TRANSFER FAILED"), "{outcome:?}");
}

/// A sync-back fetch the watchdog stops for its silence is not made again.
#[test]
fn a_sync_back_fetch_that_stalls_is_not_retried() {
    let tuned = Tuned {
        extra: &["--test-remote-watch-call", "fetch", "--test-stall-ms", WATCHED_MS],
        ..Tuned::default()
    };

    let outcome = a_failed_sync_back(
        "client-fetch-stall-once",
        |case| vec!["ok".to_owned(), format!("hold {}", never(case))],
        &tuned,
    );

    assert!(
        outcome
            .stderr
            .contains("gate: the remote run failed: git fetch did not answer for 300 ms"),
        "{outcome:?}"
    );
    assert!(!outcome.stderr.contains(TRANSFER_RETRY), "{outcome:?}");
}

/// Through `local-ssh`, a pair's main repository is fetched, then every attempt of the sibling's `ls-remote` exits
/// 255: the main repository's back commit is kept, and the TRANSFER FAILED line says where.
#[test]
fn a_pair_whose_second_transfer_fails_keeps_the_first_and_says_so() {
    let (case, _, name, sibling) = pair_case("client-pair-transfer-failed", &[], sibling_repository);
    let mut all = vec!["ok"; 6];
    all.extend(["drop"; 3]);
    let steps = ssh_steps(&case, "ssh", &all);
    let on_sibling = format!(r"..\{name}\made-on-sibling.txt");

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt", "mark", &on_sibling],
    ));
    let synced = sibling.join("made-on-sibling.txt").exists();
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(74), "{outcome:?}");
    let said = outcome
        .stderr
        .lines()
        .find(|line| line.starts_with("gate: TRANSFER FAILED: the command exited 0 on builder; git ls-remote"));
    assert!(
        said.is_some_and(|line| line.contains("; the changes are kept: see git diff in each repo at refs/gate-remote/")),
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 2, "{outcome:?}");
    assert!(!case.folder().join("made-on-box.txt").exists(), "nothing was applied: {outcome:?}");
    assert!(!synced, "nothing was applied to the sibling: {outcome:?}");
    assert_eq!(verdict(&case), "transfer-failed");
}

/// The first outputs call passes part of the stream through, then fails as a dropped connection does, but the box sent
/// it all and removed the archive: the retry is answered that the archive does not exist, so the pull stops there and
/// says the first call's failure.
#[test]
fn an_outputs_retry_that_finds_the_archive_gone_ends_transfer_failed_for_the_first_failure() {
    let case = outputs_case("client-outputs-fetch-gone", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "truncate 8", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "write", r"bin\new.txt", "built"]));

    assert_eq!(outcome.code, Some(74), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(TRANSFER_RETRY).count(), 1, "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs", "outputs"]);
    let line = "gate: TRANSFER FAILED: the command exited 0 on builder; remote outputs not brought back: Connection timed out \
                during banner exchange";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert_eq!(fetched_archives(&case), Vec::<PathBuf>::new(), "no archive is left");
    assert_eq!(verdict(&case), "transfer-failed");
}

#[test]
fn a_sync_back_call_that_sends_a_line_longer_than_64_kib_fails_the_run() {
    let outcome = a_failed_sync_back("client-ls-remote-flood", |_| vec!["flood 70000".to_owned()], &Tuned::default());

    assert!(
        outcome
            .stderr
            .contains("gate: the remote run failed: git ls-remote sent a line longer than 64 KiB"),
        "{outcome:?}"
    );
}
