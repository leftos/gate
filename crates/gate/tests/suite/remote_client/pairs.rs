//! Sibling pairs: both repositories pushed, synced back, checked for parity and kept from their own hooks.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gate_router::{repo_name, work_folder_key};
use serde_json::json;
use std::fs;

use super::client::{
    BIN, CLIENT_IGNORED, Tuned, assert_missing, builder_ref, client_case, client_gate, client_gate_through, client_gate_tuned, dotnet_gate,
    fallbacks, finish_with_pid, key_of, own,
};
use super::outputs_fixtures::worktree_text;
use super::repo::{SAID, git_out, snapshot_words, write};
use super::runs::{assert_ran_routed, pair_case, routed_with_cmd, sibling_repository};
use super::toolchains::{BUILDER_SDK, box_path_with_dotnet, box_path_with_pc_dotnet, listing};
use crate::support::{Case, Outcome, build_version, calls, events, finish, git, log_texts, shown, ssh_steps};

/// The commit `name` names in the builder's bare repository of the sibling `sibling`, empty when it names none.
fn sibling_builder_ref(case: &Case, sibling: &str, name: &str) -> String {
    let bare = shown(&case.folder().join("builder").join(format!("{}.git", repo_name(sibling))));
    git_out(case, &[], &["--git-dir", &bare, "for-each-ref", "--format=%(objectname)", name])
}

/// The lines of `said` that say a pair's push.
fn pair_pushes(said: &str) -> Vec<&str> {
    said.lines().filter(|line| line.starts_with("gate: remote pushed snapshot ")).collect()
}

