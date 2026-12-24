//! The cases of the records a work folder keeps of its earlier runs, and of a live group an earlier run left.

use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use gate_wire::{Refusal, busy_line, layout_line, refused_line};
use serde_json::{Value, json};

use crate::console::Console;
use crate::git::{GitClass, test_limit};
use crate::lines::job_record_text;
use crate::pid_info::start_of;
use crate::run::{REFUSED_STATUS, Request};

use super::{
    Case, DIGEST, KEY, NO_FILES, NONCE, assert_refused, decoded, fed, free_watches, layout_refusal, live_record_text, own_session, ran, record_of,
    run_fed, sleeping_group, unbuilt_layout,
};

#[test]
fn an_unreal_version_or_engine_env_is_refused_layout_naming_the_key() {
    let case = Case::new("engines");
    assert_refused(
        &case,
        &json!({ "UnrealVersion": "5.4.0" }),
        Refusal::Layout,
        &unbuilt_layout("UnrealVersion"),
    );
    let engine_env = json!({ "EngineEnv": { "MY_ENGINE": "unreal" } });
    assert_refused(&case, &engine_env, Refusal::Layout, &unbuilt_layout("EngineEnv"));
    let mixed = json!({ "EngineEnv": { "MY_BLENDER": "blender", "MY_ENGINE": "unreal" } });
    assert_refused(&case, &mixed, Refusal::Layout, &unbuilt_layout("EngineEnv"));
}

#[test]
fn a_blender_engine_env_is_not_refused_layout() {
    let case = Case::new("blender-env");
    let keys = json!({ "EngineEnv": { "MY_BLENDER": "blender" }, "BlenderVersion": "5.2.2" });
    let payload = decoded(&case.json(&"a".repeat(40), &keys));
    let request = Request::read(&payload).expect("the request reads");
    assert!(request.unbuilt.is_none(), "{:?}", request.unbuilt.map(|unbuilt| unbuilt.key));
    assert_eq!(request.blender, Some("5.2.2"));
    assert_eq!(request.blender_names, ["MY_BLENDER"]);
}

#[test]
fn an_interrupted_command_record_removes_the_warm_tools_and_packages_records_before_the_checkout() {
    let case = Case::new("interrupted");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let (warm, tools) = (format!("{}.warm", case.work()), format!("{}.tools", case.work()));
    let packages = format!("{}.packages", case.work());
    for record in [&warm, &tools, &packages] {
        fs::write(record, DIGEST).expect("the record is written");
    }

    case.laid_out(&commit);
    assert!(
        Path::new(&warm).exists() && Path::new(&tools).exists() && Path::new(&packages).exists(),
        "no interrupted command, the records stand"
    );

    fs::write(format!("{}.command", case.work()), "x").expect("the interrupted-command record is written");
    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert!(!Path::new(&warm).exists(), "the warm record is removed");
    assert!(!Path::new(&tools).exists(), "the tools record is removed");
    assert!(!Path::new(&packages).exists(), "the packages record is removed");
}

/// The preflight of `json`, a run payload: whether it says the work folder's tree is new.
fn preflight_says_new(json: &Value) -> bool {
    let mut console = Console::captured();
    let status = crate::preflight::preflight(&decoded(json), &gate_args::BoxSeams::default(), &mut console);
    assert_eq!(status, 0, "{:?}", console.err);
    console.out.iter().any(|line| line == gate_wire::NEW_WORK_TREE)
}

#[test]
fn a_preflight_after_a_run_started_in_the_folder_says_it_is_warm() {
    let case = Case::new("ran-warm");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let json = case.json(&commit, &json!({}));
    assert!(preflight_says_new(&json), "no command has started in the folder yet");

    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());

    assert_eq!(status, 0, "{said:?}");
    let text = fs::read_to_string(crate::command::ran_record(&case.work())).expect("the run wrote the ran record");
    assert!(
        text.ends_with('Z') && text.len() == "2026-01-01T00:00:00.0000000Z".len(),
        "the UTC start: {text:?}"
    );
    assert!(!preflight_says_new(&json), "a command started in the folder");
}

