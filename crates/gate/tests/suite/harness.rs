//! The harness itself: each case's own root, the cleared gate environment, and the helper programs.

use std::any::Any;
use std::ffi::OsStr;
use std::io::Read;
use std::os::windows::io::AsHandle;
use std::os::windows::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::process::{Command, Stdio};

use gate_desktop::HelperExit;
use serde_json::Value;

use crate::support::{Case, FAKE_DESKTOP_HELPER, FAKE_TOOL, GATE, Outcome, finish, git, git_init, has_event_after, print_run, run_words, shown};

#[test]
fn each_case_gets_its_own_root() {
    let first = Case::new("each_case_gets_its_own_root");
    let second = Case::new("each_case_gets_its_own_root");
    let first_root = first.root();

    assert_ne!(first_root, second.root());
    for case in [&first, &second] {
        assert!(case.root().is_dir(), "the root exists while the case runs");
        assert!(
            case.root().starts_with(env!("CARGO_TARGET_TMPDIR")),
            "the root is under the target directory"
        );
    }
    let first_request = first.run(&print_run(&["cmd"])).request();
    let second_request = second.run(&print_run(&["cmd"])).request();
    assert_ne!(first_request["rootHash"], second_request["rootHash"]);

    drop(first);
    assert!(!first_root.exists(), "the root is removed when the case ends");
}

#[test]
fn case_clears_inherited_gate_environment() {
    let case = Case::new("case_clears_inherited_gate_environment");
    let other = Case::new("case_clears_inherited_gate_environment_other");
    let mut command = Command::new(GATE);
    command.env("GATE_STATE_DIR", other.root()).env("GATE_SLOT_HELD", "heavy:1:2");
    case.prepare(&mut command, &print_run(&["cmd"]));

    let removed: Vec<&OsStr> = command.get_envs().filter(|(_, value)| value.is_none()).map(|(name, _)| name).collect();
    assert!(removed.contains(&OsStr::new("GATE_STATE_DIR")), "{removed:?}");
    assert!(removed.contains(&OsStr::new("GATE_SLOT_HELD")), "{removed:?}");
    assert_eq!(finish(command).request()["stateDir"], shown(&case.root()));

    let mut bare = Command::new(GATE);
    bare.env("GATE_STATE_DIR", other.root());
    case.prepare_without_state_dir(&mut bare, &["stop-tree", "--test-print-request", "1"]);
    let request = finish(bare).request();
    assert_eq!(
        request["stateDir"],
        shown(&case.local_app_data().join("gate").join("v1")),
        "the inherited GATE_STATE_DIR never reaches the gate, which resolves the case's default root"
    );
    assert_eq!(request["defaultRoot"], true);
    assert_eq!(request["rootHash"], Value::Null);
}

fn fake_tool(args: &[&str]) -> Outcome {
    let mut command = Command::new(FAKE_TOOL);
    command.current_dir(Path::new(env!("CARGO_TARGET_TMPDIR"))).args(args);
    finish(command)
}

#[test]
fn fake_tool_runs_its_steps_in_order() {
    let outcome = fake_tool(&["out", "hi", "err", "oops", "out", "there", "exit", "3"]);

    assert_eq!(outcome.code, Some(3));
    assert_eq!(outcome.stdout, "hi\nthere\n");
    assert_eq!(outcome.stderr, "oops\n");

    let outcome = fake_tool(&["out", "first", "argv", "out", "x", "exit", "3"]);

    assert_eq!(outcome.code, Some(0), "argv is the last step");
    assert_eq!(outcome.stdout, "first\nout\nx\nexit\n3\n");
}

/// A git call that fails names every part of what the machine it failed on showed: the arguments, the folder, git's
/// exit status and both its streams, so a failure on a box this suite cannot see is read from the report alone.
#[test]
fn a_failed_git_setup_call_names_its_status_and_output() {
    let case = Case::new("a_failed_git_setup_call_names_its_status_and_output");
    git_init(&case);

    let payload = catch_unwind(|| git(&case, &["commit", "-m", "x"])).expect_err("a commit with nothing staged fails");
    let message = panic_text(&*payload);

    assert!(message.contains("exit code: 1"), "the exit status is named: {message}");
    assert!(message.contains("nothing to commit"), "what git printed on stdout is named: {message}");
    assert!(message.contains("\"commit\""), "the arguments are named: {message}");
}

/// A journal line of `event` by the gate `pid`, with its line end.
fn journal_line(event: &str, pid: u32) -> String {
    format!("{{\"v\":1,\"event\":\"{event}\",\"pid\":{pid},\"slots\":[]}}\n")
}

/// Windows gives an ended gate's pid out again, so a line written before the running gate was started is not its own.
#[test]
fn a_journal_line_of_an_earlier_gate_with_the_same_pid_is_not_the_running_gates() {
    let earlier = journal_line("take", 7);
    let length = u64::try_from(earlier.len()).expect("a length fits");
    let has_take = |later: &str| has_event_after(format!("{earlier}{later}").as_bytes(), length, "take", 7);

    assert!(!has_take(""), "the earlier gate's line is not the running gate's");
    assert!(has_take(&journal_line("take", 7)), "the running gate's own line is");
    assert!(!has_take(&journal_line("take", 8)), "another gate's line is not");
    assert!(!has_take(&journal_line("release", 7)), "another event's line is not");
}

