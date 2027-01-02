//! The client cases and the gate runners they start, with the planted state beside them.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use gate_router::repo_name;
use gate_state::v1::{OutputsFrom, OutputsFromRead, Whole, outputs_from_path, outputs_from_read, write_outputs_from};
use gate_state::{normalize_root, root_hash};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;

use super::repo::{HOST, git_out, write};
use super::runs::{base_key, builder_folder};
use crate::support::{
    ANSWERING, Case, FAKE_SSH, GATE, GATE_VARIABLE, Outcome, PREFLIGHT_SEAMS_VARIABLE, STEPS_VARIABLE, allow_breakaway, beside, copy_tool, events,
    git, git_init, heavy_words, latest_run_of, log_texts, shown, start, write_remote_json,
};

/// What a client case's snapshot leaves out: the gate's state root, LOCALAPPDATA and logs, the builder root and the
/// stand-in's files, and `.tmp/`, which the client writes in. `tool.exe` is sent, so the builder runs it.
pub(crate) const CLIENT_IGNORED: &str = "state/\nappdata/\n*.log\nbuilder/\nssh/\n.tmp/\n";
/// The start of every retry line of a builder that did not answer the ssh banner; its `n of 3` follows it.
pub(super) const RETRY_LINE: &str = "gate: builder did not answer the ssh banner; trying again (";
pub(super) const BUSY_LINE: &str = "gate: remote builder busy; running here";
pub(super) const UNREACHABLE_LINE: &str = "gate: remote builder unreachable; running here";
/// The line of a run call whose connection was lost on a builder that did not restart.
pub(super) const LOST_LINE: &str = "gate: lost the connection to builder";
/// The boot time a case's preflight says the builder booted at.
pub(super) const BOOTED: &str = "2026-10-10T08:00:00.0000000Z";

/// A case folder made a checkout of its own holding fake-tool as `tool.exe`, which its snapshot sends, with a routing
/// file that sends its `*tool*` commands to the builder with no output globs and gives the remote pool two slots. The
/// suite enters a job that allows breakaway first, as the box's command needs.
pub(crate) fn client_case(name: &str) -> Case {
    client_case_of(name, 2)
}

/// [`client_case`] with a remote pool of `slots` slots.
pub(super) fn client_case_of(name: &str, slots: u32) -> Case {
    allow_breakaway();
    let case = Case::new(name);
    git_init(&case);
    copy_tool(&case, "tool.exe");
    write(&case, ".gitignore", CLIENT_IGNORED);
    fs::create_dir_all(case.folder().join("ssh")).expect("the stand-in's folder can be made");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": slots, "repos": { &repo: ["*tool*"] }, "outputs": { &repo: [] } });
    write_remote_json(&case, &routing.to_string());
    case
}

/// The output globs of an outputs case: every file under a `bin` folder.
pub(super) const BIN: [&str; 1] = ["**/bin/**"];

/// A [`client_case`] whose routing file gives its repo the output globs `globs` and sends its `*dotnet*` commands to
/// the builder too, and whose `.gitignore` leaves `bin/` out, as a build's does: what a command builds there comes back
/// as outputs, not as synced-back changes, and stays in the builder's work folder from one run to the next.
pub(super) fn outputs_case(name: &str, globs: &[&str]) -> Case {
    let case = client_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\n"));
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*", "*dotnet*"] }, "outputs": { &repo: globs } });
    write_remote_json(&case, &routing.to_string());
    case
}

/// The outputs pending marker of the case's work-folder key, which its first run's queue line names, in its state root.
pub(super) fn pending_marker(case: &Case) -> PathBuf {
    case.root().join("remote").join(format!("{}.outputs-pending", key_of(&events(case))))
}

/// Plants the record of the case worktree's outputs, brought back whole from `builder` in the worktree's own work folder:
/// a run there on that builder then sends only what changed, while a worktree with no record sends every output that
/// differs.
pub(super) fn plant_outputs_from(case: &Case, builder: &str) {
    let key = base_key(case);
    let record = OutputsFrom {
        id: "0".repeat(32),
        whole: Some(Whole {
            builder: builder.to_owned(),
            folder: key.clone(),
            list: None,
        }),
        mixed: Vec::new(),
    };
    write_outputs_from(&outputs_from_path(&case.root(), &key), &record).expect("the record can be written");
}

