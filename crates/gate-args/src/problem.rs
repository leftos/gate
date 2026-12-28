//! The usage errors, each one `gate: ` line, except the hidden `gate box`'s own `usage: gate box ...` line.

use std::fmt;

use crate::desktop::{HOLDER_MARKS, MOST_HOLDER_CHARS};
use crate::remote::RemoteProblem;
use crate::request::RunRequest;
#[cfg(feature = "test-seams")]
use crate::request::{DESKTOP_MODES, DESKTOP_SESSIONS};
#[cfg(feature = "test-seams")]
use crate::values::MAX_MUTEX_NAME;
use crate::values::{EnvRefusal, MOST_LOCK_NAME_CHARS, escaped, shown_name};

/// The largest value a timeout, stall window, tail or test-seam value may take.
pub const MAX_WHOLE_NUMBER: u64 = 2_147_483_647;

/// Which form of the command line a problem is reported in, so a missing input is named in the caller's spelling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Spelling {
    /// The subcommand CLI: `--slot`, `--timeout`, `--log`; every subcommand's but the compatibility layer's.
    #[default]
    Cli,
    /// The compatibility layer: `-Slot`, `-TimeoutSeconds`, `-Log`.
    Compat,
}

/// An input `gate run` cannot do without.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Required {
    Slot,
    Timeout,
    Log,
    Command,
    /// `gate burn`'s `--seconds`, which it cannot do without.
    Seconds,
    /// `gate prune`'s `--builders`, which it cannot do without.
    Builders,
    /// `gate desktop hold`'s `--builder`, which it cannot do without.
    Builder,
    /// `gate desktop hold`'s `--holder`, which it cannot do without.
    Holder,
    /// `gate desktop hold`'s `--ceiling`, which it cannot do without.
    Ceiling,
}

