//! Fixtures of cases that bring outputs back or send a build: reports, archives, records and planted files.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use gate_router::{repo_name, work_folder_key};
use regex::Regex;
use serde_json::json;
use std::fs;

use super::client::{BIN, CLIENT_IGNORED, Tuned, box_dotnet_folder, client_case, client_gate, client_gate_tuned, key_of, outputs_case, sha256_hex};
use super::faults::{BOX_SEAMS_VARIABLE, FREE_BOX_STARTED_LATER, MARKED_BEFORE_THE_KILL_GUARD, VOLUME_STEP_VARIABLE, work_folder_if_queued};
use super::repo::{HOST, write};
use crate::support::{Case, Outcome, copy_tool, events, finish, git, log_texts, shown, ssh_steps, write_remote_json};

/// A stand-in dotnet.cmd whose build of X\X.csproj writes X\bin\Release\X.dll holding the text of X\X.cs, as a build of
/// one project makes that project's output and no other's. Its restore passes and writes nothing.
pub(super) const COMPILING_DOTNET: &str = "@echo off\r\nif \"%1\"==\"restore\" exit /b 0\r\n\
                                if not exist \"%~dp2bin\\Release\" mkdir \"%~dp2bin\\Release\"\r\n\
                                type \"%~dp2%~n2.cs\"> \"%~dp2bin\\Release\\%~n2.dll\"\r\nexit /b 0\r\n";

/// A [`build_case`] with the restored projects A and B, whose stand-in dotnet is [`COMPILING_DOTNET`].
pub(super) fn two_projects_case(name: &str) -> Case {
    let case = build_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\n"));
    write(&case, "dotnet.cmd", COMPILING_DOTNET);
    for project in ["A", "B"] {
        write(&case, &format!(r"{project}\{project}.csproj"), "<Project />\n");
        write(&case, &format!(r"{project}\{project}.cs"), "old");
        write(&case, &format!(r"{project}\obj\project.assets.json"), "{}\n");
    }
    case
}

/// A passing run here of the stand-in dotnet's `words` in `case`, kept here by `--local` and logging to `{name}.log`.
pub(super) fn dotnet_here(case: &Case, name: &str, words: &[&str]) -> Outcome {
    let here = Tuned {
        extra: &["--local", "--reason", "built here"],
        ..Tuned::default()
    };
    let unused = ssh_steps(case, name, &[]);
    let command = [&[r".\dotnet.cmd"], words].concat();
    let outcome = finish(client_gate_tuned(case, &format!("{name}.log"), &unused, &here, &command));
    assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
    outcome
}

/// The outputs archives the client fetched into the case's `.tmp` folder: files named for the case's work-folder key,
/// which its first run's queue line names, `<key>-<nonce>.tar.zst`.
pub(super) fn fetched_archives(case: &Case) -> Vec<PathBuf> {
    let key = key_of(&events(case));
    let Ok(entries) = fs::read_dir(case.folder().join(".tmp")) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.expect("an entry of .tmp can be read").path())
        .filter(|path| {
            let name = path.file_name().expect("an entry has a name").to_string_lossy();
            name.starts_with(&format!("{key}-")) && name.ends_with(".tar.zst")
        })
        .collect()
}

/// The archive the box's own `gate-remote-outputs: <n> <archive>` line names in `stderr`.
pub(super) fn named_archive(stderr: &str) -> String {
    let line = stderr
        .lines()
        .rev()
        .find(|line| line.starts_with("gate-remote-outputs: "))
        .expect("the box said its outputs line");
    line.rsplit(' ').next().expect("the line names its archive").to_owned()
}

/// The start of the line of a fetch the watchdog stopped, which goes on with what it had fetched by then.
pub(super) const FETCH_STOPPED_LINE: &str = "gate: remote outputs not brought back: the fetch was stopped by the watchdog";

