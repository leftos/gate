//! The unit tests of the run verb: the harness its cases share, and the cases no child module holds.

use std::fs;
use std::io::Cursor;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gate_args::BoxSeams;
use gate_inputs::hash::sha256_of;
use gate_inputs::manifest::Manifest;
use gate_wire::{PathForm, Payload, Refusal, checkout_prefix, checkout_start_line, escaped, layout_line, refused_line, started_line};
use serde_json::{Value, json};

use gate_watchdog::Pump;

use super::checkout::lfs_post_check;
use super::commanded::commanded;
use super::readying::{Sources, prepare, prepared, slot_taken};
use super::{DrainSeams, LoginShell, REFUSED_STATUS, Ready, Request, Watches, lock_bound, lock_untaken, run_along, run_git, run_reading};
use crate::command::{Launch, Sampler, run_command};
use crate::console::Forwarding;
use crate::console::{LineSink, Output, RecordingSink, Stream};
use crate::files;
use crate::git::test_program::{self, real_git};
use crate::heartbeat::{self, Periods};
use crate::lfs::NotCheckedOut;
use crate::lines::{Godot, Login, absolute_login, command_status, job_record_text};
use crate::outputs::OUTPUTS_BUDGET;
use crate::outputs::tests::read_archive;
use crate::pid_info::start_of;

mod command_env;
mod layout;
mod packing;
mod pair;
mod records;
mod refusals;
mod restore;
mod stop_markers;
mod sync_back;

const KEY: &str = "repo-0123abcd";

const NONCE: &str = "0123456789abcdef0123456789abcdef";

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Runs git with `args` to set a case up or look at it; its standard output, trimmed, and whether it exited 0.
#[expect(
    clippy::disallowed_methods,
    reason = "the spawn lock is the Windows gate's; this sets a case's repository up"
)]
fn git_said(args: &[&str]) -> (String, bool) {
    let ran = Command::new("git")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .expect("git starts");
    (String::from_utf8_lossy(&ran.stdout).trim().to_owned(), ran.status.success())
}

/// Runs git with `args`; its standard output, trimmed. Fails the case unless git exits 0.
fn git(args: &[&str]) -> String {
    let (said, passed) = git_said(args);
    assert!(passed, "git {args:?}");
    said
}

/// A work root in a temp folder of the case `name`, private to this process and removed when the case ends,
/// with its `<root>/work` and an empty bare repository.
struct Case {
    base: PathBuf,
}

impl Case {
    fn new(name: &str) -> Case {
        Case::rooted(name, "gate-remote")
    }

    /// A case whose work root is named `leaf`.
    fn rooted(name: &str, leaf: &str) -> Case {
        let base = std::env::temp_dir().join(format!("gate-box-unix-run-{}-{name}", std::process::id()));
        if base.exists() {
            fs::remove_dir_all(&base).expect("a stale case folder is removed");
        }
        let case = Case { base: base.join(leaf) };
        // Mode 0700 as the box demands of a root and its `<root>/work`, whatever the umask.
        std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
            .create(format!("{}/work", case.root()))
            .expect("the work folders' parent is made");
        git(&["init", "--bare", "-q", &case.bare()]);
        case
    }

    fn root(&self) -> String {
        self.base.to_str().expect("the temp folder is UTF-8").to_owned()
    }

    fn work(&self) -> String {
        format!("{}/work/{KEY}", self.root())
    }

    fn bare(&self) -> String {
        format!("{}/repo.git", self.root())
    }

    fn lock(&self) -> String {
        format!("{}.lock", self.work())
    }

    fn source(&self) -> PathBuf {
        self.base.with_file_name("source")
    }

    /// The run payload of this case's work folder checking out `snapshot`, with `extra` keys set over it.
    fn json(&self, snapshot: &str, extra: &Value) -> Value {
        let (root, work) = (self.root(), self.work());
        let mut json = json!({
            "Key": KEY,
            "Bare": self.bare(),
            "Work": work,
            "Lock": format!("{work}.lock"),
            "Index": format!("{work}.index"),
            "OutputFolder": format!("{root}/outputs"),
            "Job": format!("gate-remote-{KEY}-0123456789ab"),
            "Nonce": NONCE,
            "Snapshot": snapshot,
            "Command": ["true"],
        });
        if let (Some(object), Some(extra)) = (json.as_object_mut(), extra.as_object()) {
            object.extend(extra.clone());
        }
        json
    }

