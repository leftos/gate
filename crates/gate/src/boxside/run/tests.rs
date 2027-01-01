//! Tests of the box run in its work folder: its command environment and program, its records and budgets, and its payload.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;

use super::launching::resumed;
use super::{
    BackGit, Beat, CLOSED_STATUS, DesktopTake, GIT_CONFIG_COUNT, GODOT_PATH, Look, Of, One, PATH_VARIABLE, Payload, Request, SHARING_VIOLATION,
    STARTING_COMMAND, StopSignal, UE_ROOT, WorkGit, before_the_job, client_gone, command_record, command_spent, command_variables, gap_spent,
    handed_job, is_cut, look, prepared, ran_record, remaining_budget, resolved_command, with_git_bin_first, with_path_first, with_safe_directory,
    with_unreal, without_engine, written_retrying,
};
use gate_args::{BoxSeams, EnvRefusal, env_refusal};
use gate_win32::{EnvironmentBlock, Job, Launch, LaunchOutput, StoppableProcess};
use gate_wire::{EngineKind, engine_env_name_refused};

use crate::boxside::forward::{ClientGone, OutputLock};
use crate::console::Console;
use crate::environment::{BOX_EXE_VARIABLE, BOX_JOB_VARIABLE, Variables};

#[test]
fn a_run_is_cut_when_its_client_went_or_its_stop_reads_set_and_never_when_the_stop_cannot_be_read() {
    let unread = || Err(io::Error::other("the signal cannot be read"));
    assert!(is_cut(true, Ok(false)), "a gone client");
    assert!(is_cut(false, Ok(true)), "a stop");
    assert!(!is_cut(false, Ok(false)), "neither");
    assert!(!is_cut(false, unread()), "an unread signal is no stop");
    assert!(is_cut(true, unread()), "a gone client, the signal unread");
}

#[test]
fn a_warm_up_budget_left_is_rounded_up_to_whole_seconds() {
    assert_eq!(remaining_budget(10, 0.0), Some(10), "nothing spent");
    assert_eq!(remaining_budget(10, 2.5), Some(8), "7.5 s left round up");
    assert_eq!(remaining_budget(10, 3.0), Some(7), "whole seconds stay as they are");
    assert_eq!(remaining_budget(10, 9.999), Some(1), "a sliver left is at least 1 s");
}

#[test]
fn a_warm_up_budget_spent_leaves_none() {
    assert_eq!(remaining_budget(10, 10.0), None, "spent exactly");
    assert_eq!(remaining_budget(10, 12.25), None, "overspent by the last command's drain");
}

#[test]
fn a_command_spends_its_adjusted_seconds_or_its_wall_time_once_the_sampler_failed() {
    let wall = Duration::from_millis(4_500);
    assert!(
        (command_spent(Some(1.25), wall) - 1.25).abs() < 1e-9,
        "adjusted seconds above a fifth of the wall time"
    );
    assert!(
        (command_spent(Some(0.5), wall) - 0.9).abs() < 1e-9,
        "a fifth of the wall time above the adjusted seconds"
    );
    assert!((command_spent(None, wall) - 4.5).abs() < 1e-9, "the wall time once the clock stopped");
    assert_eq!(
        remaining_budget(5, command_spent(None, wall)),
        Some(1),
        "the wall time runs the budget down"
    );
}

#[test]
fn a_wait_between_commands_spends_a_fifth_of_its_wall_time() {
    assert!((gap_spent(Duration::from_millis(4_500)) - 0.9).abs() < 1e-9, "a fifth");
    assert!(gap_spent(Duration::ZERO).abs() < 1e-9, "no wait spends nothing");
}

