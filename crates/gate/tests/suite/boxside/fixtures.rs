//! What several groups of cases share: snapshots and pairs pushed to a bare repository, box runs started over them, the
//! stub dotnet, held locks, and the lines a run says.

use std::ffi::OsString;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use gate_wire::stamp::unstamped;
use regex::Regex;
use serde_json::{Value, json};

use super::calls::{BoxCall, Folders, ReadBack, bare_box_call, box_call, gate_box, git, lines, passed, payload};
use crate::git_repo::{Prepared, git_program, new_repository};
use crate::support::{
    Case, FAKE_TOOL, GIT_REDIRECTS, HANG_GUARD, Outcome, Running, allow_breakaway, box_payload, shown, wait_until, wait_until_closed,
};

/// A preflight of `folders` with the box seams `seams` before its verb.
pub(super) fn preflight_seamed(case: &Case, folders: &Folders, seams: &[&str]) -> Outcome {
    let mut words = vec!["box"];
    words.extend_from_slice(seams);
    words.push("preflight");
    box_call(case, &words, &folders.payload()).finish_read()
}

/// The line after a passed preflight's boot line, and the one after that.
pub(super) fn after_boot<'o>(printed: &[&'o str]) -> (Option<&'o str>, Option<&'o str>) {
    let boot = printed
        .iter()
        .position(|line| line.starts_with("gate: remote boot "))
        .expect("a passed preflight says its boot line");
    (printed.get(boot + 1).copied(), printed.get(boot + 2).copied())
}

/// Runs icacls on `path` with `args`, which must succeed.
pub(super) fn icacls(path: &Path, args: &[&str]) {
    let output = Command::new("icacls")
        .arg(path)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("icacls starts");
    assert!(output.status.success(), "icacls {} {args:?}: {output:?}", path.display());
}

/// How long a box's tail after its client went or its step parked may take to end: the suite's [`HANG_GUARD`], so a
/// loaded run's tail stays inside it and a box that never ends still fails its case. A hang guard only, as the bound and
/// the probe each end the step within a second or two of their own.
pub(super) const PARKED_GIT_GUARD: Duration = HANG_GUARD;

/// The bound `--test-box-git-limit` gives a parked step a case arms by a file (`--test-box-git-armed-by`): the pid file
/// the stub's child writes, or the mark the box makes once it has seen its client gone (`--test-box-gone-reached`). The
/// clock starts only once that file exists, so the step's start has no deadline to beat whatever the machine's load, and
/// the bound then ends the step.
pub(super) const ARMED_LIMIT_MS: u64 = 2_000;
/// The bound [`box_call`] and the helpers built on it give the box's long git steps, in milliseconds: 300 s, below the
/// suite's 600 s [`HANG_GUARD`], so a hung git step is ended and said by the box before the suite gives up on it.
pub(super) const SUITE_GIT_LONG_MS: &str = "300000";

/// The payload's text at `key`.
pub(super) fn field<'a>(payload: &'a Value, key: &str) -> &'a str {
    payload[key].as_str().expect("the payload holds the key as text")
}

/// `payload` with the last four hex digits of its job's nonce and of its outputs nonce set to `run`, for a later run
/// in one case.
pub(super) fn renamed(payload: &Value, run: u16) -> Value {
    let mut renamed = payload.clone();
    for key in ["Job", "Nonce"] {
        let nonce = field(payload, key);
        renamed[key] = json!(format!("{}{run:04x}", &nonce[..nonce.len() - 4]));
    }
    renamed
}