    /// A commit holding `files`, written over the case's source tree, pushed to the bare repository as
    /// `refs/gate/<key>`; its sha.
    fn snapshot(&self, files: &[(&str, &str)]) -> String {
        snapshot_pushed(&self.source(), &self.bare(), files)
    }

    /// Points the earlier run's back ref at `commit`.
    fn back_ref_set(&self, commit: &str) {
        git(&[
            &format!("--git-dir={}", self.bare()),
            "update-ref",
            &format!("refs/gate-back/{KEY}"),
            commit,
        ]);
    }

    fn has_back_ref(&self) -> bool {
        let back = format!("refs/gate-back/{KEY}");
        git_said(&[&format!("--git-dir={}", self.bare()), "rev-parse", "--verify", "-q", &back]).1
    }

    /// The commit the work folder's tree has checked out.
    fn head(&self) -> String {
        git(&["-C", &self.work(), "rev-parse", "HEAD"])
    }

    /// Runs a first run of `commit`, which lays the tree out; fails the case unless it is ready.
    fn laid_out(&self, commit: &str) {
        let (status, said) = ran(&self.json(commit, &json!({})));
        assert_eq!(status, 0, "{said:?}");
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        // Best effort: a folder left behind is in the temp folder and named for this process.
        if let Some(base) = self.base.parent() {
            let _ = fs::remove_dir_all(base);
        }
    }
}

/// A commit holding `files`, written over the source tree `source`, pushed to the bare repository `bare` as
/// `refs/gate/<key>`; its sha.
fn snapshot_pushed(source: &Path, bare: &str, files: &[(&str, &str)]) -> String {
    let source = source.to_str().expect("the temp folder is UTF-8");
    if !Path::new(source).exists() {
        git(&["init", "-q", source]);
    }
    for (name, text) in files {
        let path = Path::new(source).join(name);
        fs::create_dir_all(path.parent().expect("a file has a folder")).expect("the file's folder is made");
        fs::write(path, text).expect("the file is written");
    }
    git(&["-C", source, "add", "-A"]);
    let identity = ["-c", "user.name=gate", "-c", "user.email=gate@example.com", "-c", "commit.gpgsign=false"];
    let mut commit = vec!["-C", source];
    commit.extend(identity);
    commit.extend(["commit", "-q", "--allow-empty", "-m", "snapshot"]);
    git(&commit);
    let refspec = format!("HEAD:refs/gate/{KEY}");
    git(&["-C", source, "push", "-q", "--force", bare, &refspec]);
    git(&["-C", source, "rev-parse", "HEAD"])
}

fn decoded(json: &Value) -> Payload {
    Payload::decode(&STANDARD.encode(json.to_string()), PathForm::Unix).expect("the payload decodes")
}

#[test]
fn a_run_slot_take_whose_drain_lock_is_held_is_refused_busy() {
    use std::os::unix::fs::DirBuilderExt as _;

    let case = Case::new("slot-lock-held");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let payload = decoded(&case.json(&commit, &json!({ "Session": "s1", "Pc": "pc1", "Repo": "repo" })));
    let request = Request::read(&payload).expect("the request reads");
    let root = PathBuf::from(case.root());
    let drain = root.join("drain");
    fs::DirBuilder::new().mode(0o700).create(&drain).expect("the drain folder is made");
    fs::write(root.join("slots.json"), json!({ "v": 1, "slots": 2 }).to_string()).expect("the count file is written");
    let lock = drain.join("lock");
    let held = files::held_for_test(&lock);
    let seams = BoxSeams {
        drain_lock_ms: Some(50),
        ..BoxSeams::default()
    };
    let output = Output::new(RecordingSink::default());

    let taken = slot_taken(&payload, &request, &seams, &output);
    drop(held);

    assert_eq!(taken, Err(REFUSED_STATUS), "{:?}", stderr_of(&output));
    assert_eq!(
        stderr_of(&output),
        [
            refused_line(NONCE, Refusal::Busy),
            format!(
                "gate: remote builder busy: the drain lock {} is held by another process",
                escaped(&lock.to_string_lossy())
            )
        ],
        "the busy tag and line, bare, and nothing else"
    );
}

/// Readies the run of `json`; the status it ended on, 0 for a run ready for its command (its lock let go), and the
/// lines it said, each checked to be on stderr.
fn ran(json: &Value) -> (u8, Vec<String>) {
    let payload = decoded(json);
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = match prepare(&payload, &output, quiet_periods(), own_path) {
        Ok(mut ready) => {
            tmp_cleared(&mut ready);
            0
        }
        Err(status) => status,
    };
    (status, stderr_of(&output))
}

