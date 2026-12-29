//! The cases of what a run's command is given: its login PATH, its tool versions' roots and its own temp folder.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gate_wire::{Refusal, busy_line, refused_line};
use serde_json::{Value, json};

use crate::console::{Output, RecordingSink, Stream};
use crate::files::{Locked, effective_uid, take_lock};
use crate::git::test_program::{self, real_git};
use crate::lines::{Login, absolute_login, login_path_line};
use crate::probe::tests::fake_godot;
use crate::run::readying::{login_read, prepare};
use crate::run::temp::{temp_made, test_template};
use crate::run::{REFUSED_STATUS, Watches, run_along};

use super::{
    Case, KEY, NONCE, after_checkout, decoded, err_of, free_watches, git, identity, own_path, quiet_periods, ran, stderr_of, tmp_cleared,
    tmpdir_seen, whole_run,
};

/// Whether [`counted_login`] was called.
static LOGIN_READ: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A login shell's `PATH` that cannot be read, noting that it was asked for.
fn counted_login() -> Result<Login, String> {
    LOGIN_READ.store(true, std::sync::atomic::Ordering::SeqCst);
    Err("the case's login shell".to_owned())
}

/// The snapshot grep of a repo with no digest that git cannot run (a shim answers it 128, as git does over a blob
/// it cannot read) fails the run with git's status and first line, rather than answering no and checking out with
/// no scratch folder.
#[test]
fn a_snapshot_grep_that_fails_says_the_lfs_listing_failed() {
    let case = Case::new("lfs-grep-failed");
    // The source's own attributes unset every filter, so the case needs no git-lfs to commit under one.
    let source = case.source();
    git(&["init", "-q", source.to_str().expect("the temp folder is UTF-8")]);
    fs::create_dir_all(source.join(".git/info")).expect("the info folder is made");
    fs::write(source.join(".git/info/attributes"), "* -filter\n").expect("the source's attributes are written");
    let commit = case.snapshot(&[(".gitattributes", "*.bin filter=lfs\n"), ("raw.bin", "raw\n")]);
    let shim = case.base.with_file_name("git-shim");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in\n*\" --untracked \"*) ;;\n\
         *\" grep -q -F -e filter=lfs \"*) echo 'fatal: the shim cannot grep' >&2; exit 128;;\nesac\nexec '{git}' \"$@\"\n",
        git = real_git().display()
    );
    fs::write(&shim, script).expect("the shim is written");
    fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the shim is made runnable");
    test_program::set(&shim);
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, 128, "{said:?}");
    let line = "gate: remote lfs listing failed (status 128): fatal: the shim cannot grep";
    assert!(said.iter().any(|said| said == line), "{line}: {said:?}");
    assert!(!Path::new(&format!("{}/lfs-run", case.root())).exists(), "no scratch folder was made");
}

/// A login shell whose `GATE_GODOT_ROOT` is set but whose `PATH` holds no absolute folder.
fn relative_login() -> Result<Login, String> {
    absolute_login(Login {
        path: "bin:".to_owned(),
        godot_root: Some("/Users/b/godot".to_owned()),
        blender_root: Some("/Users/b/blender".to_owned()),
    })
}

#[test]
fn a_login_shell_that_cannot_be_read_keeps_the_box_s_path_and_gives_no_godot_root() {
    let output = Output::new(RecordingSink::default());
    let failed = || Err("the case's login shell".to_owned());
    assert_eq!(login_read(&output, failed), None, "the box's own PATH and no root");
    assert_eq!(
        login_read(&output, relative_login),
        None,
        "a PATH that cannot be used drops the root with it"
    );
    assert_eq!(
        err_of(&output),
        [
            login_path_line("the case's login shell"),
            login_path_line("said a PATH with no absolute folder")
        ]
    );
    let both = || {
        absolute_login(Login {
            path: "/usr/bin::bin".to_owned(),
            godot_root: Some("/Users/b/godot".to_owned()),
            blender_root: Some("/Users/b/blender".to_owned()),
        })
    };
    assert_eq!(
        login_read(&output, both),
        Some(Login {
            path: "/usr/bin".to_owned(),
            godot_root: Some("/Users/b/godot".to_owned()),
            blender_root: Some("/Users/b/blender".to_owned()),
        })
    );
}

/// A login shell that cannot be read.
fn unread_login() -> Result<Login, String> {
    Err("the case's login shell".to_owned())
}