/// The record of the case worktree's outputs, `None` when there is none of the format.
pub(super) fn outputs_from(case: &Case) -> Option<OutputsFrom> {
    match outputs_from_read(&outputs_from_path(&case.root(), &base_key(case))) {
        OutputsFromRead::Record(record) => Some(record),
        _ => None,
    }
}

/// The hash cache of the case's work-folder key, which its first run's queue line names, in its state root.
pub(super) fn hashes_file(case: &Case) -> PathBuf {
    case.root().join("remote").join(format!("{}.outputs-hashes", key_of(&events(case))))
}

/// The case's hash cache, read as JSON.
pub(super) fn hashes(case: &Case) -> Value {
    let text = fs::read_to_string(hashes_file(case)).expect("the hash cache was saved");
    serde_json::from_str(&text).expect("the hash cache is JSON")
}

/// Rewrites the case's hash cache so it holds `sha256` for the file `path`, its stamp left as saved.
pub(super) fn plant(case: &Case, path: &str, sha256: &str) {
    let mut cache = hashes(case);
    assert!(cache["files"].get(path).is_some(), "the cache holds {path}: {cache}");
    cache["files"][path]["sha256"] = Value::from(sha256);
    fs::write(hashes_file(case), format!("{cache}\n")).expect("the hash cache can be rewritten");
}

/// An hour, the age a file is given so a run takes it as settled.
pub(super) const HOUR: Duration = Duration::from_hours(1);

/// Sets the last write of the case folder's file `name` to `at`.
pub(super) fn written_at(case: &Case, name: &str, at: SystemTime) {
    fs::File::options()
        .write(true)
        .open(case.folder().join(name))
        .and_then(|file| file.set_modified(at))
        .expect("the file's last write can be set");
}

/// Sets the last write of the case folder's file `name` to `age` before now: a freshly written file is not settled,
/// and a run keeps no hash of it.
pub(super) fn backdate(case: &Case, name: &str, age: Duration) {
    written_at(case, name, SystemTime::now() - age);
}

/// The SHA-256 of `text`, in lower-case hex.
pub(super) fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().fold(String::new(), |mut said, byte| {
        let _ = write!(said, "{byte:02x}");
        said
    })
}

/// Each call the stand-in of the steps file `steps` was given, in order: its verb, then the words before the host,
/// one line a call; none before its first call.
pub(super) fn call_words(steps: &Path) -> Vec<String> {
    fs::read_to_string(beside(steps, ".words")).map_or_else(|_| Vec::new(), |text| text.lines().map(str::to_owned).collect())
}

/// The gate of a routed run logging to `log` through the Rust client: the builder root `builder` in the case folder,
/// each ssh call made through the stand-in of the steps file `steps`, the retry pause 1 ms.
pub(crate) fn client_gate(case: &Case, log: &str, steps: &Path, command: &[&str]) -> Command {
    client_gate_through(case, "local", log, steps, command)
}

/// [`client_gate`] through the local transport of the form `kind`: `local`, or `local-ssh`, which pushes and fetches
/// through the stand-in as git's own ssh, so each of git's calls to the builder is a call of the stand-in too.
pub(super) fn client_gate_through(case: &Case, kind: &str, log: &str, steps: &Path, command: &[&str]) -> Command {
    let tuned = Tuned { kind, ..Tuned::default() };
    client_gate_tuned(case, log, steps, &tuned, command)
}

/// The `--stall` of a client run: a hang guard, so a call no seam watches, such as the preflight, is never cut for a
/// silence a busy machine gives it. The default 120 s is a bound a starved gate and its stand-in can cross before the
/// first call has said anything.
pub(super) const CLIENT_STALL: &str = "600";

/// The git seams of a client run: hang guards on each git call and on its readers once git has exited, so a starved
/// gate is late, never failed.
pub(crate) const GIT_HANG_GUARDS: [&str; 4] = ["--test-git-limit-ms", "3600000", "--test-git-drain-ms", "600000"];

/// The bound of this PC's `dotnet --list-sdks` read, for a case that reads it: a hang guard. Given by the case or its
/// helper, never by [`client_gate_tuned`], since a case about the bound gives its own and the seam is refused given
/// twice.
pub(super) const PC_SDKS_ANSWERING: [&str; 2] = ["--test-dotnet-limit-ms", "3600000"];

/// [`client_gate`] for a case whose tree is a .NET one with no SDK pin, so the run reads this PC's SDK list: with
/// [`PC_SDKS_ANSWERING`].
pub(crate) fn dotnet_gate(case: &Case, log: &str, steps: &Path, command: &[&str]) -> Command {
    let tuned = Tuned {
        extra: &PC_SDKS_ANSWERING,
        ..Tuned::default()
    };
    client_gate_tuned(case, log, steps, &tuned, command)
}