/// Removes the temp folder `ready` made, failing the case unless it goes, so a case that keeps a readied run
/// leaves nothing in `/tmp`.
fn tmp_cleared(ready: &mut Ready<'_>) {
    if let Some(temp) = ready.temp.take() {
        fs::remove_dir_all(temp.path()).expect("the run's temp folder is removed");
    }
}

/// The content of the LFS file of [`lfs_ready`]'s snapshot.
const LFS_CONTENT: &[u8] = b"the real LFS content\n";

/// A case whose snapshot commits `big.bin` as the pointer of [`LFS_CONTENT`] under a tracked `*.bin filter=lfs`,
/// the object in the bare's store as a put leaves it, the source's own attributes unsetting every filter so the
/// pointer is committed as its text; the snapshot, the pointer text and the object's path in the store.
fn lfs_case(case: &Case) -> (String, String, PathBuf) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let (oid, _) = sha256_of(LFS_CONTENT).expect("the content is hashed");
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {}\n",
        LFS_CONTENT.len()
    );
    let source = case.source();
    git(&["init", "-q", source.to_str().expect("the temp folder is UTF-8")]);
    fs::create_dir_all(source.join(".git/info")).expect("the info folder is made");
    fs::write(source.join(".git/info/attributes"), "* -filter\n").expect("the source's attributes are written");
    let attributes = "*.bin filter=lfs diff=lfs merge=lfs -text\n";
    let commit = case.snapshot(&[(".gitattributes", attributes), ("big.bin", &pointer)]);
    let folder = PathBuf::from(format!("{}/lfs/objects/{}/{}", case.bare(), &oid[..2], &oid[2..4]));
    std::os::unix::fs::DirBuilderExt::mode(fs::DirBuilder::new().recursive(true), 0o700)
        .create(&folder)
        .expect("the store's folders are made");
    let object = folder.join(&oid);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&object)
        .and_then(|mut file| file.write_all(LFS_CONTENT))
        .expect("the object is stored");
    (commit, pointer, object)
}

/// The run of `case`'s LFS snapshot `commit`, readied with its digest; then `big.bin` in its tree overwritten with
/// `pointer`, `before` called with the run's scratch folder, and the post-check run with the run's own git
/// ([`lfs_post_check`]); its result, and `big.bin`'s bytes after it.
fn post_checked_after(case: &Case, (commit, pointer): (&str, &str), before: impl FnOnce(&Path)) -> (Result<(), String>, Vec<u8>) {
    let (oid, _) = sha256_of(LFS_CONTENT).expect("the content is hashed");
    let (digest, _) = sha256_of(format!("{oid} {}", LFS_CONTENT.len()).as_bytes()).expect("the manifest is hashed");
    let payload = decoded(&case.json(commit, &json!({ "LfsDigest": digest })));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let mut ready = prepare(&payload, &output, quiet_periods(), own_path)
        .map_err(|status| (status, stderr_of(&output)))
        .expect("the run is ready");
    let big = Path::new(&ready.request.main.tree).join("big.bin");
    assert_eq!(fs::read(&big).expect("big.bin is read"), LFS_CONTENT, "the checkout smudged it");
    fs::write(&big, pointer).expect("the pointer text is written over it");
    let storage = ready.lfs.storage_of(&ready.request.main.tree).expect("the run has a scratch folder");
    before(Path::new(storage.strip_prefix("lfs.storage=").expect("a storage pin")));
    let git = run_git(&ready.request, &ready.lock, None, &output).storing_in(Some(storage));
    let checked = lfs_post_check(&git, &ready.request.main, &ready.lfs).map_err(|not| match not {
        NotCheckedOut::Failed(failed) => format!("failed {}: {:?}", failed.status, failed.lines),
        NotCheckedOut::Refused(why) | NotCheckedOut::NoScratch(why) => why,
    });
    let after = match fs::read(&big) {
        Ok(bytes) => bytes,
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "big.bin cannot be read: {error}");
            Vec::new()
        }
    };
    tmp_cleared(&mut ready);
    (checked, after)
}

/// The post-check's re-checkout, the real `git checkout` of the wrong paths fed on its input with the run's pins,
/// repairs a file left as its pointer text from the store through the run's scratch folder.
#[test]
fn the_post_check_s_re_checkout_repairs_a_pointer_left_in_the_tree() {
    let case = Case::new("lfs-recheckout");
    let (commit, pointer, _) = lfs_case(&case);
    let (checked, after) = post_checked_after(&case, (&commit, &pointer), |_| {});
    assert_eq!(checked, Ok(()), "the post-check passes");
    assert_eq!(after, LFS_CONTENT, "big.bin is its content again");
}

