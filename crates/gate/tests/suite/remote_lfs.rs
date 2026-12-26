//! A routed run's Git LFS content, sent by the client through the stand-in for ssh to the real `gate box lfs` and
//! checked out by the real `gate box run`: the diff and the put before the run call, a store that holds the objects
//! sent no more, and each way the step refuses the route `lfs` and runs the command here.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use gate_router::repo_name;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::remote_client::{HOST, Tuned, client_case, client_gate, client_gate_tuned, fallbacks, pair_case, sibling_repository, write};
use crate::routing::assert_refused;
use crate::support::{Case, Outcome, assert_in_order, beside, calls, events, finish, free_channel_port, git, log_texts, shown, ssh_steps};

/// The content of the case's LFS file, `a.bin`, which its snapshot holds as a pointer.
const CONTENT: &str = "the LFS file's content, never pointer text\n";
/// The command that prints the LFS file: on the builder, or here once the route is refused.
const PRINT: [&str; 4] = ["cmd", "/c", "type", "a.bin"];
/// The console line of a run the LFS step kept here.
const FELL_BACK: &str = "gate: remote builder lfs; running here";
/// The log line of a run whose object the builder's store held already.
const PRESENT: &str = "gate: lfs: 1 object(s) present";
/// The variable whose words the stand-in gives the box's `run` and `lfs` before their verb.
const BOX_SEAMS_VARIABLE: &str = "GATE_FAKE_SSH_BOX_SEAMS";
/// The status Windows reports for a process Ctrl+C ended, `STATUS_CONTROL_C_EXIT`, as a signed exit code.
const CONTROL_C_EXIT: i32 = 0xC000_013A_u32.cast_signed();

/// The console line of a put that sent the one object.
fn sent_line() -> Regex {
    Regex::new(r"gate: lfs: 1 object\(s\), \d+\.\d MB in \d+\.\d s").expect("the pattern is valid")
}

/// The case folder's name.
fn leaf(case: &Case) -> String {
    case.folder()
        .file_name()
        .expect("the case folder has a name")
        .to_string_lossy()
        .into_owned()
}

/// Writes the routing file that sends the case's `*tool*` and `cmd *` commands to the builder.
fn routed(case: &Case) {
    let repo = repo_name(&leaf(case));
    let routing = json!({
        "host": "builder",
        "slots": 2,
        "repos": { &repo: ["*tool*", "cmd *"] },
        "outputs": { &repo: [] },
    });
    crate::support::write_remote_json(case, &routing.to_string());
}

/// Writes the routing file of [`routed`] with two builders: the case's `cmd *` commands go first to `mac-1`, a macOS
/// builder, then to the `builder`, which also runs its `*tool*` commands.
fn two_builder_routed(case: &Case) {
    let repo = repo_name(&leaf(case));
    let routing = json!({
        "host": "builder",
        "slots": 2,
        "repos": { &repo: ["*tool*", "cmd *"] },
        "outputs": { &repo: [] },
        "builders": [{ "host": "mac-1", "os": "macos", "root": "/m", "slots": 2, "repos": { &repo: ["cmd *"] } }],
    });
    crate::support::write_remote_json(case, &routing.to_string());
}

/// Sets the last write of the LFS file at `path` an hour back, before git adds it: git compares by content a file no
/// older than the index, so the gate's own `git add -A` would clean the file and put an object a case removed back.
fn settled_lfs_file(path: &Path) {
    let hour = Duration::from_hours(1);
    fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(SystemTime::now() - hour))
        .expect("the LFS file's last write can be set");
}

/// Has git-lfs keep the case's `*.bin` files, its filter set in the repository alone, and commits `a.bin` holding
/// [`CONTENT`], so the repository's LFS store holds its object.
fn with_lfs_file(case: &Case) {
    git(case, &["lfs", "install", "--local", "--skip-repo"]);
    write(case, ".gitattributes", "*.bin filter=lfs diff=lfs merge=lfs -text\n");
    write(case, "a.bin", CONTENT);
    settled_lfs_file(&case.folder().join("a.bin"));
    git(case, &["add", "-A"]);
    git(case, &["commit", "--quiet", "-m", "lfs"]);
}

/// A client case whose repo keeps `a.bin` in Git LFS.
fn lfs_case(name: &str) -> Case {
    let case = client_case(name);
    with_lfs_file(&case);
    routed(&case);
    case
}

/// How long after the LFS file `file` in `repo` its index was last written; zero when the index is older.
fn index_after(repo: &Path, file: &str) -> Duration {
    let at = |path: PathBuf| {
        fs::metadata(path)
            .expect("the file has a last write")
            .modified()
            .expect("a last write can be read")
    };
    let index = at(repo.join(".git").join("index"));
    index.duration_since(at(repo.join(file))).unwrap_or_default()
}

/// Both of a pair's repositories keep their LFS files older than their index: git compares by content a file no older
/// than the index when it adds again, so these files must stay settled for a case's removed object to stay removed.
#[test]
fn the_cases_lfs_files_are_older_than_their_index() {
    let (case, _, _, sibling) = pair_case("client-lfs-settled", &[], sibling_with_lfs_file);
    with_lfs_file(&case);
    let main = index_after(&case.folder(), "a.bin");
    let beside = index_after(&sibling, "b.bin");
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert!(main >= Duration::from_secs(60), "the case's index was written {main:?} after a.bin");
    assert!(
        beside >= Duration::from_secs(60),
        "the sibling's index was written {beside:?} after b.bin"
    );
}