/// Where in `stderr` the line of a fetch the watchdog stopped starts, once it says that either none or all of the
/// stand-in's `bytes`, fewer than 1024 and sent in one write, came in its whole seconds, at least 1, at the rate they
/// make together. A busy machine can start the stand-in after the watch's 300 ms, so the cut can come before its bytes.
pub(super) fn fetch_stopped_at(stderr: &str, bytes: u64) -> usize {
    let pattern = format!(
        r"(?m)^{} after (0|{bytes}) B in (\d+) s \((\d+) B/s\)\r?$",
        regex::escape(FETCH_STOPPED_LINE)
    );
    let line = Regex::new(&pattern).expect("the line's pattern");
    let found = line.captures(stderr);
    assert!(found.is_some(), "the outputs line saying 0 or {bytes} B: {stderr}");
    let found = found.expect("the outputs line");
    let bytes: u64 = found[1].parse().expect("whole bytes");
    let seconds: u64 = found[2].parse().expect("whole seconds");
    let rate: u64 = found[3].parse().expect("a whole rate");
    assert!(seconds >= 1, "a fetch counts at least 1 s: {stderr}");
    assert_eq!(rate, bytes / seconds, "the rate is the bytes over the seconds: {stderr}");
    found.get(0).expect("the whole line").start()
}

/// What the case's `.tmp` folder holds of its outputs steps: the archives and the stage folders beside them, each named
/// for the case's work-folder key, `<key>-<nonce>` and `<key>-<nonce>.tar.zst`.
pub(super) fn outputs_leftovers(case: &Case) -> Vec<PathBuf> {
    let key = key_of(&events(case));
    let Ok(entries) = fs::read_dir(case.folder().join(".tmp")) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.expect("an entry of .tmp can be read").path())
        .filter(|path| {
            let name = path.file_name().expect("an entry has a name").to_string_lossy();
            name.starts_with(&format!("{key}-"))
        })
        .collect()
}

/// The success line of an outputs step that installed one file, its figures any.
pub(super) const ONE_INSTALLED: &str =
    r"(?m)^gate: outputs: 1 file\(s\), \d+\.\d MB \(\d+\.\d MB compressed\) in (\d+\.\d) s \(pulled in (\d+\.\d) s, \d+\.\d MB/s\)\r?$";

/// The seam that lowers the outputs budget to 1 MiB, so a `garbage 3000000` outputs call passes the fetch cap.
pub(super) const LOW_BUDGET: [&str; 2] = ["--test-remote-outputs-budget-bytes", "1048576"];
/// The outputs call step that streams past the fetch cap [`LOW_BUDGET`] gives.
pub(super) const PAST_THE_CAP: &str = "garbage 3000000";
/// The line of an outputs call cut for the archive it passed, at the cap [`LOW_BUDGET`] gives.
pub(super) const CAPPED_LINE: &str = "gate: remote outputs not brought back: the archive passed 2.0 MiB";
/// A passing command that writes one output file.
pub(super) const WRITE_BUILT: [&str; 4] = [r".\tool.exe", "write", r"bin\new.txt", "built"];

/// The case's outputs cap record, as text; none when there is none.
pub(super) fn cap_record_text(case: &Case) -> Option<String> {
    let record = case.root().join("remote").join(format!("{}.outputs-capped", key_of(&events(case))));
    let read = fs::read_to_string(&record);
    if matches!(&read, Err(error) if error.kind() == ErrorKind::NotFound) {
        return None;
    }
    Some(read.expect("the record, when there, can be read"))
}

