//! What cases of a run's calls share: held work folders, pairs, builders in turn, drain, and commit stages.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Write as _};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gate_router::{repo_name, work_folder_key};
use serde_json::{Value, json};
use std::fs;

use super::client::{Tuned, client_case, client_gate_tuned, fallbacks, key_of, own};
use super::faults::BOX_SEAMS_VARIABLE;
use super::repo::{HOST, git_out, write};
use crate::support::{
    Case, FAKE_TOOL, GATE, Go, Outcome, Running, assert_in_order, beside, calls, events, git, log_texts, shown, ssh_steps, start, write_remote_json,
};

/// The `argv` of each git process that wrote a trace into the folder `traces`, the `GIT_TRACE2_EVENT` of the gate that
/// started them: one `"event":"start"` record a process.
pub(super) fn git_starts(traces: &Path) -> Vec<String> {
    let mut starts = Vec::new();
    for entry in fs::read_dir(traces).expect("the trace folder can be listed") {
        let text = fs::read_to_string(entry.expect("a trace file can be named").path()).expect("a trace file can be read");
        for line in text.lines() {
            let record: Value = serde_json::from_str(line).expect("a trace record is JSON");
            if record["event"] == "start" {
                starts.push(record["argv"].to_string());
            }
        }
    }
    starts.sort();
    starts
}

/// The release of the case's one run, which ended on the builder: its `phases` say so.
pub(super) fn routed_release(case: &Case) -> Value {
    let released = events(case)
        .into_iter()
        .find(|event| event["event"] == "release")
        .expect("the run is released");
    assert!(released["phases"].is_object(), "a routed release has phases: {released}");
    released
}

/// The request the stand-in of the steps file `steps` was fed by its last call that kept it (`fed-hold`), decoded: its
/// first line, base64 JSON.
pub(super) fn last_request(steps: &Path) -> Value {
    let input = fs::read_to_string(beside(steps, ".input")).expect("the stand-in kept the call's input");
    let word = input.lines().next().expect("the input has a request line");
    let json = STANDARD.decode(word).expect("the request is base64");
    serde_json::from_slice(&json).expect("the request is JSON")
}

/// The cold note of a run whose `--timeout 60` was raised, in a repo with no warm-up.
pub(super) const COLD_NOTE: &str = "gate: remote cold: this worktree's work folder on the builder is new or was cleared; \
             the ceiling is raised from 60 s to 120 s; \
                         a .gate/warmup.toml lets gate warm prewarm the next new worktree";

/// A folder a case made outside its own, removed with all it holds when it drops; a removal that fails is said.
pub(super) struct Removed(pub(super) PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0)
            && self.0.exists()
        {
            let _ = writeln!(io::stderr(), "the folder {} cannot be removed: {error}", self.0.display());
        }
    }
}

/// `count` bytes no compression shrinks, from a fixed linear congruential sequence.
pub(super) fn incompressible(count: usize) -> Vec<u8> {
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    (0..count)
        .map(|_| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            state.to_be_bytes()[0]
        })
        .collect()
}

/// The bytes the run logging to `log` says its push wrote, from its `gate: pushed snapshot <8> in <s> s (<size>)` line
/// in git's own units: 0 for `up to date`.
pub(super) fn pushed_bytes(log: &Path) -> f64 {
    let text = log_texts(log);
    let line = text
        .lines()
        .find(|line| line.starts_with("gate: pushed snapshot "))
        .expect("the run pushed a snapshot");
    let size = line
        .rsplit_once(" (")
        .and_then(|(_, size)| size.strip_suffix(')'))
        .expect("the line ends with its size");
    if size == "up to date" {
        return 0.0;
    }
    let unit_at = size.find(|c: char| !(c.is_ascii_digit() || c == '.')).expect("a unit follows the number");
    let number: f64 = size[..unit_at].parse().expect("the size starts with a number");
    let unit = size[unit_at..].trim();
    let scale = match unit {
        "byte" | "bytes" | "B" => Some(1.0),
        "KiB" => Some(1024.0),
        "MiB" => Some(1024.0 * 1024.0),
        "GiB" => Some(1024.0 * 1024.0 * 1024.0),
        _ => None,
    };
    assert!(scale.is_some(), "an unknown unit {unit:?} in {line:?}");
    number * scale.expect("checked above")
}