/// With its object gone from both the store and the scratch folder, the re-checkout cannot smudge the file: the
/// run ends on git's own failure.
#[test]
fn the_post_check_s_re_checkout_with_no_object_left_fails() {
    let case = Case::new("lfs-recheckout-gone");
    let (commit, pointer, object) = lfs_case(&case);
    let (checked, _) = post_checked_after(&case, (&commit, &pointer), |scratch| {
        fs::remove_file(&object).expect("the store's object is removed");
        let name = object.file_name().expect("the object has a name").to_string_lossy().into_owned();
        let linked = scratch.join("objects").join(&name[..2]).join(&name[2..4]).join(&name);
        if linked.exists() {
            fs::remove_file(&linked).expect("the scratch folder's link is removed");
        }
    });
    let why = checked.expect_err("the re-checkout cannot repair it");
    assert!(why.starts_with("failed 128: [\"gate: remote lfs checkout failed (status 128)"), "{why}");
}

/// Periods whose heartbeat never beats within a case, so a case's lines are exactly the run's own.
fn quiet_periods() -> Periods {
    Periods {
        heartbeat: Duration::from_secs(3600),
        ..Periods::default()
    }
}

/// A sink that keeps every line and its stream, and makes `marker` once it is given a heartbeat.
struct MarkingSink {
    lines: Mutex<Vec<(Stream, String)>>,
    marker: PathBuf,
}

impl MarkingSink {
    /// The lines written so far with their streams, unstamped, the process lines and their note left out, as
    /// [`RecordingSink::said`] gives them.
    fn said(&self) -> Vec<(Stream, String)> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(stream, line)| (*stream, gate_wire::stamp::unstamped(line).text.to_owned()))
            .filter(|(_, text)| !gate_wire::stamp::is_process_line(text) && !text.starts_with("process lines: "))
            .collect()
    }
}

impl LineSink for MarkingSink {
    fn write_line(&self, stream: Stream, line: &str) -> std::io::Result<()> {
        if line.starts_with("gate-remote-heartbeat:") && !self.marker.exists() {
            fs::write(&self.marker, "")?;
        }
        self.lines.lock().unwrap_or_else(PoisonError::into_inner).push((stream, line.to_owned()));
        Ok(())
    }
}

/// A heartbeat whose thread cannot start.
fn no_beat(_output: Arc<dyn Forwarding>, _period: Duration) -> std::io::Result<Pump> {
    Err(std::io::Error::other("no thread"))
}

#[test]
fn a_heartbeat_that_cannot_start_is_said_and_the_run_goes_on() {
    let case = Case::new("no-beat");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let payload = decoded(&case.json(&commit, &json!({})));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let sources = Sources {
        login: own_path,
        start: no_beat,
        input: &mut Cursor::new(Vec::new()),
        drain: DrainSeams::default(),
        lock_wait: None,
    };
    let mut ready = prepared(&payload, &output, quiet_periods(), sources);
    if let Ok(ready) = ready.as_mut() {
        tmp_cleared(ready);
    }
    assert!(ready.as_ref().is_ok_and(|ready| ready.pump.is_none()), "{:?}", output.sink().said());
    let said = stderr_of(&output);
    assert_eq!(
        said.first().map(String::as_str),
        Some("gate: remote heartbeat stopped: cannot start the heartbeat: no thread"),
        "{said:?}"
    );
    assert_eq!(after_checkout(said.get(1..).unwrap_or_default()), Vec::<String>::new());
    assert_eq!(case.head(), commit, "the run went on to its checkout");
}