/// The lower-case hex SHA-256 of `bytes`.
fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// The path of the case's own LFS store's object of [`CONTENT`].
fn pc_object(case: &Case) -> PathBuf {
    let oid = sha256(CONTENT.as_bytes());
    case.folder()
        .join(".git")
        .join("lfs")
        .join("objects")
        .join(&oid[..2])
        .join(&oid[2..4])
        .join(&oid)
}

/// The text of the case's log `log`.
fn log_of(case: &Case, log: &str) -> String {
    log_texts(&case.folder().join(log))
}

/// Whether `text` holds `line` as a line of its own.
fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|said| said == line)
}

/// The log line saying why the LFS content was not sent, of the run logging to `log`.
fn not_sent(case: &Case, log: &str) -> String {
    let said = log_of(case, log);
    said.lines()
        .find(|line| line.starts_with("gate: remote lfs not sent: "))
        .map_or_else(|| format!("no line says why: {said}"), str::to_owned)
}

/// Asserts the run logging to `log` fell back `lfs`, its log line holding `why`, and ran its command here.
fn assert_fell_back(case: &Case, outcome: &Outcome, log: &str, why: &str) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains(FELL_BACK), "{outcome:?}");
    let line = not_sent(case, log);
    assert!(line.contains(why), "{line}");
    assert_eq!(fallbacks(&events(case)), ["lfs"]);
}

/// The request the stand-in of `steps` kept of a `fed-hold` call, decoded.
fn kept_request(steps: &Path) -> Value {
    let input = fs::read_to_string(format!("{}.input", steps.display())).expect("the stand-in kept the call's input");
    let word = input.lines().next().expect("the input has a request line");
    serde_json::from_slice(&STANDARD.decode(word).expect("the request is base64")).expect("the request is JSON")
}

/// The steps of a run of `count` calls whose last, the run call, the stand-in keeps the input of, its go file made
/// first.
fn run_kept(case: &Case, count: usize) -> PathBuf {
    kept_steps(case, count, count - 1)
}

/// The request the stand-in of the steps file `steps` kept of a put, whose input carries the archive after its request
/// line and the manifest: its first line, read as bytes and decoded.
fn kept_put_request(steps: &Path) -> Value {
    let input = fs::read(format!("{}.input", steps.display())).expect("the stand-in kept the call's input");
    let word = input.split(|byte| *byte == b'\n').next().expect("the input has a request line");
    serde_json::from_slice(&STANDARD.decode(word.trim_ascii()).expect("the request is base64")).expect("the request is JSON")
}

/// The steps of a run of `count` calls whose call at `kept`, counted from 0, the stand-in keeps the input of, its go
/// file made first.
fn kept_steps(case: &Case, count: usize, kept: usize) -> PathBuf {
    let go = case.folder().join("ssh").join("go");
    fs::write(&go, "").expect("the go file can be made");
    let held = format!("fed-hold {}", shown(&go));
    let mut steps = vec!["ok"; count];
    steps[kept] = held.as_str();
    ssh_steps(case, "ssh", &steps)
}

#[test]
fn a_routed_run_brings_its_lfs_content_to_the_command() {
    let case = lfs_case("client-lfs-sent");
    let steps = run_kept(&case, 4);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "lfs", "lfs", "run"], "the diff, then the put");
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the object's bytes: {outcome:?}");
    assert!(!outcome.stdout.contains("git-lfs.github.com"), "no pointer text: {outcome:?}");
    assert!(sent_line().is_match(&outcome.stderr), "{outcome:?}");
    let digest = sha256(format!("{} {}", sha256(CONTENT.as_bytes()), CONTENT.len()).as_bytes());
    assert_eq!(kept_request(&steps)["LfsDigest"], json!(digest));
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// An LFS run whose first pick is a macOS builder is not refused before its preflight: the Mac gets the first call.
/// The suite's stand-in box reads Windows paths only, so it refuses the Mac's preflight `version` and the next builder
/// runs the LFS run.
#[test]
fn an_lfs_run_whose_first_pick_is_the_macos_builder_sends_its_preflight_there() {
    let case = client_case("client-lfs-macos-first");
    with_lfs_file(&case);
    two_builder_routed(&case);
    let steps = run_kept(&case, 5);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "preflight", "lfs", "lfs", "run"],
        "the Mac's preflight first, then the builder's diff, put and run"
    );
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the object's bytes: {outcome:?}");
    let said = fs::read_to_string(beside(&steps, ".lines")).expect("the stand-in's calls can be read");
    let hosts: Vec<&str> = said.lines().filter_map(|line| line.split_once(' ').map(|(host, _)| host)).collect();
    assert_eq!(hosts, ["mac-1", "builder", "builder", "builder", "builder"], "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["version"]);
    let digest = sha256(format!("{} {}", sha256(CONTENT.as_bytes()), CONTENT.len()).as_bytes());
    assert_eq!(kept_request(&steps)["LfsDigest"], json!(digest));
    assert!(!outcome.stderr.contains("toolchain mismatch"), "{outcome:?}");
    assert!(!outcome.stderr.contains("parity"), "{outcome:?}");
}

/// A put of the LFS objects says it as it starts, once, before the end line that counts them.
#[test]
fn a_routed_run_that_sends_lfs_objects_says_the_put_as_it_starts() {
    let case = lfs_case("client-lfs-says-the-put");
    let steps = run_kept(&case, 4);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let said = &outcome.stderr;
    let start = format!("gate: sending lfs objects to {HOST}: 1 object(s)");
    assert_eq!(said.lines().filter(|line| *line == start).count(), 1, "once: {outcome:?}");
    let end = said
        .lines()
        .find(|line| line.starts_with("gate: lfs: 1 object(s), "))
        .expect("the put said its end");
    assert_in_order(said, &[&start, end]);
}