/// One thing wrong with the command line. `option` is the option as the caller spelled it, without its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Missing(Required, Spelling),
    BadSlot {
        option: String,
        value: String,
    },
    /// A `gate expect` slot other than heavy, light or critical: a none-slot run has no expected time.
    BadExpectSlot {
        option: String,
        value: String,
    },
    #[cfg(feature = "test-seams")]
    BadRemoteCall {
        option: String,
        value: String,
        calls: &'static [&'static str],
    },
    NotAboveZero {
        option: String,
        value: String,
    },
    NotZeroOrAbove {
        option: String,
        value: String,
    },
    /// A whole number above [`MAX_WHOLE_NUMBER`], one too large for a u64 included.
    TooLarge {
        option: String,
        value: String,
    },
    /// A whole number outside the range an option takes, such as `--seconds` outside 1 to 180.
    NotInRange {
        option: String,
        value: String,
        low: u32,
        high: u32,
    },
    NotTrueOrFalse {
        option: String,
        value: String,
    },
    /// A `--test-box-console` value other than `fail-before`.
    BadConsoleFailure {
        option: String,
        value: String,
    },
    /// A `--test-box-token` value other than `refused`.
    BadTokenRefusal {
        option: String,
        value: String,
    },
    /// A `--test-box-desktop` value other than the faults it names.
    #[cfg(feature = "test-seams")]
    BadDesktopMode {
        option: String,
        value: String,
    },
    /// A `--test-box-desktop-session` value other than the states it names.
    #[cfg(feature = "test-seams")]
    BadDesktopSession {
        option: String,
        value: String,
    },
    /// A `--test-box-desktop-mutex` value that is not 1 to [`MAX_MUTEX_NAME`] ASCII letters, digits and `-`.
    #[cfg(feature = "test-seams")]
    BadDesktopMutex {
        option: String,
        value: String,
    },
    /// A `--test-box-git-limit` value that is not a step, a `:` and whole milliseconds.
    #[cfg(feature = "test-seams")]
    BadGitLimit {
        option: String,
        value: String,
    },
    /// A `--test-box-git-armed-by` given without the `--test-box-git-limit` whose bound it arms.
    #[cfg(feature = "test-seams")]
    GitArmedByNeedsLimit,
    /// A `--test-box-start-shift-ms` value that is not a signed whole number of milliseconds this machine's clock can
    /// shift an instant taken now by.
    #[cfg(feature = "test-seams")]
    BadStartShift {
        option: String,
        value: String,
    },
    /// A `--test-box-channel-ports` value that is not two ports from 1 to 65535 joined by `-`, the first not above the
    /// last.
    #[cfg(feature = "test-seams")]
    BadPortRange {
        option: String,
        value: String,
    },
    /// A `--test-box-space`, `--test-box-commit` or `--test-box-prune-start` value of none of the forms the seam takes,
    /// named by `wanted`.
    #[cfg(feature = "test-seams")]
    BadSeamValue {
        option: String,
        value: String,
        wanted: &'static str,
    },
    NeedsValue(String),
    /// A bare `--timeout auto`, which carries no floor.
    AutoNeedsFloor(String),
    GivenTwice(String),
    UnknownOption(String),
    UnknownSubcommand(String),
    /// A word in an option's place that is not an option, such as a command given without `--`.
    UnexpectedArgument(String),
    StopTreeNotAlone,
    MissingPid,
    BadPid(String),
    /// A gate word that is not valid Unicode, shown lossily.
    Unreadable(String),
    /// A `gate box` with no verb, an unknown verb, any word but `--stdin` after it, or an extra word: the box's own usage line, said alone.
    BoxUsage,
    /// A `gate csharp` with no verb.
    NoCsharpVerb,
    /// A `gate csharp` whose first word is not `format`, as given, shown lossily when it is not valid Unicode.
    BadCsharpVerb(String),
    /// A test seam given without the seam it works through.
    SeamNeeds {
        option: &'static str,
        needs: &'static str,
    },
    /// `--alone` given with a slot other than critical, in the caller's spelling.
    AloneNeedsCritical(Spelling),
    /// A critical run given `--builder` or `--os` without `--alone`.
    CriticalNeedsAlone,
    /// A critical run given `--builder` or `--os` whose ceiling is above [`RunRequest::MOST_CRITICAL_SECONDS`].
    CriticalTooLong,
    /// `--builder <host>` given on a run that can never route, for `why`: `--local`, or `--slot none`.
    BuilderCannotRoute {
        host: String,
        why: String,
    },
    /// An `--os` the run cannot take ([`OsProblem`]).
    Os(OsProblem),
    /// `--desktop` given a value other than `hidden`, named as the caller spelled it.
    BadDesktop {
        option: String,
        value: String,
    },
    /// A `--godot` the run cannot take ([`GodotProblem`]).
    Godot(GodotProblem),
    /// A `--lock` the run cannot take ([`LockProblem`]).
    Lock(LockProblem),
    /// A run that must state its reason (`local`, `slot critical`, or both) and gave no `--reason`, in the caller's
    /// spelling.
    ReasonNeeded {
        local: bool,
        critical: bool,
        spelling: Spelling,
    },
    /// A `--reason` whose text is empty or whitespace only, named as the caller spelled it.
    EmptyReason(String),
    /// Two test seams that each choose the remote client, given together.
    SeamsConflict {
        option: &'static str,
        other: &'static str,
    },
    /// Two options that each choose what the command does, given together.
    OptionsConflict {
        option: &'static str,
        other: &'static str,
    },
    /// A test seam the form `with` chooses does not read, given with it.
    #[cfg(feature = "test-seams")]
    SeamNotUsedWith {
        option: &'static str,
        with: &'static str,
    },
    /// A `--env` word the gate cannot set, `name` as given and `position` its 1-based place among the run's `--env`
    /// words; the cap refusal's `name` is empty.
    EnvRefused {
        refusal: EnvRefusal,
        name: String,
        position: usize,
    },
    /// A `gate remote` line it cannot take, said as `gate: remote: ...`.
    Remote(RemoteProblem),
    /// A desktop hold's `--holder` text the one holder rule refuses, said after the command that refused it:
    /// `gate desktop hold` or `gate box desktop-hold`.
    BadDesktopHolder(&'static str),
    /// A `--env` word that is not valid Unicode, `position` its place among the run's `--env` words. The word is not
    /// said: it may be a secret pasted without its name.
    EnvWordNotUnicode(usize),
    /// A `--env` word naming a variable to forward, `n` its 1-based position among the run's `--env` words, which the
    /// gate's own environment does not set. The word is not said: it may be a secret pasted without its name.
    EnvForwardNotSet(usize),
    /// A `--env` word naming a variable to forward whose value is not Unicode, `n` its position among the run's words.
    EnvForwardNotUnicode(usize),
}

