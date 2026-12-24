//! `ssh-shell.exe`: the login shell sshd starts on the Windows builder.
//!
//! sshd starts a shell in one of three forms: `"shell" -c "LINE"` without a terminal, where it
//! wraps LINE in one added pair of quotes and escapes nothing only with its registry value
//! `DefaultShellEscapeArguments` at 0 (by default each inner quote becomes `\"`, and gate's lines
//! would then go to pwsh and fail); `"shell" -c LINE` with a terminal, where sshd starts the shell
//! through conhost, which splits LINE into words and joins them again with quotes only round a
//! word that holds a blank, so quotes can already be gone when the shim gets the line, as they
//! are for cmd; and `"shell"` alone for an interactive session. The shim runs gate's own lines
//! through the system `cmd.exe`, as before, and every other line, and an interactive session,
//! through `pwsh.exe`. It hands the child the shim's own standard handles, environment and
//! current folder unchanged, waits for it, and exits with its whole 32-bit status.

use std::ffi::OsString;
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use ssh_shell::{Program, Session};
use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleCtrlHandler};
use windows_sys::Win32::System::Environment::GetCommandLineW;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::core::BOOL;

/// The PowerShell line after LINE that exits with a failed native program's own status;
/// `pwsh -Command` alone reports only 0 or 1.
const PWSH_STATUS: &str = "exit $(if ($?) { 0 } elseif ($LASTEXITCODE) { $LASTEXITCODE } else { 1 })";

/// Exits through `std::process::exit`, because the child's status is a whole 32-bit code and
/// `ExitCode` would keep only its low 8 bits.
fn main() {
    hand_interrupts_to_child();
    let raw = process_command_line();
    let session = ssh_shell::parse(&raw, stdin_is_console());
    std::process::exit(run(&session));
}

/// Runs what sshd asked for and returns the status the shim exits with.
fn run(session: &Session) -> i32 {
    match session {
        Session::Interactive => pwsh_or_cmd(None),
        Session::Command { line, program } => {
            let line = OsString::from_wide(line);
            match program {
                Program::Cmd => cmd(Some(&line)),
                Program::Pwsh => pwsh_or_cmd(Some(&line)),
            }
        }
    }
}

/// Runs a line or an interactive session in pwsh, falling back to cmd when pwsh cannot be started
/// or ends with a .NET host failure before running anything.
fn pwsh_or_cmd(line: Option<&OsString>) -> i32 {
    match finish(pwsh_command(line)) {
        Ok(code) if ssh_shell::is_host_failure(code) => {
            report_pwsh_cannot_run(code);
            cmd(line)
        }
        Ok(code) => code,
        Err(error) => {
            report_pwsh_start_failed(&error);
            cmd(line)
        }
    }
}

/// Runs a line or an interactive session in cmd; 1 when cmd cannot be started.
fn cmd(line: Option<&OsString>) -> i32 {
    match cmd_command(line).and_then(finish) {
        Ok(code) => code,
        Err(error) => {
            report_cmd_start_failed(&error);
            1
        }
    }
}

/// Starts the command, waits for it, and returns the child's whole 32-bit status.
fn finish(mut command: Command) -> io::Result<i32> {
    let mut child = start(&mut command)?;
    let status = child.wait()?;
    Ok(status.code().unwrap_or(1))
}

/// Starts the shim's one child with the shim's own standard handles, environment and folder.
#[expect(
    clippy::disallowed_methods,
    reason = "the shim starts one child and takes no part in the gate's spawn lock"
)]
fn start(command: &mut Command) -> io::Result<Child> {
    command.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    command.spawn()
}

/// `pwsh.exe` from `PATH`: `-NoLogo`, and for a line `-NoProfile -Command` with the line and the
/// status clause as one script; with no line it loads the profile, as a person at a terminal expects.
fn pwsh_command(line: Option<&OsString>) -> Command {
    let mut command = Command::new("pwsh.exe");
    command.arg("-NoLogo");
    if let Some(line) = line {
        command.arg("-NoProfile").arg("-Command").arg(pwsh_script(line));
    }
    command
}