/// What a case changes in the words of a client run: the transport's form, the ceiling, the stall window, and more
/// options before the command.
pub(crate) struct Tuned<'a> {
    pub(crate) kind: &'a str,
    /// The run's `--slot`, `heavy` unless the case is about a light run.
    pub(crate) slot: &'a str,
    pub(crate) timeout: &'a str,
    /// The run's `--stall`, [`CLIENT_STALL`] unless the case is about the window itself.
    pub(crate) stall: &'a str,
    pub(crate) extra: &'a [&'a str],
    /// The stand-in `--test-remote-ssh` names, [`FAKE_SSH`] when none.
    pub(crate) ssh: Option<&'a str>,
    /// The builder's preflight seams, [`ANSWERING`] unless the case is about a probe's bound or the SDKs it lists.
    pub(crate) preflight_seams: &'a str,
    /// The folders part after the transport's form, `alias=folder|alias=folder` giving each builder of a map its own
    /// folder; the case's `builder` folder for every builder when `None`.
    pub(crate) folders: Option<&'a str>,
    /// The run's `--test-remote-retry-pause-ms`, `1` unless the case is about the time a retry pauses.
    pub(crate) pause: &'a str,
}

impl Default for Tuned<'_> {
    fn default() -> Self {
        Tuned {
            kind: "local",
            slot: "heavy",
            timeout: "3600",
            stall: CLIENT_STALL,
            extra: &[],
            ssh: None,
            preflight_seams: ANSWERING,
            folders: None,
            pause: "1",
        }
    }
}

/// [`client_gate`] with the words `tuned` changes.
pub(crate) fn client_gate_tuned(case: &Case, log: &str, steps: &Path, tuned: &Tuned<'_>, command: &[&str]) -> Command {
    let folders = tuned.folders.map_or_else(|| shown(&case.folder().join("builder")), str::to_owned);
    let transport = format!("{}:{folders}", tuned.kind);
    let ssh = tuned.ssh.unwrap_or(FAKE_SSH);
    let mut seams = vec![
        "--test-remote-transport",
        transport.as_str(),
        "--test-remote-ssh",
        ssh,
        "--test-remote-retry-pause-ms",
        tuned.pause,
        "--stall",
        tuned.stall,
    ];
    seams.extend(GIT_HANG_GUARDS);
    seams.extend(tuned.extra);
    let mut words = heavy_words(log, &seams, command);
    assert_eq!(words[3], "--timeout", "the ceiling's value follows it");
    words[2] = tuned.slot;
    words[4] = tuned.timeout;
    let mut gate = case.gate(&words);
    gate.env(STEPS_VARIABLE, steps)
        .env(GATE_VARIABLE, GATE)
        .env(PREFLIGHT_SEAMS_VARIABLE, tuned.preflight_seams)
        .env(crate::support::ROOT_WALK_STOP_VARIABLE, case.folder());
    let box_dotnet = box_dotnet_folder(case);
    if box_dotnet.is_dir() {
        let own = std::env::var_os("PATH").expect("PATH is set");
        let folders = std::iter::once(box_dotnet).chain(std::env::split_paths(&own));
        gate.env("PATH", std::env::join_paths(folders).expect("the folders join into a PATH"));
    }
    gate
}

/// The folder of the stand-in `dotnet` a sent build's run finds on the box, first on the gate's `PATH` when the case has
/// it ([`sent_build_case`]). It is inside the worktree, where this PC's gate never looks for its own dotnet.
pub(super) fn box_dotnet_folder(case: &Case) -> PathBuf {
    case.folder().join("box-dotnet")
}

/// The journal lines of the latest gate `pid` ([`latest_run_of`]).
pub(super) fn own(case: &Case, pid: u32) -> Vec<Value> {
    latest_run_of(case, pid)
}

/// The name of the event that stands while a write to the work volume of the builder root `root` is stuck, as the box
/// derives it: from the root's text alone.
pub(super) fn stuck_event_name(root: &Path) -> String {
    let hash = root_hash(&normalize_root(&shown(root)));
    format!(r"Local\gate-volume-stuck-{hash}")
}

/// The reasons of the `fallback` lines among `events`.
pub(crate) fn fallbacks(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter(|event| event["event"] == "fallback")
        .map(|event| event["reason"].as_str().expect("a fallback names its reason"))
        .collect()
}

