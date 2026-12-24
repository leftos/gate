//! The pure decisions of `ssh-shell.exe`: how sshd's raw command line yields the command's LINE,
//! when the pair of quotes sshd adds around it comes off, and which program runs the line.
//!
//! sshd starts the login shell in one of three forms: `"shell" -c "LINE"` without a terminal,
//! which holds LINE raw only with sshd's registry value `DefaultShellEscapeArguments` at 0 (by
//! default sshd writes each inner quote as `\"`, and gate's lines would then go to pwsh and
//! fail); `"shell" -c LINE` with a terminal, which sshd starts through conhost, which splits
//! LINE into words and joins them again with quotes only round a word that holds a blank, so
//! quotes can already be gone, as they are for cmd; and `"shell"` alone for an interactive
//! session. A line is kept as UTF-16 units throughout, so text that is not valid Unicode reaches
//! the child as it came.

/// The program that runs a command line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Program {
    /// The system's `cmd.exe`, for gate's own lines and for names a terminal expects in cmd.
    Cmd,
    /// `pwsh.exe` from `PATH`, for every other line.
    Pwsh,
}

/// What the shell runs for the line sshd gave it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Session {
    /// No command: an interactive `pwsh.exe -NoLogo`, with its profile loaded, for a person at a terminal.
    Interactive,
    /// A command line and the program that runs it.
    Command {
        /// LINE as sshd passed it, with only the pair of quotes sshd added removed.
        line: Vec<u16>,
        /// The program that runs `line`.
        program: Program,
    },
}

const SPACE: u16 = 0x20;
const TAB: u16 = 0x09;
const QUOTE: u16 = 0x22;
const FLAG: [u16; 2] = [0x2D, 0x63];

fn is_blank(unit: u16) -> bool {
    unit == SPACE || unit == TAB
}

/// The command line sshd passed after the shell's own name, as UTF-16 units.
///
/// The shell's own name is skipped whether it is quoted, ending at the next quote, or bare,
/// ending at the first blank. The blanks after it and a `-c` followed by a blank are skipped too,
/// leaving LINE as sshd wrote it.
#[must_use]
pub fn raw_line(raw: &[u16]) -> Vec<u16> {
    let mut index = if raw.first() == Some(&QUOTE) {
        raw.iter().skip(1).position(|&unit| unit == QUOTE).map_or(raw.len(), |offset| offset + 2)
    } else {
        raw.iter().position(|&unit| is_blank(unit)).unwrap_or(raw.len())
    };
    while index < raw.len() && is_blank(raw[index]) {
        index += 1;
    }
    let rest = &raw[index..];
    if rest == &FLAG[..] {
        return Vec::new();
    }
    if let Some(after) = rest.strip_prefix(&FLAG)
        && after.first().is_some_and(|&unit| is_blank(unit))
    {
        return after[1..].to_vec();
    }
    rest.to_vec()
}

/// LINE with the pair of quotes sshd adds around it when standard input is not a console removed.
///
/// The pair comes off only when standard input is not a console, LINE is at least two units long
/// and both starts and ends with a quote. With a terminal sshd adds no pair, and the quotes
/// conhost kept round a word that holds a blank stay as they came.
#[must_use]
pub fn strip_added_quotes(line: &[u16], stdin_is_console: bool) -> Vec<u16> {
    if !stdin_is_console && line.len() >= 2 && line[0] == QUOTE && line[line.len() - 1] == QUOTE {
        line[1..line.len() - 1].to_vec()
    } else {
        line.to_vec()
    }
}

/// The program that runs `line`: cmd for a line whose first word is quoted or names cmd, pwsh or
/// the sftp and scp helpers, and pwsh for anything else.
#[must_use]
pub fn choose_program(line: &[u16]) -> Program {
    const CMD_WORDS: [&str; 8] = ["pwsh", "pwsh.exe", "cmd", "cmd.exe", "sftp-server", "sftp-server.exe", "scp", "scp.exe"];
    let Some(start) = line.iter().position(|&unit| !is_blank(unit)) else {
        return Program::Pwsh;
    };
    if line[start] == QUOTE {
        return Program::Cmd;
    }
    let end = line[start..]
        .iter()
        .position(|&unit| is_blank(unit))
        .map_or(line.len(), |offset| start + offset);
    let word = &line[start..end];
    if CMD_WORDS.iter().any(|name| equals_ignore_case(word, name)) {
        Program::Cmd
    } else {
        Program::Pwsh
    }
}

