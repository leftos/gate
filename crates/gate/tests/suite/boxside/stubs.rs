//! Stand-ins the box runs in place of real programs: a git that parks or fails, a git `bin` folder, pnpm, bun and npm,
//! and the gate started inside a box run.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Value, json};

use super::calls::{BoxCall, FLOOD_LINES, ReadBack, Unread, bare_box_call, box_call, ended_within, flood, git_folder, path_for_run, payload};
use super::fixtures::{PARKED_GIT_GUARD, counter, counter_lines, field, run_box, snapshot};
use crate::support::{Case, FAKE_TOOL, GATE, Outcome, Running, box_payload, shown};

/// Puts a `git.cmd` in the stub folder `stub` that holds the run's back ref reset, its `update-ref -d` in the bare
/// repository just after the checkout and before the restore, until `go` exists ([`Does::WaitFor`]), `<go>.parked`
/// made as it starts waiting. A case can so order a stop between the work folder's lock and the restore: it waits for
/// `<go>.parked`, stops the run, and makes `go` to let the run go on to the restore's first look at the stop signal.
/// The reset writes the shared bare repository, which a stop does not cut short, so the stop is the restore's to see.
pub(super) fn stub_git(stub: &Path, go: &Path) {
    stub_git_doing(stub, &[("update-ref", Does::WaitFor(go))]);
}

