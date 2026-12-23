//! A command started on a fresh hidden desktop: its thread and what it starts are on that desktop, its output comes
//! through its own pipes, it holds the desktop for as long as it runs, and a kill-on-close job ends both. A launch that
//! names no desktop stays on this process's own.
//!
//! Desktop names are compared with each other, never with `Default`: a builder runs these in a window station of its
//! own. The whole file needs the `test-seams` feature, whose `desktop_exists` looks for a desktop.

#![cfg(all(windows, feature = "test-seams"))]
#![expect(clippy::expect_used, reason = "a test that cannot start or wait for its command must fail loudly")]

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use gate_win32::{
    EnvironmentBlock, EventWait, HiddenDesktop, Job, Launch, LaunchOutput, NamedEvent, Priority, PriorityClass, Suspended, desktop_exists,
    thread_desktop_name,
};

/// The longest a test waits for its command: a guard against a hang, never a timing bound.
const HANG_GUARD: Duration = Duration::from_mins(10);

/// How long the helper keeps a hold nobody releases: past [`HANG_GUARD`], so only what a test does ends it in time.
const HOLD_LIMIT: Duration = Duration::from_mins(20);

/// The variable naming what the helper is, `command` or `grandchild`; unset, the helper does nothing.
const ROLE: &str = "GATE_WIN32_TEST_HIDDEN_ROLE";

/// The variable naming the event the helper waits for before it ends; unset, it ends at once.
const HOLD: &str = "GATE_WIN32_TEST_HIDDEN_HOLD";

/// The variable that, set, has the helper start a grandchild and wait for its end.
const PARENT: &str = "GATE_WIN32_TEST_HIDDEN_PARENT";

/// What makes this test binary run the helper alone, its output not captured.
const HELPER_ARGS: [&str; 5] = ["hidden_desktop_helper", "--exact", "--nocapture", "--test-threads", "1"];

/// What the helper writes to its stderr.
const ON_STDERR: &str = "hidden-helper-stderr";

/// The start of the line in which the helper of `role` names its thread's desktop.
fn desktop_label(role: &str) -> String {
    format!("{role}-desktop=")
}

/// A kernel object name no other test or process uses.
fn unique_name(test: &str) -> String {
    format!(r"Local\gate-win32-hidden-{}-{test}", std::process::id())
}

/// This test binary as the helper command, with `extra` set over this process's environment.
fn helper(extra: &[(&str, &str)]) -> Launch {
    let application = std::env::current_exe().expect("the test binary is known");
    let line = format!("\"{}\" {}", application.display(), HELPER_ARGS.join(" "));
    let overrides = [(ROLE, "command")]
        .iter()
        .chain(extra)
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect::<Vec<_>>();
    Launch {
        application,
        command_line: line.encode_utf16().collect(),
        directory: std::env::current_dir().expect("the working folder is known"),
        environment: EnvironmentBlock::new(std::env::vars_os().chain(overrides)).expect("the block is built"),
        output: LaunchOutput::Pipes,
        priority: None,
    }
}

/// Runs `suspended` to its end in a job named for `test`: what it wrote to its stdout and to its stderr.
fn run(test: &str, mut suspended: Suspended) -> (String, String) {
    let job = Job::create_kill_on_close(&unique_name(test)).expect("the job is created");
    let (mut stdout, mut stderr) = suspended.take_output().expect("a launch with output pipes has them");
    let running = suspended.assign_and_resume(&job).expect("the command is assigned and resumed");
    let (mut output, mut errors) = (String::new(), String::new());
    stdout.read_to_string(&mut output).expect("the command's stdout is read to its end");
    stderr.read_to_string(&mut errors).expect("the command's stderr is read to its end");
    let code = running.wait(HANG_GUARD).expect("the wait answers");
    assert_eq!(code, Some(0), "the command passes: {output}\n{errors}");
    (output, errors)
}

/// The desktop the helper of `role` named in `output`.
fn desktop_of<'o>(role: &str, output: &'o str) -> &'o str {
    let label = desktop_label(role);
    let named = output.lines().find_map(|line| line.strip_prefix(&label));
    named.expect("the helper names its desktop")
}

