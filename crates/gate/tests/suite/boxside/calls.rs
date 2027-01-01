//! How the cases call the hidden `gate box`: the request line, the call not yet started, its read-back outcome, the
//! folders of a request's payload, and the git and `PATH` every call is given.

use std::ffi::OsString;
use std::fs;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::ops::{Deref, DerefMut};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gate_win32::StoppableProcess;
use gate_wire::stamp::{Tag, is_process_line, unstamped};
use serde_json::{Value, json};
use windows_sys::Win32::System::Pipes::{PIPE_NOWAIT, PIPE_WAIT, PeekNamedPipe, SetNamedPipeHandleState};

use super::fixtures::SUITE_GIT_LONG_MS;
use crate::git_repo::git_program;
use crate::support::{
    Case, GIT_REDIRECTS, HANG_GUARD, Outcome, Running, StderrCloser, shown, start_with_closable_stderr, start_with_closed_stdout,
    start_with_stderr_to, start_with_stdin,
};

pub(super) const BOX_USAGE: &str = concat!(
    "usage: gate box preflight|run|stop|boot|outputs|inflight|inputs|lfs|drain --stdin (the base64 JSON request as stdin's first line)\n",
    "       gate box prune --root <folder> [--keys <key>...]\n",
    "       gate box hold --root <root> --holder <text> --ceiling <seconds> [--wait <seconds>] -- <command> [args...]\n",
    "       gate box desktop-hold --root <folder> --holder <text> --ceiling <seconds> [--wait <seconds>]\n",
);

/// The request line for `json`, as the remote client encodes it: base64 of the JSON, without its newline.
pub(super) fn payload(json: &Value) -> String {
    STANDARD.encode(json.to_string())
}

/// The heartbeat period every box call of the suite passes unless it says otherwise: long enough that no beat lands in
/// a case's output however slow a loaded machine makes the run.
pub(super) const QUIET_HEARTBEAT_MS: &str = "2147483647";

/// A `gate box … --stdin` not yet started and the request it reads as stdin's first line, which each start writes. It
/// derefs to its command, so a case sets the box's environment as on any command.
pub(super) struct BoxCall {
    pub(super) command: Command,
    pub(super) request: String,
}

impl BoxCall {
    /// Starts the box with its request line written and its stdin left open, for the case to write more or to drop.
    pub(super) fn start_with_stdin(self) -> (Running, ChildStdin) {
        let (running, mut stdin) = start_with_stdin(self.command);
        send_request(&mut stdin, &self.request);
        (running, stdin)
    }

    /// Starts the box with its request line written and its stdin then closed.
    pub(super) fn start(self) -> Running {
        let (running, stdin) = self.start_with_stdin();
        drop(stdin);
        running
    }

    /// Runs the box to its end, its request line written and its stdin then closed.
    pub(super) fn finish(self) -> Outcome {
        read_back(&self.start().finish())
    }

    /// Starts the box as [`start_with_closed_stdout`] does, its request line written and its stdin then closed.
    pub(super) fn start_with_closed_stdout(self) -> Running {
        let (running, mut stdin) = start_with_closed_stdout(self.command);
        send_request(&mut stdin, &self.request);
        drop(stdin);
        running
    }

    /// Starts the box as [`start_with_closable_stderr`] does, its request line written and its stdin then closed; the
    /// case closes the box's stderr with the [`StderrCloser`] returned.
    pub(super) fn start_with_closable_stderr(self) -> (Running, StderrCloser) {
        let (running, stdin, stderr) = self.start_with_stdin_and_closable_stderr();
        drop(stdin);
        (running, stderr)
    }

    /// [`BoxCall::start_with_closable_stderr`] with the box's stdin left open, for the case to write more.
    pub(super) fn start_with_stdin_and_closable_stderr(self) -> (Running, ChildStdin, StderrCloser) {
        let (running, mut stdin, stderr) = start_with_closable_stderr(self.command);
        send_request(&mut stdin, &self.request);
        (running, stdin, stderr)
    }