#[test]
fn a_blender_version_with_a_login_shell_that_cannot_be_read_ends_127_saying_so() {
    let case = Case::new("blender-login-unread");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let keys = json!({
        "Command": ["true"],
        "Identity": identity(),
        "BlenderVersion": "5.2.2",
        "EngineEnv": { "MY_BLENDER": "blender" },
    });
    let payload = decoded(&case.json(&commit, &keys));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_along(&payload, &output, &free_watches(), unread_login);
    let err = err_of(&output);
    assert_eq!(status, 127, "{err:?}");
    let why = "gate: could not resolve blender 5.2.2: the login shell could not be read: the case's login shell";
    assert!(err.iter().any(|line| line == why), "{err:?}");
}

thread_local! {
    /// What [`godot_login`] gives this thread's runs as the login shell's.
    static GODOT_LOGIN: std::cell::RefCell<Option<Login>> = const { std::cell::RefCell::new(None) };
}

/// The login shell this thread's case set ([`godot_login_set`]), else the box's own `PATH` and no Godot root.
fn godot_login() -> Result<Login, String> {
    GODOT_LOGIN.with(|login| login.borrow().clone()).map_or_else(own_path, Ok)
}

/// Makes this thread's runs read `front` before the box's own `PATH`, and `root` as the Godot root.
fn godot_login_set(front: Option<&Path>, root: Option<&Path>) {
    let own = std::env::var("PATH").expect("PATH is set");
    let login = Login {
        path: front.map_or_else(|| own.clone(), |front| format!("{}:{own}", front.display())),
        godot_root: root.map(|root| root.display().to_string()),
        blender_root: None,
    };
    GODOT_LOGIN.with(|cell| *cell.borrow_mut() = Some(login));
}

/// A case whose login shell's Godot root holds the install of 4.7.2 only, its program a script that says its words
/// and its `GODOT_PATH`, `|`-joined; the case and that program's path.
fn godot_case(name: &str) -> (Case, String) {
    let case = Case::new(name);
    let root = case.base.with_file_name("godot-root");
    let program = fake_godot(&root, "4.7.2", "#!/bin/sh\nprintf '%s|%s\\n' \"$*\" \"${GODOT_PATH-unset}\"\n");
    godot_login_set(None, Some(&root));
    (case, program.display().to_string())
}

/// Runs `command` with the payload keys `extra` along [`godot_login`]; the status, the command's own lines on
/// standard output, and the lines said on standard error, the run's start marker among them.
fn godot_run(case: &Case, command: &[&str], extra: &Value) -> (u8, Vec<String>, Vec<String>) {
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let mut keys = json!({ "Command": command, "Identity": identity() });
    if let (Some(keys), Some(extra)) = (keys.as_object_mut(), extra.as_object()) {
        keys.extend(extra.clone());
    }
    let payload = decoded(&case.json(&commit, &keys));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_along(&payload, &output, &free_watches(), godot_login);
    let out = output
        .sink()
        .said()
        .into_iter()
        .filter(|(stream, _)| *stream == Stream::Out)
        .map(|(_, line)| line)
        .collect();
    (status, out, err_of(&output))
}

/// A command that says its `GODOT_PATH`, or `unset`.
const SAYS_GODOT_PATH: [&str; 3] = ["/bin/sh", "-c", "printf '%s\\n' \"${GODOT_PATH-unset}\""];

#[test]
fn a_godot_word_of_a_run_with_a_version_runs_its_install_with_godot_path_naming_it() {
    let (case, program) = godot_case("godot-installed");
    let version = json!({ "GodotVersion": "4.7.2" });
    let words = ["Godot_console", "--headless", "--path", "src/X", "--build-solutions", "--quit"];
    let (status, out, err) = godot_run(&case, &words, &version);
    assert_eq!(status, 0, "{err:?}");
    assert_eq!(out, [format!("--headless --path src/X --build-solutions --quit|{program}")]);
    let (status, out, err) = godot_run(&case, &SAYS_GODOT_PATH, &version);
    assert_eq!((status, out), (0, vec![program]), "any other word runs as written: {err:?}");
}

#[test]
fn a_payload_env_setting_godot_path_is_refused() {
    let (case, _) = godot_case("godot-path");
    let theirs = json!({ "GodotVersion": "4.7.2", "Env": { "GODOT_PATH": "/theirs/godot" } });
    let (status, out, err) = godot_run(&case, &SAYS_GODOT_PATH, &theirs);
    assert_eq!((status, out), (2, vec![]), "the caller's is refused: {err:?}");
    assert_eq!(err, ["gate: box payload Env sets GODOT_PATH, a machine path the builder keeps"]);
}

