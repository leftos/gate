//! What a box run gives its command: its start marker, its subfolder, its environment and its `PATH`.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::calls::{Folders, ReadBack, box_call, gate_box, git, git_folder, lines, passed, path_with_git, payload};
use super::fixtures::{
    field, has_ref, refused_line, renamed, run_box, run_box_trying_once, run_box_with_env, run_box_with_path, snapshot, started_line, work_entries,
};
use super::prune;
use super::stubs::{handed, run_box_with_git_bin};
use crate::support::{Case, FAKE_TOOL, GATE, box_payload, shown};

#[test]
fn the_start_marker_comes_before_the_commands_first_output() {
    let case = Case::new("box_run_start_marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "first", "out", "first"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let marker = started_line(&payload);
    assert_eq!(said.iter().filter(|line| **line == marker).count(), 1, "one marker: {outcome:?}");
    let marked = said.iter().position(|line| *line == marker);
    let first = said.iter().position(|line| *line == "first");
    assert!(
        matches!((marked, first), (Some(marked), Some(first)) if marked < first),
        "the marker comes before the command's first line: {outcome:?}"
    );
    assert!(lines(&outcome.stdout).contains(&"first"), "{outcome:?}");
}

#[test]
fn a_busy_refusal_is_tagged_and_has_no_marker() {
    let case = Case::new("box_run_busy_tagged");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(field(&payload, "Lock"))
        .expect("the work folder's lock can be held");

    let outcome = run_box_trying_once(&case, &payload);

    drop(held);
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let tag = refused_line(&payload, "busy");
    assert_eq!(
        lines(&outcome.stderr),
        [tag.as_str(), "gate: remote work folder k is busy"],
        "the tag comes just before the busy line, and no marker: {outcome:?}"
    );
    assert!(!marker.exists(), "the command never ran");
}

/// A Windows box holds no `--lock` locks: a run asking for one is refused `lock` before its admission and its work
/// lock, so a held work folder still answers `lock`, not `busy`, and the command never runs.
#[test]
fn a_windows_box_refuses_run_lock_with_the_lock_tag_before_its_work_lock() {
    let case = Case::new("box_run_lock_refused");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    payload["RunLock"] = json!("mac-signing");
    payload["RunLockWait"] = json!(30);
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(field(&payload, "Lock"))
        .expect("the work folder's lock can be held");

    let outcome = run_box(&case, &payload);

    drop(held);
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let tag = refused_line(&payload, "lock");
    assert_eq!(
        lines(&outcome.stderr),
        [tag.as_str(), "gate: a Windows builder holds no --lock locks"],
        "the lock tag and its line, never busy and no marker: {outcome:?}"
    );
    assert!(!marker.exists(), "the command never ran");
}

#[test]
fn box_run_refuses_a_subfolder_outside_the_work_folder_and_deletes_the_back_ref() {
    let case = Case::new("box_run_subfolder_outside");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let commit = snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);
    let kelvin = "..\\\u{212A}\\x";
    let subs = [
        r"C:\elsewhere",
        "C:x",
        r"\rooted",
        r"\\server\share",
        r"\\?\C:\x",
        "/x",
        r"..\k-sibling",
        "sub/../../x",
        kelvin,
    ];
    for sub in subs {
        git(&[
            &format!("--git-dir={}", field(&payload, "Bare")),
            "update-ref",
            "refs/gate-back/k",
            &commit,
        ]);
        payload["Subfolder"] = json!(sub);

        let outcome = run_box(&case, &payload);

        assert_eq!(outcome.code, Some(2), "{sub}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{sub}");
        assert_eq!(
            outcome.stderr,
            format!("gate: remote subfolder {sub} is not a folder inside the work folder\n")
        );
        assert!(!has_ref(&payload, "refs/gate-back/k"), "{sub}: the back ref is deleted");
        assert_eq!(work_entries(&payload), laid, "{sub}: nothing is checked out");
    }
}