/// Writes the routing file that sends the repo `repo`'s `*tool*` and `cmd *` commands to the builder, with `siblings`
/// as its siblings when there are any.
pub(super) fn routed_with_cmd(case: &Case, repo: &str, siblings: &[&str]) {
    let mut routing = json!({ "host": HOST, "slots": 2, "repos": { repo: ["*tool*", "cmd *"] }, "outputs": { repo: [] } });
    if !siblings.is_empty() {
        routing["siblings"] = json!({ repo: siblings });
    }
    write_remote_json(case, &routing.to_string());
}

/// Asserts the run of `steps` ended passing on the builder: its run call made, and no fallback.
pub(super) fn assert_ran_routed(case: &Case, steps: &Path, outcome: &Outcome) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(calls(steps).iter().any(|call| call == "run"), "the builder ran it: {outcome:?}");
    assert_eq!(fallbacks(&events(case)), Vec::<&str>::new(), "no fallback: {outcome:?}");
}

/// The first line of a routed run waiting for its worktree's work folder: the slot wait's line for the key mutex.
pub(super) const KEY_WAITING: &str = "gate: waiting for this worktree's work folder on builder, which another of its runs holds";
/// The whole line a routed run says when a Ctrl+C ends its wait for the work folder of a holder whose claim names the builder.
pub(super) const KEY_INTERRUPTED: &str = "gate: interrupted while waiting for this worktree's work folder on builder";

/// The first line of a routed run waiting for a work folder whose holder no live claim names.
pub(super) const KEY_WAITING_UNCLAIMED: &str = "gate: waiting for this worktree's work folder, which another of its runs holds";
/// The line a light run says once when its wait for the work folder goes past its bound for a holder with no claim.
pub(super) const HOLDER_QUEUED: &str = "gate: waiting past the work folder wait: the run holding it has not started on a builder yet";

/// How many lines of the case's log `log` start with `start`.
pub(super) fn logged_lines(case: &Case, log: &str, start: &str) -> usize {
    log_texts(&case.folder().join(log)).lines().filter(|line| line.starts_with(start)).count()
}

/// The first line of a routed run waiting for a work folder a warm-up holds.
pub(super) const KEY_WAITING_WARM_UP: &str = "gate: waiting for this worktree's work folder on builder, which a warm-up holds";

/// The warm-up lock of the work folder `key` of the case's state root, held as a warm-up holds it, its record saying
/// `warming` on the builder, as once the warm-up has the folder.
pub(super) fn held_warm_up(case: &Case, key: &str) -> fs::File {
    let (lock, record) = (
        gate_state::v1::warm_lock_path(&case.root(), key),
        gate_state::v1::warm_record_path(&case.root(), key),
    );
    fs::create_dir_all(lock.parent().expect("the lock has a folder")).expect("the warm-up folder can be made");
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&lock)
        .expect("the warm-up lock can be held");
    let now = jiff::Timestamp::now();
    let warming = gate_state::v1::WarmRecord {
        host: HOST.to_owned(),
        state: gate_state::v1::WarmState::Warming,
        at: now,
        hash: "0".repeat(64),
        gate: "0.0.0".to_owned(),
        pid: std::process::id(),
        started: now,
        failure: None,
        reason: None,
    };
    gate_state::v1::write_warm_record(&record, &warming).expect("the warm-up record can be written");
    held
}

/// The words of a routed run that waits for a work folder and a remote slot as long as any holder runs.
pub(super) const PATIENT: [&str; 4] = ["--test-key-wait-ms", "600000", "--test-remote-wait-ms", "3600000"];

/// The case worktree's own work-folder key.
pub(super) fn base_key(case: &Case) -> String {
    work_folder_key(&git(case, &["rev-parse", "--show-toplevel"]))
}

/// A routed run of the case logging to `name.log` whose run call holds until the case writes `go`, started and seen at
/// its run call: the run and its steps file.
pub(super) fn held_run(case: &Case, name: &str, go: &Go) -> (Running, PathBuf) {
    let steps = ssh_steps(case, name, &["ok", &format!("hold {}", shown(go.path()))]);
    let tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let run = start(client_gate_tuned(
        case,
        &format!("{name}.log"),
        &steps,
        &tuned,
        &[r".\tool.exe", "out", name],
    ));
    run.wait_until("the held run's run call", || calls(&steps).len() == 2);
    (run, steps)
}