/// Why a run cannot take its `--os`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OsProblem {
    /// A value other than `windows` and `macos`, named as the caller spelled it.
    BadValue { option: String, value: String },
    /// `--os <os>` given on a run that can never route, for `why`: `--local`, or a slot other than heavy or light.
    CannotRoute { os: &'static str, why: String },
}

impl fmt::Display for OsProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OsProblem::BadValue { option, value } => write!(f, "gate: {option} takes windows or macos, got '{value}'"),
            OsProblem::CannotRoute { os, why } => write!(f, "gate: --os {os} cannot route this run: {why}"),
        }
    }
}

/// Why a run cannot take its `--godot`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GodotProblem {
    /// A value that is not an exact version of three parts, named as the caller spelled it.
    BadVersion { option: String, value: String },
    /// `--godot` given on a run that can never route, with `with`, the option that keeps it here: `--local`,
    /// `--slot critical` or `--slot none`.
    CannotRoute { with: String },
}

impl fmt::Display for GodotProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GodotProblem::BadVersion { option, value } => write!(f, "gate: {option} takes a version like 4.8.0, not '{value}'"),
            GodotProblem::CannotRoute { with } => write!(f, "gate: --godot cannot go with {with}: a --godot run runs only on a builder"),
        }
    }
}

/// Why a run cannot take its `--lock`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockProblem {
    /// A value that is not a lock name ([`crate::is_lock_name`]), as given.
    BadName(String),
    /// `--lock` given a second time.
    GivenTwice,
    /// `--lock` given on a run that can never route, with `with`, the option that keeps it here: `--local`,
    /// `--slot critical` or `--slot none`.
    CannotRoute { with: String },
}