#[test]
fn a_second_run_sends_no_object_again() {
    let case = lfs_case("client-lfs-present");
    let first = ssh_steps(&case, "first", &["ok"; 4]);
    let sent = finish(client_gate(&case, "first.log", &first, &PRINT));
    assert_eq!(sent.code, Some(0), "{sent:?}");
    let second = ssh_steps(&case, "second", &["ok"; 3]);

    let outcome = finish(client_gate(&case, "second.log", &second, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&second), ["preflight", "lfs", "run"], "the diff alone, no put");
    assert!(has_line(&log_of(&case, "second.log"), PRESENT), "{outcome:?}");
    assert!(!outcome.stderr.contains(PRESENT), "the line is the log's alone: {outcome:?}");
    assert!(!sent_line().is_match(&outcome.stderr), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: sending lfs"),
        "nothing to put, no start line: {outcome:?}"
    );
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "{outcome:?}");
}

#[test]
fn an_object_the_pc_lacks_falls_back_lfs_naming_git_lfs_fetch() {
    let case = lfs_case("client-lfs-pc-lacks");
    fs::remove_file(pc_object(&case)).expect("the object can be removed");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert!(!pc_object(&case).exists(), "the gate's snapshot put the object back");
    assert_eq!(calls(&steps), ["preflight", "lfs"], "the diff alone");
    assert_fell_back(&case, &outcome, "out.log", "is missing; run `git lfs fetch` and route again");
    assert!(not_sent(&case, "out.log").contains("a.bin"), "the line names the path");
}

/// An object this PC lacks is this PC's failure, which every builder would meet, so the run comes here at once.
#[test]
fn an_object_the_pc_lacks_is_not_tried_on_the_next_builder() {
    let case = client_case("client-lfs-pc-lacks-two");
    with_lfs_file(&case);
    let repo = repo_name(&leaf(&case));
    let routing = json!({
        "host": "builder",
        "slots": 2,
        "repos": { &repo: ["cmd *"] },
        "outputs": { &repo: [] },
        "builders": [{ "host": "builder-a", "os": "windows", "slots": 2, "repos": { &repo: ["cmd *"] } }],
    });
    crate::support::write_remote_json(&case, &routing.to_string());
    fs::remove_file(pc_object(&case)).expect("the object can be removed");
    let steps = ssh_steps(&case, "ssh", &["ok"; 8]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "lfs"], "the first builder's calls alone: {outcome:?}");
    assert!(has_line(&outcome.stderr, "gate: remote builder-a lfs; running here"), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["lfs"]);
}

#[test]
fn an_object_whose_bytes_differ_from_its_pointer_falls_back_lfs() {
    let case = lfs_case("client-lfs-pc-differs");
    let lies = "x".repeat(CONTENT.len());
    fs::write(pc_object(&case), &lies).expect("the object can be rewritten at its size");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(calls(&steps), ["preflight", "lfs"], "the diff alone");
    assert_fell_back(&case, &outcome, "out.log", &sha256(lies.as_bytes()));
    assert!(not_sent(&case, "out.log").contains("git lfs fetch"), "the line says to fetch it");
}

#[test]
fn a_set_past_the_lfs_budget_falls_back_lfs() {
    let case = lfs_case("client-lfs-budget");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let tuned = Tuned {
        extra: &["--test-remote-lfs-budget-bytes", "1"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &PRINT));

    assert_eq!(calls(&steps), ["preflight", "lfs"], "the diff alone");
    let why = format!(
        "the LFS objects the builder needs hold {} bytes, more than one put carries (1 bytes)",
        CONTENT.len()
    );
    assert_fell_back(&case, &outcome, "out.log", &why);
}

#[test]
fn a_put_the_box_refuses_falls_back_lfs() {
    let case = lfs_case("client-lfs-put-refused");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let mut gate = client_gate(&case, "out.log", &steps, &PRINT);
    gate.env(BOX_SEAMS_VARIABLE, "--test-lfs-budget-bytes 4");

    let outcome = finish(gate);

    assert_eq!(calls(&steps), ["preflight", "lfs", "lfs"], "no run call");
    assert_fell_back(&case, &outcome, "out.log", "gate: remote lfs not sent: remote lfs put failed: ");
    let line = not_sent(&case, "out.log");
    assert_eq!(line.matches("gate:").count(), 1, "the box's line is kept without its own prefix: {line}");
}

/// A builder whose run scratch folders another account made refuses the run call `lfs`: the box says it cannot make the
/// run's LFS scratch folder, and the PC logs that as why it runs the command here, not a store that lacks content.
#[test]
fn a_scratch_folder_the_builder_cannot_make_falls_back_lfs_naming_it() {
    let case = lfs_case("client-lfs-no-scratch");
    // Made here, so each has this process's security, not the box's: another account's, as the box sees it.
    for stages in ["lfs-run", "lfs-run-medium"] {
        fs::create_dir_all(case.folder().join("builder").join(stages)).expect("the planted folder can be made");
    }
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(calls(&steps), ["preflight", "lfs", "lfs", "run"], "the run call is refused");
    assert_fell_back(&case, &outcome, "out.log", "the builder could not make the run's LFS scratch folder");
    let log = log_of(&case, "out.log");
    assert!(
        log.lines()
            .any(|line| line.starts_with("gate: remote cannot make the run's LFS scratch folder: ")
                && line.contains("its owner, DACL or label is not the box's; remove it")),
        "the box's line: {log}"
    );
}

/// The content of a pair's sibling's LFS file, `b.bin`, which its snapshot holds as a pointer.
const SIBLING_CONTENT: &str = "the sibling's LFS file's content, never pointer text\n";

