//! A connection lost mid-run, the boot call and the ssh stand-in's own form.

use std::fs;

use super::client::{BIN, BOOTED, LOST_LINE, RETRY_LINE, Tuned, call_words, client_case, client_gate, client_gate_tuned, fallbacks, outputs_case};
use super::faults::{HANG_GUARD_BOUND, REBOOTED, lost_gate, never};
use super::repo::HOST;
use crate::support::{Case, FAKE_SSH, calls, events, finish, log_texts, shown, ssh_steps};

/// Through `local-ssh`, so a sync-back would show as a call of the stand-in.
#[test]
fn a_connection_lost_mid_run_is_stopped_and_syncs_nothing_back() {
    let case = client_case("client-lost");
    let booted = format!("boot {BOOTED}");
    let steps = ssh_steps(&case, "ssh", &[&booted, "ok", "drop", "ok", &booted]);

    let outcome = finish(lost_gate(&case, "local-ssh", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: synced back"), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "git-receive-pack", "run", "stop", "boot"],
        "a stop and a boot query, and no sync-back"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn a_builder_that_restarted_is_a_rebooted_fallback() {
    let case = client_case("client-rebooted");
    let steps = ssh_steps(&case, "ssh", &[&format!("boot {BOOTED}"), "drop", "ok", &format!("boot {REBOOTED}")]);

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: builder restarted during the run (booted {REBOOTED}); the run did not finish there");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert!(!outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "it ran here: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"], "the command is stopped first");
    assert_eq!(fallbacks(&events(&case)), ["rebooted"]);
}

/// A command argument long enough that the run request overruns the input pipe's buffer, so a call that ends without
/// reading its input always fails the feeder's write.
fn long_argument() -> String {
    "x".repeat(16 * 1024)
}

#[test]
fn a_dropped_run_call_logs_no_line_saying_its_long_input_was_not_sent() {
    let case = client_case("client-rebooted-long");
    let steps = ssh_steps(&case, "ssh", &[&format!("boot {BOOTED}"), "drop", "ok", &format!("boot {REBOOTED}")]);
    let long = long_argument();

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", &long]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"], "the command is stopped first");
    assert_eq!(fallbacks(&events(&case)), ["rebooted"]);
    let log = log_texts(&case.folder().join("out.log"));
    let note = log.lines().find(|line| line.contains("input was not sent"));
    assert_eq!(note, None, "the call's own end says why");
}

#[test]
fn a_run_call_that_failed_after_the_banner_unread_logs_that_its_input_was_not_sent() {
    let case = client_case("client-run-unread");
    let steps = ssh_steps(&case, "ssh", &[&format!("boot {BOOTED}"), "say-exit 1 gate: the box failed"]);
    let long = long_argument();

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", &long]));

    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.contains("gate: the run call's input was not sent"), "{outcome:?}\n{log}");
}