#[test]
fn the_pump_beats_before_the_checkout() {
    let case = Case::new("beats");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let marker = case.base.with_file_name("beaten");
    let shims = case.base.with_file_name("shims");
    fs::create_dir_all(&shims).expect("the shim folder is made");
    // The fetch, the checkout's first step, waits for the first heartbeat, within a hang guard.
    let shim = shims.join("git");
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in\n*\" fetch \"*)\n  i=0\n  while [ ! -e '{marker}' ]; do\n    [ $i -ge 1200 ] && exit 97\n    \
         sleep 0.1; i=$((i+1))\n  done;;\nesac\nexec '{git}' \"$@\"\n",
        marker = marker.display(),
        git = real_git().display()
    );
    fs::write(&shim, script).expect("the shim is written");
    fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the shim is made runnable");
    test_program::set(&shim);
    let payload = decoded(&case.json(&commit, &json!({})));
    let output = Arc::new(Output::new(MarkingSink {
        lines: Mutex::new(Vec::new()),
        marker: marker.clone(),
    }));
    let periods = Periods {
        heartbeat: Duration::from_millis(1),
        ..Periods::default()
    };
    let ready = prepare(&payload, &output, periods, own_path);
    let lines = || output.sink().said();
    assert!(ready.is_ok(), "the run is ready: {:?}", lines());
    let mut ready = ready.expect("the run is ready");
    tmp_cleared(&mut ready);
    let launch = Launch {
        words: &ready.request.command,
        place: &ready.place,
        work: ready.request.work,
        job: ready.request.job,
        nonce: ready.request.nonce,
        env: &ready.request.env,
        login_path: None,
        tmp: None,
        nuget_scratch: None,
        godot: Godot::Unchosen,
        blender: Ok(None),
        blender_names: &[],
        lock: &ready.lock,
        timeout: None,
        hold: None,
        host: "",
        sample: periods.sample,
        sampler: Sampler::Machine,
        pump: ready.pump.as_ref(),
    };
    let status = command_status(run_command(&launch, &output));
    let Ready { pump, .. } = ready;
    if let Some(pump) = pump {
        heartbeat::stop(pump);
    }
    assert_eq!(status, 0, "{:?}", lines());
    let said = lines();
    let beat = said
        .iter()
        .position(|(stream, line)| *stream == Stream::Err && line.starts_with("gate-remote-heartbeat:"));
    let started = said
        .iter()
        .position(|(stream, line)| *stream == Stream::Err && *line == started_line(NONCE));
    assert!(
        beat.is_some() && started.is_some() && beat < started,
        "a beat before the start marker: {said:?}"
    );
}

/// Watches that never beat within a case and sample the whole machine free every 20 ms, so a ceiling runs with
/// wall time however loaded the machine is.
fn free_watches() -> Watches {
    Watches {
        periods: Periods {
            sample: Duration::from_millis(20),
            ..quiet_periods()
        },
        sampler: Sampler::FreePercent(100),
        budget: OUTPUTS_BUDGET,
        drain: DrainSeams::default(),
        critical_limit: gate_wire::slots::CRITICAL_LIMIT,
        load_window: Duration::from_millis(100),
        started: Instant::now(),
        pack_delay: None,
        park_outputs: None,
        park_pack: None,
        lock_wait: None,
        #[cfg(feature = "test-seams")]
        park_trim: None,
    }
}

/// The identity a case's payload gives the back commit.
fn identity() -> Value {
    json!({
        "GIT_AUTHOR_NAME": "Box Author",
        "GIT_AUTHOR_EMAIL": "author@example.com",
        "GIT_COMMITTER_NAME": "Box Committer",
        "GIT_COMMITTER_EMAIL": "committer@example.com",
    })
}

/// Runs the whole run of `json` on the box's own `PATH`; the status and every line said, with its stream.
fn whole_run(json: &Value) -> (u8, Vec<(Stream, String)>) {
    let payload = decoded(json);
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_along(&payload, &output, &free_watches(), own_path);
    (status, output.sink().said())
}

impl Case {
    /// The back ref's commit, `None` when there is none.
    fn back_commit(&self) -> Option<String> {
        let back = format!("refs/gate-back/{KEY}");
        let (said, found) = git_said(&[&format!("--git-dir={}", self.bare()), "rev-parse", "--verify", "-q", &back]);
        found.then_some(said)
    }

    /// The words of `format` shown for `commit` in the bare repository.
    fn shown(&self, format: &str, commit: &str) -> String {
        git(&[&format!("--git-dir={}", self.bare()), "show", "-s", &format!("--format={format}"), commit])
    }

    /// The run payload of `snapshot` running `command`, with the case's identity.
    fn commanded(&self, snapshot: &str, command: &[&str]) -> Value {
        self.json(snapshot, &json!({"Command": command, "Identity": identity()}))
    }
}

/// The box's own `PATH` as the login shell's, and no Godot root, so a case starts no login shell.
fn own_path() -> Result<Login, String> {
    let path = std::env::var("PATH").map_err(|error| error.to_string())?;
    Ok(Login {
        path,
        godot_root: None,
        blender_root: None,
    })
}