/// Plants the case's outputs cap record, `hits` hits in a row past the cap, at the path its first hit writes it, the key
/// the case worktree's, taken before any run: the planted record's path, for the caller to check it is gone once the
/// count is cleared.
pub(super) fn plant_cap_hit(case: &Case, hits: u32) -> PathBuf {
    let key = work_folder_key(&git(case, &["rev-parse", "--show-toplevel"]));
    let path = case.root().join("remote").join(format!("{key}.outputs-capped"));
    fs::create_dir_all(path.parent().expect("the record has a folder")).expect("the record's folder can be made");
    fs::write(&path, format!(r#"{{"v":1,"hits":{hits}}}"#)).expect("the record can be planted");
    path
}

/// One routed run of `command` under [`LOW_BUDGET`], logging to `log`, its calls taking the steps of `steps` after
/// those the case's earlier runs took.
pub(super) fn low_budget_run(case: &Case, steps: &Path, log: &str, command: &[&str]) -> Outcome {
    low_budget_run_with(case, steps, log, &[], command)
}

/// [`low_budget_run`] with the seams `more` added.
pub(super) fn low_budget_run_with(case: &Case, steps: &Path, log: &str, more: &[&str], command: &[&str]) -> Outcome {
    let extra: Vec<&str> = LOW_BUDGET.iter().chain(more).copied().collect();
    let tuned = Tuned {
        extra: &extra,
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(case, log, steps, &tuned, command);
    gate.env(VOLUME_STEP_VARIABLE, "ok");
    finish(gate)
}

/// The output globs of a reports case: every file under a top `bin` folder, and every file under a `TestResults` folder.
pub(super) const REPORTS: [&str; 2] = ["bin/**", "**/TestResults/**"];

/// A failing command that builds `bin\built.txt` and writes the test report `TestResults\r.trx`, then exits 3.
pub(super) const FAILING_WITH_A_REPORT: [&str; 8] = [
    r".\tool.exe",
    "write",
    r"bin\built.txt",
    "box",
    "write",
    r"TestResults\r.trx",
    "<TestRun />",
    "exit",
];

/// [`FAILING_WITH_A_REPORT`] with its exit status.
pub(super) fn failing_with_a_report() -> Vec<&'static str> {
    FAILING_WITH_A_REPORT.iter().copied().chain(["3"]).collect()
}

/// An [`outputs_case`] with the [`REPORTS`] globs, whose `.gitignore` leaves `TestResults/` out beside `bin/`, as a test
/// run's does.
pub(super) fn reports_case(name: &str) -> Case {
    let case = outputs_case(name, &REPORTS);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nTestResults/\n"));
    case
}

/// Whether a line of `outcome`'s standard output or standard error starts with `start`.
pub(super) fn says_a_line_starting(outcome: &Outcome, start: &str) -> bool {
    outcome.stdout.lines().chain(outcome.stderr.lines()).any(|line| line.starts_with(start))
}

/// An [`outputs_case`] with the output globs `globs` and the failure output globs `failure`, whose `.gitignore` leaves
/// `dumps/` out beside `bin/`, as a run that writes crash dumps does.
pub(super) fn failure_case(name: &str, globs: &[&str], failure: &[&str]) -> Case {
    let case = client_case(name);
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\ndumps/\n"));
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*", "*dotnet*"] },
        "outputs": { &repo: globs },
        "failureOutputs": { &repo: failure },
    });
    write_remote_json(&case, &routing.to_string());
    case
}

/// A failing command that builds `bin\built.txt` and writes the dump `dumps\a.dmp`, then exits 3.
pub(super) const FAILING_WITH_A_DUMP: [&str; 9] = [
    r".\tool.exe",
    "write",
    r"bin\built.txt",
    "box",
    "write",
    r"dumps\a.dmp",
    "dump",
    "exit",
    "3",
];