#[test]
fn a_boot_time_within_the_slack_is_the_same_boot() {
    let case = client_case("client-same-boot");
    let steps = ssh_steps(
        &case,
        "ssh",
        &[&format!("boot {BOOTED}"), "drop", "ok", "boot 2026-10-10T08:00:05.0000000Z"],
    );

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert!(!outcome.stderr.contains("restarted during the run"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// The run call writes a line before its connection is lost, and the boot query fails after the banner, so it is not
/// made again. The log of the run here holds the attempt's lines (the preflight's new work tree line among them), then
/// the fallback line, then the command's own output, which the default tail keeps in sight; it holds no cold note.
#[test]
fn a_builder_unreachable_after_the_loss_falls_back_unreachable() {
    let case = client_case("client-lost-unreachable");
    let steps = ssh_steps(&case, "ssh", &[&format!("boot {BOOTED}"), "out-then-drop", "ok", "fail-other"]);
    let tuned = Tuned {
        extra: &HANG_GUARD_BOUND,
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: asking builder for its boot time failed (status 255)"),
        "{outcome:?}"
    );
    let line = "gate: builder unreachable after the connection was lost; the run did not finish there";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(!outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line.trim_end() == "ran here"),
        "the default tail holds the command's line: {outcome:?}"
    );
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"]);
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
    let log = log_texts(&case.folder().join("out.log"));
    let lines: Vec<&str> = log.lines().collect();
    let fallback = format!("gate: remote {HOST} unreachable");
    let attempt = lines.iter().position(|line| *line == "gate: remote new work tree");
    let fell_back = lines
        .iter()
        .position(|line| line.starts_with(&fallback) && line.ends_with("; running here"));
    let ran = lines.iter().position(|line| *line == "ran here");
    assert!(
        matches!((attempt, fell_back, ran), (Some(attempt), Some(fell_back), Some(ran)) if attempt < fell_back && fell_back < ran),
        "the attempt's line, then the fallback line, then the command's output: {log}"
    );
    assert!(!log.lines().any(|line| line.starts_with("gate: remote cold:")), "{log}");
}

#[test]
fn a_lost_connection_with_no_boot_at_preflight_is_stopped() {
    let case = client_case("client-lost-no-boot");
    let steps = ssh_steps(&case, "ssh", &["no-boot", "drop", "ok"]);

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop"], "no boot query with no boot time to compare");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// The run call writes a failure marker before its connection is lost; the run that falls back here passes.
#[test]
fn a_run_that_falls_back_after_a_loss_reads_none_of_the_builder_s_output() {
    let case = client_case("client-lost-marker");
    let steps = ssh_steps(
        &case,
        "ssh",
        &[
            &format!("boot {BOOTED}"),
            "say-exit 255 Program.cs(1,1): error CS1002: ; expected",
            "ok",
            &format!("boot {REBOOTED}"),
        ],
    );

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "it ran here: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot"]);
    assert_eq!(fallbacks(&events(&case)), ["rebooted"]);
}

/// The `stop` and the `boot` call each hold until the 200 ms bound kills them; either may be killed before the
/// stand-in has logged it, and the next call then takes its step, which holds too.
#[test]
fn a_boot_call_that_does_not_finish_falls_back_unreachable() {
    let case = client_case("client-boot-hangs");
    let hold = format!("hold {}", never(&case));
    let steps = ssh_steps(&case, "ssh", &[&format!("boot {BOOTED}"), "drop", &hold, &hold]);
    let tuned = Tuned {
        extra: &["--test-remote-bound-ms", "200"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: asking builder for its boot time did not finish in 1 s"),
        "{outcome:?}"
    );
    let line = "gate: builder unreachable after the connection was lost; the run did not finish there";
    assert!(outcome.stderr.contains(line), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "it ran here: {outcome:?}");
    let made = calls(&steps);
    let logged: Vec<&str> = ["preflight", "run", "stop", "boot"]
        .into_iter()
        .filter(|verb| made.iter().any(|call| call == verb))
        .collect();
    assert!(
        made.starts_with(&["preflight".to_owned(), "run".to_owned()]) && made == logged.as_slice(),
        "{made:?}"
    );
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

#[test]
fn a_boot_call_dropped_before_the_banner_is_retried_once() {
    let case = client_case("client-boot-retry");
    let booted = format!("boot {BOOTED}");
    let steps = ssh_steps(&case, "ssh", &[&booted, "drop", "ok", "fail-banner", &booted]);

    let outcome = finish(lost_gate(&case, "local", &steps, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(255), "{outcome:?}");
    assert_eq!(outcome.stderr.matches(RETRY_LINE).count(), 1, "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains("gate: builder did not answer the ssh banner; trying again (1 of 1)"),
        "a bounded call's retry is its only one: {outcome:?}"
    );
    assert!(outcome.stderr.contains(LOST_LINE), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "stop", "boot", "boot"]);
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// The stand-in copied into the case folder under `name`, so a relative `--test-remote-ssh` names it there.
fn copy_ssh(case: &Case, name: &str) {
    fs::copy(FAKE_SSH, case.folder().join(name)).expect("fake-ssh can be copied into the case folder");
}

/// `--test-remote-ssh .\fake-ssh.exe`, a name with a folder part, is read against the working folder as the gate reads
/// its own programs, so the stand-in copied into the case folder runs and the run reaches the builder.
#[test]
fn a_relative_ssh_stand_in_is_found_the_way_the_gate_finds_a_program() {
    let case = client_case("client-relative-ssh");
    copy_ssh(&case, "fake-ssh.exe");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        ssh: Some(r".\fake-ssh.exe"),
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: pushed snapshot "), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
}

/// A bare `--test-remote-ssh` name is searched along `PATH` alone, never the working folder: a copy under a name no
/// `PATH` folder holds — the suite's own `PATH` holds the built `fake-ssh.exe` — is not found, and the run is refused
/// with a clear line before its first ssh call.
#[test]
fn a_bare_ssh_stand_in_name_is_not_searched_in_the_working_folder() {
    let case = client_case("client-bare-ssh");
    copy_ssh(&case, "stand-in-ssh.exe");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        ssh: Some("stand-in-ssh.exe"),
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    let transport = format!("local:{}", shown(&case.folder().join("builder")));
    // The win32 error `ERROR_FILE_NOT_FOUND`, as `find_program` reports a word it does not find.
    let line = format!(
        "gate: cannot use the remote transport '{transport}': cannot find --test-remote-ssh stand-in-ssh.exe: {}",
        gate_win32::win32_message(2)
    );
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "no ssh call is made");
}

/// The transport's form is refused before the stand-in is looked for: `remote:x`, no local transport at all, with a
/// stand-in the gate cannot find reports the form, not the stand-in.
#[test]
fn a_transport_s_form_is_refused_before_the_stand_in_is_looked_for() {
    let case = client_case("client-form-first");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        kind: "remote",
        ssh: Some("stand-in-ssh.exe"),
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    let transport = format!("remote:{}", shown(&case.folder().join("builder")));
    let line = format!("gate: cannot use the remote transport '{transport}': it is not local:<folder>");
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "no ssh call is made");
}

/// The run call alone asks ssh to compress its connection, which carries the command's output; the preflight and the
/// outputs call, whose archive is compressed already, carry the options every call carries and no more.
#[test]
fn only_the_run_call_asks_ssh_for_compression() {
    let case = outputs_case("client-run-compressed", &BIN);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\made.txt", "box"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"]);
    let words = call_words(&steps);
    let verbs: Vec<&str> = words.iter().filter_map(|line| line.split(' ').next()).collect();
    assert_eq!(verbs, ["preflight", "run", "outputs"], "{words:?}");
    let compressed: Vec<bool> = words.iter().map(|line| line.split(' ').any(|word| word == "Compression=yes")).collect();
    assert_eq!(compressed, [false, true, false], "{words:?}");
    assert!(
        words.iter().all(|line| line.contains("BatchMode=yes")),
        "every call carries ssh's options: {words:?}"
    );
}