#[test]
fn a_folder_at_the_ran_record_s_name_reads_as_new() {
    let case = Case::new("ran-folder");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let json = case.json(&commit, &json!({}));
    case.laid_out(&commit);
    let record = crate::command::ran_record(&case.work());
    fs::create_dir(&record).expect("a folder takes the record's name");

    assert!(preflight_says_new(&json), "only a plain file counts as ran");
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 0, "the folder refuses no run: {said:?}");
    fs::write(format!("{}.layout", case.work()), "changing").expect("the layout record is written");
    let (status, said) = ran(&json);
    assert_eq!(status, 0, "nor a run that clears the work folder: {said:?}");
    assert!(!Path::new(&record).exists(), "the clear removed the folder");
}

#[test]
fn a_relaid_folder_loses_its_ran_record() {
    let case = Case::new("relaid-ran");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let json = case.json(&commit, &json!({}));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 0, "{said:?}");
    let record = crate::command::ran_record(&case.work());
    assert!(Path::new(&record).is_file(), "{said:?}");
    fs::write(format!("{}.layout", case.work()), "changing").expect("the layout record is written");

    // Laid out again with no command run, so nothing writes the record after the clear.
    let (status, said) = ran(&json);

    assert_eq!(status, 0, "{said:?}");
    assert!(!Path::new(&record).exists(), "the clear removed the ran record");
    assert!(preflight_says_new(&json), "no command has started in the cleared folder");
}

#[test]
fn a_folder_at_the_warm_tools_or_packages_record_of_an_interrupted_command_is_refused_layout() {
    for suffix in [".warm", ".tools", ".packages"] {
        let case = Case::new("record-folder");
        let commit = case.snapshot(&[("a.txt", "a\n")]);
        case.laid_out(&commit);
        fs::write(format!("{}.command", case.work()), "x").expect("the interrupted-command record is written");
        let record = format!("{}{suffix}", case.work());
        fs::create_dir(&record).expect("a folder takes the record's name");

        let (status, said) = ran(&case.json(&commit, &json!({})));

        assert_eq!(status, REFUSED_STATUS, "{suffix}: {said:?}");
        let start = layout_line("repo", &format!("cannot remove {record}: "));
        assert!(said.len() == 2 && said[1].starts_with(&start), "{suffix}: {said:?}");
        assert_eq!(said[0], refused_line(NONCE, Refusal::Layout));
    }
}

#[test]
fn a_folder_at_the_interrupted_command_record_is_refused_layout_with_no_started_line() {
    let case = Case::new("command-folder");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let record = format!("{}.command", case.work());
    fs::create_dir(&record).expect("a folder takes the record's name");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, layout_refusal(&format!("{record} is a link or not a file")));
    assert!(Path::new(&record).is_dir(), "the folder is left");
}

#[test]
fn a_link_or_a_file_at_the_work_folder_fails_the_run_with_the_folder_line() {
    for linked in [true, false] {
        let case = Case::new("work-flaw");
        let commit = case.snapshot(&[("a.txt", "a\n")]);
        if linked {
            let target = format!("{}/elsewhere", case.root());
            fs::create_dir(&target).expect("the link's target is made");
            symlink(&target, case.work()).expect("the link is made");
        } else {
            fs::write(case.work(), "kept\n").expect("a file takes the work folder's name");
        }

        let (status, said) = ran(&case.json(&commit, &json!({})));

        let why = if linked { "it is a symbolic link" } else { "it is not a folder" };
        assert_eq!(status, 1, "{said:?}");
        assert_eq!(said, [format!("gate: remote could not create the folder {}: {why}", case.work())]);
    }
}