/// A run whose repo declares a sibling is sent as a pair: the main repository and the sibling are each snapshotted and
/// pushed to a bare of their own, the main one first, each push said; the run call carries the `Pair` and the sibling's
/// snapshot; and the command's changes in both worktrees come back.
#[test]
fn a_pair_run_pushes_each_repo_main_first_and_syncs_both_back() {
    let (case, leaf, name, sibling) = pair_case("client-pair", &[], sibling_repository);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let on_sibling = format!(r"..\{name}\made-on-sibling.txt");

    let outcome = finish(client_gate(
        &case,
        "out.log",
        &steps,
        &[r".\tool.exe", "mark", "made-on-box.txt", "mark", &on_sibling],
    ));
    let key = key_of(&events(&case));
    let saved = git_out(&case, &[], &["-C", &shown(&sibling), "rev-parse", &format!("refs/gate-remote/{key}")]);
    let synced = sibling.join("made-on-sibling.txt").exists();
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = &outcome.stderr;
    let pushes = pair_pushes(said);
    assert_eq!(pushes.len(), 2, "one push line a repo: {outcome:?}");
    assert!(pushes[0].starts_with(&format!("gate: remote pushed snapshot {leaf} ")), "{pushes:?}");
    assert!(pushes[1].starts_with(&format!("gate: remote pushed snapshot {name} ")), "{pushes:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    let pushed = sibling_builder_ref(&case, &name, &format!("refs/gate/{key}"));
    assert_eq!(pushed, saved, "the sibling's saved ref is the snapshot its bare holds");
    // The box lays out a pair's work folder, each repository checked out at its snapshot, only from the run's `Pair`
    // and `SiblingSnapshots`.
    let laid_out = case.folder().join("builder").join("work").join(&key);
    assert!(
        laid_out.join(&name).join("lib.txt").exists(),
        "the sibling was checked out beside the main repository"
    );
    assert!(
        case.folder().join("made-on-box.txt").exists(),
        "the main repository's change came back: {outcome:?}"
    );
    assert!(synced, "the sibling's change came back: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new(), "no fallback");
}

/// A pair run's box checks the main repository out in `{work}\{leaf}` and the sibling in `{work}\{name}`: a fetched
/// test host's manifest that records both trees, in either case, names the main worktree and the sibling's own root on
/// this PC, never the work folder's place under the main worktree.
#[test]
fn a_pair_s_fetched_output_is_rewritten_to_the_main_s_pc_root() {
    let (case, leaf, name, sibling) = pair_case("client-pair-rewrite", &BIN, sibling_repository);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\n"));
    let builder = std::path::absolute(case.folder().join("builder")).expect("the builder root has a full path");
    let key = work_folder_key(&git(&case, &["rev-parse", "--show-toplevel"]));
    let work = format!(r"{}\work\{key}", builder.display());
    // After a `_`, neither path is one the router rewrites into the work folder: the builder sits in the worktree here.
    let recorded = format!(r"Root_{}\{leaf}\src\App;Lib_{work}\{name}\lib", work.to_uppercase());
    let second = ssh_steps(&case, "second", &["ok", "ok", "ok"]);
    let command = [r".\tool.exe", "write", r"bin\MvcTestingAppManifest.json", &recorded];

    let outcome = finish(client_gate(&case, "second.log", &second, &command));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let root = std::path::absolute(git_out(&case, &[], &["rev-parse", "--show-toplevel"])).expect("git names the worktree by a full path");
    let sibling_root = root.parent().expect("the worktree has a parent").join(&name);
    let expected = format!(r"Root_{}\src\App;Lib_{}\lib", root.display(), sibling_root.display());
    assert_eq!(worktree_text(&case, r"bin\MvcTestingAppManifest.json"), expected, "{outcome:?}");
}

/// A sibling whose push fails, through `local-ssh` after the main one's went through, keeps the run here as
/// `unreachable` with no run call: the main repository's ref is saved, the sibling's is not.
#[test]
fn a_pair_run_whose_sibling_push_fails_falls_back_with_no_run_call() {
    let (case, _, name, sibling) = pair_case("client-pair-push-fails", &[], sibling_repository);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "fail-other"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "out", "ran here"],
    ));
    let sibling_refs = git_out(&case, &[], &["-C", &shown(&sibling), "for-each-ref", "refs/gate-remote/"]);
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    // The attempt's lines, the main push's progress among them, are noted after the command's output, so the log's
    // 20-line tail on stdout may not reach it: the log shows the command ran.
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|line| line == "ran here"), "the command ran here: {log}");
    let said = &outcome.stderr;
    assert!(
        said.contains(&format!("gate: pushing the snapshot of {name} to ")),
        "the failed push names the sibling: {outcome:?}"
    );
    assert_eq!(pair_pushes(said).len(), 1, "only the main repository's push is said: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "git-receive-pack", "git-receive-pack"], "no run call");
    let events = events(&case);
    assert_eq!(fallbacks(&events), ["unreachable"]);
    let main_saved = git_out(&case, &[], &["for-each-ref", "--format=%(refname)", "refs/gate-remote/"]);
    assert_eq!(
        main_saved,
        format!("refs/gate-remote/{}", key_of(&events)),
        "the main repository's ref is saved"
    );
    assert_eq!(sibling_refs, "", "the sibling's ref is not saved");
}

