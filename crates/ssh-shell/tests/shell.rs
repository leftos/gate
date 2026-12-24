//! `ssh-shell.exe` run as sshd starts it without a terminal: the raw command line, piped streams,
//! and the program each line reaches.

#![expect(
    clippy::expect_used,
    reason = "a case whose shell cannot start or whose streams cannot be read must fail loudly"
)]
#![expect(
    clippy::disallowed_methods,
    reason = "the tests start the built ssh-shell directly, outside the gate's spawn lock"
)]

use std::fs;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

/// How long a case waits for the shell to end: a hang guard only, never asserted by a passing case.
const HANG_GUARD: Duration = Duration::from_secs(120);
const SHELL: &str = env!("CARGO_BIN_EXE_ssh-shell");
const COPY_STDIN: &str = env!("CARGO_BIN_EXE_copy-stdin");
const HOST_FAILURE: &str = env!("CARGO_BIN_EXE_host-failure");

struct Ran {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn shell(line: &str) -> Command {
    let mut command = Command::new(SHELL);
    command.raw_arg(format!("-c \"{line}\""));
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

fn run(mut command: Command, input: Option<Vec<u8>>) -> Ran {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(run_to_end(&mut command, input));
    });
    receiver.recv_timeout(HANG_GUARD).expect("ssh-shell finishes within the hang guard")
}

fn run_to_end(command: &mut Command, input: Option<Vec<u8>>) -> Ran {
    let mut child = command.spawn().expect("ssh-shell starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let writer = thread::spawn(move || {
        if let Some(bytes) = input {
            stdin.write_all(&bytes).expect("the input is written to ssh-shell");
        }
    });
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let stdout_reader = thread::spawn(move || read_all(stdout));
    let stderr_reader = thread::spawn(move || read_all(stderr));
    let status = child.wait().expect("ssh-shell is waited for");
    writer.join().expect("the writer thread ends");
    let stdout = stdout_reader.join().expect("the stdout reader ends");
    let stderr = stderr_reader.join().expect("the stderr reader ends");
    Ran {
        code: status.code(),
        stdout,
        stderr,
    }
}

fn read_all(mut stream: impl Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).expect("the stream is read to its end");
    bytes
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim().to_owned()
}

#[test]
fn absolute_cmd_line_exits_with_its_code() {
    let ran = run(shell(r#""C:\Windows\System32\cmd.exe" /d /c exit 1234567"#), None);
    assert_eq!(ran.code, Some(1_234_567));
}

#[test]
fn cmd_route_expands_environment_variables() {
    let ran = run(shell("cmd /d /c echo %OS%"), None);
    assert_eq!(ran.code, Some(0));
    assert_eq!(text(&ran.stdout), "Windows_NT");
}

#[test]
fn pwsh_line_exits_with_its_code() {
    let ran = run(shell("pwsh -NoProfile -Command exit 5"), None);
    assert_eq!(ran.code, Some(5));
}

#[test]
fn other_lines_run_in_pwsh_and_return_native_status() {
    let ran = run(shell(r#"Write-Output 'a "b" c'; cmd /d /c exit 37"#), None);
    assert_eq!(text(&ran.stdout), r#"a "b" c"#);
    assert_eq!(ran.code, Some(37));
}

#[test]
fn pwsh_cmdlet_failure_exits_one_and_success_exits_zero() {
    let failed = run(shell(r"Get-Item C:\no-such-thing-here"), None);
    assert_eq!(failed.code, Some(1));
    let ok = run(shell("Write-Output ok"), None);
    assert_eq!(ok.code, Some(0));
    assert_eq!(text(&ok.stdout), "ok");
}

#[test]
fn lines_ending_in_a_backslash_or_comment_run_in_pwsh() {
    let slash = run(shell(r"Write-Output 'C:\a\'"), None);
    assert_eq!(slash.code, Some(0));
    assert_eq!(text(&slash.stdout), r"C:\a\");
    let comment = run(shell("Write-Output x # note"), None);
    assert_eq!(comment.code, Some(0));
    assert_eq!(text(&comment.stdout), "x");
}

#[test]
fn stdin_bytes_reach_the_cmd_route_unchanged() {
    let pattern: Vec<u8> = (0..=255_u8).collect();
    let mut input = Vec::with_capacity(1 << 20);
    for _ in 0..(1 << 12) {
        input.extend_from_slice(&pattern);
    }
    assert_eq!(input.len(), 1 << 20);
    let line = format!("\"{COPY_STDIN}\"");
    let ran = run(shell(&line), Some(input.clone()));
    assert_eq!(ran.code, Some(0));
    assert_eq!(ran.stdout.len(), input.len(), "stdout has the input's length");
    assert!(ran.stdout == input, "every byte value on stdin reached stdout unchanged");
}

#[test]
fn missing_pwsh_falls_back_to_cmd_and_reports_it() {
    let empty = std::env::temp_dir().join(format!("ssh-shell-empty-path-{}", std::process::id()));
    fs::create_dir_all(&empty).expect("the empty PATH folder is made");
    let mut command = shell("Write-Output hi");
    command.env("PATH", &empty);
    let ran = run(command, None);
    let _ = fs::remove_dir(&empty);
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(stderr.contains("ssh-shell: cannot start pwsh:"), "stderr said {stderr:?}");
    assert_eq!(ran.code, Some(1), "cmd's status for an unknown command");
}

#[test]
fn broken_pwsh_falls_back_to_cmd_and_reports_it() {
    let scratch = std::env::temp_dir().join(format!("ssh-shell-broken-pwsh-{}", std::process::id()));
    fs::create_dir_all(&scratch).expect("the scratch folder is made");
    let stand_in = scratch.join("pwsh.exe");
    fs::copy(HOST_FAILURE, &stand_in).expect("the stand-in pwsh is copied");
    let mut command = shell("echo via-cmd");
    command.env("PATH", &scratch);
    let ran = run(command, None);
    let _ = fs::remove_file(&stand_in);
    let _ = fs::remove_dir(&scratch);
    assert_eq!(ran.code, Some(0));
    assert_eq!(text(&ran.stdout), "via-cmd");
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(
        stderr.contains("ssh-shell: pwsh cannot run (status 0x80008083); using cmd"),
        "stderr said {stderr:?}"
    );
}