/// Makes `sibling` a repository of its own, beside `lib.txt`, whose `*.bin` files git-lfs keeps, its filter set in the
/// repository alone, and commits `b.bin` holding [`SIBLING_CONTENT`], so the sibling's LFS store holds its object.
fn sibling_with_lfs_file(case: &Case, sibling: &Path) {
    sibling_repository(case, sibling);
    let at = shown(sibling);
    git(case, &["-C", &at, "lfs", "install", "--local", "--skip-repo"]);
    fs::write(sibling.join(".gitattributes"), "*.bin filter=lfs diff=lfs merge=lfs -text\n").expect("the sibling's attributes can be written");
    fs::write(sibling.join("b.bin"), SIBLING_CONTENT).expect("the sibling's LFS file can be written");
    settled_lfs_file(&sibling.join("b.bin"));
    git(case, &["-C", &at, "add", "-A"]);
    git(case, &["-C", &at, "commit", "--quiet", "-m", "lfs"]);
}

/// Has the pair case's routing file send its `cmd *` commands to the builder too, beside the sibling `sibling_name`.
fn pair_routed(case: &Case, sibling_name: &str) {
    let repo = repo_name(&leaf(case));
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*", "cmd *"] },
        "outputs": { &repo: [] },
        "siblings": { &repo: [sibling_name] },
    });
    crate::support::write_remote_json(case, &routing.to_string());
}

/// The path of the object of `content` in the LFS store of the git folder `git_folder`, a worktree's `.git` or a bare.
fn object_in(git_folder: &Path, content: &str) -> PathBuf {
    let oid = sha256(content.as_bytes());
    git_folder.join("lfs").join("objects").join(&oid[..2]).join(&oid[2..4]).join(&oid)
}

/// The `LfsDigest` of a snapshot whose one pointer names `content`.
fn digest_of(content: &str) -> String {
    sha256(format!("{} {}", sha256(content.as_bytes()), content.len()).as_bytes())
}

/// The command that prints the main repo's `a.bin` and then the sibling `sibling_name`'s `b.bin`.
fn print_both(sibling_name: &str) -> [String; 5] {
    ["cmd", "/c", "type", "a.bin", &format!(r"..\{sibling_name}\b.bin")].map(str::to_owned)
}

/// A pair both of whose repos hold pointers sends each repo's content to its own store, the main repo's first: a diff
/// and a put each, the sibling's carrying `LfsRepo`; the run call carries both digests, and the command reads both.
#[test]
fn a_pair_whose_repos_both_hold_pointers_sends_each_repo_s_content() {
    let (case, _, name, sibling) = pair_case("client-lfs-pair", &[], sibling_with_lfs_file);
    with_lfs_file(&case);
    pair_routed(&case, &name);
    let steps = run_kept(&case, 6);
    let words = print_both(&name);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();

    let outcome = finish(client_gate(&case, "out.log", &steps, &words));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "lfs", "lfs", "lfs", "lfs", "run"],
        "the main's diff and put, then the sibling's"
    );
    let request = kept_request(&steps);
    assert_eq!(request["LfsDigest"], json!(digest_of(CONTENT)), "{request}");
    assert_eq!(request["SiblingLfsDigests"], json!({ &name: digest_of(SIBLING_CONTENT) }), "{request}");
    let builder = case.folder().join("builder");
    assert!(
        object_in(&builder.join(format!("{}.git", repo_name(&leaf(&case)))), CONTENT).is_file(),
        "the main's store holds its object"
    );
    assert!(
        object_in(&builder.join(format!("{}.git", repo_name(&name))), SIBLING_CONTENT).is_file(),
        "the sibling's store holds its object"
    );
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the main's object's bytes: {outcome:?}");
    assert!(
        outcome.stdout.contains(SIBLING_CONTENT.trim_end()),
        "the sibling's object's bytes: {outcome:?}"
    );
    assert!(!outcome.stdout.contains("git-lfs.github.com"), "no pointer text: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// A pair whose sibling alone holds pointers sends the sibling's content alone: the run call carries no `LfsDigest` and
/// the sibling's entry of `SiblingLfsDigests`.
#[test]
fn a_pair_whose_sibling_alone_holds_pointers_sends_only_the_sibling_s_content() {
    let (case, _, name, sibling) = pair_case("client-lfs-pair-sibling-alone", &[], sibling_with_lfs_file);
    pair_routed(&case, &name);
    let steps = run_kept(&case, 4);
    let file = format!(r"..\{name}\b.bin");

    let outcome = finish(client_gate(&case, "out.log", &steps, &["cmd", "/c", "type", &file]));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "lfs", "lfs", "run"], "the sibling's diff, then its put");
    let request = kept_request(&steps);
    assert!(request.get("LfsDigest").is_none(), "the main holds no pointer: {request}");
    assert_eq!(request["SiblingLfsDigests"], json!({ &name: digest_of(SIBLING_CONTENT) }), "{request}");
    assert!(
        outcome.stdout.contains(SIBLING_CONTENT.trim_end()),
        "the sibling's object's bytes: {outcome:?}"
    );
    assert!(!outcome.stdout.contains("git-lfs.github.com"), "no pointer text: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// The steps file `name` of a run of `count` calls whose call at `kept`, counted from 0, the stand-in keeps the input
/// of, its go file `{name}-go` made first; a second run of the case names its own.
fn kept_steps_named(case: &Case, name: &str, count: usize, kept: usize) -> PathBuf {
    let go = case.folder().join("ssh").join(format!("{name}-go"));
    fs::create_dir_all(case.folder().join("ssh")).expect("the stand-in's folder can be made");
    fs::write(&go, "").expect("the go file can be made");
    let held = format!("fed-hold {}", shown(&go));
    let mut steps = vec!["ok"; count];
    steps[kept] = held.as_str();
    ssh_steps(case, name, &steps)
}

/// A pair whose main repo alone holds pointers sends the main's content as a run of one repo does: its calls carry no
/// `LfsRepo`, and the run call carries `LfsDigest` and no `SiblingLfsDigests`.
#[test]
fn a_pair_whose_main_alone_holds_pointers_sends_no_lfs_repo() {
    let (case, _, name, sibling) = pair_case("client-lfs-pair-main-alone", &[], sibling_repository);
    with_lfs_file(&case);
    pair_routed(&case, &name);
    let first = kept_steps_named(&case, "first", 4, 2);
    let sent = finish(client_gate(&case, "first.log", &first, &PRINT));
    let put = kept_put_request(&first);
    let second = kept_steps_named(&case, "second", 3, 2);

    let outcome = finish(client_gate(&case, "second.log", &second, &PRINT));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(sent.code, Some(0), "{sent:?}");
    assert_eq!(calls(&first), ["preflight", "lfs", "lfs", "run"], "the main's diff and put");
    assert_eq!(put["Step"], json!("put"), "{put}");
    assert!(put.get("LfsRepo").is_none(), "the main's put names no repo: {put}");
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&second), ["preflight", "lfs", "run"], "the main's diff alone");
    let request = kept_request(&second);
    assert_eq!(request["LfsDigest"], json!(digest_of(CONTENT)), "{request}");
    assert!(request.get("SiblingLfsDigests").is_none(), "no sibling holds pointers: {request}");
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the object's bytes: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// A pair whose sibling holds pointers and a non-empty `info/attributes` falls back `lfs` before any call, as a run of
/// one such repo does, the line naming the sibling.
#[test]
fn a_pair_whose_sibling_has_info_attributes_falls_back_lfs_naming_it() {
    let (case, _, name, sibling) = pair_case("client-lfs-pair-sibling-info", &[], sibling_with_lfs_file);
    pair_routed(&case, &name);
    let info = sibling.join(".git").join("info");
    fs::create_dir_all(&info).expect("the sibling's info folder can be made");
    fs::write(info.join("attributes"), "*.bin filter=lfs diff=lfs merge=lfs -text\n").expect("info/attributes can be written");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let file = format!(r"..\{name}\b.bin");

    let outcome = finish(client_gate(&case, "out.log", &steps, &["cmd", "/c", "type", &file]));
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(calls(&steps), Vec::<String>::new(), "no call reached the builder");
    assert!(outcome.stdout.contains(SIBLING_CONTENT.trim_end()), "the command ran here: {outcome:?}");
    assert_fell_back(&case, &outcome, "out.log", &format!("gate: remote lfs not sent: {name}: "));
    assert!(
        not_sent(&case, "out.log").ends_with(r"\info\attributes sets attributes the builder cannot see"),
        "{}",
        not_sent(&case, "out.log")
    );
}