/// A scratch record path for the test `test`, its folder made and no record in it.
#[expect(clippy::expect_used, reason = "a test that cannot make its folder must fail loudly")]
fn scratch_record(test: &str) -> PathBuf {
    let folder = crate::test_support::temp_dir().join(format!("gate-run-{}-{test}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).expect("the scratch folder can be made");
    folder.join("k.warm")
}

/// `path` opened as a preflight reads a warm record: sharing reading, writing and deletion.
#[expect(clippy::expect_used, reason = "a test that cannot make its record must fail loudly")]
fn held_open(path: &Path) -> File {
    fs::write(path, "old").expect("the record can be made");
    OpenOptions::new()
        .read(true)
        .share_mode(gate_win32::Share::All.mode())
        .open(path)
        .expect("the record can be opened")
}

#[test]
fn the_warm_record_write_waits_out_a_reader_that_holds_it() {
    let record = scratch_record("warm-retry");
    let mut reader = Some(held_open(&record));
    let mut waits = 0;

    let written = written_retrying(&record.to_string_lossy(), "hash", || {
        waits += 1;
        reader = None;
    });

    assert!(written.is_ok(), "{written:?}");
    assert!(reader.is_none(), "the reader was let go");
    assert_eq!(waits, 1, "one wait, then the reader is gone");
    assert_eq!(fs::read_to_string(&record).ok().as_deref(), Some("hash"));
}

#[test]
fn the_warm_record_write_gives_up_after_ten_waits() {
    let record = scratch_record("warm-retry-give-up");
    let _reader = held_open(&record);
    let mut waits = 0;

    let written = written_retrying(&record.to_string_lossy(), "hash", || waits += 1);

    assert_eq!(
        written.map_err(|error| error.raw_os_error()),
        Err(Some(SHARING_VIOLATION)),
        "a sharing violation"
    );
    assert_eq!(waits, 10, "ten waits between eleven tries");
}

const JOB: &str = r"Local\gate-job-k-0001";

#[test]
fn a_client_gone_line_names_its_git_step_once() {
    let gone = |step: &str| client_gone(step).line;
    assert_eq!(gone("git init"), "gate: remote the client closed the connection during git init");
    assert_eq!(
        gone("git config core.autocrlf for lib"),
        "gate: remote the client closed the connection during git config core.autocrlf for lib"
    );
    assert_eq!(gone("fetch lib"), "gate: remote the client closed the connection during git fetch lib");
    assert_eq!(client_gone("git init").status, CLOSED_STATUS);
}

/// The box's environment with `GIT_CONFIG_COUNT` set to `count`.
fn counted(count: &str) -> Variables {
    Variables::from_process().with(GIT_CONFIG_COUNT, count)
}

/// The count, key and value `with_safe_directory` leaves at `index` over a `GIT_CONFIG_COUNT` of `count`.
fn entry_over(count: &str, index: u32) -> [Option<String>; 3] {
    let variables = with_safe_directory(counted(count));
    let read = |name: &str| variables.get(name).map(|value| value.to_string_lossy().into_owned());
    [
        read(GIT_CONFIG_COUNT),
        read(&format!("GIT_CONFIG_KEY_{index}")),
        read(&format!("GIT_CONFIG_VALUE_{index}")),
    ]
}

/// The entry `with_safe_directory` adds at `index`, the count then being `count`.
fn safe_directory_at(count: &str) -> [Option<String>; 3] {
    [Some(count.to_owned()), Some("safe.directory".to_owned()), Some("*".to_owned())]
}

#[test]
fn safe_directory_takes_index_0_over_an_empty_count() {
    assert_eq!(entry_over("", 0), safe_directory_at("1"));
}

#[test]
fn safe_directory_takes_the_index_a_count_after_leading_whitespace_holds() {
    assert_eq!(entry_over(" 2", 2), safe_directory_at("3"));
}

#[test]
#[expect(clippy::expect_used, reason = "an environment whose block cannot be built must fail the case loudly")]
fn safe_directory_leaves_the_environment_unchanged_over_a_count_git_refuses() {
    for count in [" ", "x", "2x", "2147483648"] {
        let unchanged = format!("{:?}", counted(count).block().expect("the block is built"));
        let after = format!("{:?}", with_safe_directory(counted(count)).block().expect("the block is built"));
        assert_eq!(after, unchanged, "{count:?}");
    }
}

/// The line for a stop signal of [`JOB`] whose wait failed with `the wait failed`.
fn unread() -> String {
    format!("gate: remote cannot read the stop signal of job {JOB}: the wait failed; starting the command")
}

#[test]
fn launch_sees_a_set_stop_signal_as_a_stop() {
    assert_eq!(look(|| Ok(true), JOB, STARTING_COMMAND), Look::Stopped);
}

#[test]
fn launch_sees_an_unset_stop_signal_as_no_stop() {
    assert_eq!(look(|| Ok(false), JOB, STARTING_COMMAND), Look::Go(None));
}

#[test]
fn launch_that_cannot_read_the_stop_signal_starts_the_command_and_returns_the_line_unsaid() {
    assert_eq!(
        look(|| Err(io::Error::other("the wait failed")), JOB, STARTING_COMMAND),
        Look::Go(Some(unread()))
    );
}

/// Each git step of a run looks at the stop signal through a signal of its own that shares the run's flag: one
/// that cannot be read is said by the first look, and by no later step's.
#[test]
#[expect(clippy::expect_used, reason = "an event the case cannot make must fail it loudly")]
fn an_unreadable_stop_signal_is_said_once_across_the_run_s_git_steps() {
    let event =
        gate_win32::NamedEvent::create_new_manual(&format!(r"Local\gate-test-unread-stop-{}", std::process::id())).expect("the case's event is made");
    let unread_said = Rc::new(Cell::new(false));
    let unreadable = || Err(io::Error::other("the wait failed"));
    let (fetch, checkout) = (
        StopSignal::sharing(&event, JOB, &unread_said),
        StopSignal::sharing(&event, JOB, &unread_said),
    );

    assert_eq!(fetch.looked(unreadable(), STARTING_COMMAND), Look::Go(Some(unread())));
    assert_eq!(fetch.looked(unreadable(), STARTING_COMMAND), Look::Go(None), "said once by its step");
    assert_eq!(checkout.looked(unreadable(), STARTING_COMMAND), Look::Go(None), "and by no later step");
}

#[test]
fn run_stopped_before_its_job_exists_says_so_and_fails() {
    let mut console = Console::new();
    assert_eq!(
        before_the_job(look(|| Ok(true), JOB, STARTING_COMMAND), JOB, &OutputLock::default(), &mut console),
        Err(1)
    );
    assert_eq!(
        console.take_notes(),
        [format!(
            "gate: the gate failed while running the command: the job {JOB} was stopped before the command started"
        )]
    );
}

#[test]
fn run_not_stopped_before_its_job_exists_goes_on_and_says_nothing() {
    let mut console = Console::new();
    assert_eq!(
        before_the_job(look(|| Ok(false), JOB, STARTING_COMMAND), JOB, &OutputLock::default(), &mut console),
        Ok(())
    );
    assert!(console.take_notes().is_empty(), "nothing is said");
}

#[test]
fn run_that_cannot_read_the_stop_signal_before_its_job_exists_says_so_and_goes_on() {
    let mut console = Console::new();
    let seen = look(|| Err(io::Error::other("the wait failed")), JOB, STARTING_COMMAND);
    assert_eq!(before_the_job(seen, JOB, &OutputLock::default(), &mut console), Ok(()));
    assert_eq!(console.take_notes(), [unread()]);
}

/// A payload of a run of one repo as `gate box run` reads it, with the object `desktop`'s keys, `Desktop` and
/// `DesktopWait`, merged in; every other key is the least `Request::read` accepts.
#[expect(clippy::expect_used, reason = "a payload the box cannot decode must fail the case loudly")]
fn run_payload(desktop: &serde_json::Value) -> Payload {
    let mut json = json!({
        "Snapshot": "0123456789abcdef0123456789abcdef01234567",
        "Key": "app-1a2b3c4d",
        "Work": r"C:\gate-remote\work\app-1a2b3c4d",
        "OutputFolder": r"C:\gate-remote\outputs",
        "Bare": r"C:\gate-remote\app.git",
        "Lock": r"C:\gate-remote\work\app-1a2b3c4d.lock",
        "Index": r"C:\gate-remote\work\app-1a2b3c4d.index",
        "Job": r"Local\gate-remote-app-1a2b3c4d-0123456789ab",
        "Nonce": "0123456789abcdef0123456789abcdef",
        "Command": ["cmd"],
    });
    if let Some(keys) = desktop.as_object() {
        for (key, value) in keys {
            json[key] = value.clone();
        }
    }
    Payload::decode(&STANDARD.encode(json.to_string()), gate_wire::PathForm::Windows).expect("the payload decodes")
}

#[test]
#[expect(clippy::expect_used, reason = "a payload the box cannot read must fail the case loudly")]
fn desktop_true_without_a_wait_is_refused() {
    let asking = run_payload(&json!({ "Desktop": true }));
    assert_eq!(Request::read(&asking).err(), Some("gate: box payload lacks DesktopWait".to_owned()));

    let not_a_bool = run_payload(&json!({ "Desktop": "yes" }));
    assert_eq!(
        Request::read(&not_a_bool).err(),
        Some("gate: box payload Desktop is not true or false".to_owned())
    );

    let waited = run_payload(&json!({ "Desktop": true, "DesktopWait": 30 }));
    let request = Request::read(&waited).expect("a run of the builder's desktop is read");
    assert_eq!(
        request.desktop,
        Some(DesktopTake::Locked { wait: 30 }),
        "a locked run of the builder's desktop, with the whole seconds it gives"
    );

    let session = run_payload(&json!({ "Desktop": true, "DesktopWait": 30, "DesktopSession": true }));
    let request = Request::read(&session).expect("a session run of the builder's desktop is read");
    assert_eq!(
        request.desktop,
        Some(DesktopTake::Session { hidden: false }),
        "a session run takes no lock"
    );

    let ignored = run_payload(&json!({ "DesktopWait": "30" }));
    let request = Request::read(&ignored).expect("a run that asks for no desktop is read");
    assert_eq!(
        request.desktop, None,
        "the payload asks for no desktop, and a wait no run asks for is ignored"
    );
}

#[test]
#[expect(clippy::expect_used, reason = "a payload the box cannot read must fail the case loudly")]
fn a_hidden_session_run_is_read_as_a_hidden_session() {
    let hidden = run_payload(&json!({ "Desktop": true, "DesktopWait": 30, "DesktopSession": true, "DesktopHidden": true }));
    let request = Request::read(&hidden).expect("a hidden run of the builder's desktop is read");
    assert_eq!(
        request.desktop,
        Some(DesktopTake::Session { hidden: true }),
        "a hidden run is a session run on a desktop of its own"
    );

    let shown = run_payload(&json!({ "Desktop": true, "DesktopWait": 30, "DesktopSession": true, "DesktopHidden": false }));
    let request = Request::read(&shown).expect("a session run that is not hidden is read");
    assert_eq!(request.desktop, Some(DesktopTake::Session { hidden: false }));

    let locked = run_payload(&json!({ "Desktop": true, "DesktopWait": 30, "DesktopHidden": true }));
    assert_eq!(
        Request::read(&locked).err(),
        Some("gate: box payload DesktopHidden needs DesktopSession".to_owned()),
        "a locked run is never hidden"
    );
}

#[test]
fn a_warm_up_that_asks_for_the_desktop_is_refused() {
    let warm = json!({
        "Command": null,
        "WarmCommands": [["cmd"]],
        "WarmHash": "5f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0",
        "Timeout": 600,
    });
    let mut asking = warm.clone();
    asking["Desktop"] = json!(true);
    asking["DesktopWait"] = json!(30);
    assert_eq!(
        Request::read(&run_payload(&asking)).err(),
        Some("gate: box payload asks a warm-up for the desktop".to_owned())
    );

    let mut not_asking = warm;
    not_asking["Desktop"] = json!(false);
    assert_eq!(
        Request::read(&run_payload(&not_asking)).err(),
        None,
        "a warm-up of the box's own session is read"
    );
}

#[test]
fn a_cross_build_is_refused_and_a_malformed_one_with_its_usage_line() {
    let cross = run_payload(&json!({ "Outputs": ["**/bin/**"], "CrossBuild": { "Rid": "win-x64", "Words": ["dotnet", "build"] } }));
    assert_eq!(
        Request::read(&cross).err(),
        Some("gate: box payload CrossBuild is a macOS builder's key; this box cannot cross-build".to_owned())
    );
    let unasked = run_payload(&json!({ "CrossBuild": { "Rid": "win-x64", "Words": ["dotnet", "build"] } }));
    assert_eq!(
        Request::read(&unasked).err(),
        Some("gate: box payload CrossBuild needs Outputs".to_owned())
    );
    let malformed = run_payload(&json!({ "CrossBuild": "win-x64" }));
    assert_eq!(
        Request::read(&malformed).err(),
        Some("gate: box payload CrossBuild is not an object".to_owned())
    );
    assert_eq!(
        Request::read(&run_payload(&json!({ "CrossBuild": null }))).err(),
        None,
        "a null CrossBuild asks for none"
    );
}

#[test]
fn caller_pairs_never_undo_the_gates_own_settings() {
    // A payload cannot reach this: the box refuses a name the gate sets. The caller's pairs stand before every
    // setting the chain applies, so a reordering inside it is what this test would catch.
    let caller = [
        ("MSBUILDUSESERVER".to_owned(), "1".to_owned()),
        ("DOTNET_CLI_USE_MSBUILD_SERVER".to_owned(), "1".to_owned()),
        ("MSBUILDDISABLENODEREUSE".to_owned(), "0".to_owned()),
        ("_MSPDBSRV_ENDPOINT_".to_owned(), "theirs".to_owned()),
        ("Logging__EventLog__LogLevel__Default".to_owned(), "Warning".to_owned()),
    ];

    let variables = command_variables(&caller, &[], "gate-box-ab", RUN_JOB, Path::new(BOX_IMAGE));

    assert_eq!(variables.get("MSBUILDUSESERVER"), Some(OsStr::new("0")), "the gate's value wins");
    assert_eq!(variables.get("DOTNET_CLI_USE_MSBUILD_SERVER"), Some(OsStr::new("0")));
    assert_eq!(variables.get("MSBUILDDISABLENODEREUSE"), Some(OsStr::new("1")), "node reuse is off");
    assert_eq!(variables.get("SharedCompilationId"), Some(OsStr::new("gate-box-ab")), "the run's own id");
    assert_eq!(
        variables.get("_MSPDBSRV_ENDPOINT_"),
        Some(OsStr::new("gate-box-ab")),
        "the run's own endpoint"
    );
    assert_eq!(variables.get("Logging__EventLog__LogLevel__Default"), Some(OsStr::new("None")));
}

/// The job a payload names and the box's own image, as these cases give them to [`command_variables`].
const RUN_JOB: &str = r"Local\gate-remote-k-ab12cd34ef56";
const BOX_IMAGE: &str = r"C:\Program Files\gate\bin\gate.exe";

#[test]
fn command_variables_tell_the_command_the_box_s_exe_and_its_job_verbatim() {
    let variables = command_variables(&[], &[], "gate-box-ab", RUN_JOB, Path::new(BOX_IMAGE));

    assert_eq!(
        variables.get(BOX_JOB_VARIABLE),
        Some(OsStr::new(RUN_JOB)),
        "the job's name as the payload gave it"
    );
    assert_eq!(variables.get(BOX_EXE_VARIABLE), Some(OsStr::new(BOX_IMAGE)), "the box's own image");
}

#[test]
fn command_variables_hand_a_session_0_box_s_job_by_its_global_name() {
    assert_eq!(
        handed_job(RUN_JOB, Ok(0)),
        r"Global\gate-remote-k-ab12cd34ef56",
        "session 0's Local\\ is Global\\"
    );
    assert_eq!(handed_job(RUN_JOB, Ok(2)), RUN_JOB, "another session's own Local\\");
    assert_eq!(
        handed_job(RUN_JOB, Err(io::Error::other("no session"))),
        RUN_JOB,
        "a session that cannot be read"
    );
    assert_eq!(
        handed_job(r"Global\gate-remote-k-ab12cd34ef56", Ok(0)),
        r"Global\gate-remote-k-ab12cd34ef56",
        "a name of another namespace as it is"
    );
}

#[test]
fn command_variables_keep_the_box_names_over_a_caller_pair_the_box_refuses_first() {
    for name in [BOX_JOB_VARIABLE, BOX_EXE_VARIABLE, "gate_box_job", "Gate_Box_Exe"] {
        assert_eq!(
            env_refusal(name, "forged"),
            Some(EnvRefusal::GateName),
            "the box refuses a payload's {name} before any command is composed"
        );
        // Composed anyway, as an inherited value stands where a caller's pair would.
        let caller = [(name.to_owned(), "forged".to_owned())];

        let variables = command_variables(&caller, &[], "gate-box-ab", RUN_JOB, Path::new(BOX_IMAGE));

        assert_eq!(variables.get(BOX_JOB_VARIABLE), Some(OsStr::new(RUN_JOB)), "{name}");
        assert_eq!(variables.get(BOX_EXE_VARIABLE), Some(OsStr::new(BOX_IMAGE)), "{name}");
    }
}

#[test]
fn caller_git_config_entries_come_before_the_gates_safe_directory() {
    // A payload cannot reach this: the box refuses a `GIT_CONFIG_COUNT` a caller gives. An inherited count is what
    // the box composes over, and the caller's pair stands exactly where an inherited one does.
    let caller = [("GIT_CONFIG_COUNT".to_owned(), "9".to_owned())];

    let variables = command_variables(&caller, &[], "gate-box-ab", RUN_JOB, Path::new(BOX_IMAGE));

    assert_eq!(
        variables.get(GIT_CONFIG_COUNT),
        Some(OsStr::new("10")),
        "the gate's entry takes the index after the caller's entries"
    );
    assert_eq!(variables.get("GIT_CONFIG_KEY_9"), Some(OsStr::new("safe.directory")));
    assert_eq!(variables.get("GIT_CONFIG_VALUE_9"), Some(OsStr::new("*")));
}

/// No variable the box sets on a command can be a manifest `[env]` name, so none of the gate's settings can be undone
/// by one: every name the command's environment sets over the box's own ([`command_variables`],
/// [`with_git_bin_first`], [`resolved_command`], [`with_unreal`]) is refused by [`engine_env_name_refused`].
#[test]
fn every_variable_the_box_sets_on_a_command_is_refused_as_an_engine_env_name() {
    let caller = vec![("ZZ_CALLER".to_owned(), "1".to_owned())];
    let variables = command_variables(&caller, &[], "gate-box-ab", RUN_JOB, Path::new(BOX_IMAGE));
    let variables = with_path_first(with_git_bin_first(variables, &[]), Path::new(r"C:\gate-guard\bin"));
    let place = std::env::temp_dir();
    let (variables, _) = resolved_command(Some("4.7.2"), "tool.exe", variables.with("GATE_GODOT_ROOT", r"C:\gate-guard"), &place);
    let engine = Ok(Some(PathBuf::from(r"C:\gate-guard\UE_5.8")));
    let named = with_unreal(&engine, &[], variables).map(|variables| variables.names());
    assert!(named.is_ok(), "an engine that resolved sets its variables");

    let inherited = Variables::from_process();
    let set: Vec<String> = named
        .unwrap_or_default()
        .into_iter()
        .filter(|(name, value)| inherited.get(name).is_none_or(|was| was != OsStr::new(value)))
        .map(|(name, _)| name)
        .filter(|name| name != "ZZ_CALLER")
        .collect();

    assert!(set.iter().any(|name| name == UE_ROOT), "the guard sees what the gate sets: {set:?}");
    for name in set.iter().map(String::as_str).chain([GODOT_PATH, UE_ROOT, PATH_VARIABLE]) {
        assert!(
            engine_env_name_refused(name),
            "{name} is set by the gate but not refused as an [env] name"
        );
    }
}

/// The base every process the box starts for a run's repo gets holds no `UE_ROOT` the box inherited, nor a value
/// of a name the run's `EngineEnv` gives.
#[test]
fn the_box_s_base_environment_holds_no_ue_root() {
    let inherited = Variables::from_process()
        .with("UE_ROOT", r"C:\stale\UE_5.0")
        .with("UE_MCP_TEST_ENGINE_ROOT", r"C:\stale\engine")
        .with("ZZ_BLENDER_EXE", r"C:\stale\blender.exe")
        .with("ZZ_KEPT", "1");

    let base = without_engine(
        inherited,
        &[
            ("ue_mcp_test_engine_root".to_owned(), EngineKind::Unreal),
            ("ZZ_BLENDER_EXE".to_owned(), EngineKind::Blender),
        ],
    );

    assert_eq!(base.get("UE_ROOT"), None);
    assert_eq!(base.get("UE_MCP_TEST_ENGINE_ROOT"), None, "removed in any ASCII case");
    assert_eq!(base.get("ZZ_BLENDER_EXE"), None, "a blender name is removed too");
    assert_eq!(base.get("ZZ_KEPT"), Some(OsStr::new("1")), "the rest is kept");
}

/// The `PATH` entries of `variables`, as the environment block a command is created with carries them, whatever the
/// name's case.
#[expect(clippy::expect_used, reason = "an environment block the case builds must fail it loudly")]
fn path_entries(variables: &Variables) -> Vec<String> {
    let block = variables.block().expect("the environment block is built");
    String::from_utf16_lossy(block.as_wide())
        .split('\0')
        .filter(|entry| entry.split('=').next().is_some_and(|name| name.eq_ignore_ascii_case("PATH")))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_path_first_prepend_sets_a_path_when_there_is_none() {
    let variables = with_path_first(Variables::from_process().without("PATH"), Path::new(r"C:\Git\bin"));

    assert_eq!(path_entries(&variables), [r"PATH=C:\Git\bin"]);
}

#[test]
fn a_path_first_prepend_replaces_a_path_spelled_another_way() {
    let variables = Variables::from_process().without("PATH").with("Path", r"C:\a;C:\b");

    let variables = with_path_first(variables, Path::new(r"C:\Git\bin"));

    assert_eq!(
        path_entries(&variables),
        [r"PATH=C:\Git\bin;C:\a;C:\b"],
        "one entry, whatever its name's case"
    );
}

#[test]
fn a_path_first_prepend_leaves_a_bin_already_first() {
    let variables = Variables::from_process().without("PATH").with("PATH", r"C:\Git\bin;C:\a");

    let variables = with_path_first(variables, Path::new(r"C:\Git\bin"));

    assert_eq!(path_entries(&variables), [r"PATH=C:\Git\bin;C:\a"]);
}

#[test]
fn a_path_first_prepend_sets_an_empty_path_to_the_bin() {
    let variables = Variables::from_process().without("PATH").with("PATH", "");

    let variables = with_path_first(variables, Path::new(r"C:\Git\bin"));

    assert_eq!(path_entries(&variables), [r"PATH=C:\Git\bin"], "never the bin and an empty entry");
}

#[test]
fn a_path_first_prepend_refuses_a_folder_that_would_split_or_quote_the_value() {
    for folder in [r"C:\Git;bin", r#"C:\Git"bin"#] {
        let variables = Variables::from_process().without("PATH").with("PATH", r"C:\a;C:\b");

        let variables = with_path_first(variables, Path::new(folder));

        assert_eq!(path_entries(&variables), [r"PATH=C:\a;C:\b"], "{folder}");
    }
}

#[test]
fn a_path_first_prepend_leaves_a_folder_that_is_not_unicode_alone() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt as _;

    let mut wide: Vec<u16> = r"C:\Git".encode_utf16().collect();
    wide.push(0xd800);
    let folder = PathBuf::from(OsString::from_wide(&wide));
    let variables = Variables::from_process().without("PATH").with("PATH", r"C:\a");

    let variables = with_path_first(variables, &folder);

    assert_eq!(path_entries(&variables), [r"PATH=C:\a"]);
}

#[test]
fn a_command_is_a_wsl_one_by_its_first_word_alone() {
    let place = std::env::temp_dir();
    let rows: [(&[&str], bool); 6] = [
        (&["wsl", "-d", "Ubuntu"], true),
        (&[r"C:\Windows\System32\wsl.exe", "-d", "Ubuntu"], true),
        (&["WSL.EXE"], true),
        (&["pwsh", "-c", "wsl"], false),
        (&["wslconfig", "/l"], false),
        (&[], false),
    ];
    for (words, wsl) in rows {
        let words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        let one = One {
            words: &words,
            place: &place,
            timeout: None,
            of: Of::Run,
            recorded: false,
        };
        assert_eq!(one.wsl(), wsl, "{words:?}");
    }
}

/// Every git call the run makes in the work folder, and every one of its back commit's, reads a path's attributes
/// from the tree's own files alone: no `core.attributesFile`, no system-wide attributes file.
#[test]
#[expect(clippy::expect_used, reason = "a payload the box cannot read must fail the case loudly")]
fn every_work_and_back_git_call_reads_the_tree_s_own_attributes_alone() {
    let output = OutputLock::default();
    let work = WorkGit::ready(r"C:\gate-remote\work\app-1a2b3c4d.lock", &output, &ClientGone::default(), None);
    let pinned = |args: &[&OsStr]| args.windows(2).any(|pair| pair == [OsStr::new("-c"), OsStr::new("core.attributesFile=")]);
    let payload = run_payload(&json!({}));
    let request = Request::read(&payload).expect("a run is read");
    let back = BackGit {
        program: Path::new("git.exe"),
        real: None,
        request: &request,
        repo: &request.main,
        work: &work,
    };

    let command = back.command(&["add", "-A"], true);

    assert!(
        command
            .get_envs()
            .any(|pair| pair == (OsStr::new("GIT_ATTR_NOSYSTEM"), Some(OsStr::new("1")))),
        "the back commit reads no system-wide attributes file: {:?}",
        command.get_envs().collect::<Vec<_>>()
    );
    let back_args: Vec<&OsStr> = command.get_args().collect();
    assert!(pinned(&back_args), "{back_args:?}");
    let args: Vec<&OsStr> = work.args(&["status"]).into_iter().map(OsStr::new).collect();
    assert!(pinned(&args), "{args:?}");
}

#[test]
#[expect(clippy::expect_used, reason = "a payload the box cannot read must fail the case loudly")]
fn a_prepared_command_carries_the_callers_env_pairs() {
    // A desktop run sends the prepared environment to the helper, so this is the environment it starts with too.
    let payload = run_payload(&json!({ "Env": { "NuGetAudit": "false" } }));
    let request = Request::read(&payload).expect("a run with a caller pair is read");
    let words = ["cmd".to_owned()];
    let place = std::env::temp_dir();
    let one = One {
        words: &words,
        place: &place,
        timeout: None,
        of: Of::Run,
        recorded: false,
    };
    let mut console = Console::new();

    let environment = prepared(&request, &one, None, &mut console).map(|prepared| prepared.environment).ok();

    let entries = environment.map(|block| String::from_utf16_lossy(block.as_wide()));
    assert!(
        entries.is_some_and(|entries| entries.split('\0').any(|entry| entry == "NuGetAudit=false")),
        "the caller's pair is in the environment: {:?}",
        console.take_notes()
    );
}

/// How long the refused-resume cases wait for a terminated command to end before they call it hung.
const END_GUARD: Duration = Duration::from_secs(600);

/// Calls [`resumed`] for the work folder `work` on a command its job's terminate ended while it was suspended, so its
/// resume is refused, its interrupted-command record written.
#[expect(clippy::expect_used, reason = "a case that cannot make or end its command must fail loudly")]
fn resume_refused(work: &str) {
    let system = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot is set"));
    let suspended = Launch {
        application: system.join(r"System32\cmd.exe"),
        command_line: "cmd.exe /d /c exit 0".encode_utf16().collect(),
        directory: system,
        environment: EnvironmentBlock::new(std::env::vars_os()).expect("the block is built"),
        output: LaunchOutput::Pipes,
        priority: None,
    }
    .start_suspended()
    .expect("the command is created");
    let name = format!(r"Local\gate-test-refused-resume-{}-{}", std::process::id(), suspended.pid());
    let job = Job::create(&name).expect("the job is made");
    suspended.assign(&job).expect("the command goes in its job");
    let process = StoppableProcess::open(suspended.pid())
        .expect("the command is looked for")
        .expect("the suspended command is there");
    job.terminate(1).expect("the job is terminated");
    assert!(process.wait(END_GUARD).expect("the command can be waited for"), "the command ended");
    let record = command_record(work);
    fs::write(&record, "a start and a job").expect("the interrupted-command record is made");
    let event = gate_win32::NamedEvent::create_new_manual(&format!("{name}-stopped")).expect("the stop signal is made");
    let (lock, gone, seams) = (OutputLock::default(), ClientGone::default(), BoxSeams::default());
    let beat = Beat {
        lock: &lock,
        gone: &gone,
        pump: None,
        seams: &seams,
        stop: StopSignal::sharing(&event, &name, &Rc::new(Cell::new(false))),
        adjusted: Cell::new(None),
        started: Instant::now(),
        admitted: None,
        load_said: Cell::new(false),
    };
    let mut console = Console::new();

    let refused = resumed(suspended, Some(&record), work, &beat, &mut console);

    let refused = refused.map(|running| running.pid()).map_err(|error| error.to_string());
    assert!(
        refused.as_ref().is_err_and(|why| why.contains("resume the command")),
        "the ended command's resume is refused: {refused:?}"
    );
    assert!(!Path::new(&record).exists(), "no interrupted-command record of a command that never ran");
    assert!(console.take_notes().is_empty(), "nothing is said");
}

/// The path of a work folder of its own for the test `test`, beside which its records lie.
#[expect(clippy::expect_used, reason = "a scratch folder that is not Unicode must fail loudly")]
fn scratch_work(test: &str) -> String {
    scratch_record(test)
        .with_extension("")
        .to_str()
        .expect("the scratch folder is Unicode")
        .to_owned()
}

#[test]
fn a_refused_resume_takes_back_the_ran_record_it_wrote() {
    let work = scratch_work("refused-resume-new");

    resume_refused(&work);

    assert!(!Path::new(&ran_record(&work)).exists(), "the folder has run nothing");
}

#[test]
#[expect(clippy::expect_used, reason = "a test that cannot make or read its record must fail loudly")]
fn a_refused_resume_leaves_an_older_ran_record_as_it_was() {
    let work = scratch_work("refused-resume-older");
    fs::write(ran_record(&work), "an older start").expect("the older record is made");

    resume_refused(&work);

    assert_eq!(fs::read_to_string(ran_record(&work)).expect("the older record stands"), "an older start");
}