/// Reads `stdout` up to the line in which the running command names its desktop: that desktop. A command that ends
/// without one ends its stdout, which fails at once.
fn await_desktop(stdout: &mut BufReader<File>) -> String {
    let label = desktop_label("command");
    loop {
        let mut line = String::new();
        let read = stdout.read_line(&mut line).expect("the command's stdout is read");
        assert_ne!(read, 0, "the command names its desktop before it ends");
        if let Some(name) = line.trim_end().strip_prefix(&label) {
            return name.to_owned();
        }
    }
}

/// Whether the desktop `name` exists in this process's window station.
fn exists(name: &str) -> bool {
    desktop_exists(name).expect("the desktop is looked for")
}

/// Waits until no desktop `name` is left, once its command has ended. The console host of a command that has a console
/// of its own is on the desktop too and ends only after the command, so the first look may still find it.
fn await_gone(name: &str) {
    let deadline = Instant::now() + HANG_GUARD;
    while exists(name) {
        assert!(Instant::now() < deadline, "the desktop {name} is gone with its last holder");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The command and the grandchild of the cases below; does nothing in a plain run of the suite.
#[test]
fn hidden_desktop_helper() {
    let Ok(role) = std::env::var(ROLE) else {
        return;
    };
    let name = thread_desktop_name().expect("this thread's desktop is read");
    // Its own line: the test runner has left its cursor behind the test's name.
    let line = format!("\n{}{name}\n", desktop_label(&role));
    io::stdout().write_all(line.as_bytes()).expect("the desktop is written");
    io::stdout().flush().expect("the desktop is sent");
    io::stderr().write_all(ON_STDERR.as_bytes()).expect("the stderr text is written");
    if std::env::var_os(PARENT).is_some() {
        let mut grandchild = Command::new(std::env::current_exe().expect("the test binary is known"));
        grandchild
            .args(HELPER_ARGS)
            .env(ROLE, "grandchild")
            .env_remove(PARENT)
            .stdin(Stdio::null());
        let ended = gate_win32::spawn(&mut grandchild)
            .expect("the grandchild starts")
            .wait()
            .expect("the grandchild ends");
        assert!(ended.success(), "the grandchild passes: {ended}");
    }
    if let Ok(hold) = std::env::var(HOLD) {
        let hold = NamedEvent::open_existing(&hold)
            .expect("the hold is opened")
            .expect("the test holds its event");
        assert_eq!(hold.wait(HOLD_LIMIT).expect("the hold is waited on"), EventWait::Signaled);
    }
}

#[test]
fn a_command_started_on_a_fresh_desktop_is_on_it_and_writes_to_its_own_pipes() {
    let desktop = HiddenDesktop::create_fresh().expect("the desktop is created");
    let suspended = helper(&[]).start_suspended_on(&desktop).expect("the command starts");

    let (stdout, stderr) = run("on-it", suspended);

    assert_eq!(desktop_of("command", &stdout), desktop.name());
    assert!(stderr.contains(ON_STDERR), "its stderr comes through its own pipe: {stderr}");
    assert!(!stdout.contains(ON_STDERR), "and not through its stdout: {stdout}");
}

#[test]
fn a_grandchild_that_names_no_desktop_is_on_the_hidden_desktop_too() {
    let desktop = HiddenDesktop::create_fresh().expect("the desktop is created");
    let suspended = helper(&[(PARENT, "1")]).start_suspended_on(&desktop).expect("the command starts");

    let (stdout, _) = run("grandchild", suspended);

    assert_eq!(desktop_of("command", &stdout), desktop.name());
    assert_eq!(desktop_of("grandchild", &stdout), desktop.name());
}

#[test]
fn a_command_holds_its_hidden_desktop_until_it_ends() {
    let hold = NamedEvent::create_new_manual(&unique_name("holds-event")).expect("the hold is created");
    let job = Job::create_kill_on_close(&unique_name("holds")).expect("the job is created");
    let desktop = HiddenDesktop::create_fresh().expect("the desktop is created");
    let name = desktop.name().to_owned();
    let mut suspended = helper(&[(HOLD, hold.name())]).start_suspended_on(&desktop).expect("the command starts");
    let (stdout, _stderr) = suspended.take_output().expect("a launch with output pipes has them");
    // Kept open to the command's end: its test runner still writes its verdict after the hold.
    let mut stdout = BufReader::new(stdout);

    drop(desktop);

    // Suspended, it has not joined the desktop yet, so only the handle it inherited can hold it.
    assert!(exists(&name), "the command holds the desktop before it runs");
    let running = suspended.assign_and_resume(&job).expect("the command is assigned and resumed");
    assert_eq!(await_desktop(&mut stdout), name);
    assert!(exists(&name), "the running command holds the desktop");
    hold.set().expect("the hold is released");
    assert_eq!(running.wait(HANG_GUARD).expect("the wait answers"), Some(0), "the command passes");
    await_gone(&name);
}

#[test]
fn a_kill_on_close_job_ends_the_command_and_its_hidden_desktop() {
    let hold = NamedEvent::create_new_manual(&unique_name("killed-event")).expect("the hold is created");
    let job = Job::create_kill_on_close(&unique_name("killed")).expect("the job is created");
    let desktop = HiddenDesktop::create_fresh().expect("the desktop is created");
    let name = desktop.name().to_owned();
    let mut suspended = helper(&[(HOLD, hold.name())]).start_suspended_on(&desktop).expect("the command starts");
    let (stdout, _stderr) = suspended.take_output().expect("a launch with output pipes has them");
    let mut stdout = BufReader::new(stdout);
    drop(desktop);
    let running = suspended.assign_and_resume(&job).expect("the command is assigned and resumed");
    assert_eq!(await_desktop(&mut stdout), name);
    assert!(exists(&name), "the running command holds the desktop");

    drop(job);

    // The hold is never released, so nothing but the job's close ends the command within the guard.
    let ended = running.wait(HANG_GUARD).expect("the wait answers");
    assert!(ended.is_some(), "the job's close ends the command");
    await_gone(&name);
}

/// Two classes, since a command created with none inherits this process's when that is below normal, as it can be under a
/// gate: whatever this process runs at, one of the two is not what the command would get by itself.
#[test]
fn a_command_started_on_a_fresh_desktop_runs_in_the_priority_class_asked_for() {
    for (asked, expected) in [(PriorityClass::BelowNormal, Priority::BelowNormal), (PriorityClass::High, Priority::High)] {
        let test = format!("priority-{asked:?}");
        let hold = NamedEvent::create_new_manual(&unique_name(&format!("{test}-event"))).expect("the hold is created");
        let job = Job::create_kill_on_close(&unique_name(&test)).expect("the job is created");
        let desktop = HiddenDesktop::create_fresh().expect("the desktop is created");
        let launch = Launch {
            priority: Some(asked),
            ..helper(&[(HOLD, hold.name())])
        };
        let mut suspended = launch.start_suspended_on(&desktop).expect("the command starts");
        let (stdout, _stderr) = suspended.take_output().expect("a launch with output pipes has them");
        let mut stdout = BufReader::new(stdout);

        let running = suspended.assign_and_resume(&job).expect("the command is assigned and resumed");

        assert_eq!(await_desktop(&mut stdout), desktop.name(), "{asked:?}");
        assert_eq!(running.priority().expect("the command's class is read"), Some(expected));
        hold.set().expect("the hold is released");
        assert_eq!(running.wait(HANG_GUARD).expect("the wait answers"), Some(0), "the command passes");
    }
}

#[test]
fn a_command_started_on_no_desktop_is_on_this_process_s_own() {
    let own = thread_desktop_name().expect("this thread's desktop is read");
    let suspended = helper(&[]).start_suspended().expect("the command starts");

    let (stdout, _) = run("own", suspended);

    assert_eq!(desktop_of("command", &stdout), own);
}