/// A [`failure_case`] routed run whose command builds `bin\built.txt` and writes the dump `dumps\a.dmp` on the
/// builder, then sleeps past its 1 s ceiling on a box whose machine reads all free and whose start is shifted later
/// ([`FREE_BOX_STARTED_LATER`]): its case, steps file and outcome, from the first run whose command wrote the dump
/// before the box killed it, as [`box_killed_after_its_mark`] retries. The stand-in passes the preflight and the run
/// call, then takes `after` for the calls that follow; the client is also given the words `extra`.
pub(super) fn box_killed_after_its_dump(name: &str, after: &[&str], extra: &[&str]) -> (Case, PathBuf, Outcome) {
    let guard = Instant::now() + MARKED_BEFORE_THE_KILL_GUARD;
    let mut attempts = 0;
    loop {
        attempts += 1;
        let case = failure_case(name, &BIN, &["dumps/*.dmp"]);
        let mut all = vec!["ok", "ok"];
        all.extend_from_slice(after);
        let steps = ssh_steps(&case, "ssh", &all);
        let tuned = Tuned {
            timeout: "1",
            extra,
            ..Tuned::default()
        };
        let command = [
            r".\tool.exe",
            "write",
            r"bin\built.txt",
            "box",
            "write",
            r"dumps\a.dmp",
            "dump",
            "sleep",
            "600000",
        ];
        let mut gate = client_gate_tuned(&case, "out.log", &steps, &tuned, &command);
        gate.env(BOX_SEAMS_VARIABLE, FREE_BOX_STARTED_LATER);
        let outcome = finish(gate);
        let queued = work_folder_if_queued(&case);
        let dumped = queued.as_ref().is_some_and(|work| work.join("dumps").join("a.dmp").exists());
        if outcome.code != Some(124) || queued.is_none() || dumped {
            return (case, steps, outcome);
        }
        assert!(
            Instant::now() < guard,
            "every one of {attempts} commands was killed before its dump was in its work folder, until the hang guard; \
             last outcome: {outcome:?}"
        );
    }
}

/// The builder's own archive of the case's work folder: the one file ending `.zst` in the box's outputs folder, beside
/// its work folders.
pub(super) fn box_output_archive(case: &Case) -> PathBuf {
    let folder = case.folder().join("builder").join("outputs");
    let archives: Vec<PathBuf> = fs::read_dir(&folder)
        .expect("the box's outputs folder can be listed")
        .map(|entry| entry.expect("an entry can be read").path())
        .filter(|path| path.extension().is_some_and(|kind| kind == "zst"))
        .collect();
    assert_eq!(archives.len(), 1, "the box left one archive of its own: {archives:?}");
    archives.into_iter().next().expect("the archive is there")
}