impl fmt::Display for LockProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockProblem::BadName(value) => write!(
                f,
                "gate: --lock takes a name of lower-case letters, digits and hyphens that starts with a letter or digit, at most \
                 {MOST_LOCK_NAME_CHARS} characters, not '{}'",
                escaped(value)
            ),
            LockProblem::GivenTwice => f.write_str("gate: --lock is given once"),
            LockProblem::CannotRoute { with } => write!(f, "gate: --lock cannot go with {with}: a --lock run runs only on a builder"),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::Missing(required, spelling) => write!(f, "gate: missing {}", missing_text(*required, *spelling)),
            Problem::BadSlot { option, value } => write!(f, "gate: {option} must be heavy, light, critical or none, got '{value}'"),
            Problem::BadExpectSlot { option, value } => write!(f, "gate: {option} must be heavy, light or critical, got '{value}'"),
            #[cfg(feature = "test-seams")]
            Problem::BadRemoteCall { option, value, calls } => {
                write!(f, "gate: {option} must be {}, got '{value}'", one_of(calls.iter().copied()))
            }
            Problem::NotAboveZero { option, value } => write!(f, "gate: {option} must be a whole number above 0, got '{value}'"),
            Problem::NotZeroOrAbove { option, value } => write!(f, "gate: {option} must be a whole number 0 or above, got '{value}'"),
            Problem::TooLarge { option, value } => write!(f, "gate: {option} must be at most {MAX_WHOLE_NUMBER}, got '{value}'"),
            Problem::NotInRange { option, value, low, high } => {
                write!(f, "gate: {option} must be a whole number from {low} to {high}, got '{value}'")
            }
            Problem::NotTrueOrFalse { option, value } => write!(f, "gate: {option} takes true or false, got '{value}'"),
            Problem::BadConsoleFailure { option, value } => write!(f, "gate: {option} must be fail-before, got '{value}'"),
            Problem::BadTokenRefusal { option, value } => write!(f, "gate: {option} must be refused, got '{value}'"),
            #[cfg(feature = "test-seams")]
            Problem::BadDesktopMode { option, value } => {
                write!(
                    f,
                    "gate: {option} must be {}, got '{value}'",
                    one_of(DESKTOP_MODES.iter().map(|(word, _)| *word).chain(["wrong-version-once <path>"]))
                )
            }
            #[cfg(feature = "test-seams")]
            Problem::BadDesktopSession { option, value } => {
                write!(
                    f,
                    "gate: {option} must be {}, got '{value}'",
                    one_of(DESKTOP_SESSIONS.iter().map(|(word, _)| *word))
                )
            }
            #[cfg(feature = "test-seams")]
            Problem::BadDesktopMutex { option, value } => {
                write!(
                    f,
                    "gate: {option} must be 1 to {MAX_MUTEX_NAME} ASCII letters, digits and '-', got '{value}'"
                )
            }
            #[cfg(feature = "test-seams")]
            Problem::BadGitLimit { option, value } => write!(f, "gate: {option} must be <step>:<ms>, got '{value}'"),
            #[cfg(feature = "test-seams")]
            Problem::GitArmedByNeedsLimit => f.write_str("gate: --test-box-git-armed-by needs --test-box-git-limit"),
            #[cfg(feature = "test-seams")]
            Problem::BadStartShift { option, value } => write!(
                f,
                "gate: {option} takes a signed whole number of milliseconds the clock can shift by (positive moves the start \
                 earlier, negative later), got '{value}'"
            ),
            #[cfg(feature = "test-seams")]
            Problem::BadPortRange { option, value } => write!(
                f,
                "gate: {option} must be <first>-<last>, ports from 1 to 65535 with the first not above the last, got '{value}'"
            ),
            #[cfg(feature = "test-seams")]
            Problem::BadSeamValue { option, value, wanted } => write!(f, "gate: {option} must be {wanted}, got '{value}'"),
            Problem::NeedsValue(option) => write!(f, "gate: {option} needs a value"),
            Problem::AutoNeedsFloor(option) => write!(f, "gate: {option} auto needs a floor in seconds: auto:<n>"),
            Problem::GivenTwice(option) => write!(f, "gate: {option} is given twice"),
            Problem::UnknownOption(word) => write!(f, "gate: unknown option {word}"),
            Problem::UnknownSubcommand(word) => write!(f, "gate: unknown subcommand {word}"),
            Problem::UnexpectedArgument(word) => write!(f, "gate: unexpected argument {word}"),
            Problem::StopTreeNotAlone => f.write_str("gate: -StopTree is used alone"),
            Problem::MissingPid => f.write_str("gate: missing the process id"),
            Problem::BadPid(value) => write!(f, "gate: the process id must be a whole number above 0, got '{value}'"),
            Problem::Unreadable(lossy) => write!(f, "gate: cannot read the argument {lossy}"),
            Problem::BoxUsage => f.write_str(BOX_USAGE),
            Problem::NoCsharpVerb => f.write_str("gate: csharp needs the verb format"),
            Problem::BadCsharpVerb(word) => write!(f, "gate: csharp takes the verb format, not {word}"),
            Problem::SeamNeeds { option, needs } => write!(f, "gate: {option} needs {needs}"),
            Problem::AloneNeedsCritical(Spelling::Cli) => f.write_str("gate: --alone needs --slot critical"),
            Problem::AloneNeedsCritical(Spelling::Compat) => f.write_str("gate: -Alone needs -Slot critical"),
            Problem::CriticalNeedsAlone => f.write_str("gate: --slot critical on a builder needs --alone"),
            Problem::CriticalTooLong => {
                let most = RunRequest::MOST_CRITICAL_SECONDS;
                write!(
                    f,
                    "gate: a critical run holds a builder for at most {most} s; give --timeout {most} or less"
                )
            }
            Problem::BuilderCannotRoute { host, why } => write!(f, "gate: --builder {} cannot route this run: {why}", escaped(host)),
            Problem::BadDesktop { option, value } => write!(f, "gate: {option} takes hidden, got '{value}'"),
            Problem::Os(problem) => write!(f, "{problem}"),
            Problem::Godot(problem) => write!(f, "{problem}"),
            Problem::Lock(problem) => write!(f, "{problem}"),
            Problem::ReasonNeeded { local, critical, spelling } => f.write_str(reason_needed(*local, *critical, *spelling)),
            Problem::EmptyReason(option) => write!(f, "gate: {option} must not be empty"),
            Problem::SeamsConflict { option, other } | Problem::OptionsConflict { option, other } => {
                write!(f, "gate: {option} cannot be given with {other}")
            }
            #[cfg(feature = "test-seams")]
            Problem::SeamNotUsedWith { option, with } => write!(f, "gate: {option} is not used with {with}"),
            Problem::EnvRefused { refusal, name, position } => f.write_str(&refusal.usage_line(&escaped(&shown_name(name)), *position)),
            Problem::Remote(problem) => write!(f, "gate: remote: {problem}"),
            Problem::BadDesktopHolder(command) => write!(f, "{command}: {}", holder_rule()),
            Problem::EnvWordNotUnicode(n) => write!(f, "gate: --env word {n} is not valid Unicode"),
            Problem::EnvForwardNotSet(n) => write!(f, "gate: --env word {n} names a variable to forward, and it is not set"),
            Problem::EnvForwardNotUnicode(n) => write!(f, "gate: --env word {n} names a variable whose value is not Unicode"),
        }
    }
}