/// A pair whose sibling's object the PC lacks falls back `lfs` once the main's content is sent, the line naming the
/// sibling.
#[test]
fn a_pair_whose_sibling_object_is_missing_falls_back_lfs_naming_the_sibling() {
    let (case, _, name, sibling) = pair_case("client-lfs-pair-sibling-lacks", &[], sibling_with_lfs_file);
    with_lfs_file(&case);
    pair_routed(&case, &name);
    fs::remove_file(object_in(&sibling.join(".git"), SIBLING_CONTENT)).expect("the sibling's object can be removed");
    let steps = ssh_steps(&case, "ssh", &["ok"; 6]);
    let words = print_both(&name);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();

    let outcome = finish(client_gate(&case, "out.log", &steps, &words));
    assert!(
        !object_in(&sibling.join(".git"), SIBLING_CONTENT).exists(),
        "the gate's snapshot put the object back"
    );
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(
        calls(&steps),
        ["preflight", "lfs", "lfs", "lfs"],
        "the main's diff and put, then the sibling's diff alone"
    );
    assert_fell_back(&case, &outcome, "out.log", &format!("gate: remote lfs not sent: {name}: "));
    assert!(not_sent(&case, "out.log").contains("git lfs fetch"), "the line says to fetch it");
}

#[test]
fn a_repo_without_pointers_makes_no_lfs_call_and_sends_no_digest() {
    let case = client_case("client-lfs-none");
    write(&case, "a.bin", CONTENT);
    let steps = run_kept(&case, 2);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert!(kept_request(&steps).get("LfsDigest").is_none(), "no LfsDigest is sent");
    assert!(!log_of(&case, "out.log").contains("gate: lfs:"), "no LFS line");
    assert!(!log_of(&case, "out.log").contains("gate: sending lfs"), "no LFS call, no start line");
}

/// The pointer text of [`CONTENT`], as git-lfs writes it.
fn content_pointer() -> String {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
        sha256(CONTENT.as_bytes()),
        CONTENT.len()
    )
}

/// Commits the case's `.gitattributes`, which gives no path the LFS filter, and `a.bin` holding `bytes`.
fn with_plain_attributes(case: &Case, bytes: &str) {
    write(case, ".gitattributes", "*.txt text\n");
    write(case, "a.bin", bytes);
    git(case, &["add", "-A"]);
    git(case, &["commit", "--quiet", "-m", "plain"]);
}