/// The remote slot take the run `pid` journalled: the key of the work folder it ran in.
pub(super) fn taken_key(case: &Case, pid: u32) -> Value {
    let own = own(case, pid);
    let take = own.iter().find(|event| event["event"] == "take").expect("the run took a remote slot");
    take["key"].clone()
}

/// The line of a run that waits for the worktree of `case` while another run holds it.
pub(super) fn worktree_waiting(case: &Case) -> String {
    let folder = case.folder();
    let leaf = folder.file_name().expect("the case folder has a name").to_string_lossy();
    format!("gate: remote waiting for the worktree {leaf}: another run holds it")
}

/// The arrival file of a park of `--test-remote-park` whose file is `go`.
pub(super) fn park_reached(go: &Go) -> PathBuf {
    let mut reached = go.path().as_os_str().to_owned();
    reached.push(".reached");
    PathBuf::from(reached)
}

/// The file a case's command marks each time it runs, relative to the folder it runs in: the case folder here, the work
/// folder on the builder. A path the command names inside the worktree is sent relative, and one outside it keeps the
/// run here, so each place keeps its own count; a `*.log`, so no snapshot sends it and no sync-back brings it.
pub(super) const RAN: &str = "ran.log";

/// How many times the case's command marked [`RAN`] in `folder`: none when it never ran there.
pub(super) fn runs_in(folder: &Path) -> usize {
    match fs::read_to_string(folder.join(RAN)) {
        Err(error) if error.kind() == ErrorKind::NotFound => 0,
        read => read.expect("the ran file can be read").lines().count(),
    }
}

/// How many times the case's command ran here, and how many on the builder in the work folder of the case's first run.
pub(super) fn runs(case: &Case) -> (usize, usize) {
    let work = case.folder().join("builder").join("work").join(key_of(&events(case)));
    (runs_in(&case.folder()), runs_in(&work))
}

/// `gate` with its box giving a held work folder one try, so a run behind [`hold_box_lock`] is refused busy unwaited.
pub(crate) fn trying_the_folder_once(mut gate: Command) -> Command {
    gate.env(BOX_SEAMS_VARIABLE, "--test-box-lock-wait-ms 0");
    gate
}

/// Holds the builder's lock of the work folder `key`, as another run on the builder holds it, until it is dropped.
pub(crate) fn hold_box_lock(case: &Case, key: &str) -> fs::File {
    let lock = case.folder().join("builder").join("work").join(format!("{key}.lock"));
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(&lock)
        .expect("the builder's work folder lock can be held")
}

/// The alias of the `builders` entry a run of [`next_builder_case`] tries before `host`.
pub(super) const FIRST_BUILDER: &str = "builder-a";

/// A [`client_case`] whose routing file lists the one `builders` entry `builder-a`, in file order before `host`, both
/// matching the case's `*tool*` commands: a run that builder turns away may try `host` next.
pub(super) fn next_builder_case(name: &str) -> Case {
    let case = client_case(name);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: [] },
        "builders": [{ "host": FIRST_BUILDER, "os": "windows", "repos": { &repo: ["*tool*"] } }],
    });
    write_remote_json(&case, &routing.to_string());
    // Each builder's folder is a child of the case folder's own `builder` folder, so the box's preflight finds its parent.
    for letter in ["a", "b"] {
        fs::create_dir_all(builder_folder(&case, letter)).expect("a builder's folder can be made");
    }
    case
}

/// The folders part of a map transport: `builder-a` laid out under `builder\a`, `host` under `builder\b`, both in the
/// case folder, which [`CLIENT_IGNORED`]'s `builder/` leaves out of every snapshot.
pub(super) fn map_folders(case: &Case) -> String {
    let folder = |letter: &str| shown(&case.folder().join("builder").join(letter));
    format!("{FIRST_BUILDER}={}|{HOST}={}", folder("a"), folder("b"))
}

/// The folder the run of a [`next_builder_case`] lays `builder-a` (`"a"`) or `host` (`"b"`) out under.
pub(super) fn builder_folder(case: &Case, letter: &str) -> PathBuf {
    case.folder().join("builder").join(letter)
}