/// A `.tar.zst` outputs archive holding one member `path` of `text` and the `.gate-outputs.json` list agreeing with it,
/// as a broken or hostile builder would send.
pub(super) fn crafted_archive(path: &str, text: &str) -> Vec<u8> {
    let sha256 = sha256_hex(text);
    let list = format!(r#"[{{"path":"{path}","size":{},"sha256":"{sha256}"}}]"#, text.len());
    let mut tar = tar::Builder::new(Vec::new());
    for (name, data) in [(path.as_bytes(), text.as_bytes()), (".gate-outputs.json".as_bytes(), list.as_bytes())] {
        let mut header = tar::Header::new_gnu();
        header.as_gnu_mut().expect("a GNU header").name[..name.len()].copy_from_slice(name);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append(&header, data).expect("the member can be appended");
    }
    zstd::encode_all(&tar.into_inner().expect("the tar ends")[..], 3).expect("the tar compresses")
}

/// The text of the case's worktree file `name`, which must be there.
pub(super) fn worktree_text(case: &Case, name: &str) -> String {
    fs::read_to_string(case.folder().join(name)).expect("the worktree file is there")
}

/// The command on the builder writes `bin/both.txt`, which the PC holds too, and `bin/new.txt`.
pub(super) const BOTH_AND_NEW: [&str; 7] = [r".\tool.exe", "write", r"bin\both.txt", "box", "write", r"bin\new.txt", "built"];

/// The nothing-back record a routed `-c Release` dotnet build on [`HOST`] leaves, planted by [`record_case`].
pub(super) const RELEASE_RECORD: &str = r#"{"v":1,"host":"builder","configuration":"Release"}"#;
/// The settings of a routed build [`RELEASE_RECORD`] stands for.
pub(super) const RELEASE: [&str; 2] = ["-c", "Release"];
/// The steps of a routed build that writes `bin/new.txt`, which the PC lacks.
pub(super) const WRITE_NEW: [&str; 3] = ["write", r"bin\new.txt", "built"];

/// An [`outputs_case`] with the output globs [`BIN`] holding fake-tool as `pwsh.exe` too, and its `.gitignore`
/// committed so a routed build has a `HEAD` to pin.
pub(super) fn build_case(name: &str) -> Case {
    let case = outputs_case(name, &BIN);
    copy_tool(&case, "pwsh.exe");
    git(&case, &["add", ".gitignore"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    case
}

/// A [`build_case`] whose routing file gives its repo no output globs, as the repo of the stale-output ticket has none:
/// a routed build brings nothing back, and the defaults beside its own empty list are what judge what it left.
pub(super) fn no_globs_case(name: &str) -> Case {
    let case = build_case(name);
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*", "*dotnet*"] }, "outputs": { &repo: [] } });
    write_remote_json(&case, &routing.to_string());
    case
}

/// Plants `record` as the case's worktree's nothing-back record.
pub(super) fn plant_record(case: &Case, record: &str) {
    let key = work_folder_key(&git(case, &["rev-parse", "--show-toplevel"]));
    let path = case.root().join("remote").join(format!("{key}.nothing-back"));
    fs::create_dir_all(path.parent().expect("the record has a folder")).expect("the record's folder can be made");
    fs::write(path, record).expect("the record can be planted");
}

/// The words of a routed dotnet build that fake-tool, as `pwsh.exe`, runs: a wrapper that takes `steps`, then says the
/// words after them, and whose words after `--` are the dotnet build the gate reads: `dotnet build` and `settings`.
pub(super) fn wrapped_build<'a>(steps: &[&'a str], settings: &[&'a str]) -> Vec<&'a str> {
    let mut dotnet = vec!["build"];
    dotnet.extend_from_slice(settings);
    wrapped_dotnet(steps, &dotnet)
}

/// The words of a routed dotnet command that fake-tool, as `pwsh.exe`, runs: a wrapper that takes `steps`, then says
/// the words after them, and whose words after `--` are the dotnet command the gate reads: `dotnet` and `dotnet_words`.
pub(super) fn wrapped_dotnet<'a>(steps: &[&'a str], dotnet_words: &[&'a str]) -> Vec<&'a str> {
    let mut words = vec![r".\pwsh.exe"];
    words.extend_from_slice(steps);
    words.extend_from_slice(&["argv", "--", "dotnet"]);
    words.extend_from_slice(dotnet_words);
    words
}

/// A dotnet test of the `-c Release` build that asks for no build: the builder runs it with `--no-build` dropped and
/// brings no outputs back.
pub(super) const NO_BUILD_RELEASE_TEST: [&str; 4] = ["test", "--no-build", "-c", "Release"];

/// A routed run of `case`'s `command` whose ssh calls are the stand-in's `steps`, passing; its outcome.
pub(super) fn passing_build(case: &Case, steps: &[&str], command: &[&str]) -> Outcome {
    let steps = ssh_steps(case, "ssh", steps);
    let outcome = finish(client_gate(case, "out.log", &steps, command));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    outcome
}

/// A stand-in `dotnet.cmd`. On `build` or `publish` it writes `bin\new.txt` beside itself, unless [`NO_OUTPUTS`] is
/// there. On `restore` it writes its environment to [`RESTORE_ENV`], waits about a minute when [`RESTORE_SLEEPS`] is
/// there, exits 1 when [`RESTORE_FAILS`] is, and else writes the assets file of the project or folder its second word
/// names and exits 0. Any other verb exits 0; every call says its words first.
pub(super) const STAND_IN_DOTNET: &str = "@echo off\r\necho %*\r\nif \"%1\"==\"build\" goto build\r\nif \"%1\"==\"publish\" goto build\r\n\
                               if not \"%1\"==\"restore\" exit /b 0\r\nset > \"%~dp0restore.env\"\r\n\
                               if exist \"%~dp0restore-sleeps\" ping -n 60 127.0.0.1 > nul\r\nif exist \"%~dp0restore-fails\" exit /b 1\r\n\
                               if exist \"%~f2\\*\" (set \"obj=%~f2\\obj\") else (set \"obj=%~dp2obj\")\r\n\
                               if not exist \"%obj%\" mkdir \"%obj%\"\r\necho {}> \"%obj%\\project.assets.json\"\r\nexit /b 0\r\n\
                               :build\r\nif exist \"%~dp0no-outputs\" exit /b 0\r\nif not exist \"%~dp0bin\" mkdir \"%~dp0bin\"\r\n\
                               echo built> \"%~dp0bin\\new.txt\"\r\nexit /b 0\r\n";

/// Asserts that `said`, the stderr of a run whose first routed call has started, carries the expected-time line its
/// case's estimate-driven line needs: a hang hint, a pull hint, a held `auto` ceiling, or a holder's time left. Without
/// an estimate the case would otherwise sit until the hang guard.
pub(super) fn assert_expected(said: &str) {
    assert!(
        said.contains("gate: expected about "),
        "the run has no estimate: no `gate: expected about …` line before its routed call; stderr so far:\n{said}"
    );
}

/// An [`outputs_case`] with the output globs `**/bin/**` and `.tmp/*.jsonl`, holding fake-tool as `pwsh.exe` too, and
/// its `.gitignore` committed so a routed build has a `HEAD` to pin.
pub(super) fn data_glob_case(name: &str) -> Case {
    let case = outputs_case(name, &["**/bin/**", ".tmp/*.jsonl"]);
    copy_tool(&case, "pwsh.exe");
    git(&case, &["add", ".gitignore"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    case
}

/// A first run of `case`, which names the work-folder key, so a builder file can be put in its work folder after it.
pub(super) fn first_run(case: &Case) {
    let steps = ssh_steps(case, "first", &["ok", "ok"]);
    let cleared = finish(client_gate(case, "first.log", &steps, &[r".\tool.exe", "out", "ran there"]));
    assert_eq!(cleared.code, Some(0), "{cleared:?}");
}

/// Writes `text` to the builder's work folder file `path`, its folders made. The install stamps each file it moves with
/// the run's snapshot time, not the box's last write, so a case that reads the hash the install keeps runs with
/// [`SNAPSHOT_AN_HOUR_BACK`]: the install keeps no hash of a file stamped inside the 2 s window of its moves.
pub(super) fn install_from_the_box(case: &Case, path: &str, text: &str) {
    install_bytes_from_the_box(case, path, text.as_bytes());
}

/// Writes `bytes` to the builder's work folder file `path`, its folders made, as [`install_from_the_box`] does for text.
pub(super) fn install_bytes_from_the_box(case: &Case, path: &str, bytes: &[u8]) {
    let work = case.folder().join("builder").join("work").join(key_of(&events(case)));
    let full = work.join(path.replace('/', "\\"));
    fs::create_dir_all(full.parent().expect("a file has a folder")).expect("the folder can be made");
    fs::write(&full, bytes).expect("the builder's file can be written");
}

/// The seam that puts each attempt's snapshot time an hour before the snapshot is taken. Every file the install moves
/// is stamped with that time, and the moves begin after the snapshot, so the stamp is at least an hour before them
/// however long the run takes, and the install keeps the file's hash.
pub(super) const SNAPSHOT_AN_HOUR_BACK: [&str; 2] = ["--test-remote-snapshot-age-ms", "3600000"];

/// [`client_gate`] with [`SNAPSHOT_AN_HOUR_BACK`].
pub(super) fn aged_snapshot_gate(case: &Case, log: &str, steps: &Path, command: &[&str]) -> Command {
    let tuned = Tuned {
        extra: &SNAPSHOT_AN_HOUR_BACK,
        ..Tuned::default()
    };
    client_gate_tuned(case, log, steps, &tuned, command)
}

/// The routed `dotnet test --no-build` of the send cases: the stand-in dotnet prints its words after `argv`, so a case
/// sees whether the builder kept `--no-build`.
pub(crate) const SENT_TEST: [&str; 7] = [r".\dotnet.exe", "test", "argv", "App.csproj", "-c", "Release", "--no-build"];
/// The PC's build of the send cases' one project, below the worktree root.
pub(super) const SENT_DLL: &str = r"bin\Release\App.dll";
/// The log line of a send that did not land, before its reason.
pub(super) const BUILD_NOT_SENT: &str = "gate: remote build not sent: ";

/// Writes the case's routing file as an [`outputs_case`]'s bringing back `**/bin/**`, its repo listed in `sendBuild`
/// when `listed`.
pub(super) fn sent_routing(case: &Case, listed: bool) {
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let mut routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*", "*dotnet*"] }, "outputs": { &repo: BIN } });
    if listed {
        routing["sendBuild"] = json!([repo]);
    }
    write_remote_json(case, &routing.to_string());
}

/// An [`outputs_case`] bringing back `**/bin/**` whose repo `sendBuild` lists, whose project `App.csproj` at the root the
/// PC built in Release: its `bin\Release` and the two restore files of its `obj` folder, but the one named `missing`,
/// both folders ignored by git. The box restores the project on every sent run, so the case holds a quiet `dotnet` for it
/// that passes, in place of this machine's, whose restore of this project would fail.
pub(crate) fn sent_build_case(name: &str, missing: Option<&str>) -> Case {
    let case = outputs_case(name, &BIN);
    sent_routing(&case, true);
    copy_tool(&case, "dotnet.exe");
    write(&case, ".gitignore", &format!("{CLIENT_IGNORED}bin/\nobj/\nbox-dotnet/\n"));
    write(&case, "App.csproj", "<Project />\n");
    box_dotnet(&case, 0);
    write(&case, SENT_DLL, "the PC's build");
    for restore in ["App.csproj.nuget.g.props", "App.csproj.nuget.g.targets"] {
        if missing != Some(restore) {
            write(&case, &format!(r"obj\{restore}"), "<Project />\n");
        }
    }
    case
}

/// Writes the case's [`box_dotnet_folder`] `dotnet.cmd`: quiet, and exiting `restore_exit` on `restore` and 0 on anything
/// else, but for `--list-sdks`, which it hands to this machine's own dotnet, the one this PC's gate lists its SDKs with,
/// so the builder's list stays the PC's and a preflight passes as it does without the stub.
pub(super) fn box_dotnet(case: &Case, restore_exit: i32) {
    let own = std::env::var_os("PATH").expect("PATH is set");
    let real = std::env::split_paths(&own)
        .map(|folder| folder.join("dotnet.exe"))
        .find(|dotnet| dotnet.is_file());
    let list = real.map_or_else(String::new, |dotnet| {
        format!("if /i \"%~1\"==\"--list-sdks\" \"{}\" --list-sdks & exit /b\r\n", shown(&dotnet))
    });
    let folder = box_dotnet_folder(case);
    fs::create_dir_all(&folder).expect("the stub's folder can be made");
    fs::write(
        folder.join("dotnet.cmd"),
        format!("@echo off\r\n{list}if /i \"%~1\"==\"restore\" exit /b {restore_exit}\r\nexit /b 0\r\n"),
    )
    .expect("the stub dotnet can be written");
}

/// Whether the case's log `log` holds a line saying the PC's build was not sent, naming `why` in its reason.
pub(super) fn build_not_sent(case: &Case, log: &str, why: &str) -> bool {
    let said = log_texts(&case.folder().join(log));
    said.lines()
        .any(|line| line.strip_prefix(BUILD_NOT_SENT).is_some_and(|reason| reason.contains(why)))
}

/// Plants `text` as the case's worktree's `<key>.<suffix>` state file in its state root, before any run names the key;
/// its path.
pub(super) fn planted_state(case: &Case, suffix: &str, text: &str) -> PathBuf {
    let key = work_folder_key(&git(case, &["rev-parse", "--show-toplevel"]));
    let path = case.root().join("remote").join(format!("{key}.{suffix}"));
    fs::create_dir_all(path.parent().expect("the state file has a folder")).expect("the state folder can be made");
    fs::write(&path, text).expect("the state file can be planted");
    path
}

/// The path of a case worktree's built-here record in its state root.
pub(super) fn built_here_record(case: &Case) -> PathBuf {
    let key = work_folder_key(&git(case, &["rev-parse", "--show-toplevel"]));
    case.root().join("remote").join(format!("{key}.built-here"))
}