#[test]
fn each_git_step_of_a_run_is_given_the_windows_box_s_bound_class_and_no_record_is_left() {
    let case = Case::new("classes");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let _ = test_limit::classes();

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    let classes = test_limit::classes();
    let of = |class: GitClass| -> Vec<String> {
        classes
            .iter()
            .filter(|(_, given)| *given == class)
            .map(|(step, _)| step.clone())
            .collect()
    };
    assert_eq!(of(GitClass::Long), ["fetch", "checkout", "clean"]);
    assert_eq!(
        of(GitClass::Short),
        [
            "git init",
            "git config remote.origin.url",
            "git remote add",
            "git config core.autocrlf",
            "git config core.eol",
            "cat-file",
            "lfs listing",
            "back ref reset"
        ]
    );
    assert!(!Path::new(&record_of(&case)).exists(), "each step's group record is removed");
}

#[test]
fn a_run_finding_an_earlier_run_s_group_still_running_is_refused_busy_and_leaves_it_and_its_locks() {
    let case = Case::new("earlier-live");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let mut child = sleeping_group();
    let record = record_of(&case);
    fs::write(&record, live_record_text(&format!("gate-remote-{KEY}-ffffffffffff"), child.id())).expect("the record is written");
    let index_lock = format!("{}/.git/index.lock", case.work());
    fs::write(&index_lock, "").expect("the earlier git's lock is planted");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    let alive = child.try_wait().expect("the sleep is looked at").is_none();
    // Best effort: the sleep is this case's own.
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, [refused_line(NONCE, Refusal::Busy), busy_line(KEY)]);
    assert!(alive, "the earlier group is never signalled");
    assert!(Path::new(&index_lock).exists(), "its git's lock file is not swept");
    assert!(Path::new(&record).exists(), "its record stands");
}

#[test]
fn a_record_naming_a_group_with_no_process_left_is_removed_and_the_run_goes_on() {
    let case = Case::new("earlier-dead");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let mut child = sleeping_group();
    let group = i32::try_from(child.id()).expect("a pid is a pid_t");
    child.kill().expect("the sleep is killed");
    child.wait().expect("the sleep is reaped");
    // SAFETY: signal 0 only asks whether the group exists; it touches no memory.
    assert!(unsafe { libc::killpg(group, 0) } != 0, "the group is gone");
    let record = record_of(&case);
    fs::write(
        &record,
        job_record_text(&format!("gate-remote-{KEY}-ffffffffffff"), group, own_session(), (1, 0)),
    )
    .expect("the record is written");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    assert_eq!(status, 0, "{said:?}");
    assert_eq!(case.head(), commit);
    assert!(!Path::new(&record).exists(), "the stale record is removed");
}

#[cfg(target_os = "macos")]
#[test]
fn a_record_whose_group_id_is_a_process_with_another_start_is_removed_and_the_process_left_alone() {
    let case = Case::new("earlier-restarted");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let mut child = sleeping_group();
    let pid = i32::try_from(child.id()).expect("a pid is a pid_t");
    let (seconds, micros) = start_of(pid).expect("the sleep's start is read");
    let record = record_of(&case);
    // The process with the recorded id started a second after the recorded leader: a pid reused since.
    let text = job_record_text(&format!("gate-remote-{KEY}-ffffffffffff"), pid, own_session(), (seconds - 1, micros));
    fs::write(&record, text).expect("the record is written");

    let (status, said) = ran(&case.json(&commit, &json!({})));

    let alive = child.try_wait().expect("the sleep is looked at").is_none();
    // Best effort: the sleep is this case's own.
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(status, 0, "{said:?}");
    assert!(alive, "the process the stale record's id now names is never signalled");
    assert!(!Path::new(&record).exists(), "the stale record is removed");
}

