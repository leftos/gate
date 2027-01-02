//! What a routed run pushes: its difference, the history refs and the bridge to each builder.

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use gate_router::repo_name;
use regex::Regex;
use serde_json::json;
use std::fs;

use super::client::{
    Tuned, bare_in, bare_of, builder_ref, client_case, client_gate, client_gate_tuned, fallbacks, finish_with_pid, key_of, own, ref_in,
};
use super::outputs_fixtures::assert_expected;
use super::repo::{HOST, git_out, is_sha, write};
use super::runs::{FIRST_BUILDER, Removed, assert_ran_routed, incompressible, map_folders, next_builder_case, pushed_bytes, routed_with_cmd};
use crate::durations::seed_warm;
use crate::git_repo::git_program;
use crate::support::{Case, GIT_REDIRECTS, Go, calls, events, finish, git, log_texts, shown, ssh_steps, start, write_remote_json};

/// A second worktree of one clone is a key of its own, but its snapshot's bridge is a child of the first worktree's
/// snapshot, which the builder's bare repository, one for the repo, already holds: only the difference travels.
#[test]
fn a_new_worktree_s_first_push_sends_only_its_difference() {
    let case = client_case("client-second-worktree");
    fs::write(case.folder().join("big.bin"), incompressible(3 << 20)).expect("the big file can be written");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let first_log = case.folder().join("first.log");
    let first_steps = ssh_steps(&case, "first", &["ok", "ok", "ok"]);
    let (first_pid, first) = finish_with_pid(client_gate(&case, &shown(&first_log), &first_steps, &[r".\tool.exe", "out", "a"]));
    assert_eq!(first.code, Some(0), "{first:?}");
    let key1 = key_of(&own(&case, first_pid));
    let mut name = case.folder().file_name().expect("the case folder has a name").to_owned();
    name.push("-wt2");
    // Outside the case folder, so the first worktree's snapshot does not take it for a repository inside it.
    let other = Removed(case.folder().with_file_name(name));
    git(&case, &["worktree", "add", "--quiet", "--detach", &shown(&other.0)]);
    fs::write(other.0.join("new.txt"), "only here\n").expect("the new file can be written");
    let second_log = other.0.join("second.log");
    let second_steps = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let mut gate = client_gate(&case, &shown(&second_log), &second_steps, &[r".\tool.exe", "out", "b"]);
    gate.current_dir(&other.0);

    let (second_pid, second) = finish_with_pid(gate);

    assert_eq!(second.code, Some(0), "{second:?}");
    let key2 = key_of(&own(&case, second_pid));
    assert_ne!(key2, key1, "a worktree of its own is a key of its own");
    let first_snapshot = builder_ref(&case, &format!("refs/gate/{key1}"));
    let bridge = builder_ref(&case, &format!("refs/gate-bridge/{key2}"));
    assert!(is_sha(&first_snapshot) && is_sha(&bridge), "{first_snapshot:?} {bridge:?}");
    let parent = git_out(&case, &[], &["--git-dir", &bare_of(&case), "rev-parse", &format!("{bridge}^")]);
    assert_eq!(parent, first_snapshot, "the bridge's parent is the first worktree's snapshot");
    let (sent_first, sent_second) = (pushed_bytes(&first_log), pushed_bytes(&second_log));
    assert!(sent_first >= 1024.0 * 1024.0, "the first push sends the big file: {sent_first} bytes");
    assert!(sent_second < sent_first, "{sent_second} bytes after {sent_first}");
    assert!(
        sent_second < 64.0 * 1024.0,
        "the second push sends only its difference: {sent_second} bytes"
    );
}