/// Asserts a run that `builder-a` turned away for `reason` went on to `host` and ran the command there: the line saying
/// so, no `running here`, the command's own output, one attempt of each builder, and host's folder holding the run.
pub(super) fn assert_handed_on(case: &Case, pid: u32, outcome: &Outcome, steps: &Path, reason: &str) {
    let line = format!("gate: remote {FIRST_BUILDER} {reason}; trying {HOST}");
    assert!(
        outcome.stderr.lines().any(|said| said == line),
        "the line names the next builder: {outcome:?}"
    );
    assert!(!outcome.stderr.contains("running here"), "nothing ran here: {outcome:?}");
    assert!(
        outcome.stdout.contains("ran there"),
        "the command's own output came back from host: {outcome:?}"
    );
    assert_eq!(calls(steps), ["preflight", "preflight", "run"], "builder-a's one call, then host's two");
    let own = own(case, pid);
    let tagged = |event: &str, host: &str| own.iter().filter(|said| said["event"] == event && said["host"] == host).count();
    assert_eq!(tagged("take", FIRST_BUILDER), 1, "{own:#?}");
    assert_eq!(tagged("fallback", FIRST_BUILDER), 1, "{own:#?}");
    assert_eq!(tagged("take", HOST), 1, "{own:#?}");
    assert_eq!(fallbacks(&own), [reason], "{own:#?}");
    let key = key_of(&events(case));
    assert!(
        builder_folder(case, "b").join("work").join(&key).is_dir(),
        "host laid the run out in its own work folder"
    );
}

/// Grants the NULL SID, which has no members and so stands for another account, the right to change `folder` and what
/// it holds: a box whose work root is `folder` refuses it as not locked down.
pub(crate) fn open_to_another_account(folder: &Path) {
    let output = Command::new("icacls")
        .arg(folder)
        .args(["/grant", "*S-1-0-0:(OI)(CI)M", "/q"])
        .stdin(Stdio::null())
        .output()
        .expect("icacls starts");
    assert!(output.status.success(), "icacls grants the NULL SID {}: {output:?}", folder.display());
}

/// The most characters of a pair case's name its case folder keeps: git refuses a `--git-dir` over 220 characters, and
/// on a builder a pair case's repository path holds the case folder's name three times.
pub(super) const PAIR_CASE_NAME: usize = 16;

/// A [`client_case`] whose repo declares one sibling the routing file allows, the folder `make` makes beside the case
/// folder, named after it, and whose routing file gives its repo the output globs `outputs`: the case, its folder name,
/// the sibling's name and its folder. The case folder's name is the first [`PAIR_CASE_NAME`] characters of `name`, and
/// a sibling an earlier run left is removed first.
pub(crate) fn pair_case(name: &str, outputs: &[&str], make: impl FnOnce(&Case, &Path)) -> (Case, String, String, PathBuf) {
    let case = client_case(&name.chars().take(PAIR_CASE_NAME).collect::<String>());
    let leaf = case
        .folder()
        .file_name()
        .expect("the case folder has a name")
        .to_string_lossy()
        .into_owned();
    let (repo, sibling_name) = (repo_name(&leaf), format!("{leaf}-sibling"));
    let sibling = case.folder().parent().expect("the case folder has a parent").join(&sibling_name);
    if sibling.exists() {
        fs::remove_dir_all(&sibling).expect("a sibling left by an earlier run can be removed");
    }
    make(&case, &sibling);
    write(&case, ".gate/siblings.toml", &format!("siblings = [\"{sibling_name}\"]\n"));
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*"] },
        "outputs": { &repo: outputs },
        "siblings": { &repo: [&sibling_name] },
    });
    write_remote_json(&case, &routing.to_string());
    (case, leaf, sibling_name, sibling)
}

/// Makes `sibling` a repository of its own holding `lib.txt`.
pub(crate) fn sibling_repository(case: &Case, sibling: &Path) {
    fs::create_dir_all(sibling).expect("the sibling can be made");
    git_out(case, &[], &["-C", &shown(sibling), "init", "--quiet"]);
    fs::write(sibling.join("lib.txt"), "lib\n").expect("the sibling's file can be written");
}