/// Asserts the run whose lines are `events` journaled one fallback, whose `missing` is exactly `entry`, that its release
/// line's `fellBackMissing` gives the same for the first attempt, and that no text of the entry names the builder.
pub(super) fn assert_missing(events: &[Value], entry: &Value) {
    let lines = |name: &str| events.iter().filter(|event| event["event"] == name).collect::<Vec<_>>();
    let (fallback, released) = (lines("fallback"), lines("release"));
    assert_eq!((fallback.len(), released.len()), (1, 1), "one fallback and one release: {events:?}");
    let missing = json!([entry]);
    assert_eq!(fallback[0]["missing"], missing, "{:?}", fallback[0]);
    assert_eq!(
        released[0]["fellBackMissing"],
        json!([{ "attempt": 0, "missing": missing }]),
        "{:?}",
        released[0]
    );
    let texts = fallback[0]["missing"][0].as_object().expect("the entry is an object").values();
    for text in texts.map(|text| text.as_str().expect("every value of the entry is a text")) {
        assert!(!text.contains(HOST), "the entry names the builder: {text}");
    }
}

/// The work-folder key the run's queue line names.
pub(crate) fn key_of(events: &[Value]) -> String {
    events[0]["key"].as_str().expect("the queue line has a key").to_owned()
}

/// The builder's bare repository of the case's repo.
pub(super) fn bare_of(case: &Case) -> String {
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    shown(&case.folder().join("builder").join(format!("{repo}.git")))
}

/// The commit `name` names in the case's builder's bare repository, empty when it names none.
pub(super) fn builder_ref(case: &Case, name: &str) -> String {
    git_out(case, &[], &["--git-dir", &bare_of(case), "for-each-ref", "--format=%(objectname)", name])
}

/// The 8 hex digits of the snapshot the run logging to `log` pushed, from its `gate: pushed snapshot <8> in …` line.
pub(super) fn pushed_snapshot(case: &Case, log: &str) -> String {
    let text = log_texts(&case.folder().join(log));
    let line = text
        .lines()
        .find(|line| line.starts_with("gate: pushed snapshot "))
        .expect("the run pushed a snapshot");
    line["gate: pushed snapshot ".len()..].chars().take(8).collect()
}

/// The bare repository of the case's repo that the builder laid out under the case's `builder\<letter>` folder
/// ([`builder_folder`]).
pub(super) fn bare_in(case: &Case, letter: &str) -> String {
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    shown(&builder_folder(case, letter).join(format!("{repo}.git")))
}

/// The commit `name` names in the bare repository of the builder of `letter` ([`bare_in`]), empty when it names none.
pub(super) fn ref_in(case: &Case, letter: &str, name: &str) -> String {
    git_out(
        case,
        &[],
        &["--git-dir", &bare_in(case, letter), "for-each-ref", "--format=%(objectname)", name],
    )
}

/// The `gate-remote-*.patch` files the client left in the case's git folder.
pub(super) fn patch_files(case: &Case) -> Vec<String> {
    fs::read_dir(case.folder().join(".git"))
        .expect("the git folder can be listed")
        .map(|entry| entry.expect("an entry can be read").file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("gate-remote-") && Path::new(name).extension().is_some_and(|kind| kind.to_str() == Some("patch")))
        .collect()
}

/// The case worktree's git status, without the optional locks, so reading it refreshes no index.
pub(super) fn porcelain(case: &Case) -> String {
    git_out(case, &[], &["--no-optional-locks", "status", "--porcelain=v2", "--untracked-files=all"])
}

/// Pushes an empty commit of the case's own, whose parent is the case's commit before it, into the builder's bare
/// repository at `refs/gate-back/<key>`: the stale back commit a client must refuse to apply. Its sha.
pub(super) fn plant_back(case: &Case, key: &str) -> String {
    git(case, &["commit", "--quiet", "--allow-empty", "-m", "stale"]);
    let stale = git_out(case, &[], &["rev-parse", "HEAD"]);
    git_out(case, &[], &["push", "--quiet", &bare_of(case), &format!("{stale}:refs/gate-back/{key}")]);
    stale
}

/// Runs `gate` to its end, with its pid.
pub(super) fn finish_with_pid(gate: Command) -> (u32, Outcome) {
    let running = start(gate);
    let pid = running.id();
    (pid, running.finish())
}