/// A pair run whose sibling's bare repository is new while the main one's is there: the preflight creates the
/// sibling's alone, so each push goes by its own bare's `created` flag: the sibling's sends no bridge, the main one's
/// does.
#[test]
fn a_pair_s_new_sibling_bare_takes_no_bridge_while_the_main_one_does() {
    let (case, _, name, sibling) = pair_case("client-pair-new-bare", &[], sibling_repository);
    let first_steps = ssh_steps(&case, "first", &["ok", "ok"]);
    let first = finish(client_gate(&case, "first.log", &first_steps, &[r".\tool.exe", "out", "first"]));
    assert_eq!(first.code, Some(0), "{first:?}");
    // The builder keeps the main repository's bare and loses the sibling's; its work folder, whose checkouts came from
    // the bare that is gone, goes too, as a builder laying the pair out anew has none.
    let key = key_of(&events(&case));
    let builder = case.folder().join("builder");
    fs::remove_dir_all(builder.join(format!("{}.git", repo_name(&name)))).expect("the sibling's bare can be removed");
    fs::remove_dir_all(builder.join("work").join(&key)).expect("the work folder can be removed");
    let steps = ssh_steps(&case, "second", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "second.log", &steps, &[r".\tool.exe", "out", "second"]));
    let sibling_pushed = sibling_builder_ref(&case, &name, &format!("refs/gate/{key}"));
    let sibling_bridge = sibling_builder_ref(&case, &name, &format!("refs/gate-bridge/{key}"));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = log_texts(&case.folder().join("second.log"));
    let created: Vec<&str> = log.lines().filter(|line| line.starts_with("gate: remote created ")).collect();
    assert_eq!(created.len(), 1, "the sibling's bare alone is created: {log}");
    assert!(created[0].ends_with(&format!("{}.git", repo_name(&name))), "{created:?}");
    assert_ne!(sibling_pushed, "", "the sibling's snapshot was pushed: {outcome:?}");
    assert_eq!(sibling_bridge, "", "no bridge to the new bare: {outcome:?}");
    assert_ne!(
        builder_ref(&case, &format!("refs/gate-bridge/{key}")),
        "",
        "the main one's bridge: {outcome:?}"
    );
}

/// A pair's each repository sends its own history to its own bare: the sibling's base is its `origin/main` and its head
/// its `HEAD`, and the main repository's head is its own.
#[test]
fn a_pair_pushes_each_repo_s_history_into_its_own_bare() {
    let (case, _, name, sibling) = pair_case("client-pair-history", &[], sibling_repository);
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "main"]);
    let head = git(&case, &["rev-parse", "HEAD"]);
    let at = shown(&sibling);
    git(&case, &["-C", &at, "add", "-A"]);
    git(&case, &["-C", &at, "commit", "--quiet", "-m", "parent"]);
    let base = git(&case, &["-C", &at, "rev-parse", "HEAD"]);
    git(&case, &["-C", &at, "update-ref", "refs/remotes/origin/main", &base]);
    git(
        &case,
        &["-C", &at, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"],
    );
    fs::write(sibling.join("lib.txt"), "lib b\n").expect("the sibling's file can be changed");
    git(&case, &["-C", &at, "add", "-A"]);
    git(&case, &["-C", &at, "commit", "--quiet", "-m", "head"]);
    let sibling_head = git(&case, &["-C", &at, "rev-parse", "HEAD"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "a"]));
    let key = key_of(&events(&case));
    let pushed_base = sibling_builder_ref(&case, &name, &format!("refs/gate-base/{key}"));
    let pushed_head = sibling_builder_ref(&case, &name, &format!("refs/gate-head/{key}"));
    let main_head = builder_ref(&case, &format!("refs/gate-head/{key}"));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(pushed_base, base, "the sibling's origin default is its base");
    assert_eq!(pushed_head, sibling_head, "and its HEAD its head");
    assert_eq!(main_head, head, "the main repository's own HEAD, in its own bare");
}