/// The log cap a log cap case lowers the client's to, in bytes, and the line its log then gets, once a call's output
/// passes it.
pub(super) const LOG_CAP: &str = "65536";
pub(super) const LOG_CUT: &str = "gate: the builder's output passed 64 KiB; the rest is not logged";

/// How many times `log` says a call's output passed the cap.
pub(super) fn cuts(log: &str) -> usize {
    log.lines().filter(|line| *line == LOG_CUT).count()
}

/// The index of the line `want` in `log`, when it holds it.
pub(super) fn line_at(log: &str, want: &str) -> Option<usize> {
    log.lines().position(|line| line == want)
}

/// The drain poll of the drain cases, short so a wait of a few polls ends soon.
pub(super) const DRAIN_POLL: [&str; 2] = ["--test-drain-poll-ms", "50"];
/// The start of the line a routed run says once as it starts to wait behind the builder drain.
pub(super) const DRAIN_WAITING: &str = "gate: waiting behind the builder drain (raised ";
/// The line a routed run says once the builder admits it under a barrier that still stood.
pub(super) const DRAIN_LIFTED: &str = "gate: the builder drain lifted; starting the routed run";

/// The steps a drain case's stand-in answers its polls with: more than any wait of the case polls.
pub(super) static POLLS: [&str; 2000] = ["ok"; 2000];

/// `gate box drain` of `action` on the case's builder root, from the clock, to its end, which passes.
pub(crate) fn builder_drain(case: &Case, action: &str) {
    let root = case.folder().join("builder");
    fs::create_dir_all(&root).expect("the builder root can be made");
    let request = STANDARD.encode(json!({ "Root": shown(&root), "Action": action }).to_string());
    let stop = shown(&case.folder());
    // The box under test reads no command line of the elevated gates around it, which the drain would count.
    let mut child = Command::new(GATE)
        .args([
            "box",
            "--test-box-root-walk-stop",
            &stop,
            "--test-box-drain-readable-only",
            "true",
            "drain",
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the box's drain can be started");
    let mut stdin = child.stdin.take().expect("the drain's stdin is piped");
    writeln!(stdin, "{request}").expect("the drain's request can be written");
    drop(stdin);
    let output = child.wait_with_output().expect("the box's drain ends");
    assert!(output.status.success(), "drain {action}: {output:?}");
}

/// The gate of a routed run logging to `log` through the steps file `steps`, polling the drain every [`DRAIN_POLL`].
pub(super) fn drain_gate(case: &Case, log: &str, steps: &Path) -> Command {
    let tuned = Tuned {
        extra: &DRAIN_POLL,
        ..Tuned::default()
    };
    client_gate_tuned(case, log, steps, &tuned, &[r".\tool.exe", "out", "ran there"])
}

/// The names in the builder root's drain folder `name`, sorted; none when it is missing.
pub(crate) fn drain_entries(case: &Case, name: &str) -> Vec<String> {
    let folder = case.folder().join("builder").join("drain").join(name);
    let mut names: Vec<String> = fs::read_dir(folder).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .map(|entry| entry.expect("a drain entry can be read").file_name().to_string_lossy().into_owned())
                .collect()
        },
    );
    names.sort();
    names
}

/// Asserts the run that ended `outcome` waited behind the drain once, was admitted after the lift and ran its command
/// on the builder, its calls through `steps` ending in a run call after the preflight of its admitted attempt, with no
/// fallback.
pub(super) fn assert_waited_then_ran(case: &Case, outcome: &Outcome, steps: &Path) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    let waiting = outcome.stderr.lines().filter(|line| line.starts_with(DRAIN_WAITING)).count();
    assert_eq!(waiting, 1, "the waiting line is said once: {outcome:?}");
    assert_in_order(&outcome.stderr, &[DRAIN_WAITING, DRAIN_LIFTED]);
    let called = calls(steps);
    assert_eq!(called.last().map(String::as_str), Some("run"), "{called:?}");
    // The admitted attempt starts from its preflight, and only its sends come between that and its run call.
    let admitted = called.iter().rposition(|verb| verb == "preflight").map_or(called.len(), |at| at + 1);
    assert!(
        admitted < called.len() && called[admitted..].iter().all(|verb| ["inputs", "lfs", "run"].contains(&verb.as_str())),
        "the admitted attempt starts from its preflight: {called:?}"
    );
    assert_eq!(fallbacks(&events(case)), Vec::<&str>::new());
}