#[test]
fn a_godot_word_whose_version_has_no_install_fails_127_never_using_the_path() {
    let (case, _) = godot_case("godot-missing");
    // A Godot console word the login PATH holds, which the run must not fall back to.
    let shims = case.base.with_file_name("path-godot");
    fs::create_dir_all(&shims).expect("the PATH folder is made");
    let on_path = shims.join("Godot_console");
    fs::write(&on_path, "#!/bin/sh\necho from-path\n").expect("the PATH's Godot is written");
    fs::set_permissions(&on_path, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("it is made runnable");
    godot_login_set(Some(&shims), Some(&case.base.with_file_name("godot-root")));
    let words = ["Godot_console", "--quit"];
    let (status, out, err) = godot_run(&case, &words, &json!({}));
    assert_eq!(
        (status, out),
        (0, vec!["from-path".to_owned()]),
        "no version runs the word as written: {err:?}"
    );

    let unstarted = "gate: remote could not start Godot_console: No such file or directory (os error 2)".to_owned();
    let (status, out, err) = godot_run(&case, &words, &json!({ "GodotVersion": "4.8.0" }));
    assert_eq!(status, 127, "{err:?}");
    assert!(out.is_empty() && err.contains(&unstarted), "{out:?} {err:?}");
    godot_login_set(Some(&shims), None);
    let (status, out, err) = godot_run(&case, &words, &json!({ "GodotVersion": "4.7.2" }));
    assert_eq!(status, 127, "no Godot root is Godot missing: {err:?}");
    assert!(out.is_empty() && err.contains(&unstarted), "{out:?} {err:?}");
}

#[test]
fn a_run_in_a_subfolder_gives_its_command_that_folder_as_its_pwd() {
    let case = Case::new("pwd-subfolder");
    let commit = case.snapshot(&[("sub/a.txt", "a\n")]);
    let keys = json!({ "Command": ["/usr/bin/printenv", "PWD"], "Identity": identity(), "Subfolder": "sub" });
    let (status, said) = whole_run(&case.json(&commit, &keys));
    assert_eq!(status, 0, "{said:?}");
    let out: Vec<&String> = said.iter().filter(|(stream, _)| *stream == Stream::Out).map(|(_, line)| line).collect();
    assert_eq!(out, [&format!("{}/sub", case.work())], "{said:?}");
}

#[test]
fn a_busy_run_reads_no_login_path_and_says_no_path_line() {
    let case = Case::new("busy-no-login");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let held = take_lock(Path::new(&case.lock()));
    assert!(matches!(held, Ok(Locked::Held(_))), "the case holds the work lock");
    let payload = decoded(&case.json(&commit, &json!({})));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let one_try = Watches {
        lock_wait: Some(Duration::ZERO),
        ..free_watches()
    };
    let status = run_along(&payload, &output, &one_try, counted_login);
    assert_eq!(status, REFUSED_STATUS);
    assert!(!LOGIN_READ.load(std::sync::atomic::Ordering::SeqCst), "no login shell was asked for");
    let err = err_of(&output);
    assert!(!err.iter().any(|line| line.starts_with("gate: remote path:")), "{err:?}");
    assert_eq!(err, [refused_line(NONCE, Refusal::Busy), busy_line(KEY)]);
}

#[test]
fn a_run_s_tmp_folder_is_made_by_mkdtemp_private_to_the_builder_and_short() {
    let case = Case::new("tmp-made");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let payload = decoded(&case.json(&commit, &json!({})));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let mut ready = prepare(&payload, &output, quiet_periods(), own_path).expect("the run is ready");
    let temp = ready.temp.as_ref().expect("the run made a temp folder");
    let (path, tmpdir) = (temp.path().to_owned(), temp.tmpdir().to_owned());
    tmp_cleared(&mut ready);
    drop(ready);
    let name = path.to_str().expect("the folder's name is UTF-8").to_owned();
    assert!(name.starts_with("/tmp/gate.") && name.len() == "/tmp/gate.".len() + 8, "{name}");
    assert_eq!(tmpdir, format!("{name}/"));
    assert!(tmpdir.len() < 38, "the TMPDIR leaves room for .NET's pipes: {tmpdir}");
    assert!(!path.exists(), "the case removed it");
    assert_eq!(after_checkout(&stderr_of(&output)), Vec::<String>::new());

    let mut again = prepare(&payload, &output, quiet_periods(), own_path).expect("the run is ready again");
    let other = again.temp.as_ref().expect("the run made a temp folder").path().to_owned();
    let meta = fs::symlink_metadata(&other).expect("the folder is there");
    tmp_cleared(&mut again);
    assert_ne!(other, path, "each run makes a folder of its own");
    assert!(meta.is_dir(), "a folder, not a link");
    assert_eq!(meta.mode() & 0o7777, 0o700, "private to its owner");
    assert_eq!(meta.uid(), effective_uid(), "owned by the builder user");
}

#[test]
fn a_run_s_tmp_folder_keeps_setgid_on_a_file_made_in_it() {
    let temp = temp_made().expect("the run's temp folder is made");
    let folder = fs::symlink_metadata(temp.path());
    let file = temp.path().join("setgid");
    let written = fs::write(&file, "")
        .and_then(|()| fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o2700)))
        .and_then(|()| fs::symlink_metadata(&file));
    let removed = fs::remove_dir_all(temp.path());
    removed.expect("the case removes the folder");
    let folder = folder.expect("the folder is there");
    let mode = written.expect("the file is made setgid").mode();
    // SAFETY: `getegid` takes nothing, touches no memory and always succeeds.
    let egid = unsafe { libc::getegid() };
    assert_eq!(
        mode & 0o7777,
        0o2700,
        "chmod kept S_ISGID in the run's TMPDIR (folder group {})",
        folder.gid()
    );
    assert_eq!(folder.gid(), egid, "the folder takes the builder user's own group");
}