/// The names in the work folder of `payload`, sorted.
pub(super) fn work_entries(payload: &Value) -> Vec<String> {
    let mut entries: Vec<String> = fs::read_dir(field(payload, "Work"))
        .expect("the work folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    entries
}

/// Readies the payload's work folder with a preflight, then commits `files` in the case's source repository, pushes
/// the commit to `refs/gate/<key>` in the bare repository, as the client sends a snapshot, and records the commit as
/// the payload's `Snapshot`; the commit.
pub(super) fn snapshot(case: &Case, payload: &mut Value, files: &[(&str, &str)]) -> String {
    allow_breakaway();
    passed(&gate_box(case, "preflight", &self::payload(payload), None));
    let commit = push_snapshot(case, payload, files);
    payload["Snapshot"] = json!(commit);
    commit
}

/// Commits `files` in the case's source repository and pushes the commit to `refs/gate/<key>` in the payload's bare
/// repository, as the client sends a snapshot, leaving the payload's `Snapshot` as it is; the commit. The payload's
/// work folder must have had a preflight, which makes the bare repository; this makes the source repository.
pub(super) fn push_snapshot(case: &Case, payload: &Value, files: &[(&str, &str)]) -> String {
    push_repo_snapshot(case, "source", field(payload, "Bare"), field(payload, "Key"), files)
}

/// Commits `files` in the case's source repository `source`, made when missing, and pushes the commit to
/// `refs/gate/<key>` in the bare repository `bare`, as the client sends a snapshot of one repo; the commit.
pub(super) fn push_repo_snapshot(case: &Case, source: &str, bare: &str, key: &str, files: &[(&str, &str)]) -> String {
    let source = case.folder().join(source);
    let source_text = source.to_str().expect("the case folder is Unicode").to_owned();
    if !source.exists() {
        new_repository(&source, Prepared::NoAutocrlf);
    }
    for (name, content) in files {
        let file = source.join(name);
        fs::create_dir_all(file.parent().expect("a file has a folder")).expect("the file's folder can be made");
        fs::write(file, content).expect("a snapshot file can be written");
    }
    git(&["-C", &source_text, "add", "-A"]);
    git(&[
        "-C",
        &source_text,
        "-c",
        "user.name=gate suite",
        "-c",
        "user.email=suite@example.invalid",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "snapshot",
    ]);
    let target = format!("HEAD:refs/gate/{key}");
    // `--no-verify`, as the client pushes a snapshot: git-lfs's pre-push hook would send a snapshot's LFS objects to
    // the bare repository's LFS server, which it has none of.
    git(&["-C", &source_text, "push", "-q", "--force", "--no-verify", bare, &target]);
    git(&["-C", &source_text, "rev-parse", "HEAD"])
}

/// The work-folder key of the leaf `app`, as the client makes it, which a pair payload's `Key` must be.
pub(super) const PAIR_KEY: &str = "app-1a2b3c4d";

/// The payload of a `gate box run` of `command` for the sibling pair of the main checkout `app` and `siblings`, laid
/// out as [`box_payload`] lays out a run of one repo, under the key [`PAIR_KEY`].
pub(super) fn pair_payload(case: &Case, siblings: &[&str], command: &[&str]) -> Value {
    let mut payload = box_payload(case, PAIR_KEY, command);
    payload["Pair"] = json!({"Leaf": "app", "Siblings": siblings});
    payload
}

/// The bare repository of the sibling `name` of `payload`, beside the main repo's, as the box derives it.
pub(super) fn sibling_bare(payload: &Value, name: &str) -> String {
    let bare = Path::new(field(payload, "Bare")).with_file_name(format!("{name}.git"));
    bare.to_str().expect("the case folder is Unicode").to_owned()
}

/// The tree of the repo `name`, the leaf or a sibling, in the work folder of the pair payload `payload`.
pub(super) fn pair_tree(payload: &Value, name: &str) -> String {
    let tree = Path::new(field(payload, "Work")).join(name);
    tree.to_str().expect("the case folder is Unicode").to_owned()
}

/// Readies the pair payload's bare repositories with a preflight, then commits `main` in the case's source repository
/// and each sibling's files in a source repository of its own, pushes each commit to `refs/gate/<key>` in its repo's
/// bare repository, and records them as the payload's `Snapshot` and `SiblingSnapshots`; the commits, the main first.
pub(super) fn pair_snapshot(case: &Case, payload: &mut Value, main: &[(&str, &str)], siblings: &[(&str, &[(&str, &str)])]) -> Vec<String> {
    allow_breakaway();
    passed(&gate_box(case, "preflight", &self::payload(payload), None));
    let mut commits = vec![push_snapshot(case, payload, main)];
    let mut snapshots = serde_json::Map::new();
    for (name, files) in siblings {
        let commit = push_repo_snapshot(case, &format!("source-{name}"), &sibling_bare(payload, name), PAIR_KEY, files);
        snapshots.insert((*name).to_owned(), json!(commit));
        commits.push(commit);
    }
    payload["Snapshot"] = json!(commits[0]);
    payload["SiblingSnapshots"] = Value::Object(snapshots);
    commits
}

/// Whether the bare repository of `payload` has the ref `name`.
pub(super) fn has_ref(payload: &Value, name: &str) -> bool {
    has_ref_in(field(payload, "Bare"), name)
}

/// Whether the bare repository `bare` has the ref `name`.
pub(super) fn has_ref_in(bare: &str, name: &str) -> bool {
    let mut command = Command::new(git_program());
    for variable in GIT_REDIRECTS {
        command.env_remove(variable);
    }
    crate::support::git_home_for(&mut command);
    let bare = format!("--git-dir={bare}");
    let output = command
        .args([bare.as_str(), "rev-parse", "--verify", "-q", name])
        .output()
        .expect("git starts; the box cases need git on PATH");
    output.status.success()
}

/// `gate box run` of `payload`, to its end.
pub(super) fn run_box(case: &Case, payload: &Value) -> Outcome {
    gate_box(case, "run", &self::payload(payload), None)
}

/// `gate box run` of `payload` with `name` set to `value` in the box's own environment, as a case about a variable the
/// box inherits needs it.
pub(super) fn run_box_with_env(case: &Case, payload: &Value, name: &str, value: &str) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    command.env(name, value);
    command.finish_read()
}