/// A routed run pushes the PC's `HEAD` and its default branch as refs of the run's key beside the snapshot: the
/// builder's bare holds each commit, and no branch or remote-tracking ref of the PC's.
#[test]
fn a_routed_push_carries_the_pc_head_and_origin_default_as_history_refs() {
    let case = client_case("client-history-refs");
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "c1"]);
    let base = git(&case, &["rev-parse", "HEAD"]);
    git(&case, &["update-ref", "refs/remotes/origin/main", &base]);
    git(&case, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
    write(&case, "a.txt", "b\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "c2"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "a"]));
    let key = key_of(&events(&case));
    let bare = bare_of(&case);
    let pushed_base = builder_ref(&case, &format!("refs/gate-base/{key}"));
    let pushed_head = builder_ref(&case, &format!("refs/gate-head/{key}"));
    let branches = git_out(&case, &[], &["--git-dir", &bare, "for-each-ref", "refs/heads/"]);
    let remotes = git_out(&case, &[], &["--git-dir", &bare, "for-each-ref", "refs/remotes/"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(pushed_base, base, "the builder's bare holds the PC's default branch");
    assert_eq!(pushed_head, head, "and the PC's HEAD");
    assert_eq!(branches, "", "no branch ref arrives");
    assert_eq!(remotes, "", "no remote-tracking ref arrives");
}

/// A routed command sees the PC's `origin/main` by its name, at the PC's commit, and finds a commit of the PC's `HEAD`
/// that `origin/main` lacks, in the builder's work folder.
#[test]
fn a_routed_command_resolves_origin_default_and_a_pc_head_commit() {
    let case = client_case("client-history-resolves");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    routed_with_cmd(&case, &repo, &[]);
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "c1"]);
    let base = git(&case, &["rev-parse", "HEAD"]);
    git(&case, &["update-ref", "refs/remotes/origin/main", &base]);
    git(&case, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
    write(&case, "a.txt", "b\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "c2"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let command = [
        "cmd",
        "/d",
        "/c",
        "git",
        "rev-parse",
        "--verify",
        "origin/main",
        "&&",
        "git",
        "cat-file",
        "-t",
        &head,
    ];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));

    assert_ran_routed(&case, &steps, &outcome);
    let said: Vec<&str> = outcome.stdout.lines().map(str::trim).collect();
    assert!(said.contains(&base.as_str()), "origin/main is the PC's: {outcome:?}");
    assert!(said.contains(&"commit"), "the PC's HEAD is a commit there: {outcome:?}");
}

