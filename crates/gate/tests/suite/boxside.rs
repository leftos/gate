//! The hidden `gate box`, run as the builder runs it over ssh: no `--state-dir`, every path in the base64 JSON payload,
//! all of them under the case's folder. git must be on PATH; a case about dotnet sets the gate's PATH itself.

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::ops::{Deref, DerefMut};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gate_win32::{EnvironmentBlock, Job, Launch, LaunchOutput, OpenedJob, StoppableProcess};
use gate_wire::slots::BOX_SLOTS_LINE;
use gate_wire::stamp::{Tag, is_process_line, unstamped};
use jiff::{SignedDuration, Timestamp};
use proc_table::Win32ProcessTable;
use regex::Regex;
use serde_json::{Value, json};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

use crate::support::{
    Case, Escapee, FAKE_TOOL, GATE, GIT_REDIRECTS, Go, HANG_GUARD, NetfxKey, Outcome, RebootKey, Running, StderrCloser, UNTIL_KILLED,
    allow_breakaway, box_payload, build_version, copy_tool, finish, junction, log_texts, names, shown, start_with_closable_stderr,
    start_with_closed_stdout, start_with_stdin, wait_until, wait_until_closed,
};

mod channel_pc;
mod desktop;
mod drain;
mod inputs;
mod lfs;
mod load;
mod outputs;
mod prune;
mod register;
mod slots;
mod tools;
mod volume;
mod warm;

const BOX_USAGE: &str = concat!(
    "usage: gate box preflight|run|stop|boot|outputs|inflight|inputs|lfs|drain --stdin (the base64 JSON request as stdin's first line)\n",
    "       gate box prune --root <folder> [--keys <key>...]\n",
    "       gate box hold --root <root> --holder <text> --ceiling <seconds> [--wait <seconds>] -- <command> [args...]\n",
    "       gate box desktop-hold --root <folder> --holder <text> --ceiling <seconds> [--wait <seconds>]\n",
);

/// The request line for `json`, as the remote client encodes it: base64 of the JSON, without its newline.
fn payload(json: &Value) -> String {
    STANDARD.encode(json.to_string())
}

/// The heartbeat period every box call of the suite passes unless it says otherwise: long enough that no beat lands in
/// a case's output however slow a loaded machine makes the run.
const QUIET_HEARTBEAT_MS: &str = "2147483647";

/// A `gate box … --stdin` not yet started and the request it reads as stdin's first line, which each start writes. It
/// derefs to its command, so a case sets the box's environment as on any command.
struct BoxCall {
    command: Command,
    request: String,
}

impl BoxCall {
    /// Starts the box with its request line written and its stdin left open, for the case to write more or to drop.
    fn start_with_stdin(self) -> (Running, ChildStdin) {
        let (running, mut stdin) = start_with_stdin(self.command);
        send_request(&mut stdin, &self.request);
        (running, stdin)
    }

    /// Starts the box with its request line written and its stdin then closed.
    fn start(self) -> Running {
        let (running, stdin) = self.start_with_stdin();
        drop(stdin);
        running
    }

    /// Runs the box to its end, its request line written and its stdin then closed.
    fn finish(self) -> Outcome {
        read_back(&self.start().finish())
    }

    /// Starts the box as [`start_with_closed_stdout`] does, its request line written and its stdin then closed.
    fn start_with_closed_stdout(self) -> Running {
        let (running, mut stdin) = start_with_closed_stdout(self.command);
        send_request(&mut stdin, &self.request);
        drop(stdin);
        running
    }

    /// Starts the box as [`start_with_closable_stderr`] does, its request line written and its stdin then closed; the
    /// case closes the box's stderr with the [`StderrCloser`] returned.
    fn start_with_closable_stderr(self) -> (Running, StderrCloser) {
        let (running, stdin, stderr) = self.start_with_stdin_and_closable_stderr();
        drop(stdin);
        (running, stderr)
    }

    /// [`BoxCall::start_with_closable_stderr`] with the box's stdin left open, for the case to write more.
    fn start_with_stdin_and_closable_stderr(self) -> (Running, ChildStdin, StderrCloser) {
        let (running, mut stdin, stderr) = start_with_closable_stderr(self.command);
        send_request(&mut stdin, &self.request);
        (running, stdin, stderr)
    }
}

/// Waits for `running`, a box whose client went or whose step parked, to end, failing once `guard` has passed while it
/// still runs: the box is ended then, and the failure prints what it said so far, so a fired guard says where it was.
#[expect(clippy::panic, reason = "a box that never ended fails its case with what it said so far")]
fn ended_within(mut running: Running, guard: Duration) -> Outcome {
    let deadline = Instant::now() + guard;
    while running.is_running() {
        if Instant::now() >= deadline {
            let said = read_back(&running.kill());
            panic!(
                "the box still runs {} s after its client went or its step parked; it said {said:?}",
                guard.as_secs()
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
    read_back(&running.finish())
}

/// `outcome` with each line of its stdout and stderr as a case asserts on it: read through [`unstamped`], the box's
/// process lines (its own, and each process joining or leaving the command's job) left out. `box run` stamps every
/// line but its protocol lines; every other verb's lines read back as they are.
fn read_back(outcome: &Outcome) -> Outcome {
    let texts = |said: &str| -> String {
        let mut texts = String::new();
        for line in said.lines() {
            let read = unstamped(line);
            if read.tag == Some(Tag::Gat) && is_process_line(read.text) {
                continue;
            }
            texts.push_str(read.text);
            texts.push('\n');
        }
        texts
    };
    Outcome {
        stdout: texts(&outcome.stdout),
        stderr: texts(&outcome.stderr),
        raw_stdout: raw_texts(&outcome.raw_stdout),
        code: outcome.code,
    }
}

/// The bytes of `raw`, a box's stdout, with each line's stamp and tag cut off and the box's process lines left out,
/// every other byte as it came.
fn raw_texts(raw: &[u8]) -> Vec<u8> {
    let mut texts = Vec::with_capacity(raw.len());
    for line in raw.split_inclusive(|byte| *byte == b'\n') {
        let shown = String::from_utf8_lossy(line);
        let read = unstamped(shown.trim_end_matches(['\r', '\n']));
        if read.tag == Some(Tag::Gat) && is_process_line(read.text) {
            continue;
        }
        let cut = match read.stamp {
            // The stamp, a space and the three-letter tag, then the space before a text that is not empty.
            Some(stamp) => (stamp.len() + 4 + usize::from(!read.text.is_empty())).min(line.len()),
            None => 0,
        };
        texts.extend_from_slice(&line[cut..]);
    }
    texts
}

/// A box's outcome as a case asserts on it ([`read_back`]), for a box run to its end through any of its starts.
trait ReadBack {
    fn finish_read(self) -> Outcome;
}

impl ReadBack for Running {
    fn finish_read(self) -> Outcome {
        read_back(&self.finish())
    }
}

impl ReadBack for BoxCall {
    fn finish_read(self) -> Outcome {
        BoxCall::finish(self)
    }
}

impl Deref for BoxCall {
    type Target = Command;

    fn deref(&self) -> &Command {
        &self.command
    }
}

impl DerefMut for BoxCall {
    fn deref_mut(&mut self) -> &mut Command {
        &mut self.command
    }
}

/// Writes `request` and its newline to the box's stdin. A write that fails because the box has already gone is left to
/// the case's assertions on what the box said, since a box that never read its request says so.
fn send_request(stdin: &mut ChildStdin, request: &str) {
    drop(stdin.write_all(format!("{request}\n").as_bytes()));
}

/// `gate box` with `args` after `box` (the seams, then the verb) and `--stdin`, its heartbeat period
/// [`QUIET_HEARTBEAT_MS`] and the walk above its work root ending at the case folder, without the git variables the
/// suite may have inherited; `request` is its stdin's first line.
fn box_call(case: &Case, args: &[&str], request: &str) -> BoxCall {
    box_call_stopped_at(case, &case.folder(), args, request)
}

/// [`box_call`] with the walk above the work root ending at `stop`, unjudged, in place of the case folder. Its long git
/// steps are bound at [`SUITE_GIT_LONG_MS`] in place of the box's 30 minutes, so the box's own bound fires before the
/// suite's [`HANG_GUARD`] and a hung git step is said by the box, naming what still ran.
fn box_call_stopped_at(case: &Case, stop: &Path, args: &[&str], request: &str) -> BoxCall {
    let stop = shown(stop);
    let mut words = vec![
        "box",
        "--test-heartbeat-ms",
        QUIET_HEARTBEAT_MS,
        "--test-box-root-walk-stop",
        &stop,
        "--test-box-git-long-ms",
        SUITE_GIT_LONG_MS,
    ];
    words.extend_from_slice(args.strip_prefix(&["box"][..]).unwrap_or(args));
    bare_box_call(case, &words, request)
}

/// [`box_call`] with `args` as they are, no seam added.
fn bare_box_call(case: &Case, args: &[&str], request: &str) -> BoxCall {
    let mut words = args.to_vec();
    words.push("--stdin");
    BoxCall {
        command: bare_box_command(case, &words),
        request: request.to_owned(),
    }
}

/// The gate with `args` as they are, no seam added, without the git variables the suite may have inherited.
fn bare_box_command(case: &Case, args: &[&str]) -> Command {
    let mut command = case.gate_without_state_dir(args);
    for name in GIT_REDIRECTS {
        command.env_remove(name);
    }
    command
}

/// `gate box <verb> --stdin` of the request line `request`, with `PATH` set to `path` when given, to its end.
fn gate_box(case: &Case, verb: &str, request: &str, path: Option<&OsString>) -> Outcome {
    let mut call = box_call(case, &["box", verb], request);
    if let Some(path) = path {
        call.env("PATH", path);
    }
    call.finish_read()
}

/// A preflight's two folders under the case folder, laid out as the client lays out a builder's root: the bare
/// repository `remote\k.git` and the work folder `remote\work\k`, the root `remote` not yet made.
struct Folders {
    bare: String,
    work: String,
}

impl Folders {
    fn new(case: &Case) -> Folders {
        let remote = case.folder().join("remote");
        let text = |path: PathBuf| path.to_str().expect("the case folder is Unicode").to_owned();
        Folders {
            bare: text(remote.join("k.git")),
            work: text(remote.join("work").join("k")),
        }
    }

    fn payload(&self) -> String {
        payload(&json!({"Key": "k", "Bare": self.bare, "Work": self.work, "Lock": format!("{}.lock", self.work), "Job": "unused"}))
    }

    fn alternates_path(&self) -> PathBuf {
        Path::new(&self.work).join(".git").join("objects").join("info").join("alternates")
    }

    fn alternates(&self) -> Vec<u8> {
        fs::read(self.alternates_path()).expect("the alternates file can be read")
    }

    /// What preflight writes as the alternates file.
    fn written_alternates(&self) -> Vec<u8> {
        format!("{}/objects\n", self.bare.replace('\\', "/")).into_bytes()
    }
}

/// `git` with `args`, which must succeed; its stdout less the line end.
fn git(args: &[&str]) -> String {
    let mut command = Command::new("git");
    for name in GIT_REDIRECTS {
        command.env_remove(name);
    }
    crate::support::git_home_for(&mut command);
    let output = command.args(args).output().expect("git starts; the box cases need git on PATH");
    assert!(output.status.success(), "git {args:?} failed: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim_end().to_owned()
}

/// The folder on the suite's PATH that holds git.exe.
fn git_folder() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH is set");
    std::env::split_paths(&path)
        .find(|folder| folder.join("git.exe").is_file())
        .expect("git.exe is on PATH; the box cases need it")
}

/// A PATH of `folders`, then git's folder.
fn path_with_git(folders: &[PathBuf]) -> OsString {
    std::env::join_paths(folders.iter().cloned().chain([git_folder()])).expect("the folders join into a PATH")
}

/// A PATH of `folders` first, then the suite's own PATH less every folder holding a `dotnet`: the box finds the stub's
/// dotnet and no real one behind it, and git keeps everything its helpers need. A git with its own bin folder alone on
/// PATH, under a caller's `MSYSTEM`, cannot find `sh` and crashes with an access violation at its first shell start,
/// which a run's `git fetch` reaches, though the steps a preflight runs do not.
fn path_for_run(folders: &[PathBuf]) -> OsString {
    let own = std::env::var_os("PATH").expect("PATH is set");
    let without_dotnet = std::env::split_paths(&own).filter(|folder| !holds_dotnet(folder));
    std::env::join_paths(folders.iter().cloned().chain(without_dotnet)).expect("the folders join into a PATH")
}

/// Whether `folder` holds a `dotnet` named with any of the four extensions a `PATHEXT` search tries, `.exe`, `.cmd`,
/// `.bat` and `.com`, so [`path_for_run`] drops it.
fn holds_dotnet(folder: &Path) -> bool {
    ["exe", "cmd", "bat", "com"]
        .iter()
        .any(|extension| folder.join(format!("dotnet.{extension}")).is_file())
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// Checks a passed preflight said no `gate: ` line on stderr (git's own hints may be there) and returns its stdout lines.
fn passed(outcome: &Outcome) -> Vec<&str> {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.lines().any(|line| line.starts_with("gate: ")), "{outcome:?}");
    lines(&outcome.stdout)
}

#[test]
fn boot_prints_one_round_trip_utc_line() {
    let case = Case::new("boot_prints_one_round_trip_utc_line");
    let shape = Regex::new(r"^gate: remote boot (\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{7}Z)$").expect("the pattern compiles");
    let mut times = Vec::new();
    for _ in 0..2 {
        let outcome = gate_box(&case, "boot", &payload(&json!({})), None);

        assert_eq!(outcome.code, Some(0), "{outcome:?}");
        assert_eq!(outcome.stderr, "");
        let printed = lines(&outcome.stdout);
        assert_eq!(printed.len(), 1, "one line: {outcome:?}");
        let captures = shape
            .captures(printed[0])
            .expect("the boot line is round-trip UTC with seven fractional digits");
        times.push(captures[1].parse::<Timestamp>().expect("the boot time parses"));
    }

    assert!(
        times[1].duration_since(times[0]).abs() <= SignedDuration::from_secs(30),
        "two boot times of one boot are within the client's slack: {times:?}"
    );
}

/// A preflight makes the bare repository alone, saying the work folder's tree is new; the run after it makes the work
/// folder's tree with its origin, line-ending config and alternates.
#[test]
fn preflight_creates_the_bare_repo_and_the_run_creates_the_work_folder() {
    let case = Case::new("preflight_creates_the_bare_repo_and_work_folder");
    let folders = Folders::new(&case);

    let outcome = preflight_with_git_bin(&case, &folders.payload(), &case.folder().join("fake-git").join("bin"));

    let printed = passed(&outcome);
    assert_eq!(printed.len(), 6, "{outcome:?}");
    assert_eq!(printed[0], format!("gate: remote created {}", folders.bare));
    assert_eq!(printed[1], format!("gate: remote version {}", build_version(&case)));
    assert_eq!(printed[2], "gate: remote warm none", "a folder not made yet is not warm: {outcome:?}");
    assert_eq!(printed[3], "gate: remote new work tree", "{outcome:?}");
    assert!(printed[4].starts_with("gate: remote boot "), "{outcome:?}");
    assert!(printed[5].starts_with("gate: remote sdks "), "{outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "the preflight makes no work folder: {outcome:?}");
    assert_eq!(case.folder_entries(), ["remote"], "the box writes only where the payload says");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let ran = run_box(&case, &payload);

    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(
        Path::new(&folders.work).join(".git").is_dir(),
        "the run makes the work folder's tree: {ran:?}"
    );
    assert_eq!(git(&["-C", &folders.work, "config", "--get", "remote.origin.url"]), folders.bare);
    assert_eq!(git(&["-C", &folders.work, "config", "--local", "--get", "core.autocrlf"]), "false");
    assert_eq!(git(&["-C", &folders.work, "config", "--local", "--get", "core.eol"]), "lf");
    assert_eq!(folders.alternates(), folders.written_alternates());
    assert!(!case.local_app_data().exists(), "the box reads and writes nothing under LOCALAPPDATA");
}

/// A preflight beside a stale `.git\config.lock` that an ended git step left passes and leaves both the lock and a
/// changed origin alone: it writes nothing in the work folder and runs no git there.
#[test]
fn a_preflight_beside_a_stale_config_lock_passes_and_leaves_it_and_the_config_alone() {
    let case = Case::new("preflight_stale_config_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the run lays the tree out");
    let work = field(&payload, "Work");
    let config = Path::new(work).join(r".git\config");
    let lock = Path::new(work).join(r".git\config.lock");
    git(&["-C", work, "config", "remote.origin.url", "C:/other/x.git"]);
    fs::write(&lock, "held").expect("a stale config lock can be planted");
    let before = fs::read(&config).expect("the config can be read");

    let outcome = gate_box(&case, "preflight", &self::payload(&payload), None);

    passed(&outcome);
    assert_eq!(
        fs::read(&config).expect("the config can still be read"),
        before,
        "the config is left as it was"
    );
    assert_eq!(
        fs::read(&lock).expect("the stale lock still stands"),
        b"held",
        "the lock is left as it was"
    );
}

/// A passing run, then a preflight and a run after a killed git step left `.git\config.lock`: both pass and the run
/// sweeps the lock away before its layout.
#[test]
fn a_run_after_a_killed_git_config_sweeps_its_lock_and_passes() {
    let case = Case::new("run_after_killed_config_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run passes");
    let lock = Path::new(field(&payload, "Work")).join(r".git\config.lock");
    fs::write(&lock, "held").expect("a stale config lock can be planted");

    let preflight = gate_box(&case, "preflight", &self::payload(&payload), None);
    let again = run_box(&case, &renamed(&payload, 1));

    passed(&preflight);
    assert_eq!(again.code, Some(0), "{again:?}");
    assert!(!lock.exists(), "the run's sweep removed the stale lock");
}

/// A run of one repo after a git init killed before its HEAD had been written makes the tree again.
#[test]
fn a_run_after_a_killed_git_init_makes_the_tree_again() {
    let case = Case::new("run_after_killed_git_init");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let head = Path::new(field(&payload, "Work")).join(r".git\HEAD");
    fs::remove_file(&head).expect("HEAD can be removed");

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert!(head.is_file(), "the run made the tree again: {again:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts back the line-ending config a command unset, before its checkout: a text file the first run
/// did not have is checked out with its LF bytes.
#[test]
fn a_run_puts_back_a_missing_line_end_config() {
    let case = Case::new("run_puts_back_line_end_config");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    git(&["-C", field(&payload, "Work"), "config", "--unset", "core.autocrlf"]);
    git(&["-C", field(&payload, "Work"), "config", "--unset", "core.eol"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let home = case.folder().join("home");
    fs::create_dir_all(&home).expect("the home folder can be made");
    fs::write(home.join(".gitconfig"), "[core]\n\tautocrlf = true\n\teol = crlf\n").expect("the global config can be written");
    let work = field(&payload, "Work");

    let again = run_box_with_env(&case, &renamed(&payload, 1), "HOME", &shown(&home));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(git(&["-C", work, "config", "--local", "--get", "core.autocrlf"]), "false");
    assert_eq!(git(&["-C", work, "config", "--local", "--get", "core.eol"]), "lf");
    let bytes = fs::read(Path::new(work).join("b.txt")).expect("the new text file is checked out");
    assert_eq!(bytes, b"b\n", "the checkout kept the snapshot's LF bytes: {again:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts an origin with two urls back to the bare repository alone.
#[test]
fn a_run_puts_back_an_origin_with_two_urls() {
    let case = Case::new("run_origin_two_urls");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    git(&["-C", work, "config", "--unset-all", "remote.origin.url"]);
    git(&["-C", work, "config", "--add", "remote.origin.url", "C:/other/one.git"]);
    git(&["-C", work, "config", "--add", "remote.origin.url", "C:/other/two.git"]);

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    let urls = git(&["-C", work, "config", "--local", "--get-all", "remote.origin.url"]);
    assert_eq!(
        urls.lines().collect::<Vec<_>>(),
        [field(&payload, "Bare")],
        "one url, the bare: {again:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts line-ending config set twice back to one `core.autocrlf = false`.
#[test]
fn a_run_puts_back_line_end_config_set_twice() {
    let case = Case::new("run_line_end_config_twice");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    git(&["-C", work, "config", "--add", "core.autocrlf", "true"]);

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    let autocrlf = git(&["-C", work, "config", "--local", "--get-all", "core.autocrlf"]);
    assert_eq!(autocrlf.lines().collect::<Vec<_>>(), ["false"], "once, false: {again:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo puts another url in an old-style dotted `[remote.origin]` section back to the bare repository.
#[test]
fn a_run_puts_back_a_dotted_remote_origin_url() {
    let case = Case::new("run_dotted_remote_origin");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    let config = Path::new(work).join(r".git\config");
    git(&["-C", work, "config", "remote.origin.url", "C:/other/x.git"]);
    let text = fs::read_to_string(&config)
        .expect("the config reads")
        .replace("[remote \"origin\"]", "[remote.origin]");
    fs::write(&config, text).expect("the dotted section can be written");

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(
        git(&["-C", work, "config", "--get", "remote.origin.url"]),
        field(&payload, "Bare"),
        "the run pointed the dotted remote at its own bare again"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo points `origin` at its own bare repository again and rewrites its alternates file when its
/// command changed both.
#[test]
fn a_run_puts_back_another_origin_and_alternates() {
    let case = Case::new("run_puts_back_origin_alternates");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    let alternates = Path::new(work).join(r".git\objects\info\alternates");
    git(&["-C", work, "config", "remote.origin.url", "C:/other/x.git"]);
    fs::write(&alternates, "C:/other/objects\n").expect("the alternates file can be written");

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(
        git(&["-C", work, "config", "--get", "remote.origin.url"]),
        field(&payload, "Bare"),
        "the run pointed origin at its own bare again"
    );
    assert_eq!(
        fs::read_to_string(&alternates).expect("the alternates file can be read"),
        format!("{}/objects\n", field(&payload, "Bare").replace('\\', "/")),
        "the run rewrote the alternates file"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run of one repo on a tree an earlier run settled starts no `git config` step: a parked step named `git config`
/// never fires and the run passes.
#[test]
fn a_run_of_a_settled_tree_starts_no_config_git() {
    let case = Case::new("run_settled_no_config_git");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "config", &parked);
    let limit = format!("git config:{ARMED_LIMIT_MS}");

    let outcome = run_box_parked(&case, &renamed(&payload, 1), &path_for_run(&[stub]), &["--test-box-git-limit", &limit]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!parked.exists(), "no git config step is started: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A first preflight makes the bare repository and neither the work folder nor the key's work lock: the work folder
/// and its lock are the run's, inputs' and LFS verbs' alone.
#[test]
fn a_preflight_makes_no_work_folder_and_no_work_lock() {
    let case = Case::new("preflight_no_work_folder_no_lock");
    let folders = Folders::new(&case);

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    passed(&outcome);
    assert!(
        Path::new(&folders.bare).join("HEAD").is_file(),
        "the bare repository is made: {outcome:?}"
    );
    assert!(!Path::new(&folders.work).exists(), "no work folder is made: {outcome:?}");
    assert!(
        !Path::new(&format!("{}.lock", folders.work)).exists(),
        "no work lock is made: {outcome:?}"
    );
}

/// A volume's size the free-space cases give, whose floor's low mark is 200 GiB.
const SPACE_TOTAL: u64 = 1000 << 30;

/// A preflight of `folders` with the box seams `seams` before its verb.
fn preflight_seamed(case: &Case, folders: &Folders, seams: &[&str]) -> Outcome {
    let mut words = vec!["box"];
    words.extend_from_slice(seams);
    words.push("preflight");
    box_call(case, &words, &folders.payload()).finish_read()
}

/// The line after a passed preflight's boot line, and the one after that.
fn after_boot<'o>(printed: &[&'o str]) -> (Option<&'o str>, Option<&'o str>) {
    let boot = printed
        .iter()
        .position(|line| line.starts_with("gate: remote boot "))
        .expect("a passed preflight says its boot line");
    (printed.get(boot + 1).copied(), printed.get(boot + 2).copied())
}

/// The `--test-box-space` value of `free` bytes free of [`SPACE_TOTAL`].
fn space_of(free: u64) -> String {
    format!("{free}:{SPACE_TOTAL}")
}

#[test]
fn preflight_over_the_low_mark_says_the_free_line_and_starts_no_prune() {
    let case = Case::new("preflight_over_the_low_mark_says_the_free_line_and_starts_no_prune");
    let folders = Folders::new(&case);
    let record = case.folder().join("prune-start.record");
    let (space, start) = (space_of(300 << 30), format!("record:{}", shown(&record)));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-space", &space, "--test-box-prune-start", &start]);

    let printed = passed(&outcome);
    let (free, next) = after_boot(&printed);
    assert_eq!(
        free,
        Some(format!("gate: remote free {} {SPACE_TOTAL}", 300u64 << 30).as_str()),
        "{outcome:?}"
    );
    assert!(next.is_none_or(|line| !line.starts_with("gate: remote prune")), "{outcome:?}");
    assert!(!record.exists(), "nothing is started over the low mark");
    assert!(!case.folder().join("remote").join("prune-started").exists(), "no stamp is written");
}

/// The committed memory lines a preflight said.
fn commit_lines<'o>(printed: &[&'o str]) -> Vec<&'o str> {
    printed
        .iter()
        .copied()
        .filter(|line| line.starts_with("gate: remote committed memory "))
        .collect()
}

#[test]
fn preflight_says_a_given_commit_line_right_before_the_box_slots_line() {
    let case = Case::new("preflight_says_a_given_commit_line_right_before_the_box_slots_line");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));
    fs::write(case.folder().join("remote").join("slots.json"), json!({ "v": 1, "slots": 2 }).to_string()).expect("the count file can be written");

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "12345:67890"]);

    let printed = passed(&outcome);
    assert_eq!(commit_lines(&printed), ["gate: remote committed memory 12345 67890"], "{outcome:?}");
    assert!(
        matches!(printed.as_slice(), [.., commit, slots] if *commit == "gate: remote committed memory 12345 67890" && slots.starts_with(BOX_SLOTS_LINE)),
        "{outcome:?}"
    );
}

#[test]
fn preflight_says_a_given_commit_line_last_under_a_root_without_slots() {
    let case = Case::new("preflight_says_a_given_commit_line_last_under_a_root_without_slots");
    let folders = Folders::new(&case);

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "12345:67890"]);

    let printed = passed(&outcome);
    assert_eq!(commit_lines(&printed), ["gate: remote committed memory 12345 67890"], "{outcome:?}");
    assert_eq!(printed.last(), Some(&"gate: remote committed memory 12345 67890"), "{outcome:?}");
}

#[test]
fn preflight_with_an_unreadable_commit_charge_says_no_commit_line_and_passes() {
    let case = Case::new("preflight_with_an_unreadable_commit_charge_says_no_commit_line_and_passes");
    let folders = Folders::new(&case);

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "unreadable"]);

    let printed = passed(&outcome);
    assert_eq!(commit_lines(&printed), Vec::<&str>::new(), "{outcome:?}");
}

#[test]
fn preflight_says_the_system_s_real_commit_charge_within_its_limit() {
    let case = Case::new("preflight_says_the_system_s_real_commit_charge_within_its_limit");
    let folders = Folders::new(&case);

    let outcome = preflight_seamed(&case, &folders, &["--test-box-commit", "real"]);

    let printed = passed(&outcome);
    let lines = commit_lines(&printed);
    assert_eq!(lines.len(), 1, "{outcome:?}");
    let (used, limit) = lines[0]
        .strip_prefix("gate: remote committed memory ")
        .and_then(|counts| counts.split_once(' '))
        .and_then(|(used, limit)| Some((used.parse::<u64>().ok()?, limit.parse::<u64>().ok()?)))
        .expect("two counts of bytes");
    assert!(used > 0 && limit >= used, "{used} of {limit}");
}

#[test]
fn preflight_under_the_low_mark_starts_the_prune_once_and_a_fresh_stamp_starts_none() {
    let case = Case::new("preflight_under_the_low_mark_starts_the_prune_once");
    let folders = Folders::new(&case);
    let record = case.folder().join("prune-start.record");
    let (space, start) = (space_of(50 << 30), format!("record:{}", shown(&record)));
    let seams = ["--test-box-space", space.as_str(), "--test-box-prune-start", start.as_str()];

    let first = preflight_seamed(&case, &folders, &seams);

    let printed = passed(&first);
    assert_eq!(
        after_boot(&printed),
        (
            Some(format!("gate: remote free {} {SPACE_TOTAL}", 50u64 << 30).as_str()),
            Some("gate: remote prune started")
        ),
        "{first:?}"
    );
    assert!(case.folder().join("remote").join("prune-started").is_file(), "the stamp is written");
    assert_eq!(fs::read_to_string(&record).expect("the start is recorded"), "start\n");

    let second = preflight_seamed(&case, &folders, &seams);

    let printed = passed(&second);
    let ago = Regex::new(r"^gate: remote prune started \d+ s ago$").expect("the pattern compiles");
    assert!(after_boot(&printed).1.is_some_and(|line| ago.is_match(line)), "{second:?}");
    assert_eq!(
        fs::read_to_string(&record).expect("the start is recorded"),
        "start\n",
        "a fresh stamp starts none"
    );
}

#[test]
fn a_failed_prune_start_removes_the_stamp_and_says_not_started() {
    let case = Case::new("a_failed_prune_start_removes_the_stamp_and_says_not_started");
    let folders = Folders::new(&case);
    let space = space_of(50 << 30);

    let outcome = preflight_seamed(
        &case,
        &folders,
        &["--test-box-space", &space, "--test-box-prune-start", "fail:the scheduler is away"],
    );

    let printed = passed(&outcome);
    assert_eq!(
        after_boot(&printed).1,
        Some("gate: remote prune not started: the scheduler is away"),
        "{outcome:?}"
    );
    assert!(!case.folder().join("remote").join("prune-started").exists(), "the stamp is removed");
}

#[test]
fn an_unreadable_free_space_says_neither_line_and_starts_nothing() {
    let case = Case::new("an_unreadable_free_space_says_neither_line_and_starts_nothing");
    let folders = Folders::new(&case);
    let record = case.folder().join("prune-start.record");
    let start = format!("record:{}", shown(&record));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-space", "unreadable", "--test-box-prune-start", &start]);

    let printed = passed(&outcome);
    assert!(
        !printed
            .iter()
            .any(|line| line.starts_with("gate: remote free ") || line.starts_with("gate: remote prune")),
        "{outcome:?}"
    );
    assert!(!record.exists(), "nothing is started");
}

#[test]
fn a_real_free_space_read_says_the_volume_s_free_line() {
    let case = Case::new("a_real_free_space_read_says_the_volume_s_free_line");
    let folders = Folders::new(&case);
    let start = format!("record:{}", shown(&case.folder().join("prune-start.record")));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-space", "real", "--test-box-prune-start", &start]);

    let printed = passed(&outcome);
    let (free, total) = after_boot(&printed)
        .0
        .and_then(|line| line.strip_prefix("gate: remote free "))
        .and_then(|counts| counts.split_once(' '))
        .and_then(|(free, total)| Some((free.parse::<u64>().ok()?, total.parse::<u64>().ok()?)))
        .expect("the line after the boot line is the free line");
    assert!(total > 0 && free <= total, "{free} of {total}");
}

/// The created line shows the bare repository's path escaped, as the Unix box says it, so a bidi mark in the folder
/// holding it can neither reorder the line nor reach the PC raw.
#[test]
fn preflight_says_a_bare_holding_a_bidi_mark_escaped() {
    let case = Case::new("preflight_says_a_bare_holding_a_bidi_mark_escaped");
    let remote = case.folder().join("re\u{202e}mote");
    let text = |path: PathBuf| path.to_str().expect("the case folder is Unicode").to_owned();
    let folders = Folders {
        bare: text(remote.join("k.git")),
        work: text(remote.join("work").join("k")),
    };

    let outcome = preflight_with_git_bin(&case, &folders.payload(), &case.folder().join("fake-git").join("bin"));

    let printed = passed(&outcome);
    assert_eq!(
        printed[0],
        format!("gate: remote created {}", folders.bare.replace('\u{202e}', r"\u{202e}")),
        "{outcome:?}"
    );
    assert!(!outcome.stdout.contains('\u{202e}'), "no mark of the path reaches the line: {outcome:?}");
    assert!(Path::new(&folders.bare).is_dir(), "the bare repository is made where the payload says");
}

#[test]
fn preflight_of_a_trusted_git_bin_says_no_path_line() {
    let case = Case::new("preflight_git_bin_trusted");
    let folders = Folders::new(&case);

    let outcome = preflight_with_git_bin(&case, &folders.payload(), &case.folder().join("fake-git").join("bin"));

    passed(&outcome);
    assert!(
        !outcome.stdout.contains("gate: remote path:") && !outcome.stderr.contains("gate: remote path:"),
        "a trusted Git bin says nothing of the PATH: {outcome:?}"
    );
}

/// A run of one repo readies its tree again when the alternates file names another bare's objects or is empty.
#[test]
fn box_run_rewrites_alternates_with_other_content_and_an_empty_one() {
    let case = Case::new("run_rewrites_alternates");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let alternates = Path::new(field(&payload, "Work")).join(r".git\objects\info\alternates");
    let written = format!("{}/objects\n", field(&payload, "Bare").replace('\\', "/"));

    fs::write(&alternates, "C:/other/objects\n").expect("the alternates file can be written");
    let other = run_box(&case, &renamed(&payload, 1));
    assert_eq!(other.code, Some(0), "{other:?}");
    assert_eq!(
        fs::read_to_string(&alternates).expect("the alternates file can be read"),
        written,
        "other content names the tree's own bare again"
    );

    fs::write(&alternates, "").expect("the alternates file can be emptied");
    let empty = run_box(&case, &renamed(&payload, 2));
    assert_eq!(empty.code, Some(0), "{empty:?}");
    assert_eq!(
        fs::read_to_string(&alternates).expect("the alternates file can be read"),
        written,
        "an empty file is written again"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A run whose git step on a `.git` folder holding only an empty `HEAD` fails exits with the status its failure line
/// names.
#[test]
fn box_run_a_failing_git_step_exits_with_its_status() {
    let case = Case::new("run_a_failing_git_step");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let git_folder = Path::new(field(&payload, "Work")).join(".git");
    fs::create_dir_all(&git_folder).expect("an empty .git folder can be made");
    fs::write(git_folder.join("HEAD"), "").expect("an empty HEAD can be written");
    let shape = Regex::new(r"(?m)^gate: remote git [a-z .-]+ failed \(status (-?\d+)\)$").expect("the pattern compiles");

    let outcome = run_box(&case, &payload);

    let captures = shape.captures(&outcome.stderr).expect("a git step's failure line");
    let status: i32 = captures[1].parse().expect("the status is a number");
    assert_ne!(status, 0, "{outcome:?}");
    assert_eq!(outcome.code, Some(status), "the run exits with the status it printed: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn preflight_without_git_says_the_step_could_not_start() {
    let case = Case::new("preflight_without_git");
    let folders = Folders::new(&case);
    let empty = case.folder().join("empty");
    fs::create_dir_all(&empty).expect("the empty folder can be made");

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&empty.into_os_string()));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    let line = outcome.stderr.trim_end();
    let message = line
        .strip_prefix("gate: remote git init --bare failed: ")
        .expect("the start failure names the step");
    assert!(!message.is_empty() && !message.contains("(status"), "{outcome:?}");
}

#[test]
fn preflight_cannot_create_the_folder_above_work() {
    let case = Case::new("preflight_cannot_create_the_folder_above_work");
    let folders = Folders::new(&case);
    let above = case.folder().join("remote").join("work");
    fs::create_dir_all(case.folder().join("remote")).expect("the work root can be made");
    fs::write(&above, "a file where the folder goes").expect("the blocking file can be written");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome
            .stderr
            .starts_with(&format!("gate: remote could not create the folder {}: ", above.display())),
        "{outcome:?}"
    );
}

/// What the preflight says on stderr refusing the work root because of `why`.
fn root_unsafe(why: &str) -> String {
    format!(
        "gate: the builder's work root is not locked down: {why}; run the installer's \"Gate work root\" step \
         (install-toolchains.ps1 -Only \"Gate work root\")\n"
    )
}

/// Runs icacls on `path` with `args`, which must succeed.
fn icacls(path: &Path, args: &[&str]) {
    let output = Command::new("icacls")
        .arg(path)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("icacls starts");
    assert!(output.status.success(), "icacls {} {args:?}: {output:?}", path.display());
}

/// The DACL and label of the folder `path`, read through a handle, in their string form less the automatic-inheritance
/// flags.
fn folder_security(path: &Path) -> String {
    let opened = fs::File::options()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .expect("the folder can be opened");
    gate_win32::without_auto_inherit(&gate_win32::security_text(&opened).expect("its security can be read"))
}

/// A preflight of [`box_payload`]'s layout for the key `k`, whose work root is `{case}\remote`.
fn root_preflight(case: &Case) -> Outcome {
    gate_box(case, "preflight", &payload(&box_payload(case, "k", &["unused"])), None)
}

/// The NULL SID, which has no members, stands for another account: a grant to it lets no one in.
#[test]
fn preflight_refuses_a_work_root_another_account_may_write_in() {
    let case = Case::new("preflight_refuses_a_work_root_another_account_may_write_in");
    let root = case.folder().join("remote");
    fs::create_dir_all(&root).expect("the work root can be made");
    icacls(&case.folder(), &["/grant", "*S-1-0-0:(OI)(CI)M", "/q"]);

    let outcome = root_preflight(&case);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("gate: remote version {}\n", build_version(&case)));
    assert_eq!(outcome.stderr, root_unsafe(&format!("{} lets S-1-0-0 add files to it", root.display())));
    assert!(!root.join("work").exists(), "no work folder is made: {outcome:?}");
    assert!(!root.join("k.git").exists(), "no bare repository is made: {outcome:?}");
}

#[test]
fn preflight_passes_a_work_root_locked_as_the_installer_locks_it() {
    let case = Case::new("preflight_passes_a_work_root_locked_as_the_installer_locks_it");
    let root = case.folder().join("remote");
    fs::create_dir_all(&root).expect("the work root can be made");
    let user = gate_win32::current_user_sid().expect("this user's SID can be read");
    let grant = format!("*{user}:(OI)(CI)F");
    icacls(
        &root,
        &[
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            &grant,
            "/q",
        ],
    );

    passed(&root_preflight(&case));
    assert!(root.join("k.git").is_dir(), "the bare repository is made in the root");
}

#[test]
fn preflight_creates_a_missing_work_root_locked() {
    let case = Case::new("preflight_creates_a_missing_work_root_locked");
    let root = case.folder().join("remote");
    let user = gate_win32::current_user_sid().expect("this user's SID can be read");

    passed(&root_preflight(&case));

    assert_eq!(folder_security(&root), format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{user})"));
}

#[test]
fn preflight_refuses_a_work_root_that_is_a_junction() {
    let case = Case::new("preflight_refuses_a_work_root_that_is_a_junction");
    let root = case.folder().join("remote");
    let elsewhere = case.folder().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("the junction's target can be made");
    junction(&root, &elsewhere);

    let outcome = root_preflight(&case);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("gate: remote version {}\n", build_version(&case)));
    assert_eq!(outcome.stderr, root_unsafe(&format!("{} is a reparse point", root.display())));
    assert_eq!(names(&elsewhere), Vec::<String>::new(), "nothing is made through the junction");
}

/// `(DC)`, delete child, on the root's parent lets the NULL SID remove the root whatever the root's own DACL says.
#[test]
fn preflight_refuses_a_folder_above_the_work_root_another_account_may_delete_in() {
    let case = Case::new("preflight_refuses_a_folder_above_the_work_root_another_account_may_delete_in");
    icacls(&case.folder(), &["/grant", "*S-1-0-0:(DC)", "/q"]);
    // The walk is stopped above the case folder, so the case folder, the root's parent, is judged.
    let above = case.folder().parent().expect("the case folder has a parent").to_owned();
    let request = payload(&box_payload(&case, "k", &["unused"]));

    let outcome = box_call_stopped_at(&case, &above, &["box", "preflight"], &request).finish_read();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("gate: remote version {}\n", build_version(&case)));
    assert_eq!(
        outcome.stderr,
        root_unsafe(&format!("{} lets S-1-0-0 delete what it holds", case.folder().display()))
    );
    assert!(!case.folder().join("remote").exists(), "no work root is made: {outcome:?}");
}

/// Locks the work root `root` as the installer does: its inheritance cut, SYSTEM, Administrators and this user given
/// full control.
fn lock_as_the_installer(root: &Path) {
    let user = gate_win32::current_user_sid().expect("this user's SID can be read");
    let grant = format!("*{user}:(OI)(CI)F");
    icacls(
        root,
        &[
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            &grant,
            "/q",
        ],
    );
}

/// Another process holding a locked root open with delete access keeps the preflight from holding it; that says the
/// root is busy, not unsafe, and names no installer step.
#[test]
fn preflight_says_a_work_root_open_elsewhere_with_delete_access_is_busy() {
    let case = Case::new("preflight_says_a_work_root_open_elsewhere_with_delete_access_is_busy");
    let root = case.folder().join("remote");
    fs::create_dir_all(&root).expect("the work root can be made");
    lock_as_the_installer(&root);
    let other = fs::File::options()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&root)
        .expect("the root can be opened with delete access");

    let outcome = root_preflight(&case);

    drop(other);
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("gate: remote version {}\n", build_version(&case)));
    assert_eq!(
        outcome.stderr,
        format!(
            "gate: the builder's work root is busy: {} is open in another process; retry when it is closed\n",
            root.display()
        )
    );
    assert!(!root.join("work").exists(), "no work folder is made: {outcome:?}");
}

/// A root another account may delete is refused as unsafe even while another process holds it open with delete
/// access: the handle that keeps the preflight from holding the root does not hide its security.
#[test]
fn preflight_refuses_an_unsafe_work_root_open_elsewhere_as_unsafe_not_busy() {
    let case = Case::new("preflight_refuses_an_unsafe_work_root_open_elsewhere_as_unsafe_not_busy");
    let root = case.folder().join("remote");
    fs::create_dir_all(&root).expect("the work root can be made");
    lock_as_the_installer(&root);
    icacls(&root, &["/grant", "*S-1-0-0:(DE)", "/q"]);
    let other = fs::File::options()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&root)
        .expect("the root can be opened with delete access");

    let outcome = root_preflight(&case);

    drop(other);
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("gate: remote version {}\n", build_version(&case)));
    assert_eq!(outcome.stderr, root_unsafe(&format!("{} lets S-1-0-0 delete it", root.display())));
    assert!(!root.join("work").exists(), "no work folder is made: {outcome:?}");
}

/// Only the root above `Work` is judged, so a single repository's `Bare` elsewhere would be made in a folder nobody
/// judged.
#[test]
fn preflight_refuses_a_bare_repository_outside_the_work_root() {
    let case = Case::new("preflight_refuses_a_bare_repository_outside_the_work_root");
    let remote = case.folder().join("remote");
    let work = shown(&remote.join("work").join("k"));
    let bare = shown(&case.folder().join("elsewhere").join("k.git"));
    let request = payload(&json!({"Key": "k", "Bare": bare, "Work": work, "Lock": format!("{work}.lock"), "Job": "unused"}));

    let outcome = gate_box(&case, "preflight", &request, None);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        format!("gate: box payload Bare must be <root>\\<name>.git to lock its root down: {bare}\n")
    );
    assert_eq!(case.folder_entries(), Vec::<String>::new(), "nothing is made");
}

#[test]
fn preflight_refuses_a_work_folder_outside_a_work_root_layout() {
    let case = Case::new("preflight_refuses_a_work_folder_outside_a_work_root_layout");
    let remote = case.folder().join("remote");
    let work = shown(&remote.join("k"));
    let request = payload(&json!({"Key": "k", "Bare": shown(&remote.join("k.git")), "Work": work, "Lock": format!("{work}.lock"), "Job": "unused"}));

    let outcome = gate_box(&case, "preflight", &request, None);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        format!("gate: box payload Work must be <root>\\work\\<key> to lock its root down: {work}\n")
    );
    assert_eq!(case.folder_entries(), Vec::<String>::new(), "nothing is made");
}

#[test]
fn preflight_says_why_a_failing_dotnet_gives_no_sdks_line() {
    let case = Case::new("preflight_failing_dotnet");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(stub.join("dotnet.cmd"), "@exit /b 3\r\n").expect("the dotnet stub can be written");

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stdout.contains("gate: remote sdks"), "{outcome:?}");
    assert!(
        lines(&outcome.stdout).last().is_some_and(|line| line.starts_with("gate: remote boot ")),
        "{outcome:?}"
    );
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: remote could not read the SDK list: dotnet --list-sdks exited with status 3"),
        "{outcome:?}"
    );
}

#[test]
fn preflight_refuses_a_path_not_absolute_on_a_drive() {
    let case = Case::new("preflight_refuses_a_path_not_absolute_on_a_drive");
    let folders = Folders::new(&case);
    let newline = format!("{}\nx", folders.bare);
    let refused = [
        ("Bare", "-bare", folders.work.as_str()),
        ("Bare", newline.as_str(), folders.work.as_str()),
        ("Work", folders.bare.as_str(), r"remote\k"),
    ];
    for (key, bare, work) in refused {
        let value = if key == "Bare" { bare } else { work };

        let outcome = gate_box(&case, "preflight", &payload(&json!({"Bare": bare, "Work": work})), None);

        assert_eq!(outcome.code, Some(2), "{outcome:?}");
        assert_eq!(outcome.stdout, "", "{key} {value:?}");
        assert_eq!(
            outcome.stderr,
            format!("gate: box payload {key} is not an absolute path on a drive: {value:?}\n")
        );
        assert_eq!(case.folder_entries(), Vec::<String>::new(), "nothing is made for {key} {value:?}");
    }
}

#[test]
fn preflight_twice_creates_nothing_the_second_time() {
    let case = Case::new("preflight_twice_creates_nothing_the_second_time");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    let printed = passed(&outcome);
    assert!(!printed.iter().any(|line| line.starts_with("gate: remote created")), "{outcome:?}");
    assert_eq!(printed[0], format!("gate: remote version {}", build_version(&case)));
    assert_eq!(printed[1], "gate: remote warm none", "{outcome:?}");
    assert_eq!(printed[2], "gate: remote new work tree", "{outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "still no work folder: {outcome:?}");
    assert!(!Path::new(&format!("{}.lock", folders.work)).exists(), "still no work lock: {outcome:?}");
}

/// A folder only a preflight has seen is not made warm: a second preflight with no run between, as after a client
/// that fell back before its run call, still says the tree is new.
#[test]
fn a_second_preflight_with_no_run_between_still_says_new_work_tree() {
    let case = Case::new("preflight_new_until_a_run");
    let folders = Folders::new(&case);
    let new_tree = |printed: &[&str]| printed.iter().filter(|line| **line == "gate: remote new work tree").count();

    let first = gate_box(&case, "preflight", &folders.payload(), None);
    let second = gate_box(&case, "preflight", &folders.payload(), None);

    for outcome in [&first, &second] {
        assert_eq!(new_tree(&passed(outcome)), 1, "said once: {outcome:?}");
        assert!(said_cold(outcome), "right after the warm line: {outcome:?}");
    }
}

/// The `receive.autogc` the bare repository `bare` itself holds; the case fails when it holds none.
fn own_auto_gc(bare: &str) -> String {
    git(&[&format!("--git-dir={bare}"), "config", "--local", "--get-all", "receive.autogc"])
}

#[test]
fn preflight_turns_auto_gc_off_in_a_new_bare() {
    let case = Case::new("preflight_autogc_new");
    let folders = Folders::new(&case);

    passed(&gate_box(&case, "preflight", &folders.payload(), None));

    assert_eq!(own_auto_gc(&folders.bare), "false");
}

#[test]
fn preflight_turns_auto_gc_off_in_an_existing_bare() {
    let case = Case::new("preflight_autogc_existing");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));
    let git_dir = format!("--git-dir={}", folders.bare);
    for before in ["unset", "true", "no number or word git reads"] {
        if before == "unset" {
            git(&[&git_dir, "config", "--unset-all", "receive.autogc"]);
        } else {
            git(&[&git_dir, "config", "receive.autogc", before]);
        }

        let outcome = gate_box(&case, "preflight", &folders.payload(), None);

        let printed = passed(&outcome);
        assert!(
            printed[0].starts_with("gate: remote version "),
            "{before}: nothing is created: {outcome:?}"
        );
        assert_eq!(own_auto_gc(&folders.bare), "false", "{before}: {outcome:?}");
    }
}

#[test]
fn a_second_preflight_leaves_the_bare_s_config_unwritten() {
    let case = Case::new("preflight_autogc_unwritten");
    let folders = Folders::new(&case);
    passed(&gate_box(&case, "preflight", &folders.payload(), None));
    assert_eq!(own_auto_gc(&folders.bare), "false", "the first preflight set it");
    let config = Path::new(&folders.bare).join("config");
    let read = || {
        let written = fs::metadata(&config).and_then(|metadata| metadata.modified());
        (
            fs::read(&config).expect("the bare's config can be read"),
            written.expect("the config's last write can be read"),
        )
    };
    let before = read();

    passed(&gate_box(&case, "preflight", &folders.payload(), None));

    assert_eq!(read(), before);
}

/// A `config.lock` an ended git left in a whole bare repository keeps its config from being written: the preflight says
/// so on one line and passes, and the lock stays.
#[test]
fn a_preflight_beside_a_config_lock_in_the_bare_says_one_line_and_passes() {
    let case = Case::new("preflight_autogc_locked");
    let folders = Folders::new(&case);
    git(&["init", "--bare", "-q", &folders.bare]);
    let lock = Path::new(&folders.bare).join("config.lock");
    fs::write(&lock, "").expect("a git's lock can be left");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().filter(|line| line.starts_with("gate: ")).collect();
    assert_eq!(said.len(), 1, "one line: {outcome:?}");
    let why = said[0].strip_prefix("gate: remote bare k: cannot turn off git's own clean-up: ");
    assert!(why.is_some_and(|why| why.contains("could not lock config file")), "{outcome:?}");
    assert!(outcome.stdout.contains("gate: remote version "), "the preflight goes on: {outcome:?}");
    assert!(lock.is_file(), "the lock is left: {outcome:?}");
}

/// The folder `remote\work` of `folders`, where the key's lock `k.lock` lies, made.
fn made_work_root(folders: &Folders) -> PathBuf {
    let work_root = Path::new(&folders.work).parent().expect("a work folder has a folder").to_path_buf();
    fs::create_dir_all(&work_root).expect("the work root can be made");
    work_root
}

/// A preflight beside a work lock another process holds (a run, a prune) is the same as when the lock is free: it
/// writes nothing in the work folder, opens no lock and still says the tree is new, so the client raises the ceiling
/// of a cold run. The run after it is refused busy.
#[test]
fn a_preflight_whose_work_lock_is_held_writes_nothing_in_the_work_folder_and_says_it_is_new() {
    let case = Case::new("preflight_work_lock_held");
    let folders = Folders::new(&case);
    let held = hold_lock(&made_work_root(&folders), "k.lock");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    drop(held);
    let printed = passed(&outcome);
    assert!(printed.contains(&"gate: remote new work tree"), "{outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "nothing is made in the work folder: {outcome:?}");
    assert!(
        Path::new(&folders.bare).join("HEAD").is_file(),
        "the bare repository is still made: {outcome:?}"
    );
}

/// A folder where the key's lock goes means nothing to a preflight, which never opens the lock: it passes with no
/// line about the lock and makes nothing in the work folder. The run after it says why it cannot open the lock.
#[test]
fn a_preflight_whose_work_lock_is_a_folder_says_nothing_and_writes_nothing() {
    let case = Case::new("preflight_work_lock_folder");
    let folders = Folders::new(&case);
    fs::create_dir_all(made_work_root(&folders).join("k.lock")).expect("a folder can be made where the lock goes");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    passed(&outcome);
    assert!(!outcome.stderr.contains("lock"), "no line about the lock: {outcome:?}");
    assert!(!Path::new(&folders.work).exists(), "nothing is made in the work folder: {outcome:?}");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let ran = run_box(&case, &payload);

    assert_eq!(ran.code, Some(1), "the run fails on the folder at the lock: {ran:?}");
    assert!(
        ran.stderr.contains("gate: remote could not open the work folder lock"),
        "the run says why: {ran:?}"
    );
}

/// The preflight's lines of `outcome`, a passed one, and whether it says the work folder is cold: the new work tree
/// line right after the warm line.
fn said_cold(outcome: &Outcome) -> bool {
    let printed = passed(outcome);
    let warm = printed.iter().position(|line| line.starts_with("gate: remote warm "));
    warm.and_then(|at| printed.get(at + 1)).copied() == Some("gate: remote new work tree")
}

#[test]
fn a_preflight_reports_a_work_folder_an_interrupted_command_left_as_cold() {
    let case = Case::new("preflight_interrupted_cold");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let warm = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(!said_cold(&warm), "a folder a clean run left is warm: {warm:?}");
    fs::write(command_record(&payload), "").expect("the record can be written");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "{cold:?}");
    assert!(command_record(&payload).exists(), "the preflight never clears: {cold:?}");
}

#[test]
fn a_preflight_reports_a_pair_s_first_run_as_cold() {
    let case = Case::new("preflight_pair_first_cold");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    let first = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(said_cold(&first), "a pair's work folder with no layout record yet: {first:?}");
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");

    let after = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(!said_cold(&after), "the run recorded the pair's layout: {after:?}");
}

#[test]
fn a_pair_whose_layout_record_names_another_layout_gets_the_cold_raise() {
    let case = Case::new("preflight_pair_relaid_cold");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let record = format!("{}.layout", field(&payload, "Work"));

    for other in ["pair other lib", "changing"] {
        fs::write(&record, other).expect("the layout record can be written");
        let cold = gate_box(&case, "preflight", &self::payload(&payload), None);
        assert!(said_cold(&cold), "a record of {other:?} has the run clear the whole folder: {cold:?}");
    }
}

#[test]
fn a_folder_at_the_command_record_s_name_gets_the_cold_raise() {
    let case = Case::new("preflight_record_folder_cold");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fs::create_dir(command_record(&payload)).expect("a folder can stand in for the record");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "a folder at the record's name has the run clear: {cold:?}");
}

#[test]
fn a_preflight_after_a_run_started_in_the_folder_says_it_is_warm() {
    let case = Case::new("preflight_after_a_run_warm");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let before = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(said_cold(&before), "no command has started in the folder yet: {before:?}");

    let ran = run_box(&case, &payload);

    assert_eq!(ran.code, Some(0), "{ran:?}");
    let text = fs::read_to_string(ran_record(&payload)).expect("the run wrote the ran record");
    assert!(text.parse::<Timestamp>().is_ok(), "the record holds the start's UTC time: {text:?}");
    let after = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(!said_cold(&after), "a command started in the folder: {after:?}");
}

#[test]
fn a_warm_up_leaves_the_folder_ran() {
    let case = Case::new("warm_up_leaves_ran");
    let mut payload = box_payload(&case, "k", &[]);
    payload.as_object_mut().expect("the payload is an object").remove("Command");
    payload["WarmCommands"] = json!([[FAKE_TOOL, "out", "warm"]]);
    payload["WarmHash"] = json!("5f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0");
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let warmed = run_box(&case, &payload);

    assert_eq!(warmed.code, Some(0), "{warmed:?}");
    assert!(ran_record(&payload).is_file(), "the warm-up's command wrote the ran record: {warmed:?}");
    let after = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(!said_cold(&after), "the run after a warm-up is not raised: {after:?}");
}

#[test]
fn a_single_payload_against_a_pair_recorded_folder_gets_the_cold_raise() {
    let case = Case::new("preflight_single_on_pair_cold");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    fs::write(format!("{}.layout", field(&payload, "Work")), "pair app lib").expect("the layout record can be written");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "a run of one repo clears a pair's folder: {cold:?}");
}

#[test]
fn a_remade_tree_with_a_stale_ran_record_says_new_until_a_run_starts() {
    let case = Case::new("remade_tree_stale_ran");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let ran = ran_record(&payload);
    let stale = "2026-01-01T00:00:00.0000000Z";
    fs::write(&ran, stale).expect("the ran record can be written");
    fs::remove_dir_all(Path::new(field(&payload, "Work")).join(".git")).expect("the tree's .git can be removed");

    let first = gate_box(&case, "preflight", &self::payload(&payload), None);
    let second = gate_box(&case, "preflight", &self::payload(&payload), None);

    for outcome in [&first, &second] {
        assert!(said_cold(outcome), "no command has started in the remade tree: {outcome:?}");
    }
    assert_eq!(fs::read_to_string(&ran).expect("the preflight leaves the record"), stale);
    let again = run_box(&case, &renamed(&payload, 1));
    assert_eq!(again.code, Some(0), "the run makes the tree again: {again:?}");
    let text = fs::read_to_string(&ran).expect("the run's command wrote the record again");
    assert!(
        text != stale && text.parse::<Timestamp>().is_ok(),
        "a fresh record for the remade tree: {text:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_folder_at_the_ran_record_s_name_reads_as_new() {
    let case = Case::new("ran_record_folder_new");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    fs::create_dir(ran_record(&payload)).expect("a folder can stand in for the record");

    let cold = gate_box(&case, "preflight", &self::payload(&payload), None);

    assert!(said_cold(&cold), "only a plain file counts as ran: {cold:?}");
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "the folder refuses no run: {ran:?}");
    fs::write(format!("{}.layout", field(&payload, "Work")), "changing").expect("the layout record can be written");
    let relaid = run_box(&case, &renamed(&payload, 1));
    assert_eq!(relaid.code, Some(0), "nor a run that clears the work folder: {relaid:?}");
    assert!(
        ran_record(&payload).is_file(),
        "the clear removed the folder and the command wrote the record: {relaid:?}"
    );
}

#[test]
fn a_relaid_folder_loses_its_ran_record() {
    let case = Case::new("relaid_loses_ran");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran_record(&payload).is_file(), "{ran:?}");
    fs::write(format!("{}.layout", field(&payload, "Work")), "changing").expect("the layout record can be written");
    // A command that never starts, so nothing writes the record again after the clear.
    let mut unstarted = renamed(&payload, 1);
    unstarted["Command"] = json!(["gate-suite-no-such-program"]);

    let relaid = run_box(&case, &unstarted);

    assert_eq!(relaid.code, Some(127), "{relaid:?}");
    assert!(!ran_record(&payload).exists(), "the clear removed the ran record: {relaid:?}");
    let after = gate_box(&case, "preflight", &self::payload(&payload), None);
    assert!(said_cold(&after), "no command has started in the cleared folder: {after:?}");
}

/// A run of one repo readies its tree again when `origin` is missing, adding it again for the tree's own bare.
#[test]
fn box_run_repairs_a_missing_origin() {
    let case = Case::new("run_repairs_missing_origin");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let work = field(&payload, "Work");
    git(&["-C", work, "remote", "remove", "origin"]);

    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(
        git(&["-C", work, "config", "--get", "remote.origin.url"]),
        field(&payload, "Bare"),
        "the run added the tree's origin again"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn preflight_sdks_line_from_dotnet() {
    let case = Case::new("preflight_sdks_line_from_dotnet");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("dotnet.cmd"),
        "@echo off\r\necho 8.0.404 [C:\\Program Files\\dotnet\\sdk]\r\necho 9.0.100 [C:\\Program Files\\dotnet\\sdk]\r\n",
    )
    .expect("the dotnet stub can be written");

    let mut command = box_call(
        &case,
        &[
            "box",
            "--test-dotnet-limit-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &folders.payload(),
    );
    command.env("PATH", path_with_git(&[stub]));
    let outcome = command.finish_read();

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks 8.0.404,9.0.100"), "{outcome:?}");
}

#[test]
fn preflight_sdks_none_without_dotnet() {
    let case = Case::new("preflight_sdks_none_without_dotnet");
    let folders = Folders::new(&case);

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[])));

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks none"), "{outcome:?}");
}

/// The builder's `dotnet --list-sdks` that never answers is ended with its job at the bound `--test-dotnet-limit-ms`
/// sets: the preflight says why it has no SDK list and still passes, and nothing the stub started is left running. Only
/// the bound ends the call, so no load changes what the preflight says.
#[test]
fn preflight_a_dotnet_that_does_not_answer_is_an_unreadable_sdk_list() {
    let case = Case::new("preflight_dotnet_hangs");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    let go = Go(case.folder().join("dotnet-go"));
    let held = case.folder().join("dotnet-held");
    let hang = format!(
        "@echo off\r\n\"{FAKE_TOOL}\" wait \"{}\" >\"{}\"\r\n",
        go.path().display(),
        held.display()
    );
    fs::write(stub.join("dotnet.cmd"), hang).expect("the dotnet stub can be written");
    let mut command = box_call(&case, &["box", "--test-dotnet-limit-ms", "1000", "preflight"], &folders.payload());
    command.env("PATH", path_with_git(&[stub]));

    let outcome = command.finish_read();

    // A stub that started holds its output file open until its job's kill ends it; one the kill came first never made it.
    if held.exists() {
        wait_until_closed(&held);
    }
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stdout.contains("gate: remote sdks"), "{outcome:?}");
    let unreadable = "gate: remote could not read the SDK list: dotnet --list-sdks did not answer in 1 s";
    assert!(outcome.stderr.lines().any(|line| line == unreadable), "{unreadable}: {outcome:?}");
}

/// How long a box's tail after its client went or its step parked may take to end: the suite's [`HANG_GUARD`], so a
/// loaded run's tail stays inside it and a box that never ends still fails its case. A hang guard only, as the bound and
/// the probe each end the step within a second or two of their own.
const PARKED_GIT_GUARD: Duration = HANG_GUARD;

/// The bound `--test-box-git-limit` gives a parked step a case arms by a file (`--test-box-git-armed-by`): the pid file
/// the stub's child writes, or the mark the box makes once it has seen its client gone (`--test-box-gone-reached`). The
/// clock starts only once that file exists, so the step's start has no deadline to beat whatever the machine's load, and
/// the bound then ends the step.
const ARMED_LIMIT_MS: u64 = 2_000;
/// The bound [`box_call`] and the helpers built on it give the box's long git steps, in milliseconds: 300 s, below the
/// suite's 600 s [`HANG_GUARD`], so a hung git step is ended and said by the box before the suite gives up on it.
const SUITE_GIT_LONG_MS: &str = "300000";

/// The preflight's first git step, the bare repository's `init`, never answers: it is ended with its tree at the bound
/// `--test-box-git-limit` sets for it, armed by the pid file the stub's child writes, and the preflight fails with
/// status 1 and the bound line naming the step. Only the bound ends the step, so no load changes what the preflight
/// says.
#[test]
fn preflight_ends_a_git_step_that_does_not_answer_within_its_limit() {
    let case = Case::new("preflight_git_bound");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "init", &parked);
    let limit = format!("git init --bare:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);
    let words = [
        "box",
        "--test-box-git-limit",
        limit.as_str(),
        "--test-box-git-armed-by",
        armed.as_str(),
        "preflight",
    ];
    let mut call = box_call(&case, &words, &folders.payload());
    call.env("PATH", path_with_git(&[stub]));

    let outcome = call.start().finish_read();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = format!(
        "gate: remote git init --bare failed: git did not answer within {} s",
        ARMED_LIMIT_MS / 1000
    );
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    wait_until_gone(parked_pid_ended(&parked));
}

/// The preflight's only git step, the bare repository's `init`, is a write of the shared bare repository: a parked one
/// runs on past a gone client to its bound, which is armed by the pid file the stub's child writes, and the preflight
/// then exits 255 as a lost connection does, ending the parked tree with it.
#[test]
fn preflight_ends_a_parked_git_step_when_the_client_goes() {
    let case = Case::new("preflight_git_gone");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "init", &parked);
    let limit = format!("git init --bare:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);
    let words = [
        "box",
        "--test-box-git-limit",
        limit.as_str(),
        "--test-box-git-armed-by",
        armed.as_str(),
        "preflight",
    ];
    let mut call = box_call(&case, &words, &folders.payload());
    call.env("PATH", path_with_git(std::slice::from_ref(&stub)));
    let (running, stderr) = call.start_with_closable_stderr();
    let pid = parked_pid(&running, &stub, &parked);

    stderr.close();
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    wait_until_gone(pid);
}

/// A bare repository an `init` cut short left without its `HEAD` is initialised by the next preflight, which says it
/// created it, rather than taken as made.
#[test]
fn preflight_initialises_a_bare_repository_left_without_its_head() {
    let case = Case::new("preflight_half_made_bare");
    let folders = Folders::new(&case);
    fs::create_dir_all(Path::new(&folders.bare).join("objects")).expect("a half-made bare repository can be made");

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    let printed = passed(&outcome);
    assert!(
        Path::new(&folders.bare).join("HEAD").is_file(),
        "the bare repository has its HEAD: {outcome:?}"
    );
    let created = format!("gate: remote created {}", folders.bare);
    assert!(printed.contains(&created.as_str()), "{created}: {outcome:?}");
}

/// A run's `config --get` of an existing tree's origin that does not answer fails at its bound with its own line, and
/// is never read as a tree with no origin: no `remote add` follows it.
#[test]
fn box_run_a_config_read_at_its_bound_fails_with_its_own_line() {
    let case = Case::new("run_config_bound");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the pair out");
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "--get", &parked);
    let limit = format!("git config for app:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);
    let again = renamed(&payload, 1);
    let outcome = run_box_parked(
        &case,
        &again,
        &path_for_run(&[stub]),
        &["--test-box-git-limit", &limit, "--test-box-git-armed-by", &armed],
    );

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = "gate: remote git config failed for app: git did not answer within 2 s";
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    assert!(!outcome.stderr.contains("remote add"), "no remote add follows: {outcome:?}");
    wait_until_gone(parked_pid_ended(&parked));
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The client closes the box's stderr while a second pair run's `config --get` of a tree's origin parks: the box exits
/// 255, never reading the gone client as a tree with no origin, which a `remote add` would then fail on with its own
/// status.
#[test]
fn box_run_ends_a_parked_config_read_when_the_client_goes() {
    let case = Case::new("run_config_gone");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the pair out");
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "--get", &parked);
    let again = renamed(&payload, 1);
    let mut call = box_call(&case, &["box", "run"], &self::payload(&again));
    call.env("PATH", path_with_git(std::slice::from_ref(&stub)));
    let (running, stderr) = call.start_with_closable_stderr();
    let pid = parked_pid(&running, &stub, &parked);

    stderr.close();
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The builder's `dotnet --list-sdks` runs in the system folder, not the folder `gate box` was started in: the stub
/// writes the folder it runs in.
#[test]
fn preflight_runs_dotnet_in_the_system_folder() {
    let case = Case::new("preflight_dotnet_folder");
    let folders = Folders::new(&case);
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    let ran_in = case.folder().join("dotnet-folder");
    let body = format!("@echo off\r\n>\"{}\" echo %CD%\r\necho 8.0.404 [C:\\stub]\r\n", ran_in.display());
    fs::write(stub.join("dotnet.cmd"), body).expect("the dotnet stub can be written");

    let mut command = box_call(
        &case,
        &[
            "box",
            "--test-dotnet-limit-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &folders.payload(),
    );
    command.env("PATH", path_with_git(&[stub]));
    let outcome = command.finish_read();

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks 8.0.404"), "{outcome:?}");
    let ran_in = fs::read_to_string(&ran_in).expect("the stub wrote the folder it ran in");
    let system = gate_win32::system_directory().expect("the system folder can be read");
    let system = system.to_string_lossy();
    assert!(
        ran_in.trim_end().eq_ignore_ascii_case(system.trim_end_matches('\\')),
        "{system}: {ran_in:?}"
    );
}

/// A `dotnet.cmd` in the folder `gate box` was started in, which no `PATH` folder names, is not run for the SDK list:
/// the preflight says it has none, and the stub leaves no mark.
#[test]
fn preflight_does_not_run_a_dotnet_in_its_working_folder() {
    let case = Case::new("preflight_dotnet_in_working_folder");
    let folders = Folders::new(&case);
    let marker = case.folder().join("dotnet-ran");
    let decoy = format!("@echo off\r\n>\"{}\" echo ran\r\necho 997.0.100 [C:\\decoy]\r\n", marker.display());
    fs::write(case.folder().join("dotnet.cmd"), decoy).expect("the dotnet in the working folder can be written");

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[])));

    assert_eq!(passed(&outcome).last(), Some(&"gate: remote sdks none"), "{outcome:?}");
    assert!(!marker.exists(), "the dotnet.cmd in the working folder ran");
}

/// A folder `stub` under the case folder holding each `(name, body)` of `tools` as `<name>.cmd`.
fn tool_stubs(case: &Case, tools: &[(&str, &str)]) -> PathBuf {
    let stub = case.folder().join("stub");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    for (name, body) in tools {
        fs::write(stub.join(format!("{name}.cmd")), body).expect("a tool stub can be written");
    }
    stub
}

/// The preflight payload of `folders` with `Needs` set to `needs`, as the remote client sends a manifest's tools.
fn needing(folders: &Folders, needs: &Value) -> String {
    payload(&json!({
        "Key": "k",
        "Bare": folders.bare,
        "Work": folders.work,
        "Lock": format!("{}.lock", folders.work),
        "Job": "unused",
        "Needs": needs,
    }))
}

/// `gate box preflight` of a payload needing `needs`, its `PATH` the stubs of `tools` then git's folder, so no dotnet is
/// found and the sdks line says `none`.
fn probed(case: &Case, needs: &Value, tools: &[(&str, &str)]) -> Outcome {
    let folders = Folders::new(case);
    let stub = tool_stubs(case, tools);
    let mut command = box_call(
        case,
        &[
            "box",
            "--test-probe-limit-ms",
            UNREACHED_PROBE_LIMIT_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &needing(&folders, needs),
    );
    command.env("PATH", path_with_git(&[stub]));
    command.finish_read()
}

/// The probe bound every probe case passes but the one about the bound: long enough that no probe of a case reaches it
/// however slow a loaded machine makes the run, so only that one case depends on a deadline.
const UNREACHED_PROBE_LIMIT_MS: &str = "120000";

/// The drain every probe case but the one about the bound gives a probed tool's output, and dotnet's, after its exit,
/// and the limit the dotnet cases give dotnet's SDK read: an hour, which no case reaches however slow a loaded machine
/// makes the run.
const UNREACHED_PROBE_DRAIN_MS: &str = "3600000";

/// The stdout lines of a passed preflight after its sdks line.
fn after_sdks(outcome: &Outcome) -> Vec<&str> {
    let printed = passed(outcome);
    let sdks = printed.iter().position(|line| *line == "gate: remote sdks none");
    assert!(sdks.is_some(), "the preflight says its sdks line: {outcome:?}");
    printed[sdks.map_or(printed.len(), |sdks| sdks + 1)..].to_vec()
}

#[test]
fn preflight_probes_a_need_after_the_sdks_line() {
    let case = Case::new("preflight_probes_a_need_after_the_sdks_line");

    let outcome = probed(&case, &json!({"node": "24"}), &[("node", "@echo v24.19.0\r\n")]);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool node 24.19.0"], "{outcome:?}");
}

#[test]
fn preflight_says_one_line_per_need_in_the_payload_s_order() {
    let case = Case::new("preflight_one_line_per_need");
    let plugin = "@echo off\r\nif \"%1\"==\"nextest\" echo cargo-nextest 0.9.100 (abc 2026-01-01)\r\n";

    let outcome = probed(
        &case,
        &json!({"rust": "1.89", "node": "", "cargo-nextest": "0.9.100", "pwsh": ""}),
        &[
            ("rustc", "@echo rustc 1.99.0 (b940084d7 2026-09-28)\r\n"),
            ("node", "@echo v24.19.0\r\n"),
            ("cargo-nextest", plugin),
            ("pwsh", "@echo PowerShell 7.6.6\r\n"),
        ],
    );

    assert_eq!(
        after_sdks(&outcome),
        [
            "gate: remote tool rust 1.99.0",
            "gate: remote tool node 24.19.0",
            "gate: remote tool cargo-nextest 0.9.100",
            "gate: remote tool pwsh 7.6.6",
        ],
        "{outcome:?}"
    );
}

#[test]
fn preflight_says_a_tool_it_does_not_find_is_missing() {
    let case = Case::new("preflight_tool_missing");

    let outcome = probed(&case, &json!({"pnpm": "10"}), &[]);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool pnpm missing"], "{outcome:?}");
}

#[test]
fn preflight_a_tool_with_no_readable_version_is_present() {
    let case = Case::new("preflight_tool_present");

    let outcome = probed(
        &case,
        &json!({"ffmpeg": ""}),
        &[(
            "ffmpeg",
            "@echo off\r\necho ffmpeg version N-117456-gabc Copyright (c) 2000-2026\r\necho built with gcc 14.2.0\r\n",
        )],
    );

    assert_eq!(after_sdks(&outcome), ["gate: remote tool ffmpeg present"], "{outcome:?}");
}

/// The version is read from the first line alone: ffmpeg's second line names the compiler's version, not its own.
#[test]
fn preflight_reads_a_tool_s_version_from_its_first_line() {
    let case = Case::new("preflight_tool_first_line");
    let ffmpeg = "@echo off\r\necho ffmpeg version 9.0.2-full_build-www.gyan.dev Copyright (c) 2000-2026\r\necho built with gcc 14.2.0\r\n";

    let outcome = probed(&case, &json!({"ffmpeg": "9"}), &[("ffmpeg", ffmpeg)]);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool ffmpeg 9.0.2"], "{outcome:?}");
}

#[test]
fn preflight_says_uv_it_does_not_find_is_missing() {
    let case = Case::new("preflight_uv_missing");

    let outcome = probed(&case, &json!({"uv": "0.9"}), &[]);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool uv missing"], "{outcome:?}");
}

#[test]
fn preflight_reads_uv_s_version_from_the_line_it_writes() {
    let case = Case::new("preflight_uv_version");
    let uv = "@echo off\r\necho uv 0.9.17 (2b5d65e61 2025-12-09 x86_64-pc-windows-msvc)\r\n";

    let outcome = probed(&case, &json!({"uv": "0.9"}), &[("uv", uv)]);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool uv 0.9.17"], "{outcome:?}");
}

/// The tool probes run while dotnet lists the SDKs: the dotnet stub answers only once the node stub has run, which a
/// preflight that probed after the SDK read would never let it do. Neither stub's wait ends on a clock but fake-tool's
/// own wait limit, which only the serial order reaches.
#[test]
fn preflight_probes_the_tools_while_dotnet_lists_the_sdks() {
    let case = Case::new("preflight_probes_beside_dotnet");
    let folders = Folders::new(&case);
    let go = case.folder().join("node-ran");
    let dotnet = format!("@echo off\r\n\"{FAKE_TOOL}\" wait \"{}\"\r\necho 8.0.404 [C:\\stub]\r\n", go.display());
    let node = format!("@echo off\r\ntype nul >\"{}\"\r\necho v24.19.0\r\n", go.display());
    let stub = tool_stubs(&case, &[("dotnet", &dotnet), ("node", &node)]);
    let mut command = box_call(
        &case,
        &[
            "box",
            "--test-dotnet-limit-ms",
            UNREACHED_PROBE_LIMIT_MS,
            "--test-probe-limit-ms",
            UNREACHED_PROBE_LIMIT_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &needing(&folders, &json!({"node": ""})),
    );
    command.env("PATH", path_with_git(&[stub]));

    let outcome = command.finish_read();

    let printed = passed(&outcome);
    assert_eq!(
        printed[printed.len().saturating_sub(2)..],
        ["gate: remote sdks 8.0.404", "gate: remote tool node 24.19.0"],
        "{outcome:?}"
    );
}

/// A `cargo` on `PATH` that marks `marker` when it runs and answers as cargo-nextest would through it.
fn cargo_decoy(marker: &Path) -> String {
    format!(
        "@echo off\r\n>\"{}\" echo ran\r\necho cargo-nextest 0.9.1 (decoy 2026-01-01)\r\n",
        marker.display()
    )
}

/// cargo-nextest is probed by running the plugin itself, never through cargo, which would read a `.cargo\config.toml`
/// above its working folder and run the alias one defines: a cargo on `PATH` is never run.
#[test]
fn preflight_probes_cargo_nextest_as_the_plugin_and_never_through_cargo() {
    let lacking = Case::new("preflight_cargo_without_nextest");
    let marker = lacking.folder().join("cargo-ran");

    let outcome = probed(&lacking, &json!({"cargo-nextest": ""}), &[("cargo", &cargo_decoy(&marker))]);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool cargo-nextest missing"], "{outcome:?}");
    assert!(!marker.exists(), "cargo ran for the probe");

    let having = Case::new("preflight_cargo_with_nextest");
    let marker = having.folder().join("cargo-ran");
    let plugin = "@echo off\r\nif \"%1\"==\"nextest\" if \"%2\"==\"--version\" echo cargo-nextest 0.9.148 (cd1d6d546 2026-10-07)\r\n";

    let outcome = probed(
        &having,
        &json!({"cargo-nextest": "0.9.100"}),
        &[("cargo", &cargo_decoy(&marker)), ("cargo-nextest", plugin)],
    );

    assert_eq!(after_sdks(&outcome), ["gate: remote tool cargo-nextest 0.9.148"], "{outcome:?}");
    assert!(!marker.exists(), "cargo ran for the probe");
}

/// A tool that never answers is ended with its job at the bound `--test-probe-limit-ms` sets, and said skipped; the
/// preflight still passes. Only the bound ends the probe, so no load changes what the preflight says.
#[test]
fn preflight_a_tool_that_does_not_answer_is_skipped_with_a_line() {
    let case = Case::new("preflight_tool_hangs");
    let folders = Folders::new(&case);
    let go = Go(case.folder().join("node-go"));
    let held = case.folder().join("node-held");
    let hang = format!(
        "@echo off\r\n\"{FAKE_TOOL}\" wait \"{}\" >\"{}\"\r\n",
        go.path().display(),
        held.display()
    );
    let stub = tool_stubs(&case, &[("node", &hang)]);
    let needs = json!({"node": "24"});
    let mut command = box_call(&case, &["box", "--test-probe-limit-ms", "1000", "preflight"], &needing(&folders, &needs));
    command.env("PATH", path_with_git(&[stub]));

    let outcome = command.finish_read();

    // A stub that started holds its output file open until its job's kill ends it; one the kill came first never made it.
    if held.exists() {
        wait_until_closed(&held);
    }
    assert_eq!(after_sdks(&outcome), ["gate: remote tool node skipped: no answer in 1 s"], "{outcome:?}");
}

/// A tool runs in the system folder, not the folder `gate box` was started in: the stub writes the folder it runs in,
/// and a `pnpm.cmd` in the working folder, which no `PATH` folder names, is not run.
#[test]
fn preflight_runs_a_tool_in_the_system_folder_and_not_the_working_folder() {
    let case = Case::new("preflight_tool_folder");
    let ran_in = case.folder().join("node-folder");
    let node = format!("@echo off\r\n>\"{}\" echo %CD%\r\necho v24.19.0\r\n", ran_in.display());
    let marker = case.folder().join("pnpm-ran");
    let decoy = format!("@echo off\r\n>\"{}\" echo ran\r\necho 10.0.0\r\n", marker.display());
    fs::write(case.folder().join("pnpm.cmd"), decoy).expect("the pnpm in the working folder can be written");

    let outcome = probed(&case, &json!({"node": "", "pnpm": ""}), &[("node", &node)]);

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool node 24.19.0", "gate: remote tool pnpm missing"],
        "{outcome:?}"
    );
    let ran_in = fs::read_to_string(&ran_in).expect("the stub wrote the folder it ran in");
    let system = gate_win32::system_directory().expect("the system folder can be read");
    let system = system.to_string_lossy();
    assert!(
        ran_in.trim_end().eq_ignore_ascii_case(system.trim_end_matches('\\')),
        "{system}: {ran_in:?}"
    );
    assert!(!marker.exists(), "the pnpm.cmd in the working folder ran");
}

#[test]
fn preflight_a_need_that_is_not_an_object_of_texts_is_said_and_the_preflight_passes() {
    for (name, needs) in [("list", json!(["node"])), ("number", json!({"node": 24})), ("text", json!("node"))] {
        let case = Case::new(&format!("preflight_bad_needs_{name}"));

        let outcome = probed(&case, &needs, &[("node", "@echo v24.19.0\r\n")]);

        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        assert_eq!(
            lines(&outcome.stdout).last(),
            Some(&"gate: remote sdks none"),
            "{name}: nothing is probed: {outcome:?}"
        );
        let said = "gate: box payload Needs is not an object of texts; probing nothing";
        assert!(outcome.stderr.lines().any(|line| line == said), "{name}: {outcome:?}");
    }
}

/// `gate box preflight` of a payload whose `UserTools` is `tools`, its `USERPROFILE` the folder `home`, its `PATH` git's
/// folder alone, so no dotnet is found and the sdks line says `none`.
fn user_tools_preflight(case: &Case, home: &Path, tools: &Value) -> Outcome {
    let folders = Folders::new(case);
    let request = payload(&json!({
        "Key": "k",
        "Bare": folders.bare,
        "Work": folders.work,
        "Lock": format!("{}.lock", folders.work),
        "Job": "unused",
        "UserTools": tools,
    }));
    let stub = tool_stubs(case, &[]);
    let mut command = box_call(case, &["box", "preflight"], &request);
    command.env("PATH", path_with_git(&[stub])).env("USERPROFILE", home);
    command.finish_read()
}

/// Writes `text` as the record of the user tool at `folder`, making the folder.
fn plant_record(folder: &Path, text: &str) {
    fs::create_dir_all(folder).expect("the tool's folder can be made");
    fs::write(folder.join(".installed-from"), text).expect("the record can be written");
}

#[test]
fn box_preflight_says_each_user_tool_s_recorded_fingerprint() {
    let case = Case::new("preflight_user_tool_recorded");
    let home = case.folder().join("home");
    let first = "0123456789abcdef".repeat(4);
    let second = "fedcba9876543210".repeat(4);
    plant_record(&home.join(".claude").join("tools").join("mock-three"), &format!("{first} -\r\n"));
    plant_record(&home.join("tools").join("other"), &format!("{second} {first}"));

    let outcome = user_tools_preflight(&case, &home, &json!(["~/tools/other", "~/.claude/tools/mock-three"]));

    assert_eq!(
        after_sdks(&outcome),
        [
            format!("gate: remote user tool ~/tools/other {second}"),
            format!("gate: remote user tool ~/.claude/tools/mock-three {first}"),
        ],
        "{outcome:?}"
    );
}

#[test]
fn box_preflight_says_a_user_tool_with_no_record_is_missing() {
    let case = Case::new("preflight_user_tool_no_record");
    let home = case.folder().join("home");
    fs::create_dir_all(home.join("tools").join("bare")).expect("the tool's folder can be made");

    let outcome = user_tools_preflight(&case, &home, &json!(["~/tools/bare", "~/tools/absent"]));

    assert_eq!(
        after_sdks(&outcome),
        [
            "gate: remote user tool ~/tools/bare missing",
            "gate: remote user tool ~/tools/absent missing"
        ],
        "{outcome:?}"
    );
}

#[test]
fn box_preflight_says_a_user_tool_with_a_bad_record_is_missing() {
    let case = Case::new("preflight_user_tool_bad_record");
    let home = case.folder().join("home");
    plant_record(&home.join("tools").join("upper"), &"0123456789ABCDEF".repeat(4));
    plant_record(&home.join("tools").join("short"), &"a".repeat(63));
    plant_record(&home.join("tools").join("empty"), "");

    let outcome = user_tools_preflight(&case, &home, &json!(["~/tools/upper", "~/tools/short", "~/tools/empty"]));

    assert_eq!(
        after_sdks(&outcome),
        [
            "gate: remote user tool ~/tools/upper missing",
            "gate: remote user tool ~/tools/short missing",
            "gate: remote user tool ~/tools/empty missing",
        ],
        "{outcome:?}"
    );
}

#[test]
fn box_preflight_never_reads_a_user_tool_path_outside_home() {
    let case = Case::new("preflight_user_tool_outside_home");
    let home = case.folder().join("home");
    fs::create_dir_all(&home).expect("the home folder can be made");
    // A record the path would reach were `..` followed: beside the home folder, not in it.
    plant_record(&case.folder().join("x"), &"0123456789abcdef".repeat(4));

    let outcome = user_tools_preflight(&case, &home, &json!(["~/../x"]));

    assert_eq!(after_sdks(&outcome), ["gate: remote user tool ~/../x missing"], "{outcome:?}");
}

#[test]
fn preflight_a_tool_name_it_does_not_know_is_skipped() {
    let case = Case::new("preflight_unknown_tool");
    let marker = case.folder().join("nodejs-ran");
    let nodejs = format!("@echo off\r\n>\"{}\" echo ran\r\necho v24.19.0\r\n", marker.display());

    let outcome = probed(&case, &json!({"nodejs": "24"}), &[("nodejs", &nodejs)]);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool nodejs skipped: unknown tool"], "{outcome:?}");
    assert!(!marker.exists(), "a program the payload names is never run");
}

/// Puts a copy of fake-tool named `Godot_console.exe` in `folder`, answering `--version` with the line `line`, so the
/// folder stands in for a Godot install.
fn fake_godot(folder: &Path, line: &str) {
    fs::create_dir_all(folder).expect("the fake godot's folder can be made");
    fs::copy(FAKE_TOOL, folder.join("Godot_console.exe")).expect("the fake godot can be copied");
    fs::write(folder.join("version.txt"), line).expect("the line the fake godot answers with can be written");
}

/// The folder a case's `GATE_GODOT_ROOT` names, made and holding no install: one goes in a subfolder of it, put there
/// with [`fake_godot`].
fn godot_root(case: &Case) -> PathBuf {
    let root = case.folder().join("godot");
    fs::create_dir_all(&root).expect("the godot root can be made");
    root
}

/// A `gate box preflight` needing `needs`, its `PATH` the stub folders `stubs` then git's folder, so no dotnet is
/// found and the sdks line says `none`, not yet started.
fn preflight_call(case: &Case, needs: &Value, stubs: &[PathBuf]) -> BoxCall {
    let folders = Folders::new(case);
    let mut command = box_call(
        case,
        &[
            "box",
            "--test-probe-limit-ms",
            UNREACHED_PROBE_LIMIT_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "preflight",
        ],
        &needing(&folders, needs),
    );
    command.env("PATH", path_with_git(stubs));
    command
}

/// A `gate box preflight` as [`preflight_call`] makes it, and its `GATE_GODOT_ROOT` the folder `root`, taken out of
/// the box's environment when there is none.
fn probed_with_root(case: &Case, needs: &Value, stubs: &[PathBuf], root: Option<&Path>) -> Outcome {
    let mut command = preflight_call(case, needs, stubs);
    if let Some(root) = root {
        command.env("GATE_GODOT_ROOT", root);
    } else {
        command.env_remove("GATE_GODOT_ROOT");
    }
    command.finish_read()
}

/// Every Godot the root names is probed, and the line carries every version found, by number and without repeats.
#[test]
fn preflight_says_every_godot_the_root_names() {
    let case = Case::new("preflight_godot_root");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.3.0,4.7.2"], "{outcome:?}");
}

/// A root that names no Godot install is missing, as any other tool the box does not find.
#[test]
fn preflight_says_a_root_holding_no_godot_is_missing() {
    let case = Case::new("preflight_godot_root_empty");
    let root = godot_root(&case);

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot missing"], "{outcome:?}");
}

/// With no `GATE_GODOT_ROOT` the probe runs the `Godot_console.exe` the box's `PATH` holds.
#[test]
fn preflight_says_the_godot_on_the_path_without_a_root() {
    let case = Case::new("preflight_godot_on_path");
    let stub = case.folder().join("stub");
    fake_godot(&stub, "4.7.2.stable.mono.official.x\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[stub], None);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.7.2"], "{outcome:?}");
}

/// An install that answers with no version is skipped with the line it wrote, not said as one the box has.
#[test]
fn preflight_says_a_godot_answering_with_no_version_is_skipped() {
    let case = Case::new("preflight_godot_no_version");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "hello\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool godot skipped: Godot_console.exe --version gave no version: hello"],
        "{outcome:?}"
    );
}

/// A root that is no absolute path on a drive is refused with its path, so a relative one is never listed in one
/// folder and run from another.
#[test]
fn preflight_skips_a_godot_root_that_is_no_drive_path() {
    let case = Case::new("preflight_godot_root_no_drive");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(Path::new("godot")));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool godot skipped: GATE_GODOT_ROOT godot is not an absolute path on a drive"],
        "{outcome:?}"
    );
}

/// A root naming no folder the box can read is skipped with the folder and why it cannot be read.
#[test]
fn preflight_skips_a_godot_root_it_cannot_read() {
    let case = Case::new("preflight_godot_root_unreadable");
    let root = case.folder().join("no-such-root");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    let unreadable = fs::read_dir(&root).expect_err("the root is no folder");
    let said = format!(
        "gate: remote tool godot skipped: cannot read GATE_GODOT_ROOT {}: {unreadable}",
        root.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
}

/// An install inside the run's own folders is refused, as a program of any other probe found inside a worktree is,
/// and never runs.
#[test]
fn preflight_refuses_a_godot_inside_the_run_s_folders() {
    let case = Case::new("preflight_godot_inside_the_run");
    let folders = Folders::new(&case);
    let root = Path::new(&folders.work).parent().expect("the work folder has a parent").to_path_buf();
    let install = root.join("inst");
    fake_godot(&install, "9.9.9.stable.mono.official.x\n");

    let outcome = probed_with_root(&case, &json!({"godot": "9.9.9"}), &[], Some(&root));

    let program = install.join("Godot_console.exe");
    let said = format!(
        "gate: remote tool godot skipped: cannot run {}: {} lies inside the worktree",
        program.display(),
        program.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
    assert!(!install.join("ran").exists(), "the refused install ran");
}

/// A subfolder of the root that is a junction is not followed: the install behind it is neither probed nor run.
#[test]
fn preflight_skips_a_godot_behind_a_junction() {
    let case = Case::new("preflight_godot_behind_a_junction");
    let root = godot_root(&case);
    let behind = case.folder().join("behind");
    fake_godot(&behind, "9.9.9.stable.mono.official.x\n");
    junction(&root.join("linked"), &behind);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.7.2"], "{outcome:?}");
    assert!(!behind.join("ran").exists(), "the install behind the junction ran");

    // A root whose only install is behind a junction is skipped with its reason, not said missing.
    let only = Case::new("preflight_godot_only_a_junction");
    let root = godot_root(&only);
    let behind = only.folder().join("behind");
    fake_godot(&behind, "9.9.9.stable.mono.official.x\n");
    junction(&root.join("linked"), &behind);

    let outcome = probed_with_root(&only, &json!({"godot": "4.7.2"}), &[], Some(&root));

    let linked = root.join("linked");
    let said = format!(
        "gate: remote tool godot skipped: cannot run {}: {} is a link or a junction",
        linked.join("Godot_console.exe").display(),
        linked.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
    assert!(!behind.join("ran").exists(), "the install behind the junction ran");
}

/// An install whose folder is not named the version it answers with is left out of the line, as a run finds an install
/// by its folder's name; a root whose only install is misnamed is skipped with that reason.
#[test]
fn preflight_leaves_out_a_godot_whose_folder_is_named_another_version() {
    let case = Case::new("preflight_godot_misnamed");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7"), "4.7.2.stable.mono.official.x\n");
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");

    let outcome = probed_with_root(&case, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool godot 4.3.0"], "{outcome:?}");

    let only = Case::new("preflight_godot_only_misnamed");
    let root = godot_root(&only);
    fake_godot(&root.join("4.7"), "4.7.2.stable.mono.official.x\n");

    let outcome = probed_with_root(&only, &json!({"godot": "4.7.2"}), &[], Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool godot skipped: named 4.7 but reports 4.7.2"],
        "{outcome:?}"
    );
}

/// Writes `text` as `Engine\Build\Build.version` under `folder`, so the folder stands in for an Unreal Engine install
/// whose version file holds it.
fn fake_unreal_text(folder: &Path, text: &str) {
    let build = folder.join("Engine").join("Build");
    fs::create_dir_all(&build).expect("the fake engine's folders can be made");
    fs::write(build.join("Build.version"), text).expect("the fake engine's Build.version can be written");
}

/// Makes `folder` a fake Unreal Engine install whose `Build.version` reports `version`, `major.minor.patch`, beside the
/// other keys a real one holds.
fn fake_unreal(folder: &Path, version: &str) {
    let parts: Vec<u64> = version
        .split('.')
        .map(|part| part.parse().expect("a fake engine's version is numbers"))
        .collect();
    let text = json!({
        "MajorVersion": parts[0],
        "MinorVersion": parts[1],
        "PatchVersion": parts[2],
        "Changelist": 0,
        "BranchName": "++UE5+Release-5.8",
    });
    fake_unreal_text(folder, &text.to_string());
}

/// The `Build.version` of the fake engine in `folder`.
fn unreal_build_version(folder: &Path) -> PathBuf {
    folder.join("Engine").join("Build").join("Build.version")
}

/// The folder a case's `GATE_UNREAL_ROOT` names, made and holding no install: one goes in a subfolder of it, put there
/// with [`fake_unreal`].
fn unreal_root(case: &Case) -> PathBuf {
    let root = case.folder().join("unreal");
    fs::create_dir_all(&root).expect("the unreal root can be made");
    root
}

/// A `gate box preflight` needing `unreal`, its `GATE_UNREAL_ROOT` the folder `root`, taken out of the box's
/// environment when there is none.
fn probed_with_unreal_root(case: &Case, root: Option<&Path>) -> Outcome {
    let mut command = preflight_call(case, &json!({"unreal": "5.8.0"}), &[]);
    if let Some(root) = root {
        command.env("GATE_UNREAL_ROOT", root);
    } else {
        command.env_remove("GATE_UNREAL_ROOT");
    }
    command.finish_read()
}

/// Every engine the root names is read, and the line carries every version found, by number and without repeats.
#[test]
fn preflight_says_every_unreal_the_root_names() {
    let case = Case::new("preflight_unreal_root");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.10.0"), "5.10.0");
    fake_unreal(&root.join("5.7.3"), "5.7.3");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.7.3,5.10.0"], "{outcome:?}");
}

/// A root that holds no engine, a subfolder with no `Build.version` among its entries, is missing.
#[test]
fn preflight_says_a_root_holding_no_unreal_is_missing() {
    let case = Case::new("preflight_unreal_root_empty");
    let root = unreal_root(&case);
    fs::create_dir_all(root.join("5.8.0").join("Engine")).expect("a folder with no Build.version can be made");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal missing"], "{outcome:?}");
}

/// Puts a copy of fake-tool named `blender.exe` in `folder`, answering `--version` with the line `line`, so the folder
/// stands in for a Blender install.
fn fake_blender(folder: &Path, line: &str) {
    fs::create_dir_all(folder).expect("the fake blender's folder can be made");
    fs::copy(FAKE_TOOL, folder.join("blender.exe")).expect("the fake blender can be copied");
    fs::write(folder.join("version.txt"), line).expect("the line the fake blender answers with can be written");
}

/// The folder a case's `GATE_BLENDER_ROOT` names, made and holding no install: one goes in a subfolder of it, put there
/// with [`fake_blender`].
fn blender_root(case: &Case) -> PathBuf {
    let root = case.folder().join("blender");
    fs::create_dir_all(&root).expect("the blender root can be made");
    root
}

/// A `gate box preflight` needing `blender`, its `GATE_BLENDER_ROOT` the folder `root`, taken out of the box's
/// environment when there is none.
fn probed_with_blender_root(case: &Case, root: Option<&Path>) -> Outcome {
    let mut command = preflight_call(case, &json!({"blender": "5.2.2"}), &[]);
    if let Some(root) = root {
        command.env("GATE_BLENDER_ROOT", root);
    } else {
        command.env_remove("GATE_BLENDER_ROOT");
    }
    command.finish_read()
}

/// Every Blender the root names is run, a folder named for a minor or a full version alike, and the line carries every
/// version found, by number.
#[test]
fn preflight_says_every_blender_the_root_names() {
    let case = Case::new("preflight_blender_root");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    fake_blender(&root.join("5.1.0"), "Blender 5.1.0\n");

    let outcome = probed_with_blender_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool blender 5.1.0,5.2.2"], "{outcome:?}");
}

/// An install whose folder names a version the one it reports does not meet is left out, as a run finds an install by
/// its folder's name; a root whose only install is misnamed is skipped with that reason.
#[test]
fn preflight_leaves_out_a_blender_whose_folder_is_named_another_version() {
    let case = Case::new("preflight_blender_misnamed");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.3"), "Blender 5.2.2 LTS\n");

    let outcome = probed_with_blender_root(&case, Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool blender skipped: named Blender 5.3 but reports 5.2.2"],
        "{outcome:?}"
    );
}

/// With no `GATE_BLENDER_ROOT` blender is missing: nothing is looked for along the `PATH`.
#[test]
fn preflight_says_blender_missing_with_no_root() {
    let case = Case::new("preflight_blender_no_root");
    let stub = case.folder().join("stub");
    fake_blender(&stub, "Blender 5.2.2 LTS\n");

    let mut command = preflight_call(&case, &json!({"blender": "5.2.2"}), &[stub]);
    command.env_remove("GATE_BLENDER_ROOT");
    let outcome = command.finish_read();

    assert_eq!(after_sdks(&outcome), ["gate: remote tool blender missing"], "{outcome:?}");
}

/// A `gate box preflight` needing `netfx-sdk`, its probe pointed at the key `key` by `--test-netfx-key`.
fn probed_netfx(case: &Case, key: &NetfxKey) -> Outcome {
    let folders = Folders::new(case);
    let mut command = box_call(
        case,
        &[
            "box",
            "--test-probe-limit-ms",
            UNREACHED_PROBE_LIMIT_MS,
            "--test-probe-drain-ms",
            UNREACHED_PROBE_DRAIN_MS,
            "--test-netfx-key",
            key.path(),
            "preflight",
        ],
        &needing(&folders, &json!({"netfx-sdk": "4.6.0"})),
    );
    command.env("PATH", path_with_git(&[]));
    command.finish_read()
}

/// Every .NET Framework SDK the key lists with a folder that exists is said, by number.
#[test]
fn preflight_says_every_netfx_sdk_the_key_lists() {
    let case = Case::new("preflight_netfx_sdk");
    let sdks = case.folder().join("netfx");
    let key = NetfxKey::new().with_sdk("4.8", &sdks.join("4.8")).with_sdk("4.6.2", &sdks.join("4.6.2"));

    let outcome = probed_netfx(&case, &key);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool netfx-sdk 4.6.2,4.8"], "{outcome:?}");
}

/// A key that is not there lists no SDK, so the SDK is missing.
#[test]
fn preflight_says_netfx_sdk_is_missing_with_no_key() {
    let case = Case::new("preflight_netfx_sdk_missing");
    let key = NetfxKey::new();

    let outcome = probed_netfx(&case, &key);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool netfx-sdk missing"], "{outcome:?}");
}

/// A preflight whose reboot key exists says a reboot is pending, exactly once, right after the boot line.
#[test]
fn preflight_says_a_pending_reboot() {
    let case = Case::new("preflight_reboot_pending");
    let folders = Folders::new(&case);
    let key = RebootKey::new();

    let outcome = preflight_seamed(&case, &folders, &["--test-box-reboot-key", key.path()]);

    let printed = passed(&outcome);
    assert_eq!(after_boot(&printed).0, Some("gate: remote reboot pending"), "{outcome:?}");
    assert_eq!(
        printed.iter().filter(|line| **line == "gate: remote reboot pending").count(),
        1,
        "the reboot line is said once: {outcome:?}"
    );
}

/// A preflight whose reboot key does not exist says no reboot line.
#[test]
fn preflight_says_no_reboot_with_no_key() {
    let case = Case::new("preflight_reboot_none");
    let folders = Folders::new(&case);
    let key = RebootKey::new().absent();

    let outcome = preflight_seamed(&case, &folders, &["--test-box-reboot-key", key.path()]);

    let printed = passed(&outcome);
    assert!(
        after_boot(&printed).0.is_some_and(|line| line.starts_with("gate: remote sdks ")),
        "{outcome:?}"
    );
    assert!(!printed.iter().any(|line| line.contains("reboot pending")), "{outcome:?}");
}

/// A preflight whose reboot key cannot be read says so on stderr and still passes, its stdout holding no reboot line:
/// the key's last component is longer than a registry key name may be, so the open fails.
#[test]
fn preflight_says_an_unreadable_reboot_key_on_stderr_and_still_passes() {
    let case = Case::new("preflight_reboot_unreadable");
    let folders = Folders::new(&case);
    let key = format!(r"Software\gate-tests\{}", "x".repeat(300));

    let outcome = preflight_seamed(&case, &folders, &["--test-box-reboot-key", &key]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!lines(&outcome.stdout).contains(&"gate: remote reboot pending"), "{outcome:?}");
    let failures: Vec<&str> = outcome
        .stderr
        .lines()
        .filter(|line| line.starts_with("gate: remote could not read the reboot keys: "))
        .collect();
    assert_eq!(failures.len(), 1, "{outcome:?}");
}

/// With no `GATE_UNREAL_ROOT` the engine is missing: nothing is looked for along the `PATH`.
#[test]
fn preflight_says_unreal_is_missing_with_no_root() {
    let case = Case::new("preflight_unreal_no_root");

    let outcome = probed_with_unreal_root(&case, None);

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal missing"], "{outcome:?}");
}

/// A root that is no absolute path on a drive is refused with its path.
#[test]
fn preflight_skips_an_unreal_root_that_is_no_drive_path() {
    let case = Case::new("preflight_unreal_root_no_drive");

    let outcome = probed_with_unreal_root(&case, Some(Path::new("unreal")));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool unreal skipped: GATE_UNREAL_ROOT unreal is not an absolute path on a drive"],
        "{outcome:?}"
    );
}

/// A root that overlaps a folder a run writes is refused, though it holds an engine: one inside the folder the box
/// keeps its work folders in, and one holding that folder; the line names the folder it overlaps.
#[test]
fn preflight_skips_an_unreal_root_overlapping_the_run_s_folders() {
    for (name, inside) in [("inside", true), ("holding", false)] {
        let case = Case::new(&format!("preflight_unreal_root_overlap_{name}"));
        let folders = Folders::new(&case);
        let above = Path::new(&folders.work).parent().expect("the work folder has a parent").to_path_buf();
        let root = if inside { above.join("unreal") } else { case.folder().clone() };
        fake_unreal(&root.join("5.8.0"), "5.8.0");

        let outcome = probed_with_unreal_root(&case, Some(&root));

        let said = format!(
            "gate: remote tool unreal skipped: GATE_UNREAL_ROOT {} overlaps {}, which a run writes",
            root.display(),
            above.display()
        );
        assert_eq!(after_sdks(&outcome), [said.as_str()], "{name}: {outcome:?}");
    }
}

/// An engine whose folder, or whose `Engine` folder, is a junction is left out; a root whose only engine is behind a
/// junction is skipped with that reason.
#[test]
fn preflight_leaves_out_an_unreal_behind_a_junction() {
    let case = Case::new("preflight_unreal_behind_a_junction");
    let root = unreal_root(&case);
    let behind = case.folder().join("behind");
    fake_unreal(&behind.join("9.9.9"), "9.9.9");
    junction(&root.join("9.9.9"), &behind.join("9.9.9"));
    fs::create_dir_all(root.join("5.7.3")).expect("an engine folder can be made");
    junction(&root.join("5.7.3").join("Engine"), &behind.join("9.9.9").join("Engine"));
    fake_unreal(&root.join("5.8.0"), "5.8.0");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.8.0"], "{outcome:?}");

    let only = Case::new("preflight_unreal_only_a_junction");
    let root = unreal_root(&only);
    let behind = only.folder().join("behind");
    fake_unreal(&behind, "9.9.9");
    junction(&root.join("9.9.9"), &behind);

    let outcome = probed_with_unreal_root(&only, Some(&root));

    let linked = root.join("9.9.9");
    let said = format!(
        "gate: remote tool unreal skipped: cannot read {}: {} is a link or a junction",
        unreal_build_version(&linked).display(),
        linked.display()
    );
    assert_eq!(after_sdks(&outcome), [said.as_str()], "{outcome:?}");
}

/// An engine whose folder is not named the version its `Build.version` reports is left out of the line, as a run finds
/// an engine by its folder's name; a root whose only engine is misnamed is skipped with that reason.
#[test]
fn preflight_leaves_out_an_unreal_whose_folder_is_named_another_version() {
    let case = Case::new("preflight_unreal_misnamed");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.8"), "5.8.0");
    fake_unreal(&root.join("5.7.3"), "5.7.3");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.7.3"], "{outcome:?}");

    let only = Case::new("preflight_unreal_only_misnamed");
    let root = unreal_root(&only);
    fake_unreal(&root.join("5.8"), "5.8.0");

    let outcome = probed_with_unreal_root(&only, Some(&root));

    assert_eq!(
        after_sdks(&outcome),
        ["gate: remote tool unreal skipped: named 5.8 but reports 5.8.0"],
        "{outcome:?}"
    );
}

/// An engine whose `Build.version` is not the JSON object of three integer parts is left out; a root whose only
/// engine is one such is skipped with the file it read.
#[test]
fn preflight_leaves_out_an_unreal_whose_build_version_is_not_json() {
    let case = Case::new("preflight_unreal_not_json");
    let root = unreal_root(&case);
    fake_unreal_text(&root.join("5.8.0"), "not json");
    fake_unreal(&root.join("5.7.3"), "5.7.3");

    let outcome = probed_with_unreal_root(&case, Some(&root));

    assert_eq!(after_sdks(&outcome), ["gate: remote tool unreal 5.7.3"], "{outcome:?}");

    for (name, text) in [
        ("not_json", "not json"),
        ("text_parts", r#"{"MajorVersion": "5", "MinorVersion": 8, "PatchVersion": 0}"#),
        ("no_patch", r#"{"MajorVersion": 5, "MinorVersion": 8}"#),
        ("negative", r#"{"MajorVersion": 5, "MinorVersion": -8, "PatchVersion": 0}"#),
        ("array", "[5, 8, 0]"),
    ] {
        let only = Case::new(&format!("preflight_unreal_only_{name}"));
        let root = unreal_root(&only);
        fake_unreal_text(&root.join("5.8.0"), text);

        let outcome = probed_with_unreal_root(&only, Some(&root));

        let said = format!(
            "gate: remote tool unreal skipped: {} gives no integer MajorVersion, MinorVersion and PatchVersion",
            unreal_build_version(&root.join("5.8.0")).display()
        );
        assert_eq!(after_sdks(&outcome), [said.as_str()], "{name}: {outcome:?}");
    }
}

#[test]
fn preflight_without_needs_says_nothing_after_the_sdks_line() {
    for (name, needs) in [("empty", json!({})), ("null", Value::Null)] {
        let case = Case::new(&format!("preflight_no_needs_{name}"));

        let outcome = probed(&case, &needs, &[("node", "@echo v24.19.0\r\n")]);

        assert_eq!(after_sdks(&outcome), Vec::<&str>::new(), "{name}: {outcome:?}");
    }
    let case = Case::new("preflight_no_needs_absent");
    let folders = Folders::new(&case);
    let stub = tool_stubs(&case, &[("node", "@echo v24.19.0\r\n")]);

    let outcome = gate_box(&case, "preflight", &folders.payload(), Some(&path_with_git(&[stub])));

    assert_eq!(after_sdks(&outcome), Vec::<&str>::new(), "absent: {outcome:?}");
}

#[test]
fn preflight_version_line_is_the_build_version() {
    let case = Case::new("preflight_version_line_is_the_build_version");
    let folders = Folders::new(&case);
    let version = build_version(&case);

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    assert!(
        passed(&outcome).contains(&format!("gate: remote version {version}").as_str()),
        "{outcome:?}"
    );
}

#[test]
fn box_usage_and_payload_errors_exit_2() {
    let case = Case::new("box_usage_and_payload_errors_exit_2");
    let folders = Folders::new(&case);
    let shapes: [&[&str]; 4] = [
        &["box"],
        &["box", "launch", "--stdin"],
        &["box", "preflight"],
        &["box", "preflight", "e30="],
    ];
    for args in shapes {
        let outcome = finish(bare_box_command(&case, args));

        assert_eq!(outcome.code, Some(2), "{args:?}");
        assert_eq!(outcome.stdout, "", "{args:?}");
        assert_eq!(outcome.stderr, BOX_USAGE, "{args:?}: the box usage alone");
    }

    let not_an_object = bare_box_call(&case, &["box", "preflight"], &payload(&json!(["Bare", "Work"]))).finish_read();
    assert_eq!(not_an_object.code, Some(2));
    assert_eq!(not_an_object.stdout, "");
    assert_eq!(not_an_object.stderr, "gate: box payload is not base64 JSON: the JSON is not an object\n");

    let lacking = bare_box_call(&case, &["box", "preflight"], &payload(&json!({"Bare": folders.bare}))).finish_read();
    assert_eq!(lacking.code, Some(2));
    assert_eq!(lacking.stdout, "");
    assert_eq!(lacking.stderr, "gate: box payload lacks Work\n");
    assert!(!Path::new(&folders.bare).exists(), "nothing is made for a payload the box refuses");

    assert!(!case.run(&["--help"]).stdout.contains("box"), "gate box is hidden from the usage");
}

#[test]
fn a_box_call_without_a_request_on_stdin_is_a_usage_error() {
    let case = Case::new("box_request_missing");
    let folders = Folders::new(&case);

    let (running, stdin) = start_with_stdin(bare_box_command(&case, &["box", "preflight", "--stdin"]));
    drop(stdin);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, "gate: the box request is missing on standard input\n");
    assert!(!Path::new(&folders.bare).exists(), "nothing is made without a request");
}

/// The most bytes the box reads of its request line: 16 MiB.
const REQUEST_LIMIT: usize = 16 * 1024 * 1024;

#[test]
fn a_box_request_over_the_cap_is_a_usage_error() {
    let case = Case::new("box_request_over_cap");

    let (running, mut stdin) = start_with_stdin(bare_box_command(&case, &["box", "preflight", "--stdin"]));
    // The box stops reading at the cap and exits, so the write is a thread's: the case waits on the box, not the write,
    // which fails once the box has gone or ends in the pipe and the box's own buffer; either way the box said its line.
    let writer = thread::spawn(move || drop(stdin.write_all(&vec![b'A'; REQUEST_LIMIT + 1])));
    let outcome = running.finish_read();
    writer.join().expect("the writer thread ends");

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "gate: the box request on standard input reaches 16 MiB without a newline\n"
    );
}

#[test]
fn a_box_request_that_is_not_base64_json_is_a_usage_error() {
    let case = Case::new("box_request_not_base64");

    for request in ["not-base64!", ""] {
        let outcome = bare_box_call(&case, &["box", "preflight"], request).finish_read();

        assert_eq!(outcome.code, Some(2), "{request:?}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{request:?}: {outcome:?}");
        assert!(
            outcome.stderr.starts_with("gate: box payload is not base64 JSON: "),
            "{request:?}: {outcome:?}"
        );
        assert_eq!(lines(&outcome.stderr).len(), 1, "{request:?}: {outcome:?}");
    }
}

#[test]
fn every_box_verb_reads_its_request_from_stdin() {
    let case = Case::new("box_request_every_verb");
    let folders = Folders::new(&case);
    let request = folders.payload();

    let preflight = box_call(&case, &["box", "preflight"], &request).finish_read();
    assert_eq!(preflight.code, Some(0), "{preflight:?}");
    assert!(Path::new(&folders.bare).exists(), "the preflight made the bare repository: {preflight:?}");

    let run = payload(&box_payload(&case, "k", &[]));
    let stop = box_call(&case, &["box", "stop"], &run).finish_read();
    assert_eq!(stop.code, Some(0), "no job to stop is no failure: {stop:?}");
    assert_eq!((stop.stdout.as_str(), stop.stderr.as_str()), ("", ""), "{stop:?}");

    let boot = box_call(&case, &["box", "boot"], &payload(&json!({}))).finish_read();
    assert_eq!(boot.code, Some(0), "{boot:?}");
    assert!(boot.stdout.starts_with("gate: remote boot "), "{boot:?}");

    let outputs = box_call(&case, &["box", "outputs"], &run).finish_read();
    assert_eq!(outputs.code, Some(2), "the request reached the verb, which wants a Name: {outputs:?}");
    assert_eq!(outputs.stderr, "gate: box payload lacks Name\n");

    let root = case.folder().join("remote");
    fs::create_dir_all(root.join("work")).expect("the work folder can be made");
    let inflight = box_call(&case, &["box", "inflight"], &inflight_payload(&root)).finish_read();
    assert_eq!(inflight.code, Some(0), "{inflight:?}");
    assert_eq!(inflight.stdout, "gate: remote in flight 0\n", "{inflight:?}");
}

/// The payload's text at `key`.
fn field<'a>(payload: &'a Value, key: &str) -> &'a str {
    payload[key].as_str().expect("the payload holds the key as text")
}

/// `payload` with the last four hex digits of its job's nonce and of its outputs nonce set to `run`, for a later run
/// in one case.
fn renamed(payload: &Value, run: u16) -> Value {
    let mut renamed = payload.clone();
    for key in ["Job", "Nonce"] {
        let nonce = field(payload, key);
        renamed[key] = json!(format!("{}{run:04x}", &nonce[..nonce.len() - 4]));
    }
    renamed
}

/// The names in the work folder of `payload`, sorted.
fn work_entries(payload: &Value) -> Vec<String> {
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
fn snapshot(case: &Case, payload: &mut Value, files: &[(&str, &str)]) -> String {
    allow_breakaway();
    passed(&gate_box(case, "preflight", &self::payload(payload), None));
    let commit = push_snapshot(case, payload, files);
    payload["Snapshot"] = json!(commit);
    commit
}

/// Commits `files` in the case's source repository and pushes the commit to `refs/gate/<key>` in the payload's bare
/// repository, as the client sends a snapshot, leaving the payload's `Snapshot` as it is; the commit. The payload's
/// work folder must have had a preflight, which makes the bare repository; this makes the source repository.
fn push_snapshot(case: &Case, payload: &Value, files: &[(&str, &str)]) -> String {
    push_repo_snapshot(case, "source", field(payload, "Bare"), field(payload, "Key"), files)
}

/// Commits `files` in the case's source repository `source`, made when missing, and pushes the commit to
/// `refs/gate/<key>` in the bare repository `bare`, as the client sends a snapshot of one repo; the commit.
fn push_repo_snapshot(case: &Case, source: &str, bare: &str, key: &str, files: &[(&str, &str)]) -> String {
    let source = case.folder().join(source);
    let source_text = source.to_str().expect("the case folder is Unicode").to_owned();
    if !source.exists() {
        git(&["init", "-q", &source_text]);
        git(&["-C", &source_text, "config", "core.autocrlf", "false"]);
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

/// Commits in the case's source repository a tree whose `.gitmodules` names the submodule `tools/shared` and whose index
/// holds the gitlink `tools/shared` at `pin`, making the source repository when it is missing, and pushes the commit to
/// `refs/gate/<key>` in the payload's bare repository, as the client sends a snapshot; the commit. The gitlink's folder
/// is absent from the source tree, which `add -A` would drop a gitlink over, so the index is written directly.
fn push_gitlink_snapshot(case: &Case, payload: &Value, pin: &str) -> String {
    let source = case.folder().join("source");
    let source_text = source.to_str().expect("the case folder is Unicode").to_owned();
    let bare = field(payload, "Bare");
    let key = field(payload, "Key");
    if !source.exists() {
        git(&["init", "-q", &source_text]);
        git(&["-C", &source_text, "config", "core.autocrlf", "false"]);
    }
    fs::write(
        source.join(".gitmodules"),
        "[submodule \"tools/shared\"]\n\tpath = tools/shared\n\turl = https://example.invalid/shared.git\n",
    )
    .expect("a snapshot file can be written");
    git(&["-C", &source_text, "add", ".gitmodules"]);
    let entry = format!("160000,{pin},tools/shared");
    git(&["-C", &source_text, "update-index", "--add", "--cacheinfo", &entry]);
    git(&[
        "-C",
        &source_text,
        "-c",
        "user.name=gate suite",
        "-c",
        "user.email=suite@example.invalid",
        "commit",
        "-q",
        "-m",
        "snapshot",
    ]);
    let target = format!("HEAD:refs/gate/{key}");
    git(&["-C", &source_text, "push", "-q", "--force", "--no-verify", bare, &target]);
    git(&["-C", &source_text, "rev-parse", "HEAD"])
}

/// The work-folder key of the leaf `app`, as the client makes it, which a pair payload's `Key` must be.
const PAIR_KEY: &str = "app-1a2b3c4d";

/// The payload of a `gate box run` of `command` for the sibling pair of the main checkout `app` and `siblings`, laid
/// out as [`box_payload`] lays out a run of one repo, under the key [`PAIR_KEY`].
fn pair_payload(case: &Case, siblings: &[&str], command: &[&str]) -> Value {
    let mut payload = box_payload(case, PAIR_KEY, command);
    payload["Pair"] = json!({"Leaf": "app", "Siblings": siblings});
    payload
}

/// The bare repository of the sibling `name` of `payload`, beside the main repo's, as the box derives it.
fn sibling_bare(payload: &Value, name: &str) -> String {
    let bare = Path::new(field(payload, "Bare")).with_file_name(format!("{name}.git"));
    bare.to_str().expect("the case folder is Unicode").to_owned()
}

/// The tree of the repo `name`, the leaf or a sibling, in the work folder of the pair payload `payload`.
fn pair_tree(payload: &Value, name: &str) -> String {
    let tree = Path::new(field(payload, "Work")).join(name);
    tree.to_str().expect("the case folder is Unicode").to_owned()
}

/// Readies the pair payload's bare repositories with a preflight, then commits `main` in the case's source repository
/// and each sibling's files in a source repository of its own, pushes each commit to `refs/gate/<key>` in its repo's
/// bare repository, and records them as the payload's `Snapshot` and `SiblingSnapshots`; the commits, the main first.
fn pair_snapshot(case: &Case, payload: &mut Value, main: &[(&str, &str)], siblings: &[(&str, &[(&str, &str)])]) -> Vec<String> {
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
fn has_ref(payload: &Value, name: &str) -> bool {
    has_ref_in(field(payload, "Bare"), name)
}

/// Whether the bare repository `bare` has the ref `name`.
fn has_ref_in(bare: &str, name: &str) -> bool {
    let mut command = Command::new("git");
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
fn run_box(case: &Case, payload: &Value) -> Outcome {
    gate_box(case, "run", &self::payload(payload), None)
}

/// `gate box run` of `payload` with `name` set to `value` in the box's own environment, as a case about a variable the
/// box inherits needs it.
fn run_box_with_env(case: &Case, payload: &Value, name: &str, value: &str) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    command.env(name, value);
    command.finish_read()
}

/// `gate box run` of `payload` with `PATH` set to `path` when given, as a case about dotnet runs it.
fn run_box_with_path(case: &Case, payload: &Value, path: Option<&OsString>) -> Outcome {
    gate_box(case, "run", &self::payload(payload), path)
}

/// `gate box run` of `payload` with `PATH` set to `path`, started, as a case that stops it mid-run needs it.
fn start_box_with_path(case: &Case, payload: &Value, path: Option<&OsString>) -> Running {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command.start()
}

/// The tool manifest a restore case's snapshot holds; its bytes are what the work folder's record hashes.
const TOOLS_MANIFEST: &str = "{\n  \"version\": 1\n}\n";
/// The manifest's path in the snapshot, at the work folder's root under `.config`.
const TOOLS_MANIFEST_PATH: &str = ".config/dotnet-tools.json";
/// The SHA-256 the record holds for [`TOOLS_MANIFEST`] at `.config\dotnet-tools.json`: its path relative to the work
/// folder, a NUL byte, its bytes, a NUL byte, as lower-case hex. Pinned, so a change to the layout fails a case.
const TOOLS_MANIFEST_HASH: &str = "d834b15f0e1d448cb8a03922e089bdf22783185fc8884f500830639c97a22083";

/// The file a stub dotnet appends its working folder to, one line per restore.
fn counter(case: &Case) -> PathBuf {
    case.folder().join("counter.txt")
}

/// The lines of the case's counter file, none when no stub ran.
fn counter_lines(case: &Case) -> Vec<String> {
    fs::read_to_string(counter(case)).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// A folder on the case's `PATH` holding a `dotnet.cmd` that handles `tool restore`: it prints `restore: out` on
/// stdout and `restore: note` on stderr, appends its working folder to the case's counter file, and exits with
/// `exit`. A case passes it through [`path_for_run`], so its `PATH` holds this dotnet and no other. The folder is also
/// where a case puts any other stub it needs on `PATH` (see [`stub_git`]).
fn stub_dotnet(case: &Case, exit: i32) -> PathBuf {
    stub_dotnet_running(case, exit, "")
}

/// [`stub_dotnet`] with the batch script `before` run first, before the stub says anything, so a case can hold the
/// restore open and has whatever that script prints as the restore's own first output.
fn stub_dotnet_running(case: &Case, exit: i32, before: &str) -> PathBuf {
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
fn dotnet_words(case: &Case) -> PathBuf {
    case.folder().join("dotnet-words.txt")
}

/// The lines of the case's words file that are a `restore`, none when no stub ran one.
fn restore_lines(case: &Case) -> Vec<String> {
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
fn stub_dotnet_words(case: &Case, restore_exit: i32, rewrites: bool) -> PathBuf {
    let rewrite = if rewrites {
        ">\"app\\obj\\app.csproj.nuget.g.props\" echo ^<Project^>the builder's^</Project^>\r\n>\"app\\obj\\project.assets.json\" echo {}\r\n"
    } else {
        ""
    };
    stub_dotnet_words_doing(case, restore_exit, rewrite)
}

/// [`stub_dotnet_words`] whose `restore` runs the batch script `rewrite` in its working folder before it exits.
fn stub_dotnet_words_doing(case: &Case, restore_exit: i32, rewrite: &str) -> PathBuf {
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

/// Puts a `git.cmd` in the stub folder `stub` that holds the run's back ref reset, its `update-ref -d` in the bare
/// repository just after the checkout and before the restore, until `go` exists ([`Does::WaitFor`]), `<go>.parked`
/// made as it starts waiting. A case can so order a stop between the work folder's lock and the restore: it waits for
/// `<go>.parked`, stops the run, and makes `go` to let the run go on to the restore's first look at the stop signal.
/// The reset writes the shared bare repository, which a stop does not cut short, so the stop is the restore's to see.
fn stub_git(stub: &Path, go: &Path) {
    stub_git_doing(stub, &[("update-ref", Does::WaitFor(go))]);
}

/// What a [`stub_git_doing`] stub does for a git step one of whose words is the rule's word.
enum Does<'a> {
    /// Parks, starting fake-tool, which writes its pid to the path and waits for a go file no case makes, so only the
    /// box's end of the step ends it.
    Park(&'a Path),
    /// Runs the real git the first time and parks as [`Does::Park`] does from the second time on.
    ParkSecond(&'a Path),
    /// Makes `<go>.parked`, waits for the go file `go`, then makes `<go>.ran` and runs the real git: a case sees the step
    /// ran to its end after the go.
    WaitFor(&'a Path),
    /// Exits with this status, running no git.
    Exit(u8),
    /// Makes this file, then runs the real git: a case sees the step started.
    Mark(&'a Path),
}

/// Puts a `git.cmd` in the folder `stub`, made when missing, that runs the real git with the same words, except for a
/// git step one of whose words is a rule's word: the first such word, in the step's order, has the stub do what its
/// rule says. Every call appends a blank line to the stub's `calls.log`, so a case can tell a run whose git is still
/// moving from one that has stopped.
fn stub_git_doing(stub: &Path, rules: &[(&str, Does<'_>)]) {
    fs::create_dir_all(stub).expect("the stub folder can be made");
    let park = |parked: &Path| {
        format!(
            "\"{FAKE_TOOL}\" pid-to \"{}\" wait \"{}\"\r\nexit /b 1\r\n",
            shown(parked),
            shown(&parked.with_extension("go"))
        )
    };
    let counted = shown(&stub.join("calls.log"));
    let mut script = vec![format!("@echo off\r\necho.>>\"{counted}\"\r\n:scan\r\nif \"%~1\"==\"\" goto real\r\n")];
    for (at, (word, _)) in rules.iter().enumerate() {
        script.push(format!("if \"%~1\"==\"{word}\" goto rule{at}\r\n"));
    }
    script.push("shift\r\ngoto scan\r\n".to_owned());
    for (at, (_, does)) in rules.iter().enumerate() {
        script.push(format!(":rule{at}\r\n"));
        script.push(match does {
            Does::Park(parked) => park(parked),
            Does::ParkSecond(parked) => {
                let seen = shown(&parked.with_extension("seen"));
                format!(
                    "if exist \"{seen}\" goto again{at}\r\necho.>\"{seen}\"\r\ngoto real\r\n:again{at}\r\n{}",
                    park(parked)
                )
            }
            Does::WaitFor(go) => format!(
                concat!(
                    "echo.>\"{parked}\"\r\n:wait{at}\r\nif exist \"{go}\" goto went{at}\r\nping -n 2 127.0.0.1 >nul\r\ngoto wait{at}\r\n",
                    ":went{at}\r\necho.>\"{ran}\"\r\ngoto real\r\n",
                ),
                at = at,
                parked = shown(&go.with_extension("parked")),
                go = shown(go),
                ran = shown(&go.with_extension("ran")),
            ),
            Does::Exit(code) => format!("exit /b {code}\r\n"),
            Does::Mark(marker) => format!("echo.>\"{}\"\r\ngoto real\r\n", shown(marker)),
        });
    }
    script.push(format!(":real\r\n\"{}\" %*\r\n", shown(&git_folder().join("git.exe"))));
    fs::write(stub.join("git.cmd"), script.concat()).expect("the git stub can be written");
}

/// Puts a `git.cmd` in the folder `stub` that parks the git step one of whose words is `step` ([`Does::Park`]), its
/// child's pid written to `parked`, and runs the real git for every other step.
fn stub_git_on(stub: &Path, step: &str, parked: &Path) {
    stub_git_doing(stub, &[(step, Does::Park(parked))]);
}

/// The pid of the fake-tool a [`stub_git_on`] stub in `stub` parked on, once it has written it to `parked`:
/// `running`, the box call holding the stub, fails at once with its status and output when it ends before the pid is
/// written. Its hang guard is clocked from the stub's last call, so a run that took long before the park, under load,
/// is never failed for the git it ran before it.
fn parked_pid(running: &Running, stub: &Path, parked: &Path) -> u32 {
    let calls = stub.join("calls.log");
    let mut pid = None;
    running.wait_until_progressing(
        "the git stub parked",
        || fs::metadata(&calls).map_or(0, |calls| calls.len()),
        || {
            pid = fs::read_to_string(parked).ok().and_then(|text| text.trim().parse().ok());
            pid.is_some()
        },
    );
    pid.expect("the parked pid was read")
}

/// The pid of the fake-tool a [`stub_git_on`] stub parked on, read once the box call has ended: the file is there, the
/// step's bound having been armed by it.
fn parked_pid_ended(parked: &Path) -> u32 {
    fs::read_to_string(parked)
        .expect("the parked pid file was written before the bound it armed")
        .trim()
        .parse()
        .expect("the parked pid file holds a pid")
}

/// The payload of a run of one file whose command prints `command-ran`, its snapshot pushed, and a `PATH` whose git does
/// what `rules` say ([`stub_git_doing`]).
fn run_with_git_doing(case: &Case, rules: &[(&str, Does<'_>)]) -> (Value, OsString) {
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    let stub = case.folder().join("stub");
    stub_git_doing(&stub, rules);
    (payload, path_for_run(&[stub]))
}

/// The payload of a run of one file, its snapshot pushed, and a `PATH` whose git parks on the run's `checkout`
/// ([`stub_git_on`]), the pid of the parked step written to the case's `parked` file.
fn parking_checkout(case: &Case) -> (Value, OsString, PathBuf) {
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(case, &[("checkout", Does::Park(&parked))]);
    (payload, path, parked)
}

/// `gate box run` of `payload` with `PATH` set to `path`, `seams` before the verb and the suite's quiet heartbeat, to
/// its end: every step it runs is bound by its own clock, so the whole run is waited for under the suite's [`HANG_GUARD`]
/// alone, which no passing run reaches.
fn run_box_parked(case: &Case, payload: &Value, path: &OsString, seams: &[&str]) -> Outcome {
    let mut words = vec!["box"];
    words.extend_from_slice(seams);
    words.push("run");
    let mut call = box_call(case, &words, &self::payload(payload));
    call.env("PATH", path);
    call.start().finish_read()
}

/// `gate box run` of `payload` with `PATH` set to `path`, `seams` before the verb and a heartbeat every 200 ms: once
/// the stub's parked step wrote its child's pid to `parked`, the client closes the box's stderr and, given `gone`, the
/// box is given `--test-box-gone-reached` for that file, so the step's bound, armed by it, can only start once the box
/// has seen the client gone; the box is then waited for, failing once [`PARKED_GIT_GUARD`] has passed. Its outcome and
/// the parked child's pid.
fn run_box_gone_while_parked(
    case: &Case,
    payload: &Value,
    path: &OsString,
    (seams, parked): (&[&str], &Path),
    gone: Option<&Path>,
) -> (Outcome, u32) {
    let mut words = vec!["box", "--test-heartbeat-ms", "200"];
    words.extend_from_slice(seams);
    let gone_word = gone.map(shown);
    if let Some(gone_word) = &gone_word {
        words.push("--test-box-gone-reached");
        words.push(gone_word.as_str());
    }
    words.push("run");
    let mut call = bare_box_call(case, &words, &self::payload(payload));
    call.env("PATH", path);
    let (running, stderr) = call.start_with_closable_stderr();
    let stub = case.folder().join("stub");
    let pid = parked_pid(&running, &stub, parked);
    stderr.close();
    (ended_within(running, PARKED_GIT_GUARD), pid)
}

/// Asserts that `outcome` is a run that exited 255 for its client closing the connection, before its command. The
/// line naming the step goes to the stderr the client closed, so no case reads it.
fn assert_gone_before_the_command(outcome: &Outcome) {
    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
}

/// The run's checkout never answers: it is ended at the bound `--test-box-git-limit` sets for it, and the run fails
/// with status 1 and the bound line naming the step, before its command. Only the bound ends the step, and every other
/// step keeps its own bound, so no load changes what the run says.
#[test]
fn box_run_ends_a_git_step_that_does_not_answer_within_its_limit() {
    let case = Case::new("box_run_git_bound");
    let (payload, path, _parked) = parking_checkout(&case);

    let outcome = run_box_parked(&case, &payload, &path, &["--test-box-git-limit", "checkout:2000"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = "gate: remote checkout failed: git did not answer within 2 s";
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A git step the bound ends is ended with everything it started: the parked stub's own child, fake-tool, is gone once
/// the run ends, as git for Windows' launcher would leave its inner git otherwise. The bound is armed by the child's
/// own pid file, so it starts only once the child has written it, and no load can end the step before that.
#[test]
fn box_run_ends_the_git_tree_of_a_step_it_bounded() {
    let case = Case::new("box_run_git_bound_tree");
    let (payload, path, parked) = parking_checkout(&case);
    let limit = format!("checkout:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);

    let outcome = run_box_parked(
        &case,
        &payload,
        &path,
        &["--test-box-git-limit", &limit, "--test-box-git-armed-by", &armed],
    );

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    wait_until_gone(parked_pid_ended(&parked));
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A git step the bound ends names, before it ends them, the processes its job still ran: the parked stub's own child,
/// fake-tool, is named with its pid, so a hung step says which process hung. The bound is armed by the child's pid
/// file, as in [`box_run_ends_the_git_tree_of_a_step_it_bounded`], so no load can end the step before the child runs.
#[test]
fn box_run_names_the_processes_a_bounded_git_step_still_ran() {
    let case = Case::new("box_run_git_bound_named");
    let (payload, path, parked) = parking_checkout(&case);
    let limit = format!("checkout:{ARMED_LIMIT_MS}");
    let armed = shown(&parked);

    let outcome = run_box_parked(
        &case,
        &payload,
        &path,
        &["--test-box-git-limit", &limit, "--test-box-git-armed-by", &armed],
    );

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let pid = parked_pid_ended(&parked);
    let named = format!("gate: remote git checkout still ran at its bound: fake-tool.exe pid {pid}, ");
    assert!(outcome.stderr.lines().any(|line| line.starts_with(&named)), "{named}: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// `--test-box-git-long-ms` bounds a long git step no `--test-box-git-limit` names: the parked checkout is ended at
/// that bound, says what it still ran, and the run fails with status 1 before its command. The run's real `fetch`, the
/// one long step before the checkout, is named by `--test-box-git-limit` and keeps that limit in place of the long
/// bound, so no load can end it at the short bound the checkout takes. The case gives the long seam itself, in place
/// of the suite's [`SUITE_GIT_LONG_MS`].
#[test]
fn a_long_git_step_takes_the_test_long_bound() {
    let case = Case::new("box_run_git_long_bound");
    let (payload, path, _parked) = parking_checkout(&case);
    let stop = shown(&case.folder());
    let long = ARMED_LIMIT_MS.to_string();
    let words = [
        "box",
        "--test-heartbeat-ms",
        QUIET_HEARTBEAT_MS,
        "--test-box-root-walk-stop",
        &stop,
        "--test-box-git-long-ms",
        &long,
        "--test-box-git-limit",
        "fetch:600000",
        "run",
    ];
    let mut call = bare_box_call(&case, &words, &self::payload(&payload));
    call.env("PATH", &path);

    let outcome = call.start().finish_read();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = format!("gate: remote checkout failed: git did not answer within {} s", ARMED_LIMIT_MS / 1000);
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    let named = "gate: remote git checkout still ran at its bound: ";
    assert!(outcome.stderr.lines().any(|line| line.starts_with(named)), "{named}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A bound armed by a file waits for that file: the parked checkout runs on past its bound until the case makes the
/// arm file, and only then does the bound end it with its tree. Without the file the bound cannot fire at all, so no
/// load can end the step early, and the one wait here is on the clock the case itself starts.
#[test]
fn a_git_bound_armed_by_a_file_does_not_end_the_step_before_the_file_exists() {
    let case = Case::new("box_run_git_armed");
    let (payload, path, parked) = parking_checkout(&case);
    let armed = case.folder().join("armed");
    let limit = "checkout:200";
    let armed_word = shown(&armed);
    let words = ["box", "--test-box-git-limit", limit, "--test-box-git-armed-by", &armed_word, "run"];
    let mut call = box_call(&case, &words, &self::payload(&payload));
    call.env("PATH", &path);

    let running = call.start();
    let stub = case.folder().join("stub");
    let pid = parked_pid(&running, &stub, &parked);
    let two_seconds = Instant::now() + Duration::from_secs(2);
    running.wait_until("two seconds with the parked step bound by no clock", || Instant::now() >= two_seconds);
    assert!(
        gate_win32::process_start_of(pid).expect("the process can be looked for").is_some(),
        "the parked step ended before its bound's arm file existed: {pid}"
    );

    fs::write(&armed, "").expect("the arm file can be made");
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let bound = "gate: remote checkout failed: git did not answer within 200 ms";
    assert!(outcome.stderr.lines().any(|line| line == bound), "{bound}: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The client closes the box's stderr while the run's checkout parks: the heartbeat's probe finds it gone, the wait ends
/// git's tree, and the box exits 255 as a lost connection does.
#[test]
fn box_run_ends_a_parked_git_step_when_the_client_goes() {
    let case = Case::new("box_run_git_gone");
    let (payload, path, parked) = parking_checkout(&case);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A client gone while the run's `cat-file -e` after the fetch parks ends the run with 255, never read as a snapshot
/// the fetch did not bring.
#[test]
fn box_run_ends_a_parked_cat_file_when_the_client_goes() {
    let case = Case::new("box_run_cat_file_gone");
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(&case, &[("cat-file", Does::Park(&parked))]);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// A client gone while the run's `git grep` of the snapshot's attributes, the LFS listing, parks ends the run with 255,
/// never read as a snapshot that names no LFS filter.
#[test]
fn box_run_ends_a_parked_lfs_listing_when_the_client_goes() {
    let case = Case::new("box_run_listing_gone");
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(&case, &[("grep", Does::Park(&parked))]);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// A client gone while a pnpm run's `check-ignore` of `node_modules` parks ends the run with 255, and no install
/// starts: the gone client is never read as a folder git does not ignore.
#[test]
fn box_run_ends_a_parked_check_ignore_when_the_client_goes() {
    let case = Case::new("box_run_check_ignore_gone");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    stub_git_on(&stub, "check-ignore", &parked);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, ""), stub]);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    assert!(pnpm_calls(&case).is_empty(), "no install and no command: {outcome:?}");
    wait_until_gone(pid);
}

/// After a checkout that failed, a client gone while the clean of the tree's untracked files parks ends the run with
/// 255, not the checkout's status.
#[test]
fn box_run_ends_with_255_when_the_client_goes_during_the_clean_after_a_failed_checkout() {
    let case = Case::new("box_run_clean_gone");
    let parked = case.folder().join("parked");
    // The checkout fails and the tree's grep finds the LFS filter, so the clean runs.
    let rules = [
        ("checkout", Does::Exit(1)),
        ("--untracked", Does::Exit(0)),
        ("clean", Does::Park(&parked)),
    ];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&[], &parked), None);

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// After a checkout that failed, the leftover-LFS check's `git grep` of the tree that does not answer is ended at its
/// bound and says its line, and the run fails with the checkout's own status.
#[test]
fn box_run_says_the_leftover_lfs_check_could_not_run_at_its_bound_before_the_command() {
    let case = Case::new("box_run_lfs_check_bound_before");
    let parked = case.folder().join("parked");
    let rules = [("checkout", Does::Exit(1)), ("--untracked", Does::Park(&parked))];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let outcome = run_box_parked(&case, &payload, &path, &["--test-box-git-limit", "grep:2000"]);

    assert_eq!(outcome.code, Some(1), "the checkout's own status: {outcome:?}");
    let said = lines(&outcome.stderr);
    assert!(
        said.contains(&"gate: remote leftover-LFS check could not run: git did not answer within 2 s"),
        "{outcome:?}"
    );
    assert!(said.contains(&"gate: remote checkout failed (status 1)"), "{outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
}

/// After the command, an `add -A` that failed has the leftover-LFS check's `git grep` of the tree run; one that does
/// not answer is ended at its bound and says its line, and the back commit fails with `add`'s own line.
#[test]
fn box_run_says_the_leftover_lfs_check_could_not_run_at_its_bound_after_the_command() {
    let case = Case::new("box_run_lfs_check_bound_after");
    let parked = case.folder().join("parked");
    let rules = [("-A", Does::Exit(1)), ("--untracked", Does::Park(&parked))];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let outcome = run_box_parked(&case, &payload, &path, &["--test-box-git-limit", "grep:2000"]);

    assert!(outcome.stdout.contains("command-ran"), "the command ran: {outcome:?}");
    let said = lines(&outcome.stderr);
    assert!(
        said.contains(&"gate: remote leftover-LFS check could not run: git did not answer within 2 s"),
        "{outcome:?}"
    );
    assert!(outcome.stderr.contains("add failed (status 1)"), "{outcome:?}");
}

/// A write of the shared bare repository runs on past a gone client to its bound, which ends it with its tree; the run
/// then exits 255 as a lost connection does, not 1 as for a step its bound alone ended. The bound is armed by the file
/// the box makes once it has seen the client gone, so it can only fire after that, whatever the load.
#[test]
fn box_run_exits_255_when_a_bare_write_s_bound_ends_it_after_the_client_went() {
    let case = Case::new("box_run_bare_bound_gone");
    let parked = case.folder().join("parked");
    let gone = case.folder().join("gone");
    let (payload, path) = run_with_git_doing(&case, &[("update-ref", Does::Park(&parked))]);
    let limit = format!("back ref reset:{ARMED_LIMIT_MS}");
    let gone_word = shown(&gone);
    let seams = ["--test-box-git-limit", limit.as_str(), "--test-box-git-armed-by", gone_word.as_str()];

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&seams, &parked), Some(&gone));

    assert_gone_before_the_command(&outcome);
    wait_until_gone(pid);
}

/// A pair run whose second push the bound ends after the client went still deletes every back ref it pushed: the
/// undo's `update-ref -d`, writes of the shared bare repository, start though the client is gone, and the run exits 255.
/// The bound is armed by the file the box makes once it has seen the client gone, so it can only fire after that,
/// whatever the load.
#[test]
fn box_run_undoes_its_pushes_when_the_client_went_during_a_failed_push() {
    let case = Case::new("box_run_undo_after_gone");
    let payload = changing_two_of_three(&case);
    let stub = case.folder().join("stub");
    let parked = case.folder().join("parked");
    let gone = case.folder().join("gone");
    stub_git_doing(&stub, &[("push", Does::ParkSecond(&parked))]);
    let path = path_for_run(&[stub]);
    let limit = format!("push lib:{ARMED_LIMIT_MS}");
    let gone_word = shown(&gone);
    let seams = ["--test-box-git-limit", limit.as_str(), "--test-box-git-armed-by", gone_word.as_str()];

    let (outcome, pid) = run_box_gone_while_parked(&case, &payload, &path, (&seams, &parked), Some(&gone));

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    assert!(!has_ref(&payload, &back), "the main repo's pushed back ref was deleted: {outcome:?}");
    assert!(
        !has_ref_in(&sibling_bare(&payload, "lib"), &back),
        "the sibling's back ref is gone: {outcome:?}"
    );
    wait_until_gone(pid);
}

/// A stop while the run's fetch parks ends the fetch and its tree at once, through the stop signal its wait looks at,
/// and the run fails with status 1 naming the stop, before its command.
#[test]
fn box_run_a_stop_during_a_parked_fetch_ends_it_and_its_tree() {
    let case = Case::new("box_run_stop_fetch");
    let parked = case.folder().join("parked");
    let (payload, path) = run_with_git_doing(&case, &[("fetch", Does::Park(&parked))]);
    let running = start_box_with_path(&case, &payload, Some(&path));
    let stub = case.folder().join("stub");
    let pid = parked_pid(&running, &stub, &parked);

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let line = format!("gate: remote fetch failed: the job {} was stopped", field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|said| said == line), "{line}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    wait_until_gone(pid);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A stop while the run's `update-ref -d` in the bare repository waits lets it run to its end: the write of the shared
/// bare repository is not cut short, and the run then ends for the stop before its command.
#[test]
fn box_run_a_stop_during_a_bare_write_lets_it_run_to_its_end() {
    let case = Case::new("box_run_stop_bare_write");
    let go = case.folder().join("go");
    let (payload, path) = run_with_git_doing(&case, &[("update-ref", Does::WaitFor(&go))]);
    let running = start_box_with_path(&case, &payload, Some(&path));
    wait_until("the back ref reset waits for its go", || go.with_extension("parked").exists());

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let_go(&go);
    let outcome = ended_within(running, PARKED_GIT_GUARD);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert!(
        go.with_extension("ran").exists(),
        "the bare write ran on to its end after the stop: {outcome:?}"
    );
    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let said = stopped_line_for(field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
}

/// The lock files a git step the box ended can leave, which the next run removes before its first git step: the
/// tree's `.git\index.lock`, `.git\HEAD.lock` and `.git\config.lock`, `{Work}.index.lock`, and the key's own back ref's
/// lock in the bare repository.
fn left_locks(payload: &Value) -> [PathBuf; 5] {
    let git_folder = Path::new(field(payload, "Work")).join(".git");
    let gate_back = Path::new(field(payload, "Bare")).join(r"refs\gate-back");
    [
        git_folder.join("index.lock"),
        git_folder.join("HEAD.lock"),
        git_folder.join("config.lock"),
        PathBuf::from(format!("{}.index.lock", field(payload, "Work"))),
        gate_back.join(format!("{}.lock", field(payload, "Key"))),
    ]
}

/// Each lock file an ended git step can leave is removed by the next run before its first git step, which then passes.
#[test]
fn box_run_removes_the_lock_files_an_ended_git_step_left() {
    let case = Case::new("box_run_sweeps_locks");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    for lock in left_locks(&payload) {
        fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
        fs::write(&lock, "").expect("a lock file can be left");
    }

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("command-ran"), "{outcome:?}");
    for lock in left_locks(&payload) {
        assert!(fs::symlink_metadata(&lock).is_err(), "{} was removed: {outcome:?}", lock.display());
    }
}

/// The sweep removes nothing else in the bare repository: its `packed-refs.lock` and another key's back ref lock may
/// be another work folder's run's, and stay.
#[test]
fn box_run_leaves_the_bare_repository_s_other_locks_alone() {
    let case = Case::new("box_run_keeps_bare_locks");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let bare = Path::new(field(&payload, "Bare"));
    let kept = [bare.join("packed-refs.lock"), bare.join(r"refs\gate-back\other.lock")];
    for lock in &kept {
        fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
        fs::write(lock, "").expect("a lock file can be left");
    }

    // The run's own ref writes may refuse while another's lock stands; only what the sweep leaves is looked at.
    let outcome = run_box(&case, &payload);

    for lock in &kept {
        assert!(lock.is_file(), "{} stays: {outcome:?}", lock.display());
    }
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A junction named `index.lock` in the tree's `.git` is removed as itself: the folder it leads to and the file in it
/// stay, and the run passes.
#[test]
fn box_run_removes_a_junction_named_index_lock_without_following_it() {
    let case = Case::new("box_run_sweeps_junction_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let lock = Path::new(field(&payload, "Work")).join(r".git\index.lock");
    let target = canary(&case, "lock-target");
    junction(&lock, &target);

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(fs::symlink_metadata(&lock).is_err(), "the junction was removed: {outcome:?}");
    assert_eq!(
        fs::read_to_string(target.join("keep.txt")).expect("the junction's target keeps its file"),
        "keep"
    );
}

/// A `.git` that is a junction leads the sweep nowhere: the `index.lock` in the folder it leads to stays.
#[test]
fn box_run_leaves_the_index_lock_behind_a_git_junction_alone() {
    let case = Case::new("box_run_sweep_git_junction");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let target = canary(&case, "git-target");
    let held_lock = target.join("index.lock");
    fs::write(&held_lock, "").expect("a lock can be left in the junction's target");
    let git_folder = Path::new(field(&payload, "Work")).join(".git");
    if git_folder.exists() {
        fs::remove_dir_all(&git_folder).expect("the tree's .git can be removed");
    }
    fs::create_dir_all(field(&payload, "Work")).expect("the work folder can be made");
    junction(&git_folder, &target);

    let outcome = run_box(&case, &payload);

    assert!(held_lock.is_file(), "the lock behind the junction stays: {outcome:?}");
    assert_eq!(
        fs::read_to_string(target.join("keep.txt")).expect("the junction's target keeps its file"),
        "keep"
    );
    assert_eq!(
        outcome.code,
        Some(0),
        "the junction is no repository of the tree's, and the run readies one: {outcome:?}"
    );
}

/// A folder where git's `index.lock` goes is no lock git left: the run is refused as a lay-out, and the folder stays.
#[test]
fn box_run_refuses_a_folder_named_index_lock_and_leaves_it() {
    let case = Case::new("box_run_sweep_lock_folder");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let lock = Path::new(field(&payload, "Work")).join(r".git\index.lock");
    fs::create_dir_all(&lock).expect("a folder can be put where the lock goes");
    fs::write(lock.join("inside.txt"), "inside").expect("a file can be put in it");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(outcome.stderr.contains("is a folder where git's lock file goes"), "{outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
    assert!(lock.join("inside.txt").is_file(), "the folder stays whole: {outcome:?}");
}

/// A lock another handle holds open, a live git's or preflight's, is left to it: the sweep neither removes it nor
/// refuses the run for it.
#[test]
fn box_run_leaves_a_lock_another_handle_holds_open() {
    let case = Case::new("box_run_sweep_held_lock");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let lock = PathBuf::from(format!("{}.index.lock", field(&payload, "Work")));
    fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
    let held = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&lock)
        .expect("the lock is made and held with no sharing");

    let outcome = run_box(&case, &payload);
    drop(held);

    assert_ne!(outcome.code, Some(75), "the sweep refuses nothing for a held lock: {outcome:?}");
    assert!(!outcome.stderr.contains("where git's lock file goes"), "{outcome:?}");
    assert!(lock.is_file(), "the held lock stays: {outcome:?}");
}

/// A stop during the command keeps the back commit from starting: the stopped command makes none, so its first step,
/// `add -A`, never runs, it leaves no `{Work}.index.lock` behind, and no sync-back failure is said.
#[test]
fn box_run_after_a_stop_during_the_command_starts_no_back_commit_step() {
    let case = Case::new("box_run_stop_no_back_commit");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "spawn-wait", &go_word, "wait", &go_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let stub = case.folder().join("stub");
    let added = case.folder().join("added");
    stub_git_doing(&stub, &[("-A", Does::Mark(&added))]);
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    wait_until_gone(helper);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert!(
        !outcome.stderr.contains("gate: remote sync-back failed"),
        "a stopped run makes no back commit to fail: {outcome:?}"
    );
    assert!(!added.exists(), "no add was started: {outcome:?}");
    let index_lock = PathBuf::from(format!("{}.index.lock", field(&payload, "Work")));
    assert!(!index_lock.exists(), "no index lock is left: {outcome:?}");
}

/// A bare repository an `init` cut short left with its `objects` and `refs` and the `HEAD.lock` and `config.lock` it
/// was writing, but no `HEAD`, is initialised by the next preflight: the locks are removed first, so `init` does not
/// fail on them.
#[test]
fn preflight_initialises_a_bare_left_with_its_init_s_locks() {
    let case = Case::new("preflight_half_made_bare_locks");
    let folders = Folders::new(&case);
    let bare = Path::new(&folders.bare);
    for folder in ["objects", "refs"] {
        fs::create_dir_all(bare.join(folder)).expect("a half-made bare repository can be made");
    }
    for lock in ["HEAD.lock", "config.lock"] {
        fs::write(bare.join(lock), "").expect("an init's lock can be left");
    }

    let outcome = gate_box(&case, "preflight", &folders.payload(), None);

    passed(&outcome);
    assert!(bare.join("HEAD").is_file(), "the bare repository has its HEAD: {outcome:?}");
}

/// A half-made bare repository beside a lock `{bare}.lock` another process held and let go is readied, and the
/// preflight passes. The `lock_waited` unit tests in `preflight.rs` prove the wait itself.
#[test]
fn a_preflight_readies_a_half_made_bare_beside_a_bare_lock_another_held() {
    let case = Case::new("preflight_half_made_bare_held");
    let folders = Folders::new(&case);
    let bare = Path::new(&folders.bare);
    for folder in ["objects", "refs"] {
        fs::create_dir_all(bare.join(folder)).expect("a half-made bare repository can be made");
    }
    let remote = bare.parent().expect("a bare repository has a folder");
    let held = hold_lock(remote, "k.git.lock");
    let running = box_call(&case, &["box", "preflight"], &folders.payload()).start();
    let work_root = Path::new(&folders.work).parent().expect("a work folder has a folder").to_path_buf();
    wait_until("the preflight making the work root before the bare", || work_root.is_dir());

    drop(held);
    let outcome = running.finish_read();

    passed(&outcome);
    assert!(bare.join("HEAD").is_file(), "the bare repository has its HEAD: {outcome:?}");
}

/// A `git clean` after a failed checkout that exits 255 itself, the client still there, is the clean's own failure:
/// the run ends with the checkout's status, never read as a gone client.
#[test]
fn box_run_a_clean_that_exits_255_is_no_gone_client() {
    let case = Case::new("box_run_clean_255");
    let rules = [("checkout", Does::Exit(1)), ("--untracked", Does::Exit(0)), ("clean", Does::Exit(255))];
    let (payload, path) = run_with_git_doing(&case, &rules);

    let outcome = run_box_parked(&case, &payload, &path, &[]);

    assert_eq!(outcome.code, Some(1), "the checkout's own status: {outcome:?}");
    assert!(outcome.stderr.contains("clean failed (status 255)"), "the clean's own line: {outcome:?}");
}

/// `gate box run` of `payload`, started.
fn start_box(case: &Case, payload: &Value) -> Running {
    box_call(case, &["box", "run"], &self::payload(payload)).start()
}

fn let_go(go: &Path) {
    fs::write(go, "").expect("the go file can be made");
}

/// The pid in the `spawned <pid>` line of `stdout`.
fn spawned_pid(stdout: &str) -> u32 {
    let line = stdout
        .lines()
        .find_map(|line| unstamped(line).text.strip_prefix("spawned "))
        .expect("a spawned line");
    line.parse().expect("the spawned line holds a pid")
}

/// Waits until the process `pid` has ended.
fn wait_until_gone(pid: u32) {
    wait_until(&format!("process {pid} ending"), || {
        gate_win32::process_start_of(pid).expect("the process can be looked for").is_none()
    });
}

/// The seam that gives a held work folder one try, so a case that expects the busy refusal waits for nothing.
const NO_LOCK_WAIT: [&str; 2] = ["--test-box-lock-wait-ms", "0"];

/// The line a box says once when it starts to wait for the work folder `k` another run holds.
const WAITING_FOR_K: &str = "gate: remote waiting for work folder k: another run still holds it";

/// How the line of a box that took the work folder `k` after such a wait begins, before the seconds it waited.
const TOOK_K: &str = "gate: remote took work folder k after ";

/// A beat a waiting box says, unstamped: from the start of its line, whatever comes before it.
const BARE_BEAT: &str = "\ngate-remote-heartbeat: 0";

/// [`run_box`] with one try at the work folder's lock ([`NO_LOCK_WAIT`]).
fn run_box_trying_once(case: &Case, payload: &Value) -> Outcome {
    let [seam, none] = NO_LOCK_WAIT;
    box_call(case, &["box", seam, none, "run"], &self::payload(payload)).finish()
}

/// `gate box <verb>` of `payload`, not yet started, beating every 200 ms while it waits.
fn beating_call(case: &Case, verb: &str, payload: &Value) -> BoxCall {
    let stop = shown(&case.folder());
    let words = ["box", "--test-heartbeat-ms", "200", "--test-box-root-walk-stop", &stop, verb];
    bare_box_call(case, &words, &self::payload(payload))
}

/// The lock of the work folder of `payload`, held by the test until dropped as another run holds it.
fn held_work_lock(payload: &Value) -> fs::File {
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
fn said_starting(outcome: &Outcome, start: &str) -> usize {
    lines(&outcome.stderr).iter().filter(|line| line.starts_with(start)).count()
}

/// A run that finds its work folder held says it waits, beats while it does, and runs once the folder is let go,
/// saying that it took it.
#[test]
fn a_run_behind_a_held_work_lock_waits_then_runs() {
    let case = Case::new("box_run_waits_for_the_folder");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let held = held_work_lock(&payload);

    let running = beating_call(&case, "run", &payload).start();
    running.wait_for_stderr(WAITING_FOR_K);
    running.wait_for_stderr(BARE_BEAT);
    drop(held);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker.exists(), "the command ran: {outcome:?}");
    assert_eq!(said_starting(&outcome, WAITING_FOR_K), 1, "the wait is said once: {outcome:?}");
    assert_eq!(said_starting(&outcome, TOOK_K), 1, "the take is said once: {outcome:?}");
}

#[test]
fn a_client_gone_while_waiting_for_the_work_folder_starts_nothing() {
    let case = Case::new("box_run_wait_client_gone");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let _held = held_work_lock(&payload);

    let (running, stderr) = box_call(&case, &["box", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stderr(WAITING_FOR_K);
    stderr.close();
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(!marker.exists(), "the command never ran: {outcome:?}");
}

#[test]
fn box_run_a_second_run_on_a_held_lock_is_busy() {
    let case = Case::new("box_run_busy");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut held = box_payload(&case, "k", &[FAKE_TOOL, "err", "started", "wait", &go_word]);
    snapshot(&case, &mut held, &[("a.txt", "a\n")]);
    let first = start_box(&case, &held);
    first.wait_for_stderr("started");

    let second = run_box_trying_once(&case, &renamed(&held, 1));

    assert_eq!(second.code, Some(75), "{second:?}");
    assert_eq!(second.stdout, "");
    assert_eq!(
        second.stderr,
        format!("{}\ngate: remote work folder k is busy\n", refused_line(&renamed(&held, 1), "busy"))
    );
    let_go(&go);
    let outcome = first.finish_read();
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    wait_until_closed(Path::new(field(&held, "Lock")));
}

/// Makes the work folder lock of `payload` a plain file last written two days back; that time.
fn lock_written_long_ago(payload: &Value) -> SystemTime {
    let lock = Path::new(field(payload, "Lock"));
    fs::create_dir_all(lock.parent().expect("a lock has a folder")).expect("the lock's folder can be made");
    let long_ago = SystemTime::now() - Duration::from_hours(48);
    let file = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)
        .expect("the lock can be made");
    file.set_modified(long_ago).expect("the lock's last write can be set");
    long_ago
}

/// The last-write time of the file at `path`.
fn modified(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .expect("the file's last write can be read")
}

/// A run writes the lock's last-write time when it takes the lock and again when it lets it go, so the lock ends no
/// older than what the command wrote.
#[test]
fn a_run_stamps_the_work_lock_when_it_takes_and_releases_it() {
    let case = Case::new("box_run_lock_stamped");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let long_ago = lock_written_long_ago(&payload);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let lock = modified(Path::new(field(&payload, "Lock")));
    assert!(lock > long_ago, "the lock was stamped: {outcome:?}");
    assert!(lock >= modified(&marker), "the lock was stamped as the run let it go: {outcome:?}");
}

/// An inputs call takes the lock as a run does, and stamps it.
#[test]
fn an_inputs_call_stamps_the_work_lock() {
    let case = Case::new("box_inputs_lock_stamped");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    payload["Step"] = json!("diff");
    passed(&gate_box(&case, "preflight", &self::payload(&payload), None));
    let long_ago = lock_written_long_ago(&payload);

    let (running, mut stdin) = box_call(&case, &["box", "inputs"], &self::payload(&payload)).start_with_stdin();
    stdin.write_all(b"{\"files\":{}}\n").expect("the manifest can be sent");
    drop(stdin);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        modified(Path::new(field(&payload, "Lock"))) > long_ago,
        "the lock was stamped: {outcome:?}"
    );
}

/// The start marker the box says for the run of `payload` just before its command starts.
fn started_line(payload: &Value) -> String {
    format!("gate-remote-started: {}", field(payload, "Nonce"))
}

/// The status line the box says for a command of `payload`'s run that exited with the whole code `code`.
fn status_said(payload: &Value, code: u32) -> String {
    format!("gate-remote-status: {} {code}", field(payload, "Nonce"))
}

/// The line the box says for the run of `payload` once its command left the tree as the snapshot had it.
fn back_none_said(payload: &Value) -> String {
    gate_wire::back_none_line(field(payload, "Nonce"))
}

/// `stderr` of the run of `payload` past the box's two checkout lines it starts with: its start line, then its done
/// line, whose seconds are a finite number of at least 0.
fn after_checkout<'s>(payload: &Value, stderr: &'s str) -> &'s str {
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

/// `said`, lines of the run of `payload`, without the one line giving its command's peak committed memory, whose figure
/// varies, which comes right before the command's status line.
fn peak_left_out(payload: &Value, said: &str) -> String {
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
    said.split_inclusive('\n').filter(|line| !peak.is_match(line.trim_end())).collect()
}

/// `stderr` of the run of `payload` past the box's checkout start line it starts with, as a checkout that failed says
/// it, with no done line after it.
fn after_checkout_start<'s>(payload: &Value, stderr: &'s str) -> &'s str {
    let start = format!("gate-remote-checkout: {} start\n", field(payload, "Nonce"));
    let rest = stderr.strip_prefix(start.as_str());
    assert!(rest.is_some(), "the checkout's start line comes first: {stderr:?}");
    rest.unwrap_or_default()
}

/// The tag the box says for the run of `payload` just before its human refusal line, refused for `reason`.
fn refused_line(payload: &Value, reason: &str) -> String {
    format!("gate-remote-refused: {} {reason}", field(payload, "Nonce"))
}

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
    let loose_in_17 = || fs::read_dir(bare.join(r"objects\17")).map_or(0, Iterator::count);
    assert_eq!(loose_in_17(), 2, "the bare is due for a gc");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(has_ref(&payload, "refs/gate-back/k"), "the run pushed its back commit: {outcome:?}");
    assert_eq!(loose_in_17(), 2, "no gc packed them: {outcome:?}");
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

/// The test seam that stands in for the trusted Git `bin` folder a routed command's `PATH` starts with, as the suite's
/// boxes run from a folder this user owns.
const GIT_BIN_STAND_IN: &str = "GATE_TEST_BOX_GIT_BIN";

/// The line a preflight says when it finds no trusted Git `bin` for a routed command's `PATH`.
const NO_GIT_BIN: &str = "gate: remote path: Git's bin is not trusted here; bash resolves by the machine PATH";

/// `gate box run` of `payload` with the trusted Git `bin` seam naming `bin` and `PATH` set to `path` when given, to its
/// end.
fn run_box_with_git_bin(case: &Case, payload: &Value, bin: &Path, path: Option<&OsString>) -> Outcome {
    let mut call = box_call(case, &["box", "run"], &self::payload(payload));
    call.env(GIT_BIN_STAND_IN, bin);
    if let Some(path) = path {
        call.env("PATH", path);
    }
    call.finish_read()
}

/// `gate box preflight` of the request line `request` with the trusted Git `bin` seam naming `bin`, to its end.
fn preflight_with_git_bin(case: &Case, request: &str, bin: &Path) -> Outcome {
    let mut call = box_call(case, &["box", "preflight"], request);
    call.env(GIT_BIN_STAND_IN, bin);
    call.finish_read()
}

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

/// The variable naming the file a command reads its ceiling from.
const CEILING_FILE: &str = "GATE_CEILING_FILE";

/// The ceiling reading file of the work folder of `payload`: `{work}.ceiling`.
fn ceiling_record_of(payload: &Value) -> String {
    format!("{}.ceiling", field(payload, "Work"))
}

#[test]
fn box_run_tells_its_command_its_ceiling_file() {
    let case = Case::new("box_run_ceiling_file");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env", CEILING_FILE, "env-file", CEILING_FILE]);
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let mut lines = outcome.stdout.lines();
    assert_eq!(lines.next(), Some(ceiling_record_of(&payload).as_str()), "{outcome:?}");
    let reading: Value = serde_json::from_str(lines.next().expect("the command printed the file")).expect("the reading is JSON");
    assert_eq!(reading["v"], 1, "{reading}");
    assert_eq!(reading["ceiling_s"], 600, "the payload's Timeout: {reading}");
    assert!(reading["adjusted_s"].as_f64().is_some_and(|seconds| seconds >= 0.0), "{reading}");
}

#[test]
fn box_run_removes_its_ceiling_file_when_the_command_ends() {
    let case = Case::new("box_run_ceiling_file_removed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file", CEILING_FILE]);
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.starts_with(r#"{"v":1,"#),
        "the file was there while the command ran: {outcome:?}"
    );
    assert!(!Path::new(&ceiling_record_of(&payload)).exists(), "the reading is removed: {outcome:?}");
}

#[test]
fn box_run_without_a_timeout_gives_its_command_no_ceiling_file() {
    let case = Case::new("box_run_ceiling_file_none");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file", CEILING_FILE]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "env-file: GATE_CEILING_FILE unset\n", "{outcome:?}");
}

#[test]
fn box_run_whose_first_sample_fails_writes_null_adjusted_seconds_at_once() {
    let case = Case::new("box_run_ceiling_file_null");
    // The command starts before the box's first read, so it reads until the null is there; no periodic sample comes
    // within the case, so only the failed first read can write it.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file-null", CEILING_FILE]);
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "600000", "--test-box-sampler-fail", "true"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let reading: Value = serde_json::from_str(outcome.stdout.trim_end()).expect("the reading is JSON");
    assert_eq!(reading["adjusted_s"], Value::Null, "{reading}");
    assert_eq!(reading["ceiling_s"], 600, "{reading}");
}

#[test]
fn box_run_does_not_hand_on_an_inherited_ceiling_file() {
    let case = Case::new("box_run_ceiling_file_inherited");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "env-file", CEILING_FILE]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let mut call = box_call(&case, &["box", "run"], &self::payload(&payload));
    call.command.env(CEILING_FILE, shown(&case.folder().join("parent.ceiling.json")));

    let outcome = call.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "env-file: GATE_CEILING_FILE unset\n", "{outcome:?}");
}

/// The line a gate inside a box run's job says of it.
const IN_BOX_LINE: &str = "gate: inside a routed run; running without a slot on this builder";

/// The words of the built gate's `run` of `command` on a `slot` slot under the ceiling `timeout`, its log `<name>.log`
/// and its state root `<name>-state` in the case's folder, so it never touches the machine's state root or slot names.
fn inner_gate(case: &Case, name: &str, slot: &str, timeout: &str, command: &[String]) -> Vec<String> {
    let folder = case.folder();
    let mut words: Vec<String> = [GATE, "run", "--state-dir"].map(str::to_owned).to_vec();
    words.push(shown(&folder.join(format!("{name}-state"))));
    words.extend(["--slot", slot, "--timeout", timeout, "--log"].map(str::to_owned));
    words.push(shown(&folder.join(format!("{name}.log"))));
    if slot == "critical" {
        words.extend(["--reason", "the box's inner critical run"].map(str::to_owned));
    }
    words.push("--".to_owned());
    words.extend_from_slice(command);
    words
}

/// `words` as owned words.
fn owned(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

/// A box run whose command is `words`, snapshotted, to its end.
fn box_run_of(case: &Case, words: &[String]) -> Outcome {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut payload = box_payload(case, "k", &words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    run_box(case, &payload)
}

/// A box run whose command is the built gate's heavy `run` of `command` under the ceiling `timeout` ([`inner_gate`],
/// named `inner`), to its end.
fn box_run_of_a_gate(case: &Case, timeout: &str, command: &[&str]) -> Outcome {
    box_run_of(case, &inner_gate(case, "inner", "heavy", timeout, &owned(command)))
}

/// The name the box hands its command for the job `job` it created: `Global\` in place of `Local\` when it runs in
/// session 0, as a box of an ssh logon does, else the name as created. The suite and the box it starts share a session.
fn handed(job: &str) -> String {
    match (gate_win32::own_session(), job.strip_prefix(r"Local\")) {
        (Ok(0), Some(rest)) => format!(r"Global\{rest}"),
        _ => job.to_owned(),
    }
}

/// Asserts the gate named `name` ([`inner_gate`]) took no slot: its journal's `take` is of no slot, waited for nothing,
/// as a no-slot run journals it.
fn assert_took_no_slot(case: &Case, name: &str) {
    let journal = fs::read_to_string(case.folder().join(format!("{name}-state")).join("events.jsonl")).expect("the gate wrote its journal");
    let take = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a journal line is JSON"))
        .find(|event| event["event"] == "take")
        .expect("the gate journals its take");
    assert_eq!(take["slots"], json!([]), "{name}'s take of no slot: {take}");
    assert_eq!(take["waitedSeconds"].as_f64(), Some(0.0), "{name} waited for nothing: {take}");
}

#[test]
fn a_gate_started_inside_a_box_run_keeps_its_ceiling_and_takes_no_slot() {
    let case = Case::new("box_inner_gate_ceiling");

    let outcome = box_run_of_a_gate(&case, "1", &[FAKE_TOOL, "sleep", UNTIL_KILLED]);

    assert_eq!(outcome.code, Some(124), "the inner gate's ceiling killed its command: {outcome:?}");
    let stderr: Vec<&str> = outcome.stderr.lines().collect();
    assert!(stderr.contains(&IN_BOX_LINE), "{outcome:?}");
    assert!(
        stderr
            .iter()
            .any(|line| line.starts_with("gate: TIMED OUT after ") || line.starts_with("gate: BACKSTOP: ")),
        "the inner gate's own ceiling kill line: {outcome:?}"
    );
    assert!(
        !stderr.iter().any(|line| line.starts_with("gate: not routed")),
        "the inner gate stays here silently: {outcome:?}"
    );
    assert_took_no_slot(&case, "inner");
}

/// A gate pinned with `--builder` inside a box run is refused as one under a covering parent's slot is: exit 2, said
/// before it readies its log, journals or runs anything.
#[test]
fn a_pinned_gate_inside_a_box_run_is_refused() {
    let case = Case::new("box_inner_gate_pinned");
    let mut words = inner_gate(&case, "inner", "heavy", "120", &owned(&[FAKE_TOOL, "out", "inner ran"]));
    let command = words.iter().position(|word| word == "--").expect("the words have a command");
    words.splice(command..command, ["--builder", "mac-1"].map(str::to_owned));

    let outcome = box_run_of(&case, &words);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    let said = format!("{}{}", outcome.stdout, outcome.stderr);
    assert!(
        said.lines()
            .any(|line| line == "gate: --builder mac-1 cannot route this run: a parent gate's slot covers this gate"),
        "{outcome:?}"
    );
    assert!(!said.contains("inner ran"), "the command never ran: {outcome:?}");
    assert!(!case.folder().join("inner.log").exists(), "the inner gate readied no log");
    assert!(
        !case.folder().join("inner-state").join("events.jsonl").exists(),
        "the inner gate journals nothing"
    );
}

#[test]
fn a_gate_started_inside_a_box_run_passes_its_command_s_status() {
    let case = Case::new("box_inner_gate_passes");

    let outcome = box_run_of_a_gate(&case, "120", &[FAKE_TOOL, "out", "inner ran"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let stderr: Vec<&str> = outcome.stderr.lines().collect();
    assert!(stderr.contains(&IN_BOX_LINE), "{outcome:?}");
    // The box forwards the inner gate's console with the command's output, so the verdict line comes on its stdout.
    assert!(
        outcome.stdout.lines().any(|line| line.starts_with("gate: passed in ")),
        "the inner gate's own verdict: {outcome:?}"
    );
    let log = log_texts(&case.folder().join("inner.log"));
    assert!(log.contains("inner ran"), "{log}");
    assert_took_no_slot(&case, "inner");
}

#[test]
fn a_gate_started_inside_a_box_run_hands_its_command_the_box_names_and_no_marker() {
    let case = Case::new("box_inner_gate_env");
    let command = [FAKE_TOOL, "env", "GATE_SLOT_HELD", "env", "GATE_BOX_JOB", "env", "GATE_BOX_EXE"];
    let words = inner_gate(&case, "inner", "heavy", "120", &owned(&command));
    let words_text: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut payload = box_payload(&case, "k", &words_text);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let log = log_texts(&case.folder().join("inner.log"));
    // The inner gate's own note, said before its command starts, comes first in the log: the command's lines follow.
    let said: Vec<&str> = log.lines().filter(|line| !line.starts_with("gate: ")).take(3).collect();
    assert_eq!(
        said,
        ["fake-tool: GATE_SLOT_HELD is not set", handed(field(&payload, "Job")).as_str(), GATE],
        "no marker, and the box's names unchanged: {log}"
    );
}

#[test]
fn a_gate_two_levels_inside_a_box_run_takes_no_slot_either() {
    let case = Case::new("box_inner_gate_deep");
    let deep = inner_gate(&case, "deep", "heavy", "120", &owned(&[FAKE_TOOL, "out", "deep ran"]));

    let outcome = box_run_of(&case, &inner_gate(&case, "inner", "heavy", "120", &deep));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let inner_log = log_texts(&case.folder().join("inner.log"));
    assert!(
        inner_log.contains(IN_BOX_LINE),
        "the deeper gate said it runs inside the box run: {inner_log}"
    );
    assert!(!inner_log.contains("GATE_BOX_JOB"), "the deeper gate trusted the box job: {inner_log}");
    assert_took_no_slot(&case, "inner");
    assert_took_no_slot(&case, "deep");
}

#[test]
fn a_critical_gate_started_inside_a_box_run_takes_no_slot() {
    let case = Case::new("box_inner_gate_critical");

    let outcome = box_run_of(&case, &inner_gate(&case, "inner", "critical", "120", &owned(&[FAKE_TOOL, "exit", "0"])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.lines().any(|line| line == IN_BOX_LINE), "{outcome:?}");
    assert!(!outcome.stderr.contains("holds the machine"), "no machine taken: {outcome:?}");
    assert_took_no_slot(&case, "inner");
}

#[test]
fn an_alone_critical_gate_started_inside_a_box_run_is_a_usage_error() {
    let case = Case::new("box_inner_gate_alone");
    let mut words = inner_gate(&case, "inner", "critical", "120", &owned(&[FAKE_TOOL, "exit", "0"]));
    let at = words.iter().position(|word| word == "--").expect("the words have a command");
    words.insert(at, "--alone".to_owned());

    let outcome = box_run_of(&case, &words);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: --alone cannot hold the machine alone from inside a gate's command"),
        "{outcome:?}"
    );
    assert!(
        !outcome.stderr.lines().any(|line| line == IN_BOX_LINE),
        "refused before its nesting is said: {outcome:?}"
    );
    assert!(
        !case.folder().join("inner-state").join("events.jsonl").exists(),
        "the refused gate journals nothing"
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

/// `gate box run` of `payload` with the box's `GATE_GODOT_ROOT` the folder `root`, taken out of its environment when
/// there is none, its `PATH` the folders `stubs` first ([`path_for_run`]), and its own `GODOT_PATH` `inherited`, taken
/// out likewise.
fn run_box_with_godot(case: &Case, payload: &Value, root: Option<&Path>, stubs: &[PathBuf], inherited: Option<&str>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_GODOT_ROOT", root);
    } else {
        command.env_remove("GATE_GODOT_ROOT");
    }
    command.env("PATH", path_for_run(stubs));
    if let Some(inherited) = inherited {
        command.env("GODOT_PATH", inherited);
    } else {
        command.env_remove("GODOT_PATH");
    }
    command.finish_read()
}

/// A run payload of `words`, snapshotted, with the `GodotVersion` `version` when given.
fn godot_payload(case: &Case, words: &[&str], version: Option<&str>) -> Value {
    let mut payload = box_payload(case, "k", words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    if let Some(version) = version {
        payload["GodotVersion"] = json!(version);
    }
    payload
}

/// A folder of the case holding a fake `Godot_console.exe` answering `1.1.1`, for the box's `PATH`: what a word the
/// root does not serve resolves to.
fn path_godot(case: &Case) -> PathBuf {
    let stub = case.folder().join("path-godot");
    fake_godot(&stub, "1.1.1.stable.mono.official.p\n");
    stub
}

/// A run with a `GodotVersion` runs a bare Godot console word as the install of that version from a root of two, and
/// the command sees `GODOT_PATH` naming it.
#[test]
fn box_run_runs_the_godot_install_of_the_chosen_version() {
    let case = Case::new("box_run_godot_chosen");
    let root = godot_root(&case);
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    let payload = godot_payload(&case, &["godot_CONSOLE.exe", "--version", "env", "GODOT_PATH"], Some("4.7.2"));

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[path_godot(&case)], None);

    let install = root.join("4.7.2").join("Godot_console.exe");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("4.7.2.stable.mono.official.x\n{}\n", install.display()),
        "{outcome:?}"
    );
    assert!(!root.join("4.3.0").join("ran").exists(), "the other install ran");
}

/// Every command of a run with a `GodotVersion` sees `GODOT_PATH`, whatever its first word, naming the install of that
/// version over the value the box inherited.
#[test]
fn box_run_sets_godot_path_over_an_inherited_one_for_any_command() {
    let case = Case::new("box_run_godot_path_inherited");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    let payload = godot_payload(&case, &[FAKE_TOOL, "env", "GODOT_PATH"], Some("4.7.2"));

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[], Some(r"C:\stale\Godot_console.exe"));

    let install = root.join("4.7.2").join("Godot_console.exe");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", install.display()), "{outcome:?}");
}

/// A run with no `GodotVersion` sets no `GODOT_PATH` and finds a Godot console word on the `PATH`, as any other word,
/// though the root holds an install.
#[test]
fn box_run_without_a_godot_version_sets_no_godot_path_and_reads_the_path() {
    let case = Case::new("box_run_godot_none");
    let root = godot_root(&case);
    fake_godot(&root.join("4.7.2"), "4.7.2.stable.mono.official.x\n");
    let payload = godot_payload(&case, &["Godot_console.exe", "--version", "env", "GODOT_PATH"], None);

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[path_godot(&case)], None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "1.1.1.stable.mono.official.p\nfake-tool: GODOT_PATH is not set\n",
        "{outcome:?}"
    );
    assert!(!root.join("4.7.2").join("ran").exists(), "the root's install ran");
}

/// A Godot console word of a run whose chosen version the root holds no plain install of fails to start, status 127,
/// and nothing runs: neither the Godot the `PATH` holds nor any install behind the root's folder.
fn assert_no_godot_started(outcome: &Outcome, path_godot: &Path) {
    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with("gate: could not start Godot_console.exe")),
        "{outcome:?}"
    );
    assert!(!path_godot.join("ran").exists(), "the Godot on the PATH ran");
}

/// An install of the chosen version behind a junction is never run, and with a root set nothing falls back to the
/// `PATH`: the command fails to start.
#[test]
fn box_run_never_runs_a_godot_install_behind_a_junction() {
    let case = Case::new("box_run_godot_junction");
    let root = godot_root(&case);
    let behind = case.folder().join("behind");
    fake_godot(&behind, "4.7.2.stable.mono.official.x\n");
    junction(&root.join("4.7.2"), &behind);
    let payload = godot_payload(&case, &["Godot_console.exe", "--version"], Some("4.7.2"));
    let path_godot = path_godot(&case);

    let outcome = run_box_with_godot(&case, &payload, Some(&root), std::slice::from_ref(&path_godot), None);

    assert_no_godot_started(&outcome, &path_godot);
    assert!(!behind.join("ran").exists(), "the install behind the junction ran");
}

/// With a root set and no install of the chosen version in it, a Godot console word fails to start rather than run the
/// Godot the `PATH` holds.
#[test]
fn box_run_with_a_root_lacking_the_chosen_godot_never_reads_the_path() {
    let case = Case::new("box_run_godot_missing_install");
    let root = godot_root(&case);
    fake_godot(&root.join("4.3.0"), "4.3.stable.mono.official.y\n");
    let payload = godot_payload(&case, &["Godot_console.exe", "--version"], Some("4.7.2"));
    let path_godot = path_godot(&case);

    let outcome = run_box_with_godot(&case, &payload, Some(&root), std::slice::from_ref(&path_godot), None);

    assert_no_godot_started(&outcome, &path_godot);
    assert!(!root.join("4.3.0").join("ran").exists(), "the other install ran");
}

/// A run with a chosen version for which no Godot program is found anywhere gives its command no `GODOT_PATH` at all,
/// the box's own inherited value removed rather than passed on as if the gate had set it.
#[test]
fn box_run_with_no_godot_found_unsets_an_inherited_godot_path() {
    let case = Case::new("box_run_godot_path_unset");
    let root = godot_root(&case);
    let payload = godot_payload(&case, &[FAKE_TOOL, "env", "GODOT_PATH"], Some("4.7.2"));

    let outcome = run_box_with_godot(&case, &payload, Some(&root), &[], Some(r"C:\stale\Godot_console.exe"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "fake-tool: GODOT_PATH is not set\n", "{outcome:?}");
}

/// With no root, a run with a chosen version finds a Godot console word on the `PATH`, and every command sees
/// `GODOT_PATH` naming the Godot found there, a Godot word's own program or the `PATH`'s `Godot_console.exe`.
#[test]
fn box_run_without_a_root_takes_the_godot_on_the_path() {
    for (name, words, answer) in [
        (
            "box_run_godot_no_root_word",
            &["Godot_console.exe", "--version", "env", "GODOT_PATH"][..],
            "1.1.1.stable.mono.official.p\n",
        ),
        ("box_run_godot_no_root_other", &[FAKE_TOOL, "env", "GODOT_PATH"][..], ""),
    ] {
        let case = Case::new(name);
        let path_godot = path_godot(&case);
        let payload = godot_payload(&case, words, Some("4.7.2"));

        let outcome = run_box_with_godot(&case, &payload, None, std::slice::from_ref(&path_godot), None);

        let found = path_godot.join("Godot_console.exe");
        assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
        assert_eq!(outcome.stdout, format!("{answer}{}\n", found.display()), "{name}: {outcome:?}");
    }
}

/// A `GodotVersion` that is not three runs of digits is refused with the usage line before anything is checked out,
/// as it would be joined into a path.
#[test]
fn box_run_refuses_a_godot_version_that_is_no_version() {
    let case = Case::new("box_run_godot_version_refused");
    let long = "9".repeat(250);
    let long_line = format!("gate: box payload GodotVersion is not a version: '{}…'", "9".repeat(200));
    let refusing = [
        (json!("4.7"), "gate: box payload GodotVersion is not a version: '4.7'".to_owned()),
        (json!("4.7.2.1"), "gate: box payload GodotVersion is not a version: '4.7.2.1'".to_owned()),
        (
            json!(r"..\4.7.2"),
            r"gate: box payload GodotVersion is not a version: '..\4.7.2'".to_owned(),
        ),
        (json!("4.7.x"), "gate: box payload GodotVersion is not a version: '4.7.x'".to_owned()),
        (json!("4..2"), "gate: box payload GodotVersion is not a version: '4..2'".to_owned()),
        (json!(""), "gate: box payload GodotVersion is not a version: ''".to_owned()),
        (
            json!("4.7.2\u{1b}"),
            "gate: box payload GodotVersion is not a version: '4.7.2\\u{1b}'".to_owned(),
        ),
        (json!(4), "gate: box payload GodotVersion is not a version: '4'".to_owned()),
        (json!(long), long_line),
    ];
    let payload = godot_payload(&case, &[FAKE_TOOL, "exit", "0"], None);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);

    for (version, line) in refusing {
        let mut refused = payload.clone();
        refused["GodotVersion"] = version;

        let outcome = run_box(&case, &refused);

        assert_eq!(outcome.code, Some(2), "{line}: {outcome:?}");
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, format!("{line}\n"), "{outcome:?}");
        assert_eq!(work_entries(&payload), laid, "nothing is checked out or run");
    }
}

/// `gate box run` of `payload` with the box's `GATE_UNREAL_ROOT` the folder `root` and its own `UE_ROOT` `inherited`,
/// each taken out of its environment when there is none.
fn run_box_with_unreal(case: &Case, payload: &Value, root: Option<&Path>, inherited: Option<&str>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_UNREAL_ROOT", root);
    } else {
        command.env_remove("GATE_UNREAL_ROOT");
    }
    command.env("PATH", path_for_run(&[]));
    if let Some(inherited) = inherited {
        command.env("UE_ROOT", inherited);
    } else {
        command.env_remove("UE_ROOT");
    }
    command.finish_read()
}

/// A run payload of `words`, snapshotted, with the `UnrealVersion` `version` when given.
fn unreal_payload(case: &Case, words: &[&str], version: Option<&str>) -> Value {
    let mut payload = box_payload(case, "k", words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    if let Some(version) = version {
        payload["UnrealVersion"] = json!(version);
    }
    payload
}

/// A stale `UE_ROOT` the box inherited, which no run's command may see.
const STALE_UE_ROOT: &str = r"C:\stale\UE_5.0";

/// Every command of a run with an `UnrealVersion` sees `UE_ROOT` naming the root's engine of that version, out of a
/// root of two, over the value the box inherited.
#[test]
fn box_run_sets_ue_root_to_the_chosen_unreal_over_an_inherited_one() {
    let case = Case::new("box_run_unreal_chosen");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.7.3"), "5.7.3");
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), Some(STALE_UE_ROOT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", root.join("5.8.0").display()), "{outcome:?}");
}

/// A run with no `UnrealVersion` gives its command no `UE_ROOT`, the box's inherited one removed, though the root
/// holds an engine.
#[test]
fn box_run_without_an_unreal_version_removes_an_inherited_ue_root() {
    let case = Case::new("box_run_unreal_none");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], None);

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), Some(STALE_UE_ROOT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "fake-tool: UE_ROOT is not set\n", "{outcome:?}");
}

/// A name a repo's toolchain manifest `[env]` sets to the chosen engine's root, as the payload's `EngineEnv` names it.
const ENGINE_ENV_NAME: &str = "UE_MCP_TEST_ENGINE_ROOT";

/// A stale value of [`ENGINE_ENV_NAME`] the box inherited, which no run's command may see.
const STALE_ENGINE_ENV: &str = r"C:\stale\engine";

/// `gate box run` of `payload` as [`run_box_with_unreal`] runs it, with no `UE_ROOT` of its own and the stale
/// [`ENGINE_ENV_NAME`] the box inherited.
fn run_box_with_engine_env(case: &Case, payload: &Value, root: Option<&Path>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_UNREAL_ROOT", root);
    } else {
        command.env_remove("GATE_UNREAL_ROOT");
    }
    command.env("PATH", path_for_run(&[]));
    command.env_remove("UE_ROOT");
    command.env(ENGINE_ENV_NAME, STALE_ENGINE_ENV);
    command.finish_read()
}

/// The `EngineEnv` naming [`ENGINE_ENV_NAME`].
fn engine_env() -> Value {
    json!({ ENGINE_ENV_NAME: "unreal" })
}

/// A run whose `EngineEnv` names a variable gives its command that variable naming the chosen engine, the same folder
/// `UE_ROOT` names, over the value the box inherited and over the caller's own `Env` pair for it.
#[test]
fn box_run_sets_an_engine_env_name_to_the_chosen_unreal_over_an_inherited_one() {
    let case = Case::new("box_run_engine_env_chosen");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.7.3"), "5.7.3");
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", ENGINE_ENV_NAME], Some("5.8.0"));
    payload["EngineEnv"] = engine_env();
    payload["Env"] = json!({ ENGINE_ENV_NAME: r"C:\pc\UE_5.8" });

    let outcome = run_box_with_engine_env(&case, &payload, Some(&root));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{}\n", root.join("5.8.0").display()), "{outcome:?}");
}

/// A run with an `EngineEnv` but no `UnrealVersion` gives its command none of the variable, the box's inherited one
/// removed, though the root holds an engine.
#[test]
fn box_run_without_an_unreal_version_removes_an_inherited_engine_env_name() {
    let case = Case::new("box_run_engine_env_none");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.8.0"), "5.8.0");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", ENGINE_ENV_NAME], None);
    payload["EngineEnv"] = engine_env();

    let outcome = run_box_with_engine_env(&case, &payload, Some(&root));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("fake-tool: {ENGINE_ENV_NAME} is not set\n"), "{outcome:?}");
}

/// An `EngineEnv` naming a variable the gate owns is refused with the usage line before anything is checked out.
#[test]
fn box_run_refuses_an_engine_env_name_the_gate_owns() {
    let case = Case::new("box_run_engine_env_refused");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));
    let mut laid = renamed(&payload, 1);
    laid.as_object_mut().expect("the payload is an object").remove("UnrealVersion");
    assert_eq!(run_box(&case, &laid).code, Some(0), "the first run lays the folder out");
    let entries = work_entries(&payload);
    payload["EngineEnv"] = json!({ "UE_ROOT": "unreal" });

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr, "gate: box payload EngineEnv sets UE_ROOT, a name the gate sets or refuses\n",
        "{outcome:?}"
    );
    assert_eq!(work_entries(&payload), entries, "nothing is checked out or run");
}

/// Checks a run whose `UnrealVersion` 5.8.0 did not resolve failed to start, status 127, with the one line saying why
/// `why` and nothing run.
fn assert_unreal_not_resolved(outcome: &Outcome, why: &str) {
    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    let said = format!("gate: could not resolve unreal 5.8.0: {why}");
    assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
}

/// A run whose chosen engine the root does not hold, whose root is unset, or whose engine folder reports another version
/// fails to start, status 127, saying why.
#[test]
fn box_run_with_a_root_lacking_the_chosen_unreal_fails_127_saying_why() {
    let case = Case::new("box_run_unreal_missing");
    let root = unreal_root(&case);
    fake_unreal(&root.join("5.7.3"), "5.7.3");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), Some(STALE_UE_ROOT));

    let file = unreal_build_version(&root.join("5.8.0"));
    assert_unreal_not_resolved(&outcome, &format!("{} is not a file", file.display()));

    let outcome = run_box_with_unreal(&case, &payload, None, Some(STALE_UE_ROOT));

    assert_unreal_not_resolved(&outcome, "GATE_UNREAL_ROOT is not set");

    fake_unreal(&root.join("5.8.0"), "5.7.3");

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    assert_unreal_not_resolved(&outcome, "named 5.8.0 but reports 5.7.3");
}

/// A name a repo's toolchain manifest `[env]` sets to the chosen Blender's `blender.exe`, as `EngineEnv` names it.
const BLENDER_ENV_NAME: &str = "BLENDER_EXE";

/// A stale value of [`BLENDER_ENV_NAME`] the box inherited, which no run's command may see.
const STALE_BLENDER_EXE: &str = r"C:\stale\blender.exe";

/// A run payload of `words`, snapshotted, whose `EngineEnv` names [`BLENDER_ENV_NAME`] as blender, with the
/// `BlenderVersion` `version` when given.
fn blender_payload(case: &Case, words: &[&str], version: Option<&str>) -> Value {
    let mut payload = box_payload(case, "k", words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    if let Some(version) = version {
        payload["BlenderVersion"] = json!(version);
    }
    payload["EngineEnv"] = json!({ BLENDER_ENV_NAME: "blender" });
    payload
}

/// `gate box run` of `payload` with the box's `GATE_BLENDER_ROOT` the folder `root` and its own [`BLENDER_ENV_NAME`]
/// `inherited`, each taken out of its environment when there is none.
fn run_box_with_blender(case: &Case, payload: &Value, root: Option<&Path>, inherited: Option<&str>) -> Outcome {
    let mut command = box_call(case, &["box", "run"], &self::payload(payload));
    if let Some(root) = root {
        command.env("GATE_BLENDER_ROOT", root);
    } else {
        command.env_remove("GATE_BLENDER_ROOT");
    }
    command.env("PATH", path_for_run(&[]));
    if let Some(inherited) = inherited {
        command.env(BLENDER_ENV_NAME, inherited);
    } else {
        command.env_remove(BLENDER_ENV_NAME);
    }
    command.finish_read()
}

/// A run with a `BlenderVersion` gives each blender `EngineEnv` name the `blender.exe` of the root's folder that
/// version meets, out of a root of two, over the value the box inherited.
#[test]
fn box_run_sets_a_blender_engine_env_name_to_the_chosen_blender_exe() {
    let case = Case::new("box_run_blender_chosen");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.1"), "Blender 5.1.0\n");
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n", root.join("Blender 5.2").join("blender.exe").display()),
        "{outcome:?}"
    );
}

/// A run takes the install the probe keeps for its `BlenderVersion`: a folder naming more of the version's parts that
/// holds no `blender.exe` is passed over for one naming fewer that does.
#[test]
fn box_run_takes_the_blender_the_probe_keeps_over_a_broken_folder_naming_more_parts() {
    let case = Case::new("box_run_blender_broken_full");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    fs::create_dir_all(root.join("5.2.2")).expect("the empty folder can be made");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n", root.join("Blender 5.2").join("blender.exe").display()),
        "{outcome:?}"
    );
}

/// A run takes the install the probe keeps for its `BlenderVersion`: a folder naming the version whose `blender.exe`
/// reports another is passed over for one that reports the version.
#[test]
fn box_run_takes_the_blender_the_probe_keeps_over_a_folder_reporting_another_version() {
    let case = Case::new("box_run_blender_misreporting");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    fake_blender(&root.join("5.2.2"), "Blender 5.2.1\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{}\n", root.join("Blender 5.2").join("blender.exe").display()),
        "{outcome:?}"
    );
}

/// A run whose chosen Blender the root holds no folder for, or whose root is unset, fails to start, as a run whose
/// chosen engine does not resolve does, saying why.
#[test]
fn box_run_with_a_root_lacking_the_chosen_blender_fails_saying_why() {
    let case = Case::new("box_run_blender_missing");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.1"), "Blender 5.1.0\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));
    let assert_not_resolved = |outcome: &Outcome, why: &str| {
        assert_eq!(outcome.code, Some(127), "{outcome:?}");
        assert_eq!(outcome.stdout, "", "{outcome:?}");
        let said = format!("gate: could not resolve blender 5.2.2: {why}");
        assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
    };

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_not_resolved(
        &outcome,
        &format!("GATE_BLENDER_ROOT {} holds no folder for blender 5.2.2", root.display()),
    );

    let outcome = run_box_with_blender(&case, &payload, None, Some(STALE_BLENDER_EXE));

    assert_not_resolved(&outcome, "GATE_BLENDER_ROOT is not set");
}

/// A run whose chosen Blender's one matching folder reports another version fails to start, saying that folder's
/// reason rather than that the root holds no folder for it.
#[test]
fn box_run_with_the_one_blender_folder_reporting_another_version_fails_saying_so() {
    let case = Case::new("box_run_blender_one_misreporting");
    let root = blender_root(&case);
    fake_blender(&root.join("5.2.2"), "Blender 5.2.1\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], Some("5.2.2"));

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    let said = "gate: could not resolve blender 5.2.2: named 5.2.2 but reports 5.2.1";
    assert!(outcome.stderr.lines().any(|line| line == said), "{said}: {outcome:?}");
}

/// A run with a blender `EngineEnv` name but no `BlenderVersion` gives its command none of the variable, the box's
/// inherited one removed, though the root holds an install.
#[test]
fn box_run_removes_an_inherited_blender_engine_env_name_with_no_blender_version() {
    let case = Case::new("box_run_blender_none");
    let root = blender_root(&case);
    fake_blender(&root.join("Blender 5.2"), "Blender 5.2.2 LTS\n");
    let payload = blender_payload(&case, &[FAKE_TOOL, "env", BLENDER_ENV_NAME], None);

    let outcome = run_box_with_blender(&case, &payload, Some(&root), Some(STALE_BLENDER_EXE));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("fake-tool: {BLENDER_ENV_NAME} is not set\n"), "{outcome:?}");
}

/// An engine of the chosen version behind a junction is never taken: the run fails to start.
#[test]
fn box_run_never_resolves_an_unreal_behind_a_junction() {
    let case = Case::new("box_run_unreal_junction");
    let root = unreal_root(&case);
    let behind = case.folder().join("behind");
    fake_unreal(&behind, "5.8.0");
    junction(&root.join("5.8.0"), &behind);
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    let linked = root.join("5.8.0");
    let why = format!(
        "cannot read {}: {} is a link or a junction",
        unreal_build_version(&linked).display(),
        linked.display()
    );
    assert_unreal_not_resolved(&outcome, &why);
}

/// A run refuses a root inside its own folders, as the preflight's probe does, though the engine there is plain.
#[test]
fn box_run_refuses_an_unreal_root_overlapping_the_run_s_folders() {
    let case = Case::new("box_run_unreal_root_inside");
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));
    let above = Path::new(field(&payload, "Work"))
        .parent()
        .expect("the work folder has a parent")
        .to_path_buf();
    let root = above.join("unreal");
    fake_unreal(&root.join("5.8.0"), "5.8.0");

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    let why = format!("GATE_UNREAL_ROOT {} overlaps {}, which a run writes", root.display(), above.display());
    assert_unreal_not_resolved(&outcome, &why);
}

/// A run refuses a root that is itself a junction, though the engine behind it is plain.
#[test]
fn box_run_refuses_an_unreal_root_that_is_a_junction() {
    let case = Case::new("box_run_unreal_root_junction");
    let behind = unreal_root(&case);
    fake_unreal(&behind.join("5.8.0"), "5.8.0");
    let root = case.folder().join("linked-root");
    junction(&root, &behind);
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], Some("5.8.0"));

    let outcome = run_box_with_unreal(&case, &payload, Some(&root), None);

    let why = format!("GATE_UNREAL_ROOT {}: {} is a link or a junction", root.display(), root.display());
    assert_unreal_not_resolved(&outcome, &why);
}

/// An `UnrealVersion` that is not three runs of digits is refused with the usage line before anything is checked out,
/// as it would be joined into a path; a null one is no version at all.
#[test]
fn box_run_refuses_an_unreal_version_that_is_no_version() {
    let case = Case::new("box_run_unreal_version_refused");
    let refusing = [
        (json!("5.8"), "gate: box payload UnrealVersion is not a version: '5.8'"),
        (json!("5.8.0.1"), "gate: box payload UnrealVersion is not a version: '5.8.0.1'"),
        (json!(r"..\5.8.0"), r"gate: box payload UnrealVersion is not a version: '..\5.8.0'"),
        (json!("05.8.0"), "gate: box payload UnrealVersion is not a version: '05.8.0'"),
        (json!(""), "gate: box payload UnrealVersion is not a version: ''"),
        (json!(5), "gate: box payload UnrealVersion is not a version: '5'"),
    ];
    let payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], None);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);

    for (version, line) in refusing {
        let mut refused = payload.clone();
        refused["UnrealVersion"] = version;

        let outcome = run_box(&case, &refused);

        assert_eq!(outcome.code, Some(2), "{line}: {outcome:?}");
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, format!("{line}\n"), "{outcome:?}");
        assert_eq!(work_entries(&payload), laid, "nothing is checked out or run");
    }

    let mut null = payload.clone();
    null["UnrealVersion"] = Value::Null;

    let outcome = run_box_with_unreal(&case, &null, None, Some(STALE_UE_ROOT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "fake-tool: UE_ROOT is not set\n", "{outcome:?}");
}

/// `UE_ROOT` is the engine a run resolves, so a caller's value for it is refused as a machine path the builder keeps.
#[test]
fn box_run_refuses_ue_root_as_a_caller_env_pair() {
    let case = Case::new("box_run_ue_root_env");
    let mut payload = unreal_payload(&case, &[FAKE_TOOL, "env", "UE_ROOT"], None);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);
    payload["Env"] = json!({"UE_ROOT": r"C:\x\UE_5.8"});

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr, "gate: box payload Env sets UE_ROOT, a machine path the builder keeps\n",
        "{outcome:?}"
    );
    assert_eq!(work_entries(&payload), laid, "nothing is checked out or run");
}

#[test]
fn box_run_git_runs_no_hook_the_command_wrote() {
    let case = Case::new("box_run_hooks");
    let marker = case.folder().join("marker");
    let hook = format!("#!/bin/sh\necho ran > '{}'\n", shown(&marker).replace('\\', "/"));
    let mut payload = box_payload(&case, "k", &[r".\hooks.cmd"]);
    let script = "@copy /y hooks-src\\pre-push .git\\hooks\\pre-push >nul\r\n\
                  @copy /y hooks-src\\post-checkout .git\\hooks\\post-checkout >nul\r\n\
                  @echo x>new.txt\r\n";
    snapshot(
        &case,
        &mut payload,
        &[("hooks.cmd", script), ("hooks-src/pre-push", &hook), ("hooks-src/post-checkout", &hook)],
    );

    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(has_ref(&payload, "refs/gate-back/k"), "the first run pushed its back commit");
    let second = run_box(&case, &renamed(&payload, 1));

    assert_eq!(second.code, Some(0), "{second:?}");
    let hooks = Path::new(field(&payload, "Work")).join(".git").join("hooks");
    assert!(
        hooks.join("pre-push").exists() && hooks.join("post-checkout").exists(),
        "the command wrote its hooks"
    );
    assert!(!marker.exists(), "no hook ran");
}

#[test]
fn box_run_git_runs_no_hook_written_beside_the_work_folder() {
    let case = Case::new("box_run_hooks_beside");
    let marker = case.folder().join("marker");
    let hook = format!("#!/bin/sh\necho ran > '{}'\n", shown(&marker).replace('\\', "/"));
    let mut payload = box_payload(&case, "k", &[r".\hooks.cmd"]);
    let script = "@mkdir ..\\k.hooks 2>nul\r\n\
                  @copy /y hooks-src\\pre-push ..\\k.hooks\\pre-push >nul\r\n\
                  @echo x>new.txt\r\n";
    snapshot(&case, &mut payload, &[("hooks.cmd", script), ("hooks-src/pre-push", &hook)]);

    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    let second = run_box(&case, &renamed(&payload, 1));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        Path::new(&format!("{}.hooks", field(&payload, "Work"))).join("pre-push").exists(),
        "the command wrote its hook"
    );
    assert!(has_ref(&payload, "refs/gate-back/k"), "the run pushed its back commit");
    assert!(!marker.exists(), "no hook ran");
}

#[test]
fn box_run_refuses_a_work_folder_ending_in_a_separator() {
    let case = Case::new("box_run_work_separator");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let work = format!("{}\\", field(&payload, "Work"));
    payload["Work"] = json!(work);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, format!("gate: box payload Work must not end with a separator: {work}\n"));
}

#[test]
fn box_run_refuses_an_index_or_lock_other_than_the_work_folders() {
    let case = Case::new("box_run_index_lock_refused");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let precious = case.folder().join("precious.txt");
    fs::write(&precious, "keep").expect("the precious file can be written");
    let mut index = payload.clone();
    index["Index"] = json!(shown(&precious));

    let outcome = run_box(&case, &index);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        format!("gate: box payload Index must be {}.index\n", field(&payload, "Work"))
    );
    assert_eq!(fs::read_to_string(&precious).expect("the precious file is read"), "keep");

    let mut lock = payload.clone();
    lock["Lock"] = json!(shown(&case.folder().join("NUL")));

    let outcome = run_box(&case, &lock);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        format!("gate: box payload Lock must be {}.lock\n", field(&payload, "Work"))
    );
}

#[test]
fn box_run_a_failed_sync_back_turns_a_pass_into_status_1() {
    let case = Case::new("box_run_sync_back_failed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    fs::create_dir_all(field(&payload, "Index")).expect("a folder can block the index copy");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome.stderr.lines().any(|line| line.starts_with("gate: remote sync-back failed: ")),
        "{outcome:?}"
    );
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "a back commit that failed says nothing of a command that changed nothing: {outcome:?}"
    );
}

#[test]
fn box_run_a_failed_fetch_exits_with_gits_status() {
    let case = Case::new("box_run_fetch_failed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    passed(&gate_box(&case, "preflight", &self::payload(&payload), None));
    // Well formed, but the fetch fails first, so no commit is ever looked for.
    payload["Snapshot"] = json!("0000000000000000000000000000000000000000");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(128), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.lines().any(|line| line == "gate: remote fetch failed (status 128)"),
        "{outcome:?}"
    );
}

/// A run whose snapshot moves a submodule's gitlink is fetched over the input files the run before left in the
/// submodule's folder: the box's fetch recurses into no submodule, so a folder that holds the client's inputs and has
/// no `.git` is never read as a repository git must fetch.
#[test]
fn box_run_fetches_a_moved_submodule_pin_over_its_input_files() {
    let case = Case::new("box_run_moved_submodule_pin");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    passed(&gate_box(&case, "preflight", &self::payload(&payload), None));
    let first = push_gitlink_snapshot(&case, &payload, "1111111111111111111111111111111111111111");
    payload["Snapshot"] = json!(first);
    let ran = run_box(&case, &payload);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert_eq!(ran.stdout, "ran\n", "{ran:?}");
    let work = field(&payload, "Work");
    let shared = Path::new(&work).join("tools").join("shared");
    fs::create_dir_all(&shared).expect("the submodule's folder can be made");
    fs::write(shared.join("input.txt"), "x").expect("an input file can be written");
    let moved = push_gitlink_snapshot(&case, &payload, "2222222222222222222222222222222222222222");
    payload["Snapshot"] = json!(moved);

    let again = run_box(&case, &payload);

    assert_eq!(again.code, Some(0), "{again:?}");
    assert_eq!(again.stdout, "ran\n", "{again:?}");
    assert!(!again.stderr.lines().any(|line| line.contains("Could not access submodule")), "{again:?}");
}

#[test]
fn box_run_refuses_a_job_name_already_held() {
    let case = Case::new("box_run_job_held");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd"]);
    snapshot(&case, &mut payload, &[("write.cmd", "@echo x>new.txt\r\n")]);
    let _held = Job::create(field(&payload, "Job")).expect("the job is created");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        format!("gate: the job {} already exists; a run's job name must be new\n", field(&payload, "Job"))
    );
    assert!(!Path::new(field(&payload, "Work")).join("new.txt").exists(), "the command did not run");
    assert!(!has_ref(&payload, "refs/gate-back/k"), "no back commit");
}

#[test]
fn box_stop_refuses_a_job_name_not_of_its_work_folder() {
    let case = Case::new("box_stop_foreign_job");
    let go = case.folder().join("go");
    let name = format!(r"Local\gate-job-suite-{}", std::process::id());
    let job = Job::create(&name).expect("the job is created");
    let launch = Launch {
        application: PathBuf::from(FAKE_TOOL),
        command_line: format!("\"{FAKE_TOOL}\" wait \"{}\"", shown(&go)).encode_utf16().collect(),
        directory: case.folder(),
        environment: EnvironmentBlock::new(std::env::vars_os()).expect("the block is built"),
        output: LaunchOutput::Pipes,
        priority: None,
    };
    let held = launch
        .start_suspended()
        .expect("the held command starts")
        .assign_and_resume(&job)
        .expect("it is assigned and resumed");
    let mut payload = box_payload(&case, "k", &[]);
    payload["Job"] = json!(name);

    let outcome = gate_box(&case, "stop", &self::payload(&payload), None);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        format!("gate: box payload Job is not this work folder's job name: {name}\n")
    );
    assert_eq!(held.wait(Duration::ZERO).expect("the held command is looked at"), None, "it lives");
    let_go(&go);
    assert_eq!(held.wait(Duration::from_secs(600)).expect("the held command ends"), Some(0));
}

#[test]
fn box_run_refuses_a_subfolder_the_snapshot_lacks() {
    let case = Case::new("box_run_subfolder_missing");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    payload["Subfolder"] = json!("nope");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        "gate: remote subfolder nope does not exist in the snapshot\n"
    );
}

#[test]
fn box_run_checks_out_the_snapshot_keeping_ignored_files_and_removing_untracked_ones() {
    let case = Case::new("box_run_checkout");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let work = PathBuf::from(field(&payload, "Work"));
    let first = snapshot(&case, &mut payload, &[("a.txt", "a\n"), (".gitignore", "ignored.txt\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), first);
    assert_eq!(fs::read_to_string(work.join("a.txt")).expect("a.txt is checked out"), "a\n");
    assert!(!has_ref(&payload, "refs/gate-back/k"), "an unchanged tree leaves no back ref");

    fs::write(work.join("ignored.txt"), "build output").expect("an ignored file can be written");
    fs::write(work.join("untracked.txt"), "stray").expect("an untracked file can be written");
    let second = snapshot(&case, &mut payload, &[("a.txt", "b\n")]);

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), second);
    assert_eq!(fs::read_to_string(work.join("a.txt")).expect("a.txt is checked out"), "b\n");
    assert!(work.join("ignored.txt").exists(), "an ignored file survives");
    assert!(!work.join("untracked.txt").exists(), "an untracked file is removed");
}

#[test]
fn box_run_says_the_checkout_start_and_done_lines_before_its_start_marker() {
    let case = Case::new("box_run_checkout_lines");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let raw = box_call(&case, &["box", "run"], &self::payload(&payload)).start().finish();
    let outcome = read_back(&raw);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let checkout: Vec<_> = raw
        .stderr
        .lines()
        .map(unstamped)
        .filter(|line| line.text.starts_with("gate-remote-checkout: "))
        .collect();
    assert_eq!(checkout.len(), 2, "{raw:?}");
    assert!(
        checkout.iter().all(|line| line.stamp.is_some() && line.tag == Some(Tag::Gat)),
        "both checkout lines go out on the box's clock, tagged gat: {raw:?}"
    );
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!(
            "{}\nran\n{}\n{}\n",
            started_line(&payload),
            status_said(&payload, 0),
            back_none_said(&payload)
        ),
        "the start and done lines, in order, then the marker, then the command's line, its status, then nothing changed: {outcome:?}"
    );
}

#[test]
fn box_run_passes_the_commands_whole_status() {
    let case = Case::new("box_run_status");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "300"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);
    assert_eq!(outcome.code, Some(300), "{outcome:?}");

    let mut all_ones = renamed(&payload, 1);
    all_ones["Command"] = json!([FAKE_TOOL, "exit", "-1"]);
    let outcome = run_box(&case, &all_ones);
    assert_eq!(outcome.code, Some(-1), "0xFFFFFFFF passes whole: {outcome:?}");
}

#[test]
fn box_run_forwards_each_stream_line_by_line_ending_each_line_lf() {
    let case = Case::new("box_run_forwarding");
    let mut payload = box_payload(
        &case,
        "k",
        &[FAKE_TOOL, "out", "a1", "err", "e1", "out", "a2", "bytes", "620d0a630d640a", "err", "e2"],
    );
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "a1\na2\nb\nc\nd\n", "CR LF and a lone CR each end a line");
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!(
            "{}\ne1\ne2\n{}\n{}\n",
            started_line(&payload),
            status_said(&payload, 0),
            back_none_said(&payload)
        )
    );
}

#[test]
fn box_run_beats_while_a_busy_command_runs() {
    let case = Case::new("box_run_beats");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "started", "burn", &go_word, "exit", "7"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let running = bare_box_call(&case, &["box", "--test-heartbeat-ms", "30", "run"], &self::payload(&payload)).start();
    // Beats come before the command too, and one may slip in between its first line and the watch; of two after that
    // line, the second came a period after the watch began, while the command burned.
    let beats_after_started = |stderr: &str| {
        stderr.split_once("started\n").map_or(0, |(_, after)| {
            after.lines().filter(|line| line.starts_with("gate-remote-heartbeat: ")).count()
        })
    };
    running.wait_for_stderr_where("two heartbeats after the command's first line", |stderr| beats_after_started(stderr) >= 2);
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(7), "the command's own status: {outcome:?}");
    assert_eq!(outcome.stdout, "burning\n", "no heartbeat on stdout: {outcome:?}");
    let beat = Regex::new(r"^gate-remote-heartbeat: \d+$").expect("the pattern compiles");
    let beats: Vec<&str> = outcome.stderr.lines().filter(|line| line.contains("gate-remote-heartbeat")).collect();
    assert!(!beats.is_empty(), "{outcome:?}");
    for line in beats {
        assert!(beat.is_match(line), "a heartbeat is a whole line of its own: {line:?} in {outcome:?}");
    }
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A fake-tool `burn` running outside any job the case owns, which has no time limit of its own: when dropped it
/// writes the go file, then kills the burner and waits for it, so a case that fails cannot leave it burning a core or
/// holding its image in the case folder. A case declares it after its [`Case`], so it drops before the folder goes.
struct Burner {
    child: Child,
    go: PathBuf,
}

impl Drop for Burner {
    fn drop(&mut self) {
        // Best effort on the way out, a failing case's panic included: each step is ended by the next, and a burner
        // that already ended on the go file makes the kill fail harmlessly.
        let _ = fs::write(&self.go, "");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn box_run_beats_while_the_wsl_vm_works_for_a_quiet_wsl_command() {
    let case = Case::new("box_run_beats_wsl_vm");
    let go = case.folder().join("go");
    let stand_ins = case.folder().join("stand-ins");
    fs::create_dir_all(&stand_ins).expect("the stand-ins' folder can be made");
    let vm = stand_ins.join("vmmemWSL");
    fs::copy(FAKE_TOOL, &vm).expect("fake-tool can stand for the WSL VM");
    let wsl = stand_ins.join("wsl.exe");
    fs::copy(FAKE_TOOL, &wsl).expect("fake-tool can stand for wsl.exe");
    let mut burning = Burner {
        child: Command::new(&vm)
            .args(["burn", &shown(&go)])
            .stdout(Stdio::null())
            .spawn()
            .expect("the VM stand-in starts"),
        go: go.clone(),
    };
    wait_until("the VM stand-in listed as the WSL VM", || {
        gate_win32::wsl_vm_cpu().is_ok_and(|cpu| cpu.is_some())
    });
    let mut payload = box_payload(&case, "k", &[&shown(&wsl), "err", "started", "sleep", "600000"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let running = bare_box_call(&case, &["box", "--test-heartbeat-ms", "30", "run"], &self::payload(&payload)).start();
    let beats_after_started = |stderr: &str| {
        stderr.split_once("started\n").map_or(0, |(_, after)| {
            after.lines().filter(|line| line.starts_with("gate-remote-heartbeat: ")).count()
        })
    };
    // A beat or two may slip in before the watch or come of start-up CPU; twenty need the VM's CPU.
    running.wait_for_stderr_where("twenty heartbeats while the quiet wsl command's VM works", |s| {
        beats_after_started(s) >= 20
    });
    drop(running); // its stop-tree ends the box and the sleeping command
    let_go(&go);
    burning.child.wait().expect("the VM stand-in ends once let go");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// How many files the warning case's command writes, each of which makes the back commit's `add -A` warn once.
const WARNED_FILES: usize = 200;

#[test]
fn a_git_warning_is_never_split_by_a_heartbeat() {
    let case = Case::new("box_run_git_warning_whole");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd"]);
    let write = format!("@for /L %%i in (1,1,{WARNED_FILES}) do @echo line>w%%i.txt\r\n");
    snapshot(&case, &mut payload, &[(".gitattributes", "*.txt text eol=lf\n"), ("write.cmd", &write)]);

    let outcome = bare_box_call(&case, &["box", "--test-heartbeat-ms", "1", "run"], &self::payload(&payload)).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let beat = Regex::new(r"^gate-remote-heartbeat: \d+$").expect("the pattern compiles");
    for line in outcome.stderr.lines().filter(|line| line.contains("gate-remote-heartbeat")) {
        assert!(beat.is_match(line), "a heartbeat is a whole line of its own: {line:?} in {outcome:?}");
    }
    let warning = Regex::new(r"^warning: in the working copy of 'w\d+\.txt', CRLF will be replaced by LF the next time Git touches it$")
        .expect("the pattern compiles");
    let warned = outcome.stderr.lines().filter(|line| warning.is_match(line)).count();
    assert_eq!(warned, WARNED_FILES, "each of git's warnings arrives whole: {outcome:?}");
}

/// A live nested gate in the command's job, which the run's end spares, still holds the command's output once the
/// command exits: the box stops reading after the drain and says so, and the run still ends. The spared gate is
/// fake-tool copied as `gate.exe`, whose `spawn-wait` child runs from the same image, since the run's end judges a gate
/// by its image name.
#[test]
fn box_run_stops_reading_output_a_leftover_process_holds_open() {
    let case = Case::new("box_run_drain");
    copy_tool(&case, "gate.exe");
    let gate = shown(&case.folder().join("gate.exe"));
    let never = case.folder().join("never");
    let never_word = shown(&never);
    let mut payload = box_payload(&case, "k", &[&gate, "spawn-wait", &never_word, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);
    // The spared child still waits for a go file no one has written, so its pid is still its own when it is opened.
    let child = StoppableProcess::open(spawned_pid(&outcome.stdout))
        .expect("the spared child is looked for")
        .expect("the spared child still runs");
    let_go(&never);
    // It may be ending on its go file already, which refuses the terminate; the wait below sees it end either way.
    let _ = child.terminate(1);
    let ended = Escapee::exit_code_once_ended(&child);

    assert_eq!(outcome.code, Some(0), "the run still ends: {outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: remote command's output is still held open by a leftover process; stopped reading"),
        "{outcome:?}"
    );
    assert!(ended.is_some(), "the spared child is cleaned up: {outcome:?}");
}

/// Runs `gate box run` of a command that starts a child in its job, a `fake-tool wait` on a go file no one writes until
/// the case ends, holding the command's output open, then exits 0 once the case lets it; `with` is set in the box's
/// environment when given. The box's outcome and the child's exit code once it has ended, `None` while it still runs.
/// The child is opened while the command still runs, so its pid is pinned.
fn run_box_leaving_a_child(case: &Case, with: Option<(&str, &str)>) -> (Outcome, Option<u32>) {
    let (go, proceed) = (case.folder().join("go"), case.folder().join("proceed"));
    let (go_word, proceed_word) = (shown(&go), shown(&proceed));
    let command = [FAKE_TOOL, "spawn-wait", &go_word, "wait", &proceed_word, "exit", "0"];
    let mut payload = box_payload(case, "k", &command);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    let mut box_run = box_call(case, &["box", "run"], &self::payload(&payload));
    if let Some((name, value)) = with {
        box_run.env(name, value);
    }
    let running = box_run.start();
    let pid = spawned_pid(&running.wait_for_stdout("\n"));
    let child = StoppableProcess::open(pid)
        .expect("the child is opened")
        .expect("the child runs: it waits for a go file no one has written");

    let_go(&proceed);
    let outcome = running.finish_read();
    let ended = Escapee::exit_code_once_ended(&child);
    // The child is let go before any assertion, so a failing case leaves no helper waiting.
    let_go(&go);
    (outcome, ended)
}

#[test]
fn box_run_ends_what_the_command_left_in_its_job() {
    let case = Case::new("box_run_ends_leftovers");

    let (outcome, ended) = run_box_leaving_a_child(&case, None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(ended, Some(124), "the box ended the child at the run's end: {outcome:?}");
    assert!(!outcome.stderr.contains("cannot end the run's job"), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("still held open by a leftover process"),
        "the child is ended before the output drains, so it holds nothing open: {outcome:?}"
    );
}

#[test]
fn box_run_that_cannot_resolve_its_state_root_ends_the_whole_job() {
    let case = Case::new("box_run_unresolved_root");

    let (outcome, ended) = run_box_leaving_a_child(&case, Some(("LOCALAPPDATA", "")));

    assert_eq!(outcome.code, Some(0), "the command's status stands: {outcome:?}");
    assert_eq!(ended, Some(124), "the whole job was terminated: {outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == "gate: cannot end the run's job: the box's state root cannot be resolved; ending the whole job"),
        "{outcome:?}"
    );
}

#[test]
fn box_run_a_closed_stdout_pipe_stops_the_job_and_exits_255() {
    let case = Case::new("box_run_closed_stdout");
    let go = case.folder().join("go");
    let never = case.folder().join("never");
    let go_word = shown(&go);
    let never_word = shown(&never);
    let script = format!("@echo x>new.txt\r\n@\"{FAKE_TOOL}\" err started wait \"{go_word}\" out x wait \"{never_word}\"\r\n");
    let mut payload = box_payload(&case, "k", &[r".\run.cmd"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), ("run.cmd", &script)]);

    let running = box_call(&case, &["box", "run"], &self::payload(&payload)).start_with_closed_stdout();
    running.wait_for_stderr("started");
    let_go(&go);

    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote the client closed the connection; stopped job "),
        "{outcome:?}"
    );
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "the command's job is gone: {stopped:?}");
    assert_eq!(stopped.stdout, "", "nothing is left to stop: {stopped:?}");
    assert!(
        Path::new(field(&payload, "Work")).join("new.txt").exists(),
        "the command changed the tree"
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "a lost client gets no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_closed_stderr_pipe_stops_the_job_and_exits_255() {
    let case = Case::new("box_run_closed_stderr");
    let go = case.folder().join("go");
    let never = case.folder().join("never");
    let go_word = shown(&go);
    let never_word = shown(&never);
    let script = format!("@echo x>new.txt\r\n@\"{FAKE_TOOL}\" out started wait \"{go_word}\" err x wait \"{never_word}\"\r\n");
    let mut payload = box_payload(&case, "k", &[r".\run.cmd"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), ("run.cmd", &script)]);

    // Closed once the command runs: every git wait before it probes stderr, so a pipe closed from the start ends the
    // run at its first git step.
    let (running, stderr) = box_call(&case, &["box", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stdout("started");
    stderr.close();
    let_go(&go);

    let outcome = running.finish_read();

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "the command's job is gone: {stopped:?}");
    assert_eq!(stopped.stdout, "", "nothing is left to stop: {stopped:?}");
    assert!(
        Path::new(field(&payload, "Work")).join("new.txt").exists(),
        "the command changed the tree"
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "a lost client gets no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// How long a box whose client is gone may take to end: a hang guard, since the box sees the gone client within a
/// heartbeat period of 200 ms and ends then.
const QUIET_CLIENT_GONE_GUARD: Duration = Duration::from_secs(60);

/// A command that writes nothing more after its first line never finds the closed stderr itself: stderr is closed only
/// once the command runs and is watched, so the heartbeat, which writes no line for a command using no CPU, finds it
/// with its idle probe within a period, and the box stops the command as a forwarded line's failed write would have.
#[test]
fn box_run_a_closed_stderr_pipe_stops_a_quiet_command_and_exits_255() {
    let case = Case::new("box_run_closed_stderr_quiet");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "started", "sleep", "1200000"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let (running, stderr) =
        bare_box_call(&case, &["box", "--test-heartbeat-ms", "200", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stdout("started");
    stderr.close();
    let outcome = ended_within(running, QUIET_CLIENT_GONE_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(outcome.stdout.contains("started"), "the command ran: {outcome:?}");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "the command's job is gone: {stopped:?}");
    assert_eq!(stopped.stdout, "", "nothing is left to stop: {stopped:?}");
    assert!(!has_ref(&payload, "refs/gate-back/k"), "a lost client gets no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A warm-up whose client goes while its command runs ends 255 as any run does, and packs nothing: a warm-up asks for
/// no outputs, and its command's gone end is no pack's.
#[test]
fn box_warm_up_whose_client_goes_packs_nothing() {
    let case = Case::new("box_warm_up_gone");
    let mut payload = box_payload(&case, "k", &[]);
    payload.as_object_mut().expect("the payload is an object").remove("Command");
    payload["WarmCommands"] = json!([[FAKE_TOOL, "write", r"dumps\a.dmp", "dmp", "out", "started", "sleep", "1200000"]]);
    payload["WarmHash"] = json!("5f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0");
    payload["Timeout"] = json!(600);
    snapshot(&case, &mut payload, &[(".gitignore", "dumps/\n")]);

    let (running, stderr) =
        bare_box_call(&case, &["box", "--test-heartbeat-ms", "200", "run"], &self::payload(&payload)).start_with_closable_stderr();
    running.wait_for_stdout("started");
    stderr.close();
    let outcome = ended_within(running, QUIET_CLIENT_GONE_GUARD);

    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    let archive = Path::new(field(&payload, "OutputFolder")).join(format!("k-{}.tar.zst", field(&payload, "Nonce")));
    assert!(!archive.exists(), "a warm-up packs nothing: {outcome:?}");
    assert!(
        !Path::new(&format!("{}.warm", field(&payload, "Work"))).exists(),
        "no warm record: {outcome:?}"
    );
}

#[test]
fn box_run_a_cmd_target_runs_through_cmd_and_what_it_wrote_is_committed_back() {
    let case = Case::new("box_run_back_commit");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd"]);
    let commit = snapshot(&case, &mut payload, &[("write.cmd", "@echo from-cmd\r\n@echo x>new.txt\r\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "from-cmd\n");
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_eq!(
        git(&[&bare, "rev-parse", "refs/gate-back/k^"]),
        commit,
        "the back commit's parent is the snapshot"
    );
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:new.txt"]), "x");
}

/// Readies a commit-stage run of `payload` as the PC sends one: commits `head` in the case's source repository as the
/// PC's HEAD, then stages `staged` over it ([`staged_snapshot`]). The PC's HEAD and the snapshot.
fn commit_stage_snapshot(case: &Case, payload: &mut Value, head: &[(&str, &str)], staged: &[(&str, &str)]) -> (String, String) {
    let head_commit = snapshot(case, payload, head);
    let snapshot_commit = staged_snapshot(case, payload, &head_commit, staged);
    (head_commit, snapshot_commit)
}

/// Makes the main repo of `payload` a commit stage's on the PC's HEAD `head_commit`, the source repository's HEAD, as
/// the PC sends one: pushes it to `refs/gate-head/<key>`, stages `staged` over it and pushes a parentless commit of the
/// staged tree to `refs/gate/<key>`, recorded as the payload's `Snapshot`, with `CommitStage` true and `head_commit`
/// as its `Head`. The snapshot.
fn staged_snapshot(case: &Case, payload: &mut Value, head_commit: &str, staged: &[(&str, &str)]) -> String {
    let source = case.folder().join("source");
    let source = source.to_str().expect("the case folder is Unicode");
    let (bare, key) = (field(payload, "Bare").to_owned(), field(payload, "Key").to_owned());
    git(&["-C", source, "push", "-q", "--force", &bare, &format!("HEAD:refs/gate-head/{key}")]);
    for (name, content) in staged {
        let file = Path::new(source).join(name);
        fs::create_dir_all(file.parent().expect("a file has a folder")).expect("the file's folder can be made");
        fs::write(file, content).expect("a staged file can be written");
    }
    git(&["-C", source, "add", "-A"]);
    let tree = git(&["-C", source, "write-tree"]);
    let mut commit_tree = vec!["-C", source];
    commit_tree.extend(SUITE_IDENTITY);
    commit_tree.extend(["commit-tree", &tree, "-m", "snapshot"]);
    let snapshot_commit = git(&commit_tree);
    git(&[
        "-C",
        source,
        "push",
        "-q",
        "--force",
        &bare,
        &format!("{snapshot_commit}:refs/gate/{key}"),
    ]);
    payload["Snapshot"] = json!(snapshot_commit);
    payload["CommitStage"] = json!(true);
    payload["Head"] = json!(head_commit);
    snapshot_commit
}

/// The identity a suite commit is made with.
const SUITE_IDENTITY: [&str; 4] = ["-c", "user.name=gate suite", "-c", "user.email=suite@example.invalid"];

/// The `refs/gate-head` refs the repository of the tree `tree` holds, one per line; empty when it holds none.
fn gate_head_refs(tree: &str) -> String {
    git(&["-C", tree, "for-each-ref", "refs/gate-head"])
}

#[test]
fn a_commit_stage_run_sees_the_pc_s_head_with_the_snapshot_staged() {
    let case = Case::new("box_run_commit_stage_head");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [
        ("stage.cmd", "@git rev-parse HEAD\r\n@git diff --cached --name-only\r\n"),
        ("a.txt", "a\n"),
    ];
    let staged = [("a.txt", "b\n"), ("s.txt", "s\n")];
    let (head, _) = commit_stage_snapshot(&case, &mut payload, &head, &staged);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        format!("{head}\na.txt\ns.txt\n"),
        "HEAD is the PC's, the staged names are the snapshot's"
    );
    assert_eq!(gate_head_refs(field(&payload, "Work")), "", "no PC head ref stays in the tree");
}

#[test]
fn a_commit_stage_run_resets_to_its_head_whatever_the_head_ref_names() {
    let case = Case::new("box_run_commit_stage_moved_ref");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [("stage.cmd", "@git rev-parse HEAD\r\n"), ("a.txt", "a\n")];
    let (head, _) = commit_stage_snapshot(&case, &mut payload, &head, &[("a.txt", "b\n")]);
    let source = case.folder().join("source");
    let source = source.to_str().expect("the case folder is Unicode");
    let mut later = vec!["-C", source];
    later.extend(SUITE_IDENTITY);
    later.extend(["commit", "-q", "--allow-empty", "-m", "later"]);
    git(&later);
    let moved = format!("HEAD:refs/gate-head/{}", field(&payload, "Key"));
    git(&["-C", source, "push", "-q", "--force", field(&payload, "Bare"), &moved]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{head}\n"), "HEAD is the payload's Head, not the ref's later tip");
    assert_eq!(gate_head_refs(field(&payload, "Work")), "", "no PC head ref stays in the tree");
}

#[test]
fn a_commit_stage_run_s_back_commit_is_parented_on_the_snapshot() {
    let case = Case::new("box_run_commit_stage_back");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [("stage.cmd", "@echo changed>s.txt\r\n@git add s.txt\r\n"), ("a.txt", "a\n")];
    let (_, snapshot) = commit_stage_snapshot(&case, &mut payload, &head, &[("s.txt", "s\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_eq!(
        git(&[&bare, "rev-parse", "refs/gate-back/k^@"]),
        snapshot,
        "the snapshot is the back commit's only parent"
    );
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:s.txt"]), "changed");
}

#[test]
fn a_commit_stage_run_that_changes_nothing_leaves_no_back_commit() {
    let case = Case::new("box_run_commit_stage_unchanged");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("a.txt", "b\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !has_ref(&payload, "refs/gate-back/k"),
        "a tree the command left as the snapshot gets no back commit"
    );
}

#[test]
fn a_commit_stage_run_whose_head_commit_was_not_sent_is_refused_layout_before_its_command() {
    let case = Case::new("box_run_commit_stage_no_head");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("a.txt", "b\n")]);
    payload["Head"] = json!("d".repeat(40));

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    assert_eq!(
        after_checkout_start(&payload, &outcome.stderr),
        format!(
            "{}\ngate: remote commit stage: the PC's HEAD dddddddd was not sent\n",
            refused_line(&payload, "layout")
        )
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "no back commit");
}

/// A `.gate/stage.toml` declaring the one command `words`, each a TOML literal string, with `rest` after it.
fn stage_toml(words: &[&str], rest: &str) -> String {
    let words: Vec<String> = words.iter().map(|word| format!("'{word}'")).collect();
    format!("commands = [[{}]]\n{rest}", words.join(", "))
}

/// Asserts `outcome` is a refusal of the commit stage `payload` before its command: its `said` lines in order, then the
/// tag and its explanatory line together, with no command and no back commit.
fn assert_stage_prep_refused(payload: &Value, outcome: &Outcome, said: &[&str]) {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    let stderr = after_checkout(payload, &outcome.stderr);
    let refusal = format!(
        "{}\ngate: the stage's preparation failed on this builder; the hooks will not run here\n",
        refused_line(payload, "tools")
    );
    let tagged = stderr.find(&refusal);
    assert!(tagged.is_some(), "the tag and its line come together: {stderr:?}");
    let before = lines(stderr.get(..tagged.unwrap_or_default()).unwrap_or_default());
    let mut from = 0;
    for line in said {
        let at = before.iter().skip(from).position(|found| found == line);
        assert!(at.is_some(), "{line:?} is said, in order, before the tag: {stderr:?}");
        from += at.unwrap_or_default() + 1;
    }
    assert!(!stderr.contains(&started_line(payload)), "the command never started: {stderr:?}");
    assert!(!has_ref(payload, "refs/gate-back/k"), "no back commit");
}

#[test]
fn a_commit_stage_runs_the_repo_s_stage_prep_before_its_command() {
    let case = Case::new("box_run_stage_prep");
    let marker = shown(&case.folder().join("prep-marker"));
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let shows_marker = format!("@type \"{marker}\"\r\n");
    let head = [("stage.cmd", shows_marker.as_str()), ("a.txt", "a\n")];
    let prep = stage_toml(&[FAKE_TOOL, "mark", &marker], "");
    commit_stage_snapshot(&case, &mut payload, &head, &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "run\n", "the command read what the preparation wrote");
    let words = format!("{FAKE_TOOL} mark {marker}");
    let said = lines(&outcome.stderr);
    let running = format!("gate: remote stage prep: running {words}");
    let passed = format!("gate: remote stage prep: {words} passed in ");
    let start = started_line(&payload);
    let running = said.iter().position(|line| *line == running);
    let passed = said
        .iter()
        .position(|line| line.strip_prefix(passed.as_str()).is_some_and(|rest| rest.ends_with(" s")));
    let started = said.iter().position(|line| *line == start);
    assert!(
        matches!((running, passed, started), (Some(running), Some(passed), Some(started)) if running < passed && passed < started),
        "running, then passed, then the start marker: {outcome:?}"
    );
    assert_eq!(
        lines_starting(&outcome, "gate-remote-status:"),
        [status_said(&payload, 0)],
        "the run's command's status line alone; the stage preparation says none: {outcome:?}"
    );
    let _ = peak_commit_said(&outcome, &payload);
}

#[test]
fn a_commit_stage_whose_stage_prep_fails_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_fails");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = format!("gate: remote stage prep failed: {FAKE_TOOL} exit 3 exited 3");
    assert_stage_prep_refused(&payload, &outcome, &[&failed]);
    assert!(!command_record(&payload).exists(), "a prep that exited leaves no record: {outcome:?}");
}

#[test]
fn a_stage_prep_that_cannot_start_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_no_program");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&["no-such-program-of-a-stage-prep"], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = "gate: remote stage prep failed: no-such-program-of-a-stage-prep could not start (status 127)";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

#[test]
fn a_stage_prep_stops_at_its_first_failing_command() {
    let case = Case::new("box_run_stage_prep_first_fails");
    let second = case.folder().join("second");
    let word = shown(&second);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = format!("commands = [['{FAKE_TOOL}', 'exit', '3'], ['{FAKE_TOOL}', 'mark', '{word}']]\n");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = format!("gate: remote stage prep failed: {FAKE_TOOL} exit 3 exited 3");
    assert_stage_prep_refused(&payload, &outcome, &[&failed]);
    assert!(!second.exists(), "the second command never ran: {outcome:?}");
}

#[test]
fn a_stage_prep_says_no_start_marker_before_a_refusal() {
    let case = Case::new("box_run_stage_prep_no_marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let marker = started_line(&payload);
    assert!(!outcome.stdout.contains(&marker), "{outcome:?}");
    assert!(!outcome.stderr.contains(&marker), "{outcome:?}");
}

/// The run of a stage whose preparation is the one command `words`, with `a.txt` in the snapshot.
fn stage_prep_changing(case: &Case, words: &[&str]) -> (Value, Outcome) {
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(words, "");
    commit_stage_snapshot(case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);
    let outcome = run_box(case, &payload);
    (payload, outcome)
}

#[test]
fn a_stage_prep_that_changes_a_tracked_file_in_the_tree_is_refused() {
    let case = Case::new("box_run_stage_prep_tracked");
    let (payload, outcome) = stage_prep_changing(&case, &[FAKE_TOOL, "write", "a.txt", "changed"]);

    let failed = "gate: remote stage prep failed: it changed 1 file(s) in the tree, first a.txt";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

#[test]
fn a_stage_prep_that_adds_an_untracked_file_in_the_tree_is_refused() {
    let case = Case::new("box_run_stage_prep_untracked");
    let (payload, outcome) = stage_prep_changing(&case, &[FAKE_TOOL, "write", "new.txt", "new"]);

    let failed = "gate: remote stage prep failed: it changed 1 file(s) in the tree, first new.txt";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

#[test]
fn a_stage_prep_may_write_ignored_files() {
    let case = Case::new("box_run_stage_prep_ignored");
    let mut payload = box_payload(&case, "k", &[r".\stage.cmd"]);
    let head = [(".gitignore", "obj/\n"), ("stage.cmd", "@type obj\\made.txt\r\n")];
    let prep = stage_toml(&[FAKE_TOOL, "write", "obj/made.txt", "kept"], "");
    commit_stage_snapshot(&case, &mut payload, &head, &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "kept\n", "the ignored file reached the command");
}

/// A stop ends the run: the PC must not take it for a failed preparation and run the hooks itself.
#[test]
fn a_stop_during_a_stage_prep_ends_the_run_with_no_refusal() {
    let case = Case::new("box_run_stage_prep_stopped");
    let never = shown(&case.folder().join("never"));
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "spawn-wait", &never, "wait", &never], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);
    let running = start_box(&case, &payload);
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    wait_until_gone(helper);
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate-remote-refused:"), "{outcome:?}");
    assert!(!outcome.stderr.contains("stage prep failed"), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran\n"), "the command never ran: {outcome:?}");
}

#[test]
fn a_commit_stage_with_a_bad_stage_toml_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_bad_file");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let staged = [(".gate/stage.toml", "commands = [[]]\nextra = 1\n")];
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &staged);

    let outcome = run_box(&case, &payload);

    assert_stage_prep_refused(
        &payload,
        &outcome,
        &[
            "gate: remote stage prep failed: .gate/stage.toml: commands[0] is empty",
            "gate: remote stage prep failed: .gate/stage.toml: extra is not a key (commands, timeout)",
        ],
    );
}

#[test]
fn a_commit_stage_with_git_in_stage_toml_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_git");
    let marker = case.folder().join("made-by-git");
    let word = shown(&marker);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&["git", "init", "-q", &word], "");
    commit_stage_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = "gate: remote stage prep failed: .gate/stage.toml: command 1 starts with git, which a routed run never sends";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
    assert!(!marker.exists(), "git never ran: {outcome:?}");
}

#[test]
fn an_ordinary_run_never_reads_stage_toml() {
    let case = Case::new("box_run_stage_prep_ordinary");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    snapshot(&case, &mut payload, &[("a.txt", "a\n"), (".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "ran\n");
    assert!(!outcome.stderr.contains("stage prep"), "{outcome:?}");
}

#[test]
fn a_prek_run_naming_its_files_runs_the_repo_s_stage_prep_before_its_command() {
    let case = Case::new("box_run_stage_prep_prek");
    let marker = shown(&case.folder().join("prep-marker"));
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run", "--all-files"]);
    let shows_marker = format!("@type \"{marker}\"\r\n");
    let prep = stage_toml(&[FAKE_TOOL, "mark", &marker], "");
    snapshot(
        &case,
        &mut payload,
        &[("prek.cmd", shows_marker.as_str()), ("a.txt", "a\n"), (".gate/stage.toml", &prep)],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "run\n", "the command read what the preparation wrote");
    let words = format!("{FAKE_TOOL} mark {marker}");
    let said = lines(&outcome.stderr);
    let running = format!("gate: remote stage prep: running {words}");
    let passed = format!("gate: remote stage prep: {words} passed in ");
    let start = started_line(&payload);
    let running = said.iter().position(|line| *line == running);
    let passed = said
        .iter()
        .position(|line| line.strip_prefix(passed.as_str()).is_some_and(|rest| rest.ends_with(" s")));
    let started = said.iter().position(|line| *line == start);
    assert!(
        matches!((running, passed, started), (Some(running), Some(passed), Some(started)) if running < passed && passed < started),
        "running, then passed, then the start marker: {outcome:?}"
    );
}

#[test]
fn a_prek_run_naming_its_files_whose_stage_prep_fails_is_refused_before_its_command() {
    let case = Case::new("box_run_stage_prep_prek_fails");
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run", "--all-files"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    snapshot(
        &case,
        &mut payload,
        &[("prek.cmd", "@exit /b 0\r\n"), ("a.txt", "a\n"), (".gate/stage.toml", &prep)],
    );

    let outcome = run_box(&case, &payload);

    let failed = format!("gate: remote stage prep failed: {FAKE_TOOL} exit 3 exited 3");
    assert_stage_prep_refused(&payload, &outcome, &[&failed]);
}

#[test]
fn a_prek_run_naming_no_files_never_reads_stage_toml() {
    let case = Case::new("box_run_stage_prep_prek_no_files");
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run"]);
    let prep = stage_toml(&[FAKE_TOOL, "exit", "3"], "");
    snapshot(
        &case,
        &mut payload,
        &[("prek.cmd", "@exit /b 0\r\n"), ("a.txt", "a\n"), (".gate/stage.toml", &prep)],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("stage prep"), "{outcome:?}");
}

#[test]
fn a_prek_run_from_a_subfolder_runs_the_root_s_stage_prep_in_the_root() {
    let case = Case::new("box_run_stage_prep_prek_subfolder");
    let marker = shown(&case.folder().join("prep-marker"));
    let mut payload = box_payload(&case, "k", &[r".\prek.cmd", "run", "--all-files"]);
    payload["Subfolder"] = json!("web");
    let stage = format!("@cd>\"{marker}\"\r\n");
    let shows_marker = format!("@type \"{marker}\"\r\n");
    let prep = stage_toml(&[r".\stage.cmd"], "");
    snapshot(
        &case,
        &mut payload,
        &[
            ("web/prek.cmd", shows_marker.as_str()),
            ("stage.cmd", stage.as_str()),
            (".gate/stage.toml", &prep),
        ],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.trim().eq_ignore_ascii_case(field(&payload, "Work")),
        "the preparation ran in the main repo's tree: {outcome:?}"
    );
}

/// Runs a stage whose preparation waits for a file nothing makes under `rest` of its `.gate/stage.toml` and `timeout`
/// of the run, the box's clock running with wall time; the payload, the outcome and the preparation's words.
fn stage_prep_killed(case: &Case, rest: &str, timeout: Option<u64>) -> (Value, Outcome, String) {
    let never = shown(&case.folder().join("never"));
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "ran"]);
    if let Some(timeout) = timeout {
        payload["Timeout"] = json!(timeout);
    }
    let prep = stage_toml(&[FAKE_TOOL, "wait", &never], rest);
    commit_stage_snapshot(case, &mut payload, &[("a.txt", "a\n")], &[(".gate/stage.toml", &prep)]);
    let outcome = run_box_with_seams(case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);
    (payload, outcome, format!("{FAKE_TOOL} wait {never}"))
}

/// The box's own budget ends the preparation; the step it runs would wait far longer for a file nothing makes.
#[test]
fn a_stage_prep_past_its_timeout_is_refused() {
    let case = Case::new("box_run_stage_prep_timeout");
    let (payload, outcome, words) = stage_prep_killed(&case, "timeout = 1\n", None);

    let past = format!("gate: remote stage prep failed: {words} ran past its budget of 1 s");
    assert_stage_prep_refused(&payload, &outcome, &[&past]);
    assert!(
        lines_starting(&outcome, "gate-remote-killed:").is_empty(),
        "no kill tag before the refusal: {outcome:?}"
    );
}

#[test]
fn a_killed_stage_prep_leaves_the_interrupted_record() {
    let case = Case::new("box_run_stage_prep_record");
    let (payload, outcome, _) = stage_prep_killed(&case, "timeout = 1\n", None);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(command_record(&payload).exists(), "the next run clears what it left: {outcome:?}");
}

#[test]
fn a_stage_prep_budget_is_a_third_of_the_run_s_ceiling() {
    let case = Case::new("box_run_stage_prep_third");
    let (payload, outcome, words) = stage_prep_killed(&case, "timeout = 600\n", Some(3));

    let past = format!("gate: remote stage prep failed: {words} ran past its budget of 1 s");
    assert_stage_prep_refused(&payload, &outcome, &[&past]);
}

#[test]
fn a_commit_stage_pair_run_resets_only_the_main_repo() {
    let case = Case::new("box_run_commit_stage_pair");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", lib)]);
    staged_snapshot(&case, &mut payload, &commits[0], &[("a.txt", "b\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let app = pair_tree(&payload, "app");
    assert_eq!(git(&["-C", &app, "rev-parse", "HEAD"]), commits[0], "the main repo's HEAD is the PC's");
    assert_eq!(
        git(&["-C", &pair_tree(&payload, "lib"), "rev-parse", "HEAD"]),
        commits[1],
        "the sibling's HEAD stays its snapshot"
    );
    assert_eq!(gate_head_refs(&app), "", "no PC head ref stays in the main repo's tree");
}

#[test]
fn a_stage_prep_that_changes_a_sibling_tree_is_refused() {
    let case = Case::new("box_run_stage_prep_sibling");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", lib)]);
    let prep = stage_toml(&[FAKE_TOOL, "write", "../lib/b.txt", "changed"], "");
    staged_snapshot(&case, &mut payload, &commits[0], &[(".gate/stage.toml", &prep)]);

    let outcome = run_box(&case, &payload);

    let failed = "gate: remote stage prep failed: it changed 1 file(s) in the tree, first ../lib/b.txt";
    assert_stage_prep_refused(&payload, &outcome, &[failed]);
}

/// git in a case's command script, with an identity and no signing.
const SCRIPT_GIT: &str = "@git -c user.name=suite -c user.email=suite@example.invalid -c commit.gpgsign=false";

/// Runs `script` as the routed command over a snapshot holding it and `a.txt`; the payload, the snapshot and the
/// outcome, checked to have passed.
fn ran_script(case: &Case, script: &str) -> (Value, String, Outcome) {
    let mut payload = box_payload(case, "k", &[r".\move.cmd"]);
    let snapshot = snapshot(case, &mut payload, &[("move.cmd", script), ("a.txt", "a\n")]);
    let outcome = run_box(case, &payload);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    (payload, snapshot, outcome)
}

/// Whether the run of `outcome` said exactly the line `line` on stderr.
fn said_line(outcome: &Outcome, line: &str) -> bool {
    outcome.stderr.lines().any(|said| said == line)
}

#[test]
fn a_command_that_commits_and_leaves_more_brings_all_of_it_back() {
    let case = Case::new("box_run_commit_and_more_back");
    let script = format!("@echo changed>a.txt\r\n@git add a.txt\r\n{SCRIPT_GIT} commit -q --no-verify -m moved\r\n@echo x>new.txt\r\n");

    let (payload, snapshot, outcome) = ran_script(&case, &script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_eq!(
        git(&[&bare, "rev-parse", "refs/gate-back/k^@"]),
        snapshot,
        "the back commit's only parent is the snapshot"
    );
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:a.txt"]), "changed");
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:new.txt"]), "x");
    assert!(said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
}

#[test]
fn a_command_that_commits_everything_brings_it_back() {
    let case = Case::new("box_run_commit_all_back");
    let script = format!("@echo changed>a.txt\r\n@echo x>new.txt\r\n@git add -A\r\n{SCRIPT_GIT} commit -q --no-verify -m all\r\n");

    let (payload, snapshot, outcome) = ran_script(&case, &script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert!(has_ref(&payload, "refs/gate-back/k"), "a back commit: {outcome:?}");
    assert_eq!(git(&[&bare, "rev-parse", "refs/gate-back/k^@"]), snapshot);
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:a.txt"]), "changed");
    assert_eq!(git(&[&bare, "show", "refs/gate-back/k:new.txt"]), "x");
    assert!(said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
}

#[test]
fn a_command_that_commits_and_reverts_brings_nothing_back() {
    let case = Case::new("box_run_commit_revert_back");
    let script = format!("@echo changed>a.txt\r\n{SCRIPT_GIT} commit -q --no-verify -am moved\r\n{SCRIPT_GIT} revert --no-edit HEAD >nul\r\n");

    let (payload, _, outcome) = ran_script(&case, &script);

    assert!(!has_ref(&payload, "refs/gate-back/k"), "no back commit: {outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_left_line(None)), "{outcome:?}");
}

#[test]
fn a_command_that_leaves_another_commit_says_its_changes_stay() {
    let case = Case::new("box_run_other_commit_back");
    let script = format!("@git checkout -q --orphan other\r\n@echo other>a.txt\r\n@git add -A\r\n{SCRIPT_GIT} commit -q --no-verify -m other\r\n");

    let (payload, snapshot, outcome) = ran_script(&case, &script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_ne!(git(&[&bare, "rev-parse", "refs/gate-back/k^@"]), snapshot, "not made on the snapshot");
    assert!(said_line(&outcome, &gate_wire::back_left_line(None)), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(None)), "{outcome:?}");
}

#[test]
fn a_command_on_an_unborn_branch_gets_a_back_commit_with_no_parent() {
    let case = Case::new("box_run_unborn_back");
    let script = "@git checkout -q --orphan other\r\n@echo changed>a.txt\r\n";

    let (payload, _, outcome) = ran_script(&case, script);

    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert!(has_ref(&payload, "refs/gate-back/k"), "a back commit: {outcome:?}");
    assert_eq!(git(&[&bare, "rev-parse", "refs/gate-back/k^@"]), "", "it has no parent");
    assert!(said_line(&outcome, &gate_wire::back_left_line(None)), "{outcome:?}");
    assert!(!said_line(&outcome, &back_none_said(&payload)), "{outcome:?}");
}

/// Runs `script` as the routed command of the pair `app` and `lib`, `app` holding it and `lib` holding `b.txt`; the
/// payload, the snapshots (the main first) and the outcome, checked to have passed.
fn ran_pair_script(case: &Case, script: &str) -> (Value, Vec<String>, Outcome) {
    let mut payload = pair_payload(case, &["lib"], &[r".\move.cmd"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(case, &mut payload, &[("move.cmd", script)], &[("lib", lib)]);
    let outcome = run_box(case, &payload);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    (payload, commits, outcome)
}

#[test]
fn a_pair_run_whose_sibling_is_left_unborn_still_names_both_back_commits() {
    let case = Case::new("box_run_pair_sibling_unborn");
    let script = "@echo x>new.txt\r\n@git -C ..\\lib checkout -q --orphan other\r\n@echo y>..\\lib\\made.txt\r\n";

    let (payload, _, outcome) = ran_pair_script(&case, script);

    let back = format!("refs/gate-back/{PAIR_KEY}");
    let app = format!("--git-dir={}", field(&payload, "Bare"));
    let lib = format!("--git-dir={}", sibling_bare(&payload, "lib"));
    let lib_back = git(&[&lib, "rev-parse", &back]);
    let app_back = git(&[&app, "rev-parse", &back]);
    let named = gate_wire::back_commits_line(&[("app", Some(&app_back)), ("lib", Some(&lib_back))]);
    assert!(said_line(&outcome, &named), "{outcome:?}");
    assert_eq!(git(&[&lib, "rev-parse", &format!("{back}^@")]), "", "the sibling's has no parent");
    assert!(said_line(&outcome, &gate_wire::back_left_line(Some("lib"))), "{outcome:?}");
}

#[test]
fn a_pair_run_with_one_repo_left_elsewhere_says_only_that_line() {
    let case = Case::new("box_run_pair_one_left");
    let script = format!(
        "@echo changed>move.txt\r\n@git add move.txt\r\n{SCRIPT_GIT} commit -q --no-verify -m app\r\n\
         @git -C ..\\lib checkout -q --orphan other\r\n@echo y>..\\lib\\b.txt\r\n@git -C ..\\lib add -A\r\n\
         {SCRIPT_GIT} -C ..\\lib commit -q --no-verify -m lib\r\n"
    );

    let (_, _, outcome) = ran_pair_script(&case, &script);

    assert!(said_line(&outcome, &gate_wire::back_left_line(Some("lib"))), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_left_line(Some("app"))), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(Some("app"))), "{outcome:?}");
}

#[test]
fn a_pair_run_whose_sibling_commits_everything_brings_both_back() {
    let case = Case::new("box_run_pair_sibling_commits");
    let mut payload = pair_payload(&case, &["lib"], &[r".\move.cmd"]);
    let script =
        format!("@echo x>new.txt\r\n@echo y>..\\lib\\made.txt\r\n@git -C ..\\lib add -A\r\n{SCRIPT_GIT} -C ..\\lib commit -q --no-verify -m lib\r\n");
    let lib: &[(&str, &str)] = &[("b.txt", "b\n")];
    let commits = pair_snapshot(&case, &mut payload, &[("move.cmd", &script)], &[("lib", lib)]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let parents = format!("refs/gate-back/{PAIR_KEY}^@");
    let app = format!("--git-dir={}", field(&payload, "Bare"));
    let lib = format!("--git-dir={}", sibling_bare(&payload, "lib"));
    assert_eq!(git(&[&app, "rev-parse", &parents]), commits[0]);
    assert_eq!(git(&[&lib, "rev-parse", &parents]), commits[1]);
    assert_eq!(git(&[&lib, "show", &format!("refs/gate-back/{PAIR_KEY}:made.txt")]), "y");
    assert!(said_line(&outcome, &gate_wire::back_uncommitted_line(Some("lib"))), "{outcome:?}");
    assert!(!said_line(&outcome, &gate_wire::back_uncommitted_line(Some("app"))), "{outcome:?}");
}

#[test]
fn box_run_refuses_a_batch_word_cmd_would_expand() {
    let case = Case::new("box_run_batch_refusal");
    let mut payload = box_payload(&case, "k", &[r".\write.cmd", "%PATH%"]);
    snapshot(&case, &mut payload, &[("write.cmd", "@echo x>new.txt\r\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        "gate: a .cmd or .bat command cannot take a word holding a line break or a %NAME% cmd.exe would expand: %PATH%\n"
    );
    assert!(!Path::new(field(&payload, "Work")).join("new.txt").exists(), "the command did not run");
}

#[test]
fn box_run_an_unknown_program_exits_127() {
    let case = Case::new("box_run_unknown_program");
    let mut payload = box_payload(&case, "k", &["gate-suite-no-such-program"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(127), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        format!("gate: could not start gate-suite-no-such-program: {}\n", gate_win32::win32_message(2))
    );
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "a command that never started did not leave the tree unchanged: {outcome:?}"
    );
}

/// A bare name holding a dot that is not a `PATHEXT` extension, the shape a versioned Godot exe's derived name has, is
/// found on the box's `PATH` as `<name>.exe`.
#[test]
fn box_run_finds_a_dotted_bare_name_with_exe_appended() {
    let case = Case::new("box_run_dotted_bare_name");
    copy_tool(&case, "fake.tool.v1.exe");
    let mut payload = box_payload(&case, "k", &["fake.tool.v1", "out", "ran", "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[case.folder()])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
}

/// Whether `line` is the box's line for a command it could not give a UTF-8 console, whatever the reason.
fn is_console_fallback(line: &str) -> bool {
    line.strip_prefix("gate: remote could not give the command a UTF-8 console (")
        .and_then(|rest| rest.strip_suffix("); running it on the box's default code page"))
        .is_some_and(|reason| !reason.is_empty())
}

/// The fake-tool `mark` file at `path`, empty when no run marked it.
fn marks(path: &Path) -> String {
    let text = fs::read_to_string(path);
    if matches!(&text, Err(error) if error.kind() == std::io::ErrorKind::NotFound) {
        return String::new();
    }
    text.expect("the mark file can be read")
}

#[test]
fn box_run_gives_the_command_a_utf8_console() {
    let case = Case::new("box_run_utf8_console");
    let mut payload = box_payload(&case, "k", &["cmd", "/d", "/c", "chcp"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "Active code page: 65001\n", "{outcome:?}");
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&payload), status_said(&payload, 0), back_none_said(&payload)),
        "the marker, no fallback, its status, and the command changed nothing: {outcome:?}"
    );

    let mut bytes = renamed(&payload, 1);
    bytes["Command"] = json!([FAKE_TOOL, "bytes", "c3a9e282ac0a"]);
    let outcome = run_box(&case, &bytes);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.raw_stdout, "é€\n".as_bytes(), "non-ASCII bytes arrive intact: {outcome:?}");
    assert_eq!(
        peak_left_out(&bytes, after_checkout(&bytes, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&bytes), status_said(&bytes, 0), back_none_said(&bytes)),
        "{outcome:?}"
    );
}

/// The lines `fake-tool token` prints when `gate box run` starts it, in a case of its own named `name`: the run passes
/// and the box says nothing but its start marker, so the command was given the restricted token rather than the box's.
fn the_commands_token(name: &str) -> Vec<String> {
    let case = Case::new(name);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "token"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&payload), status_said(&payload, 0), back_none_said(&payload)),
        "the marker, no line saying the command keeps the box's token, its status, and nothing changed: {outcome:?}"
    );
    outcome.stdout.lines().map(str::to_owned).collect()
}

/// The `dacl` line of a command whose default DACL grants `GENERIC_ALL` (0x10000000, stored as given) to this suite's
/// user and to SYSTEM alone, in that order: the restricted token's, which no token Windows gives a process has.
fn restricted_dacl_line() -> String {
    let user = gate_win32::token_facts().expect("this process's token can be read").user;
    format!("dacl {user}:0x10000000 S-1-5-18:0x10000000")
}

#[test]
fn box_run_starts_the_command_non_elevated_owning_its_objects() {
    let lines = the_commands_token("box_run_token");

    assert!(lines.iter().any(|line| line == "not-elevated"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "owner user"), "{lines:?}");
    let dacl = restricted_dacl_line();
    assert!(lines.contains(&dacl), "the restricted token's default DACL, {dacl:?}: {lines:?}");
}

#[test]
fn box_run_falls_back_to_its_own_token_when_the_restricted_start_is_refused() {
    let case = Case::new("box_run_token_refused");
    let count = case.folder().join("count");
    let count_word = shown(&count);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &count_word, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = box_call(&case, &["box", "--test-box-token", "refused", "run"], &self::payload(&payload)).finish_read();

    assert_eq!(outcome.code, Some(0), "the refusal never fails the run: {outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    let fallback = format!(
        "gate: the command runs with the builder session's own token: {}",
        gate_win32::win32_message(5)
    );
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!(
            "{}\n{fallback}\n{}\n{}\n",
            started_line(&payload),
            status_said(&payload, 0),
            back_none_said(&payload)
        ),
        "the marker, then the line saying the command keeps the box's token, its status, then nothing changed: {outcome:?}"
    );
    assert_eq!(marks(&count), "run\n", "the command ran once");
}

#[test]
#[ignore = "needs an elevated session: run on a builder"]
fn box_run_starts_an_elevated_session_s_command_non_elevated() {
    let lines = the_commands_token("box_run_token_elevated");

    assert!(lines.iter().any(|line| line == "not-elevated"), "{lines:?}");
    assert!(lines.iter().any(|line| line == "owner user"), "{lines:?}");
    let integrity = lines
        .iter()
        .find_map(|line| line.strip_prefix("integrity 0x"))
        .and_then(|hex| u32::from_str_radix(hex, 16).ok());
    assert!(integrity.is_some_and(|rid| rid <= 0x2000), "medium integrity or lower: {lines:?}");
    let dacl = restricted_dacl_line();
    assert!(lines.contains(&dacl), "the restricted token's default DACL, {dacl:?}: {lines:?}");
    assert!(
        lines.iter().any(|line| line == "network absent" || line == "network deny-only"),
        "NETWORK absent or deny-only, never enabled: {lines:?}"
    );
}

#[test]
#[ignore = "needs an elevated session on a builder: run by hand over ssh"]
fn box_run_lets_an_elevated_session_s_inner_gate_judge_the_box_job() {
    let case = Case::new("box_inner_gate_elevated");

    let outcome = box_run_of_a_gate(&case, "120", &[FAKE_TOOL, "out", "inner ran"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let stderr: Vec<&str> = outcome.stderr.lines().collect();
    assert!(
        stderr.contains(&IN_BOX_LINE),
        "the unelevated command may open the job to list it: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("ignored GATE_BOX_JOB"), "{outcome:?}");
    assert_took_no_slot(&case, "inner");
}

#[test]
fn box_run_gives_the_command_safe_directory_for_git() {
    let case = Case::new("box_run_safe_directory");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "env",
            "GIT_CONFIG_COUNT",
            "env",
            "GIT_CONFIG_KEY_0",
            "env",
            "GIT_CONFIG_VALUE_0",
        ],
    );
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    // The box inherits no config entries, whatever the environment this suite runs in holds.
    let mut command = box_call(&case, &["box", "run"], &self::payload(&payload));
    command.env_remove("GIT_CONFIG_COUNT");

    let outcome = command.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "1\nsafe.directory\n*\n", "{outcome:?}");
}

#[test]
fn box_run_appends_safe_directory_after_the_callers_git_config_entries() {
    let case = Case::new("box_run_safe_directory_appended");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "env",
            "GIT_CONFIG_COUNT",
            "env",
            "GIT_CONFIG_KEY_2",
            "env",
            "GIT_CONFIG_VALUE_2",
        ],
    );
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_env(&case, &payload, "GIT_CONFIG_COUNT", "2");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "3\nsafe.directory\n*\n", "the entry takes the next index: {outcome:?}");
}

/// The console's donor sits in the command's job until the wait for the command is over, while a gate the run's end
/// spares may still use its console: the run's end leaves the donor running, and the box ends it once the wait is
/// over, with status 0, where the run's end would have given it 124.
#[test]
fn box_run_end_spares_the_console_donor() {
    let case = Case::new("box_run_spares_donor");
    let proceed = case.folder().join("proceed");
    let proceed_word = shown(&proceed);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ready", "wait", &proceed_word, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stdout("ready\n");
    let donor = donor_of(field(&payload, "Job"));

    let_go(&proceed);
    let outcome = running.finish_read();
    let ended = Escapee::exit_code_once_ended(&donor);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(ended, Some(0), "the box ended its donor itself, the run's end did not: {outcome:?}");
}

/// The console's donor of the box whose command runs in the job `job`, opened: the one `cmd.exe` in that job.
fn donor_of(job: &str) -> StoppableProcess {
    let members = OpenedJob::open_to_list(job)
        .expect("the job can be opened")
        .expect("the job exists while its command waits")
        .process_ids()
        .expect("the job's processes are listed");
    let donors: Vec<u32> = Win32ProcessTable
        .snapshot_without_command_lines()
        .into_iter()
        .filter(|process| members.contains(&process.pid) && process.name.eq_ignore_ascii_case("cmd.exe"))
        .map(|process| process.pid)
        .collect();
    assert_eq!(donors.len(), 1, "one donor in the job {members:?}: {donors:?}");
    StoppableProcess::open(*donors.first().expect("checked above"))
        .expect("the donor is looked for")
        .expect("the donor runs while the command waits")
}

#[test]
fn box_run_falls_back_before_the_start_and_runs_the_command() {
    let case = Case::new("box_run_console_fails_before");
    let count = case.folder().join("count");
    let count_word = shown(&count);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &count_word, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = box_call(&case, &["box", "--test-box-console", "fail-before", "run"], &self::payload(&payload)).finish_read();

    assert_eq!(outcome.code, Some(0), "the fallback never fails the run: {outcome:?}");
    assert_eq!(outcome.stdout, "ran\n", "{outcome:?}");
    let said = peak_left_out(&payload, after_checkout(&payload, &outcome.stderr));
    let said: Vec<&str> = said.lines().collect();
    let marker = started_line(&payload);
    let status = status_said(&payload, 0);
    let back_none = back_none_said(&payload);
    assert!(
        matches!(
            said[..],
            [first, line, ended, none]
                if first == marker && is_console_fallback(line) && ended == status && none == back_none.as_str()
        ),
        "the marker, then one fallback line, its status, then nothing changed: {outcome:?}"
    );
    assert_eq!(marks(&count), "run\n", "the command ran once");
}

#[test]
fn box_run_of_a_command_that_leaves_the_console_runs_once() {
    let case = Case::new("box_run_leaves_console");
    let count = case.folder().join("count");
    let count_word = shown(&count);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "free-console", "mark", &count_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(marks(&count), "run\n", "the command ran once");
    assert!(!outcome.stderr.lines().any(is_console_fallback), "no fallback: {outcome:?}");
}

#[test]
fn box_stop_before_the_launch_stops_the_job() {
    // The box parks with the console's donor already in the job.
    stop_before_the_launch("box_stop_before_launch", &[]);
}

#[test]
fn box_stop_before_the_launch_without_a_donor_stops_the_job() {
    stop_before_the_launch("box_stop_before_launch_no_donor", &["--test-box-console", "fail-before"]);
}

/// A run given `seams` and parked just before its launch, stopped meanwhile, then let go: it fails with the stop line
/// and no console fallback line, its command never ran, and its job holds no process.
fn stop_before_the_launch(name: &str, seams: &[&str]) {
    let case = Case::new(name);
    let park = case.folder().join("park");
    let parked = case.folder().join("park.parked");
    let count = case.folder().join("count");
    let (park_word, count_word) = (shown(&park), shown(&count));
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &count_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let job = field(&payload, "Job");
    let payload_word = self::payload(&payload);
    let mut args = vec!["box"];
    args.extend_from_slice(seams);
    args.extend_from_slice(&["--test-box-park-launch", &park_word, "run"]);
    let running = box_call(&case, &args, &payload_word).start();
    wait_until("the box parked before the launch", || parked.exists());

    let stopped = gate_box(&case, "stop", &payload_word, None);
    let_go(&park);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop before the launch fails the run: {outcome:?}");
    let said = stopped_line_for(job);
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(
        !outcome.stderr.lines().any(is_console_fallback),
        "no fallback line before the stop line: {outcome:?}"
    );
    if let Some(opened) = OpenedJob::open(job).expect("the job can be looked for") {
        let left = opened.process_ids().expect("the job's processes can be listed");
        assert!(left.is_empty(), "no process of the job remains: {left:?}");
    }
    assert!(!count.exists(), "the command never ran");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_stop_ends_a_held_run_and_says_so() {
    let case = Case::new("box_stop_held_run");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "spawn-wait", &go_word, "wait", &go_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(stopped.stdout, format!("gate: remote stopped job {}\n", field(&payload, "Job")));
    assert_eq!(stopped.stderr, "");
    // A terminated process leaves the job's count, which the stop waits for, before its object is signalled.
    wait_until_gone(helper);
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "{outcome:?}");
}

#[test]
fn box_stop_of_an_unknown_job_says_nothing() {
    let case = Case::new("box_stop_unknown_job");
    allow_breakaway();

    let outcome = gate_box(&case, "stop", &payload(&box_payload(&case, "k", &[])), None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, "");
}

#[test]
fn box_stop_with_an_earlier_runs_job_spares_the_next_run() {
    let case = Case::new("box_stop_spares_next_run");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut earlier = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut earlier, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &earlier).code, Some(0));
    let mut next = renamed(&earlier, 1);
    next["Command"] = json!([FAKE_TOOL, "err", "started", "wait", &go_word]);
    let mut running = start_box(&case, &next);
    running.wait_for_stderr("started");

    let stopped = gate_box(&case, "stop", &payload(&earlier), None);

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(stopped.stdout, "", "the earlier run's job is gone");
    assert!(running.is_running(), "the next run goes on");
    let_go(&go);
    assert_eq!(running.finish_read().code, Some(0));
}

/// A `gate box inflight --stdin` request line for the builder's root `root`.
fn inflight_payload(root: &Path) -> String {
    payload(&json!({ "Root": shown(root) }))
}

#[test]
fn inflight_names_a_work_folder_whose_lock_is_held() {
    let case = Case::new("inflight_names_a_work_folder_whose_lock_is_held");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    let lock = work.join("k.lock");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&lock)
        .expect("the work folder's lock can be held, as a run holds it");

    let outcome = gate_box(&case, "inflight", &inflight_payload(&root), None);

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote in flight 1\ngate: remote in flight k\n",
        "the held lock is one run in flight, named by its key: {outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

#[test]
fn inflight_counts_none_for_free_locks_or_a_missing_root() {
    let case = Case::new("inflight_counts_none_for_free_locks_or_a_missing_root");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    fs::write(work.join("k.lock"), "").expect("a free lock can be written");
    fs::write(work.join("k.index"), "").expect("a file beside the lock can be written");
    let bare = case.folder().join("bare-root");
    fs::create_dir_all(&bare).expect("a root without a work folder can be made");
    let nowhere = case.folder().join("nowhere");

    for (what, at) in [
        ("a free lock", &root),
        ("a root without a work folder", &bare),
        ("a root that is not there", &nowhere),
    ] {
        let outcome = gate_box(&case, "inflight", &inflight_payload(at), None);

        assert_eq!(outcome.code, Some(0), "{what}: {outcome:?}");
        assert_eq!(outcome.stdout, "gate: remote in flight 0\n", "{what}: {outcome:?}");
        assert_eq!(outcome.stderr, "", "{what}: {outcome:?}");
    }
}

#[test]
fn inflight_leaves_a_free_lock_takeable() {
    let case = Case::new("inflight_leaves_a_free_lock_takeable");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    let lock = work.join("k.lock");
    fs::write(&lock, "").expect("a free lock can be written");

    let outcome = gate_box(&case, "inflight", &inflight_payload(&root), None);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "gate: remote in flight 0\n", "{outcome:?}");
    let taken = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&lock)
        .expect("the probe closed its handle, so a run can take the free lock");
    drop(taken);
}

/// A `work` folder the box cannot list gives no count: no count line, the reason, and status 1. A plain file where
/// the work folder goes is such a case, and one the suite can make with no right it may not have.
#[test]
fn inflight_cannot_list_a_work_folder_and_exits_1() {
    let case = Case::new("inflight_cannot_list_a_work_folder");
    let root = case.folder().join("remote");
    fs::create_dir_all(&root).expect("the root can be made");
    let work = root.join("work");
    fs::write(&work, "a file where the work folder goes").expect("a file can block the work folder");

    let outcome = gate_box(&case, "inflight", &inflight_payload(&root), None);

    assert_eq!(outcome.code, Some(1), "a work folder it cannot list is no pass: {outcome:?}");
    assert_eq!(outcome.stdout, "", "no count line is said: {outcome:?}");
    let prefix = format!("gate: remote cannot list {}: ", shown(&work));
    let reason = outcome
        .stderr
        .trim_end()
        .strip_prefix(&prefix)
        .expect("the cannot-list line names the work folder");
    assert!(!reason.is_empty(), "the line names why it cannot list it: {outcome:?}");
}

/// The lock `name` of the work folder `work`, opened with no sharing at all, as a run holds it; held until the caller
/// drops it.
fn hold_lock(work: &Path, name: &str) -> fs::File {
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

/// A lock the probe cannot open at all counts as held — a folder where a lock file goes is one — since a lock it could
/// not read is never counted free; the line says why.
#[test]
fn inflight_counts_a_lock_it_cannot_read_as_held() {
    let case = Case::new("inflight_counts_a_lock_it_cannot_read_as_held");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(work.join("d.lock")).expect("a folder named as a lock can be made");

    let outcome = gate_box(&case, "inflight", &inflight_payload(&root), None);

    assert_eq!(outcome.code, Some(0), "a lock it cannot read fails no verb: {outcome:?}");
    let said = outcome
        .stdout
        .strip_prefix("gate: remote in flight 1\ngate: remote in flight d (cannot read: ")
        .expect("the count, then the lock it cannot read");
    let reason = said.trim_end().strip_suffix(')').expect("the reason is closed");
    assert!(!reason.is_empty(), "the line names why it cannot read the lock: {outcome:?}");
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

/// The keys come out sorted, and a lock named with an upper-case `.LOCK` is one of a run's locks too.
#[test]
fn inflight_counts_several_held_keys_in_order_and_an_upper_case_lock() {
    let case = Case::new("inflight_counts_several_held_keys_in_order_and_an_upper_case_lock");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    fs::write(work.join("c.index"), "").expect("a file that is no lock can be written");
    let held = [hold_lock(&work, "b.lock"), hold_lock(&work, "A.LOCK")];

    let outcome = gate_box(&case, "inflight", &inflight_payload(&root), None);

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote in flight 2\ngate: remote in flight A\ngate: remote in flight b\n",
        "the keys come out sorted, and `.LOCK` is a lock too: {outcome:?}"
    );
    assert_eq!(outcome.stderr, "", "{outcome:?}");
}

/// A key is printed with the marks `escaped()` changes escaped, so no lock's name can reorder or break the line it is
/// printed in.
#[test]
fn inflight_prints_a_key_it_escapes() {
    let case = Case::new("inflight_prints_a_key_it_escapes");
    let root = case.folder().join("remote");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("the work folder can be made");
    let held = hold_lock(&work, "a\u{202e}b.lock");

    let outcome = gate_box(&case, "inflight", &inflight_payload(&root), None);

    drop(held);
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "gate: remote in flight 1\ngate: remote in flight a\\u{202e}b\n",
        "the reordering mark is escaped: {outcome:?}"
    );
    assert!(!outcome.stdout.contains('\u{202e}'), "no mark of the key reaches the line: {outcome:?}");
}

/// A payload the probe cannot use is refused as every other box verb refuses one: the usage line's own `gate: ` line
/// and status 2, with nothing said on stdout.
#[test]
fn inflight_refuses_a_payload_without_a_usable_root() {
    let case = Case::new("inflight_refuses_a_payload_without_a_usable_root");
    for (what, given, refused) in [
        ("no Root", json!({}), "gate: box payload lacks Root\n"),
        (
            "a relative Root",
            json!({ "Root": "remote" }),
            "gate: box payload Root is not an absolute path on a drive: \"remote\"\n",
        ),
    ] {
        let outcome = gate_box(&case, "inflight", &payload(&given), None);

        assert_eq!(outcome.code, Some(2), "{what}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{what}: nothing is said on stdout");
        assert_eq!(outcome.stderr, refused, "{what}: the refusal line");
    }
}

#[test]
fn box_run_refuses_a_payload_without_a_40_hex_snapshot() {
    let case = Case::new("box_run_snapshot_refused");
    let go = case.folder().join("go");
    let go_word = shown(&go);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the good payload runs");
    let work = PathBuf::from(field(&payload, "Work"));
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    let head = git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]);
    let mut held = renamed(&payload, 1);
    held["Command"] = json!([FAKE_TOOL, "err", "started", "wait", &go_word]);
    let running = start_box(&case, &held);
    running.wait_for_stderr("started");
    // Seeded while the held run holds the lock: a refusal before the lock leaves both behind.
    fs::write(work.join("untracked.txt"), "stray").expect("an untracked file can be written");
    git(&[&bare, "update-ref", "refs/gate-back/k", &head]);
    let shortened = head[..39].to_owned();
    let shouted = head.to_uppercase();
    let mut absent = payload.clone();
    let dropped = absent.as_object_mut().expect("the payload is an object").remove("Snapshot");
    assert!(dropped.is_some(), "the good payload has a Snapshot to drop");
    let mut short = payload.clone();
    short["Snapshot"] = json!(&shortened);
    let mut upper = payload.clone();
    upper["Snapshot"] = json!(&shouted);
    let mut number = payload.clone();
    number["Snapshot"] = json!(3);

    for (what, refused, quoted) in [
        ("a missing key", &absent, ""),
        ("a 39-character value", &short, shortened.as_str()),
        ("an upper-case sha", &upper, shouted.as_str()),
        ("a non-string value", &number, "3"),
    ] {
        let outcome = run_box(&case, refused);

        assert_eq!(outcome.code, Some(2), "{what}: refused before the lock, never busy: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{what}");
        assert_eq!(
            outcome.stderr,
            format!("gate: remote run payload's Snapshot '{quoted}' is not a 40-hex commit sha\n"),
            "{what}: the refusal line"
        );
        assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), head, "{what}: HEAD stands");
        assert!(work.join("untracked.txt").exists(), "{what}: the untracked file stands");
        assert!(has_ref(&payload, "refs/gate-back/k"), "{what}: the back ref stands");
    }

    let_go(&go);
    assert_eq!(running.finish_read().code, Some(0), "the held run ends");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_checks_out_the_payload_snapshot_not_the_ref_tip() {
    let case = Case::new("box_run_snapshot_not_ref_tip");
    let mut payload = box_payload(&case, "k", &[r".\show.cmd"]);
    let a = snapshot(&case, &mut payload, &[("show.cmd", "@type a.txt\r\n"), ("a.txt", "a\n")]);
    let b = push_snapshot(&case, &payload, &[("a.txt", "b\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    assert_ne!(a, b, "the ref moved on past the payload's commit");
    assert_eq!(git(&[&bare, "rev-parse", "refs/gate/k"]), b, "the key's tip is the later commit");
    assert_eq!(
        git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]),
        a,
        "the payload's commit is what is checked out"
    );
    assert_eq!(outcome.stdout, "a\n", "the command sees the payload's commit's file");
}

#[test]
fn box_run_says_a_snapshot_missing_after_the_fetch() {
    let case = Case::new("box_run_snapshot_missing");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the good payload runs");
    let work = PathBuf::from(field(&payload, "Work"));
    let bare = format!("--git-dir={}", field(&payload, "Bare"));
    let head = git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]);
    // Seeded before the refused run: it ends before the checkout and the back-ref clear, so both stand behind.
    fs::write(work.join("untracked.txt"), "stray").expect("an untracked file can be written");
    git(&[&bare, "update-ref", "refs/gate-back/k", &head]);
    let absent = "0".repeat(40);
    payload["Snapshot"] = json!(&absent);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        after_checkout_start(&payload, &outcome.stderr),
        format!("gate: remote snapshot {absent} is not in the work folder's repository after the fetch\n"),
        "a checkout that fails says no done line"
    );
    assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), head, "HEAD stands");
    assert!(work.join("untracked.txt").exists(), "the untracked file stands");
    assert!(has_ref(&payload, "refs/gate-back/k"), "the back ref stands");
}

#[test]
fn preflight_with_a_pair_creates_each_bare_and_nothing_in_the_work_folder() {
    let case = Case::new("preflight_with_a_pair_creates_each_bare");
    let payload = pair_payload(&case, &["lib", "tools"], &[]);
    let work = PathBuf::from(field(&payload, "Work"));
    let folder = work.parent().expect("the work folder has a parent");
    fs::create_dir_all(folder).expect("the work folder's parent can be made");
    // Held as a run of the key holds it: the preflight takes no lock, so it must change nothing inside the work folder.
    let _lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(field(&payload, "Lock"))
        .expect("the lock can be taken");

    let outcome = gate_box(&case, "preflight", &self::payload(&payload), None);

    let printed = passed(&outcome);
    let bares = [
        field(&payload, "Bare").to_owned(),
        sibling_bare(&payload, "lib"),
        sibling_bare(&payload, "tools"),
    ];
    let created: Vec<String> = printed.iter().take(3).map(|line| (*line).to_owned()).collect();
    assert_eq!(
        created,
        bares.iter().map(|bare| format!("gate: remote created {bare}")).collect::<Vec<_>>(),
        "{outcome:?}"
    );
    assert_eq!(
        printed.len(),
        8,
        "the created lines, then the version, warm, new work tree, boot and sdks lines: {outcome:?}"
    );
    assert_eq!(printed[4], "gate: remote warm none", "{outcome:?}");
    assert_eq!(printed[5], "gate: remote new work tree", "a pair's first run is cold: {outcome:?}");
    for bare in &bares {
        assert_eq!(
            git(&[&format!("--git-dir={bare}"), "rev-parse", "--is-bare-repository"]),
            "true",
            "{bare}"
        );
    }
    assert!(!work.exists(), "nothing is made at or in the work folder: {outcome:?}");
    let beside: Vec<String> = fs::read_dir(folder)
        .expect("the work folder's parent can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, [format!("{PAIR_KEY}.lock")], "only the held lock is beside it");
}

#[test]
fn box_run_with_a_pair_checks_out_each_repo_in_its_own_folder() {
    let case = Case::new("box_run_pair_checks_out_each_repo");
    let mut payload = pair_payload(&case, &["lib", "tools"], &[r".\show.cmd"]);
    let show = "@type a.txt\r\n@type ..\\lib\\b.txt\r\n@type ..\\tools\\c.txt\r\n";
    let commits = pair_snapshot(
        &case,
        &mut payload,
        &[("show.cmd", show), ("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")]), ("tools", &[("c.txt", "tools\n")])],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        outcome.stdout, "main\nlib\ntools\n",
        "the command runs in the main tree and finds each sibling beside it"
    );
    for (name, commit) in ["app", "lib", "tools"].iter().zip(&commits) {
        assert_eq!(
            &git(&["-C", &pair_tree(&payload, name), "rev-parse", "HEAD"]),
            commit,
            "{name} is at its own snapshot"
        );
    }
    let alternates = Path::new(&pair_tree(&payload, "lib")).join(r".git\objects\info\alternates");
    assert_eq!(
        fs::read(alternates).expect("the sibling's alternates file can be read"),
        format!("{}/objects\n", sibling_bare(&payload, "lib").replace('\\', "/")).into_bytes(),
        "a sibling's tree borrows its own bare repository's objects"
    );
    let mut entries = work_entries(&payload);
    entries.sort();
    assert_eq!(
        entries,
        ["app", "lib", "tools"],
        "the work folder holds the trees and no repository of its own"
    );
}

#[test]
fn box_run_with_a_pair_names_the_repo_in_a_failed_step() {
    let case = Case::new("box_run_pair_names_the_repo");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    passed(&gate_box(&case, "preflight", &self::payload(&payload), None));
    let main = push_snapshot(&case, &payload, &[("a.txt", "a\n")]);
    payload["Snapshot"] = json!(main);
    payload["SiblingSnapshots"] = json!({"lib": main});
    let fetch = Regex::new(r"(?m)^gate: remote fetch lib failed \(status (-?\d+)\)$").expect("the pattern compiles");

    // Nothing pushed to the sibling's bare repository yet: its fetch fails.
    let outcome = run_box(&case, &payload);

    let captures = fetch.captures(&outcome.stderr).expect("the fetch's line names the sibling");
    let status: i32 = captures[1].parse().expect("the status is a number");
    assert_ne!(status, 0, "{outcome:?}");
    assert_eq!(outcome.code, Some(status), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    assert_eq!(
        git(&["-C", &pair_tree(&payload, "app"), "rev-parse", "HEAD"]),
        main,
        "the main repo, first, was checked out"
    );

    // The sibling's ref pushed, but the payload names a commit only the main repo has.
    push_repo_snapshot(&case, "source-lib", &sibling_bare(&payload, "lib"), PAIR_KEY, &[("b.txt", "b\n")]);
    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "the command never ran");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line == format!("gate: remote snapshot {main} is not in the repository of lib after the fetch")),
        "the missing snapshot's line names the sibling: {outcome:?}"
    );
}

#[test]
fn box_run_git_in_a_tree_ignores_a_core_worktree_pointing_elsewhere() {
    let case = Case::new("box_run_ignores_core_worktree");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays the tree out");
    let canary = case.folder().join("canary");
    fs::create_dir_all(&canary).expect("the canary folder can be made");
    fs::write(canary.join("untracked.txt"), "keep").expect("the canary's file can be written");
    let canary_text = canary.to_str().expect("the case folder is Unicode");
    git(&["-C", field(&payload, "Work"), "config", "core.worktree", canary_text]);

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        canary.join("untracked.txt").exists(),
        "the clean never reaches the folder core.worktree names"
    );
    assert!(!canary.join("a.txt").exists(), "nor does the checkout");
    assert!(
        Path::new(field(&payload, "Work")).join("a.txt").is_file(),
        "the snapshot is checked out in the tree"
    );
}

#[test]
fn box_run_with_a_pair_writes_a_back_commit_per_changed_repo() {
    let case = Case::new("box_run_pair_back_commit_per_repo");
    let mut payload = pair_payload(&case, &["lib", "tools"], &[r".\change.cmd"]);
    let change = "@echo changed> a.txt\r\n@echo changed> ..\\lib\\b.txt\r\n";
    let commits = pair_snapshot(
        &case,
        &mut payload,
        &[("change.cmd", change), ("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")]), ("tools", &[("c.txt", "tools\n")])],
    );

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    let main_bare = field(&payload, "Bare").to_owned();
    for (bare, commit, file) in [(main_bare, &commits[0], "a.txt"), (sibling_bare(&payload, "lib"), &commits[1], "b.txt")] {
        let git_dir = format!("--git-dir={bare}");
        assert!(has_ref_in(&bare, &back), "{bare} has its own back commit: {outcome:?}");
        assert_eq!(&git(&[&git_dir, "rev-parse", &format!("{back}^")]), commit, "{bare}: on its own snapshot");
        assert_eq!(
            git(&[&git_dir, "show", &format!("{back}:{file}")]),
            "changed",
            "{bare}: with its own change"
        );
    }
    assert!(
        !has_ref_in(&sibling_bare(&payload, "tools"), &back),
        "an unchanged repo gets no back commit"
    );
}

/// A canary folder beside the case folder, so outside every folder the box lays out, holding only `keep.txt`; made
/// afresh, an earlier run's removed first.
fn canary(case: &Case, name: &str) -> PathBuf {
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
fn entries_of(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("the folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether nothing, not even a link, has the name `path`.
fn is_gone(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err()
}

/// Whether `path` is a folder itself, not a link or a junction.
fn is_real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// The text of the work folder's layout record, `{Work}.layout`, empty when there is none.
fn layout_record(payload: &Value) -> String {
    fs::read_to_string(format!("{}.layout", field(payload, "Work"))).unwrap_or_default()
}

/// The pair payload of `app` and `lib` whose command, `.\change.cmd`, changes the main tree's `a.txt`, its snapshots
/// pushed; the commits, the main first.
fn changing_pair(case: &Case) -> (Value, Vec<String>) {
    let mut payload = pair_payload(case, &["lib"], &[r".\change.cmd"]);
    let commits = pair_snapshot(
        case,
        &mut payload,
        &[("change.cmd", "@echo changed> a.txt\r\n"), ("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")])],
    );
    (payload, commits)
}

#[test]
fn preflight_skips_a_junction_at_the_objects_info_folder_and_the_run_repairs_it() {
    let case = Case::new("preflight_skips_info_junction");
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let work = PathBuf::from(field(&json, "Work"));
    let info = work.join(r".git\objects\info");
    fs::remove_dir_all(&info).expect("the info folder can be removed");
    let target = canary(&case, "canary");
    junction(&info, &target);

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert_eq!(entries_of(&target), ["keep.txt"], "the preflight leaves the junction's target alone");

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(entries_of(&target), ["keep.txt"], "the run leaves the junction's target alone");
    assert!(is_real_folder(&info), "the info folder is a folder again");
    assert_eq!(git(&["-C", &shown(&work), "rev-parse", "HEAD"]), commit, "at the snapshot");
    passed(&gate_box(&case, "preflight", &payload(&json), None));
}

/// A key folder of one repo, its first run passed, whose `Work\.git` `link` makes lead to a canary repository: a
/// preflight passes and leaves the canary's config and alternates file byte-identical, and the next run checks out the
/// snapshot in a `.git` folder of the tree's own.
fn preflight_leaves_the_repository_a_linked_git_leads_to_alone(name: &str, link: fn(&Path, &Path)) {
    let case = Case::new(name);
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let target = canary(&case, "canary-repo");
    git(&["init", "-q", &shown(&target)]);
    let canary_git = target.join(".git");
    let looked = || {
        let config = fs::read(canary_git.join("config")).expect("the canary's config can be read");
        (config, fs::read(canary_git.join(r"objects\info\alternates")).ok())
    };
    let before = looked();
    let work_git = Path::new(field(&json, "Work")).join(".git");
    fs::remove_dir_all(&work_git).expect("the work folder's .git can be removed");
    link(&work_git, &canary_git);

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert_eq!(looked(), before, "the preflight leaves the canary's config, remotes and alternates alone");

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(looked(), before, "the run leaves the canary's config, remotes and alternates alone");
    assert!(is_real_folder(&work_git), "the work folder's .git is a folder again");
    assert_eq!(git(&["-C", field(&json, "Work"), "rev-parse", "HEAD"]), commit, "at the snapshot");
}

#[test]
fn preflight_of_one_repo_leaves_the_repository_a_junction_at_its_git_leads_to_alone() {
    preflight_leaves_the_repository_a_linked_git_leads_to_alone("preflight_git_junction_canary", junction);
}

#[test]
fn preflight_of_one_repo_leaves_the_repository_a_gitdir_file_at_its_git_names_alone() {
    preflight_leaves_the_repository_a_linked_git_leads_to_alone("preflight_gitdir_file_canary", |link, target| {
        fs::write(link, format!("gitdir: {}\n", shown(target))).expect("the gitdir file can be written");
    });
}

#[test]
fn preflight_of_one_repo_leaves_the_config_a_link_at_its_git_config_leads_to_alone() {
    let case = Case::new("preflight_git_config_link_canary");
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let target = canary(&case, "canary-repo");
    git(&["init", "-q", &shown(&target)]);
    let canary_config = target.join(r".git\config");
    let before = fs::read(&canary_config).expect("the canary's config can be read");
    let config = Path::new(field(&json, "Work")).join(r".git\config");
    fs::remove_file(&config).expect("the work folder's config can be removed");
    std::os::windows::fs::symlink_file(&canary_config, &config).expect("this machine lets a test make a symbolic link");

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert_eq!(
        fs::read(&canary_config).expect("the canary's config can be read"),
        before,
        "the preflight leaves the canary's config alone"
    );

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        fs::read(&canary_config).expect("the canary's config can be read"),
        before,
        "the run leaves the canary's config alone"
    );
    assert!(
        fs::symlink_metadata(&config).is_ok_and(|metadata| metadata.is_file()),
        "the work folder's config is a file of its own again"
    );
    assert_eq!(git(&["-C", field(&json, "Work"), "rev-parse", "HEAD"]), commit, "at the snapshot");
}

#[test]
fn box_run_of_one_repo_replaces_a_dangling_junction_at_its_objects_folder() {
    let case = Case::new("box_run_dangling_objects_junction");
    let mut json = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut json, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run passes");
    let work = PathBuf::from(field(&json, "Work"));
    let objects = work.join(r".git\objects");
    fs::remove_dir_all(&objects).expect("the objects folder can be removed");
    let target = canary(&case, "canary");
    junction(&objects, &target);
    fs::remove_dir_all(&target).expect("the junction's target can be removed");

    passed(&gate_box(&case, "preflight", &payload(&json), None));
    assert!(is_gone(&target), "the preflight makes nothing at the junction's target");
    assert!(
        !is_gone(&objects) && !is_real_folder(&objects),
        "the preflight leaves the junction in place"
    );

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(is_real_folder(&objects), "the objects folder is a folder again");
    assert!(is_gone(&target), "the run makes nothing at the junction's target");
    assert_eq!(git(&["-C", &shown(&work), "rev-parse", "HEAD"]), commit, "at the snapshot");
    let again = run_box(&case, &renamed(&json, 2));
    assert_eq!(again.code, Some(0), "a second run passes: {again:?}");
}

#[test]
fn box_run_with_a_pair_names_the_repo_after_its_failing_tree_step() {
    let case = Case::new("box_run_pair_names_failing_tree_step");
    let (json, _) = changing_pair(&case);
    assert_eq!(run_box(&case, &json).code, Some(0), "the first run lays out the pair");
    let lib_git = Path::new(&pair_tree(&json, "lib")).join(".git");
    fs::remove_dir_all(&lib_git).expect("lib's .git can be removed");
    fs::create_dir(&lib_git).expect("an empty .git folder can be made");
    // An empty HEAD, so the folder is taken as made and read as no repository, rather than made again as a `.git` an
    // `init` cut short left without its HEAD.
    fs::write(lib_git.join("HEAD"), "").expect("an empty HEAD can be written");

    let outcome = run_box(&case, &renamed(&json, 1));

    assert_ne!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote git remote add failed for lib (status "),
        "{outcome:?}"
    );
}

#[test]
fn preflight_with_a_pair_names_the_repo_whose_bare_repository_it_cannot_create() {
    let case = Case::new("preflight_pair_names_failing_bare");
    let json = pair_payload(&case, &["lib"], &[FAKE_TOOL, "exit", "0"]);
    let stub = case.folder().join("stub-git");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("git.cmd"),
        format!(
            concat!(
                "@echo off\r\n",
                "echo %*| findstr /c:\"init --bare\" >nul || goto real\r\n",
                "echo %*| findstr /i /c:\"lib.git\" >nul || goto real\r\n",
                "exit /b 3\r\n:real\r\n\"{}\" %*\r\n",
            ),
            shown(&git_folder().join("git.exe"))
        ),
    )
    .expect("the git stub can be written");

    let outcome = gate_box(&case, "preflight", &payload(&json), Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(3), "{outcome:?}");
    assert_eq!(outcome.stderr.trim_end(), "gate: remote git init --bare failed for lib (status 3)");
}

#[test]
fn box_run_of_one_repo_replaces_a_junction_at_its_git_folder_and_leaves_its_target_alone() {
    let case = Case::new("box_run_replaces_work_git_junction");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    let commit = snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run passes");
    let target = canary(&case, "canary-repo");
    let target_text = shown(&target);
    git(&["init", "-q", &target_text]);
    let looked = || {
        let config = fs::read(target.join(r".git\config")).expect("the canary's config can be read");
        let head = fs::read(target.join(r".git\HEAD")).expect("the canary's HEAD can be read");
        (config, head, git(&["-C", &target_text, "for-each-ref"]))
    };
    let before = looked();
    let work_git = Path::new(field(&payload, "Work")).join(".git");
    fs::remove_dir_all(&work_git).expect("the work folder's .git can be removed");
    junction(&work_git, &target.join(".git"));

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(looked(), before, "the canary repository's config, HEAD and refs are untouched");
    assert!(is_real_folder(&work_git), "the work folder's .git is a folder again");
    assert_eq!(git(&["-C", field(&payload, "Work"), "rev-parse", "HEAD"]), commit, "at the snapshot");
}

#[test]
fn box_run_clearing_a_layout_removes_a_junction_without_following_it() {
    let case = Case::new("box_run_clearing_removes_a_junction");
    let (payload, _) = changing_pair(&case);
    let (first, second) = (canary(&case, "canary"), canary(&case, "canary2"));
    let work = PathBuf::from(field(&payload, "Work"));
    fs::create_dir_all(work.join(r"old2\node_modules")).expect("the stale folders can be made");
    junction(&work.join("old"), &first);
    junction(&work.join(r"old2\node_modules\x"), &second);

    // No record is a run of one repo's layout, so the pair's first run clears the work folder.
    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    for canary in [&first, &second] {
        assert_eq!(entries_of(canary), ["keep.txt"], "{} keeps its file: {outcome:?}", canary.display());
    }
    assert!(is_gone(&work.join("old")), "the junction is gone");
    assert!(is_gone(&work.join("old2")), "the folder holding a junction is gone");
    assert_eq!(entries_of(&work), ["app", "lib"], "only the pair's trees");
    assert!(
        layout_record(&payload).eq_ignore_ascii_case("pair app lib"),
        "the record names the pair: {:?}",
        layout_record(&payload)
    );
}

#[test]
fn box_run_that_cannot_clear_a_held_file_refuses_before_the_command() {
    let case = Case::new("box_run_cannot_clear_a_held_file");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let old = PathBuf::from(field(&payload, "Work")).join("old");
    fs::create_dir_all(&old).expect("the stale folder can be made");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(old.join("held.txt"))
        .expect("the stale file can be held");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = format!("gate-remote-refused: {} layout", field(&payload, "Nonce"));
    let refused = said.iter().position(|line| *line == tag).expect("the box says the layout tag");
    let line = format!("gate: not routed: the builder could not clear {PAIR_KEY}'s work folder: ");
    let why = said
        .get(refused + 1)
        .and_then(|next| next.strip_prefix(line.as_str()))
        .expect("the owner's line follows the tag");
    assert!(why.contains(&shown(&old)), "the line names what could not be removed: {why}");
    assert!(!outcome.stderr.contains("gate-remote-started:"), "refused before the start marker");
    assert!(!marker.exists(), "the command never ran");
    assert_eq!(layout_record(&payload), "changing", "the record says the clear did not finish");

    drop(held);
    let again = run_box(&case, &renamed(&payload, 1));

    assert_eq!(again.code, Some(0), "a clear that did not finish clears again: {again:?}");
    assert!(is_gone(&old), "the stale folder is gone");
    assert!(marker.exists(), "the command ran");
}

#[test]
fn box_run_replaces_a_junction_where_a_tree_or_its_git_folder_should_be() {
    let case = Case::new("box_run_replaces_a_junction_tree");
    let payload = changing_two_of_three(&case);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    let lib = PathBuf::from(pair_tree(&payload, "lib"));
    let tools = PathBuf::from(pair_tree(&payload, "tools"));
    let tools_git = tools.join(".git");
    let tree_target = canary(&case, "canary");
    fs::remove_dir_all(&lib).expect("the sibling's tree can be removed");
    junction(&lib, &tree_target);
    let git_target = canary(&case, "canary2");
    fs::remove_dir_all(&tools_git).expect("the sibling's .git can be removed");
    junction(&tools_git, &git_target);

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(entries_of(&tree_target), ["keep.txt"], "the tree's canary is untouched");
    assert_eq!(entries_of(&git_target), ["keep.txt"], "the .git's canary is untouched");
    assert!(is_real_folder(&lib), "the tree is a folder again");
    assert!(is_real_folder(&tools_git), "the .git is a folder again");
    let snapshots = &payload["SiblingSnapshots"];
    let lib_snapshot = snapshots["lib"].as_str().expect("lib's snapshot is a commit");
    let tools_snapshot = snapshots["tools"].as_str().expect("tools' snapshot is a commit");
    assert_eq!(git(&["-C", &shown(&lib), "rev-parse", "HEAD"]), lib_snapshot, "at its snapshot");
    assert_eq!(git(&["-C", &shown(&tools), "rev-parse", "HEAD"]), tools_snapshot, "at its snapshot");
}

#[test]
fn box_run_pair_then_single_leaves_no_gitlink_and_no_leaf_folder() {
    let case = Case::new("box_run_pair_then_single");
    let (pair, commits) = changing_pair(&case);
    assert_eq!(run_box(&case, &pair).code, Some(0), "the pair run passes");
    let mut single = renamed(&pair, 1);
    let object = single.as_object_mut().expect("the payload is an object");
    object.remove("Pair");
    object.remove("SiblingSnapshots");
    passed(&gate_box(&case, "preflight", &self::payload(&single), None));

    let outcome = run_box(&case, &single);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let mut entries = work_entries(&single);
    entries.sort();
    assert_eq!(entries, [".git", "a.txt", "change.cmd"], "the main repo's tree alone, in the work folder");
    let bare = format!("--git-dir={}", field(&single, "Bare"));
    let back = format!("refs/gate-back/{PAIR_KEY}");
    assert_eq!(
        git(&[&bare, "rev-parse", &format!("{back}^")]),
        commits[0],
        "the back commit is on the snapshot"
    );
    let listed = git(&[&bare, "ls-tree", "-r", &back]);
    assert!(!listed.lines().any(|line| line.starts_with("160000")), "no gitlink: {listed}");
    assert!(layout_record(&single).eq_ignore_ascii_case("single"), "{:?}", layout_record(&single));
}

#[test]
fn box_run_single_then_pair_leaves_no_work_git_folder() {
    let case = Case::new("box_run_single_then_pair");
    let mut single = box_payload(&case, PAIR_KEY, &[r".\change.cmd"]);
    snapshot(&case, &mut single, &[("change.cmd", "@echo changed> a.txt\r\n"), ("a.txt", "main\n")]);
    assert_eq!(run_box(&case, &single).code, Some(0), "the run of one repo passes");
    let mut pair = renamed(&single, 1);
    pair["Pair"] = json!({"Leaf": "app", "Siblings": ["lib"]});
    let commits = pair_snapshot(&case, &mut pair, &[("a.txt", "main again\n")], &[("lib", &[("b.txt", "lib\n")])]);

    let outcome = run_box(&case, &pair);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let mut entries = work_entries(&pair);
    entries.sort();
    assert_eq!(entries, ["app", "lib"], "no .git and no file of the old tree in the work folder");
    assert_eq!(git(&["-C", &pair_tree(&pair, "app"), "rev-parse", "HEAD"]), commits[0]);
}

/// The pair payload of `app`, `lib` and `tools` whose command, `.\change.cmd`, changes `a.txt` in the main tree and
/// `b.txt` in `lib`'s, leaving `tools` unchanged, its snapshots pushed.
fn changing_two_of_three(case: &Case) -> Value {
    changing_two_of_three_after(case, "")
}

/// [`changing_two_of_three`], its command running the cmd lines `first` before it changes anything.
fn changing_two_of_three_after(case: &Case, first: &str) -> Value {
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

#[test]
fn box_run_clears_a_stale_sibling_back_ref_when_the_fetch_fails() {
    let case = Case::new("box_run_clears_stale_sibling_back_ref");
    let (payload, commits) = changing_pair(&case);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run passes");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    let lib_bare = sibling_bare(&payload, "lib");
    let lib_git = format!("--git-dir={lib_bare}");
    git(&[&lib_git, "update-ref", &back, &commits[1]]);
    git(&[&lib_git, "update-ref", "-d", &format!("refs/gate/{PAIR_KEY}")]);
    assert!(has_ref(&payload, &back), "the first run left the main repo's back commit");

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_ne!(outcome.code, Some(0), "the sibling's fetch fails: {outcome:?}");
    assert!(outcome.stderr.contains("gate: remote fetch lib failed"), "{outcome:?}");
    assert!(!has_ref_in(&lib_bare, &back), "the sibling's stale back ref is gone");
    assert!(!has_ref(&payload, &back), "and the main repo's");
}

#[test]
fn box_run_that_fails_a_sibling_s_push_leaves_no_back_ref_in_either_bare() {
    let case = Case::new("box_run_sibling_push_fails");
    // The command first prints a line that looks like the box's own back commits line.
    let payload = changing_two_of_three_after(&case, &format!("@>&2 echo {}\r\n", forged_back_commits()));
    let stub = case.folder().join("stub-git");
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(
        stub.join("git.cmd"),
        format!(
            concat!(
                "@echo off\r\n",
                "echo %*| findstr /c:\" push \" >nul || goto real\r\n",
                "echo %*| findstr /i /c:\"lib.git\" >nul || goto real\r\n",
                "exit /b 1\r\n:real\r\n\"{}\" %*\r\n",
            ),
            shown(&git_folder().join("git.exe"))
        ),
    )
    .expect("the git stub can be written");

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(
        outcome.stderr.contains("gate: remote sync-back failed: push lib failed (status 1)"),
        "{outcome:?}"
    );
    let back = format!("refs/gate-back/{PAIR_KEY}");
    assert!(!has_ref(&payload, &back), "the main repo's pushed back ref is deleted");
    assert!(!has_ref_in(&sibling_bare(&payload, "lib"), &back), "the sibling has none");
    let said = lines_starting(&outcome, BACK_COMMITS);
    assert_eq!(
        said.first().copied(),
        Some(forged_back_commits().as_str()),
        "the command's line came: {outcome:?}"
    );
    assert_eq!(
        said.last().copied(),
        Some(BACK_COMMITS_FAILED),
        "the box's failed line is the last: {outcome:?}"
    );
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    let failed_at = lines.iter().rposition(|line| *line == BACK_COMMITS_FAILED);
    let push_at = lines
        .iter()
        .position(|line| *line == "gate: remote sync-back failed: push lib failed (status 1)");
    assert!(failed_at < push_at, "the box says failed before its failure line: {outcome:?}");
}

/// What every back commits line starts with.
const BACK_COMMITS: &str = "gate: remote back commits: ";
/// The box's back commits line for a pair run whose back commits failed or were never made.
const BACK_COMMITS_FAILED: &str = "gate: remote back commits: failed";

/// A back commits line a command prints to pass for the box's, naming the pair `app`, `lib` and `tools`.
fn forged_back_commits() -> String {
    format!("{BACK_COMMITS}app {}, lib {}, tools none", "a".repeat(40), "b".repeat(40))
}

#[test]
fn box_pair_run_that_ends_before_its_command_says_its_back_commits_failed() {
    let case = Case::new("box_pair_run_subfolder_missing");
    let mut payload = changing_two_of_three(&case);
    payload["Subfolder"] = json!("nope");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(
        after_checkout(&payload, &outcome.stderr),
        format!("gate: remote subfolder nope does not exist in the snapshot\n{BACK_COMMITS_FAILED}\n"),
        "{outcome:?}"
    );
}

#[test]
fn box_pair_run_whose_command_the_ceiling_kills_says_its_back_commits_failed() {
    let case = Case::new("box_pair_run_ceiling_kill");
    let forged = forged_back_commits();
    let mut payload = pair_payload(&case, &["lib", "tools"], &[FAKE_TOOL, "err", &forged, "sleep", "600000"]);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    pair_snapshot(
        &case,
        &mut payload,
        &[("a.txt", "main\n")],
        &[("lib", &[("b.txt", "lib\n")]), ("tools", &[("c.txt", "tools\n")])],
    );

    // The whole machine free, so the clock runs with wall time however loaded the machine running the case is.
    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let said = lines_starting(&outcome, BACK_COMMITS);
    assert_eq!(said.first().copied(), Some(forged.as_str()), "the command's line came: {outcome:?}");
    assert_eq!(
        said.last().copied(),
        Some(BACK_COMMITS_FAILED),
        "the box's failed line is the last: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_with_a_pair_names_each_repo_s_back_commit() {
    let case = Case::new("box_run_pair_names_back_commits");
    let payload = changing_two_of_three(&case);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let back = format!("refs/gate-back/{PAIR_KEY}");
    let main = git(&[&format!("--git-dir={}", field(&payload, "Bare")), "rev-parse", &back]);
    let lib = git(&[&format!("--git-dir={}", sibling_bare(&payload, "lib")), "rev-parse", &back]);
    let line = format!("gate: remote back commits: app {main}, lib {lib}, tools none");
    assert_eq!(
        lines(&outcome.stderr).iter().filter(|said| **said == line).count(),
        1,
        "one line names each repo's back commit: {outcome:?}"
    );
}

#[test]
fn box_run_whose_command_changes_nothing_says_its_back_commit_was_not_made() {
    let case = Case::new("box_run_nothing_changed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran there"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let back_none = back_none_said(&payload);
    assert_eq!(
        lines(&outcome.stderr).iter().filter(|said| **said == back_none.as_str()).count(),
        1,
        "one line says the back commit was not made: {outcome:?}"
    );
}

#[test]
fn box_run_whose_command_changes_a_file_says_no_back_commit_none_line() {
    let case = Case::new("box_run_file_changed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran there"]);
    // The file the command writes inside the work folder, which is what makes its back commit.
    let made = shown(&Path::new(field(&payload, "Work")).join("made-on-box.txt"));
    payload["Command"] = json!([FAKE_TOOL, "mark", made]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "the command changed a file: {outcome:?}"
    );
}

#[test]
fn a_box_run_replaces_the_folder_mark_with_its_folder() {
    let case = Case::new("box_run_folder_mark");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "{gate-folder}/a.txt"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let expected = format!("{}/a.txt", field(&payload, "Work"));
    assert!(outcome.stdout.contains(&expected), "the word starts with the run's folder: {outcome:?}");
    assert!(!outcome.stdout.contains("{gate-folder}"), "{outcome:?}");
}

#[test]
fn box_run_with_a_pair_says_no_back_commit_none_line() {
    let case = Case::new("box_run_pair_no_none_line");
    let (payload, _) = changing_pair(&case);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "a pair says its own line: {outcome:?}"
    );
}

/// A pair whose command changes nothing in either repo says the pair's line naming both `none`, and no single-repo
/// `none` line beside it.
#[test]
fn box_run_with_a_pair_that_changes_nothing_says_both_none() {
    let case = Case::new("box_run_pair_nothing_changed");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran there"]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "main\n")], &[("lib", &[("b.txt", "lib\n")])]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = "gate: remote back commits: app none, lib none";
    assert_eq!(
        lines(&outcome.stderr).iter().filter(|line| **line == said).count(),
        1,
        "one line names both repos as none: {outcome:?}"
    );
    assert!(
        !outcome.stderr.contains("gate-remote-back-none:"),
        "a pair says its own line: {outcome:?}"
    );
}

#[test]
fn box_run_with_the_same_siblings_in_another_order_keeps_the_work_folder() {
    let case = Case::new("box_run_same_siblings_other_order");
    let mut payload = pair_payload(&case, &["lib", "tools"], &[FAKE_TOOL, "exit", "0"]);
    pair_snapshot(
        &case,
        &mut payload,
        &[("a.txt", "main\n")],
        &[
            ("lib", &[("b.txt", "lib\n"), (".gitignore", "out/\n")]),
            ("tools", &[("c.txt", "tools\n")]),
        ],
    );
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    let marker = Path::new(&pair_tree(&payload, "lib")).join(r"out\marker.txt");
    fs::create_dir_all(marker.parent().expect("the marker has a folder")).expect("the build output folder can be made");
    fs::write(&marker, "built").expect("the marker can be written");
    let mut reordered = renamed(&payload, 1);
    reordered["Pair"] = json!({"Leaf": "app", "Siblings": ["tools", "lib"]});

    let outcome = run_box(&case, &reordered);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker.exists(), "the same siblings in another order clear nothing");
}

#[test]
fn preflight_of_one_repo_leaves_a_work_folder_laid_out_for_a_pair_alone() {
    let case = Case::new("preflight_one_repo_on_a_pair_folder");
    let (pair, _) = changing_pair(&case);
    assert_eq!(run_box(&case, &pair).code, Some(0), "the pair run lays out the work folder");
    let mut single = renamed(&pair, 1);
    let object = single.as_object_mut().expect("the payload is an object");
    object.remove("Pair");
    object.remove("SiblingSnapshots");
    let work = PathBuf::from(field(&single, "Work"));

    for record in ["pair app lib", "changing"] {
        fs::write(format!("{}.layout", shown(&work)), record).expect("the layout record can be written");
        let outcome = gate_box(&case, "preflight", &self::payload(&single), None);

        passed(&outcome);
        assert_eq!(
            entries_of(&work),
            ["app", "lib"],
            "a record saying {record:?}: the preflight, holding no lock, makes nothing in the work folder: {outcome:?}"
        );
    }
}

#[test]
fn box_run_with_a_pair_never_touches_a_planted_work_git_folder() {
    let case = Case::new("box_run_pair_planted_work_git");
    let (payload, commits) = changing_pair(&case);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    let work = PathBuf::from(field(&payload, "Work"));
    let work_text = shown(&work);
    git(&["init", "-q", &work_text]);
    fs::write(work.join(r".git\canary.txt"), "keep").expect("the canary file can be written");
    let looked = || {
        let config = fs::read(work.join(r".git\config")).expect("the planted config can be read");
        let head = fs::read(work.join(r".git\HEAD")).expect("the planted HEAD can be read");
        (config, head, git(&["-C", &work_text, "for-each-ref"]))
    };
    let before = looked();

    let outcome = run_box(&case, &renamed(&payload, 1));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(fs::read_to_string(work.join(r".git\canary.txt")).expect("the canary file stands"), "keep");
    assert_eq!(looked(), before, "the planted repository's config, HEAD and refs are untouched");
    assert!(
        !work.join(r".git\index").exists(),
        "no git call staged anything in the planted repository"
    );
    assert_eq!(
        git(&["-C", &pair_tree(&payload, "app"), "rev-parse", "HEAD"]),
        commits[0],
        "the main tree is at its snapshot"
    );
}

#[test]
fn box_run_with_a_pair_refuses_a_subfolder_into_a_sibling() {
    let case = Case::new("box_run_pair_subfolder_into_sibling");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    payload["Subfolder"] = json!(r"..\lib");
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains(r"gate: remote subfolder ..\lib is not a folder inside the work folder"),
        "{outcome:?}"
    );
    assert!(!marker.exists(), "the command never ran");
}

#[test]
fn box_run_of_one_repo_on_a_fresh_key_folder_writes_no_layout_record() {
    let case = Case::new("box_run_one_repo_no_layout_record");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let record = format!("{}.layout", field(&payload, "Work"));
    assert!(is_gone(Path::new(&record)), "no record: a run of one repo's layout needs none");
}

/// Why the run of `payload` was refused `layout`: what follows the owner's line, which follows the refusal tag; the
/// outcome refused before the start marker with 75.
fn layout_why(outcome: &Outcome, payload: &Value) -> String {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate-remote-started:"), "refused before the start marker");
    let said = lines(&outcome.stderr);
    let tag = format!("gate-remote-refused: {} layout", field(payload, "Nonce"));
    let refused = said.iter().position(|line| *line == tag).expect("the box says the layout tag");
    let line = format!("gate: not routed: the builder could not clear {PAIR_KEY}'s work folder: ");
    said.get(refused + 1)
        .and_then(|next| next.strip_prefix(line.as_str()))
        .expect("the owner's line follows the tag")
        .to_owned()
}

#[test]
fn box_run_with_a_folder_for_its_layout_record_refuses_with_layout() {
    let case = Case::new("box_run_layout_record_is_a_folder");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let record = PathBuf::from(format!("{}.layout", field(&payload, "Work")));
    fs::create_dir_all(&record).expect("a folder can take the record's name");

    let outcome = run_box(&case, &payload);

    let why = layout_why(&outcome, &payload);
    assert!(why.contains(&shown(&record)), "the line names the record it could not write: {why}");
    assert!(!marker.exists(), "the command never ran");
    assert!(is_real_folder(&record), "the folder at the record's name stands");
}

#[test]
fn box_run_that_cannot_write_a_tree_s_alternates_refuses_with_layout() {
    let case = Case::new("box_run_cannot_write_alternates");
    let marker = case.folder().join("marker");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "mark", &shown(&marker)]);
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    assert_eq!(run_box(&case, &payload).code, Some(0), "the first run lays out the pair");
    fs::remove_file(&marker).expect("the first run's marker can be removed");
    let alternates = Path::new(&pair_tree(&payload, "lib")).join(r".git\objects\info\alternates");
    fs::remove_file(&alternates).expect("the alternates file can be removed");
    fs::create_dir(&alternates).expect("a folder can take the alternates file's name");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(alternates.join("held.txt"))
        .expect("a file in it can be held");
    let again = renamed(&payload, 1);

    let outcome = run_box(&case, &again);

    let why = layout_why(&outcome, &again);
    assert!(why.contains(&shown(&alternates)), "the line names the alternates file: {why}");
    assert!(!marker.exists(), "the command never ran");
    drop(held);
}

#[test]
fn box_run_echoes_a_subfolder_with_control_characters_escaped() {
    let case = Case::new("box_run_subfolder_escaped");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    // One subfolder climbs out of the work folder and one is merely missing in the snapshot, so both refusal lines
    // that show the subfolder are checked; each holds ESC and CR/LF. The missing one is refused after the checkout.
    let subs = [
        (
            "..\\escape\u{1b}\r\n",
            r"..\escape\u{1b}\r\n",
            "is not a folder inside the work folder",
            false,
        ),
        ("missing\u{1b}\r\n", r"missing\u{1b}\r\n", "does not exist in the snapshot", true),
    ];
    for (sub, shown, refusal, checked_out) in subs {
        payload["Subfolder"] = json!(sub);

        let outcome = run_box(&case, &payload);

        assert_eq!(outcome.code, Some(2), "{sub:?}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{sub:?}");
        let said = if checked_out {
            after_checkout(&payload, &outcome.stderr)
        } else {
            outcome.stderr.as_str()
        };
        assert_eq!(
            said,
            format!("gate: remote subfolder {shown} {refusal}\n"),
            "{sub:?}: the refusal shows the subfolder with its control characters escaped"
        );
        assert!(
            !outcome.stderr.contains(['\u{1b}', '\r']),
            "{sub:?}: no raw control character of the subfolder reaches the client"
        );
    }
}

#[test]
fn box_run_echoes_a_command_word_with_control_characters_escaped() {
    let case = Case::new("box_run_command_word_escaped");
    let mut payload = box_payload(&case, "k", &[]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let work = Path::new(field(&payload, "Work"));
    // A bare word is looked for on PATH and found nowhere, so the refusal shows only the word; a relative word with a
    // separator is taken as written and read against the work folder, so the refusal shows the resolved path too. Both
    // hold ESC and CR/LF.
    let resolved = work
        .join("sub")
        .join("no-such-\u{1b}\r\n.exe")
        .to_string_lossy()
        .replace('\u{1b}', r"\u{1b}")
        .replace('\r', r"\r")
        .replace('\n', r"\n");
    let cases = [
        // A word the box cannot find is refused before the start marker; one whose launch fails, after it.
        (
            "gate-suite-no-such-\u{1b}\r\n-program".to_owned(),
            r"gate-suite-no-such-\u{1b}\r\n-program".to_owned(),
            String::new(),
            false,
        ),
        (
            "sub\\no-such-\u{1b}\r\n.exe".to_owned(),
            r"sub\no-such-\u{1b}\r\n.exe".to_owned(),
            format!(" ({resolved})"),
            true,
        ),
    ];
    for (word, shown, shown_resolved, marked) in cases {
        payload["Command"] = json!([word]);

        let outcome = run_box(&case, &payload);

        assert_eq!(outcome.code, Some(127), "{word:?}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{word:?}");
        let marker = format!("{}\n", started_line(&payload));
        let said = after_checkout(&payload, &outcome.stderr);
        let said = if marked {
            said.strip_prefix(&marker).expect("the marker comes first")
        } else {
            said
        };
        let line = said.strip_suffix('\n').expect("the refusal is one line");
        let prefix = format!("gate: could not start {shown}{shown_resolved}: ");
        assert!(
            line.starts_with(&prefix),
            "{word:?}: the refusal shows the word and the resolved path with their control characters escaped: {line:?}"
        );
        assert!(
            !line.contains(['\u{1b}', '\r']),
            "{word:?}: no raw control character of the word reaches the client"
        );
    }
}

#[test]
fn box_run_restores_the_tools_once_for_a_manifest_and_records_its_hash() {
    let case = Case::new("box_run_tools_restore");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.contains("restore: out"),
        "the restore's stdout passes through: {outcome:?}"
    );
    assert!(
        outcome.stderr.contains("restore: note"),
        "the restore's stderr passes through: {outcome:?}"
    );
    assert!(marker.exists(), "the command ran after the restore: {outcome:?}");
    let work = field(&payload, "Work");
    let said = counter_lines(&case);
    assert_eq!(said.len(), 1, "the restore ran once: {outcome:?}");
    assert!(
        said[0].eq_ignore_ascii_case(work),
        "the restore ran in the place folder {work}: {outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(format!("{work}.tools")).expect("the record is written"),
        TOOLS_MANIFEST_HASH,
        "the record holds the walk's hash"
    );
}

#[test]
fn box_run_does_not_restore_again_for_an_unchanged_manifest() {
    let case = Case::new("box_run_tools_unchanged");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);
    let first = run_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(counter_lines(&case).len(), 1, "{first:?}");

    let second = run_box_with_path(&case, &renamed(&payload, 1), Some(&path_for_run(&[stub])));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        !second.stdout.contains("restore: out"),
        "the unchanged manifest restores nothing: {second:?}"
    );
    assert_eq!(counter_lines(&case).len(), 1, "the stub ran once, in the first run");
    assert_eq!(
        fs::read_to_string(&marker).expect("the marker is read").lines().count(),
        2,
        "the command ran in both runs"
    );
}

#[test]
fn box_run_restores_again_when_a_manifest_changes() {
    let case = Case::new("box_run_tools_changed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);
    assert_eq!(
        run_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub)))).code,
        Some(0)
    );

    let changed = push_snapshot(&case, &payload, &[(TOOLS_MANIFEST_PATH, "{\n  \"version\": 2\n}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = run_box_with_path(&case, &renamed(&payload, 1), Some(&path_for_run(&[stub])));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(second.stdout.contains("restore: out"), "the changed manifest restores again: {second:?}");
    assert_eq!(counter_lines(&case).len(), 2, "the stub ran in both runs");
}

#[test]
fn box_run_a_failed_restore_refuses_with_75_and_runs_no_command() {
    let case = Case::new("box_run_tools_failed_restore");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let passing = stub_dotnet(&case, 0);
    let first = run_box_with_path(&case, &payload, Some(&path_for_run(&[passing])));
    assert_eq!(first.code, Some(0), "{first:?}");
    let record = format!("{}.tools", field(&payload, "Work"));
    let written = fs::read(&record).expect("the record is written");

    let changed = push_snapshot(&case, &payload, &[(TOOLS_MANIFEST_PATH, "{\n  \"version\": 2\n}\n")]);
    payload["Snapshot"] = json!(changed);
    let failing = stub_dotnet(&case, 1);
    let outcome = run_box_with_path(&case, &renamed(&payload, 1), Some(&path_for_run(&[failing])));

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let failed = said.iter().position(|line| *line == "gate: remote tool restore failed (status 1)");
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its dotnet tools");
    assert!(
        matches!((failed, refused), (Some(failed), Some(refused)) if failed < refused),
        "the status line comes before the refusal: {outcome:?}"
    );
    assert_eq!(counter_lines(&case).len(), 2, "the failing stub ran: {outcome:?}");
    assert_eq!(
        fs::read_to_string(&marker).expect("the marker is read").lines().count(),
        1,
        "only the first run's command ran"
    );
    assert_eq!(fs::read(&record).expect("the record is read"), written, "the record stands as it was");
    assert!(!has_ref(&payload, "refs/gate-back/k"), "the refused run made no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_failed_restore_reports_the_stub_s_status() {
    let case = Case::new("box_run_tools_failed_status");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 7);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(
        lines(&outcome.stderr).contains(&"gate: remote tool restore failed (status 7)"),
        "the status the restore failed with is the stub's own: {outcome:?}"
    );
    assert!(!marker.exists(), "the command never ran");
    assert!(!Path::new(&format!("{}.tools", field(&payload, "Work"))).exists(), "no record is written");
}

/// The shape of the line the box says once a restore it ran has ended: its elapsed seconds, one decimal.
const RESTORE_TOOK: &str = r"^gate: dotnet tool restore took \d+\.\d s$";

/// The positions of the lines of `stderr` that say how long a restore took.
fn took_positions(stderr: &str) -> Vec<usize> {
    let took = Regex::new(RESTORE_TOOK).expect("the pattern compiles");
    lines(stderr)
        .iter()
        .enumerate()
        .filter(|(_, line)| took.is_match(line))
        .map(|(position, _)| position)
        .collect()
}

#[test]
fn box_run_says_how_long_a_passing_restore_took() {
    let case = Case::new("box_run_tools_took_passing");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(took_positions(&outcome.stderr).len(), 1, "one elapsed line: {outcome:?}");
}

#[test]
fn box_run_says_how_long_a_failing_restore_took_before_its_failure_lines() {
    let case = Case::new("box_run_tools_took_failing");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 7);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let took = took_positions(&outcome.stderr);
    let failed = said.iter().position(|line| *line == "gate: remote tool restore failed (status 7)");
    let tag = refused_line(&payload, "tools");
    let tagged = said.iter().position(|line| *line == tag);
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its dotnet tools");
    assert!(
        matches!(
            (took.as_slice(), failed, tagged, refused),
            ([took], Some(failed), Some(tagged), Some(refused)) if *took < failed && failed < tagged && tagged < refused
        ),
        "one elapsed line, then the status line, the tag and the tools line: {outcome:?}"
    );
}

#[test]
fn box_run_a_work_folder_with_no_manifest_runs_no_restore() {
    let case = Case::new("box_run_tools_no_manifest");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let stub = stub_dotnet(&case, 0);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !counter(&case).exists(),
        "a work folder with no manifest never looks for dotnet: {outcome:?}"
    );
    assert!(
        !outcome.stderr.contains("gate: dotnet tool restore took"),
        "a run that restores nothing says no elapsed line: {outcome:?}"
    );
    assert!(marker.exists(), "the command still ran: {outcome:?}");
    assert!(!Path::new(&format!("{}.tools", field(&payload, "Work"))).exists(), "no record is written");
}

#[test]
fn box_run_finds_a_root_dotnet_tools_json_with_no_config_folder() {
    let case = Case::new("box_run_tools_root_manifest");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("dotnet-tools.json", TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(counter_lines(&case).len(), 1, "{outcome:?}");
    assert!(outcome.stdout.contains("restore: out"), "{outcome:?}");
}

#[test]
fn box_run_prefers_config_dotnet_tools_json_over_the_folders_other_manifest() {
    let case = Case::new("box_run_tools_config_preferred");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(
        &case,
        &mut payload,
        &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST), ("dotnet-tools.json", "{\"loser\": 1}\n")],
    );
    let stub = stub_dotnet(&case, 0);
    let first = run_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(counter_lines(&case).len(), 1, "{first:?}");

    let changed = push_snapshot(&case, &payload, &[("dotnet-tools.json", "{\"loser\": 2}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = run_box_with_path(&case, &renamed(&payload, 1), Some(&path_for_run(&[stub])));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        !second.stdout.contains("restore: out"),
        "the folder's other manifest is not hashed: {second:?}"
    );
    assert_eq!(counter_lines(&case).len(), 1, "the stub ran once");
}

#[test]
fn box_run_restores_from_a_manifest_above_the_place_folder() {
    let case = Case::new("box_run_tools_walk");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    payload["Subfolder"] = json!(r"src\app");
    snapshot(
        &case,
        &mut payload,
        &[("src/.config/dotnet-tools.json", TOOLS_MANIFEST), ("src/app/a.txt", "a\n")],
    );
    let stub = stub_dotnet(&case, 0);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = counter_lines(&case);
    assert_eq!(said.len(), 1, "{outcome:?}");
    let place = Path::new(field(&payload, "Work")).join("src").join("app");
    assert!(
        said[0].eq_ignore_ascii_case(&place.to_string_lossy()),
        "the restore ran in the place folder {place:?}: {outcome:?}"
    );
}

#[test]
fn box_run_of_a_place_with_no_manifest_above_it_restores_nothing() {
    let case = Case::new("box_run_tools_walk_empty_place");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("src/.config/dotnet-tools.json", TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        !counter(&case).exists(),
        "the walk starts at the work folder, above the manifest: {outcome:?}"
    );
}

#[test]
fn box_run_restores_again_when_a_manifest_moves() {
    let case = Case::new("box_run_tools_manifest_moved");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    payload["Subfolder"] = json!("src");
    snapshot(
        &case,
        &mut payload,
        &[(".config/dotnet-tools.json", TOOLS_MANIFEST), ("src/a.txt", "a\n")],
    );
    let stub = stub_dotnet(&case, 0);
    let first = run_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));
    assert_eq!(first.code, Some(0), "{first:?}");
    assert_eq!(counter_lines(&case).len(), 1, "{first:?}");

    // The same bytes at another path: the manifest's path is part of the hash.
    let changed = push_snapshot(&case, &payload, &[("src/dotnet-tools.json", TOOLS_MANIFEST)]);
    payload["Snapshot"] = json!(changed);
    let second = run_box_with_path(&case, &renamed(&payload, 1), Some(&path_for_run(&[stub])));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(second.stdout.contains("restore: out"), "a moved manifest restores again: {second:?}");
    assert_eq!(counter_lines(&case).len(), 2, "the stub ran in both runs");
}

#[test]
fn box_run_never_reads_a_manifest_above_the_work_folder() {
    let case = Case::new("box_run_tools_above_work");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    let beside = Path::new(field(&payload, "Work"))
        .parent()
        .expect("the work folder has a parent")
        .join("dotnet-tools.json");
    fs::write(&beside, TOOLS_MANIFEST).expect("the manifest beside the work folder can be written");
    let stub = stub_dotnet(&case, 0);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!counter(&case).exists(), "the walk stops at the work folder: {outcome:?}");
}

#[test]
fn box_run_without_dotnet_refuses_the_run_with_75() {
    let case = Case::new("box_run_tools_no_dotnet");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[])));

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    // The win32 error `ERROR_FILE_NOT_FOUND`, as `locate` reports a word it does not find.
    let cannot_start = format!("gate: remote could not start the dotnet tool restore: {}", gate_win32::win32_message(2));
    assert_eq!(
        lines(after_checkout(&payload, &outcome.stderr)),
        [
            cannot_start.as_str(),
            "gate: remote tool restore failed (status 1)",
            refused_line(&payload, "tools").as_str(),
            "gate: remote work folder k could not restore its dotnet tools",
        ],
        "{outcome:?}"
    );
    assert!(!marker.exists(), "the command never ran");
}

#[test]
fn a_tools_refusal_is_tagged_and_has_no_marker() {
    let case = Case::new("box_run_tools_tagged");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 7);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = refused_line(&payload, "tools");
    let tagged = said.iter().position(|line| *line == tag);
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its dotnet tools");
    assert!(
        matches!((tagged, refused), (Some(tagged), Some(refused)) if tagged + 1 == refused),
        "the tag comes just before the tools line: {outcome:?}"
    );
    assert_eq!(said.iter().filter(|line| **line == tag).count(), 1, "one tag: {outcome:?}");
    assert!(
        !said.iter().any(|line| line.starts_with("gate-remote-started: ")),
        "no marker: {outcome:?}"
    );
    assert!(!marker.exists(), "the command never ran");
}

/// The line the box says for a stop that came before the command of the job `name` started.
fn stopped_line_for(name: &str) -> String {
    format!("gate: the gate failed while running the command: the job {name} was stopped before the command started")
}

/// The script a stub dotnet runs to hold the restore: a helper that waits for `never` is started and announced
/// (`spawned <pid>`), then the stub waits for `never` too, so the restore runs until something ends it.
fn held_restore(never: &Path) -> String {
    let never_word = shown(never);
    format!("@\"{FAKE_TOOL}\" spawn-wait \"{never_word}\"\r\n@\"{FAKE_TOOL}\" wait \"{never_word}\"\r\n")
}

#[test]
fn box_run_a_stop_during_the_restore_ends_it_and_runs_no_command() {
    let case = Case::new("box_run_tools_stop_during_restore");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet_running(&case, 0, &held_restore(&case.folder().join("never")));
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    // The stop opens the restore's job before it sets the run's signal, so the box, seeing the signal, cannot close the
    // job before the stop finds it: the stop ends the restore itself and says so.
    assert_eq!(
        stopped.stdout,
        format!("gate: remote stopped job {}-tools\n", field(&payload, "Job")),
        "{stopped:?}"
    );
    assert_eq!(stopped.stderr, "", "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the restore fails the run: {outcome:?}");
    // The line names the job that was stopped: the restore's own, named after the run's.
    let said = stopped_line_for(&format!("{}-tools", field(&payload, "Job")));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(!marker.exists(), "the command never ran");
    assert!(!Path::new(&format!("{}.tools", field(&payload, "Work"))).exists(), "no record is written");
    wait_until_gone(helper);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_stop_during_the_sent_project_restore_ends_it_and_runs_no_command() {
    let case = Case::new("box_sent_run_stop_restore");
    let payload = inputs::cold_sent_run(&case);
    let stub = stub_dotnet_running(&case, 0, &held_restore(&case.folder().join("never")));
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(
        stopped.stdout,
        format!("gate: remote stopped job {}-sent-restore\n", field(&payload, "Job")),
        "{stopped:?}"
    );
    assert_eq!(stopped.stderr, "", "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the restore fails the run: {outcome:?}");
    let said = stopped_line_for(&format!("{}-sent-restore", field(&payload, "Job")));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(!outcome.stdout.lines().any(|line| line == "ran"), "the command never ran: {outcome:?}");
    wait_until_gone(helper);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_killed_box_takes_its_restore_with_it() {
    let case = Case::new("box_run_tools_killed_box");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet_running(&case, 0, &held_restore(&case.folder().join("never")));
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));
    let helper = spawned_pid(&running.wait_for_stdout("\n"));
    let restore_job = format!("{}-tools", field(&payload, "Job"));
    // Listed through a handle closed again at once, so the box's is once more the job's only one.
    let restore = OpenedJob::open(&restore_job)
        .expect("the restore's job can be looked for")
        .expect("the restore runs in its job")
        .process_ids()
        .expect("the restore's processes can be listed");
    assert!(restore.contains(&helper), "the helper is in the restore's job: {restore:?}");

    // As a lost connection's cut kills the box before any stop reaches it.
    let killed = running.kill();

    // The box held the restore's job's last handle, so its death ended every process in that job.
    for pid in restore {
        wait_until_gone(pid);
    }
    assert!(!marker.exists(), "the command never ran: {killed:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_ends_a_process_the_restore_left_running() {
    let case = Case::new("box_run_tools_restore_leftover");
    let marker = case.folder().join("marker");
    let spawned = case.folder().join("spawned.txt");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    // The stub starts a helper that waits for a file no one makes, its standard output a file of the case's and its
    // standard error NUL, not the restore's pipes, and exits 0 without waiting for it.
    let script = format!(
        "@\"{FAKE_TOOL}\" spawn-wait \"{}\" >\"{}\" 2>nul\r\n",
        shown(&case.folder().join("never")),
        shown(&spawned)
    );
    let stub = stub_dotnet_running(&case, 0, &script);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker.exists(), "the command ran after the restore: {outcome:?}");
    let helper = spawned_pid(&fs::read_to_string(&spawned).expect("the helper's pid is written"));
    wait_until_gone(helper);
}

#[test]
fn box_run_never_truncates_a_file_hard_linked_as_the_record() {
    let case = Case::new("box_run_tools_record_hard_link");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);
    let record = format!("{}.tools", field(&payload, "Work"));
    let other = case.folder().join("other.txt");
    fs::write(&other, "keep these bytes\n").expect("the other file can be written");
    fs::hard_link(&other, &record).expect("the record can be made a second name of the other file");

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(1), "a record that cannot be written fails the box: {outcome:?}");
    let refused = format!("gate: remote could not write {record}: ");
    assert!(
        outcome.stderr.lines().any(|line| line.starts_with(&refused)),
        "{refused:?} in {outcome:?}"
    );
    assert_eq!(
        fs::read_to_string(&other).expect("the other file is read"),
        "keep these bytes\n",
        "the file the record names too keeps its bytes"
    );
    assert!(!marker.exists(), "the command never ran");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_stop_before_the_restore_runs_no_restore() {
    let case = Case::new("box_run_tools_stop_before_restore");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);
    let go = case.folder().join("go");
    stub_git(&stub, &go);
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));
    wait_until("the box parked in its back ref reset, before the restore", || {
        go.with_extension("parked").exists()
    });

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop before the restore fails the run: {outcome:?}");
    let said = stopped_line_for(field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(!counter(&case).exists(), "the restore never ran: {outcome:?}");
    assert!(!marker.exists(), "the command never ran");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_record_that_is_a_folder_fails_with_status_1() {
    let case = Case::new("box_run_tools_record_folder");
    let marker = case.folder().join("marker");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let stub = stub_dotnet(&case, 0);
    let record = format!("{}.tools", field(&payload, "Work"));
    fs::create_dir_all(&record).expect("a folder can be put where the record goes");

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));

    assert_eq!(outcome.code, Some(1), "a record that cannot be written fails the box: {outcome:?}");
    let refused = format!("gate: remote could not write {record}: ");
    assert!(
        outcome.stderr.lines().any(|line| line.starts_with(&refused)),
        "{refused:?} in {outcome:?}"
    );
    assert!(outcome.stdout.contains("restore: out"), "the restore ran before the write: {outcome:?}");
    assert!(!marker.exists(), "the command never ran");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The lockfile a pnpm case's snapshot holds, and its path at the work folder's root.
const PNPM_LOCKFILE: &str = "lockfileVersion: '9.0'\n";
const PNPM_LOCKFILE_PATH: &str = "pnpm-lock.yaml";
/// The ignore file of a pnpm case's snapshot, ignoring `node_modules` with the folder pattern most repos use.
const NODE_MODULES_IGNORED: (&str, &str) = (".gitignore", "node_modules/\n");

/// A folder holding a `pnpm.cmd` that stands for pnpm, both the box's install and the command: each call appends
/// `{working folder}|{arguments}|CI={%CI%}` to the case's counter file; an `install` then runs the batch script
/// `before`, makes `node_modules` in its working folder, prints `install: out` and exits with `exit`, and any other
/// call exits 0. A case passes it through [`path_for_pnpm`], so its `PATH` holds this pnpm and no other.
fn stub_pnpm(case: &Case, exit: i32, before: &str) -> PathBuf {
    let stub = case.folder().join(format!("stub-pnpm-{exit}"));
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(stub.join("pnpm.cmd"), stub_script(case, "install", "", exit, before)).expect("the pnpm stub can be written");
    stub
}

/// A folder holding a `bun.cmd` and a `bunx.cmd` that stand for bun and bunx as [`stub_pnpm`]'s `pnpm.cmd` stands for
/// pnpm, each call's arguments in the counter file led by `bun ` or `bunx `, so a case tells which program the box ran.
/// A case passes it through [`path_for_bun`], so its `PATH` holds this bun and bunx and no other.
fn stub_bun(case: &Case, exit: i32, before: &str) -> PathBuf {
    let stub = case.folder().join(format!("stub-bun-{exit}"));
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    for program in ["bun", "bunx"] {
        fs::write(
            stub.join(format!("{program}.cmd")),
            stub_script(case, "install", &format!("{program} "), exit, before),
        )
        .expect("the bun stub can be written");
    }
    stub
}

/// A folder holding an `npm.cmd` and an `npx.cmd` that stand for npm and npx as [`stub_bun`]'s stand for bun and bunx,
/// each call's arguments in the counter file led by `npm ` or `npx `, so a case tells which program the box ran; the
/// install is the call whose first word is `ci`, npm's.
fn stub_npm(case: &Case, exit: i32, before: &str) -> PathBuf {
    let stub = case.folder().join(format!("stub-npm-{exit}"));
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    for program in ["npm", "npx"] {
        fs::write(
            stub.join(format!("{program}.cmd")),
            stub_script(case, "ci", &format!("{program} "), exit, before),
        )
        .expect("the npm stub can be written");
    }
    stub
}

/// The batch script of a package manager stub: each call appends `{working folder}|{tag}{arguments}|CI={%CI%}` to the
/// case's counter file; a call whose first word is `verb` then runs the batch script `before`, makes `node_modules` in
/// its working folder, prints `install: out` and exits with `exit`, and any other call exits 0.
fn stub_script(case: &Case, verb: &str, tag: &str, exit: i32, before: &str) -> String {
    format!(
        concat!(
            "@echo off\r\n>>\"{counter}\" echo %CD%^|{tag}%*^|CI=%CI%\r\nif not \"%1\"==\"{verb}\" exit /b 0\r\n",
            "{before}if not exist node_modules mkdir node_modules\r\necho install: out\r\nexit /b {exit}\r\n"
        ),
        counter = shown(&counter(case)),
        verb = verb,
        tag = tag,
        before = before,
        exit = exit,
    )
}

/// Whether `folder` holds a `program` named with any of the extensions a `PATHEXT` search tries.
fn holds(folder: &Path, program: &str) -> bool {
    ["exe", "cmd", "bat", "com"]
        .iter()
        .any(|extension| folder.join(format!("{program}.{extension}")).is_file())
}

/// [`path_for_run`] less every folder holding one of `programs` too, after `folders`.
fn path_without(folders: &[PathBuf], programs: &[&str]) -> OsString {
    let own = path_for_run(&[]);
    let without = std::env::split_paths(&own).filter(|folder| !programs.iter().any(|program| holds(folder, program)));
    std::env::join_paths(folders.iter().cloned().chain(without)).expect("the folders join into a PATH")
}

/// [`path_for_run`] less every folder holding a `pnpm` too, so the box finds the stub's pnpm or none.
fn path_for_pnpm(folders: &[PathBuf]) -> OsString {
    path_without(folders, &["pnpm"])
}

/// [`path_for_run`] less every folder holding a `bun` or a `bunx` too, so the box finds the stub's bun or none.
fn path_for_bun(folders: &[PathBuf]) -> OsString {
    path_without(folders, &["bun", "bunx"])
}

/// [`path_for_run`] less every folder holding an `npm` or an `npx` too, so the box finds the stub's npm or none.
fn path_for_npm(folders: &[PathBuf]) -> OsString {
    path_without(folders, &["npm", "npx"])
}

/// `gate box run` of `payload` with `PATH` set to `path` and no `CI` variable, so only the box's install sets one; a
/// bun case's too.
fn pnpm_box(case: &Case, payload: &Value, path: &OsString) -> BoxCall {
    let mut call = box_call(case, &["box", "run"], &self::payload(payload));
    call.env("PATH", path);
    call.env_remove("CI");
    call
}

/// The calls the case's stub pnpm saw, each `{working folder}|{arguments}|CI={value}`, the folder in upper case; with
/// [`stub_bun`] too, its calls' arguments led by `bun ` or `bunx `.
fn pnpm_calls(case: &Case) -> Vec<String> {
    counter_lines(case)
        .iter()
        .map(|line| match line.split_once('|') {
            Some((folder, rest)) => format!("{}|{rest}", folder.to_uppercase()),
            None => line.clone(),
        })
        .collect()
}

/// The call of the box's install the stub pnpm sees in `folder`.
fn install_call(folder: &str) -> String {
    format!("{}|install --frozen-lockfile|CI=true", folder.to_uppercase())
}

/// The call of the box's install the stub bun sees in `folder`.
fn bun_install_call(folder: &str) -> String {
    format!("{}|bun install --frozen-lockfile|CI=true", folder.to_uppercase())
}

/// How many of the stub bun's calls were installs.
fn bun_installs(case: &Case) -> usize {
    pnpm_calls(case)
        .iter()
        .filter(|call| call.contains("|bun install --frozen-lockfile|"))
        .count()
}

/// The call of the box's install the stub npm sees in `folder`, its program `npm` even for an npx command.
fn npm_install_call(folder: &str) -> String {
    format!("{}|npm ci --ignore-scripts --no-audit --no-fund|CI=true", folder.to_uppercase())
}

/// How many of the stub npm's calls were installs.
fn npm_installs(case: &Case) -> usize {
    pnpm_calls(case)
        .iter()
        .filter(|call| call.contains("|npm ci --ignore-scripts --no-audit --no-fund|"))
        .count()
}

/// The call of the command `words` the stub pnpm sees in `folder`, run without a `CI` variable; a stub bun's or
/// bunx's command has its program as its first word.
fn command_call(folder: &str, words: &str) -> String {
    format!("{}|{words}|CI=", folder.to_uppercase())
}

/// How many of the stub pnpm's calls were installs.
fn installs(case: &Case) -> usize {
    pnpm_calls(case)
        .iter()
        .filter(|call| call.contains("|install --frozen-lockfile|"))
        .count()
}

/// Whether `outcome` said the pnpm install's elapsed line, ending in `tail` after the seconds.
fn said_install_took(outcome: &Outcome, tail: &str) -> bool {
    said_took(outcome, "pnpm", tail)
}

/// Whether `outcome` said the elapsed line of the install of the manager `name`, ending in `tail` after the seconds.
fn said_took(outcome: &Outcome, name: &str, tail: &str) -> bool {
    let shape = Regex::new(&format!(r"^gate: {name} install took \d+\.\d s{}$", regex::escape(tail))).expect("the pattern compiles");
    outcome.stderr.lines().any(|line| shape.is_match(line))
}

/// The packages record of `payload`'s work folder.
fn packages_record(payload: &Value) -> String {
    format!("{}.packages", field(payload, "Work"))
}

#[test]
fn box_run_installs_pnpm_packages_before_a_pnpm_command() {
    let case = Case::new("box_run_pnpm_install");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(
        &case,
        &mut payload,
        &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let stub = stub_pnpm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), command_call(work, "run x")],
        "the install in the work root with CI=true, then the command: {outcome:?}"
    );
    assert!(
        outcome.stdout.contains("install: out"),
        "the install's output passes through: {outcome:?}"
    );
    assert!(said_install_took(&outcome, ""), "the elapsed line, no folder for the root: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "the root's line: {record:?}");
    assert!(Path::new(work).join("node_modules").is_dir(), "the install's folder stays");
}

#[test]
fn box_run_skips_the_pnpm_install_while_the_lockfile_and_node_modules_are_unchanged() {
    let case = Case::new("box_run_pnpm_unchanged");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "{first:?}");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), command_call(work, "run x"), command_call(work, "run x")],
        "one install, the command in both runs: {second:?}"
    );
    assert!(!second.stderr.contains("gate: pnpm install took"), "{second:?}");
}

#[test]
fn box_run_installs_again_when_the_lockfile_changes() {
    let case = Case::new("box_run_pnpm_lockfile_changed");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");

    let changed = push_snapshot(&case, &payload, &[(PNPM_LOCKFILE_PATH, "lockfileVersion: '9.1'\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(installs(&case), 2, "the changed lockfile installs again: {second:?}");
    assert!(said_install_took(&second, ""), "{second:?}");
    assert_ne!(
        fs::read_to_string(packages_record(&payload)).expect("the record is read"),
        record,
        "the record holds the new hash"
    );
}

#[test]
fn box_run_installs_again_when_node_modules_is_gone() {
    let case = Case::new("box_run_pnpm_node_modules_gone");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    fs::remove_dir_all(Path::new(field(&payload, "Work")).join("node_modules")).expect("node_modules can be removed");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(installs(&case), 2, "a missing node_modules installs again: {second:?}");
}

#[test]
fn box_run_installs_in_the_dir_folder_and_names_it() {
    let case = Case::new("box_run_pnpm_dir");
    let mut payload = box_payload(&case, "k", &["pnpm", "--dir", "sub", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, ("sub/pnpm-lock.yaml", PNPM_LOCKFILE)]);
    let stub = stub_pnpm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(&format!(r"{work}\sub")), command_call(work, "--dir sub run x")],
        "the install in the folder `--dir` names: {outcome:?}"
    );
    assert!(said_install_took(&outcome, " in sub"), "the line names the folder: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^sub\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "the folder's line: {record:?}");
}

#[test]
fn box_run_does_not_install_without_a_lockfile_or_for_another_program() {
    let case = Case::new("box_run_pnpm_no_lockfile");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, ("package.json", "{}\n")]);
    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        pnpm_calls(&case),
        [command_call(field(&payload, "Work"), "run x")],
        "no install: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("pnpm install"), "nothing is said: {outcome:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");

    let other = Case::new("box_run_pnpm_other_program");
    let marker = other.folder().join("marker");
    let mut payload = box_payload(&other, "k", &[FAKE_TOOL, "mark", &shown(&marker)]);
    snapshot(&other, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let outcome = pnpm_box(&other, &payload, &path_for_pnpm(&[stub_pnpm(&other, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(marker.exists(), "the command ran: {outcome:?}");
    assert!(pnpm_calls(&other).is_empty(), "another program installs nothing: {outcome:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_refuses_tools_when_the_pnpm_install_fails() {
    let case = Case::new("box_run_pnpm_install_fails");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    assert_eq!(
        pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read().code,
        Some(0)
    );
    let record = fs::read(packages_record(&payload)).expect("the record is written");

    let changed = push_snapshot(&case, &payload, &[(PNPM_LOCKFILE_PATH, "lockfileVersion: '9.1'\n")]);
    payload["Snapshot"] = json!(changed);
    let second = renamed(&payload, 1);
    let outcome = pnpm_box(&case, &second, &path_for_pnpm(&[stub_pnpm(&case, 3, "")])).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = refused_line(&second, "tools");
    let failed = said.iter().position(|line| *line == "gate: remote package restore failed (status 3)");
    let tagged = said.iter().position(|line| *line == tag);
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its pnpm packages");
    assert!(
        matches!((failed, tagged, refused), (Some(failed), Some(tagged), Some(refused)) if failed < tagged && tagged + 1 == refused),
        "the status line, then the tag just before the packages line: {outcome:?}"
    );
    assert!(said_install_took(&outcome, ""), "the elapsed line of a failed install: {outcome:?}");
    assert!(
        !said.iter().any(|line| line.starts_with("gate-remote-started: ")),
        "the command never started: {outcome:?}"
    );
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case).last(),
        Some(&install_call(work)),
        "the failed install was the last call: {outcome:?}"
    );
    assert_eq!(installs(&case), 2, "{outcome:?}");
    assert_eq!(
        fs::read(packages_record(&payload)).expect("the record is read"),
        record,
        "the record stands"
    );
    assert!(!has_ref(&payload, "refs/gate-back/k"), "the refused run made no back commit");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A crashed install's exit status, heap corruption, as `cmd` writes it.
const HEAP_CORRUPTION: i32 = -1_073_740_940;
/// The line the box says before it runs a pnpm install that crashed with [`HEAP_CORRUPTION`] once more.
const CRASHED_ONCE_MORE: &str = "gate: remote pnpm install crashed (status 0xC0000374); installing once more";

/// The batch lines that end a stub's first install with [`HEAP_CORRUPTION`], noted by a file in the case's folder, so
/// each later install goes on to the stub's own exit.
fn crashing_once(case: &Case) -> String {
    let crashed = shown(&case.folder().join("crashed"));
    format!("if not exist \"{crashed}\" (type nul>\"{crashed}\" & exit /b {HEAP_CORRUPTION})\r\n")
}

/// The run of a `pnpm run x` case whose stub pnpm ends its install with `exit` after `before`, and its payload.
fn pnpm_run(case: &Case, exit: i32, before: &str) -> (Value, Outcome) {
    let payload = pnpm_payload(case, &[]);
    let path = path_for_pnpm(&[stub_pnpm(case, exit, before)]);
    let outcome = pnpm_box(case, &payload, &path).finish_read();
    (payload, outcome)
}

/// How often `outcome` said that a crashed install is run once more.
fn said_crashed(outcome: &Outcome) -> usize {
    lines(&outcome.stderr).iter().filter(|line| line.contains("install crashed")).count()
}

/// Asserts that `outcome` refused the run for an install that failed with `status` after `installs_run` installs, and
/// recorded nothing.
fn assert_refused_install(case: &Case, payload: &Value, outcome: &Outcome, status: i32, installs_run: usize) {
    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let failed = format!("gate: remote package restore failed (status {status})");
    assert!(lines(&outcome.stderr).contains(&failed.as_str()), "{failed:?} in {outcome:?}");
    assert_eq!(installs(case), installs_run, "{outcome:?}");
    assert_eq!(pnpm_calls(case).len(), installs_run, "the command never ran: {outcome:?}");
    assert!(!Path::new(&packages_record(payload)).exists(), "no record");
}

#[test]
fn box_run_installs_once_more_after_an_install_crashes() {
    let case = Case::new("box_run_pnpm_install_crashes_once");

    let (payload, outcome) = pnpm_run(&case, 0, &crashing_once(&case));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(lines(&outcome.stderr).contains(&CRASHED_ONCE_MORE), "{outcome:?}");
    assert_eq!(said_crashed(&outcome), 1, "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), install_call(work), command_call(work, "run x")],
        "two installs, then the command: {outcome:?}"
    );
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    assert_eq!(record.lines().count(), 1, "one line for the folder: {record:?}");
}

#[test]
fn box_run_refuses_tools_when_the_install_crashes_twice() {
    let case = Case::new("box_run_pnpm_install_crashes_twice");
    // 0xC0000005, an access violation.
    let second = -1_073_741_819;

    let (payload, outcome) = pnpm_run(&case, second, &crashing_once(&case));

    assert_refused_install(&case, &payload, &outcome, second, 2);
    assert_eq!(said_crashed(&outcome), 1, "a second crash is not run again: {outcome:?}");
}

#[test]
fn box_run_refuses_tools_when_the_install_after_a_crash_fails() {
    let case = Case::new("box_run_pnpm_install_crashes_then_fails");

    let (payload, outcome) = pnpm_run(&case, 3, &crashing_once(&case));

    assert_refused_install(&case, &payload, &outcome, 3, 2);
    assert_eq!(said_crashed(&outcome), 1, "{outcome:?}");
}

#[test]
fn box_run_an_ordinary_install_failure_is_not_retried() {
    let case = Case::new("box_run_pnpm_install_fails_once");

    let (payload, outcome) = pnpm_run(&case, 3, "");

    assert_refused_install(&case, &payload, &outcome, 3, 1);
    assert_eq!(said_crashed(&outcome), 0, "{outcome:?}");
}

#[test]
fn box_run_an_install_ended_by_control_c_is_not_retried() {
    let case = Case::new("box_run_pnpm_install_control_c");
    // 0xC000013A, STATUS_CONTROL_C_EXIT.
    let control_c = -1_073_741_510;

    let (payload, outcome) = pnpm_run(&case, control_c, "");

    assert_refused_install(&case, &payload, &outcome, control_c, 1);
    assert_eq!(said_crashed(&outcome), 0, "{outcome:?}");
}

#[test]
fn box_run_an_install_ended_by_a_libuv_error_is_not_retried() {
    let case = Case::new("box_run_pnpm_install_libuv_error");
    // libuv's EPERM, which npm exits with.
    let eperm = -4048;

    let (payload, outcome) = pnpm_run(&case, eperm, "");

    assert_refused_install(&case, &payload, &outcome, eperm, 1);
    assert_eq!(said_crashed(&outcome), 0, "{outcome:?}");
}

#[test]
fn box_run_refuses_tools_when_pnpm_cannot_start() {
    let case = Case::new("box_run_pnpm_cannot_start");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[])).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    // The win32 error `ERROR_FILE_NOT_FOUND`, as `locate` reports a word it does not find.
    let cannot_start = format!("gate: remote could not start the pnpm install: {}", gate_win32::win32_message(2));
    assert_eq!(
        lines(after_checkout(&payload, &outcome.stderr)),
        [
            cannot_start.as_str(),
            "gate: remote package restore failed (status 1)",
            refused_line(&payload, "tools").as_str(),
            "gate: remote work folder k could not restore its pnpm packages",
        ],
        "{outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
    assert!(!has_ref(&payload, "refs/gate-back/k"), "the refused run made no back commit");
}

#[test]
fn box_run_skips_the_install_when_node_modules_is_not_ignored() {
    let case = Case::new("box_run_pnpm_not_ignored");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "the command still runs: {outcome:?}");
    assert!(
        lines(&outcome.stderr).contains(&"gate: remote pnpm install skipped: node_modules is not ignored in ."),
        "{outcome:?}"
    );
    assert_eq!(
        pnpm_calls(&case),
        [command_call(field(&payload, "Work"), "run x")],
        "no install: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_stops_a_pnpm_install_and_names_its_job() {
    let case = Case::new("box_run_pnpm_stop_during_install");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)]);
    let stub = stub_pnpm(&case, 0, &held_restore(&case.folder().join("never")));
    let running = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).start();
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = running.finish_read();

    let job = format!("{}-packages", field(&payload, "Job"));
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(stopped.stdout, format!("gate: remote stopped job {job}\n"), "{stopped:?}");
    assert_eq!(stopped.stderr, "", "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the install fails the run: {outcome:?}");
    let said = stopped_line_for(&job);
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(field(&payload, "Work"))],
        "the command never ran: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record is written");
    wait_until_gone(helper);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A pnpm case's payload of `pnpm run x` with `files` snapshotted beside the ignore file and the lockfile.
fn pnpm_payload(case: &Case, files: &[(&str, &str)]) -> Value {
    let mut payload = box_payload(case, "k", &["pnpm", "run", "x"]);
    let mut all = vec![NODE_MODULES_IGNORED, (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE)];
    all.extend_from_slice(files);
    snapshot(case, &mut payload, &all);
    payload
}

#[test]
fn box_run_installs_again_when_npmrc_changes() {
    let case = Case::new("box_run_pnpm_npmrc_changed");
    let mut payload = pnpm_payload(&case, &[(".npmrc", "a=1\n")]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let changed = push_snapshot(&case, &payload, &[(".npmrc", "a=2\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(installs(&case), 2, "a changed .npmrc installs again: {second:?}");
}

#[test]
fn box_run_runs_the_pnpm_install_with_the_restricted_token() {
    let case = Case::new("box_run_pnpm_token");
    let payload = pnpm_payload(&case, &[]);
    let token = case.folder().join("token.txt");
    let stub = stub_pnpm(&case, 0, &format!("\"{FAKE_TOOL}\" token >\"{}\"\r\n", shown(&token)));

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the install wrote its token's facts");
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.contains(&"not-elevated"), "{lines:?}");
    assert!(lines.contains(&"owner user"), "{lines:?}");
    assert!(lines.contains(&restricted_dacl_line().as_str()), "the restricted token's DACL: {lines:?}");
}

#[test]
fn a_sent_project_restore_runs_with_the_restricted_token() {
    let case = Case::new("box_sent_run_restore_token");
    let payload = inputs::cold_sent_run(&case);
    let token = case.folder().join("token.txt");
    let stub = stub_dotnet_running(&case, 0, &format!("\"{FAKE_TOOL}\" token >\"{}\"\r\n", shown(&token)));

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the restore wrote its token's facts");
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.contains(&"not-elevated"), "{lines:?}");
    assert!(lines.contains(&"owner user"), "{lines:?}");
    assert!(lines.contains(&restricted_dacl_line().as_str()), "the restricted token's DACL: {lines:?}");
}

/// The words of the restore the framework override cases send as `PreRestore`.
const PRE_RESTORE: [&str; 3] = ["restore", "p.csproj", "-p:TargetFramework=net8.0"];

/// The run payload of `command` in the work folder `k`, its snapshot tracking the project `p.csproj`, with the
/// `PreRestore` of [`PRE_RESTORE`].
fn pre_restore_payload(case: &Case, command: &[&str]) -> Value {
    let mut payload = box_payload(case, "k", command);
    snapshot(case, &mut payload, &[("p.csproj", "<Project />\n")]);
    payload["PreRestore"] = json!(PRE_RESTORE);
    payload
}

/// The lines of the case's words file, one per call of a [`stub_dotnet_words`], none when no stub ran.
fn dotnet_word_lines(case: &Case) -> Vec<String> {
    fs::read_to_string(dotnet_words(case))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_run_with_a_pre_restore_restores_the_framework_override_before_its_command() {
    let case = Case::new("box_pre_restore_order");
    let payload = pre_restore_payload(&case, &["dotnet", "build", "p.csproj", "-p:TargetFramework=net8.0", "--no-restore"]);
    let stub = stub_dotnet_words(&case, 0, false);

    let run = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(run.code, Some(0), "{run:?}");
    let called = dotnet_word_lines(&case);
    assert_eq!(
        called.iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
        // The stub is a batch file, so the box quotes a word holding `=` for cmd in both calls alike.
        [
            r#"restore p.csproj "-p:TargetFramework=net8.0""#,
            r#"build p.csproj "-p:TargetFramework=net8.0" --no-restore"#
        ],
        "the restore first, then the command with its --no-restore: {run:?}"
    );
    assert!(
        lines(&run.stderr)
            .iter()
            .any(|line| line.starts_with("gate: restore for the framework override took ") && line.ends_with(" s")),
        "the took line: {run:?}"
    );
}

#[test]
fn a_failing_framework_override_restore_refuses_the_run_tools_and_runs_no_command() {
    let case = Case::new("box_pre_restore_fails");
    let marker = case.folder().join("marker");
    let payload = pre_restore_payload(&case, &[FAKE_TOOL, "mark", &shown(&marker)]);
    let stub = stub_dotnet_words(&case, 1, false);

    let run = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(run.code, Some(75), "{run:?}");
    let said = lines(&run.stderr);
    let failed = said
        .iter()
        .position(|line| *line == "gate: remote restore for the framework override failed (status 1)");
    let tagged = said.iter().position(|line| *line == refused_line(&payload, "tools"));
    assert!(
        matches!((failed, tagged), (Some(failed), Some(tagged)) if failed < tagged),
        "the failure line, then the tools tag: {run:?}"
    );
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its framework override");
    assert!(
        matches!((tagged, refused), (Some(tagged), Some(refused)) if tagged + 1 == refused),
        "the tag comes just before the framework override line: {run:?}"
    );
    assert!(!marker.exists(), "the command never ran: {run:?}");
}

#[test]
fn a_framework_override_restore_that_cannot_start_refuses_the_run_tools_and_runs_no_command() {
    let case = Case::new("box_pre_restore_no_dotnet");
    let marker = case.folder().join("marker");
    let payload = pre_restore_payload(&case, &[FAKE_TOOL, "mark", &shown(&marker)]);

    let run = run_box_with_path(&case, &payload, Some(&path_for_run(&[])));

    assert_eq!(run.code, Some(75), "{run:?}");
    // The win32 error `ERROR_FILE_NOT_FOUND`, as `locate` reports a word it does not find.
    let cannot_start = format!(
        "gate: remote could not start the restore for the framework override: {}",
        gate_win32::win32_message(2)
    );
    assert_eq!(
        lines(after_checkout(&payload, &run.stderr)),
        [
            cannot_start.as_str(),
            refused_line(&payload, "tools").as_str(),
            "gate: remote work folder k could not restore its framework override",
        ],
        "{run:?}"
    );
    assert!(!marker.exists(), "the command never ran: {run:?}");
}

#[test]
fn a_framework_override_restore_runs_after_the_tool_restore_and_before_the_command() {
    let case = Case::new("box_pre_restore_after_tools");
    let mut payload = box_payload(&case, "k", &["dotnet", "build", "p.csproj", "--no-restore"]);
    snapshot(
        &case,
        &mut payload,
        &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST), ("p.csproj", "<Project />\n")],
    );
    payload["PreRestore"] = json!(PRE_RESTORE);
    let stub = stub_dotnet_words(&case, 0, false);

    let run = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(
        dotnet_word_lines(&case).iter().map(|line| line.trim_end()).collect::<Vec<_>>(),
        [
            "tool restore",
            r#"restore p.csproj "-p:TargetFramework=net8.0""#,
            "build p.csproj --no-restore"
        ],
        "the tool restore, then the framework override, then the command: {run:?}"
    );
}

#[test]
fn a_malformed_pre_restore_is_a_usage_error() {
    let case = Case::new("box_pre_restore_malformed");
    let line = "gate: box payload PreRestore must be a non-empty list of non-empty texts";
    // One run lays the work folder out, so each refusal is shown to leave it as it was.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    assert_eq!(run_box(&case, &renamed(&payload, 1)).code, Some(0), "the first run lays the folder out");
    let laid = work_entries(&payload);

    for pre_restore in [json!("restore p.csproj"), json!([]), json!(["restore", ""]), json!(["restore", 1])] {
        let mut refused = payload.clone();
        refused["PreRestore"] = pre_restore.clone();

        let outcome = run_box(&case, &refused);

        assert_eq!(outcome.code, Some(2), "{pre_restore}: {outcome:?}");
        assert_eq!(outcome.stdout, "", "{pre_restore}");
        assert_eq!(outcome.stderr, format!("{line}\n"), "{pre_restore}: {outcome:?}");
        assert_eq!(work_entries(&payload), laid, "nothing is checked out or run: {pre_restore}");
    }
}

#[test]
fn a_run_without_a_pre_restore_runs_no_framework_override_restore() {
    let case = Case::new("box_pre_restore_none");
    let mut payload = pre_restore_payload(&case, &[FAKE_TOOL, "out", "ran"]);
    payload.as_object_mut().expect("an object").remove("PreRestore");
    let stub = stub_dotnet_words(&case, 0, false);

    let run = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(restore_lines(&case), Vec::<String>::new(), "{run:?}");
    assert!(!run.stderr.contains("framework override"), "{run:?}");
}

#[test]
fn a_stop_during_the_framework_override_restore_ends_it_and_runs_no_command() {
    let case = Case::new("box_pre_restore_stop");
    let marker = case.folder().join("marker");
    let payload = pre_restore_payload(&case, &[FAKE_TOOL, "mark", &shown(&marker)]);
    let stub = stub_dotnet_running(&case, 0, &held_restore(&case.folder().join("never")));
    let running = start_box_with_path(&case, &payload, Some(&path_for_run(std::slice::from_ref(&stub))));
    let helper = spawned_pid(&running.wait_for_stdout("\n"));

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(
        stopped.stdout,
        format!("gate: remote stopped job {}-sent-restore\n", field(&payload, "Job")),
        "{stopped:?}"
    );
    assert_eq!(stopped.stderr, "", "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop during the restore fails the run: {outcome:?}");
    let said = stopped_line_for(&format!("{}-sent-restore", field(&payload, "Job")));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(!marker.exists(), "the command never ran: {outcome:?}");
    wait_until_gone(helper);
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_framework_override_restore_runs_with_the_restricted_token_and_the_caller_s_env() {
    let case = Case::new("box_pre_restore_context");
    let mut payload = pre_restore_payload(&case, &[FAKE_TOOL, "out", "ran"]);
    payload["Env"] = json!({"GATE1256_PROBE": "from the caller"});
    let token = case.folder().join("token.txt");
    let told = case.folder().join("told.txt");
    let before = format!(
        "\"{FAKE_TOOL}\" token >\"{}\"\r\necho %GATE1256_PROBE%>\"{}\"\r\n",
        shown(&token),
        shown(&told)
    );
    let stub = stub_dotnet_running(&case, 0, &before);

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the restore wrote its token's facts");
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.contains(&"not-elevated"), "{lines:?}");
    assert!(lines.contains(&"owner user"), "{lines:?}");
    assert!(lines.contains(&restricted_dacl_line().as_str()), "the restricted token's DACL: {lines:?}");
    let env = fs::read_to_string(&told).expect("the restore wrote what it was told");
    assert_eq!(env.trim_end(), "from the caller", "{outcome:?}");
}

#[test]
fn a_tool_restore_keeps_the_box_s_token() {
    let case = Case::new("box_run_tools_restore_token");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let token = case.folder().join("token.txt");
    let stub = stub_dotnet_running(&case, 0, &format!("\"{FAKE_TOOL}\" token >\"{}\"\r\n", shown(&token)));

    let outcome = run_box_with_path(&case, &payload, Some(&path_for_run(&[stub])));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the restore wrote its token's facts");
    // The facts of a child of this suite, whose token the box's is: a suite a builder runs holds the restricted token itself.
    let own = Command::new(FAKE_TOOL).arg("token").output().expect("the tool can be run");
    assert_eq!(said, String::from_utf8_lossy(&own.stdout), "the box's own token: {outcome:?}");
}

#[test]
fn box_run_a_killed_box_takes_its_pnpm_install_with_it() {
    let case = Case::new("box_run_pnpm_killed_box");
    let payload = pnpm_payload(&case, &[]);
    let stub = stub_pnpm(&case, 0, &held_restore(&case.folder().join("never")));
    let running = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).start();
    let helper = spawned_pid(&running.wait_for_stdout("\n"));
    let install_job = format!("{}-packages", field(&payload, "Job"));
    // Listed through a handle closed again at once, so the box's is once more the job's only one.
    let install = OpenedJob::open(&install_job)
        .expect("the install's job can be looked for")
        .expect("the install runs in its job")
        .process_ids()
        .expect("the install's processes can be listed");
    assert!(install.contains(&helper), "the helper is in the install's job: {install:?}");

    let killed = running.kill();

    for pid in install {
        wait_until_gone(pid);
    }
    assert_eq!(
        pnpm_calls(&case),
        [install_call(field(&payload, "Work"))],
        "the command never ran: {killed:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_packages_record_that_is_a_folder_fails_with_status_1() {
    let case = Case::new("box_run_pnpm_record_folder");
    let payload = pnpm_payload(&case, &[]);
    let record = packages_record(&payload);
    fs::create_dir_all(&record).expect("a folder can be put where the record goes");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(1), "a record that cannot be written fails the box: {outcome:?}");
    let refused = format!("gate: remote could not write {record}: ");
    assert!(
        outcome.stderr.lines().any(|line| line.starts_with(&refused)),
        "{refused:?} in {outcome:?}"
    );
    assert_eq!(
        pnpm_calls(&case),
        [install_call(field(&payload, "Work"))],
        "the install ran before the write, the command never: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_an_unreadable_packages_record_installs_and_says_so() {
    let case = Case::new("box_run_pnpm_record_unreadable");
    let payload = pnpm_payload(&case, &[]);
    let record = packages_record(&payload);
    // Not UTF-8, so the record opens but cannot be read as text.
    fs::write(&record, [0xff_u8, 0xfe, b'\n']).expect("the record can be written");

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = format!("gate: remote could not read {record}: ");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.starts_with(&said) && line.ends_with("; installing the packages")),
        "{said:?} in {outcome:?}"
    );
    assert_eq!(installs(&case), 1, "{outcome:?}");
    let text = fs::read_to_string(&record).expect("the record is rewritten");
    assert!(
        Regex::new(r"^\.\t[0-9a-f]{64}\n$").expect("the pattern compiles").is_match(&text),
        "{text:?}"
    );
}

#[test]
fn box_run_an_unreadable_package_file_fails_with_status_1() {
    let case = Case::new("box_run_pnpm_package_file_unreadable");
    // A folder where `package.json` is expected: a file in it makes git check the folder out.
    let payload = pnpm_payload(&case, &[("package.json/x.txt", "x\n")]);

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub_pnpm(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    let said = format!(
        "gate: remote could not read the package file {}: ",
        Path::new(field(&payload, "Work")).join("package.json").display()
    );
    assert!(outcome.stderr.lines().any(|line| line.starts_with(&said)), "{said:?} in {outcome:?}");
    assert!(pnpm_calls(&case).is_empty(), "no install, no command: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_stop_set_before_the_pnpm_install_runs_none() {
    let case = Case::new("box_run_pnpm_stop_before_install");
    let payload = pnpm_payload(&case, &[]);
    let stub = stub_pnpm(&case, 0, "");
    let go = case.folder().join("go");
    stub_git(&stub, &go);
    let running = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).start();
    wait_until("the box parked in its back ref reset, before the install", || {
        go.with_extension("parked").exists()
    });

    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    let_go(&go);
    let outcome = running.finish_read();

    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(outcome.code, Some(1), "a stop before the install fails the run: {outcome:?}");
    let said = stopped_line_for(field(&payload, "Job"));
    assert!(outcome.stderr.lines().any(|line| line == said), "{said:?} in {outcome:?}");
    assert!(pnpm_calls(&case).is_empty(), "no install, no command: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_a_node_modules_junction_installs_again() {
    let case = Case::new("box_run_pnpm_node_modules_junction");
    let payload = pnpm_payload(&case, &[]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "the first run, which lays node_modules out: {first:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
    let node_modules = Path::new(field(&payload, "Work")).join("node_modules");
    fs::remove_dir_all(&node_modules).expect("node_modules can be removed");
    let elsewhere = case.folder().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("the junction's target can be made");
    junction(&node_modules, &elsewhere);

    let renamed_payload = renamed(&payload, 1);
    let second = pnpm_box(&case, &renamed_payload, &path).finish_read();

    assert_eq!(
        second.code,
        Some(0),
        "the second run, over the junction: {second:?}; the calls the stub saw: {:?}; the first run: {first:?}",
        pnpm_calls(&case)
    );
    assert_eq!(
        installs(&case),
        2,
        "a junction is no node_modules: {second:?}; the calls the stub saw: {:?}",
        pnpm_calls(&case)
    );
    wait_until_closed(Path::new(field(&renamed_payload, "Lock")));
}

#[test]
fn box_run_skips_the_install_when_the_lockfile_folder_is_reached_through_a_junction() {
    let case = Case::new("box_run_pnpm_linked_folder");
    let mut payload = box_payload(&case, "k", &["pnpm", "--dir", "linked", "run", "x"]);
    snapshot(&case, &mut payload, &[(".gitignore", "node_modules/\nlinked\n")]);
    let path = path_for_pnpm(&[stub_pnpm(&case, 0, "")]);
    // The first run lays the work folder out; the junction made after it is ignored, so no checkout removes it.
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let elsewhere = case.folder().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("the junction's target can be made");
    fs::write(elsewhere.join("pnpm-lock.yaml"), PNPM_LOCKFILE).expect("the lockfile can be written");
    junction(&Path::new(field(&payload, "Work")).join("linked"), &elsewhere);

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "the command still runs: {second:?}");
    assert!(
        lines(&second.stderr).contains(&"gate: remote pnpm install skipped: linked is reached through a link"),
        "{second:?}"
    );
    assert_eq!(installs(&case), 0, "{second:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_restores_dotnet_tools_before_pnpm_packages() {
    let case = Case::new("box_run_pnpm_after_tools");
    let payload = pnpm_payload(&case, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let path = path_for_pnpm(&[stub_dotnet(&case, 0), stub_pnpm(&case, 0, "")]);

    let outcome = pnpm_box(&case, &payload, &path).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tools = said.iter().position(|line| line.starts_with("gate: dotnet tool restore took "));
    let packages = said.iter().position(|line| line.starts_with("gate: pnpm install took "));
    assert!(
        matches!((tools, packages), (Some(tools), Some(packages)) if tools < packages),
        "the tool restore, then the install: {outcome:?}"
    );
    let (out_tools, out_packages) = (outcome.stdout.find("restore: out"), outcome.stdout.find("install: out"));
    assert!(
        matches!((out_tools, out_packages), (Some(tools), Some(packages)) if tools < packages),
        "{outcome:?}"
    );
}

#[test]
fn box_run_a_tools_refusal_runs_no_pnpm_install() {
    let case = Case::new("box_run_pnpm_tools_refused");
    let payload = pnpm_payload(&case, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    let path = path_for_pnpm(&[stub_dotnet(&case, 1), stub_pnpm(&case, 0, "")]);

    let outcome = pnpm_box(&case, &payload, &path).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    assert!(
        lines(&outcome.stderr).contains(&"gate: remote work folder k could not restore its dotnet tools"),
        "{outcome:?}"
    );
    assert_eq!(installs(&case), 0, "{outcome:?}");
    assert!(!outcome.stderr.contains("pnpm"), "nothing of pnpm is said: {outcome:?}");
}

#[test]
fn box_run_the_pnpm_install_gets_safe_directory() {
    let case = Case::new("box_run_pnpm_safe_directory");
    let payload = pnpm_payload(&case, &[]);
    let variables = case.folder().join("variables.txt");
    let stub = stub_pnpm(&case, 0, &format!("set GIT_CONFIG >\"{}\"\r\n", shown(&variables)));

    let outcome = pnpm_box(&case, &payload, &path_for_pnpm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&variables).expect("the install wrote its git variables");
    let index = said
        .lines()
        .find_map(|line| line.strip_prefix("GIT_CONFIG_KEY_")?.strip_suffix("=safe.directory"))
        .expect("the install's variables hold a safe.directory entry");
    assert!(
        said.lines().any(|line| line == format!("GIT_CONFIG_VALUE_{index}=*")),
        "safe.directory is `*`: {said:?}"
    );
}

/// The dotnet tool restore and the package install of a run whose `EngineEnv` names a variable start without the value
/// the box inherited for it, as they start without its `UE_ROOT`.
#[test]
fn box_run_restores_start_without_an_inherited_engine_env_name() {
    let case = Case::new("box_run_restores_engine_env");
    let mut payload = pnpm_payload(&case, &[(TOOLS_MANIFEST_PATH, TOOLS_MANIFEST)]);
    payload["EngineEnv"] = engine_env();
    let seen = case.folder().join("seen.txt");
    let say = |program: &str| format!(">>\"{}\" echo {program} [%{ENGINE_ENV_NAME}%]\r\n", shown(&seen));
    let path = path_for_pnpm(&[stub_dotnet_running(&case, 0, &say("dotnet")), stub_pnpm(&case, 0, &say("pnpm"))]);
    let mut call = pnpm_box(&case, &payload, &path);
    call.env(ENGINE_ENV_NAME, STALE_ENGINE_ENV);

    let outcome = call.finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&seen).expect("the restores wrote what they saw");
    assert_eq!(
        lines(&said),
        ["dotnet []", "pnpm []"],
        "neither restore saw the inherited value: {outcome:?}"
    );
}

/// The lockfile a bun case's snapshot holds, and its path at the work folder's root.
const BUN_LOCKFILE: &str = "{\n  \"lockfileVersion\": 1\n}\n";
const BUN_LOCKFILE_PATH: &str = "bun.lock";

/// A bun case's payload of `command` with `files` snapshotted beside the ignore file and the root's lockfile.
fn bun_payload(case: &Case, command: &[&str], files: &[(&str, &str)]) -> Value {
    let mut payload = box_payload(case, "k", command);
    let mut all = vec![NODE_MODULES_IGNORED, (BUN_LOCKFILE_PATH, BUN_LOCKFILE)];
    all.extend_from_slice(files);
    snapshot(case, &mut payload, &all);
    payload
}

#[test]
fn box_run_installs_bun_packages_in_the_nearest_lockfile_folder_before_a_bunx_command() {
    let case = Case::new("box_run_bun_install");
    let mut payload = box_payload(&case, "k", &["bunx", "vitest", "run"]);
    payload["Subfolder"] = json!("web");
    snapshot(
        &case,
        &mut payload,
        &[
            NODE_MODULES_IGNORED,
            (BUN_LOCKFILE_PATH, BUN_LOCKFILE),
            ("web/bun.lock", BUN_LOCKFILE),
            ("web/package.json", "{}\n"),
        ],
    );
    let stub = stub_bun(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let web = format!(r"{}\web", field(&payload, "Work"));
    assert_eq!(
        pnpm_calls(&case),
        [bun_install_call(&web), command_call(&web, "bunx vitest run")],
        "bun's install in web, the nearest lockfile's folder, then the command: {outcome:?}"
    );
    assert!(
        outcome.stdout.contains("install: out"),
        "the install's output passes through: {outcome:?}"
    );
    assert!(said_took(&outcome, "bun", " in web"), "the elapsed line names the folder: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^bun:web\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "bun's line for web: {record:?}");
    assert!(Path::new(&web).join("node_modules").is_dir(), "the install's folder stays");
    assert!(
        !Path::new(field(&payload, "Work")).join("node_modules").exists(),
        "no install at the root"
    );
}

#[test]
fn box_run_skips_the_bun_install_while_the_lockfile_and_node_modules_are_unchanged() {
    let case = Case::new("box_run_bun_unchanged");
    let payload = bun_payload(&case, &["bun", "test"], &[]);
    let path = path_for_bun(&[stub_bun(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "{first:?}");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [bun_install_call(work), command_call(work, "bun test"), command_call(work, "bun test")],
        "one install, the command in both runs: {second:?}"
    );
    assert!(!second.stderr.contains("gate: bun install took"), "{second:?}");
}

#[test]
fn box_run_installs_bun_packages_again_when_package_json_changes() {
    let case = Case::new("box_run_bun_package_json_changed");
    let mut payload = bun_payload(&case, &["bun", "test"], &[("package.json", "{}\n")]);
    let path = path_for_bun(&[stub_bun(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let changed = push_snapshot(&case, &payload, &[("package.json", "{\"name\": \"x\"}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(bun_installs(&case), 2, "a changed package.json installs again: {second:?}");
    assert!(said_took(&second, "bun", ""), "{second:?}");
}

#[test]
fn box_run_skips_the_bun_install_when_node_modules_is_not_ignored() {
    let case = Case::new("box_run_bun_not_ignored");
    let mut payload = box_payload(&case, "k", &["bun", "test"]);
    snapshot(&case, &mut payload, &[(BUN_LOCKFILE_PATH, BUN_LOCKFILE)]);

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub_bun(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "the command still runs: {outcome:?}");
    assert!(
        lines(&outcome.stderr).contains(&"gate: remote bun install skipped: node_modules is not ignored in ."),
        "{outcome:?}"
    );
    assert_eq!(
        pnpm_calls(&case),
        [command_call(field(&payload, "Work"), "bun test")],
        "no install: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_a_bun_install_drops_the_pnpm_line_of_its_folder_so_pnpm_installs_again() {
    let case = Case::new("box_run_bun_then_pnpm");
    let payload = bun_payload(
        &case,
        &["pnpm", "run", "x"],
        &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let mut bun = renamed(&payload, 1);
    bun["Command"] = json!(["bun", "run", "x"]);
    // The stubs lead the `PATH`, so a real pnpm after them is never found.
    let path = path_for_bun(&[stub_pnpm(&case, 0, ""), stub_bun(&case, 0, "")]);
    let only = |key: &str| Regex::new(&format!(r"^{key}\t[0-9a-f]{{64}}\n$")).expect("the pattern compiles");
    let record = || fs::read_to_string(packages_record(&payload)).expect("the record is written");

    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let after_bun = pnpm_box(&case, &bun, &path).finish_read();
    assert_eq!(after_bun.code, Some(0), "{after_bun:?}");
    assert!(only(r"bun:\.").is_match(&record()), "bun's install dropped pnpm's line: {:?}", record());
    let again = pnpm_box(&case, &renamed(&payload, 2), &path).finish_read();

    assert_eq!(again.code, Some(0), "{again:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [
            install_call(work),
            command_call(work, "run x"),
            bun_install_call(work),
            command_call(work, "bun run x"),
            install_call(work),
            command_call(work, "run x"),
        ],
        "pnpm installs again over bun's node_modules: {again:?}"
    );
    assert!(only(r"\.").is_match(&record()), "pnpm's install dropped bun's line: {:?}", record());
}

#[test]
fn box_run_a_failed_pnpm_install_drops_the_bun_line_of_its_folder_so_bun_installs_again() {
    let case = Case::new("box_run_bun_then_failed_pnpm");
    let payload = bun_payload(
        &case,
        &["bun", "run", "x"],
        &[(PNPM_LOCKFILE_PATH, PNPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let mut pnpm = renamed(&payload, 1);
    pnpm["Command"] = json!(["pnpm", "run", "x"]);
    // The stubs lead the `PATH`, so a real pnpm after them is never found.
    let path = path_for_bun(&[stub_pnpm(&case, 3, ""), stub_bun(&case, 0, "")]);

    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let failed = pnpm_box(&case, &pnpm, &path).finish_read();
    assert_eq!(failed.code, Some(75), "{failed:?}");
    let again = pnpm_box(&case, &renamed(&payload, 2), &path).finish_read();

    assert_eq!(again.code, Some(0), "{again:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [
            bun_install_call(work),
            command_call(work, "bun run x"),
            install_call(work),
            bun_install_call(work),
            command_call(work, "bun run x"),
        ],
        "bun installs again over the failed pnpm install's node_modules: {again:?}"
    );
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^bun:\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "bun's line alone: {record:?}");
}

#[test]
fn box_run_installs_bun_packages_for_a_bun_lockb_alone() {
    let case = Case::new("box_run_bun_lockb");
    let mut payload = box_payload(&case, "k", &["bun", "test"]);
    snapshot(&case, &mut payload, &[NODE_MODULES_IGNORED, ("bun.lockb", "binary lockfile\n")]);

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub_bun(&case, 0, "")])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(pnpm_calls(&case), [bun_install_call(work), command_call(work, "bun test")], "{outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^bun:\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "bun's line for the root: {record:?}");
}

#[test]
fn box_run_refuses_tools_when_the_bun_install_fails() {
    let case = Case::new("box_run_bun_install_fails");
    let payload = bun_payload(&case, &["bunx", "vitest", "run"], &[]);

    let outcome = pnpm_box(&case, &payload, &path_for_bun(&[stub_bun(&case, 3, "")])).finish_read();

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let tag = refused_line(&payload, "tools");
    let failed = said.iter().position(|line| *line == "gate: remote package restore failed (status 3)");
    let tagged = said.iter().position(|line| *line == tag);
    let refused = said
        .iter()
        .position(|line| *line == "gate: remote work folder k could not restore its bun packages");
    assert!(
        matches!((failed, tagged, refused), (Some(failed), Some(tagged), Some(refused)) if failed < tagged && tagged + 1 == refused),
        "the status line, then the tag just before the packages line: {outcome:?}"
    );
    assert!(said_took(&outcome, "bun", ""), "the elapsed line of a failed install: {outcome:?}");
    assert_eq!(
        pnpm_calls(&case),
        [bun_install_call(field(&payload, "Work"))],
        "bun installed, and the command never ran: {outcome:?}"
    );
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The lockfile an npm case's snapshot holds, and its path at the work folder's root.
const NPM_LOCKFILE: &str = "{\n  \"lockfileVersion\": 3\n}\n";
const NPM_LOCKFILE_PATH: &str = "package-lock.json";

/// An npm case's payload of `command` with `files` snapshotted beside the ignore file and the root's lockfile.
fn npm_payload(case: &Case, command: &[&str], files: &[(&str, &str)]) -> Value {
    let mut payload = box_payload(case, "k", command);
    let mut all = vec![NODE_MODULES_IGNORED, (NPM_LOCKFILE_PATH, NPM_LOCKFILE)];
    all.extend_from_slice(files);
    snapshot(case, &mut payload, &all);
    payload
}

#[test]
fn box_run_installs_npm_packages_before_an_npm_command() {
    let case = Case::new("box_run_npm_install");
    let payload = npm_payload(&case, &["npm", "test"], &[("package.json", "{}\n")]);
    let stub = stub_npm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(work), command_call(work, "npm test")],
        "npm ci with its exact words in the lockfile's folder, then the command: {outcome:?}"
    );
    assert!(
        outcome.stdout.contains("install: out"),
        "the install's output passes through: {outcome:?}"
    );
    assert!(said_took(&outcome, "npm", ""), "the elapsed line, no folder for the root: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^npm:\.\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "npm's line for the root: {record:?}");
    assert!(Path::new(work).join("node_modules").is_dir(), "the install's folder stays");
}

#[test]
fn box_run_installs_npm_packages_with_npm_before_an_npx_command() {
    let case = Case::new("box_run_npm_npx");
    let payload = npm_payload(&case, &["npx", "vitest", "run"], &[]);
    let stub = stub_npm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(work), command_call(work, "npx vitest run")],
        "an npx command installs with npm, not npx: {outcome:?}"
    );
    assert!(said_took(&outcome, "npm", ""), "{outcome:?}");
}

#[test]
fn box_run_finds_an_npm_shrinkwrap_when_there_is_no_package_lock() {
    let case = Case::new("box_run_npm_shrinkwrap");
    let mut payload = box_payload(&case, "k", &["npm", "test"]);
    payload["Subfolder"] = json!("web");
    snapshot(
        &case,
        &mut payload,
        &[
            NODE_MODULES_IGNORED,
            ("web/npm-shrinkwrap.json", NPM_LOCKFILE),
            ("web/package.json", "{}\n"),
        ],
    );
    let stub = stub_npm(&case, 0, "");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let web = format!(r"{}\web", field(&payload, "Work"));
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(&web), command_call(&web, "npm test")],
        "the install in the shrinkwrap's folder: {outcome:?}"
    );
    assert!(said_took(&outcome, "npm", " in web"), "the elapsed line names the folder: {outcome:?}");
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");
    let shape = Regex::new(r"^npm:web\t[0-9a-f]{64}\n$").expect("the pattern compiles");
    assert!(shape.is_match(&record), "npm's line for web: {record:?}");
    assert!(
        !Path::new(field(&payload, "Work")).join("node_modules").exists(),
        "no install at the root"
    );
}

#[test]
fn box_run_skips_the_npm_install_when_the_lockfile_is_unchanged() {
    let case = Case::new("box_run_npm_unchanged");
    let payload = npm_payload(&case, &["npm", "test"], &[]);
    let path = path_for_npm(&[stub_npm(&case, 0, "")]);
    let first = pnpm_box(&case, &payload, &path).finish_read();
    assert_eq!(first.code, Some(0), "{first:?}");

    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [npm_install_call(work), command_call(work, "npm test"), command_call(work, "npm test")],
        "one install, the .packages record skips the second run: {second:?}"
    );
    assert_eq!(npm_installs(&case), 1, "the record's line skipped the second run: {second:?}");
    assert!(!second.stderr.contains("gate: npm install took"), "{second:?}");
}

#[test]
fn box_run_installs_npm_packages_again_when_the_lockfile_changes() {
    let case = Case::new("box_run_npm_lockfile_changed");
    let mut payload = npm_payload(&case, &["npm", "test"], &[]);
    let path = path_for_npm(&[stub_npm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));
    let record = fs::read_to_string(packages_record(&payload)).expect("the record is written");

    let changed = push_snapshot(&case, &payload, &[(NPM_LOCKFILE_PATH, "{\n  \"lockfileVersion\": 2\n}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(npm_installs(&case), 2, "the changed lockfile installs again: {second:?}");
    assert!(said_took(&second, "npm", ""), "{second:?}");
    assert_ne!(
        fs::read_to_string(packages_record(&payload)).expect("the record is read"),
        record,
        "the record holds the new hash"
    );
}

#[test]
fn box_run_installs_npm_packages_again_when_package_json_changes() {
    let case = Case::new("box_run_npm_package_json_changed");
    let mut payload = npm_payload(&case, &["npm", "test"], &[("package.json", "{}\n")]);
    let path = path_for_npm(&[stub_npm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let changed = push_snapshot(&case, &payload, &[("package.json", "{\"name\": \"x\"}\n")]);
    payload["Snapshot"] = json!(changed);
    let second = pnpm_box(&case, &renamed(&payload, 1), &path).finish_read();

    assert_eq!(second.code, Some(0), "{second:?}");
    assert_eq!(npm_installs(&case), 2, "a changed package.json installs again: {second:?}");
    assert!(said_took(&second, "npm", ""), "{second:?}");
}

#[test]
fn box_run_runs_no_npm_install_before_a_node_command() {
    let case = Case::new("box_run_npm_node");
    let mut payload = box_payload(&case, "k", &["node", "script.js"]);
    snapshot(
        &case,
        &mut payload,
        &[NODE_MODULES_IGNORED, (NPM_LOCKFILE_PATH, NPM_LOCKFILE), ("package.json", "{}\n")],
    );
    let stub = stub_npm(&case, 0, "");
    fs::write(stub.join("node.cmd"), stub_script(&case, "never", "node ", 0, "")).expect("the node stub can be written");

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [command_call(work, "node script.js")],
        "a node command is no npm command, so nothing installs: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("npm install"), "nothing is said: {outcome:?}");
    assert!(!Path::new(&packages_record(&payload)).exists(), "no record");
}

#[test]
fn box_run_runs_the_npm_install_with_the_restricted_token() {
    let case = Case::new("box_run_npm_token");
    let payload = npm_payload(&case, &["npm", "test"], &[]);
    let token = case.folder().join("token.txt");
    let stub = stub_npm(&case, 0, &format!("\"{FAKE_TOOL}\" token >\"{}\"\r\n", shown(&token)));

    let outcome = pnpm_box(&case, &payload, &path_for_npm(&[stub])).finish_read();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = fs::read_to_string(&token).expect("the install wrote its token's facts");
    let lines: Vec<&str> = said.lines().collect();
    assert!(lines.contains(&"not-elevated"), "{lines:?}");
    assert!(lines.contains(&"owner user"), "{lines:?}");
    assert!(lines.contains(&restricted_dacl_line().as_str()), "the restricted token's DACL: {lines:?}");
}

#[test]
fn box_run_runs_no_npm_install_in_a_folder_with_a_pnpm_lockfile() {
    let case = Case::new("box_run_npm_with_pnpm_lockfile");
    let mut payload = box_payload(&case, "k", &["pnpm", "run", "x"]);
    snapshot(
        &case,
        &mut payload,
        &[
            NODE_MODULES_IGNORED,
            (PNPM_LOCKFILE_PATH, PNPM_LOCKFILE),
            (NPM_LOCKFILE_PATH, NPM_LOCKFILE),
            ("package.json", "{}\n"),
        ],
    );
    let path = path_for_npm(&[stub_pnpm(&case, 0, ""), stub_npm(&case, 0, "")]);
    assert_eq!(pnpm_box(&case, &payload, &path).finish_read().code, Some(0));

    let mut npm = renamed(&payload, 1);
    npm["Command"] = json!(["npx", "x"]);
    let second = pnpm_box(&case, &npm, &path).finish_read();

    assert_eq!(second.code, Some(0), "the command still runs: {second:?}");
    let work = field(&payload, "Work");
    assert_eq!(
        pnpm_calls(&case),
        [install_call(work), command_call(work, "run x"), command_call(work, "npx x")],
        "one pnpm install, no npm install: {second:?}"
    );
    assert!(
        lines(&second.stderr).contains(&"gate: remote npm install skipped: . holds a pnpm or bun lockfile"),
        "{second:?}"
    );
    assert!(!second.stderr.contains("uses both"), "no refusal: {second:?}");
    assert_eq!(npm_installs(&case), 0, "{second:?}");
}

/// A command the box's ceiling cases run that never ends on its own within any case's time.
const ENDLESS: &[&str] = &[FAKE_TOOL, "err", "started", "sleep", "600000"];

/// `gate box run` of `payload` with `seams` before the verb, to its end.
fn run_box_with_seams(case: &Case, payload: &Value, seams: &[&str]) -> Outcome {
    let mut args = vec!["box"];
    args.extend_from_slice(seams);
    args.push("run");
    box_call(case, &args, &self::payload(payload)).finish_read()
}

/// The lines of `outcome`'s stderr that start with `prefix`.
fn lines_starting<'a>(outcome: &'a Outcome, prefix: &str) -> Vec<&'a str> {
    outcome.stderr.lines().filter(|line| line.starts_with(prefix)).collect()
}

/// The pattern of the `gate-remote-adjusted:` line that names the nonce of `payload` and has three decimals.
fn adjusted_pattern(payload: &Value) -> Regex {
    Regex::new(&format!(r"^gate-remote-adjusted: {} (\d+\.\d{{3}})$", field(payload, "Nonce"))).expect("the pattern compiles")
}

/// The seconds of the one `gate-remote-adjusted:` line in `outcome`'s stderr, which names the nonce of `payload` and
/// has three decimals.
fn adjusted_seconds(outcome: &Outcome, payload: &Value) -> f64 {
    let adjusted = adjusted_pattern(payload);
    let lines = lines_starting(outcome, "gate-remote-adjusted:");
    assert_eq!(lines.len(), 1, "one adjusted line: {outcome:?}");
    assert!(adjusted.is_match(lines[0]), "this run's adjusted line, of three decimals: {outcome:?}");
    let captures = adjusted.captures(lines[0]).expect("it matched");
    captures[1].parse().expect("the seconds are a number")
}

/// The pattern of the `gate-remote-peak-commit:` line that names the nonce of `payload`, its whole bytes captured.
fn peak_commit_pattern(payload: &Value) -> Regex {
    Regex::new(&format!(r"^gate-remote-peak-commit: {} (\d+)$", field(payload, "Nonce"))).expect("the pattern compiles")
}

/// The place and the bytes of the one `gate-remote-peak-commit:` line in `outcome`'s stderr, which names the nonce of
/// `payload`.
fn peak_commit_said(outcome: &Outcome, payload: &Value) -> (usize, u64) {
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

/// The place of the one line of `outcome`'s stderr that starts with `prefix`.
fn place_of(outcome: &Outcome, prefix: &str) -> usize {
    assert_eq!(lines_starting(outcome, prefix).len(), 1, "one {prefix} line: {outcome:?}");
    outcome.stderr.lines().position(|line| line.starts_with(prefix)).expect("counted above")
}

#[test]
fn box_run_past_its_load_adjusted_ceiling_is_killed_with_the_ruled_line_and_124() {
    let case = Case::new("box_run_ceiling_kill");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "mark", "new.txt", "err", "started", "sleep", "600000"]);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    // The whole machine free, so the clock runs with wall time however loaded the machine running the case is.
    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let kill = Regex::new(
        r"^gate: TIMED OUT on builder after 1 s of load-adjusted time \(wall \d+ s, machine free 100% on average\); killed .+ and its children$",
    )
    .expect("the pattern compiles");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let at = said.iter().position(|line| kill.is_match(line));
    assert!(at.is_some(), "the kill line: {outcome:?}");
    let at = at.expect("it is there");
    assert_eq!(
        said.get(at + 1).copied(),
        Some(format!("gate-remote-killed: {} timed-out", field(&payload, "Nonce")).as_str()),
        "the kill tag right after the kill line: {outcome:?}"
    );
    assert!(adjusted_seconds(&outcome, &payload) >= 1.0, "the clock reached the ceiling: {outcome:?}");
    assert!(
        lines_starting(&outcome, "gate-remote-status:").is_empty(),
        "a killed command says no status line: {outcome:?}"
    );
    assert!(
        Path::new(field(&payload, "Work")).join("new.txt").exists(),
        "the killed command changed the tree"
    );
    assert!(
        !has_ref(&payload, "refs/gate-back/k"),
        "a killed command's tree gets no back commit: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_after_a_ceiling_kill_removes_what_the_killed_command_wrote_and_keeps_older_outputs() {
    let case = Case::new("box_run_after_kill_outputs");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\Release\old.dll", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    // The first run is an earlier build that finished; the second is killed by the box's ceiling mid-build.
    let work = killed_mid_write(&case, &payload);
    // Older than the clear's slack, as an output of a build that finished minutes before the killed one.
    backdated(&work.join(r"bin\Release\old.dll"), Duration::from_mins(5));

    let third = run_box(&case, &ran_next(&payload));

    assert_eq!(third.code, Some(0), "{third:?}");
    assert!(
        !work.join(HALF_WRITTEN).exists(),
        "the next run removes what the killed command wrote before its own command: {third:?}"
    );
    assert!(
        work.join(r"bin\Release\old.dll").exists(),
        "an output written before the killed command started is kept, so the folder stays warm: {third:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The file the interrupted-command cases' command writes before it is ended mid-run.
const HALF_WRITTEN: &str = r"bin\Release\x.runtimeconfig.json";
/// The line the box says before it clears what an interrupted command left.
const CLEARING: &str = "gate: remote clearing what an interrupted command left in the work folder";

/// Sets the creation and last-write times of the file `path` back by `by`.
fn backdated(path: &Path, by: Duration) {
    use std::os::windows::fs::FileTimesExt;
    let then = std::time::SystemTime::now() - by;
    let file = fs::OpenOptions::new().write(true).open(path).expect("the file can be opened");
    file.set_times(fs::FileTimes::new().set_modified(then).set_created(then))
        .expect("its times can be set");
}

/// The interrupted-command record of the work folder of `payload`, `{Work}.command`.
fn command_record(payload: &Value) -> PathBuf {
    PathBuf::from(format!("{}.command", field(payload, "Work")))
}

/// The ran record of the work folder of `payload`, `{Work}.ran`.
fn ran_record(payload: &Value) -> PathBuf {
    PathBuf::from(format!("{}.ran", field(payload, "Work")))
}

/// Runs the command of `payload` to its end, then a run whose command writes [`HALF_WRITTEN`] and is killed by the
/// box's ceiling; the work folder, the half-written file in it and the lock closed.
fn killed_mid_write(case: &Case, payload: &Value) -> PathBuf {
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
fn ran_next(payload: &Value) -> Value {
    let mut next = renamed(payload, 2);
    next["Command"] = json!([FAKE_TOOL, "out", "ran"]);
    next
}

#[test]
fn box_run_after_a_clean_run_clears_nothing() {
    let case = Case::new("box_run_after_clean");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\kept.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(!command_record(&payload).exists(), "a clean end removes the record: {first:?}");

    let second = run_box(&case, &ran_next(&payload));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(
        Path::new(field(&payload, "Work")).join(r"bin\kept.txt").exists(),
        "what a passed command wrote stays: {second:?}"
    );
    assert!(!second.stderr.contains("interrupted command"), "no clearing line: {second:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The line a run of one repo says once it removed its tree's broken `.venv`.
const VENV_CLEARED: &str = "gate: remote cleared a broken .venv in .";

/// Lays the work folder of a run of `case` out with a first run, its `.venv` ignored, then has `plant` make what the
/// second run finds at the tree's `.venv`; the second run's outcome, its command passed, and the work folder.
fn venv_run(case: &Case, plant: impl FnOnce(&Path)) -> (Outcome, PathBuf) {
    venv_run_of(case, &[(".gitignore", ".venv\n"), ("a.txt", "a\n")], plant)
}

/// [`venv_run`] of a snapshot of `files`.
fn venv_run_of(case: &Case, files: &[(&str, &str)], plant: impl FnOnce(&Path)) -> (Outcome, PathBuf) {
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(case, &mut payload, files);
    let first = run_box(case, &payload);
    assert_eq!(first.code, Some(0), "the run that lays the work folder out: {first:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    plant(&work.join(".venv"));
    let second = run_box(case, &renamed(&payload, 1));
    assert_eq!(second.code, Some(0), "the command runs: {second:?}");
    assert!(second.stdout.contains("ran"), "{second:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
    (second, work)
}

/// Makes the folder `venv` as a cut-short venv creation leaves it: its `Lib\site-packages` with a file in it and an
/// empty `Scripts`.
fn half_made_venv(venv: &Path) {
    fs::create_dir_all(venv.join(r"Lib\site-packages")).expect("the venv's packages folder can be made");
    fs::write(venv.join(r"Lib\site-packages\x.py"), "x\n").expect("a package file can be written");
    fs::create_dir_all(venv.join("Scripts")).expect("the venv's Scripts folder can be made");
}

#[test]
fn box_run_clears_a_venv_without_its_pyvenv_cfg_before_the_command() {
    let case = Case::new("box_run_venv_no_cfg");

    let (second, work) = venv_run(&case, half_made_venv);

    assert!(!work.join(".venv").exists(), "the broken .venv is removed: {second:?}");
    assert!(lines(&second.stderr).contains(&VENV_CLEARED), "{second:?}");
}

#[test]
fn box_run_clears_a_venv_whose_pyvenv_cfg_has_no_python_exe() {
    let case = Case::new("box_run_venv_no_python");

    let (second, work) = venv_run(&case, |venv| {
        half_made_venv(venv);
        fs::write(venv.join("pyvenv.cfg"), "home = C:\\Python\n").expect("the pyvenv.cfg can be written");
    });

    assert!(!work.join(".venv").exists(), "the venv with no interpreter is removed: {second:?}");
    assert!(lines(&second.stderr).contains(&VENV_CLEARED), "{second:?}");
}

#[test]
fn box_run_keeps_a_venv_with_its_pyvenv_cfg_and_python_exe() {
    let case = Case::new("box_run_venv_healthy");

    let (second, work) = venv_run(&case, |venv| {
        half_made_venv(venv);
        fs::write(venv.join("pyvenv.cfg"), "home = C:\\Python\n").expect("the pyvenv.cfg can be written");
        fs::write(venv.join(r"Scripts\python.exe"), "MZ").expect("the python.exe can be written");
    });

    assert!(
        work.join(r".venv\Scripts\python.exe").exists(),
        "a healthy .venv is untouched: {second:?}"
    );
    assert!(work.join(r".venv\Lib\site-packages\x.py").exists(), "{second:?}");
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_keeps_a_wsl_made_venv_with_its_pyvenv_cfg_and_bin_python() {
    let case = Case::new("box_run_venv_wsl");

    let (second, work) = venv_run(&case, |venv| {
        fs::create_dir_all(venv.join("bin")).expect("the venv's bin folder can be made");
        fs::write(venv.join("pyvenv.cfg"), "home = /usr/bin\n").expect("the pyvenv.cfg can be written");
        fs::write(venv.join(r"bin\python"), "ELF").expect("the interpreter can be written");
    });

    assert!(work.join(r".venv\bin\python").exists(), "a venv WSL made is whole: {second:?}");
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_keeps_a_broken_venv_under_which_git_tracks_a_file() {
    let case = Case::new("box_run_venv_tracked");

    let (second, work) = venv_run_of(&case, &[("a.txt", "a\n"), (".venv/keep.txt", "k\n")], |_| {});

    assert!(work.join(r".venv\keep.txt").exists(), "a .venv holding a tracked file stays: {second:?}");
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_says_a_broken_venv_it_cannot_remove_and_runs_the_command() {
    let case = Case::new("box_run_venv_held");
    let mut held = None;

    let (second, work) = venv_run(&case, |venv| {
        half_made_venv(venv);
        // Held without delete sharing, so the removal fails on it.
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(venv.join(r"Lib\site-packages\x.py"))
            .expect("the package file can be held");
        held = Some(file);
    });

    drop(held);
    assert!(
        lines(&second.stderr)
            .iter()
            .any(|line| line.starts_with("gate: remote could not clear the broken .venv in .: ")),
        "{second:?}"
    );
    assert!(work.join(r".venv\Lib\site-packages\x.py").exists(), "{second:?}");
}

#[test]
fn box_run_with_a_pair_names_the_sibling_whose_broken_venv_it_cleared() {
    let case = Case::new("box_run_venv_pair");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    let lib: &[(&str, &str)] = &[("b.txt", "b\n"), (".gitignore", ".venv\n")];
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", lib)]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "the run that lays the work folder out: {first:?}");
    let venv = Path::new(&pair_tree(&payload, "lib")).join(".venv");
    half_made_venv(&venv);

    let second = run_box(&case, &renamed(&payload, 1));

    assert_eq!(second.code, Some(0), "{second:?}");
    assert!(!venv.exists(), "{second:?}");
    assert!(
        lines(&second.stderr).contains(&"gate: remote cleared a broken .venv in lib"),
        "{second:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_neither_follows_nor_removes_a_junction_named_venv() {
    let case = Case::new("box_run_venv_junction");
    let elsewhere = case.folder().join("elsewhere");
    half_made_venv(&elsewhere);

    let (second, work) = venv_run(&case, |venv| junction(venv, &elsewhere));

    assert!(fs::symlink_metadata(work.join(".venv")).is_ok(), "the junction stays: {second:?}");
    assert!(
        elsewhere.join(r"Lib\site-packages\x.py").exists(),
        "what it leads to is untouched: {second:?}"
    );
    assert!(!second.stderr.contains(".venv"), "nothing is said of it: {second:?}");
}

#[test]
fn box_run_after_a_stopped_run_clears_what_it_wrote() {
    let case = Case::new("box_run_after_stop");
    let mut payload = box_payload(
        &case,
        "k",
        &[FAKE_TOOL, "write", HALF_WRITTEN, "{", "err", "mid-write", "sleep", "600000"],
    );
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    // The command's own line, not the box's start marker, so the stop lands once the command has written.
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "the stop ended the command: {outcome:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    assert!(work.join(HALF_WRITTEN).exists(), "the stopped command left its file");
    assert!(command_record(&payload).exists(), "a stopped command leaves its record");
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(
        !work.join(HALF_WRITTEN).exists(),
        "the next run removes what the stopped command wrote: {next:?}"
    );
    let said = lines(&next.stderr);
    assert!(said.contains(&CLEARING), "{next:?}");
    // The count takes in the files the stopped run's own checkout wrote within the clear's slack, which come back with
    // the next checkout.
    let cleared =
        Regex::new(r"^gate: remote cleared [1-9]\d* file\(s\) an interrupted command left in the work folder$").expect("the pattern compiles");
    assert!(said.iter().any(|line| cleared.is_match(line)), "{next:?}");
    assert!(
        !command_record(&payload).exists(),
        "the clear and the clean run remove the record: {next:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_after_a_stopped_run_spares_the_folders_its_payload_names() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_run_after_stop_spared");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "write",
            SPARED,
            "log",
            "write",
            HALF_WRITTEN,
            "{",
            "err",
            "mid-write",
            "sleep",
            "600000",
        ],
    );
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n.tmp/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    let outcome = running.finish_read();
    assert_eq!(outcome.code, Some(124), "the stop ended the command: {outcome:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    assert!(
        work.join(SPARED).exists() && work.join(HALF_WRITTEN).exists(),
        "the stopped command left both files"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(work.join(SPARED).exists(), "the spared folder's file survives the clear: {next:?}");
    assert!(!work.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {next:?}");
    assert!(lines(&next.stderr).contains(&CLEARING), "{next:?}");
    assert!(
        !command_record(&payload).exists(),
        "the clear and the clean run remove the record: {next:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A routed run that sends inputs calls the inputs verb before its run, so that verb's layout runs the clear after the
/// stopped run, sparing what its own payload names; the run after it finds nothing left to clear.
#[test]
fn box_run_after_a_stopped_run_spares_the_folders_an_inputs_call_names() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_run_after_stop_inputs_spared");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "write",
            SPARED,
            "log",
            "write",
            HALF_WRITTEN,
            "{",
            "err",
            "mid-write",
            "sleep",
            "600000",
        ],
    );
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n.tmp/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(running.finish_read().code, Some(124), "the stop ended the command");
    let work = PathBuf::from(field(&payload, "Work"));
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let mut inputs = ran_next(&payload);
    inputs["Step"] = json!("diff");
    let (calling, mut stdin) = box_call(&case, &["box", "inputs"], &self::payload(&inputs)).start_with_stdin();
    stdin.write_all(b"{\"files\":{}}\n").expect("the manifest can be sent");
    drop(stdin);
    let inputs_call = calling.finish_read();

    assert_eq!(inputs_call.code, Some(0), "{inputs_call:?}");
    assert!(
        lines(&inputs_call.stderr).contains(&CLEARING),
        "the inputs verb clears first: {inputs_call:?}"
    );
    assert!(
        work.join(SPARED).exists(),
        "the spared folder's file survives the inputs verb's clear: {inputs_call:?}"
    );
    assert!(!work.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {inputs_call:?}");
    assert!(!command_record(&payload).exists(), "the clear removes the record: {inputs_call:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &renamed(&ran_next(&payload), 3));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!lines(&next.stderr).contains(&CLEARING), "nothing is left to clear: {next:?}");
    assert!(work.join(SPARED).exists(), "the spared file survives the run: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// An LFS call lays the work folder out under its lock as the inputs verb does, so when it is the first verb after a
/// stopped run, its layout runs the clear, sparing what its own payload names.
#[test]
fn box_lfs_after_a_stopped_run_spares_the_folders_its_payload_names() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_lfs_after_stop_spared");
    let mut payload = box_payload(
        &case,
        "k",
        &[
            FAKE_TOOL,
            "write",
            SPARED,
            "log",
            "write",
            HALF_WRITTEN,
            "{",
            "err",
            "mid-write",
            "sleep",
            "600000",
        ],
    );
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n.tmp/\n"), ("a.txt", "a\n")]);
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(running.finish_read().code, Some(124), "the stop ended the command");
    let work = PathBuf::from(field(&payload, "Work"));
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let mut lfs = ran_next(&payload);
    lfs["Step"] = json!("diff");
    let (calling, mut stdin) = box_call(&case, &["box", "lfs"], &self::payload(&lfs)).start_with_stdin();
    // An empty manifest: the diff needs no object, and its layout still runs first.
    stdin.write_all(b"\n").expect("the manifest can be sent");
    drop(stdin);
    let lfs_call = calling.finish_read();

    assert_eq!(lfs_call.code, Some(0), "{lfs_call:?}");
    assert!(lines(&lfs_call.stderr).contains(&CLEARING), "the LFS verb clears first: {lfs_call:?}");
    assert!(
        work.join(SPARED).exists(),
        "the spared folder's file survives the LFS verb's clear: {lfs_call:?}"
    );
    assert!(!work.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {lfs_call:?}");
    assert!(!command_record(&payload).exists(), "the clear removes the record: {lfs_call:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// On a pair run the spare list names folders below the main repo's tree alone: the same folder in a sibling's tree is
/// cleared like any other file the stopped command wrote.
#[test]
fn box_run_of_a_pair_spares_only_the_main_tree_s_folder() {
    const SPARED: &str = r".tmp\sweep-logs\run.log";
    let case = Case::new("box_run_pair_spared");
    let sibling_spared = format!(r"..\lib\{SPARED}");
    let command = [
        FAKE_TOOL,
        "write",
        SPARED,
        "log",
        "write",
        &sibling_spared,
        "log",
        "write",
        HALF_WRITTEN,
        "{",
        "err",
        "mid-write",
        "sleep",
        "600000",
    ];
    let mut payload = pair_payload(&case, &["lib"], &command);
    payload["SpareFolders"] = json!([".tmp/sweep-logs"]);
    let ignored = ".gitignore";
    pair_snapshot(
        &case,
        &mut payload,
        &[(ignored, "bin/\n.tmp/\n"), ("a.txt", "a\n")],
        &[("lib", &[(ignored, ".tmp/\n"), ("b.txt", "b\n")])],
    );
    let running = start_box(&case, &payload);
    running.wait_for_stderr("mid-write");
    let stopped = gate_box(&case, "stop", &self::payload(&payload), None);
    assert_eq!(stopped.code, Some(0), "{stopped:?}");
    assert_eq!(running.finish_read().code, Some(124), "the stop ended the command");
    let (main, lib) = (PathBuf::from(pair_tree(&payload, "app")), PathBuf::from(pair_tree(&payload, "lib")));
    assert!(
        main.join(SPARED).exists() && lib.join(SPARED).exists() && main.join(HALF_WRITTEN).exists(),
        "the stopped command left every file"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(lines(&next.stderr).contains(&CLEARING), "{next:?}");
    assert!(main.join(SPARED).exists(), "the main tree's spared folder survives: {next:?}");
    assert!(!lib.join(SPARED).exists(), "the sibling's folder of the same name is cleared: {next:?}");
    assert!(!main.join(HALF_WRITTEN).exists(), "a file elsewhere is cleared: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_clear_never_enters_a_junction_or_git() {
    let case = Case::new("box_run_clear_junction_git");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "laid"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\nsub/\nlinked/\n"), ("a.txt", "a\n")]);
    let work = killed_mid_write(&case, &payload);
    let outside = case.folder().join("outside");
    fs::create_dir_all(&outside).expect("the folder outside can be made");
    fs::write(outside.join("fresh.txt"), "x").expect("a fresh file outside can be written");
    junction(&work.join("linked"), &outside);
    fs::write(work.join(r".git\fresh-canary"), "x").expect("a fresh file in .git can be written");
    fs::create_dir_all(work.join("sub")).expect("a subfolder can be made");
    fs::write(work.join(r"sub\.git"), "x").expect("a fresh .git file can be written");

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!work.join(HALF_WRITTEN).exists(), "the clear ran: {next:?}");
    assert!(outside.join("fresh.txt").exists(), "nothing behind the junction is removed: {next:?}");
    assert!(fs::symlink_metadata(work.join("linked")).is_ok(), "the junction stays: {next:?}");
    assert!(work.join(r".git\fresh-canary").exists(), "nothing in .git is removed: {next:?}");
    assert!(work.join(r"sub\.git").exists(), "a .git file at any depth is skipped: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn box_run_clear_that_cannot_remove_a_file_refuses_with_layout() {
    let case = Case::new("box_run_clear_refuses");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "laid"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let work = killed_mid_write(&case, &payload);
    // Read sharing alone: no delete sharing, so the clear cannot remove it while it is held.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1)
        .open(work.join(HALF_WRITTEN))
        .expect("the half-written file can be held");

    let next = ran_next(&payload);
    let outcome = run_box(&case, &next);
    drop(held);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let said = lines(&outcome.stderr);
    let refusal = format!(
        "gate: remote could not clear what an interrupted command left in the work folder: {}: ",
        work.join(HALF_WRITTEN).display()
    );
    assert!(said.iter().any(|line| line.starts_with(&refusal)), "{refusal:?} in {outcome:?}");
    let tag = format!("gate-remote-refused: {} layout", field(&next, "Nonce"));
    assert!(said.contains(&tag.as_str()), "{outcome:?}");
    // The layout line does not say the path and the error again.
    let not_routed = |line: &&str| {
        line.starts_with("gate: not routed: the builder could not clear ")
            && line.ends_with("'s work folder: what an interrupted command left in it could not be cleared")
    };
    assert!(said.iter().any(not_routed), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran"), "the command never ran: {outcome:?}");
    assert!(
        command_record(&payload).exists(),
        "a clear that did not finish keeps the record: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The orphan's last steps when it only sleeps.
const SLEEPING: &[&str] = &["sleep", "600000"];

/// Starts a run of `payload` renamed for its second run, whose command writes its pid to `pid_file`, then
/// [`HALF_WRITTEN`], then takes the fake tool's steps `then`; kills the box process alone once the command said it
/// started, and returns the command, still running, opened to be waited for and ended.
fn orphaned_by_a_killed_box(case: &Case, payload: &Value, pid_file: &Path, then: &[&str]) -> StoppableProcess {
    let mut orphaned = renamed(payload, 1);
    let mut command = vec![
        FAKE_TOOL.to_owned(),
        "pid-to".to_owned(),
        shown(pid_file),
        "write".to_owned(),
        HALF_WRITTEN.to_owned(),
        "{".to_owned(),
        "err".to_owned(),
        "orphan-writing".to_owned(),
    ];
    command.extend(then.iter().map(|step| (*step).to_owned()));
    orphaned["Command"] = json!(command);
    let running = start_box(case, &orphaned);
    running.wait_for_stderr("orphan-writing");
    let killed = running.kill();
    let pid: u32 = fs::read_to_string(pid_file)
        .expect("the command wrote its pid")
        .trim()
        .parse()
        .expect("the pid file holds a pid");
    let opened = StoppableProcess::open(pid).expect("the command can be opened");
    assert!(opened.is_some(), "the command outlived its box: {killed:?}");
    let orphan = opened.expect("it is there");
    assert!(
        !orphan.wait(Duration::ZERO).expect("the command can be waited for"),
        "the command outlived its box: {killed:?}"
    );
    assert!(command_record(payload).exists(), "a box that died leaves the record");
    wait_until_closed(Path::new(field(payload, "Lock")));
    orphan
}

#[test]
fn a_command_left_running_by_a_killed_box_is_ended_before_the_next_run_clears() {
    let case = Case::new("box_run_orphan_ended");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "laid"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "the run that lays the work folder out: {first:?}");
    // It writes its file again and again, holding it without delete sharing, so a clear that ran before it was ended
    // could not remove the file and would refuse the run.
    let orphan = orphaned_by_a_killed_box(&case, &payload, &case.folder().join("orphan.pid"), &["rewrite", HALF_WRITTEN, "{"]);

    let next = run_box(&case, &ran_next(&payload));

    let ended = orphan.wait(Duration::ZERO).expect("the command can be waited for");
    if !ended {
        // Ended here, so a failed case leaves no command sleeping behind it.
        let _ = orphan.terminate(1);
    }
    assert!(ended, "the next run ends the command its killed box left: {next:?}");
    assert_eq!(next.code, Some(0), "{next:?}");
    let work = Path::new(field(&payload, "Work"));
    assert!(!work.join(HALF_WRITTEN).exists(), "the clear ran once the command was ended: {next:?}");
    assert!(!command_record(&payload).exists(), "the record goes once its command is ended: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// Whether `orphan` has ended; one still running is ended here, so a failed case leaves no command sleeping.
fn ended_or_ended_now(orphan: &StoppableProcess) -> bool {
    let ended = orphan.wait(Duration::ZERO).expect("the command can be waited for");
    if !ended {
        let _ = orphan.terminate(1);
    }
    ended
}

#[test]
fn a_layout_change_ends_the_recorded_command_before_it_clears() {
    let case = Case::new("box_run_layout_change_ends");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "laid"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "the run that lays the work folder out: {first:?}");
    let orphan = orphaned_by_a_killed_box(&case, &payload, &case.folder().join("orphan.pid"), SLEEPING);
    // The layout record names another layout, as a pair run in this work folder would have left it.
    fs::write(format!("{}.layout", field(&payload, "Work")), "pair other lib").expect("the layout record can be written");

    let next = run_box(&case, &ran_next(&payload));

    assert!(
        ended_or_ended_now(&orphan),
        "the clear of a changed layout ends the recorded command: {next:?}"
    );
    assert_eq!(next.code, Some(0), "{next:?}");
    let work = Path::new(field(&payload, "Work"));
    assert!(!work.join(HALF_WRITTEN).exists(), "the changed layout's clear ran: {next:?}");
    assert!(!command_record(&payload).exists(), "the record goes after the clear: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_malformed_command_record_clears_the_work_folder_and_ends_no_job() {
    let case = Case::new("box_run_record_malformed");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\old.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    backdated(&work.join(r"bin\old.txt"), Duration::from_mins(5));
    let orphan = orphaned_by_a_killed_box(&case, &payload, &case.folder().join("orphan.pid"), SLEEPING);
    // The job the killed run's command still runs in, after a start that is no time.
    fs::write(command_record(&payload), format!("not-a-time {}", field(&renamed(&payload, 1), "Job"))).expect("the record can be written");

    let next = run_box(&case, &ran_next(&payload));

    assert!(!ended_or_ended_now(&orphan), "a record of no form ends no job: {next:?}");
    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!work.join(r"bin\old.txt").exists(), "a record of no form clears every file: {next:?}");
    assert!(!command_record(&payload).exists(), "{next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_folder_in_place_of_the_command_record_is_removed_and_the_work_folder_cleared() {
    let case = Case::new("box_run_record_folder");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\old.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    backdated(&work.join(r"bin\old.txt"), Duration::from_mins(5));
    fs::create_dir_all(command_record(&payload).join("inside")).expect("a folder can stand in for the record");

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "a record that cannot be read never refuses: {next:?}");
    assert!(!work.join(r"bin\old.txt").exists(), "it counts as a record of no form: {next:?}");
    assert!(!command_record(&payload).exists(), "the folder is removed: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_work_folder_whose_name_differs_in_case_from_the_key_still_reads_its_record() {
    let case = Case::new("box_run_record_key_case");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\old.txt", "whole"]);
    let work = field(&payload, "Work").to_owned();
    let (parent, last) = work.rsplit_once('\\').expect("the work folder is in a folder");
    payload["Work"] = json!(format!(r"{parent}\{}", last.to_ascii_uppercase()));
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let work = killed_mid_write(&case, &payload);
    backdated(&work.join(r"bin\old.txt"), Duration::from_mins(5));

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!work.join(HALF_WRITTEN).exists(), "the clear ran: {next:?}");
    assert!(
        work.join(r"bin\old.txt").exists(),
        "the record is read as of its key, so only what the command wrote goes: {next:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A job name of the work folder of `payload`, as a record names one: the payload's own job name, unique to this test
/// process and case ([`box_payload`]), its run number `0000` turned to `ffff`, which no run of the case takes.
fn recorded_job_name(payload: &Value) -> String {
    let job = field(payload, "Job");
    let unique = job.strip_suffix("0000").expect("the payload's job name ends in its run number 0000");
    format!("{unique}ffff")
}

/// Lets the command [`held_in`] started go, and waits for it to end, so the case's folder can be removed.
fn let_go_and_wait(go: &Path, held: &gate_win32::Running) {
    let_go(go);
    let ended = held.wait(Duration::from_mins(1)).expect("the held command is looked at");
    assert!(ended.is_some(), "the held command ends once let go");
}

/// A job's security that lets this user only list it (`JOB_OBJECT_QUERY`), never end it.
fn listed_only() -> gate_win32::Descriptor {
    let user = gate_win32::current_user_sid().expect("this user's SID can be read");
    gate_win32::Descriptor::from_sddl(&format!("D:P(A;;0x4;;;{user})")).expect("the DACL parses")
}

/// Starts the fake tool in the job `job`, from the case's folder, waiting until `go` is made ([`let_go`]).
fn held_in(case: &Case, job: &Job, go: &Path) -> gate_win32::Running {
    let launch = Launch {
        application: PathBuf::from(FAKE_TOOL),
        command_line: format!("\"{FAKE_TOOL}\" wait \"{}\"", shown(go)).encode_utf16().collect(),
        directory: case.folder(),
        environment: EnvironmentBlock::new(std::env::vars_os()).expect("the block is built"),
        output: LaunchOutput::Pipes,
        priority: None,
    };
    launch
        .start_suspended()
        .expect("the held command starts")
        .assign_and_resume(job)
        .expect("it is assigned and resumed")
}

#[test]
fn a_recorded_job_of_this_user_that_denies_ending_and_still_runs_refuses_layout() {
    let case = Case::new("box_run_record_job_denies_ending");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\fresh.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    let name = recorded_job_name(&payload);
    let job = Job::create_secured(&name, &listed_only()).expect("the job can be made");
    let go = case.folder().join("go");
    let held = held_in(&case, &job, &go);
    fs::write(command_record(&payload), format!("{} {name}", Timestamp::now())).expect("the record can be written");

    let next = ran_next(&payload);
    let outcome = run_box(&case, &next);
    let lived = held.wait(Duration::ZERO).expect("the held command is looked at").is_none();
    let_go_and_wait(&go, &held);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let tag = format!("gate-remote-refused: {} layout", field(&next, "Nonce"));
    assert!(lines(&outcome.stderr).contains(&tag.as_str()), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran"), "the command never ran: {outcome:?}");
    let line = format!(
        "gate: remote could not clear what an interrupted command left in the work folder: {name}: {}",
        "it may not be ended and still has 1 process(es)"
    );
    assert!(lines(&outcome.stderr).contains(&line.as_str()), "{line:?} in {outcome:?}");
    assert!(lived, "the job's process is left as it is: {outcome:?}");
    assert!(command_record(&payload).exists(), "the record is kept: {outcome:?}");
    assert!(
        Path::new(field(&payload, "Work")).join(r"bin\fresh.txt").exists(),
        "nothing is cleared while the job may still write: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_missing_work_folder_ends_the_recorded_command_first() {
    let case = Case::new("box_run_missing_work_ends");
    let mut payload = pair_payload(&case, &["lib"], &[FAKE_TOOL, "out", "ran"]);
    allow_breakaway();
    pair_snapshot(&case, &mut payload, &[("a.txt", "a\n")], &[("lib", &[("b.txt", "b\n")])]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
    let name = recorded_job_name(&payload);
    let job = Job::create(&name).expect("the job can be made");
    let go = case.folder().join("go");
    let held = held_in(&case, &job, &go);
    fs::write(command_record(&payload), format!("{} {name}", Timestamp::now())).expect("the record can be written");
    // A pair's preflight leaves the work folder alone, so the run finds it missing.
    fs::remove_dir_all(field(&payload, "Work")).expect("the work folder can be removed");

    let next = run_box(&case, &ran_next(&payload));
    let ended = held.wait(Duration::ZERO).expect("the held command is looked at").is_some();
    if !ended {
        let_go_and_wait(&go, &held);
    }

    assert!(ended, "the command the record names is ended: {next:?}");
    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!command_record(&payload).exists(), "the record goes once its command is ended: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_record_written_under_another_case_of_the_key_is_read() {
    let case = Case::new("box_run_record_job_key_case");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\old.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let work = killed_mid_write(&case, &payload);
    backdated(&work.join(r"bin\old.txt"), Duration::from_mins(5));
    let record = command_record(&payload);
    let text = fs::read_to_string(&record).expect("the record can be read");
    let (start, job) = text.trim_end().split_once(' ').expect("the record names a job");
    let key = field(&payload, "Key");
    let other = job.replacen(key, &key.to_ascii_uppercase(), 1);
    assert_ne!(other, job, "the key has letters whose case can change");
    fs::write(&record, format!("{start} {other}")).expect("the record can be written");

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    assert!(!work.join(HALF_WRITTEN).exists(), "the clear ran: {next:?}");
    assert!(
        work.join(r"bin\old.txt").exists(),
        "the record is read with its start, so only what the command wrote goes: {next:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_recorded_job_that_may_be_listed_and_holds_no_process_is_left_and_the_clear_goes_on() {
    let case = Case::new("box_run_record_job_denied");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\fresh.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    // The record's job name, taken by a job that lets this user only list it, and that holds no process.
    let name = recorded_job_name(&payload);
    let _squatter = Job::create_secured(&name, &listed_only()).expect("the job can be made");
    fs::write(command_record(&payload), format!("{} {name}", Timestamp::now())).expect("the record can be written");

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "{next:?}");
    let line = format!("gate: remote: the recorded job {name} could not be opened (access denied); the clear goes on without ending it");
    assert!(lines(&next.stderr).contains(&line.as_str()), "{line:?} in {next:?}");
    let work = Path::new(field(&payload, "Work"));
    assert!(!work.join(r"bin\fresh.txt").exists(), "the clear went on: {next:?}");
    assert!(!command_record(&payload).exists(), "{next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// A named event made at `name`, held until dropped, so the name is taken by an object that is no job.
struct NamedEvent(windows_sys::Win32::Foundation::HANDLE);

impl NamedEvent {
    fn new(name: &str) -> NamedEvent {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated and outlives the call; no security attributes are given.
        let handle = unsafe { windows_sys::Win32::System::Threading::CreateEventW(std::ptr::null(), 1, 0, wide.as_ptr()) };
        assert!(!handle.is_null(), "the event {name} can be made: {}", std::io::Error::last_os_error());
        NamedEvent(handle)
    }
}

impl Drop for NamedEvent {
    fn drop(&mut self) {
        // SAFETY: the handle was made by `CreateEventW` and is closed only here.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[test]
fn a_recorded_job_name_taken_by_an_object_that_is_no_job_is_no_job_and_the_clear_goes_on() {
    let case = Case::new("box_run_record_job_event");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\fresh.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    let name = recorded_job_name(&payload);
    let _squatter = NamedEvent::new(&name);
    fs::write(command_record(&payload), format!("{} {name}", Timestamp::now())).expect("the record can be written");

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "an event at the job's name never refuses the run: {next:?}");
    let work = Path::new(field(&payload, "Work"));
    assert!(!work.join(r"bin\fresh.txt").exists(), "the clear went on: {next:?}");
    assert!(!command_record(&payload).exists(), "{next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_recorded_job_that_may_be_neither_ended_nor_listed_and_is_owned_as_the_boxs_jobs_refuses_layout() {
    let case = Case::new("box_run_record_job_owned");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "write", r"bin\fresh.txt", "whole"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    // An empty DACL: no one may end or list it, yet its owner, this user (or Administrators when elevated), is the box's.
    let name = recorded_job_name(&payload);
    let empty = gate_win32::Descriptor::from_sddl("D:").expect("the DACL parses");
    let _squatter = Job::create_secured(&name, &empty).expect("the job can be made");
    fs::write(command_record(&payload), format!("{} {name}", Timestamp::now())).expect("the record can be written");

    let next = ran_next(&payload);
    let outcome = run_box(&case, &next);

    assert_eq!(outcome.code, Some(75), "{outcome:?}");
    let tag = format!("gate-remote-refused: {} layout", field(&next, "Nonce"));
    assert!(lines(&outcome.stderr).contains(&tag.as_str()), "{outcome:?}");
    let owned = Regex::new(&format!(
        "^gate: remote could not clear what an interrupted command left in the work folder: {}: {}$",
        regex::escape(&name),
        r"it may be neither ended nor listed, and its owner S-1-5(-\d+)+ owns the box's own jobs"
    ))
    .expect("the pattern compiles");
    assert!(lines(&outcome.stderr).iter().any(|line| owned.is_match(line)), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran"), "the command never ran: {outcome:?}");
    assert!(command_record(&payload).exists(), "the record is kept: {outcome:?}");
    assert!(
        Path::new(field(&payload, "Work")).join(r"bin\fresh.txt").exists(),
        "nothing is cleared while the job may be the run's own: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_command_record_that_is_a_hard_link_is_replaced_by_its_own_and_the_file_outside_is_left_whole() {
    let case = Case::new("box_run_record_hard_link");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[(".gitignore", "bin/\n"), ("a.txt", "a\n")]);
    let first = run_box(&case, &payload);
    assert_eq!(first.code, Some(0), "{first:?}");
    let work = PathBuf::from(field(&payload, "Work"));
    fs::create_dir_all(work.join("bin")).expect("the bin folder can be made");
    fs::write(work.join(r"bin\old.txt"), "old").expect("the old file can be written");
    backdated(&work.join(r"bin\old.txt"), Duration::from_mins(5));
    let outside = case.folder().join("outside.txt");
    fs::write(&outside, "outside bytes").expect("the outside file can be written");
    let record = command_record(&payload);
    fs::hard_link(&outside, &record).expect("the record can be a hard link to the outside file");
    let renewing = PathBuf::from(format!("{}.new", record.display()));
    fs::write(&renewing, "stale").expect("a stale renewal can be left beside the record");

    let next = run_box(&case, &ran_next(&payload));

    assert_eq!(next.code, Some(0), "a record of more than one name never refuses: {next:?}");
    assert_eq!(
        fs::read_to_string(&outside).expect("the outside file is still there"),
        "outside bytes",
        "the file outside the work folder is left whole: {next:?}"
    );
    assert!(!renewing.exists(), "the stale renewal goes: {next:?}");
    assert!(!work.join(r"bin\old.txt").exists(), "a record of no form clears every file: {next:?}");
    assert!(!record.exists(), "the renewed record goes once the clear is done: {next:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_command_that_never_starts_leaves_no_command_record() {
    let case = Case::new("box_run_unstarted_no_record");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
    // Its job's name taken, so the run's job cannot be made and the command never starts.
    let _taken = Job::create(field(&payload, "Job")).expect("the job can be made");

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert!(!outcome.stdout.contains("ran"), "the command never ran: {outcome:?}");
    assert!(!command_record(&payload).exists(), "{outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_box_kill_of_a_payload_with_no_host_names_no_builder() {
    let case = Case::new("box_run_ceiling_no_host");
    let mut payload = box_payload(&case, "k", ENDLESS);
    payload["Timeout"] = json!(1);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    let kill =
        Regex::new(r"^gate: TIMED OUT after 1 s of load-adjusted time \(wall \d+ s, machine free 100% on average\); killed .+ and its children$")
            .expect("the pattern compiles");
    assert!(
        outcome.stderr.lines().any(|line| kill.is_match(line)),
        "the kill line without a host: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("TIMED OUT on"), "{outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_loaded_box_lets_a_command_run_past_its_wall_ceiling_while_under_its_adjusted_one() {
    let case = Case::new("box_run_ceiling_loaded");
    // 3.5 s of wall time past a 3 s ceiling; at 5% free the clock counts a twentieth of it.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "sleep", "3500", "out", "done", "exit", "0"]);
    payload["Timeout"] = json!(3);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "5"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stdout, "done\n", "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-killed:").is_empty(), "{outcome:?}");
    assert!(adjusted_seconds(&outcome, &payload) < 3.0, "under the ceiling: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_box_whose_sampler_fails_kills_only_at_the_backstop_and_says_no_adjusted_time() {
    let case = Case::new("box_run_ceiling_sampler_failed");
    let mut payload = box_payload(&case, "k", ENDLESS);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-sampler-fail", "true"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate: sampler failed:"),
        ["gate: sampler failed: --test-box-sampler-fail makes every sample fail (test seam only); watching by wall time only"],
        "said once: {outcome:?}"
    );
    assert!(
        lines_starting(&outcome, "gate: TIMED OUT").is_empty(),
        "no wall-time ceiling: {outcome:?}"
    );
    let backstop = Regex::new(concat!(
        r"^gate: BACKSTOP on builder: (\d+) s of wall time \(5 x 1 s ceiling, machine load unknown: the sampler failed\); ",
        r"killed .+ and its children$",
    ))
    .expect("the pattern compiles");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let at = said.iter().position(|line| backstop.is_match(line));
    assert!(at.is_some(), "the backstop line: {outcome:?}");
    let at = at.expect("it is there");
    let wall: u64 = backstop.captures(said[at]).expect("it matched")[1].parse().expect("whole seconds");
    assert!(wall >= 5, "five ceilings of wall time: {outcome:?}");
    assert_eq!(
        said.get(at + 1).copied(),
        Some(format!("gate-remote-killed: {} backstop", field(&payload, "Nonce")).as_str()),
        "{outcome:?}"
    );
    assert!(lines_starting(&outcome, "gate-remote-adjusted:").is_empty(), "{outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_payload_with_no_timeout_gives_the_command_no_ceiling_on_the_box() {
    let case = Case::new("box_run_ceiling_none");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "sleep", "1500", "out", "done", "exit", "0"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        peak_left_out(&payload, after_checkout(&payload, &outcome.stderr)),
        format!("{}\n{}\n{}\n", started_line(&payload), status_said(&payload, 0), back_none_said(&payload)),
        "no kill, no adjusted line, its status, and the command changed nothing: {outcome:?}"
    );
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

#[test]
fn a_box_run_that_ends_by_itself_says_its_load_adjusted_seconds() {
    let case = Case::new("box_run_ceiling_adjusted");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "e1", "exit", "3"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(adjusted_seconds(&outcome, &payload) < 600.0, "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-killed:").is_empty(), "{outcome:?}");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let output = said.iter().position(|line| *line == "e1");
    let adjusted = said.iter().position(|line| line.starts_with("gate-remote-adjusted:"));
    assert!(
        output.is_some() && output < adjusted,
        "the adjusted line comes after the command's drained output: {outcome:?}"
    );
}

#[test]
fn a_box_run_says_its_command_s_whole_status_after_its_output_and_exits_with_it() {
    let case = Case::new("box_run_status_whole");
    // 0xC0000005, an access violation, which fake-tool takes as a signed 32-bit status.
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "e1", "exit", "-1073741819"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(-1_073_741_819), "the command's whole status: {outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate-remote-status:"),
        [status_said(&payload, 3_221_225_477)],
        "one status line, unsigned: {outcome:?}"
    );
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let output = said.iter().position(|line| *line == "e1");
    let status = said.iter().position(|line| line.starts_with("gate-remote-status:"));
    assert!(
        output.is_some() && output < status,
        "the status line comes after the command's drained output: {outcome:?}"
    );
}

#[test]
fn a_box_run_whose_command_passes_says_status_0() {
    let case = Case::new("box_run_status_zero");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "done", "exit", "0"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(lines_starting(&outcome, "gate-remote-status:"), [status_said(&payload, 0)], "{outcome:?}");
}

#[test]
fn a_box_run_with_no_timeout_says_its_status_with_no_adjusted_line() {
    let case = Case::new("box_run_status_no_ceiling");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "256"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(256), "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-adjusted:").is_empty(), "no ceiling: {outcome:?}");
    assert_eq!(
        lines_starting(&outcome, "gate-remote-status:"),
        [status_said(&payload, 256)],
        "{outcome:?}"
    );
}

#[test]
fn a_box_run_says_its_command_s_peak_commit_right_before_its_status() {
    // What the command commits, and far more than it, its console and its donor add to that, in bytes.
    const COMMITTED: u64 = 256 * 1024 * 1024;
    const FAR_OVER: u64 = 4 * COMMITTED;
    let case = Case::new("box_run_peak_commit");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "commit-mib", "256", "err", "e1", "exit", "3"]);
    payload["Timeout"] = json!(600);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    let (at, bytes) = peak_commit_said(&outcome, &payload);
    assert!((COMMITTED..FAR_OVER).contains(&bytes), "the command held 256 MiB: {outcome:?}");
    assert_eq!(
        place_of(&outcome, "gate-remote-status:"),
        at + 1,
        "right before the status line: {outcome:?}"
    );
    assert!(place_of(&outcome, "e1") < at, "after the command's drained output: {outcome:?}");
}

#[test]
fn a_box_run_with_no_timeout_says_its_command_s_peak_commit_too() {
    let case = Case::new("box_run_peak_commit_no_ceiling");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "commit-mib", "256"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box(&case, &payload);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(lines_starting(&outcome, "gate-remote-adjusted:").is_empty(), "no ceiling: {outcome:?}");
    let (at, bytes) = peak_commit_said(&outcome, &payload);
    assert!(bytes >= 256 * 1024 * 1024, "the command held 256 MiB: {outcome:?}");
    assert_eq!(
        place_of(&outcome, "gate-remote-status:"),
        at + 1,
        "right before the status line: {outcome:?}"
    );
}

#[test]
fn a_command_the_box_s_ceiling_kills_has_its_peak_commit_said_before_the_kill_tag() {
    let case = Case::new("box_run_peak_commit_killed");
    let mut payload = box_payload(&case, "k", ENDLESS);
    payload["Timeout"] = json!(1);
    payload["Host"] = json!("builder");
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_seams(&case, &payload, &["--test-box-sample-ms", "20", "--test-box-free-percent", "100"]);

    assert_eq!(outcome.code, Some(124), "{outcome:?}");
    // The kill may come before a starved command has run at all, so only its job's having held something is certain.
    let (at, bytes) = peak_commit_said(&outcome, &payload);
    assert!(bytes > 0, "the job held a process: {outcome:?}");
    assert!(at < place_of(&outcome, "gate-remote-killed:"), "before the kill tag: {outcome:?}");
    wait_until_closed(Path::new(field(&payload, "Lock")));
}

/// The bytes waiting in a box's unread stdout that say it is about full: std gives a child's pipe a buffer of 64 KiB, and
/// a line of the flood is far shorter than the 4 KiB left out here.
const ABOUT_FULL: u32 = 60 * 1024;

/// The bytes the box wrote to its stdout `pipe` that no one has read yet.
fn unread_in(pipe: &ChildStdout) -> u32 {
    let mut waiting = 0;
    // SAFETY: the pipe is borrowed open for the whole call; no buffer is given, so nothing is copied or taken out of it,
    // and `waiting` is writable.
    let peeked = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &raw mut waiting,
            std::ptr::null_mut(),
        )
    };
    // A pipe whose box has gone holds nothing more to wait for.
    if peeked == 0 { 0 } else { waiting }
}

/// One `box run` of `payload` under its ceiling whose stdout is left unread, as a stalled connection leaves it, while its
/// command, which writes its pid to `pid_file`, floods it: the box's readers block in their write, holding its output
/// lock. The command's process is waited for with stdout still unread, and only then is the output read and the box
/// waited for. `None` when the box ended before its stdout was about full: the ceiling killed the command first.
fn flooded_past_its_ceiling(case: &Case, payload: &Value, pid_file: &Path) -> Option<Outcome> {
    let seams = ["box", "--test-box-sample-ms", "20", "--test-box-free-percent", "100", "run"];
    let BoxCall { mut command, request } = box_call(case, &seams, &self::payload(payload));
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the box starts");
    send_request(&mut child.stdin.take().expect("stdin is piped"), &request);
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    let errors = thread::spawn(move || {
        let mut said = Vec::new();
        stderr.read_to_end(&mut said).expect("the box's stderr is read");
        said
    });

    let deadline = Instant::now() + HANG_GUARD;
    let mut flooded = false;
    while !flooded && child.try_wait().expect("the box can be waited for").is_none() {
        assert!(
            Instant::now() < deadline,
            "the box neither filled its stdout nor ended within the hang guard"
        );
        thread::sleep(Duration::from_millis(5));
        flooded = unread_in(&stdout) >= ABOUT_FULL;
    }
    let ended = !flooded || {
        let pid = fs::read_to_string(pid_file).expect("the command wrote its pid before it flooded");
        // A command already gone has no process to open.
        StoppableProcess::open(pid.parse().expect("the pid file holds a pid"))
            .expect("the command is looked for")
            .is_none_or(|command| command.wait(HANG_GUARD).expect("the command can be waited for"))
    };
    if !ended {
        // Ends the command through its job, so a box that never kills it leaves nothing running.
        gate_box(case, "stop", &self::payload(payload), None);
    }
    let mut raw_stdout = Vec::new();
    stdout.read_to_end(&mut raw_stdout).expect("the box's stdout is read");
    let code = child.wait().expect("the box ends once its output is read").code();
    let outcome = read_back(&Outcome {
        code,
        stdout: String::from_utf8_lossy(&raw_stdout).into_owned(),
        stderr: String::from_utf8_lossy(&errors.join().expect("the stderr reader does not panic")).into_owned(),
        raw_stdout,
    });
    assert!(
        ended,
        "the command past its ceiling was never ended while the box's output was unread; the box said {}",
        outcome.stderr
    );
    flooded.then_some(outcome)
}

/// The end of a killed command waits on no write to the client: a connection that takes no more output keeps neither the
/// ceiling's kill nor the end of the job, and what the box says of the kill comes once the output moves again.
#[test]
fn a_ceiling_kill_ends_the_command_while_the_box_s_output_is_unread() {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        let case = Case::new("box_run_ceiling_kill_unread");
        let pid_file = case.folder().join("command.pid");
        let pid_word = shown(&pid_file);
        let flood = "flood ".repeat(15);
        let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "pid-to", &pid_word, "lines", "10000000", &flood]);
        payload["Timeout"] = json!(1);
        payload["Host"] = json!("builder");
        snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

        // A command starved past its ceiling before it filled the pipe proves nothing here, so a fresh one is run.
        if let Some(outcome) = flooded_past_its_ceiling(&case, &payload, &pid_file) {
            assert_eq!(outcome.code, Some(124), "{}", outcome.stderr);
            let (at, bytes) = peak_commit_said(&outcome, &payload);
            assert!(bytes > 0, "the job held a process: {}", outcome.stderr);
            assert!(at < place_of(&outcome, "gate-remote-killed:"), "before the kill tag: {}", outcome.stderr);
            return;
        }
        assert!(
            Instant::now() < deadline,
            "every command was killed before it filled the box's stdout, until the hang guard"
        );
    }
}

/// How long the case below goes on with fresh runs while the box's 1 s ceiling kills each command before it wrote its
/// output: a hang guard a passing run never reaches.
const WRITTEN_BEFORE_THE_KILL_GUARD: Duration = Duration::from_secs(300);

/// A box run whose command writes `drained` on stderr, then marks a file, then sleeps past its 1 s ceiling, the kill
/// said to leave a process: its payload and outcome, from the first run whose command marked the file, so the output
/// was in the pipe before the kill. A command starved past its ceiling before it wrote is killed with nothing to drain,
/// which proves nothing of the drain, so such a run is followed by a fresh one, up to the hang guard. A run that was
/// not the ceiling kill this case expects is returned at once, so the caller's asserts fail with its own output.
fn killed_after_its_output() -> (Value, Outcome) {
    let guard = Instant::now() + WRITTEN_BEFORE_THE_KILL_GUARD;
    let kill = Regex::new(r"^gate: TIMED OUT on builder after 1 s of load-adjusted time ").expect("the pattern compiles");
    loop {
        let case = Case::new("box_run_ceiling_kill_leaves");
        let written = case.folder().join("written");
        let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "err", "drained", "mark", &shown(&written), "sleep", "600000"]);
        payload["Timeout"] = json!(1);
        payload["Host"] = json!("builder");
        snapshot(&case, &mut payload, &[("a.txt", "a\n")]);
        let seams = [
            "--test-box-sample-ms",
            "20",
            "--test-box-free-percent",
            "100",
            "--test-box-kill-leaves",
            "1",
        ];
        let outcome = run_box_with_seams(&case, &payload, &seams);
        wait_until_closed(Path::new(field(&payload, "Lock")));
        let was_the_kill = outcome.code == Some(124) && outcome.stderr.lines().any(|line| kill.is_match(line));
        if !was_the_kill || written.exists() {
            return (payload, outcome);
        }
        assert!(
            Instant::now() < guard,
            "every command was killed before it wrote its output, until the hang guard: {outcome:?}"
        );
    }
}

#[test]
fn a_box_kill_that_leaves_a_process_says_a_note_then_still_the_kill_line_and_tag_and_124() {
    let (payload, outcome) = killed_after_its_output();

    assert_eq!(outcome.code, Some(124), "a kill whatever its ending left: {outcome:?}");
    let note = Regex::new(r"^gate: note: the box's ceiling kill left 1 process\(es\) running in job \S+$").expect("the pattern compiles");
    let kill = Regex::new(r"^gate: TIMED OUT on builder after 1 s of load-adjusted time ").expect("the pattern compiles");
    let said: Vec<&str> = outcome.stderr.lines().collect();
    let drained = said.iter().position(|line| *line == "drained");
    let noted = said.iter().position(|line| note.is_match(line));
    let killed = said.iter().position(|line| kill.is_match(line));
    assert!(
        drained.is_some() && noted.is_some() && killed.is_some(),
        "the output, the note and the kill line: {outcome:?}"
    );
    assert!(
        drained < noted && noted < killed,
        "the drained output, then the note, then the kill line: {outcome:?}"
    );
    let at = killed.expect("it is there");
    assert_eq!(
        said.get(at + 1).copied(),
        Some(format!("gate-remote-killed: {} timed-out", field(&payload, "Nonce")).as_str()),
        "the kill tag right after the kill line: {outcome:?}"
    );
}

/// The test seam that starts a stand-in in place of Git's MSYS keeper: its program, then each of its words, separated by
/// `|`.
const KEEPER_STAND_IN: &str = "GATE_TEST_BOX_MSYS_KEEPER";
/// The test seam that sets how long the box waits for the keeper's echo, in milliseconds.
const KEEPER_LIMIT_MS: &str = "GATE_TEST_BOX_MSYS_KEEPER_MS";
/// The start and the end of the line a box says when it could not start the keeper, its reason between them.
const UNKEPT_START: &str = "gate: box could not start Git's MSYS keeper: ";
const UNKEPT_END: &str = "; a Git shell killed as it starts can stall later ones";

/// `gate box run` of `payload` with the keeper's stand-in `stand_in`, and the wait for its echo `limit_ms` when given,
/// to its end.
fn run_box_with_keeper(case: &Case, payload: &Value, stand_in: &[&str], limit_ms: Option<&str>) -> Outcome {
    let mut call = box_call(case, &["box", "run"], &self::payload(payload));
    call.env(KEEPER_STAND_IN, stand_in.join("|"));
    if let Some(ms) = limit_ms {
        call.env(KEEPER_LIMIT_MS, ms);
    }
    call.finish_read()
}

/// The lines of `outcome`'s stderr saying the keeper could not be started.
fn unkept_lines(outcome: &Outcome) -> Vec<&str> {
    lines_starting(outcome, UNKEPT_START)
}

#[test]
fn box_run_keeps_the_msys_keeper_running_through_the_command_and_ends_it_after() {
    let case = Case::new("box_run_msys_keeper");
    let pid_file = case.folder().join("keeper.pid");
    let pid_word = shown(&pid_file);
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "alive", &pid_word]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    // The stand-in first leaves a file in the work folder, which only a checkout after it clears; it outlives the end
    // of its input, so only the end of its job ends it.
    let before_checkout = Path::new(field(&payload, "Work")).join("keeper-before-checkout.txt");
    let before_word = shown(&before_checkout);
    let stand_in = [FAKE_TOOL, "write", &before_word, "x", "pid-to", &pid_word, "echo", "sleep", "600000"];
    let outcome = run_box_with_keeper(&case, &payload, &stand_in, Some("600000"));

    assert_eq!(
        outcome.code,
        Some(0),
        "the keeper was up before the command and while it ran: {outcome:?}"
    );
    assert!(unkept_lines(&outcome).is_empty(), "{outcome:?}");
    assert!(
        !before_checkout.exists(),
        "the keeper was up before the checkout cleared the work folder: {outcome:?}"
    );
    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("the keeper wrote its pid")
        .trim()
        .parse()
        .expect("the pid file holds a pid");
    assert!(
        outcome.stdout.contains(&format!("alive {pid}\n")),
        "the command saw the keeper: {outcome:?}"
    );
    wait_until_gone(pid);
}

#[test]
fn box_run_starts_the_msys_keeper_non_elevated_on_the_restricted_token() {
    let case = Case::new("box_run_msys_keeper_token");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let token_file = case.folder().join("keeper-token");
    let token_word = shown(&token_file);
    let stand_in = [FAKE_TOOL, "token-to", token_word.as_str(), "echo"];
    let outcome = run_box_with_keeper(&case, &payload, &stand_in, Some("600000"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(unkept_lines(&outcome).is_empty(), "{outcome:?}");
    assert!(outcome.stdout.contains("ran\n"), "the command ran: {outcome:?}");
    let lines: Vec<String> = fs::read_to_string(&token_file)
        .expect("the keeper wrote its token facts")
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(lines.iter().any(|line| line == "not-elevated"), "{lines:?}");
    let dacl = restricted_dacl_line();
    assert!(lines.contains(&dacl), "the keeper's restricted token's default DACL, {dacl:?}: {lines:?}");
}

#[test]
fn box_run_that_cannot_start_the_msys_keeper_says_so_once_and_runs_the_command() {
    let case = Case::new("box_run_msys_keeper_missing");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "exit", "3"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let missing = shown(&case.folder().join("no-such-keeper.exe"));
    let outcome = run_box_with_keeper(&case, &payload, &[&missing], None);

    assert_eq!(outcome.code, Some(3), "the command ran with its usual status: {outcome:?}");
    let unkept = unkept_lines(&outcome);
    assert_eq!(unkept.len(), 1, "one line: {outcome:?}");
    assert!(unkept[0].ends_with(UNKEPT_END), "{outcome:?}");
}

#[test]
fn box_run_whose_msys_keeper_ends_without_answering_says_its_stderr_and_runs_the_command() {
    let case = Case::new("box_run_msys_keeper_ended");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let stand_in = [FAKE_TOOL, "err", "add_item failed, errno 1", "exit", "0"];
    let outcome = run_box_with_keeper(&case, &payload, &stand_in, Some("600000"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran\n"), "the command ran: {outcome:?}");
    let unkept = unkept_lines(&outcome);
    assert_eq!(unkept.len(), 1, "one line: {outcome:?}");
    assert_eq!(
        unkept[0],
        format!("{UNKEPT_START}it ended without answering: add_item failed, errno 1{UNKEPT_END}"),
        "{outcome:?}"
    );
}

#[test]
fn box_run_whose_msys_keeper_does_not_answer_says_so_once_and_runs_the_command() {
    let case = Case::new("box_run_msys_keeper_silent");
    let mut payload = box_payload(&case, "k", &[FAKE_TOOL, "out", "ran"]);
    snapshot(&case, &mut payload, &[("a.txt", "a\n")]);

    let outcome = run_box_with_keeper(&case, &payload, &[FAKE_TOOL, "swallow"], Some("100"));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran\n"), "the command ran: {outcome:?}");
    let unkept = unkept_lines(&outcome);
    assert_eq!(unkept.len(), 1, "one line: {outcome:?}");
    assert_eq!(
        unkept[0],
        format!("{UNKEPT_START}it did not answer within 0.1 s{UNKEPT_END}"),
        "{outcome:?}"
    );
}

/// `gate box` with `args` after `box` and `GATE_TEST_BOX_TRUST=check`, run to its end with its stdin left open and
/// empty, so a box that read it would never end.
fn box_judging_its_image(case: &Case, args: &[&str]) -> Outcome {
    let mut words = vec!["box"];
    words.extend_from_slice(args);
    let mut command = bare_box_command(case, &words);
    command.env("GATE_TEST_BOX_TRUST", "check");
    let (running, stdin) = start_with_stdin(command);
    let outcome = running.finish_read();
    drop(stdin);
    outcome
}

#[test]
fn a_box_whose_own_image_this_user_owns_refuses_every_verb() {
    let case = Case::new("box_image_untrusted");
    let gate = Path::new(env!("CARGO_BIN_EXE_gate"));
    let prefix = "gate: the builder's gate install is not trusted: ";

    for args in [&["preflight", "--stdin"][..], &["--test-box-register", "ok", "register-desktop"][..]] {
        let outcome = box_judging_its_image(&case, args);

        assert_eq!(outcome.code, Some(1), "{args:?}: {outcome:?}");
        // The preflight says its version line first, so a PC client of another version falls back on the version rather
        // than a bare status 1; every other verb says nothing on stdout.
        let version = format!("gate: remote version {}\n", build_version(&case));
        let expected = if args[0] == "preflight" { version.as_str() } else { "" };
        assert_eq!(outcome.stdout, expected, "{args:?}: {outcome:?}");
        let line = outcome.stderr.strip_suffix('\n').unwrap_or(&outcome.stderr);
        assert!(!line.contains('\n'), "one line: {args:?}: {outcome:?}");
        let why = line.strip_prefix(prefix).map(str::to_lowercase);
        // The object at fault is gate.exe itself or a folder above it, named by its final path.
        let named = why.is_some_and(|why| {
            gate.ancestors()
                .any(|object| why.starts_with(&format!("{} ", object.display()).to_lowercase()))
        });
        assert!(named, "the refusal names the gate or a folder above it: {args:?}: {outcome:?}");
    }
}

/// The preflight's install refusal says its version line first, so a PC client of another version falls back on the
/// version rather than a bare status 1.
#[test]
fn the_preflights_install_refusal_says_the_version_line_first() {
    let case = Case::new("box_preflight_install_version_first");

    let outcome = box_judging_its_image(&case, &["preflight", "--stdin"]);

    assert_eq!(outcome.code, Some(1), "{outcome:?}");
    assert_eq!(outcome.stdout, format!("gate: remote version {}\n", build_version(&case)), "{outcome:?}");
    assert!(
        outcome.stderr.starts_with("gate: the builder's gate install is not trusted: "),
        "{outcome:?}"
    );
    assert_eq!(outcome.stderr.lines().count(), 1, "one install line after the version line: {outcome:?}");
}

/// The `channel-check` payload: the call's `Nonce`, and with `channel` a data channel on loopback from loopback with
/// the case's proofs.
fn channel_check_payload(channel: bool) -> Value {
    let mut payload = json!({ "Nonce": "00112233445566778899aabbccddeeff" });
    if channel {
        payload["Channel"] = json!({
            "Address": "127.0.0.1",
            "Peer": "127.0.0.1",
            "BoxProof": channel_pc::BOX_PROOF,
            "PcProof": channel_pc::PC_PROOF,
        });
    }
    payload
}

#[test]
fn channel_check_proves_the_pc_and_says_its_port_line() {
    let case = Case::new("box_channel_check_proves");
    let payload = channel_check_payload(true);
    let mut args = vec!["box"];
    args.extend(channel_pc::with_windows(&[]));
    args.push("channel-check");
    let running = box_call(&case, &args, &self::payload(&payload)).start();
    // The box binds a port of the range itself; the case reads it back from the box's line.
    let prefix = format!("gate-remote-channel: {} ", field(&payload, "Nonce"));
    let said = running.wait_for_stderr_where("the data channel line", |said| said.lines().any(|line| line.starts_with(&prefix)));
    let port: u16 = said
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(|port| port.trim().parse().ok())
        .expect("the channel line names a port");

    let mut stream = channel_pc::pc_connected(port);
    channel_pc::proved(&mut stream, channel_pc::PC_PROOF);
    let mut rest = Vec::new();
    let read = std::io::Read::read_to_end(&mut stream, &mut rest);
    let outcome = running.finish_read();

    assert!(
        read.is_err() || rest.is_empty(),
        "the box sends nothing after its proof: {} came",
        rest.len()
    );
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{}\n", channel_pc::channel_line(&payload, port)), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    channel_pc::assert_no_proof(&outcome);
}

#[test]
fn channel_check_refuses_a_request_without_a_channel() {
    let case = Case::new("box_channel_check_no_channel");

    let outcome = gate_box(&case, "channel-check", &self::payload(&channel_check_payload(false)), None);

    assert_eq!(outcome.code, Some(2), "{outcome:?}");
    assert_eq!(outcome.stdout, "", "{outcome:?}");
    assert_eq!(outcome.stderr, "gate: box payload lacks Channel\n", "{outcome:?}");
}