#[test]
fn a_run_s_tmp_folder_is_its_command_s_tmpdir_and_gone_after_a_passing_or_a_failing_command() {
    for (name, code) in [("tmp-passing", 0_u8), ("tmp-failing", 3)] {
        let case = Case::new(name);
        let commit = case.snapshot(&[("a.txt", "a\n")]);
        let seen = case.base.with_file_name("seen");
        let script = format!("printf %s \"$TMPDIR\" > '{}'; test -d \"$TMPDIR\" || exit 9; exit {code}", seen.display());
        let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", &script]));
        assert_eq!(status, code, "{said:?}");
        let tmpdir = tmpdir_seen(&seen);
        assert!(tmpdir.starts_with("/tmp/gate.") && tmpdir.ends_with('/'), "{tmpdir}");
        assert!(!Path::new(&tmpdir).exists(), "the folder is gone after the run: {tmpdir}");
        assert!(matches!(take_lock(Path::new(&case.lock())), Ok(Locked::Held(_))), "the lock is let go");
    }
}

#[test]
fn a_caller_s_tmpdir_is_the_command_s_as_given_and_no_tmp_folder_is_made() {
    let case = Case::new("tmp-caller");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let theirs = case.base.with_file_name("theirs");
    fs::create_dir_all(&theirs).expect("the caller's folder is made");
    let given = format!("{}/", theirs.display());
    let seen = case.base.with_file_name("seen");
    let script = format!("printf %s \"$TMPDIR\" > '{}'", seen.display());
    let json = case.json(
        &commit,
        &json!({"Command": ["/bin/sh", "-c", script], "Identity": identity(), "Env": {"TMPDIR": given}}),
    );
    let payload = decoded(&json);
    let output = Arc::new(Output::new(RecordingSink::default()));
    let ready = prepare(&payload, &output, quiet_periods(), own_path).expect("the run is ready");
    assert!(ready.temp.is_none(), "no folder of the box's own");
    drop(ready);
    let (status, said) = whole_run(&json);
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(tmpdir_seen(&seen), given);
    assert!(theirs.is_dir(), "the caller's folder is left");
}

#[test]
fn a_tmp_folder_that_cannot_be_made_refuses_the_run_75_with_the_layout_tag() {
    let case = Case::new("tmp-unmade");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    test_template::set(c"/nonexistent-gate-box-unix-folder/gate.XXXXXXXX");
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    let said = after_checkout(&said);
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said.first(), Some(&refused_line(NONCE, Refusal::Layout)), "{said:?}");
    assert!(
        said.last()
            .is_some_and(|line| line.starts_with("gate: remote could not make the run's temp folder in /tmp: ")),
        "{said:?}"
    );
}