#[test]
fn box_run_runs_the_command_in_its_subfolder() {
    let case = Case::new("box_run_subfolder");
    let mut payload = box_payload(&case, "k", &[r".\x.cmd"]);
    payload["Subfolder"] = json!("sub");
    snapshot(&case, &mut payload, &[("sub/x.cmd", "@cd\r\n@echo y>made.txt\r\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let folder = Path::new(field(&payload, "Work")).join("sub");
    assert!(
        outcome.stdout.trim_end().eq_ignore_ascii_case(&folder.to_string_lossy()),
        "the command runs in Work\\sub: {outcome:?}"
    );
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:sub/made.txt"]), "y");
}

/// The box's push of its back commit, after the run's preflight, starts no gc in the shared bare repository, one due for
/// a gc that would end before the push does: its loose objects stay loose. The bare starts with `receive.autogc` and
/// `maintenance.auto` true, git's own defaults, which the suite's git config turns off, and with the maintenance strategy
/// that goes by `gc.auto`.
#[test]
fn box_run_s_back_push_starts_no_gc_in_a_bare_due_for_one() {
    let case = Case::new("box_run_back_push_no_gc");
    let mut payload = box_payload(&case, "k", &[r".\x.cmd"]);
    snapshot(&case, &mut payload, &[("x.cmd", "@echo y>made.txt\r\n")]);
    let bare = PathBuf::from(field(&payload, "Bare"));
    prune::bare_due_gc(&case, &bare);
    let settings = [
        ("gc.autoDetach", "false"),
        ("maintenance.auto", "true"),
        ("maintenance.strategy", "gc"),
        ("receive.autogc", "true"),
    ];
    for (setting, value) in settings {
        git(&[&format!("--git-dir={}", shown(&bare)), "config", setting, value]);
    }
    passed(&gate_box(&case, "preflight", &self::payload(&payload), None));
    // The objects named, never counted: the id of a commit the case or the run makes may start with 17 too.
    let loose_in_17 = || -> BTreeSet<OsString> {
        let entries = fs::read_dir(bare.join(r"objects\17")).map(|entries| entries.flatten().map(|entry| entry.file_name()).collect());
        entries.unwrap_or_default()
    };
    let due = loose_in_17();
    assert!(due.len() >= 2, "the bare is due for a gc: {due:?}");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(has_ref(&payload, "refs/gate-back/k"), "the run pushed its back commit: {outcome:?}");
    let left = loose_in_17();
    assert!(left.is_superset(&due), "no gc packed them: {left:?} of {due:?}: {outcome:?}");
}

#[test]
fn box_run_gives_the_command_its_run_s_compiler_server_id() {
    let case = Case::new("box_run_compiler_server_id");
    let mut payload = box_payload(&case, "k", &[r".\servers.cmd"]);
    let script = "@echo %SharedCompilationId% %MSBUILDNODEHANDSHAKESALT% %MSBUILDUSESERVER% %DOTNET_CLI_USE_MSBUILD_SERVER% \
                  %MSBUILDDISABLENODEREUSE% %_MSPDBSRV_ENDPOINT_%\r\n";
    snapshot(&case, &mut payload, &[("servers.cmd", script)]);

    // Node reuse inherited on, so the case sees the box turn it off rather than a gate above the suite's own run.
    let outcome = run_box_with_env(&case, &payload, "MSBUILDDISABLENODEREUSE", "0");

    let run = format!("gate-box-{}", field(&payload, "Nonce"));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{run} {run} 0 0 1 {run}\n"),
        "the command's servers are named by its run, the MSBuild server and node reuse off: {outcome:?}"
    );
}

#[test]
fn box_run_gives_the_command_the_payloads_env() {
    let case = Case::new("box_run_env");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env", "GATE362_PROBE", "env", "NuGetAudit"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    payload["Env"] = json!({"GATE362_PROBE": "x", "NuGetAudit": "false"});

    // Inherited under the same name, so the case sees the payload's pair replace the box's own value.
    let outcome = run_box_with_env(&case, &payload, "GATE362_PROBE", "inherited");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "x\nfalse\n",
        "the command reads the payload's Env, not the box's own: {outcome:?}"
    );
}

/// The line a preflight says when it finds no trusted Git `bin` for a routed command's `PATH`.
const NO_GIT_BIN: &str = "gate: remote path: Git's bin is not trusted here; bash resolves by the machine PATH";

/// A fake Git root under the case folder: `cmd\git.cmd` forwarding to the real git with the same words, `usr\bin`'s
/// keeper and runtime, and `bin\bash.exe`. Every folder is this user's own, so the keeper's owner check refuses it.
fn user_owned_git_root(case: &Case) -> PathBuf {
    let root = case.folder().join("fake-git");
    let cmd = root.join("cmd");
    let usr_bin = root.join("usr").join("bin");
    let bin = root.join("bin");
    for folder in [&cmd, &usr_bin, &bin] {
        fs::create_dir_all(folder).expect("the fake git's folders can be made");
    }
    let real = git_folder().join("git.exe");
    fs::write(cmd.join("git.cmd"), format!("@echo off\r\n\"{}\" %*\r\n", shown(&real))).expect("the git shim can be written");
    for name in ["cat.exe", "msys-2.0.dll"] {
        fs::write(usr_bin.join(name), "").expect("the keeper's names can be made");
    }
    fs::write(bin.join("bash.exe"), "").expect("the bash name can be made");
    root
}

#[test]
fn box_run_puts_git_s_bin_first_on_the_command_s_path() {
    let case = Case::new("box_run_git_bin_first");
    let root = case.folder().join("fake-git");
    let bin = root.join("bin");
    let usr_bin = root.join("usr").join("bin");
    fs::create_dir_all(&usr_bin).expect("the fake usr\\bin can be made");
    fs::create_dir_all(&bin).expect("the fake bin can be made");
    let path = path_with_git(&[]);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env", "PATH"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_git_bin(&case, &payload, &bin, Some(&path));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{};{}\n", bin.to_str().expect("the case folder is Unicode"), path.to_string_lossy()),
        "Git's bin is first and the box's own PATH is kept whole: {outcome:?}"
    );
    assert!(
        !outcome.stdout.contains(usr_bin.to_str().expect("the case folder is Unicode")),
        "usr\\bin is not on the command's PATH: {outcome:?}"
    );
}

