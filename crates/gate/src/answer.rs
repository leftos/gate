//! What the gate answers for a command line: the lines it says on stdout and stderr, and the exit status.

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

use gate_args::{ExpectRequest, Invocation, Problem, RunRequest, Spelling, StopRequest, USAGE, parse};
use gate_wire::build_version;

use crate::console::Console;
use crate::request_json;
use crate::resolve::{self, Environment};

/// The status of a step that failed with no status of its own.
pub(crate) const FAILED_STATUS: u8 = 1;
/// The status of a usage error: a missing, unknown or invalid input, or a word the command cannot take.
pub(crate) const USAGE_STATUS: u8 = 2;

/// The caller guide `gate help agents` prints, as it was when this gate was built.
const AGENT_GUIDE: &str = include_str!("../../../docs/agents.md");

/// How the gate was started: its command line without the program name, as it was given, and the folder it was started
/// in, before any `--cd`; empty when that folder could not be read. A stale run hands both to the installed gate.
pub(crate) struct Invoked {
    pub args: Vec<OsString>,
    pub folder: PathBuf,
}

/// What the gate was started with: the variables it read and how it was invoked.
pub(crate) struct Started<'a> {
    pub environment: &'a Environment,
    pub invoked: &'a Invoked,
}

/// Says the answer for `args`, the command line without the program name, through `console`, and returns the exit
/// status: a 32-bit code, since a run passes its command's whole exit code through.
pub(crate) fn answer(args: Vec<OsString>, environment: &Environment, console: &mut Console) -> u32 {
    let given = args.clone();
    match parse(args) {
        Ok(Invocation::Version) => {
            console.out(&format!("gate {}", build_version()));
            0
        }
        Ok(Invocation::Help) => {
            console.out(USAGE);
            0
        }
        Ok(Invocation::HelpAgents) => {
            // `out` ends the line itself, so the guide's own final line feed goes.
            console.out(AGENT_GUIDE.strip_suffix('\n').unwrap_or(AGENT_GUIDE));
            0
        }
        Ok(Invocation::Run(request)) => run(&request, given, environment, console),
        Ok(Invocation::StopTree(request)) => u32::from(stop_tree(&request, environment, console)),
        Ok(Invocation::Cutover(request)) => crate::cutover::cutover(&request, environment, console),
        Ok(Invocation::Push(request)) => crate::push::push(&request, environment, console),
        Ok(Invocation::Drain(request)) => crate::drain_cmd::drain(&request, environment, console),
        Ok(Invocation::DesktopHold(request)) => crate::desktop_hold_cmd::desktop_hold(&request, environment, console),
        Ok(Invocation::Prune(request)) => crate::prune_cmd::prune(&request, environment, console),
        Ok(Invocation::Remote(request)) => crate::remote_cmd::remote(&request, environment, console),
        Ok(Invocation::RemoteMatch(request)) => crate::remote_cmd::remote_match(&request, environment, console),
        Ok(Invocation::RemoteMove(request)) => crate::remote_move::remote_move(&request, environment, console),
        Ok(Invocation::Check(request)) => crate::check::check(&request, console),
        Ok(Invocation::Warm(request)) => crate::warm::warm(&request, environment, console),
        Ok(Invocation::Burn(request)) => crate::burn::burn(&request, console),
        Ok(Invocation::Expect(request)) => u32::from(expect(&request, environment, console)),
        Ok(Invocation::CsharpFormat(request)) => crate::csharp_format::format(&request, console),
        Ok(Invocation::Box(request)) => crate::boxside::answer(&request, console),
        Err(problems) => u32::from(usage_error(&problems, console)),
    }
}

fn usage_error(problems: &[Problem], console: &mut Console) -> u8 {
    for problem in problems {
        console.err(&problem.to_string());
    }
    // `gate box` is hidden, so its own usage line is said alone, without the published usage.
    if !matches!(problems, [Problem::BoxUsage]) {
        console.err(USAGE);
    }
    USAGE_STATUS
}