/// A pair's sibling whose origin's default branch is `trunk` sees its own `origin/trunk` in its tree on the builder,
/// though the main repository has no origin at all.
#[test]
fn a_pair_s_sibling_resolves_its_own_origin_default() {
    let (case, leaf, name, sibling) = pair_case("client-pair-history-resolves", &[], sibling_repository);
    routed_with_cmd(&case, &repo_name(&leaf), &[&name]);
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "main"]);
    let at = shown(&sibling);
    git(&case, &["-C", &at, "add", "-A"]);
    git(&case, &["-C", &at, "commit", "--quiet", "-m", "trunk"]);
    let trunk = git(&case, &["-C", &at, "rev-parse", "HEAD"]);
    git(&case, &["-C", &at, "update-ref", "refs/remotes/origin/trunk", &trunk]);
    git(
        &case,
        &["-C", &at, "symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/trunk"],
    );
    fs::write(sibling.join("lib.txt"), "lib b\n").expect("the sibling's file can be changed");
    git(&case, &["-C", &at, "add", "-A"]);
    git(&case, &["-C", &at, "commit", "--quiet", "-m", "head"]);
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tree = format!(r"..\{name}");
    let command = ["cmd", "/d", "/c", "git", "-C", &tree, "rev-parse", "--verify", "origin/trunk"];

    let outcome = finish(client_gate(&case, "out.log", &steps, &command));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_ran_routed(&case, &steps, &outcome);
    let said: Vec<&str> = outcome.stdout.lines().map(str::trim).collect();
    assert!(said.contains(&trunk.as_str()), "the sibling's origin/trunk is its own: {outcome:?}");
}

/// `--test-remote-snapshot` snapshots every repository of a pair, the main one first: one line a repository, each
/// commit made in its own repository.
#[test]
fn the_snapshot_seam_snapshots_every_repo_of_a_pair() {
    let (case, _, _, sibling) = pair_case("snapshot-pair", &[], sibling_repository);

    let outcome = finish(case.gate(&snapshot_words("out.log", &[])));
    let commits: Vec<String> = outcome
        .stderr
        .lines()
        .filter_map(|line| line.strip_prefix(SAID))
        .map(|line| line.split_once(" bridge ").expect("the line names the bridge").0.to_owned())
        .collect();
    let in_sibling = commits
        .get(1)
        .map(|commit| git_out(&case, &[], &["-C", &shown(&sibling), "cat-file", "-t", commit]));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(commits.len(), 2, "one snapshot line a repository: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["cat-file", "-t", &commits[0]]), "commit", "the main one's first");
    assert_eq!(in_sibling.as_deref(), Some("commit"), "the sibling's second, in its own repository");
}

/// A pair whose sibling alone pins an SDK the builder lacks is refused `parity` before any push, the mismatch line and the
/// journal's missing entry naming the sibling's repository: each repository's own `global.json` is checked.
#[test]
fn a_pair_whose_sibling_pins_an_sdk_the_builder_lacks_is_refused_parity() {
    let (case, _, name, sibling) = pair_case("client-pair-parity", &[], |case, sibling| {
        sibling_repository(case, sibling);
        fs::write(sibling.join("global.json"), r#"{"sdk": {"version": "999.0.0"}}"#).expect("the sibling's global.json can be written");
    });
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]);
    gate.env("PATH", box_path_with_dotnet(&case, &[BUILDER_SDK]));

    let (pid, outcome) = finish_with_pid(gate);
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    let events_of_run = own(&case, pid);
    assert_eq!(fallbacks(&events_of_run), ["parity"], "{outcome:?}");
    let need = ".NET SDK 999.0.0 (rollForward patch)";
    assert_missing(&events_of_run, &json!({ "need": need, "has": BUILDER_SDK, "repo": repo_name(&name) }));
    let mismatch = format!(
        "gate: remote toolchain mismatch: {} needs {need}; builder has {BUILDER_SDK}",
        repo_name(&name)
    );
    assert!(outcome.stderr.lines().any(|said| said == mismatch), "{mismatch}: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "the preflight alone reached the builder");
    let key = key_of(&events(&case));
    assert_eq!(
        builder_ref(&case, &format!("refs/gate/{key}")),
        "",
        "nothing was pushed, the main repository first"
    );
}

/// A run of one repository whose push fails, through `local-ssh`, keeps the run here as `unreachable` with no run call,
/// and the command runs here, its output on standard output.
#[test]
fn a_run_whose_push_fails_falls_back_and_runs_here() {
    let case = client_case("client-push-fails");
    let steps = ssh_steps(&case, "ssh", &["ok", "fail-other"]);

    let outcome = finish(client_gate_through(
        &case,
        "local-ssh",
        "out.log",
        &steps,
        &[r".\tool.exe", "out", "ran here"],
    ));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "the command ran here: {outcome:?}");
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|line| line == "ran here"), "the command ran here: {log}");
    assert!(outcome.stderr.contains("gate: pushing the snapshot to "), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "git-receive-pack"], "no run call");
    assert_eq!(fallbacks(&events(&case)), ["unreachable"]);
}