/// `gate box run` of `payload` with `PATH` set to `path` when given, as a case about dotnet runs it.
pub(super) fn run_box_with_path(case: &Case, payload: &Value, path: Option<&OsString>) -> Outcome {
    gate_box(case, "run", &self::payload(payload), path)
}

/// `gate box run` of `payload` with `PATH` set to `path`, started, as a case that stops it mid-run needs it.
pub(super) fn start_box_with_path(case: &Case, payload: &Value, path: Option<&OsString>) -> Running {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command.start()
}

/// The tool manifest a restore case's snapshot holds; its bytes are what the work folder's record hashes.
pub(super) const TOOLS_MANIFEST: &str = "{\n  \"version\": 1\n}\n";
/// The manifest's path in the snapshot, at the work folder's root under `.config`.
pub(super) const TOOLS_MANIFEST_PATH: &str = ".config/dotnet-tools.json";
/// The SHA-256 the record holds for [`TOOLS_MANIFEST`] at `.config\dotnet-tools.json`: its path relative to the work
/// folder, a NUL byte, its bytes, a NUL byte, as lower-case hex. Pinned, so a change to the layout fails a case.
pub(super) const TOOLS_MANIFEST_HASH: &str = "d834b15f0e1d448cb8a03922e089bdf22783185fc8884f500830639c97a22083";

/// The file a stub dotnet appends its working folder to, one line per restore.
pub(super) fn counter(case: &Case) -> PathBuf {
    case.folder().join("counter.txt")
}

/// The lines of the case's counter file, none when no stub ran.
pub(super) fn counter_lines(case: &Case) -> Vec<String> {
    fs::read_to_string(counter(case)).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// A folder on the case's `PATH` holding a `dotnet.cmd` that handles `tool restore`: it prints `restore: out` on
/// stdout and `restore: note` on stderr, appends its working folder to the case's counter file, and exits with
/// `exit`. A case passes it through [`path_for_run`], so its `PATH` holds this dotnet and no other. The folder is also
/// where a case puts any other stub it needs on `PATH` (see [`stub_git`]).
pub(super) fn stub_dotnet(case: &Case, exit: i32) -> PathBuf {
    stub_dotnet_running(case, exit, "")
}

/// [`stub_dotnet`] with the batch script `before` run first, before the stub says anything, so a case can hold the
/// restore open and has whatever that script prints as the restore's own first output.
pub(super) fn stub_dotnet_running(case: &Case, exit: i32, before: &str) -> PathBuf {
    let stub = case.folder().join(format!("stub-dotnet-{exit}"));
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("dotnet.cmd"),
        format!(
            "@echo off\r\n{before}echo restore: out\r\necho restore: note 1>&2\r\necho %CD%>>\"{}\"\r\nexit /b {exit}\r\n",
            shown(&counter(case))
        ),
    )
    .expect("the dotnet stub can be written");
    stub
}

/// The file a [`stub_dotnet_words`] appends its words to, one line per call.
pub(super) fn dotnet_words(case: &Case) -> PathBuf {
    case.folder().join("dotnet-words.txt")
}

/// The lines of the case's words file that are a `restore`, none when no stub ran one.
pub(super) fn restore_lines(case: &Case) -> Vec<String> {
    fs::read_to_string(dotnet_words(case))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("restore"))
        .map(str::to_owned)
        .collect()
}