    /// Starts the box as a client that can stall hears it: its stderr a pipe only the case reads ([`StallingClient`]),
    /// its request line written and its stdin then closed.
    pub(super) fn start_with_stalling_client(self) -> StallingClient {
        let (stderr, writer) = io::pipe().expect("the stderr pipe is made");
        let boxs = writer.try_clone().expect("the pipe's write end can be copied for the box");
        let (running, mut stdin) = start_with_stderr_to(self.command, boxs);
        send_request(&mut stdin, &self.request);
        StallingClient {
            running,
            stderr,
            writer,
            said: Vec::new(),
            filler: 0,
        }
    }
}

/// How many bytes [`StallingClient::stall_after`] writes at a time, before it tops the pipe up a byte at a time.
const FILL_CHUNK: usize = 4096;

/// How long [`ran_ahead`] gives a command that should not have started to show that it did.
const HEAD_START: Duration = Duration::from_secs(2);

/// Whether the command that writes `pid_file` ran within [`HEAD_START`] while its box's client is stalled. One that
/// starts later is missed, so a slow machine can only hide a command that started, never make one up.
pub(super) fn ran_ahead(pid_file: &Path) -> bool {
    let started = Instant::now();
    while !pid_file.exists() && started.elapsed() < HEAD_START {
        thread::sleep(Duration::from_millis(5));
    }
    pid_file.exists()
}

/// A box's client whose stderr the case reads itself, so it can stop reading at a line of its choice: the case holds the
/// pipe's write end too, and fills it while the box is parked. A case that fails before its box ended ends the box and
/// what it started, as [`Running`]'s drop does, and closes the pipe.
pub(super) struct StallingClient {
    /// Declared first, so the box is ended before its pipe closes.
    running: Running,
    stderr: PipeReader,
    writer: PipeWriter,
    /// The box's stderr read so far.
    said: Vec<u8>,
    /// How many bytes of the case's own fill are still in the pipe, ahead of what the box says next.
    filler: usize,
}