#[test]
fn a_torn_or_rolled_journal_is_read_as_far_as_it_goes() {
    let earlier = journal_line("queue", 7);
    let length = u64::try_from(earlier.len()).expect("a length fits");
    let take = journal_line("take", 7);
    let torn = format!("{earlier}{}", &take[..take.len() / 2]);

    assert!(!has_event_after(torn.as_bytes(), length, "take", 7), "a line cut in half is no match");
    let past_its_end = u64::try_from(take.len()).expect("a length fits") + 1;
    assert!(
        has_event_after(take.as_bytes(), past_its_end, "take", 7),
        "a journal shorter than it was is read whole"
    );
}

#[test]
fn a_gate_that_ends_without_the_event_fails_the_wait_at_once() {
    let case = Case::new("a_gate_that_ends_without_the_event_fails_the_wait_at_once");
    let running = case.start(&run_words("out.log", &[], &[FAKE_TOOL, "exit", "0"]));

    let payload = catch_unwind(AssertUnwindSafe(|| running.wait_for_journal_event("covered"))).expect_err("the gate is never covered");
    let message = panic_text(&*payload);

    assert!(message.contains("\"covered\""), "the event is named: {message}");
    assert!(
        message.contains("before the program exited with exit code: 0"),
        "the program's status is named: {message}"
    );
}

/// Pins this process, and so the gate it starts and the command under it, to its lowest core at normal priority. Each
/// failure is that call's Win32 error.
pub(crate) fn pin_to_one_core_at_normal() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessAffinityMask, NORMAL_PRIORITY_CLASS, SetPriorityClass, SetProcessAffinityMask,
    };

    let process = unsafe { GetCurrentProcess() };
    let (mut own, mut system) = (0, 0);
    // SAFETY: the pseudo handle names this process, and both pointers are writable.
    let read = unsafe { GetProcessAffinityMask(process, &raw mut own, &raw mut system) };
    assert!(read != 0, "GetProcessAffinityMask failed: {}", std::io::Error::last_os_error());
    let lowest = own.isolate_lowest_one();
    // SAFETY: the pseudo handle names this process, which this case owns.
    let pinned = unsafe { SetProcessAffinityMask(process, lowest) };
    assert!(
        pinned != 0,
        "SetProcessAffinityMask({lowest:#x}) failed: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: as above.
    let at_normal = unsafe { SetPriorityClass(process, NORMAL_PRIORITY_CLASS) };
    assert!(
        at_normal != 0,
        "SetPriorityClass(NORMAL_PRIORITY_CLASS) failed: {}",
        std::io::Error::last_os_error()
    );
}

/// The text the panic `payload` carried, whether it was a `String` or a `&str`.
fn panic_text(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    payload.downcast_ref::<&str>().map_or_else(String::new, |text| (*text).to_owned())
}

#[test]
fn fake_tool_argv_prints_its_words_unchanged() {
    let outcome = fake_tool(&["argv", "-p:Name=Value", "a b", "", "--"]);

    assert_eq!(outcome.code, Some(0));
    assert_eq!(outcome.stdout, "-p:Name=Value\na b\n\n--\n");
    assert_eq!(outcome.stderr, "");
}

/// `BELOW_NORMAL_PRIORITY_CLASS`: what the steps case gives its tool, so its `priority` line is a class the case set,
/// not the one the machine happened to hand down.
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

#[test]
fn fake_tool_prints_its_session_priority_and_cwd() {
    let case = Case::new("fake_tool_prints_its_session_priority_and_cwd");
    let folder = case.folder().join("there");
    std::fs::create_dir_all(&folder).expect("the case's folder can be made");

    let mut command = Command::new(FAKE_TOOL);
    command
        .current_dir(&folder)
        .args(["session", "priority", "cwd"])
        .stdout(Stdio::piped())
        .creation_flags(BELOW_NORMAL_PRIORITY_CLASS);
    let mut child = command.spawn().expect("the tool starts");
    let mut printed = String::new();
    child
        .stdout
        .take()
        .expect("the tool's output is piped")
        .read_to_string(&mut printed)
        .expect("the tool's output is read");
    let session = gate_win32::session_of(child.as_handle()).expect("the tool's session is read");
    let status = child.wait().expect("the tool is waited on");

    assert_eq!(status.code(), Some(0), "{printed}");
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines.len(), 3, "one line for each of the three steps: {printed}");
    assert_eq!(lines[0], format!("session {session}"), "the session line names the tool's own session");
    assert_eq!(
        lines[1],
        format!("priority 0x{BELOW_NORMAL_PRIORITY_CLASS:x}"),
        "the priority line names the class the case gave the tool"
    );
    let cwd = lines[2].strip_prefix("cwd ").expect("the cwd line names a folder");
    assert!(
        cwd.eq_ignore_ascii_case(&shown(&folder)),
        "the cwd line names the folder the tool ran in: {cwd:?} is not {}",
        shown(&folder)
    );
}

/// The desktop cases need it: the stand-in desktop helper, as the real one, refuses to run elevated, and every program
/// the suite starts runs with the suite's own token.
#[test]
fn the_suite_runs_unelevated() {
    let outcome = fake_tool(&["token"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome.stdout.lines().any(|line| line == "not-elevated"),
        "the suite's token is not elevated; run the suite from an unelevated shell: {outcome:?}"
    );
}

#[test]
fn the_fake_desktop_helper_needs_an_argument() {
    let outcome = finish(Command::new(FAKE_DESKTOP_HELPER));

    assert_eq!(
        outcome.code,
        Some(i32::try_from(HelperExit::BadArgument.code()).expect("an exit code fits")),
        "the stand-in ends as the helper does with no argument: {outcome:?}"
    );
}