#[test]
fn box_run_resolves_a_bare_bash_to_git_s_bash() {
    let case = Case::new("box_run_bare_bash");
    let root = case.folder().join("fake-git");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("the fake bin can be made");
    fs::copy(FAKE_TOOL, bin.join("bash.exe")).expect("fake-tool can stand for Git's bash");
    // A bash that comes earlier on the box's own PATH, so a first word resolved there would be seen to run it.
    let other = case.folder().join("other");
    fs::create_dir_all(&other).expect("the other bash's folder can be made");
    fs::write(other.join("bash.cmd"), "@echo off\r\necho other-bash ran\r\n").expect("the other bash can be written");
    let path = path_with_git(&[other]);
    let mut payload = box_payload(&case, "k", &["bash", "out", "git-bash ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_git_bin(&case, &payload, &bin, Some(&path));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "git-bash ran\n", "Git's bash ran, not the box's own: {outcome:?}");
}

#[test]
fn box_run_leaves_path_alone_when_git_s_bin_is_not_trusted() {
    let case = Case::new("box_run_git_bin_untrusted");
    let root = user_owned_git_root(&case);
    let path = path_with_git(&[root.join("cmd")]);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env", "PATH"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_path(&case, &payload, Some(&path));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n", path.to_string_lossy()),
        "the command's PATH is the box's own: {outcome:?}"
    );
    assert!(
        !outcome.stdout.contains(NO_GIT_BIN) && !outcome.stderr.contains(NO_GIT_BIN),
        "a run says nothing about the PATH; its preflight does: {outcome:?}"
    );
}

/// Git for Windows' own git.exe folder (`<root>\ucrt64\bin` or `<root>\mingw64\bin`), not the `cmd\git.exe` wrapper,
/// which puts `usr\bin` on PATH itself; None where Git's install has no such git.exe.
fn inner_git_folder() -> Option<PathBuf> {
    let folder = git_folder();
    let root = if folder.ends_with("cmd") {
        folder.parent()
    } else {
        folder.parent().and_then(Path::parent)
    }
    .expect("git's folder lies inside Git's install")
    .to_path_buf();
    ["ucrt64", "mingw64", "clangarm64"]
        .iter()
        .map(|environment| root.join(environment).join("bin"))
        .find(|bin| bin.join("git.exe").is_file())
}