#[test]
fn a_core_attributes_file_on_the_pc_changes_nothing_sent() {
    let case = client_case("client-lfs-attributes-file");
    with_plain_attributes(&case, &content_pointer());
    let attributes = case.folder().join(".git").join("pc.attributes");
    fs::write(&attributes, "*.bin filter=lfs diff=lfs merge=lfs -text\n").expect("the attributes file can be written");
    git(&case, &["config", "core.attributesFile", &attributes.display().to_string()]);
    routed(&case);
    let steps = run_kept(&case, 2);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no LFS call");
    assert!(kept_request(&steps).get("LfsDigest").is_none(), "no LfsDigest is sent");
    assert!(
        outcome.stdout.contains("git-lfs.github.com/spec/v1"),
        "the pointer text as committed: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// Writes the case's `.git\info\attributes`, holding `text`.
fn info_attributes(case: &Case, text: &str) {
    let info = case.folder().join(".git").join("info");
    fs::create_dir_all(&info).expect("the info folder can be made");
    fs::write(info.join("attributes"), text).expect("info/attributes can be written");
}

#[test]
fn a_non_empty_info_attributes_falls_back_lfs_naming_it() {
    let case = client_case("client-lfs-info-attributes");
    write(&case, ".gitattributes", "*.psd filter=lfs diff=lfs merge=lfs -text\n");
    write(&case, "a.bin", CONTENT);
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "plain"]);
    info_attributes(&case, "*.bin filter=lfs diff=lfs merge=lfs -text\n");
    routed(&case);
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(calls(&steps), Vec::<String>::new(), "no call reached the builder");
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the command ran here: {outcome:?}");
    assert_fell_back(&case, &outcome, "out.log", r".git\info\attributes sets attributes the builder cannot see");
}

/// A repo whose tracked `.gitattributes` names no LFS filter uses no LFS, so a non-empty `info/attributes` keeps nothing
/// here.
#[test]
fn an_info_attributes_of_a_repo_without_an_lfs_filter_routes() {
    let case = client_case("client-lfs-info-no-filter");
    with_plain_attributes(&case, CONTENT);
    info_attributes(&case, "# nothing is set here\n");
    routed(&case);
    let steps = run_kept(&case, 2);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "no LFS call");
    assert!(
        !log_of(&case, "out.log").contains("gate: remote lfs not sent"),
        "no lfs line: {outcome:?}"
    );
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// A `PATH` whose first folder holds a stand-in `git-lfs` that says it is 3.0.2, before this process's own folders.
fn old_git_lfs_path(case: &Case) -> std::ffi::OsString {
    let stub = case.folder().join("ssh").join("stub-git-lfs");
    fs::create_dir_all(&stub).expect("the stub's folder can be made");
    fs::write(stub.join("git-lfs.cmd"), "@echo git-lfs/3.0.2 (GitHub; windows amd64; go 1.17.2)\r\n").expect("the stub can be written");
    let own = std::env::var_os("PATH").expect("PATH is set");
    std::env::join_paths(std::iter::once(stub).chain(std::env::split_paths(&own))).expect("the folders join into a PATH")
}

/// Asserts `outcome` fell back `parity` on git-lfs 3.0.2, its line naming the floor and the version found, after the
/// preflight alone of `steps`.
fn assert_old_git_lfs_parity(case: &Case, outcome: &Outcome, steps: &Path) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(fallbacks(&events(case)), ["parity"], "{outcome:?}");
    assert!(
        outcome
            .stderr
            .lines()
            .any(|line| line.contains("git-lfs 3.1.3 or later") && line.contains("3.0.2")),
        "the line names the floor and the version found: {outcome:?}"
    );
    assert_eq!(calls(steps), ["preflight"], "the preflight alone reached the builder");
}

/// A manifest declaring a git-lfs older than 3.1.3 is weighed at 3.1.3: a builder whose git-lfs is 3.0.2 lacks it.
#[test]
fn a_declared_git_lfs_below_3_1_3_is_weighed_at_3_1_3() {
    let case = lfs_case("client-lfs-declared-old");
    write(&case, ".gate/toolchain.toml", "[tools]\ngit-lfs = \"3\"\n");
    git(&case, &["add", "-A"]);
    git(&case, &["commit", "--quiet", "-m", "manifest"]);
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let mut gate = client_gate(&case, "out.log", &steps, &PRINT);
    gate.env("PATH", old_git_lfs_path(&case));

    let outcome = finish(gate);

    assert_old_git_lfs_parity(&case, &outcome, &steps);
}

/// A repo whose tracked `.gitattributes` names the LFS filter needs git-lfs 3.1.3 or later of the builder even when its
/// files are committed as their own bytes, so its snapshot holds no pointer: the box's checkout runs git-lfs for them.
/// The preflight asks for it, and a builder whose git-lfs is 3.0.2 falls back `parity` before the run call.
#[test]
fn a_repo_with_an_lfs_filter_and_no_pointers_needs_git_lfs_3_1_3() {
    let case = client_case("client-lfs-filter-no-pointers");
    // No LFS filter driver in the repo, whatever the machine's config says, as in a repo whose files were committed
    // without git-lfs: the snapshot keeps `a.bin` as its own bytes.
    git(&case, &["config", "filter.lfs.process", ""]);
    git(&case, &["config", "filter.lfs.clean", ""]);
    git(&case, &["config", "filter.lfs.required", "false"]);
    write(&case, ".gitattributes", "*.bin filter=lfs diff=lfs merge=lfs -text\n");
    write(&case, "a.bin", CONTENT);
    git(&case, &["add", "--", ".gitattributes"]);
    let blob = git(&case, &["hash-object", "-w", "--no-filters", "--", "a.bin"]);
    git(&case, &["update-index", "--add", "--cacheinfo", &format!("100644,{blob},a.bin")]);
    git(&case, &["commit", "--quiet", "-m", "plain under the lfs filter"]);
    routed(&case);
    let steps = run_kept(&case, 1);
    let mut gate = client_gate(&case, "out.log", &steps, &PRINT);
    gate.env("PATH", old_git_lfs_path(&case));

    let outcome = finish(gate);

    assert_eq!(kept_request(&steps)["Needs"]["git-lfs"], json!("3.1.3"), "the preflight asks for git-lfs");
    assert!(!log_of(&case, "out.log").contains("gate: lfs:"), "no LFS content is sent: {outcome:?}");
    assert!(
        !case.folder().join(".git").join("lfs").exists(),
        "the snapshot cleaned nothing into a pointer: {outcome:?}"
    );
    assert_old_git_lfs_parity(&case, &outcome, &steps);
}