/// A folder on the case's `PATH` holding a `dotnet.cmd` that appends its words to [`dotnet_words`] and, on `restore`,
/// prints `restore: out` on stdout and `restore: note` on stderr and exits with `restore_exit`; any other words exit 0.
/// When `rewrites`, its `restore` does as a real one does in its working folder, the work folder of a sent build of the
/// project `app`: rewrites `app/obj/app.csproj.nuget.g.props` and writes `app/obj/project.assets.json`.
pub(super) fn stub_dotnet_words(case: &Case, restore_exit: i32, rewrites: bool) -> PathBuf {
    let rewrite = if rewrites {
        ">\"app\\obj\\app.csproj.nuget.g.props\" echo ^<Project^>the builder's^</Project^>\r\n>\"app\\obj\\project.assets.json\" echo {}\r\n"
    } else {
        ""
    };
    stub_dotnet_words_doing(case, restore_exit, rewrite)
}

/// [`stub_dotnet_words`] whose `restore` runs the batch script `rewrite` in its working folder before it exits.
pub(super) fn stub_dotnet_words_doing(case: &Case, restore_exit: i32, rewrite: &str) -> PathBuf {
    let stub = case.folder().join("stub-dotnet-words");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("dotnet.cmd"),
        format!(
            "@echo off\r\necho %*>>\"{}\"\r\nif /i not \"%~1\"==\"restore\" exit /b 0\r\n\
             echo restore: out\r\necho restore: note 1>&2\r\n{rewrite}exit /b {restore_exit}\r\n",
            shown(&dotnet_words(case))
        ),
    )
    .expect("the dotnet stub can be written");
    stub
}

/// `gate box run` of `payload`, started.
pub(super) fn start_box(case: &Case, payload: &Value) -> Running {
    box_call(case, &["box", "run"], &self::payload(payload)).start()
}

pub(super) fn let_go(go: &Path) {
    fs::write(go, "").expect("the go file can be made");
}

/// The pid in the `spawned <pid>` line of `stdout`.
pub(super) fn spawned_pid(stdout: &str) -> u32 {
    let line = stdout
        .lines()
        .find_map(|line| unstamped(line).text.strip_prefix("spawned "))
        .expect("a spawned line");
    line.parse().expect("the spawned line holds a pid")
}

/// Waits until the process `pid` has ended.
pub(super) fn wait_until_gone(pid: u32) {
    wait_until(&format!("process {pid} ending"), || {
        gate_win32::process_start_of(pid).expect("the process can be looked for").is_none()
    });
}

/// The seam that gives a held work folder one try, so a case that expects the busy refusal waits for nothing.
pub(super) const NO_LOCK_WAIT: [&str; 2] = ["--test-box-lock-wait-ms", "0"];

/// The line a box says once when it starts to wait for the work folder `k` another run holds.
pub(super) const WAITING_FOR_K: &str = "gate: remote waiting for work folder k: another run still holds it";

/// A beat a waiting box says, unstamped: from the start of its line, whatever comes before it.
pub(super) const BARE_BEAT: &str = "\ngate-remote-heartbeat: 0";

/// [`run_box`] with one try at the work folder's lock ([`NO_LOCK_WAIT`]).
pub(super) fn run_box_trying_once(case: &Case, payload: &Value) -> Outcome {
    let [seam, none] = NO_LOCK_WAIT;
    box_call(case, &["box", seam, none, "run"], &self::payload(payload)).finish()
}

/// `gate box <verb>` of `payload`, not yet started, beating every 200 ms while it waits.
pub(super) fn beating_call(case: &Case, verb: &str, payload: &Value) -> BoxCall {
    let stop = shown(&case.folder());
    let words = ["box", "--test-heartbeat-ms", "200", "--test-box-root-walk-stop", &stop, verb];
    bare_box_call(case, &words, &self::payload(payload))
}

/// The lock of the work folder of `payload`, held by the test until dropped as another run holds it.
pub(super) fn held_work_lock(payload: &Value) -> fs::File {
    let lock = Path::new(field(payload, "Lock"));
    fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(lock)
        .expect("the work folder's lock can be held")
}

/// How many of the lines `outcome` holds on stderr begin with `start`.
pub(super) fn said_starting(outcome: &Outcome, start: &str) -> usize {
    lines(&outcome.stderr).iter().filter(|line| line.starts_with(start)).count()
}

/// The last-write time of the file at `path`.
pub(super) fn modified(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .expect("the file's last write can be read")
}