/// Proves the fault only where Git for Windows' inner git is installed, which is this PC; elsewhere it skips.
#[test]
#[expect(clippy::print_stderr, reason = "a case this machine cannot test says so in its output")]
fn box_run_fetches_when_the_caller_s_msystem_is_set_and_only_git_s_own_folder_is_on_path() {
    let Some(inner) = inner_git_folder() else {
        eprintln!("skipped: no Git for Windows inner git.exe beside {}", git_folder().display());
        return;
    };
    let case = Case::new("box_run_msystem_inner_git");
    let path = std::env::join_paths([inner]).expect("one folder joins into a PATH");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let mut call = box_call(&case, &["box", "run"], &self::payload(&payload));
    call.env("PATH", &path);
    call.env("MSYSTEM", "UCRT64");

    let outcome = call.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
}

#[test]
fn box_preflight_says_the_path_line_once_when_git_s_bin_is_not_trusted() {
    let case = Case::new("box_preflight_git_bin_untrusted");
    let folders = Folders::new(&case);
    let root = user_owned_git_root(&case);
    let path = path_with_git(&[root.join("cmd")]);

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path));

    let printed = passed(&outcome);
    assert_eq!(
        printed.iter().filter(|line| **line == NO_GIT_BIN).count(),
        1,
        "the line once among the preflight's: {outcome:?}"
    );
    assert!(!outcome.stderr.contains(NO_GIT_BIN), "the line is the preflight's own: {outcome:?}");
}

#[test]
fn box_run_tells_its_command_the_box_exe_and_job() {
    let case = Case::new("box_run_box_names");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env", "GATE_BOX_JOB", "env", "GATE_BOX_EXE"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n{GATE}\n", handed(field(&payload, "Job"))),
        "the command reads the job the payload named, as it reaches it from its session, and the box's own image: {outcome:?}"
    );
}

#[test]
fn box_run_turns_the_event_log_provider_off_for_the_command() {
    let case = Case::new("box_run_event_log_off");
    let mut payload = box_payload(&case, "k", &[r".\eventlog.cmd"]);
    snapshot(
        &case,
        &mut payload,
        &[("eventlog.cmd", "@echo %Logging__EventLog__LogLevel__Default%\r\n")],
    );

    // Inherited at another level, so the case sees the box set its own value rather than pass one through.
    let outcome = run_box_with_env(&case, &payload, "Logging__EventLog__LogLevel__Default", "Warning");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "None\n",
        "a .NET host the command starts logs nothing to the Event Log, which the command's token cannot write: {outcome:?}"
    );
}

#[test]
fn box_run_turns_the_event_log_provider_off_under_the_colon_spelling_too() {
    let case = Case::new("box_run_event_log_off_colon");
    let mut payload = box_payload(&case, "k", &[r".\colon.cmd"]);
    snapshot(&case, &mut payload, &[("colon.cmd", "@set \"Logging:EventLog:LogLevel:Default\"\r\n")]);

    // The colon spelling .NET reads as the same key, inherited, so one spelling left behind cannot outvote the other.
    let outcome = run_box_with_env(&case, &payload, "Logging:EventLog:LogLevel:Default", "Warning");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "Logging:EventLog:LogLevel:Default=None\n",
        "both spellings of the key say None, whichever .NET reads first: {outcome:?}"
    );
}

#[test]
fn box_run_replaces_an_inherited_compiler_server_id() {
    let case = Case::new("box_run_compiler_server_id_inherited");
    let mut payload = box_payload(&case, "k", &[r".\servers.cmd"]);
    snapshot(&case, &mut payload, &[("servers.cmd", "@echo %SharedCompilationId%\r\n")]);

    let outcome = run_box_with_env(&case, &payload, "SharedCompilationId", "other");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("gate-box-{}\n", field(&payload, "Nonce")),
        "the run's id replaces the box's inherited value: {outcome:?}"
    );
}