#[test]
fn a_nuget_scratch_refusal_leaves_no_run_temp_folder() {
    let case = Case::new("nuget-scratch-no-tmp");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let temps = case.base.with_file_name("run-temps");
    fs::create_dir_all(&temps).expect("the folder of the run's temp folder is made");
    let template = std::ffi::CString::new(format!("{}/gate.XXXXXXXX", temps.display())).expect("the path holds no NUL");
    test_template::set(&template);
    fs::write(Path::new(&case.bare()).with_file_name("nuget-scratch"), "").expect("a file is put at the folder's name");
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert!(
        said.last()
            .is_some_and(|line| line.starts_with("gate: remote could not make the NuGet scratch folder: ")),
        "{said:?}"
    );
    let left = fs::read_dir(&temps).expect("the folder is read").count();
    assert_eq!(left, 0, "no temp folder of the run is left");
}

#[test]
fn a_caller_s_lower_case_tmpdir_is_another_name_and_the_run_still_makes_its_tmp_folder() {
    let case = Case::new("tmp-lower");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let seen = case.base.with_file_name("seen");
    let script = format!("printf '%s|%s' \"$TMPDIR\" \"$tmpdir\" > '{}'", seen.display());
    let json = case.json(
        &commit,
        &json!({"Command": ["/bin/sh", "-c", script], "Identity": identity(), "Env": {"tmpdir": "/theirs/"}}),
    );
    let (status, said) = whole_run(&json);
    assert_eq!(status, 0, "{said:?}");
    let both = tmpdir_seen(&seen);
    let (tmpdir, theirs) = both.split_once('|').expect("both names were written");
    assert!(tmpdir.starts_with("/tmp/gate.") && tmpdir.ends_with('/'), "{both}");
    assert_eq!(theirs, "/theirs/");
    assert!(!Path::new(tmpdir).exists(), "the folder is gone: {tmpdir}");
}

#[test]
fn a_folder_that_took_the_tmp_folder_s_name_during_the_run_is_left_and_said() {
    let case = Case::new("tmp-replaced");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let seen = case.base.with_file_name("seen");
    let script = format!(
        "printf %s \"$TMPDIR\" > '{}'; rm -rf \"$TMPDIR\"; mkdir \"$TMPDIR\"; echo theirs > \"$TMPDIR/theirs.txt\"",
        seen.display()
    );
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", &script]));
    let tmpdir = tmpdir_seen(&seen);
    let folder = Path::new(tmpdir.trim_end_matches('/')).to_owned();
    let survived = fs::read_to_string(folder.join("theirs.txt"));
    fs::remove_dir_all(&folder).expect("the case removes the folder left");
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(survived.expect("the other folder survived"), "theirs\n");
    let line = format!("gate: remote did not remove {}: it is no longer the run's temp folder", folder.display());
    assert!(said.contains(&(Stream::Err, line)), "{said:?}");
}

#[test]
fn a_link_planted_in_the_run_s_tmp_folder_is_removed_and_what_it_names_is_left() {
    let case = Case::new("tmp-links");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let outside = case.base.with_file_name("outside");
    fs::create_dir_all(&outside).expect("the outside folder is made");
    let kept = outside.join("kept.txt");
    fs::write(&kept, "kept").expect("the outside file is written");
    let seen = case.base.with_file_name("seen");
    let script = format!(
        "printf %s \"$TMPDIR\" > '{seen}'; ln -s '{kept}' \"$TMPDIR/file-link\"; ln -s '{outside}' \"$TMPDIR/folder-link\"; \
         mkdir \"$TMPDIR/sub\"; ln -s '{outside}' \"$TMPDIR/sub/deep-link\"; echo own > \"$TMPDIR/sub/own.txt\"",
        seen = seen.display(),
        kept = kept.display(),
        outside = outside.display()
    );
    let (status, said) = whole_run(&case.commanded(&commit, &["/bin/sh", "-c", &script]));
    assert_eq!(status, 0, "{said:?}");
    let tmpdir = tmpdir_seen(&seen);
    assert!(!Path::new(&tmpdir).exists(), "the folder is gone: {tmpdir}");
    assert_eq!(fs::read_to_string(&kept).expect("the outside file is there"), "kept");
    assert_eq!(
        fs::read_dir(&outside).expect("the outside folder is there").count(),
        1,
        "nothing outside was removed"
    );
}