/// Writes the group record of the case naming `group` in this process's session, as an older box's git step wrote
/// it, naming no leader start, its time set `back` before now.
fn record_written_back(case: &Case, group: u32, back: Duration) -> String {
    let record = record_of(case);
    let session = own_session();
    fs::write(&record, format!("gate-remote-{KEY}-ffffffffffff\n{group}\n{session}\n")).expect("the record is written");
    let file = fs::File::options().write(true).open(&record).expect("the record opens");
    file.set_modified(SystemTime::now() - back).expect("the record's time is set");
    record
}

#[test]
fn a_record_whose_group_id_is_a_process_started_after_it_was_written_is_removed_and_the_process_left_alone() {
    let case = Case::new("earlier-reused");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let mut child = sleeping_group();
    // The record is older than the process its id now names: a pid reused since the record was written.
    let record = record_written_back(&case, child.id(), Duration::from_secs(120));

    let (status, said) = ran(&case.json(&commit, &json!({})));

    let alive = child.try_wait().expect("the sleep is looked at").is_none();
    // Best effort: the sleep is this case's own.
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(status, 0, "{said:?}");
    assert!(alive, "the process the stale record names is never signalled");
    assert!(!Path::new(&record).exists(), "the stale record is removed");
}

/// A shell leading a group of its own that leaves a `sleep 600` in it and exits, reaped: the sleep's pid.
#[expect(
    clippy::disallowed_methods,
    reason = "the spawn lock is the Windows gate's; this test stands in for an earlier run's git"
)]
fn group_without_its_leader() -> (u32, i32) {
    let shell = Command::new("/bin/sh")
        .args(["-c", "sleep 600 >/dev/null 2>&1 & echo $!"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("sh starts");
    let group = shell.id();
    let said = shell.wait_with_output().expect("sh is reaped");
    let member = String::from_utf8_lossy(&said.stdout).trim().parse().expect("the sleep's pid is said");
    (group, member)
}

#[test]
fn a_record_whose_group_lost_its_leader_but_keeps_a_member_is_refused_busy() {
    let case = Case::new("earlier-leaderless");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    case.laid_out(&commit);
    let (group, member) = group_without_its_leader();
    let record = record_written_back(&case, group, Duration::ZERO);

    let (status, said) = ran(&case.json(&commit, &json!({})));

    // SAFETY: `member` is the sleep this case started; the kill only ends it.
    let alive = unsafe { libc::kill(member, 0) } == 0;
    // SAFETY: as above.
    unsafe {
        libc::kill(member, libc::SIGKILL);
    }
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said, [refused_line(NONCE, Refusal::Busy), busy_line(KEY)]);
    assert!(alive, "the group's member is never signalled");
    assert!(Path::new(&record).exists(), "its record stands");
}

#[test]
fn a_malformed_record_is_removed_and_a_folder_at_its_name_refused_layout() {
    let case = Case::new("earlier-malformed");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let record = record_of(&case);
    fs::write(&record, "not a record").expect("the record is written");
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, 0, "{said:?}");
    assert!(!Path::new(&record).exists());

    fs::create_dir(&record).expect("a folder takes the record's name");
    let (status, said) = ran(&case.json(&commit, &json!({})));
    assert_eq!(status, REFUSED_STATUS, "{said:?}");
    assert_eq!(said[0], refused_line(NONCE, Refusal::Layout));
}

#[test]
fn a_malformed_outputs_glob_is_a_usage_error_before_any_unbuilt_refusal() {
    let case = Case::new("outputs-shape");
    for (outputs, line) in [
        (json!([""]), "gate: box payload Outputs holds an empty glob"),
        (json!(["a[b"]), "gate: box payload Outputs glob 'a[b' holds '[' or ']'"),
        (json!("bin"), "gate: box payload Outputs is not a list of texts"),
    ] {
        let extra = json!({ "Outputs": outputs, "Desktop": true, "DesktopWait": 60, "LfsDigest": DIGEST });
        let (status, said) = ran(&case.json(&"a".repeat(40), &extra));
        assert_eq!(status, 2, "{line}: {said:?}");
        assert_eq!(said, [line]);
    }
}