/// A repository with no origin ref sends its `HEAD` alone, there being no default branch to name.
#[test]
fn a_repo_with_no_origin_ref_pushes_only_its_head() {
    let case = client_case("client-history-no-origin");
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "a"]));
    let key = key_of(&events(&case));
    let pushed_base = builder_ref(&case, &format!("refs/gate-base/{key}"));
    let pushed_head = builder_ref(&case, &format!("refs/gate-head/{key}"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(pushed_base, "", "no default branch, so no base ref");
    assert_eq!(pushed_head, head, "the PC's HEAD all the same");
}

/// A shallow clone sends neither history ref, a receiver refusing a push from one.
#[test]
fn a_shallow_repo_pushes_no_history_refs() {
    let case = client_case("client-history-shallow");
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    git(&case, &["update-ref", "refs/remotes/origin/main", &head]);
    git(&case, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
    fs::write(case.folder().join(".git").join("shallow"), format!("{head}\n")).expect("the shallow file can be written");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "a"]));
    let key = key_of(&events(&case));
    let pushed_base = builder_ref(&case, &format!("refs/gate-base/{key}"));
    let pushed_head = builder_ref(&case, &format!("refs/gate-head/{key}"));
    let snapshot = builder_ref(&case, &format!("refs/gate/{key}"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(is_sha(&snapshot), "the snapshot is pushed all the same: {outcome:?}");
    assert_eq!(pushed_base, "", "no base ref from a shallow clone");
    assert_eq!(pushed_head, "", "no head ref from a shallow clone");
}

/// A partial clone sends neither history ref, as a shallow clone does: its history lacks blobs its promisor remote
/// holds, and packing that history for the push would fetch them through a protocol the push does not allow.
#[test]
fn a_partial_clone_pushes_no_history_refs() {
    let case = client_case("client-history-partial");
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "a.txt"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let dropped = git(&case, &["rev-parse", "HEAD:a.txt"]);
    write(&case, "a.txt", "b\n");
    git(&case, &["add", "a.txt"]);
    git(&case, &["commit", "--quiet", "-m", "next"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    git(&case, &["update-ref", "refs/remotes/origin/main", &head]);
    git(&case, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
    // The promisor is one the push may not reach: https, where the test transport's push allows only `file`.
    git(&case, &["remote", "add", "origin", "https://127.0.0.1:9/none.git"]);
    git(&case, &["config", "remote.origin.promisor", "true"]);
    git(&case, &["config", "remote.origin.partialclonefilter", "blob:none"]);
    promisor_pack_without(&case, &dropped);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "a"]));
    let key = key_of(&events(&case));
    let pushed_base = builder_ref(&case, &format!("refs/gate-base/{key}"));
    let pushed_head = builder_ref(&case, &format!("refs/gate-head/{key}"));
    let snapshot = builder_ref(&case, &format!("refs/gate/{key}"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback: {outcome:?}");
    assert!(is_sha(&snapshot), "the snapshot is pushed all the same: {outcome:?}");
    assert_eq!(pushed_base, "", "no base ref from a partial clone");
    assert_eq!(pushed_head, "", "no head ref from a partial clone");
}

/// Packs every object of the case's repository but `dropped` into one promisor pack and removes the loose copies,
/// `dropped`'s with them, so the repository lacks `dropped` as a `--filter=blob:none` clone lacks the blobs of history
/// it never checked out.
fn promisor_pack_without(case: &Case, dropped: &str) {
    let listed = git(case, &["rev-list", "--objects", "--all"]);
    let kept: String = listed
        .lines()
        .filter(|line| !line.starts_with(dropped))
        .flat_map(|line| [line, "\n"])
        .collect();
    let mut command = Command::new(git_program());
    for name in GIT_REDIRECTS {
        command.env_remove(name);
    }
    crate::support::git_home_for(&mut command);
    let mut packing = command
        .args(["pack-objects", "-q", ".git/objects/pack/pack"])
        .current_dir(case.folder())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("git starts");
    packing
        .stdin
        .take()
        .expect("git's stdin is piped")
        .write_all(kept.as_bytes())
        .expect("the object list is written");
    let packed = packing.wait_with_output().expect("git ends");
    assert!(packed.status.success(), "git pack-objects: {packed:?}");
    let name = String::from_utf8(packed.stdout).expect("the pack's name is UTF-8");
    let pack = case.folder().join(".git").join("objects").join("pack");
    fs::write(pack.join(format!("pack-{}.promisor", name.trim())), "").expect("the promisor marker can be written");
    git(case, &["prune-packed"]);
    let loose = case.folder().join(".git").join("objects").join(&dropped[..2]).join(&dropped[2..]);
    fs::remove_file(loose).expect("the dropped blob was loose");
}

/// A snapshot push that fails on a builder that answered its preflight, for a reason other than the connection (here
/// the builder's `pre-receive` hook refuses it), falls back `push`, not `unreachable`, and its line names the failed
/// push; a push that names no promisor remote gets no partial-clone hint.
#[test]
fn a_failed_push_falls_back_push_and_names_it() {
    let case = client_case("client-push-refused");
    let steps = ssh_steps(&case, "ssh", &["ok"; 8]);
    let first = finish(client_gate(&case, "first.log", &steps, &[r".\tool.exe", "out", "a"]));
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "the first run ran there: {first:?}");
    let hooks = Path::new(&bare_of(&case)).join("hooks");
    fs::create_dir_all(&hooks).expect("the hooks folder can be made");
    fs::write(hooks.join("pre-receive"), "#!/bin/sh\necho 'refused by the test' >&2\nexit 1\n").expect("the hook can be written");
    write(&case, "a.txt", "changed\n");

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "the command ran here: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["push"], "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains(&format!("gate: the snapshot push to {HOST} failed; running here")),
        "the fallback line names the failed push: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("partial clone"), "no partial-clone hint: {outcome:?}");
}

/// A push that fails as a partial clone's does, git saying its promisor remote could not give an object (here the
/// builder's `pre-receive` hook says so), would fail to every builder, so the run comes here at once, its line saying
/// the hint.
#[test]
fn a_partial_clone_push_is_not_tried_on_the_next_builder() {
    let case = next_builder_case("client-push-partial-two");
    let first_steps = ssh_steps(&case, "first", &["ok"; 8]);
    let first = finish(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "a"]));
    assert_eq!(first.code, Some(0), "{first:?}");
    let hooks = Path::new(&bare_of(&case)).join("hooks");
    fs::create_dir_all(&hooks).expect("the hooks folder can be made");
    let hook = "#!/bin/sh\necho 'could not fetch an object from promisor remote' >&2\nexit 1\n";
    fs::write(hooks.join("pre-receive"), hook).expect("the hook can be written");
    write(&case, "a.txt", "changed\n");
    let steps = ssh_steps(&case, "second", &["ok"; 8]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "the first builder's call alone: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["push"], "{outcome:?}");
    let head = format!("gate: the snapshot push to {FIRST_BUILDER} failed (");
    let line = outcome.stderr.lines().find(|line| line.starts_with(&head));
    assert!(
        line.is_some_and(|line| line.ends_with("; running here")),
        "the hint, then here: {outcome:?}"
    );
}

/// A worktree whose runs alternate between `builder-a` and `host` bridges each push on the snapshot that builder last
/// received, kept at a ref of its own: going back to `builder-a` after `host` sends only the difference, never host's
/// snapshot and its whole tree.
#[test]
fn alternating_builders_each_bridge_on_their_own_last_snapshot() {
    let case = next_builder_case("client-alternating-builders");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["*tool* out b*"] },
        "outputs": { &repo: [] },
        "builders": [{ "host": FIRST_BUILDER, "os": "windows", "repos": { &repo: ["*tool* out a*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    fs::write(case.folder().join("big.bin"), incompressible(3 << 20)).expect("the big file can be written");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    let folders = map_folders(&case);
    let tuned = Tuned {
        folders: Some(&folders),
        ..Tuned::default()
    };
    let run = |name: &str, letter: &str| {
        let log = case.folder().join(format!("{name}.log"));
        let steps = ssh_steps(&case, name, &["ok", "ok", "ok"]);
        let outcome = finish(client_gate_tuned(&case, &shown(&log), &steps, &tuned, &[r".\tool.exe", "out", letter]));
        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        pushed_bytes(&log)
    };

    let first = run("first", "a");
    let key = key_of(&events(&case));
    let snapshot = format!("refs/gate/{key}");
    let first_snapshot = ref_in(&case, "a", &snapshot);
    run("second", "b");
    let third = run("third", "a");

    assert!(first >= 1024.0 * 1024.0, "the first push sends the big file: {first} bytes");
    assert!(
        third < 64.0 * 1024.0,
        "back on builder-a, the push sends only the difference from its own last snapshot: {third} bytes"
    );
    let bridge = ref_in(&case, "a", &format!("refs/gate-bridge/{key}"));
    assert!(is_sha(&first_snapshot) && is_sha(&bridge), "{first_snapshot:?} {bridge:?}");
    let parent = git_out(&case, &[], &["--git-dir", &bare_in(&case, "a"), "rev-parse", &format!("{bridge}^")]);
    assert_eq!(parent, first_snapshot, "the bridge's parent is builder-a's own first snapshot");
    let id = gate_router::builder_id(FIRST_BUILDER);
    let local = |name: &str| git_out(&case, &[], &["rev-parse", "--verify", name]);
    assert_eq!(
        local(&format!("refs/gate-remote/{id}/{key}")),
        ref_in(&case, "a", &snapshot),
        "builder-a's ref names the snapshot builder-a last received"
    );
    assert_eq!(
        local(&format!("refs/gate-remote/{key}")),
        ref_in(&case, "b", &snapshot),
        "host's ref names the snapshot host last received"
    );
}

#[test]
fn a_routed_run_past_3x_its_usual_p90_is_hinted_once() {
    let case = client_case("client-hang-hint");
    // The command waits for `go` in the folder it runs in: the history run's snapshot sends it, so it passes at once;
    // the held run's snapshot has none, and the case writes it into the builder's work folder.
    let command = [r".\tool.exe", "wait", "go", "out", "ran"];
    let steps = ssh_steps(&case, "ssh", &["ok"; 15]);
    write(&case, "go", "");
    // The one routed run is cold and warms the builder's work folder, and `seed_warm` makes the five warm samples from
    // its cold sample.
    let outcome = finish(client_gate(&case, "history.log", &steps, &command));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    fs::remove_file(case.folder().join("go")).expect("the go file can be removed");
    // The builder key's five warm samples, rewritten to a wall p90 of 1 s.
    seed_warm(&case, " out ran", 1.0, None);
    // Each span in seconds or, for a hint a starved watch says 90 s or more into the run, in minutes.
    let hint = Regex::new(r"gate: still running after (\d+ (?:s|min)), \d+x its usual p90 of 1 s; running on builder for (\d+ (?:s|min))\n")
        .expect("the pattern is valid");
    // Written as it drops, the go file lets the command go when the case fails before its own write.
    let go = Go(case.folder().join("builder").join("work").join(key_of(&events(&case))).join("go"));

    let mut running = start(client_gate(&case, "out.log", &steps, &command));
    let taken = running.wait_for_stderr_while_running("the run's push", |stderr| stderr.contains("gate: pushed snapshot"));
    assert_expected(&taken);
    running.wait_for_stderr_while_running("the hang hint", |stderr| hint.is_match(stderr));
    fs::write(go.path(), "").expect("the go file can be made");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "the hint kills nothing: {outcome:?}");
    assert_eq!(hint.find_iter(&outcome.stderr).count(), 1, "{outcome:?}");
    let said = hint.captures(&outcome.stderr).expect("the hint");
    assert_eq!(
        said[1], said[2],
        "the run call's phase counts from the command's start, as the hint does: {outcome:?}"
    );
    let log = log_texts(&case.folder().join("out.log"));
    assert_eq!(hint.find_iter(&log).count(), 1, "{log}");
    let events = events(&case);
    assert_eq!(fallbacks(&events), Vec::<&str>::new(), "{events:#?}");
    assert!(events.iter().all(|event| event["remote"] == true), "every run was routed: {events:#?}");
}