/// The line of a run that must state its reason, for `local`, a `critical` slot or both, in the caller's `spelling`.
fn reason_needed(local: bool, critical: bool, spelling: Spelling) -> &'static str {
    match (local, critical, spelling) {
        (true, false, Spelling::Cli) => "gate: --local needs --reason \"<why>\"",
        (false, true, Spelling::Cli) => "gate: --slot critical needs --reason \"<why>\"",
        (true, true, Spelling::Cli) => "gate: --local and --slot critical need --reason \"<why>\"",
        (true, false, Spelling::Compat) => "gate: -Local needs -Reason \"<why>\"",
        (false, true, Spelling::Compat) => "gate: -Slot critical needs -Reason \"<why>\"",
        (true, true, Spelling::Compat) => "gate: -Local and -Slot critical need -Reason \"<why>\"",
        (false, false, _) => unreachable!("a run that needs no reason is given no ReasonNeeded problem"),
    }
}

/// The hidden `gate box`'s own usage, said alone.
const BOX_USAGE: &str = concat!(
    "usage: gate box preflight|run|stop|boot|outputs|inflight|inputs|lfs|drain --stdin (the base64 JSON request as stdin's first line)\n",
    "       gate box prune --root <folder> [--keys <key>...]\n",
    "       gate box hold --root <root> --holder <text> --ceiling <seconds> [--wait <seconds>] -- <command> [args...]\n",
    "       gate box desktop-hold --root <folder> --holder <text> --ceiling <seconds> [--wait <seconds>]",
);

/// What a desktop hold's holder text must be, as its refusal says it after the command that refused it.
fn holder_rule() -> String {
    let marks: Vec<String> = HOLDER_MARKS.iter().map(char::to_string).collect();
    format!(
        "--holder must be 1 to {MOST_HOLDER_CHARS} characters of letters, digits, spaces and {}",
        marks.join(" ")
    )
}

/// The choices a seam may name, as a choice: `a or b`, `a, b or c`.
#[cfg(feature = "test-seams")]
fn one_of<'a>(choices: impl IntoIterator<Item = &'a str>) -> String {
    let choices: Vec<&str> = choices.into_iter().collect();
    match choices.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

fn missing_text(required: Required, spelling: Spelling) -> &'static str {
    match (required, spelling) {
        (Required::Slot, Spelling::Cli) => "--slot heavy|light|critical|none",
        (Required::Slot, Spelling::Compat) => "-Slot heavy|light|critical|none",
        (Required::Timeout, Spelling::Cli) => "--timeout <seconds>",
        (Required::Timeout, Spelling::Compat) => "-TimeoutSeconds <seconds>",
        (Required::Log, Spelling::Cli) => "--log <path>",
        (Required::Log, Spelling::Compat) => "-Log <path>",
        (Required::Command, _) => "the command after --",
        (Required::Seconds, _) => "--seconds <seconds>",
        (Required::Builders, _) => "--builders",
        (Required::Builder, _) => "--builder <host>",
        (Required::Holder, _) => "--holder \"<text>\"",
        (Required::Ceiling, _) => "--ceiling <seconds>",
    }
}