#[test]
fn box_run_refuses_an_identity_name_outside_the_git_identity() {
    let case = Case::new("box_run_identity_refused");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd"]);
    snapshot(&case, &mut payload, &[("write.cmd", "@echo x>new.txt\r\n")]);
    let mut laid = renamed(&payload, 1);
    laid["Command"] = json!([FAKE_TOOL, "exit", "0"]);
    assert_eq!(run_box(&case, &laid).code, Some(0), "the first run lays the folder out");
    let entries = work_entries(&payload);
    payload["Identity"] = json!({
        "GIT_AUTHOR_NAME": "a",
        "GIT_CONFIG_COUNT": "1",
        "GIT_CONFIG_KEY_0": "core.fsmonitor",
        "GIT_CONFIG_VALUE_0": "C:/x/evil.exe",
    });

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        "gate: box payload Identity may set only GIT_AUTHOR_* and GIT_COMMITTER_* names: GIT_CONFIG_COUNT\n"
    );
    assert_eq!(work_entries(&payload), entries, "nothing is checked out or run");
}

#[test]
fn box_run_refuses_a_malformed_env() {
    let case = Case::new("box_run_env_refused");
    let many = Value::Object((0..65).map(|number| (format!("A{number}"), json!("v"))).collect());
    let hundred_thousand = Value::Object((0..100_000).map(|number| (format!("A{number:06}"), json!("v"))).collect());
    // A name of 250 characters refused as the gate's own: its first 200 are shown.
    let long_name = format!("GATE_{}", "x".repeat(245));
    let long_line = format!("gate: box payload Env sets GATE_{}…: GATE_ names are the gate's", "x".repeat(195));
    let long_env = Value::Object(std::iter::once((long_name, json!("c"))).collect());
    // A name holding a character no name may hold: its first 200 characters are shown, the control character among them
    // escaped.
    let escaped_name = format!("GATE_{}\u{1b}{}", "x".repeat(194), "y".repeat(50));
    let escaped_line = format!("gate: box payload Env has a malformed name 'GATE_{}\\u{{1b}}…'", "x".repeat(194));
    let escaped_env = Value::Object(std::iter::once((escaped_name, json!("c"))).collect());
    let refusing = [
        (json!("A=b"), "gate: box payload Env is not an object of texts"),
        (json!({"A": 1}), "gate: box payload Env is not an object of texts"),
        (
            json!({"NuGetAudit": "false", "NUGETAUDIT": "true"}),
            "gate: box payload Env names NUGETAUDIT twice",
        ),
        (json!({"ZZ_A_X": "a", "zz_a_x": "b"}), "gate: box payload Env names zz_a_x twice"),
        (json!({"ZZ_\u{c4}_X": "a"}), "gate: box payload Env has a malformed name 'ZZ_\u{c4}_X'"),
        (
            json!({"MSBUILDUSESERVER": "1"}),
            "gate: box payload Env sets MSBUILDUSESERVER, which the gate sets itself",
        ),
        (
            json!({"PATH": "C:\\x"}),
            "gate: box payload Env sets PATH, a machine path the builder keeps",
        ),
        (
            json!({"GODOT_PATH": "C:\\x\\Godot_console.exe"}),
            "gate: box payload Env sets GODOT_PATH, a machine path the builder keeps",
        ),
        (
            json!({"GATE_OTHER": "1"}),
            "gate: box payload Env sets GATE_OTHER: GATE_ names are the gate's",
        ),
        (json!({"A": "b\u{0}c"}), "gate: box payload Env gives A a value holding NUL"),
        (json!({"A=B": "c"}), "gate: box payload Env has a malformed name 'A=B'"),
        (json!({"": "c"}), "gate: box payload Env has a malformed name ''"),
        (json!({"A=\u{1b}": "c"}), "gate: box payload Env has a malformed name 'A=\\u{1b}'"),
        (long_env, long_line.as_str()),
        (escaped_env, escaped_line.as_str()),
        (many, "gate: box payload Env is over its cap of 64 names or 32 KiB"),
        (hundred_thousand, "gate: box payload Env is over its cap of 64 names or 32 KiB"),
    ];

    // One run lays the work folder out, so each refusal is shown to leave it as it was.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env", "A"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);

    for (env, line) in refusing {
        let mut refused = payload.clone();
        refused["Env"] = env;

        let outcome = run_box(&case, &refused);

        assert_eq!(outcome.code, Some(2), "{line}: {outcome:?}");
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, format!("{line}\n"), "{outcome:?}");
        assert_eq!(work_entries(&payload), laid, "nothing is checked out or run");
    }
}