fn equals_ignore_case(word: &[u16], name: &str) -> bool {
    word.len() == name.len()
        && word
            .iter()
            .zip(name.bytes())
            .all(|(&unit, wanted)| ascii_lower(unit) == u16::from(wanted))
}

fn ascii_lower(unit: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
        unit + 32
    } else {
        unit
    }
}

/// Reads sshd's raw command line into the session the shell runs: interactive when LINE is absent
/// or holds only blanks, otherwise the command line and the program that runs it.
#[must_use]
pub fn parse(raw: &[u16], stdin_is_console: bool) -> Session {
    let line = strip_added_quotes(&raw_line(raw), stdin_is_console);
    if line.iter().all(|&unit| is_blank(unit)) {
        return Session::Interactive;
    }
    let program = choose_program(&line);
    Session::Command { line, program }
}

/// Whether `pwsh.exe` ended with a .NET host failure status (0x80008081 to 0x800080FF), which a
/// damaged host can return at once before it has run anything.
#[must_use]
pub fn is_host_failure(status: i32) -> bool {
    (0x8000_8081..=0x8000_80FF).contains(&status.cast_unsigned())
}

#[cfg(test)]
mod tests {
    use super::{Program, Session, choose_program, is_host_failure, parse, raw_line, strip_added_quotes};

    const SHELL: &str = r"C:\build-box\ssh-shell.exe";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn no_terminal(line: &str) -> Vec<u16> {
        wide(&format!("\"{SHELL}\" -c \"{line}\""))
    }

    fn terminal(line: &str) -> Vec<u16> {
        wide(&format!("\"{SHELL}\" -c {line}"))
    }

    fn command(text: &str, program: Program) -> Session {
        Session::Command { line: wide(text), program }
    }