fn run(request: &RunRequest, args: Vec<OsString>, environment: &Environment, console: &mut Console) -> u32 {
    // Read before `--cd` is entered: the folder a handed-over run starts in, so a relative `--cd` or log reads alike.
    let invoked = Invoked {
        args,
        folder: std::env::current_dir().unwrap_or_default(),
    };
    let resolved = resolve::root(request.state_dir.as_deref(), environment).and_then(|root| {
        let log = if request.print_request {
            resolve::log_in(&request.log, request.cd.as_deref())?
        } else {
            enter(request.cd.as_deref(), request.spelling)?;
            resolve::log(&request.log)?
        };
        Ok((log, root))
    });
    match resolved {
        Err(line) => {
            console.err(&line);
            u32::from(USAGE_STATUS)
        }
        Ok((log, root)) if request.print_request => {
            console.out(&request_json::run(request, &log, &root));
            0
        }
        Ok((log, root)) => {
            let started = Started {
                environment,
                invoked: &invoked,
            };
            crate::run::run(request, &log, &root, &started, console)
        }
    }
}

/// `ERROR_PATH_NOT_FOUND`: a folder on the path is missing.
const ERROR_PATH_NOT_FOUND: i32 = 3;
/// `ERROR_DIRECTORY`: the path names a file, not a folder.
const ERROR_DIRECTORY: i32 = 267;

/// Makes `cd` (`--cd`, a relative path read against the caller's folder) the gate's working directory, so the run, its
/// routing, its command and its journal lines all take it as the folder the gate was started in. Called after the state
/// root is made absolute, which stays the caller's, and before the log is, so a relative log is read against `cd`, and
/// before any slot is taken. Only a folder on a drive is entered: a UNC, verbatim or device path is refused before any
/// filesystem call. Each line names the flag as the caller spelled it.
pub(crate) fn enter(cd: Option<&Path>, spelling: Spelling) -> Result<(), String> {
    let Some(given) = cd else {
        return Ok(());
    };
    let flag = match spelling {
        Spelling::Cli => "--cd",
        Spelling::Compat => "-Cd",
    };
    let shown = gate_router::escaped(&given.to_string_lossy());
    let cannot = |error: &io::Error| format!("gate: cannot run in {flag} {shown}: {error}");
    let folder = std::path::absolute(given).map_err(|error| cannot(&error))?;
    if !on_a_drive(&folder) {
        return Err(format!("gate: {flag} {shown} is not a folder on a drive"));
    }
    std::env::set_current_dir(&folder).map_err(|error| {
        if is_not_a_folder(&error) {
            format!("gate: {flag} {shown} is not a folder")
        } else {
            cannot(&error)
        }
    })
}

/// Whether the absolute `folder` starts with a drive letter, `X:`, and not a UNC, verbatim or device prefix.
fn on_a_drive(folder: &Path) -> bool {
    matches!(folder.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
}

/// Whether entering a folder failed because there is no folder there: nothing at the path, or a file.
fn is_not_a_folder(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
        || matches!(error.raw_os_error(), Some(ERROR_PATH_NOT_FOUND | ERROR_DIRECTORY))
}

fn stop_tree(request: &StopRequest, environment: &Environment, console: &mut Console) -> u8 {
    match resolve::root(request.state_dir.as_deref(), environment) {
        Err(line) => {
            console.err(&line);
            USAGE_STATUS
        }
        Ok(root) if request.print_request => {
            console.out(&request_json::stop_tree(request, &root));
            0
        }
        Ok(root) => crate::stop_tree::stop_tree(request.pid, &root.root, console),
    }
}

fn expect(request: &ExpectRequest, environment: &Environment, console: &mut Console) -> u8 {
    match resolve::root(request.state_dir.as_deref(), environment) {
        Err(line) => {
            console.err(&line);
            USAGE_STATUS
        }
        Ok(root) => crate::expect::expect(request, &root.path, console),
    }
}