/// Runs every git step of this thread through a shim that runs `after_add` once git's `add -A` on the copied index
/// has run, `$GIT_INDEX_FILE` naming the copy; every other step is the real git's.
fn shim_after_add(case: &Case, after_add: &str) {
    let shim = case.base.with_file_name("git-shim");
    let script = format!(
        "#!/bin/sh\n'{git}' \"$@\"\nstatus=$?\ncase \" $* \" in\n\
         *\" add -A \"*) [ -n \"$GIT_INDEX_FILE\" ] && {{ {after_add}; }};;\nesac\nexit $status\n",
        git = real_git().display()
    );
    fs::write(&shim, script).expect("the shim is written");
    fs::set_permissions(&shim, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the shim is made runnable");
    test_program::set(&shim);
}

/// The lines `output` said on stderr.
fn err_of(output: &Output<RecordingSink>) -> Vec<String> {
    output
        .sink()
        .said()
        .into_iter()
        .filter(|(stream, _)| *stream == Stream::Err)
        .map(|(_, line)| line)
        .collect()
}

/// The `TMPDIR` a case's command wrote to `seen`.
fn tmpdir_seen(seen: &Path) -> String {
    fs::read_to_string(seen).expect("the command wrote its TMPDIR")
}

fn stderr_of(output: &Output<RecordingSink>) -> Vec<String> {
    let lines = output.sink().said();
    assert!(lines.iter().all(|(stream, _)| *stream == Stream::Err), "{lines:?}");
    lines.into_iter().map(|(_, line)| line).collect()
}

/// `said`, stderr lines of a run of [`NONCE`] from its checkout on, past the box's two checkout lines they start with:
/// its start line, then its done line, whose seconds are a finite number of at least 0.
fn after_checkout(said: &[String]) -> &[String] {
    let done = format!("{}done ", checkout_prefix(NONCE));
    let finite = |line: &String| {
        line.strip_prefix(done.as_str())
            .and_then(|seconds| seconds.parse::<f64>().ok())
            .is_some_and(|seconds| seconds.is_finite() && seconds >= 0.0)
    };
    let checked_out = matches!(said, [start, ended, ..] if *start == checkout_start_line(NONCE) && finite(ended));
    assert!(checked_out, "the checkout's start and done lines come first: {said:?}");
    said.get(2..).unwrap_or_default()
}

/// The layout refusal of `why`: its tag, then the layout line.
fn layout_refusal(why: &str) -> [String; 2] {
    [refused_line(NONCE, Refusal::Layout), layout_line("repo", why)]
}

/// Checks the run of `case` with `extra` set is refused for `refusal` with `line` after its tag, before the lock,
/// and nothing is laid out.
fn assert_refused(case: &Case, extra: &Value, refusal: Refusal, line: &str) {
    let (status, said) = ran(&case.json(&"a".repeat(40), extra));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, [refused_line(NONCE, refusal), line.to_owned()]);
    assert!(!Path::new(&case.lock()).exists(), "the lock is not taken");
    assert!(!Path::new(&case.work()).exists(), "nothing is laid out");
}

/// The layout line of this builder refusing what `key` asks for.
fn unbuilt_layout(key: &str) -> String {
    layout_line("repo", &format!("{key} is not built on this builder"))
}

/// The keys of a pair of the leaf `repo` and the sibling `lib`, whose snapshot is `lib_snapshot`.
fn pair_keys(lib_snapshot: &str) -> Value {
    json!({ "Pair": { "Leaf": "repo", "Siblings": ["lib"] }, "SiblingSnapshots": { "lib": lib_snapshot } })
}

impl Case {
    /// The sibling `lib`'s bare repository, beside the main one, made when it is missing.
    fn lib_bare(&self) -> String {
        let bare = format!("{}/lib.git", self.root());
        if !Path::new(&bare).exists() {
            git(&["init", "--bare", "-q", &bare]);
        }
        bare
    }

    /// A commit of the sibling `lib` holding `files`, pushed to its bare repository as `refs/gate/<key>`; its sha.
    fn lib_snapshot(&self, files: &[(&str, &str)]) -> String {
        snapshot_pushed(&self.base.with_file_name("lib-source"), &self.lib_bare(), files)
    }

    /// The run payload of a pair of this case's main repo at `main` and the sibling `lib` at `lib`, with `extra`
    /// keys set over it.
    fn pair_json(&self, main: &str, lib: &str, extra: &Value) -> Value {
        let mut json = self.json(main, &pair_keys(lib));
        if let (Some(object), Some(extra)) = (json.as_object_mut(), extra.as_object()) {
            object.extend(extra.clone());
        }
        json
    }