/// The start marker the box says for the run of `payload` just before its command starts.
pub(super) fn started_line(payload: &Value) -> String {
    format!("gate-remote-started: {}", field(payload, "Nonce"))
}

/// The status line the box says for a command of `payload`'s run that exited with the whole code `code`.
pub(super) fn status_said(payload: &Value, code: u32) -> String {
    format!("gate-remote-status: {} {code}", field(payload, "Nonce"))
}

/// The line the box says for the run of `payload` once its command left the tree as the snapshot had it.
pub(super) fn back_none_said(payload: &Value) -> String {
    gate_wire::back_none_line(field(payload, "Nonce"))
}

/// `stderr` of the run of `payload` past the box's two checkout lines it starts with: its start line, then its done
/// line, whose seconds are a finite number of at least 0.
pub(super) fn after_checkout<'s>(payload: &Value, stderr: &'s str) -> &'s str {
    let nonce = field(payload, "Nonce");
    let start = format!("gate-remote-checkout: {nonce} start\n");
    let done = format!("gate-remote-checkout: {nonce} done ");
    let lines = stderr
        .strip_prefix(start.as_str())
        .and_then(|rest| rest.strip_prefix(done.as_str()))
        .and_then(|rest| rest.split_once('\n'));
    assert!(
        lines.is_some_and(|(seconds, _)| seconds.parse::<f64>().is_ok_and(|seconds| seconds.is_finite() && seconds >= 0.0)),
        "the checkout's start and done lines come first: {stderr:?}"
    );
    lines.map_or("", |(_, rest)| rest)
}

/// `said`, lines of the run of `payload`, without the one line giving its command's peak committed memory, which comes
/// right before the command's status line, and the one giving its CPU right before that, whose figures vary.
pub(super) fn peak_left_out(payload: &Value, said: &str) -> String {
    let peak = peak_commit_pattern(payload);
    let at: Vec<usize> = (0..)
        .zip(said.lines())
        .filter(|(_, line)| peak.is_match(line))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(at.len(), 1, "one peak commit line: {said:?}");
    let next = said.lines().nth(at[0] + 1);
    assert!(
        next.is_some_and(|line| line.starts_with("gate-remote-status:")),
        "right before the status line: {said:?}"
    );
    let cpu = gate_wire::cpu_prefix(field(payload, "Nonce"));
    let cpu_at: Vec<usize> = (0..)
        .zip(said.lines())
        .filter(|(_, line)| line.starts_with(&cpu))
        .map(|(at, _)| at + 1)
        .collect();
    assert_eq!(cpu_at, at, "one CPU line, right before the peak commit line: {said:?}");
    said.split_inclusive('\n')
        .filter(|line| !peak.is_match(line.trim_end()) && !line.starts_with(&cpu))
        .collect()
}

/// `stderr` of the run of `payload` past the box's checkout start line it starts with, as a checkout that failed says
/// it, with no done line after it.
pub(super) fn after_checkout_start<'s>(payload: &Value, stderr: &'s str) -> &'s str {
    let start = format!("gate-remote-checkout: {} start\n", field(payload, "Nonce"));
    let rest = stderr.strip_prefix(start.as_str());
    assert!(rest.is_some(), "the checkout's start line comes first: {stderr:?}");
    rest.unwrap_or_default()
}

/// The tag the box says for the run of `payload` just before its human refusal line, refused for `reason`.
pub(super) fn refused_line(payload: &Value, reason: &str) -> String {
    format!("gate-remote-refused: {} {reason}", field(payload, "Nonce"))
}

/// How long a box whose client is gone may take to end: a hang guard, since the box sees the gone client within a
/// heartbeat period of 200 ms and ends then.
pub(super) const QUIET_CLIENT_GONE_GUARD: Duration = Duration::from_secs(60);

/// The fake-tool `mark` file at `path`, empty when no run marked it.
pub(super) fn marks(path: &Path) -> String {
    let text = fs::read_to_string(path);
    if matches!(&text, Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
        return String::new();
    }
    text.expect("the mark file can be read")
}

/// The `dacl` line of a command whose default DACL grants `GENERIC_ALL` (0x10000000, stored as given) to this suite's
/// user and to SYSTEM alone, in that order: the restricted token's, which no token Windows gives a process has.
pub(super) fn restricted_dacl_line() -> String {
    let user = gate_win32::token_facts().expect("this process's token can be read").user;
    format!("dacl {user}:0x10000000 S-1-5-18:0x10000000")
}