/// prek 0.5's pre-commit shim, which the commit stage's judge takes for prek's own hook.
pub(crate) const PREK_SHIM: &str = "#!/bin/sh\n# File generated by prek: https://github.com/j178/prek\n# ID: 182c10f181da4464a3eec51b83331688\n\
                         HERE=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
                         exec prek hook-impl --hook-dir \"$HERE\" --script-version 4 --hook-type=pre-commit -- \"$@\"\n";
/// The words of a stage case's commit: a plain `git commit` the stage's judge accepts.
pub(crate) const STAGE_COMMIT: [&str; 6] = ["git", "commit", "--quiet", "--no-gpg-sign", "-m", "staged"];

/// The folder of a stage case's `prek.exe`, a fake-tool copy, out of the snapshot: the box finds it on the `PATH` it
/// is given for `prek run`, and the commit's own hook shim finds it there for `prek hook-impl`.
pub(super) fn prek_bin(case: &Case) -> PathBuf {
    case.folder().join("ssh").join("prek-bin")
}

/// A [`client_case`] whose `remote.json` consents its commits, whose HEAD holds `a.txt` as `a` and whose index stages
/// it as `b`, with prek's shim as its pre-commit hook and a fake `prek` whose `prek run --hook-stage` runs `hook_steps`
/// in the box's work folder.
pub(crate) fn stage_case(name: &str, hook_steps: &[&str]) -> Case {
    let case = client_case(name);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*"] }, "outputs": { &repo: [] }, "commits": [&repo] });
    write_remote_json(&case, &routing.to_string());
    write(&case, "a.txt", "a\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "base"]);
    write(&case, "a.txt", "b\n");
    git(&case, &["add", "a.txt"]);
    let bin = prek_bin(&case);
    fs::create_dir_all(&bin).expect("the prek folder can be made");
    fs::copy(FAKE_TOOL, bin.join("prek.exe")).expect("fake-tool can be copied as prek.exe");
    fs::write(bin.join("hook-steps.txt"), hook_steps.join("\n")).expect("the hook steps can be written");
    let hooks = case.folder().join(".git").join("hooks");
    fs::create_dir_all(&hooks).expect("the hooks folder can be made");
    fs::write(hooks.join("pre-commit"), PREK_SHIM).expect("the hook shim can be written");
    case
}

/// The gate of a stage case's commit through the stand-in of `steps`, with the prek folder first on its `PATH` and a
/// committer of the suite's own for the commit itself.
pub(crate) fn stage_gate(case: &Case, steps: &Path) -> Command {
    stage_gate_tuned(case, steps, &Tuned::default())
}

/// [`stage_gate`] with the words `tuned` changes.
pub(super) fn stage_gate_tuned(case: &Case, steps: &Path, tuned: &Tuned<'_>) -> Command {
    stage_gate_words(case, steps, tuned, &STAGE_COMMIT)
}

/// [`stage_gate_tuned`] running the commit `words`.
pub(super) fn stage_gate_words(case: &Case, steps: &Path, tuned: &Tuned<'_>, words: &[&str]) -> Command {
    with_prek(case, client_gate_tuned(case, "out.log", steps, tuned, words))
}

/// `gate` with the case's prek folder first on its `PATH` and a committer of the suite's own.
pub(super) fn with_prek(case: &Case, mut gate: Command) -> Command {
    let path = gate
        .get_envs()
        .find(|(name, _)| *name == "PATH")
        .and_then(|(_, value)| value.map(OsString::from))
        .expect("the case's gate is given a PATH");
    let joined = std::env::join_paths(std::iter::once(prek_bin(case)).chain(std::env::split_paths(&path))).expect("the PATH joins");
    gate.env("PATH", joined);
    for name in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
        gate.env(name, "gate suite");
    }
    for name in ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
        gate.env(name, "suite@example.invalid");
    }
    gate
}

/// Whether the commit's own hooks ran here: the shim's `prek hook-impl` marks the prek folder's file.
pub(super) fn local_hooks_ran(case: &Case) -> bool {
    prek_bin(case).join("local-hooks.ran").exists()
}