/// LINE, a line feed, then the clause that hands back a failed native program's status.
fn pwsh_script(line: &OsString) -> OsString {
    let mut script = line.clone();
    script.push("\n");
    script.push(PWSH_STATUS);
    script
}

/// The system `cmd.exe`: `/d /s /c "LINE"`, where `/s` removes the pair of quotes added here, so
/// cmd reads LINE as it always has; with no line it takes no arguments.
fn cmd_command(line: Option<&OsString>) -> io::Result<Command> {
    let mut command = Command::new(system_directory()?.join("cmd.exe"));
    if let Some(line) = line {
        let mut argument = OsString::from("/d /s /c \"");
        argument.push(line);
        argument.push("\"");
        command.raw_arg(argument);
    }
    Ok(command)
}

/// The system folder (`System32`), as `GetSystemDirectoryW` gives it: where `cmd.exe` is, whatever
/// the environment says.
fn system_directory() -> io::Result<PathBuf> {
    let mut buffer = vec![0_u16; 260];
    loop {
        let size = u32::try_from(buffer.len()).map_err(io::Error::other)?;
        // SAFETY: `buffer` is writable for `size` units, and the call writes at most that many.
        let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), size) } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length < buffer.len() {
            buffer.truncate(length);
            return Ok(OsString::from_wide(&buffer).into());
        }
        // Too small: `length` is the size the folder needs, its terminating NUL included.
        buffer.resize(length, 0);
    }
}

/// This process's raw command line as UTF-16 units, without the terminating NUL.
fn process_command_line() -> Vec<u16> {
    // SAFETY: `GetCommandLineW` returns a pointer to a NUL-terminated string valid for the process's life.
    let pointer = unsafe { GetCommandLineW() };
    if pointer.is_null() {
        return Vec::new();
    }
    let mut length = 0;
    // SAFETY: the string is NUL-terminated, so the units are readable until that NUL.
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: `pointer` points to `length` readable UTF-16 units before the NUL.
    unsafe { std::slice::from_raw_parts(pointer, length) }.to_vec()
}

/// Whether standard input is a console; sshd adds the pair of quotes around LINE only when it is
/// not.
fn stdin_is_console() -> bool {
    // SAFETY: the handle is this process's own standard input, and `mode` is a writable
    // out-parameter; a handle that is not a console's only makes `GetConsoleMode` fail.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut mode = 0;
    (unsafe { GetConsoleMode(handle, &raw mut mode) }) != 0
}

/// Registers the console handler that leaves Ctrl+C and Ctrl+Break to the child.
fn hand_interrupts_to_child() {
    // SAFETY: `handler` is an `extern "system"` function that lives for the process's life.
    // Registering a handler rather than `SetConsoleCtrlHandler(None, TRUE)` leaves the child's
    // inherited Ctrl+C handling alone.
    unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
}

/// Returns TRUE for Ctrl+C and Ctrl+Break so the console leaves them to the child, and FALSE for
/// every other event.
unsafe extern "system" fn handler(event: u32) -> BOOL {
    match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => 1,
        _ => 0,
    }
}

/// Says on stderr that pwsh could not be started and that cmd is used instead.
fn report_pwsh_start_failed(error: &io::Error) {
    let _ = writeln!(io::stderr(), "ssh-shell: cannot start pwsh: {error}; using cmd");
}

/// Says on stderr that pwsh ended with a .NET host failure status and that cmd is used instead.
fn report_pwsh_cannot_run(status: i32) {
    let bits = status.cast_unsigned();
    let _ = writeln!(io::stderr(), "ssh-shell: pwsh cannot run (status 0x{bits:08X}); using cmd");
}

/// Says on stderr that cmd could not be started.
fn report_cmd_start_failed(error: &io::Error) {
    let _ = writeln!(io::stderr(), "ssh-shell: cannot start cmd: {error}");
}