/// A `gate box inflight --stdin` request line for the builder's root `root`.
pub(super) fn inflight_payload(root: &Path) -> String {
    payload(&json!({ "Root": shown(root) }))
}

/// The lock `name` of the work folder `work`, opened with no sharing at all, as a run holds it; held until the caller
/// drops it.
pub(super) fn hold_lock(work: &Path, name: &str) -> fs::File {
    let lock = work.join(name);
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&lock)
        .expect("the work folder's lock can be held, as a run holds it")
}

/// A canary folder beside the case folder, so outside every folder the box lays out, holding only `keep.txt`; made
/// afresh, an earlier run's removed first.
pub(super) fn canary(case: &Case, name: &str) -> PathBuf {
    let mut folder = case.folder().into_os_string();
    folder.push(format!("-{name}"));
    let folder = PathBuf::from(folder);
    if folder.exists() {
        fs::remove_dir_all(&folder).expect("an earlier run's canary can be removed");
    }
    fs::create_dir_all(&folder).expect("the canary folder can be made");
    fs::write(folder.join("keep.txt"), "keep").expect("the canary's file can be written");
    folder
}

/// The names in `folder`.
pub(super) fn entries_of(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("the folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether nothing, not even a link, has the name `path`.
pub(super) fn is_gone(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err()
}

/// Whether `path` is a folder itself, not a link or a junction.
pub(super) fn is_real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// The pair payload of `app` and `lib` whose command, `.\change.cmd`, changes the main tree's `a.txt`, its snapshots
/// pushed; the commits, the main first.
pub(super) fn changing_pair(case: &Case) -> (Value, Vec<String>) {
    let mut payload = pair_payload(case, &["lib"], &[r".\change.cmd"]);
    let commits = pair_snapshot(
        case,
        &mut payload,
        &[("change.cmd", "@echo changed> a.txt\r\n"), ("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")])],
    );
    (payload, commits)
}

/// The pair payload of `app`, `lib` and `tools` whose command, `.\change.cmd`, changes `a.txt` in the main tree and
/// `b.txt` in `lib`'s, leaving `tools` unchanged, its snapshots pushed.
pub(super) fn changing_two_of_three(case: &Case) -> Value {
    changing_two_of_three_after(case, "")
}

/// [`changing_two_of_three`], its command running the cmd lines `first` before it changes anything.
pub(super) fn changing_two_of_three_after(case: &Case, first: &str) -> Value {
    let mut payload = pair_payload(case, &["lib", "tools"], &[r".\change.cmd"]);
    let change = format!("{first}@echo changed> a.txt\r\n@echo changed> ..\\lib\\b.txt\r\n");
    let change = change.as_str();
    pair_snapshot(
        case,
        &mut payload,
        &[("change.cmd", change), ("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")]), ("tools", &[("c.txt", "tools\n")])],
    );
    payload
}

/// The line the box says for a stop that came before the command of the job `name` started.
pub(super) fn stopped_line_for(name: &str) -> String {
    format!("gate: the gate failed while running the command: the job {name} was stopped before the command started")
}

/// The script a stub dotnet runs to hold the restore: a helper that waits for `never` is started and announced
/// (`spawned <pid>`), then the stub waits for `never` too, so the restore runs until something ends it.
pub(super) fn held_restore(never: &Path) -> String {
    let never_word = shown(never);
    format!("@\"{FAKE_TOOL}\" spawn-wait \"{never_word}\"\r\n@\"{FAKE_TOOL}\" wait \"{never_word}\"\r\n")
}

/// A command the box's ceiling cases run that never ends on its own within any case's time.
pub(super) const ENDLESS: &[&str] = &[FAKE_TOOL, "err", "started", "sleep", "600000"];

/// `gate box run` of `payload` with `seams` before the verb, to its end.
pub(super) fn run_box_with_seams(case: &Case, payload: &Value, seams: &[&str]) -> Outcome {
    let mut args = vec!["box"];
    args.extend_from_slice(seams);
    args.push("run");
    box_call(case, &args, &self::payload(payload)).finish_read()
}

/// The lines of `outcome`'s stderr that start with `prefix`.
pub(super) fn lines_starting<'a>(outcome: &'a Outcome, prefix: &str) -> Vec<&'a str> {
    outcome.stderr.lines().filter(|line| line.starts_with(prefix)).collect()
}