/// A repo whose attributes name no LFS filter asks the builder for no git-lfs, so a builder whose git-lfs is too old to
/// count, as one without it, still runs the command.
#[test]
fn a_repo_without_an_lfs_filter_routes_to_a_builder_without_a_usable_git_lfs() {
    let case = client_case("client-lfs-no-filter-old-git-lfs");
    with_plain_attributes(&case, CONTENT);
    routed(&case);
    let steps = kept_steps(&case, 2, 0);
    let mut gate = client_gate(&case, "out.log", &steps, &PRINT);
    gate.env("PATH", old_git_lfs_path(&case));

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "routed: {outcome:?}");
    let preflight = kept_request(&steps);
    assert!(
        preflight["Needs"].get("git-lfs").is_none(),
        "the preflight asks for no git-lfs: {preflight}"
    );
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the command ran: {outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// A pair whose sibling alone tracks a `.gitattributes` naming the LFS filter needs git-lfs 3.1.3 or later of the
/// builder, as the box's checkout of the sibling runs git-lfs: a builder whose git-lfs is 3.0.2 falls back `parity`.
#[test]
fn a_pair_whose_sibling_alone_names_the_lfs_filter_needs_git_lfs_3_1_3() {
    let (case, _, _, sibling) = pair_case("client-lfs-pair-sibling-filter", &[], |case, sibling| {
        sibling_repository(case, sibling);
        fs::write(sibling.join(".gitattributes"), "*.psd filter=lfs -text\n").expect("the sibling's attributes can be written");
        git(case, &["-C", &shown(sibling), "add", "--", ".gitattributes"]);
    });
    let steps = kept_steps(&case, 1, 0);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran"]);
    gate.env("PATH", old_git_lfs_path(&case));

    let outcome = finish(gate);
    fs::remove_dir_all(&sibling).expect("the sibling can be removed");

    assert_eq!(kept_request(&steps)["Needs"]["git-lfs"], json!("3.1.3"), "the preflight asks for git-lfs");
    assert_old_git_lfs_parity(&case, &outcome, &steps);
}

#[test]
fn a_ctrl_c_at_the_lfs_phase_ends_the_run_interrupted() {
    let case = lfs_case("client-lfs-interrupted");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let tuned = Tuned {
        extra: &["--test-remote-interrupt-at", "lfs"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &PRINT));

    assert_eq!(outcome.code, Some(CONTROL_C_EXIT), "{outcome:?}");
    assert!(!outcome.stderr.contains(FELL_BACK), "{outcome:?}");
    assert!(!outcome.stdout.contains(CONTENT.trim_end()), "the command ran nowhere: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight"], "no LFS call reached the builder");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn an_lfs_diff_past_its_ceiling_is_watched() {
    let case = lfs_case("client-lfs-diff-ceiling");
    let never = case.folder().join("ssh").join("never");
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(&never))]);
    let tuned = Tuned {
        extra: &[
            "--test-remote-watch-call",
            "lfs-diff",
            "--test-stall-ms",
            "600000",
            "--test-remote-timeout-ms",
            "300",
        ],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &PRINT));

    assert!(
        !outcome.stderr.contains("TIMED OUT"),
        "the cut is the reason's, not a watchdog line: {outcome:?}"
    );
    let made = calls(&steps);
    assert!(made == ["preflight", "lfs"] || made == ["preflight"], "{made:?}");
    assert_fell_back(&case, &outcome, "out.log", "the diff passed its transfer ceiling of 1 s");
}

#[test]
fn the_passed_line_splits_out_lfs_time() {
    let case = lfs_case("client-lfs-split");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    // The case's first run meets a new work folder: its 3600 s ceiling is raised to 5400 s.
    let line = Regex::new(concat!(
        r"(?m)^gate: passed in \d+ s on builder ",
        r"\(load-adjusted \d+ s, ceiling 5400 s; command \d+ s, push \d+ s",
        r"(?:, snapshot \d+ s)?(?:, preflight \d+ s)?, lfs \d+ s\)\. ",
        r"Full output: .*out\.log\r?$",
    ))
    .expect("the pattern is valid");
    assert!(line.is_match(&outcome.stdout), "{outcome:?}");
}

#[test]
fn an_lfs_fallback_is_journalled_lfs_and_the_run_released_here() {
    let case = lfs_case("client-lfs-journal");
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let tuned = Tuned {
        extra: &["--test-remote-lfs-budget-bytes", "1"],
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &PRINT));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_refused(&events(&case), "lfs");
}

/// The line a routed run's log gets once a put moved its archive over the data channel.
const CHANNEL_PUT: &str = r"(?m)^gate: data channel: put (\d+) in \d+\.\d s\r?$";

/// The box's line saying why its data channel did not complete, as the run's log holds it.
const NOT_COMPLETED: &str = "gate: data channel not completed: ";