    #[test]
    fn parses_the_three_sshd_forms() {
        assert_eq!(parse(&no_terminal("Write-Output hi"), false), command("Write-Output hi", Program::Pwsh));
        assert_eq!(
            parse(&terminal(r#""C:\a b\x.exe" y"#), true),
            command(r#""C:\a b\x.exe" y"#, Program::Cmd)
        );
        assert_eq!(parse(&wide(&format!("\"{SHELL}\"")), false), Session::Interactive);
        assert_eq!(parse(&wide(&format!("\"{SHELL}\"  ")), false), Session::Interactive);
        assert_eq!(parse(&wide(&format!("\"{SHELL}\"  ")), true), Session::Interactive);
    }

    #[test]
    fn skips_a_quoted_or_bare_program_name() {
        let spaced = wide(r#""C:\Program Files\ssh-shell\ssh-shell.exe" -c "Get-Process""#);
        assert_eq!(parse(&spaced, false), command("Get-Process", Program::Pwsh));
        let bare = wide(r#"ssh-shell.exe -c "Get-Process""#);
        assert_eq!(parse(&bare, false), command("Get-Process", Program::Pwsh));
        let bare_console = wide(r"ssh-shell.exe -c Get-Process");
        assert_eq!(parse(&bare_console, true), command("Get-Process", Program::Pwsh));
    }

    #[test]
    fn a_rest_without_the_flag_is_the_line_itself() {
        let raw = wide(&format!("\"{SHELL}\" Get-Process"));
        assert_eq!(raw_line(&raw), wide("Get-Process"));
        assert_eq!(parse(&raw, false), command("Get-Process", Program::Pwsh));
    }

    #[test]
    fn inner_quotes_keep_the_added_pair_rule() {
        let line = r#""C:\a b\gate.exe" box run --stdin"#;
        assert_eq!(parse(&no_terminal(line), false), command(line, Program::Cmd));
        assert_eq!(parse(&terminal(line), true), command(line, Program::Cmd));
        let conhost = r#""C:\a b\x.exe" y"#;
        assert_eq!(parse(&terminal(conhost), true), command(conhost, Program::Cmd));
        assert_eq!(parse(&no_terminal(conhost), false), command(conhost, Program::Cmd));
        let quoted = r#""C:\a b\x.exe""#;
        assert_eq!(parse(&terminal(quoted), true), command(quoted, Program::Cmd));
    }

    #[test]
    fn quotes_come_off_only_for_a_non_console_line_with_a_pair() {
        assert_eq!(strip_added_quotes(&wide("\"abc\""), false), wide("abc"));
        assert_eq!(strip_added_quotes(&wide("\"abc\""), true), wide("\"abc\""));
        assert_eq!(strip_added_quotes(&wide("\""), false), wide("\""));
        assert_eq!(strip_added_quotes(&wide("\"a"), false), wide("\"a"));
        assert_eq!(strip_added_quotes(&wide("a\""), false), wide("a\""));
    }

    #[test]
    fn trailing_backslash_is_kept() {
        assert_eq!(parse(&no_terminal(r"dir C:\a\"), false), command(r"dir C:\a\", Program::Pwsh));
        assert_eq!(parse(&terminal(r"dir C:\a\"), true), command(r"dir C:\a\", Program::Pwsh));
    }

    #[test]
    fn empty_and_blank_lines_are_no_command() {
        let cases = [
            (no_terminal(""), false),
            (no_terminal("   "), false),
            (terminal("   "), true),
            (wide(&format!("\"{SHELL}\" -c")), false),
            (wide(&format!("\"{SHELL}\" -c ")), false),
            (wide(&format!("\"{SHELL}\"")), false),
        ];
        for (raw, console) in cases {
            assert_eq!(parse(&raw, console), Session::Interactive, "raw {raw:?}");
        }
    }

    #[test]
    fn lone_surrogate_is_kept() {
        let mut raw = wide(&format!("\"{SHELL}\" -c \"echo "));
        raw.push(0xD800);
        raw.extend(wide("\""));
        let mut expected = wide("echo ");
        expected.push(0xD800);
        let session = Session::Command {
            line: expected,
            program: Program::Pwsh,
        };
        assert_eq!(parse(&raw, false), session);
    }

    #[test]
    fn choice_list_words_go_to_cmd() {
        let words = [
            "pwsh",
            "pwsh.exe",
            "PWSH",
            "PWSH.EXE",
            "cmd",
            "cmd.exe",
            "CMD",
            "CMD.EXE",
            "sftp-server",
            "sftp-server.exe",
            "SFTP-SERVER",
            "SFTP-SERVER.EXE",
            "scp",
            "scp.exe",
            "SCP",
            "SCP.EXE",
        ];
        for word in words {
            assert_eq!(choose_program(&wide(word)), Program::Cmd, "word alone {word}");
            assert_eq!(choose_program(&wide(&format!("{word} rest"))), Program::Cmd, "word with rest {word}");
        }
    }

    #[test]
    fn cmd_lines_from_gate_and_quotes_are_recognised() {
        let lines = [
            r#""C:\build-box\gate\gate.exe" box run --stdin"#,
            r"pwsh -NoProfile -NonInteractive -Command $env:X='1'; git-receive-pack 'p'",
            "PWSH.EXE -v",
            "sftp-server.exe",
            "scp.exe -t C:/x",
            r#"  "quoted""#,
            "\tcmd /c echo hi",
        ];
        for line in lines {
            assert_eq!(choose_program(&wide(line)), Program::Cmd, "line {line:?}");
        }
    }

    #[test]
    fn everything_else_goes_to_pwsh() {
        let lines = [
            "Get-Process",
            "git status",
            "$env:PATH",
            r#"& "C:\a b\x.exe""#,
            "powershell -v",
            r"C:\x\pwsh.exe",
            "pwshx -v",
            "cmd/c echo hi",
            "",
            "   ",
        ];
        for line in lines {
            assert_eq!(choose_program(&wide(line)), Program::Pwsh, "line {line:?}");
        }
    }

    #[test]
    fn host_failure_range_covers_only_the_dotnet_host_errors() {
        for bits in [0x8000_8081_u32, 0x8000_8083, 0x8000_80FF] {
            assert!(is_host_failure(bits.cast_signed()), "0x{bits:08X} is a host failure");
        }
        for bits in [0x8000_8080_u32, 0x8000_8100, 0, 1] {
            assert!(!is_host_failure(bits.cast_signed()), "0x{bits:08X} is no host failure");
        }
        assert!(!is_host_failure(-1), "-1 is no host failure");
    }
}