impl StallingClient {
    /// Reads the box's stderr as it comes until `holds` is true of all of it so far; fails naming `what` when the box
    /// ends first or after the hang guard.
    pub(super) fn read_until(&mut self, what: &str, holds: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            // Looked at before the read, so what the box said by then is read before the case goes on.
            let ended = !self.running.is_running();
            let held = holds(&String::from_utf8_lossy(&self.said));
            self.read_waiting();
            if held {
                return;
            }
            let said = String::from_utf8_lossy(&self.said);
            assert!(!ended, "the box ended before {what}: {said}");
            assert!(Instant::now() < deadline, "{what} did not happen within the hang guard: {said}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Reads the bytes waiting in the pipe, and no more, so it never waits; the case's own fill is left out.
    fn read_waiting(&mut self) {
        let mut waiting = vec![0; unread_in(&self.stderr) as usize];
        self.stderr.read_exact(&mut waiting).expect("the box's stderr is read");
        let fill = self.filler.min(waiting.len());
        self.filler -= fill;
        self.said.extend_from_slice(&waiting.split_off(fill));
    }

    /// Stops reading: fills the pipe so that the box can write `room` more bytes and then blocks. The box must be parked,
    /// as the pipe does not wait for room meanwhile, for the box either.
    pub(super) fn stall_after(&mut self, room: usize) {
        self.read_waiting();
        // Only an empty pipe can be told not to wait for room.
        self.set_wait(PIPE_NOWAIT);
        // A chunk of its own, so reading it back frees exactly its bytes.
        let mut first = vec![b'x'; room];
        self.writer.write_all(&first).expect("the pipe has room for the first chunk");
        for chunk in [&[b'x'; FILL_CHUNK][..], b"x"] {
            loop {
                let wrote = self.writer.write(chunk).expect("the pipe is filled");
                self.filler += wrote;
                if wrote < chunk.len() {
                    break;
                }
            }
        }
        self.set_wait(PIPE_WAIT);
        self.stderr.read_exact(&mut first).expect("the first chunk is read back");
    }

    /// Sets the wait mode `mode` (`PIPE_WAIT` or `PIPE_NOWAIT`) on the pipe's write end, the box's copy of it included.
    fn set_wait(&self, mode: u32) {
        // SAFETY: the handle is open while `writer` lives; the mode is read only, and the two limits are not given.
        let set = unsafe { SetNamedPipeHandleState(self.writer.as_raw_handle(), &raw const mode, std::ptr::null(), std::ptr::null()) };
        assert!(set != 0, "the pipe's wait mode is set: {}", io::Error::last_os_error());
    }

    /// Whether the box has said something since [`StallingClient::stall_after`].
    pub(super) fn said_more(&self) -> bool {
        unread_in(&self.stderr) as usize > self.filler
    }

    /// Reads on to the end of the box, and gives its outcome as [`read_back`] does; fails with what the box said so far
    /// after the hang guard.
    pub(super) fn finish_read(mut self) -> Outcome {
        let deadline = Instant::now() + HANG_GUARD;
        loop {
            // Looked at before the read, so all the box said is read once it has ended.
            let ended = !self.running.is_running();
            self.read_waiting();
            if ended {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the box did not end within the hang guard once its output was read: {}",
                String::from_utf8_lossy(&self.said)
            );
            thread::sleep(Duration::from_millis(5));
        }
        read_back(&Outcome {
            stderr: String::from_utf8_lossy(&self.said).into_owned(),
            ..self.running.finish()
        })
    }
}

/// Waits for `running`, a box whose client went or whose step parked, to end, failing once `guard` has passed while it
/// still runs: the box is ended then, and the failure prints what it said so far, so a fired guard says where it was.
#[expect(clippy::panic, reason = "a box that never ended fails its case with what it said so far")]
pub(super) fn ended_within(mut running: Running, guard: Duration) -> Outcome {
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
pub(super) fn read_back(outcome: &Outcome) -> Outcome {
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
pub(super) fn raw_texts(raw: &[u8]) -> Vec<u8> {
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
pub(super) trait ReadBack {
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
pub(super) fn send_request(stdin: &mut ChildStdin, request: &str) {
    drop(stdin.write_all(format!("{request}\n").as_bytes()));
}

/// `gate box` with `args` after `box` (the seams, then the verb) and `--stdin`, its heartbeat period
/// [`QUIET_HEARTBEAT_MS`] and the walk above its work root ending at the case folder, without the git variables the
/// suite may have inherited; `request` is its stdin's first line.
pub(super) fn box_call(case: &Case, args: &[&str], request: &str) -> BoxCall {
    box_call_stopped_at(case, &case.folder(), args, request)
}

/// [`box_call`] with the walk above the work root ending at `stop`, unjudged, in place of the case folder. Its long git
/// steps are bound at [`SUITE_GIT_LONG_MS`] in place of the box's 30 minutes, so the box's own bound fires before the
/// suite's [`HANG_GUARD`] and a hung git step is said by the box, naming what still ran.
pub(super) fn box_call_stopped_at(case: &Case, stop: &Path, args: &[&str], request: &str) -> BoxCall {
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
pub(super) fn bare_box_call(case: &Case, args: &[&str], request: &str) -> BoxCall {
    let mut words = args.to_vec();
    words.push("--stdin");
    BoxCall {
        command: bare_box_command(case, &words),
        request: request.to_owned(),
    }
}

/// The gate with `args` as they are, no seam added, without the git variables the suite may have inherited.
pub(super) fn bare_box_command(case: &Case, args: &[&str]) -> Command {
    let mut command = case.gate_without_state_dir(args);
    for name in GIT_REDIRECTS {
        command.env_remove(name);
    }
    command
}

/// `gate box <verb> --stdin` of the request line `request`, with `PATH` set to `path` when given, to its end.
pub(super) fn gate_box(case: &Case, verb: &str, request: &str, path: Option<&OsString>) -> Outcome {
    let mut call = box_call(case, &["box", verb], request);
    if let Some(path) = path {
        call.env("PATH", path);
    }
    call.finish_read()
}

/// A preflight's two folders under the case folder, laid out as the client lays out a builder's root: the bare
/// repository `remote\k.git` and the work folder `remote\work\k`, the root `remote` not yet made.
pub(super) struct Folders {
    pub(super) bare: String,
    pub(super) work: String,
}

impl Folders {
    pub(super) fn new(case: &Case) -> Folders {
        let remote = case.folder().join("remote");
        let text = |path: PathBuf| path.to_str().expect("the case folder is Unicode").to_owned();
        Folders {
            bare: text(remote.join("k.git")),
            work: text(remote.join("work").join("k")),
        }
    }

    pub(super) fn payload(&self) -> String {
        payload(&json!({"Key": "k", "Bare": self.bare, "Work": self.work, "Lock": format!("{}.lock", self.work), "Job": "unused"}))
    }

    fn alternates_path(&self) -> PathBuf {
        Path::new(&self.work).join(".git").join("objects").join("info").join("alternates")
    }

    pub(super) fn alternates(&self) -> Vec<u8> {
        fs::read(self.alternates_path()).expect("the alternates file can be read")
    }

    /// What preflight writes as the alternates file.
    pub(super) fn written_alternates(&self) -> Vec<u8> {
        format!("{}/objects\n", self.bare.replace('\\', "/")).into_bytes()
    }
}

/// `git` with `args`, which must succeed; its stdout less the line end.
pub(super) fn git(args: &[&str]) -> String {
    let mut command = Command::new(git_program());
    for name in GIT_REDIRECTS {
        command.env_remove(name);
    }
    crate::support::git_home_for(&mut command);
    let output = command.args(args).output().expect("git starts; the box cases need git on PATH");
    assert!(output.status.success(), "git {args:?} failed: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim_end().to_owned()
}

/// The folder on the suite's PATH that holds git.exe.
pub(super) fn git_folder() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH is set");
    std::env::split_paths(&path)
        .find(|folder| folder.join("git.exe").is_file())
        .expect("git.exe is on PATH; the box cases need it")
}

/// A PATH of `folders`, then git's folder.
pub(super) fn path_with_git(folders: &[PathBuf]) -> OsString {
    std::env::join_paths(folders.iter().cloned().chain([git_folder()])).expect("the folders join into a PATH")
}

/// A PATH of `folders` first, then the suite's own PATH less every folder holding a `dotnet`: the box finds the stub's
/// dotnet and no real one behind it, and git keeps everything its helpers need. A git with its own bin folder alone on
/// PATH, under a caller's `MSYSTEM`, cannot find `sh` and crashes with an access violation at its first shell start,
/// which a run's `git fetch` reaches, though the steps a preflight runs do not.
pub(super) fn path_for_run(folders: &[PathBuf]) -> OsString {
    let own = std::env::var_os("PATH").expect("PATH is set");
    let without_dotnet = std::env::split_paths(&own).filter(|folder| !holds_dotnet(folder));
    std::env::join_paths(folders.iter().cloned().chain(without_dotnet)).expect("the folders join into a PATH")
}

/// Whether `folder` holds a `dotnet` named with any of the four extensions a `PATHEXT` search tries, `.exe`, `.cmd`,
/// `.bat` and `.com`, so [`path_for_run`] drops it.
pub(super) fn holds_dotnet(folder: &Path) -> bool {
    ["exe", "cmd", "bat", "com"]
        .iter()
        .any(|extension| folder.join(format!("dotnet.{extension}")).is_file())
}

pub(super) fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// Checks a passed preflight said no `gate: ` line on stderr (git's own hints may be there) and returns its stdout lines.
pub(super) fn passed(outcome: &Outcome) -> Vec<&str> {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.lines().any(|line| line.starts_with("gate: ")), "{outcome:?}");
    lines(&outcome.stdout)
}

/// Which of a box's two output streams a case leaves unread, as a stalled connection leaves it.
#[derive(Clone, Copy)]
pub(super) enum Unread {
    Stdout,
    Stderr,
}

impl Unread {
    /// The fake-tool step that floods the stream.
    pub(super) fn flooding_step(self) -> &'static str {
        match self {
            Unread::Stdout => "lines",
            Unread::Stderr => "err-lines",
        }
    }
}

/// How many lines a flooding step is given: far more than any case reads.
pub(super) const FLOOD_LINES: &str = "10000000";

/// The text of a flood's lines.
pub(super) fn flood() -> String {
    "flood ".repeat(15)
}

/// The bytes waiting in a box's unread stream that say it is about full: std gives a child's pipe a buffer of 64 KiB, and
/// a line of the flood is far shorter than the 4 KiB left out here.
const ABOUT_FULL: u32 = 60 * 1024;

/// The bytes the box wrote to its stream `pipe` that no one has read yet.
fn unread_in(pipe: &impl AsRawHandle) -> u32 {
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

/// What a box said on the stream left unread and on the other one, and what the look made with the first about full
/// found, `None` when the box ended before that.
struct ReadLate {
    left: Vec<u8>,
    other: Vec<u8>,
    looked: Option<bool>,
}

/// Reads `other` as the box `child` writes it and leaves `left` unread until it is about full and `look` has run, or
/// until the box has ended; then reads `left` to its end.
fn read_late(child: &mut Child, mut left: impl Read + AsRawHandle, mut other: impl Read + Send + 'static, look: impl FnOnce() -> bool) -> ReadLate {
    let others = thread::spawn(move || {
        let mut said = Vec::new();
        other.read_to_end(&mut said).expect("the box's other stream is read");
        said
    });
    let deadline = Instant::now() + HANG_GUARD;
    let mut flooded = false;
    while !flooded && child.try_wait().expect("the box can be waited for").is_none() {
        assert!(
            Instant::now() < deadline,
            "the box neither filled its unread stream nor ended within the hang guard"
        );
        thread::sleep(Duration::from_millis(5));
        flooded = unread_in(&left) >= ABOUT_FULL;
    }
    let looked = flooded.then(look);
    let mut said = Vec::new();
    left.read_to_end(&mut said).expect("the box's unread stream is read");
    ReadLate {
        left: said,
        other: others.join().expect("the other stream's reader does not panic"),
        looked,
    }
}

/// Whether the process whose pid is in `pid_file` ended within the hang guard.
fn process_ended(pid_file: &Path) -> bool {
    let pid = fs::read_to_string(pid_file).expect("the flooding process wrote its pid before it flooded");
    // A process already gone has none to open.
    StoppableProcess::open(pid.trim().parse().expect("the pid file holds a pid"))
        .expect("the flooding process is looked for")
        .is_none_or(|process| process.wait(HANG_GUARD).expect("the flooding process can be waited for"))
}

/// The box `call` with its stream `unread` left unread, as a stalled connection leaves it, while a process of its run,
/// which writes its pid to `pid_file`, floods that stream: the box's readers block in their write, holding its output
/// lock. With the stream about full, `hold` runs, and what it gives is held until the flooding process has ended; only
/// then is the stream read and the box waited for. `None` when the box ended before the stream was about full: it ended
/// the process first.
pub(super) fn ended_while_unread<H>(case: &Case, call: BoxCall, (unread, pid_file): (Unread, &Path), hold: impl FnOnce() -> H) -> Option<Outcome> {
    let BoxCall { mut command, request } = call;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the box starts");
    send_request(&mut child.stdin.take().expect("stdin is piped"), &request);
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let look = || {
        let held = hold();
        let ended = process_ended(pid_file);
        drop(held);
        if !ended {
            // Ends the run through its job, so a box that never ends the process leaves nothing running.
            gate_box(case, "stop", &request, None);
        }
        ended
    };
    let (raw_stdout, raw_stderr, ended) = match unread {
        Unread::Stdout => {
            let read = read_late(&mut child, stdout, stderr, look);
            (read.left, read.other, read.looked)
        }
        Unread::Stderr => {
            let read = read_late(&mut child, stderr, stdout, look);
            (read.other, read.left, read.looked)
        }
    };
    let code = child.wait().expect("the box ends once its output is read").code();
    let outcome = read_back(&Outcome {
        code,
        stdout: String::from_utf8_lossy(&raw_stdout).into_owned(),
        stderr: String::from_utf8_lossy(&raw_stderr).into_owned(),
        raw_stdout,
    });
    assert!(
        ended != Some(false),
        "the process due to be ended ran on while the box's output was unread; the box said {}",
        unflooded(&outcome)
    );
    ended.map(|_| outcome)
}

/// The stderr of `outcome` without the flood's lines, for a failure's message.
pub(super) fn unflooded(outcome: &Outcome) -> String {
    let kept: Vec<&str> = outcome.stderr.lines().filter(|line| !line.starts_with("flood ")).collect();
    kept.join("\n")
}

/// What `run` gives the first time it gives something: a run whose process was ended before it filled the unread stream
/// proves nothing, so a fresh one is made, up to the hang guard.
pub(super) fn first_flooded<T>(mut run: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + HANG_GUARD;
    loop {
        if let Some(proof) = run() {
            return proof;
        }
        assert!(Instant::now() < deadline, "no run proved its case until the hang guard");
    }
}