    /// The tree of the pair's repo `name`.
    fn tree(&self, name: &str) -> String {
        format!("{}/{name}", self.work())
    }

    /// The commit the tree `tree` has checked out.
    fn head_of(tree: &str) -> String {
        git(&["-C", tree, "rev-parse", "HEAD"])
    }

    /// Whether the bare repository `bare` holds this case's back ref.
    fn has_back_ref_in(bare: &str) -> bool {
        Case::back_ref_in(bare).is_some()
    }

    /// The names in the work folder, sorted.
    fn work_names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.work())
            .expect("the work folder is read")
            .map(|entry| entry.expect("an entry is read").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn layout_record(&self) -> String {
        fs::read_to_string(format!("{}.layout", self.work())).expect("the layout record is read")
    }
}

/// How many of `lines` are back commits lines.
fn back_commits_said<'a>(lines: impl IntoIterator<Item = &'a str>) -> usize {
    lines.into_iter().filter(|line| line.starts_with("gate: remote back commits:")).count()
}

impl Case {
    /// The commit of this case's back ref in the bare repository `bare`, `None` when there is none.
    fn back_ref_in(bare: &str) -> Option<String> {
        let back = format!("refs/gate-back/{KEY}");
        let (said, found) = git_said(&[&format!("--git-dir={bare}"), "rev-parse", "--verify", "-q", &back]);
        found.then_some(said)
    }

    /// The whole pair run of this case's main repo holding `a.txt` and the sibling `lib` holding `b.txt`, running
    /// `script` in the main tree; the main snapshot, the sibling's, the status and the lines said on stderr.
    fn pair_ran(&self, script: &str) -> (String, String, u8, Vec<String>) {
        let main = self.snapshot(&[("a.txt", "a\n")]);
        let lib = self.lib_snapshot(&[("b.txt", "b\n")]);
        let extra = json!({"Command": ["/bin/sh", "-c", script], "Identity": identity()});
        let (status, said) = whole_run(&self.pair_json(&main, &lib, &extra));
        let err = said
            .into_iter()
            .filter(|(stream, _)| *stream == Stream::Err)
            .map(|(_, line)| line)
            .collect();
        (main, lib, status, err)
    }
}

/// The PC's outputs manifest line holding no file.
const NO_FILES: &str = "{\"files\":{}}\n";

/// The PC's input after the request line: `text`.
fn fed(text: &str) -> Cursor<Vec<u8>> {
    Cursor::new(text.as_bytes().to_vec())
}

/// Runs the whole run of `json` on the box's own `PATH`, watched as `watches` says, the PC's input after the
/// request line read from `input`; the status and every line said, with its stream.
fn run_fed(json: &Value, input: &mut Cursor<Vec<u8>>, watches: &Watches) -> (u8, Vec<(Stream, String)>) {
    let payload = decoded(json);
    let output = Arc::new(Output::new(RecordingSink::default()));
    let status = run_reading(&payload, &output, watches, own_path, input);
    (status, output.sink().said())
}

/// A case whose snapshot holds `a.txt` and ignores `bin/`, so a file a command writes there is in no back commit;
/// the case and its snapshot.
fn outputs_case(name: &str) -> (Case, String) {
    let case = Case::new(name);
    let commit = case.snapshot(&[("a.txt", "a\n"), (".gitignore", "bin/\n")]);
    (case, commit)
}

/// The name of a case's outputs archive.
fn archive_name() -> String {
    format!("{KEY}-{NONCE}.tar.zst")
}

impl Case {
    /// The run payload of `snapshot` running `script` in `sh`, with the case's identity, asking for the outputs
    /// `globs`.
    fn outputs_json(&self, snapshot: &str, script: &str, globs: &Value) -> Value {
        self.json(
            snapshot,
            &json!({ "Command": ["/bin/sh", "-c", script], "Identity": identity(), "Outputs": globs }),
        )
    }

    /// The case's outputs archive, `<root>/outputs/<key>-<nonce>.tar.zst`.
    fn archive(&self) -> PathBuf {
        PathBuf::from(format!("{}/outputs/{}", self.root(), archive_name()))
    }
}

/// The `gate-remote-outputs:` lines of `said`.
fn outputs_said(said: &[(Stream, String)]) -> Vec<&str> {
    said.iter()
        .filter(|(_, line)| line.starts_with("gate-remote-outputs:"))
        .map(|(_, line)| line.as_str())
        .collect()
}