/// A sibling that is a worktree of the main repository's own repository shares its refs, so the run stays here naming
/// it, before anything reaches the builder.
#[test]
fn a_pair_whose_sibling_shares_the_main_repository_stays_here() {
    let (case, leaf, name, sibling) = pair_case("client-pair-shared", &[], |case, sibling| {
        git(case, &["commit", "--quiet", "--allow-empty", "-m", "base"]);
        git(case, &["worktree", "add", "--quiet", "--detach", &shown(sibling)]);
    });
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));
    git(&case, &["worktree", "remove", "--force", &shown(&sibling)]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    let line = format!("gate: not routed: sibling {name} shares its git repository with {leaf}");
    assert_eq!(outcome.stderr.lines().filter(|said| *said == line).count(), 1, "said once: {outcome:?}");
    assert_eq!(calls(&steps), Vec::<String>::new(), "no call reached the builder");
    assert_eq!(fallbacks(&events(&case)), ["client"]);
}

/// The folder beside the sibling `sibling` named as it is with `suffix` after its name, emptied of what an earlier run
/// left there.
fn beside_sibling(sibling: &Path, suffix: &str) -> PathBuf {
    let name = sibling.file_name().expect("the sibling has a name").to_string_lossy();
    let folder = sibling.with_file_name(format!("{name}{suffix}"));
    if folder.exists() {
        fs::remove_dir_all(&folder).expect("a folder left by an earlier run can be removed");
    }
    folder
}

/// Asserts the command `out ran here` ran here, as the case's `out.log` shows: the attempt's lines, the pushes'
/// progress among them, come after the command's output, so the log's 20-line tail on stdout may not reach it.
fn assert_ran_here(case: &Case) {
    let log = log_texts(&case.folder().join("out.log"));
    assert!(log.lines().any(|line| line == "ran here"), "the command ran here: {log}");
}

/// The files of the commit `commit` in the builder's bare repository of the sibling `name`.
fn sibling_builder_files(case: &Case, name: &str, commit: &str) -> Vec<String> {
    let bare = shown(&case.folder().join("builder").join(format!("{}.git", repo_name(name))));
    let listed = git_out(case, &[], &["--git-dir", &bare, "ls-tree", "-r", "--name-only", commit]);
    listed.lines().map(str::to_owned).collect()
}