/// What a [`stub_git_doing`] stub does for a git step one of whose words is the rule's word.
pub(super) enum Does<'a> {
    /// Parks, starting fake-tool, which writes its pid to the path and waits for a go file no case makes, so only the
    /// box's end of the step ends it.
    Park(&'a Path),
    /// Runs the real git the first time and parks as [`Does::Park`] does from the second time on.
    ParkSecond(&'a Path),
    /// Starts fake-tool, which writes its pid to the path and floods stderr, so with the box's stderr unread only the
    /// box's end of the step ends it.
    Flood(&'a Path),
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
pub(super) fn stub_git_doing(stub: &Path, rules: &[(&str, Does<'_>)]) {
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
            Does::Flood(pid) => format!(
                "\"{FAKE_TOOL}\" pid-to \"{}\" {} {FLOOD_LINES} \"{}\"\r\nexit /b 1\r\n",
                shown(pid),
                Unread::Stderr.flooding_step(),
                flood()
            ),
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
pub(super) fn stub_git_on(stub: &Path, step: &str, parked: &Path) {
    stub_git_doing(stub, &[(step, Does::Park(parked))]);
}

/// The pid of the fake-tool a [`stub_git_on`] stub in `stub` parked on, once it has written it to `parked`:
/// `running`, the box call holding the stub, fails at once with its status and output when it ends before the pid is
/// written. Its hang guard is clocked from the stub's last call, so a run that took long before the park, under load,
/// is never failed for the git it ran before it.
pub(super) fn parked_pid(running: &Running, stub: &Path, parked: &Path) -> u32 {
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

/// The payload of a run of one file whose command prints `command-ran`, its snapshot pushed, and a `PATH` whose git does
/// what `rules` say ([`stub_git_doing`]).
pub(super) fn run_with_git_doing(case: &Case, rules: &[(&str, Does<'_>)]) -> (Value, OsString) {
    let mut payload = box_payload(case, "k", &[FAKE_TOOL, "out", "command-ran"]);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    let stub = case.folder().join("stub");
    stub_git_doing(&stub, rules);
    (payload, path_for_run(&[stub]))
}

/// `gate box run` of `payload` with `PATH` set to `path`, `seams` before the verb and the suite's quiet heartbeat, to
/// its end: every step it runs is bound by its own clock, so the whole run is waited for under the suite's [`HANG_GUARD`]
/// alone, which no passing run reaches.
pub(super) fn run_box_parked(case: &Case, payload: &Value, path: &OsString, seams: &[&str]) -> Outcome {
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
pub(super) fn run_box_gone_while_parked(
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
pub(super) fn assert_gone_before_the_command(outcome: &Outcome) {
    assert_eq!(outcome.code, Some(255), "a closed connection exits 255: {outcome:?}");
    assert!(!outcome.stdout.contains("command-ran"), "the command never ran: {outcome:?}");
}

/// The test seam that stands in for the trusted Git `bin` folder a routed command's `PATH` starts with, as the suite's
/// boxes run from a folder this user owns.
pub(super) const GIT_BIN_STAND_IN: &str = "GATE_TEST_BOX_GIT_BIN";

/// `gate box run` of `payload` with the trusted Git `bin` seam naming `bin` and `PATH` set to `path` when given, to its
/// end.
pub(super) fn run_box_with_git_bin(case: &Case, payload: &Value, bin: &Path, path: Option<&OsString>) -> Outcome {
    let mut call = box_call(case, &["box", "run"], &self::payload(payload));
    call.env(GIT_BIN_STAND_IN, bin);
    if let Some(path) = path {
        call.env("PATH", path);
    }
    call.finish_read()
}

/// `gate box preflight` of the request line `request` with the trusted Git `bin` seam naming `bin`, to its end.
pub(super) fn preflight_with_git_bin(case: &Case, request: &str, bin: &Path) -> Outcome {
    let mut call = box_call(case, &["box", "preflight"], request);
    call.env(GIT_BIN_STAND_IN, bin);
    call.finish_read()
}

/// The line a gate inside a box run's job says of it.
pub(super) const IN_BOX_LINE: &str = "gate: inside a routed run; running without a slot on this builder";

/// The words of the built gate's `run` of `command` on a `slot` slot under the ceiling `timeout`, its log `<name>.log`
/// and its state root `<name>-state` in the case's folder, so it never touches the machine's state root or slot names.
pub(super) fn inner_gate(case: &Case, name: &str, slot: &str, timeout: &str, command: &[String]) -> Vec<String> {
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
pub(super) fn owned(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

/// A box run whose command is `words`, snapshotted, to its end.
pub(super) fn box_run_of(case: &Case, words: &[String]) -> Outcome {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut payload = box_payload(case, "k", &words);
    snapshot(case, &mut payload, &[("a.txt", "a\n")]);
    run_box(case, &payload)
}

/// A box run whose command is the built gate's heavy `run` of `command` under the ceiling `timeout` ([`inner_gate`],
/// named `inner`), to its end.
pub(super) fn box_run_of_a_gate(case: &Case, timeout: &str, command: &[&str]) -> Outcome {
    box_run_of(case, &inner_gate(case, "inner", "heavy", timeout, &owned(command)))
}

/// The name the box hands its command for the job `job` it created: `Global\` in place of `Local\` when it runs in
/// session 0, as a box of an ssh logon does, else the name as created. The suite and the box it starts share a session.
pub(super) fn handed(job: &str) -> String {
    match (gate_win32::own_session(), job.strip_prefix(r"Local\")) {
        (Ok(0), Some(rest)) => format!(r"Global\{rest}"),
        _ => job.to_owned(),
    }
}

/// Asserts the gate named `name` ([`inner_gate`]) took no slot: its journal's `take` is of no slot, waited for nothing,
/// as a no-slot run journals it.
pub(super) fn assert_took_no_slot(case: &Case, name: &str) {
    let journal = fs::read_to_string(case.folder().join(format!("{name}-state")).join("events.jsonl")).expect("the gate wrote its journal");
    let take = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a journal line is JSON"))
        .find(|event| event["event"] == "take")
        .expect("the gate journals its take");
    assert_eq!(take["slots"], json!([]), "{name}'s take of no slot: {take}");
    assert_eq!(take["waitedSeconds"].as_f64(), Some(0.0), "{name} waited for nothing: {take}");
}

/// The lockfile a pnpm case's snapshot holds, and its path at the work folder's root.
pub(super) const PNPM_LOCKFILE: &str = "lockfileVersion: '9.0'\n";
pub(super) const PNPM_LOCKFILE_PATH: &str = "pnpm-lock.yaml";
/// The ignore file of a pnpm case's snapshot, ignoring `node_modules` with the folder pattern most repos use.
pub(super) const NODE_MODULES_IGNORED: (&str, &str) = (".gitignore", "node_modules/\n");

/// A folder holding a `pnpm.cmd` that stands for pnpm, both the box's install and the command: each call appends
/// `{working folder}|{arguments}|CI={%CI%}` to the case's counter file; an `install` then runs the batch script
/// `before`, makes `node_modules` in its working folder, prints `install: out` and exits with `exit`, and any other
/// call exits 0. A case passes it through [`path_for_pnpm`], so its `PATH` holds this pnpm and no other.
pub(super) fn stub_pnpm(case: &Case, exit: i32, before: &str) -> PathBuf {
    let stub = case.folder().join(format!("stub-pnpm-{exit}"));
    fs::create_dir_all(&stub).expect("the stub folder can be made");
    fs::write(stub.join("pnpm.cmd"), stub_script(case, "install", "", exit, before)).expect("the pnpm stub can be written");
    stub
}

/// A folder holding a `bun.cmd` and a `bunx.cmd` that stand for bun and bunx as [`stub_pnpm`]'s `pnpm.cmd` stands for
/// pnpm, each call's arguments in the counter file led by `bun ` or `bunx `, so a case tells which program the box ran.
/// A case passes it through [`path_for_bun`], so its `PATH` holds this bun and bunx and no other.
pub(super) fn stub_bun(case: &Case, exit: i32, before: &str) -> PathBuf {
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
pub(super) fn stub_npm(case: &Case, exit: i32, before: &str) -> PathBuf {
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
pub(super) fn stub_script(case: &Case, verb: &str, tag: &str, exit: i32, before: &str) -> String {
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
pub(super) fn holds(folder: &Path, program: &str) -> bool {
    ["exe", "cmd", "bat", "com"]
        .iter()
        .any(|extension| folder.join(format!("{program}.{extension}")).is_file())
}

/// [`path_for_run`] less every folder holding one of `programs` too, after `folders`.
pub(super) fn path_without(folders: &[PathBuf], programs: &[&str]) -> OsString {
    let own = path_for_run(&[]);
    let without = std::env::split_paths(&own).filter(|folder| !programs.iter().any(|program| holds(folder, program)));
    std::env::join_paths(folders.iter().cloned().chain(without)).expect("the folders join into a PATH")
}

/// [`path_for_run`] less every folder holding a `pnpm` too, so the box finds the stub's pnpm or none.
pub(super) fn path_for_pnpm(folders: &[PathBuf]) -> OsString {
    path_without(folders, &["pnpm"])
}

/// [`path_for_run`] less every folder holding a `bun` or a `bunx` too, so the box finds the stub's bun or none.
pub(super) fn path_for_bun(folders: &[PathBuf]) -> OsString {
    path_without(folders, &["bun", "bunx"])
}

/// [`path_for_run`] less every folder holding an `npm` or an `npx` too, so the box finds the stub's npm or none.
pub(super) fn path_for_npm(folders: &[PathBuf]) -> OsString {
    path_without(folders, &["npm", "npx"])
}

/// `gate box run` of `payload` with `PATH` set to `path` and no `CI` variable, so only the box's install sets one; a
/// bun case's too.
pub(super) fn pnpm_box(case: &Case, payload: &Value, path: &OsString) -> BoxCall {
    let mut call = box_call(case, &["box", "run"], &self::payload(payload));
    call.env("PATH", path);
    call.env_remove("CI");
    call
}

/// The calls the case's stub pnpm saw, each `{working folder}|{arguments}|CI={value}`, the folder in upper case; with
/// [`stub_bun`] too, its calls' arguments led by `bun ` or `bunx `.
pub(super) fn pnpm_calls(case: &Case) -> Vec<String> {
    counter_lines(case)
        .iter()
        .map(|line| match line.split_once('|') {
            Some((folder, rest)) => format!("{}|{rest}", folder.to_uppercase()),
            None => line.clone(),
        })
        .collect()
}

/// The call of the box's install the stub pnpm sees in `folder`.
pub(super) fn install_call(folder: &str) -> String {
    format!("{}|install --frozen-lockfile|CI=true", folder.to_uppercase())
}

/// The call of the box's install the stub bun sees in `folder`.
pub(super) fn bun_install_call(folder: &str) -> String {
    format!("{}|bun install --frozen-lockfile|CI=true", folder.to_uppercase())
}

/// The call of the box's install the stub npm sees in `folder`, its program `npm` even for an npx command.
pub(super) fn npm_install_call(folder: &str) -> String {
    format!("{}|npm ci --ignore-scripts --no-audit --no-fund|CI=true", folder.to_uppercase())
}

/// The call of the command `words` the stub pnpm sees in `folder`, run without a `CI` variable; a stub bun's or
/// bunx's command has its program as its first word.
pub(super) fn command_call(folder: &str, words: &str) -> String {
    format!("{}|{words}|CI=", folder.to_uppercase())
}

/// How many of the stub pnpm's calls were installs.
pub(super) fn installs(case: &Case) -> usize {
    pnpm_calls(case)
        .iter()
        .filter(|call| call.contains("|install --frozen-lockfile|"))
        .count()
}

/// Whether `outcome` said the elapsed line of the install of the manager `name`, ending in `tail` after the seconds.
pub(super) fn said_took(outcome: &Outcome, name: &str, tail: &str) -> bool {
    let shape = Regex::new(&format!(r"^gate: {name} install took \d+\.\d s{}$", regex::escape(tail))).expect("the pattern compiles");
    outcome.stderr.lines().any(|line| shape.is_match(line))
}

/// The packages record of `payload`'s work folder.
pub(super) fn packages_record(payload: &Value) -> String {
    format!("{}.packages", field(payload, "Work"))
}

/// The lockfile a bun case's snapshot holds, and its path at the work folder's root.
pub(super) const BUN_LOCKFILE: &str = "{\n  \"lockfileVersion\": 1\n}\n";
pub(super) const BUN_LOCKFILE_PATH: &str = "bun.lock";

/// The lockfile an npm case's snapshot holds, and its path at the work folder's root.
pub(super) const NPM_LOCKFILE: &str = "{\n  \"lockfileVersion\": 3\n}\n";
pub(super) const NPM_LOCKFILE_PATH: &str = "package-lock.json";