/// The path of each member of the outputs archive at `path`, in its list's order.
fn members_of(path: &Path) -> Vec<String> {
    let (_, items) = read_archive(path, &Manifest::default(), &[]);
    items.into_iter().map(|item| item.entry.path).collect()
}

/// The payload of a run of `command` asking for the outputs `outputs` and the failure outputs `failure`.
fn failure_json(case: &Case, commit: &str, command: &str, (outputs, failure): (&[&str], &[&str])) -> Value {
    case.json(
        commit,
        &json!({
            "Command": ["/bin/sh", "-c", command],
            "Identity": identity(),
            "Outputs": outputs,
            "FailureOutputs": failure,
        }),
    )
}

/// A case like [`reports_case`] whose snapshot also ignores `dumps/`.
fn dumps_case(name: &str) -> (Case, String) {
    let case = Case::new(name);
    let commit = case.snapshot(&[("a.txt", "a\n"), (".gitignore", "bin/\nTestResults/\ndumps/\n")]);
    (case, commit)
}

/// A `sleep 600` leading a process group of its own, as a git an earlier run left running does.
#[expect(
    clippy::disallowed_methods,
    reason = "the spawn lock is the Windows gate's; this test stands in for an earlier run's git"
)]
fn sleeping_group() -> Child {
    Command::new("sleep").arg("600").process_group(0).spawn().expect("sleep starts")
}

/// The group record of the case's work folder.
fn record_of(case: &Case) -> String {
    format!("{}.pgid", case.work())
}

/// This process's session.
fn own_session() -> i32 {
    // SAFETY: `getsid(0)` asks for the caller's own session and touches no memory.
    unsafe { libc::getsid(0) }
}

/// The text of the record of the job `job` naming the group of the live process `pid`, made in this process's
/// session, with that process's start, as a run writes it.
fn live_record_text(job: &str, pid: u32) -> String {
    let pid = i32::try_from(pid).expect("a pid is a pid_t");
    job_record_text(job, pid, own_session(), start_of(pid).expect("the process's start is read"))
}

/// How long a case waits for a run or a restore it expects to end: a hang guard only.
const HANG_GUARD: Duration = Duration::from_secs(120);

/// A dotnet tool manifest's text.
const MANIFEST: &str = "{\n  \"version\": 1\n}\n";

/// Where `dotnet` reads its tool manifest.
const MANIFEST_PATH: &str = ".config/dotnet-tools.json";

thread_local! {
    /// The login shell's `PATH` [`shim_login`] gives this thread's runs.
    static SHIM_PATH: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// The login shell's `PATH` this thread's case set ([`Case::dotnet_shim`]).
fn shim_login() -> Result<Login, String> {
    absolute_login(Login {
        path: SHIM_PATH.with(|path| path.borrow().clone()),
        godot_root: None,
        blender_root: None,
    })
}

/// Writes `script` at `path`, runnable.
fn runnable(path: &Path, script: &str) {
    fs::write(path, script).expect("the script is written");
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700)).expect("the script is made runnable");
}

impl Case {
    /// A `dotnet` in a folder of its own, found first along this thread's login `PATH` ([`shim_login`]), that notes
    /// the folder it ran in and its words in a log, says a line on stderr, then runs `then`; the log's path.
    fn dotnet_shim(&self, then: &str) -> PathBuf {
        let shims = self.base.with_file_name("dotnet-shims");
        fs::create_dir_all(&shims).expect("the shim folder is made");
        let log = self.base.with_file_name("dotnet.log");
        let script = format!(
            "#!/bin/sh\necho \"$(pwd -P) $*\" >> '{log}'\necho restoring >&2\n{then}\n",
            log = log.display()
        );
        runnable(&shims.join("dotnet"), &script);
        let path = std::env::var("PATH").unwrap_or_default();
        SHIM_PATH.with(|cell| *cell.borrow_mut() = format!("{}:{path}", shims.display()));
        log
    }

    /// The work folder's tools record, `<work>.tools`.
    fn tools_record(&self) -> PathBuf {
        PathBuf::from(format!("{}.tools", self.work()))
    }
}

/// The restores the dotnet shim noted in `log`, each its folder and words; none when it never ran.
fn restores(log: &Path) -> Vec<String> {
    fs::read_to_string(log).map_or_default(|text| text.lines().map(str::to_owned).collect())
}

/// The words after `dotnet` of the pre-restore the framework override cases send as `PreRestore`.
const PRE_RESTORE: [&str; 3] = ["restore", "p.csproj", "-p:TargetFramework=net8.0"];