/// A client case whose repo keeps `a.bin` in Git LFS, its builder given the loopback `data` address when `data`.
fn channel_lfs_case(name: &str, data: bool) -> Case {
    let case = client_case(name);
    with_lfs_file(&case);
    let repo = repo_name(&leaf(&case));
    let mut routing = json!({
        "host": "builder",
        "slots": 2,
        "repos": { &repo: ["*tool*", "cmd *"] },
        "outputs": { &repo: [] },
    });
    if data {
        routing["data"] = json!("127.0.0.1");
    }
    crate::support::write_remote_json(&case, &routing.to_string());
    case
}

/// The routed run of `case` logging to `log` through the steps file `steps`, given the options `extra`: every box call
/// is given a data channel on one free loopback port, with accept and idle windows an hour long, so no case here ends
/// on a box-side window.
fn channel_gate(case: &Case, log: &str, steps: &Path, extra: &[&str]) -> std::process::Command {
    let tuned = Tuned { extra, ..Tuned::default() };
    let mut gate = client_gate_tuned(case, log, steps, &tuned, &PRINT);
    let port = free_channel_port();
    gate.env(
        BOX_SEAMS_VARIABLE,
        format!("--test-box-channel-ports {port}-{port} --test-box-channel-accept-ms 3600000 --test-box-channel-idle-ms 3600000"),
    );
    gate
}

/// With `data`, the put goes over the data channel: its request declares the archive's length and SHA-256 beside the
/// channel, the log says the bytes put, which are that length, and the object lands on the builder.
#[test]
fn an_lfs_put_with_data_goes_over_the_data_channel_and_installs_what_was_sent() {
    let case = channel_lfs_case("client-lfs-channel-put", true);
    let steps = kept_steps(&case, 4, 2);

    let outcome = finish(channel_gate(&case, "out.log", &steps, &[]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "lfs", "lfs", "run"], "the diff, then the put");
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the object's bytes: {outcome:?}");
    let log = log_of(&case, "out.log");
    let put = Regex::new(CHANNEL_PUT).expect("the pattern compiles").captures(&log);
    let bytes = put.map(|found| found[1].to_owned());
    let sent = kept_put_request(&steps);
    assert_eq!(sent["Step"], json!("put"), "{sent}");
    assert_eq!(sent["Channel"]["Address"], json!("127.0.0.1"), "{sent}");
    assert_eq!(
        bytes.as_deref().map(str::parse::<u64>),
        Some(Ok(sent["Channel"]["Length"].as_u64().expect("the put declares its length"))),
        "the log says the length declared: {log}"
    );
    let sha256 = sent["Channel"]["Sha256"].as_str().expect("the put declares its SHA-256");
    assert!(
        sha256.len() == 64 && sha256.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()),
        "{sha256}"
    );
    assert!(!log.contains("gate: data channel not used"), "{log}");
    assert!(sent_line().is_match(&outcome.stderr), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

/// With no `data`, the put is today's: its request asks for no channel and the log says nothing of one.
#[test]
fn an_lfs_put_without_data_asks_for_no_channel_and_logs_none() {
    let case = channel_lfs_case("client-lfs-channel-none", false);
    let steps = kept_steps(&case, 4, 2);

    let outcome = finish(channel_gate(&case, "out.log", &steps, &[]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "lfs", "lfs", "run"]);
    let sent = kept_put_request(&steps);
    assert!(sent.get("Channel").is_none(), "{sent}");
    assert!(!log_of(&case, "out.log").contains("gate: data channel"), "{}", log_of(&case, "out.log"));
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the object's bytes: {outcome:?}");
}

/// A put whose PC side takes `fault`: the box refuses its channel, saying why as `box_why` starts; the PC logs its
/// not-used line, saying why as `why` starts, and puts again over ssh, which installs the object once, and the run goes
/// on with no fallback.
fn assert_lfs_put_again_over_ssh(name: &str, fault: &str, (why, box_why): (&str, &str)) {
    let case = channel_lfs_case(name, true);
    let steps = ssh_steps(&case, "ssh", &["ok"; 5]);

    let outcome = finish(channel_gate(&case, "out.log", &steps, &["--test-remote-channel-fault", fault]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(
        calls(&steps),
        ["preflight", "lfs", "lfs", "lfs", "run"],
        "the diff, the channel put, the ssh put"
    );
    let log = log_of(&case, "out.log");
    let not_used = format!("gate: data channel not used: {why}");
    assert!(
        log.lines().any(|line| line.starts_with(&not_used) && line.ends_with("; sent over ssh")),
        "{log}"
    );
    assert!(log.contains(&format!("{NOT_COMPLETED}{box_why}")), "the box refused the channel: {log}");
    assert!(!Regex::new(CHANNEL_PUT).expect("the pattern compiles").is_match(&log), "{log}");
    assert!(outcome.stdout.contains(CONTENT.trim_end()), "the run ran on the builder: {outcome:?}");
    assert!(sent_line().is_match(&outcome.stderr), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), Vec::<&str>::new());
}

#[test]
fn an_lfs_put_whose_box_proof_the_pc_refuses_falls_back_over_ssh_and_installs_once() {
    assert_lfs_put_again_over_ssh(
        "client-lfs-channel-box-proof",
        "box-proof",
        ("the box's proof does not match", "the PC closed the channel before its proof"),
    );
}

#[test]
fn an_lfs_put_whose_channel_is_truncated_falls_back_over_ssh_and_installs_once() {
    assert_lfs_put_again_over_ssh(
        "client-lfs-channel-truncate",
        "truncate",
        ("the test seam stopped the put after ", "the PC closed the channel after "),
    );
}