/// The pattern of the `gate-remote-adjusted:` line that names the nonce of `payload` and has three decimals.
pub(super) fn adjusted_pattern(payload: &Value) -> Regex {
    Regex::new(&format!(r"^gate-remote-adjusted: {} (\d+\.\d{{3}})$", field(payload, "Nonce"))).expect("the pattern compiles")
}

/// The seconds of the one `gate-remote-adjusted:` line in `outcome`'s stderr, which names the nonce of `payload` and
/// has three decimals.
pub(super) fn adjusted_seconds(outcome: &Outcome, payload: &Value) -> f64 {
    let adjusted = adjusted_pattern(payload);
    let lines = lines_starting(outcome, "gate-remote-adjusted:");
    assert_eq!(lines.len(), 1, "one adjusted line: {outcome:?}");
    assert!(adjusted.is_match(lines[0]), "this run's adjusted line, of three decimals: {outcome:?}");
    let captures = adjusted.captures(lines[0]).expect("it matched");
    captures[1].parse().expect("the seconds are a number")
}

/// The pattern of the `gate-remote-peak-commit:` line that names the nonce of `payload`, its whole bytes captured.
pub(super) fn peak_commit_pattern(payload: &Value) -> Regex {
    Regex::new(&format!(r"^gate-remote-peak-commit: {} (\d+)$", field(payload, "Nonce"))).expect("the pattern compiles")
}

/// The place and the bytes of the one `gate-remote-peak-commit:` line in `outcome`'s stderr, which names the nonce of
/// `payload`.
pub(super) fn peak_commit_said(outcome: &Outcome, payload: &Value) -> (usize, u64) {
    let peak = peak_commit_pattern(payload);
    assert_eq!(
        lines_starting(outcome, "gate-remote-peak-commit:").len(),
        1,
        "one peak commit line: {outcome:?}"
    );
    let said = outcome.stderr.lines().enumerate().find_map(|(at, line)| {
        peak.captures(line)
            .map(|captures| (at, captures[1].parse().expect("the bytes are a number")))
    });
    assert!(said.is_some(), "this run's peak commit line, of whole bytes: {outcome:?}");
    said.expect("it is there")
}

/// The file the interrupted-command cases' command writes before it is ended mid-run.
pub(super) const HALF_WRITTEN: &str = r"bin\Release\x.runtimeconfig.json";

/// Sets the creation and last-write times of the file `path` back by `by`.
pub(super) fn backdated(path: &Path, by: Duration) {
    use std::os::windows::fs::FileTimesExt;
    let then = std::time::SystemTime::now() - by;
    let file = fs::OpenOptions::new().write(true).open(path).expect("the file can be opened");
    file.set_times(fs::FileTimes::new().set_modified(then).set_created(then))
        .expect("its times can be set");
}

/// The interrupted-command record of the work folder of `payload`, `{Work}.command`.
pub(super) fn command_record(payload: &Value) -> PathBuf {
    PathBuf::from(format!("{}.command", field(payload, "Work")))
}

/// Runs the command of `payload` to its end, then a run whose command writes [`HALF_WRITTEN`] and is killed by the
/// box's ceiling; the work folder, the half-written file in it and the lock closed.
pub(super) fn killed_mid_write(case: &Case, payload: &Value) -> PathBuf {
    let first = run_box(case, payload);
    assert_eq!(first.code, Some(0), "the run that lays the work folder out: {first:?}");
    let mut killed = renamed(payload, 1);
    killed["Command"] = json!([FAKE_TOOL, "write", HALF_WRITTEN, "{", "err", "started", "sleep", "600000"]);
    killed["Timeout"] = json!(1);
    let second = run_box_with_seams(case, &killed, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);
    assert_eq!(second.code, Some(124), "the box's ceiling killed the command mid-write: {second:?}");
    let work = PathBuf::from(field(payload, "Work"));
    assert!(work.join(HALF_WRITTEN).exists(), "the killed command left its file");
    assert!(command_record(payload).exists(), "a killed command leaves its record");
    wait_until_closed(Path::new(field(payload, "Lock")));
    work
}

/// `payload` renamed for the third run of a case, its command printing `ran`.
pub(super) fn ran_next(payload: &Value) -> Value {
    let mut next = renamed(payload, 2);
    next["Command"] = json!([FAKE_TOOL, "out", "ran"]);
    next
}