/// `core.worktree` written into a sibling's git config once the main repository's snapshot is taken, after the check
/// of where git finds it (`--test-remote-tamper after-first-snapshot:worktree`), moves none of the client's git calls:
/// the sibling's snapshot is of its own folder, so the canary folder's file is not pushed, and the check after its
/// save keeps the run here naming it, with no run call.
#[test]
fn a_sibling_whose_config_names_another_work_tree_after_its_check_pushes_none_of_it() {
    let (case, _, name, sibling) = pair_case("client-pair-worktree-later", &[], sibling_repository);
    let canary = beside_sibling(&sibling, "-canary");
    fs::create_dir_all(&canary).expect("the canary folder can be made");
    fs::write(canary.join("canary.txt"), "canary\n").expect("the canary's file can be written");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);
    let tuned = Tuned {
        extra: &["--test-remote-tamper", "after-first-snapshot:worktree"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]));
    let events = events(&case);
    let pushed = sibling_builder_ref(&case, &name, &format!("refs/gate/{}", key_of(&events)));
    let files = if pushed.is_empty() {
        Vec::new()
    } else {
        sibling_builder_files(&case, &name, &pushed)
    };
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");
    fs::remove_dir_all(&canary).expect("the canary folder can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_ran_here(&case);
    let line = format!("gate: not routed: sibling {name} changed its git location while it was held");
    assert!(outcome.stderr.lines().any(|said| said == line), "{line}: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "no run call");
    assert_eq!(fallbacks(&events), ["client"]);
    assert!(files.iter().any(|file| file == "lib.txt"), "the sibling's own file was pushed: {files:?}");
    assert!(
        !files.iter().any(|file| file == "canary.txt"),
        "the canary's file was not pushed: {files:?}"
    );
}

/// Writes a `reference-transaction` hook into the folder `hooks` that appends a line to the file `marker`.
fn marking_hook(hooks: &Path, marker: &Path) {
    fs::create_dir_all(hooks).expect("the hooks folder can be made");
    let marker = marker.to_string_lossy().replace('\\', "/");
    fs::write(hooks.join("reference-transaction"), format!("#!/bin/sh\necho ran >> '{marker}'\n")).expect("the hook can be written");
}

/// No hook of a pair's repository runs from the client's git calls: the main repository's `reference-transaction`
/// hook in its own hooks folder, and the sibling's in a folder its `core.hooksPath` names, each appending to a marker
/// file, leave no marker after a pair run that went remote and saved both repositories' refs.
#[test]
fn no_hook_of_a_pair_s_repositories_runs_from_the_client_s_git_calls() {
    let (case, _, _, sibling) = pair_case("client-pair-hooks", &[], sibling_repository);
    let markers = beside_sibling(&sibling, "-markers");
    let hooks = beside_sibling(&sibling, "-hooks");
    let (main_marker, sibling_marker) = (markers.join("main"), markers.join("sibling"));
    marking_hook(&case.folder().join(".git").join("hooks"), &main_marker);
    marking_hook(&hooks, &sibling_marker);
    git_out(&case, &[], &["-C", &shown(&sibling), "config", "core.hooksPath", &shown(&hooks)]);
    fs::create_dir_all(&markers).expect("the markers' folder can be made");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran there"]));
    let saved = git_out(&case, &[], &["-C", &shown(&sibling), "for-each-ref", "refs/gate-remote/"]);
    let marked = [main_marker.exists(), sibling_marker.exists()];
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");
    fs::remove_dir_all(&markers).expect("the markers' folder can be removed");
    fs::remove_dir_all(&hooks).expect("the hooks folder can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "{outcome:?}");
    assert_ne!(saved, "", "the sibling's ref was saved, a ref update its hook would see");
    assert_eq!(marked, [false, false], "no hook ran, the main one's then the sibling's: {outcome:?}");
}

/// A sibling whose ref cannot be saved after its push, its `refs/gate-remote` a file, keeps the run here naming it,
/// with no run call.
#[test]
fn a_sibling_whose_save_fails_stays_here_naming_it() {
    let (case, _, name, sibling) = pair_case("client-pair-save-fails", &[], |case, sibling| {
        sibling_repository(case, sibling);
        fs::write(sibling.join(".git").join("refs").join("gate-remote"), "").expect("the refs folder's place can be taken");
    });
    let steps = ssh_steps(&case, "ssh", &["ok", "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_ran_here(&case);
    let start = format!("gate: not routed: sibling {name} cannot be sent: ");
    assert!(outcome.stderr.lines().any(|said| said.starts_with(&start)), "{start}: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "no run call");
    assert_eq!(fallbacks(&events(&case)), ["client"]);
}

/// A pair whose main repository and sibling are each a .NET tree with no pin, so each needs this PC's newest major,
/// run with this PC's `PATH` `path`: the run falls back `parity`, the sibling's mismatch line naming 999, the major
/// this PC's stub lists. Its outcome.
fn a_pair_needing_the_pcs_major(case: &Case, sibling: &Path, name: &str, path: &OsString) -> Outcome {
    write(case, "src/App/App.csproj", "<Project />\n");
    fs::create_dir_all(sibling.join("src")).expect("the sibling's src folder can be made");
    fs::write(sibling.join("src").join("Lib.csproj"), "<Project />\n").expect("the sibling's project can be written");
    let steps = ssh_steps(case, "ssh", &["ok", "ok"]);
    let mut gate = dotnet_gate(case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]);
    gate.env("PATH", path);

    let (pid, outcome) = finish_with_pid(gate);

    assert_eq!(outcome.code, Some(0), "the run here passed: {outcome:?}");
    assert_eq!(fallbacks(&own(case, pid)), ["parity"], "{outcome:?}");
    let mismatch = format!(
        "gate: remote toolchain mismatch: {} needs a .NET 999 SDK; builder has {BUILDER_SDK}",
        repo_name(name)
    );
    assert!(outcome.stderr.lines().any(|said| said == mismatch), "{mismatch}: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "the preflight alone reached the builder");
    outcome
}

/// This PC's SDK list is read once per run however many of a pair's repositories need its major: the stub that lists
/// it notes each run.
#[test]
fn a_pair_reads_the_pcs_sdk_list_once() {
    let (case, _, name, sibling) = pair_case("client-pair-sdks-once", &[], sibling_repository);
    let marker = case.folder().join("ssh").join("pc-dotnet-ran");
    let pc = format!(">>\"{}\" echo ran\r\necho 999.0.100 [C:\\stub]\r\n", marker.display());
    let dotnet = box_path_with_pc_dotnet(&case, &[BUILDER_SDK], &pc);

    a_pair_needing_the_pcs_major(&case, &sibling, &name, &dotnet.path);
    let ran = fs::read_to_string(&marker).expect("this PC's dotnet ran");
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(ran.lines().count(), 1, "this PC's SDK list was read once: {ran:?}");
}

/// A folder inside a pair's sibling that `PATH` names before this PC's dotnet is skipped for this PC's SDK list, as one
/// inside the main worktree is: the `dotnet.cmd` there, which lists the builder's SDK and notes each run, never runs.
#[test]
fn a_path_folder_inside_a_sibling_is_not_run_for_the_sdk_list() {
    let (case, _, name, sibling) = pair_case("client-pair-path-in-sibling", &[], sibling_repository);
    let inside = sibling.join("bin");
    fs::create_dir_all(&inside).expect("the folder inside the sibling can be made");
    let marker = case.folder().join("ssh").join("sibling-dotnet-ran");
    let decoy = format!("@echo off\r\n>>\"{}\" echo ran\r\n{}", marker.display(), listing(&[BUILDER_SDK]));
    fs::write(inside.join("dotnet.cmd"), decoy).expect("the dotnet inside the sibling can be written");
    let dotnet = box_path_with_pc_dotnet(&case, &[BUILDER_SDK], "echo 999.0.100 [C:\\stub]\r\n");
    let mut folders: Vec<PathBuf> = std::env::split_paths(&dotnet.path).collect();
    folders.insert(1, inside);
    let path = std::env::join_paths(folders).expect("the folders join into a PATH");

    a_pair_needing_the_pcs_major(&case, &sibling, &name, &path);
    let ran = marker.exists();
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert!(!ran, "the dotnet.cmd inside the sibling ran");
}

#[test]
fn a_builder_gate_of_the_same_version_without_this_build_falls_back_version() {
    let case = client_case("client-version-no-build");
    let step = format!("version {}", env!("CARGO_PKG_VERSION"));
    let steps = ssh_steps(&case, "ssh", &[step.as_str()]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    // The same package version, another build: the whole text is compared, so this is not the builder's own gate.
    let line = format!(
        "gate: not routed: builder runs gate {}, this PC {}",
        env!("CARGO_PKG_VERSION"),
        build_version(&case)
    );
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: remote builder version; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["version"]);
}
