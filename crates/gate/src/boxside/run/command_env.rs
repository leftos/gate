//! The command's environment, the engine paths resolved for it and its restricted token.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use gate_args::is_godot_console;
use gate_win32::{Job, RestrictedToken};
use gate_wire::EngineKind;

use crate::boxside::msys;
use crate::boxside::preflight::Git;
use crate::boxside::probe;
use crate::boxside::run::{Request, failed};
use crate::boxside::stamping;
use crate::console::Console;
use crate::environment::{BOX_EXE_VARIABLE, BOX_JOB_VARIABLE, Variables};
use crate::remote::git::ProgramPlace;
use crate::run::{ERROR_FILE_NOT_FOUND, find_program};

/// The environment [`command_variables`] composes for `request`'s run, with `job` the job the process runs in, handed as
/// the process reaches it ([`handed_job`]); else why the box's own path cannot be read.
pub(in crate::boxside) fn command_base_variables(request: &Request<'_>, job: &str) -> Result<Variables, String> {
    let run = format!("gate-box-{}", request.nonce);
    let exe = std::env::current_exe().map_err(|error| format!("the box's own path cannot be read: {error}"))?;
    let job = handed_job(job, gate_win32::own_session());
    Ok(command_variables(&request.env, &request.engine_env, &run, &job, &exe))
}

/// The environment the payload's command is started with: the box's own less the `EngineEnv` names `engine_env`
/// ([`box_variables`]), with the caller's `Env` pairs `env` set over it, then the gate's own settings for the run `run`
/// — the build-server settings ([`Variables::with_build_servers`]), git's `safe.directory` ([`with_safe_directory`]),
/// the Event Log logging provider off ([`with_event_log_off`]), and the box run's own names: [`BOX_JOB_VARIABLE`] the job `job` the command runs in, as the command reaches it
/// ([`handed_job`]), and [`BOX_EXE_VARIABLE`] the box's own image `exe`. The caller's pairs stand before every setting
/// the gate applies, so none of them can undo one.
pub(super) fn command_variables(env: &[(String, String)], engine_env: &[(String, EngineKind)], run: &str, job: &str, exe: &Path) -> Variables {
    with_event_log_off(with_safe_directory(box_variables(engine_env).with_caller(env).with_build_servers(run)))
        .with(BOX_JOB_VARIABLE, job)
        .with(BOX_EXE_VARIABLE, &exe.to_string_lossy())
}

/// The name of the variable a process reads its program folders from. Windows compares variable names without case, so
/// this is every spelling of it, `Path` among them.
pub(super) const PATH_VARIABLE: &str = "PATH";

/// The environment `variables` with Git's trusted `bin` at the front of its `PATH` ([`with_path_first`]), unless the
/// box finds none or the one it finds lies inside one of the run's own folders `refused` ([`msys::git_bin`]): then
/// they are left as they are and the command keeps the machine `PATH` it would have had.
pub(super) fn with_git_bin_first(variables: Variables, refused: &[PathBuf]) -> Variables {
    match msys::git_bin(&Git::find(), refused) {
        Some(bin) => with_path_first(variables, &bin),
        None => variables,
    }
}

/// `variables` with `folder` at the front of their `PATH`, set when there is none, so the command's own first word
/// resolves on the same `PATH` the command gets; a folder already first leaves them as they are, so no second entry of
/// it is added. The rest of the value is kept as it is, entries the box inherited included. A `PATH` or a `folder` that
/// is not Unicode, and a folder holding `;` or `"`, which would split or quote the value, leave `variables` untouched.
pub(super) fn with_path_first(variables: Variables, folder: &Path) -> Variables {
    let Some(folder) = folder.to_str() else {
        return variables;
    };
    if folder.contains([';', '"']) {
        return variables;
    }
    let Some(existing) = variables.get(PATH_VARIABLE).map(OsStr::to_os_string) else {
        return variables.with(PATH_VARIABLE, folder);
    };
    let Some(existing) = existing.to_str() else {
        return variables;
    };
    if existing.is_empty() {
        return variables.with(PATH_VARIABLE, folder);
    }
    if existing.split(';').next().is_some_and(|first| first.eq_ignore_ascii_case(folder)) {
        return variables;
    }
    variables.with(PATH_VARIABLE, &format!("{folder};{existing}"))
}

/// The name of the run's job `job` as the command reaches the object the box created: in session 0, where the box of
/// an ssh logon runs and where `Local\` is the global namespace, `Global\` in place of a leading `Local\`, so a desktop
/// command in the console session, whose own `Local\` names another object, reaches it too; in any other session, or
/// when the box's own `session` cannot be read, the name as created.
pub(super) fn handed_job(job: &str, session: io::Result<u32>) -> String {
    match (session, job.strip_prefix(r"Local\")) {
        (Ok(0), Some(rest)) => format!(r"Global\{rest}"),
        _ => job.to_owned(),
    }
}

/// The run's job `name`, made with the security a box run's job is made with ([`gate_win32::box_job_descriptor`]),
/// so the command may open it to list it, and kill-on-close when `kill_on_close` ([`Job::create_kill_on_close`]).
pub(in crate::boxside) fn box_run_job(name: &str, kill_on_close: bool) -> io::Result<Job> {
    let descriptor = gate_win32::token_facts().and_then(|facts| gate_win32::box_job_descriptor(&facts))?;
    if kill_on_close {
        Job::create_kill_on_close_secured(name, &descriptor)
    } else {
        Job::create_secured(name, &descriptor)
    }
}

/// The variable a command of a run with a chosen Godot version reads the Godot install it resolved from.
pub(super) const GODOT_PATH: &str = "GODOT_PATH";

/// The program the command's first word `word` runs in `place` and the environment `variables` it runs with, for a run
/// whose chosen Godot version is `godot`. With no version, the word is looked for as any other ([`find_program`]) and
/// the environment is left as it is.
///
/// With a version and the box's `GATE_GODOT_ROOT` set, the Godot program is the install of that version under the root
/// ([`probe::installed_godot`]) and nothing else: a Godot console word ([`gate_args::is_godot_console`]) runs it, and
/// with no such install fails to start, never falling back to the `PATH`. With a version and no root, a Godot console
/// word is looked for as any other word, and the Godot program is the one it runs, or, for any other word, the
/// `Godot_console.exe` the `PATH` holds. `GODOT_PATH` is set over every other value the environment holds for it, the
/// caller's having been refused, to the Godot program found; with none found, every value it holds is removed, so an
/// inherited one never passes for the gate's.
pub(super) fn resolved_command(godot: Option<&str>, word: &str, variables: Variables, place: &Path) -> (Variables, Result<PathBuf, String>) {
    let Some(version) = godot else {
        let found = find_program(word, &variables, place);
        return (variables, found);
    };
    let (found, godot_program) = match (is_godot_console(word), variables.get("GATE_GODOT_ROOT")) {
        (true, Some(root)) => {
            let installed = probe::installed_godot(root, version);
            (
                installed.clone().ok_or_else(|| gate_win32::win32_message(ERROR_FILE_NOT_FOUND)),
                installed,
            )
        }
        (true, None) => {
            let found = find_program(word, &variables, place);
            let godot_program = found.as_ref().ok().cloned();
            (found, godot_program)
        }
        (false, Some(root)) => (find_program(word, &variables, place), probe::installed_godot(root, version)),
        (false, None) => (find_program(word, &variables, place), find_program(probe::GODOT, &variables, place).ok()),
    };
    let variables = match godot_program {
        Some(program) => variables.with(GODOT_PATH, &program.to_string_lossy()),
        None => variables.without(GODOT_PATH),
    };
    (variables, found)
}

/// The variable a command of a run with a chosen Unreal Engine version reads the engine folder it resolved from.
pub(super) const UE_ROOT: &str = "UE_ROOT";

/// The box's own environment as every process it starts for a run's repo gets it — the command, a package install, a
/// tool restore — before what each sets over it: the box's process environment less any `UE_ROOT` it inherited and any
/// value of the run's `EngineEnv` names `engine_env`, of either kind ([`without_engine`]), so none of them sees an
/// engine the run did not choose.
pub(in crate::boxside) fn box_variables(engine_env: &[(String, EngineKind)]) -> Variables {
    without_engine(Variables::from_process(), engine_env)
}

/// `inherited` with every value it holds for `UE_ROOT` and for each of the names `engine_env`, of either kind, removed.
pub(super) fn without_engine(inherited: Variables, engine_env: &[(String, EngineKind)]) -> Variables {
    engine_env
        .iter()
        .fold(inherited.without(UE_ROOT), |variables, (name, _)| variables.without(name))
}

/// The Unreal Engine install a run whose chosen version is `unreal` uses, resolved once for all its commands: the
/// install of that version under `root`, the box's `GATE_UNREAL_ROOT`, a root overlapping none of the run's folders
/// `refused` ([`probe::installed_unreal`]); `Ok(None)` with no version. `Err` with the line
/// `gate: could not resolve unreal <version>: <why>` when the version does not resolve.
pub(super) fn resolved_engine(unreal: Option<&str>, root: Option<&OsStr>, refused: &[PathBuf]) -> Result<Option<PathBuf>, String> {
    let Some(version) = unreal else {
        return Ok(None);
    };
    let worktrees: Vec<&Path> = refused.iter().map(PathBuf::as_path).collect();
    root.ok_or_else(|| format!("{} is not set", probe::UNREAL_ROOT))
        .and_then(|root| probe::installed_unreal(root, version, &worktrees))
        .map(Some)
        .map_err(|why| format!("gate: could not resolve unreal {version}: {why}"))
}

/// The environment `variables` of a command of a run whose engine resolved to `engine` ([`resolved_engine`]): with
/// one, `UE_ROOT` set over every other value they hold for it, the caller's having been refused, to that engine's
/// folder, and then each of the unreal `EngineEnv` names of `engine_env` set to the same folder, over a caller's pair
/// for it; with none, as they are, the box's inherited values already gone ([`box_variables`]). `Err` with the line the
/// engine failed to resolve with. The command's first word is never read.
pub(super) fn with_unreal(
    engine: &Result<Option<PathBuf>, String>,
    engine_env: &[(String, EngineKind)],
    variables: Variables,
) -> Result<Variables, String> {
    match engine {
        Ok(None) => Ok(variables),
        Ok(Some(folder)) => {
            let folder = folder.to_string_lossy();
            let variables = variables.with(UE_ROOT, &folder);
            Ok(named_of(engine_env, EngineKind::Unreal).fold(variables, |variables, name| variables.with(name, &folder)))
        }
        Err(line) => Err(line.clone()),
    }
}

/// The `blender.exe` of the Blender install a run whose chosen version is `blender` uses, resolved once for all its
/// commands: the install that version resolves to under `root`, the box's `GATE_BLENDER_ROOT`, a root overlapping none
/// of the run's folders `refused`, its `blender.exe` run in the place the box's own environment `variables` make
/// ([`probe::installed_blender`]); `Ok(None)` with no version. `Err` with the line
/// `gate: could not resolve blender <version>: <why>` when the version does not resolve.
pub(super) fn resolved_blender(
    blender: Option<&str>,
    root: Option<&OsStr>,
    variables: Variables,
    refused: &[PathBuf],
) -> Result<Option<PathBuf>, String> {
    let Some(version) = blender else {
        return Ok(None);
    };
    let worktrees: Vec<&Path> = refused.iter().map(PathBuf::as_path).collect();
    root.ok_or_else(|| format!("{} is not set", probe::BLENDER_ROOT))
        .and_then(|root| ProgramPlace::new(variables).map(|place| (root, place)))
        .and_then(|(root, place)| probe::installed_blender(root, version, &place, &worktrees))
        .map(Some)
        .map_err(|why| format!("gate: could not resolve blender {version}: {why}"))
}

/// The environment `variables` of a command of a run whose Blender resolved to `blender` ([`resolved_blender`]): with
/// one, each of the blender `EngineEnv` names of `engine_env` set to its `blender.exe`, over a caller's pair for it;
/// with none, as they are, the box's inherited values already gone ([`box_variables`]). `Err` with the line the install
/// failed to resolve with.
pub(super) fn with_blender(
    blender: &Result<Option<PathBuf>, String>,
    engine_env: &[(String, EngineKind)],
    variables: Variables,
) -> Result<Variables, String> {
    match blender {
        Ok(None) => Ok(variables),
        Ok(Some(program)) => {
            let program = program.to_string_lossy();
            Ok(named_of(engine_env, EngineKind::Blender).fold(variables, |variables, name| variables.with(name, &program)))
        }
        Err(line) => Err(line.clone()),
    }
}

/// The names of `engine_env` whose kind is `kind`, in order.
fn named_of(engine_env: &[(String, EngineKind)], kind: EngineKind) -> impl Iterator<Item = &str> {
    engine_env.iter().filter(move |(_, named)| *named == kind).map(|(name, _)| name.as_str())
}

/// The variable that counts the config entries git reads from the environment.
pub(super) const GIT_CONFIG_COUNT: &str = "GIT_CONFIG_COUNT";

/// `variables` with one more config entry for git, `safe.directory` set to `*`, so a git the command runs trusts the
/// work folder whoever owns it: the restricted token's user owns none of the folders the box made. The entry takes the
/// index `GIT_CONFIG_COUNT` holds, 0 when it is unset, and the count grows by one. A count git refuses
/// ([`git_config_count`]), or one at `i32::MAX` that one more entry would take past what git accepts, leaves
/// `variables` as they are.
pub(in crate::boxside) fn with_safe_directory(variables: Variables) -> Variables {
    let index = match variables.get(GIT_CONFIG_COUNT) {
        None => 0,
        Some(count) => match git_config_count(count) {
            Some(index) if index < i32::MAX.cast_unsigned() => index,
            _ => return variables,
        },
    };
    variables
        .with(GIT_CONFIG_COUNT, &(index + 1).to_string())
        .with(&format!("GIT_CONFIG_KEY_{index}"), "safe.directory")
        .with(&format!("GIT_CONFIG_VALUE_{index}"), "*")
}

/// `variables` with the Event Log logging provider of a .NET host turned off: `Logging__EventLog__LogLevel__Default`
/// and the colon spelling `Logging:EventLog:LogLevel:Default`, which .NET reads as the same key, both set to `None`,
/// replacing every value the box inherited for each name, names compared as Windows compares them. A colon is a legal
/// character in a Windows variable name, so the two names are different ones to [`Variables::with`] and an inherited
/// colon form would otherwise survive beside the `None` under the underscore form, whichever of them .NET reads first.
///
/// The command runs with a restricted copy of the box's token ([`restricted_token`]), which holds neither
/// Administrators nor INTERACTIVE, the only groups the Windows Application log lets write that a restricted copy of
/// that token could hold. The variable keeps a default .NET host, whose logging turns the provider on, working on a
/// builder that lacks the grant a builder's setup gives its user to that log (a fresh or reimaged one); there, its
/// first Warning would fail with `Win32Exception 5` and take the host down. Off, the host writes nothing to the Event
/// Log, and its console output, which the gate captures, is unchanged.
pub(super) fn with_event_log_off(variables: Variables) -> Variables {
    variables
        .with("Logging__EventLog__LogLevel__Default", "None")
        .with("Logging:EventLog:LogLevel:Default", "None")
}

/// The count `GIT_CONFIG_COUNT` holds, read as git reads it, with `strtoul` taking the whole value: an empty value is
/// 0; else leading whitespace is skipped, then an optional `+` and decimal digits to the end of the value, at most
/// `i32::MAX`. `None` for anything else, which git refuses, a value of whitespace alone included, as `strtoul` then
/// converts nothing and leaves the whole value unread.
fn git_config_count(count: &OsStr) -> Option<u32> {
    let text = count.to_str()?;
    if text.is_empty() {
        return Some(0);
    }
    let text = text.trim_start_matches([' ', '\t', '\n', '\x0B', '\x0C', '\r']);
    let digits = text.strip_prefix('+').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|&count| count <= i32::MAX.cast_unsigned())
}

/// A restricted copy of the box's token for the command ([`RestrictedToken::of_this_process`]): not elevated, at
/// medium integrity at most, owning the objects it creates as the user, and with the ssh logon's NETWORK group
/// deny-only, so a check for that group, as WMI's check for a remote caller is, no longer finds it, while deny entries
/// naming NETWORK still apply. `None` when it cannot be made, said on the
/// console: the command then runs with the box's own token.
pub(super) fn restricted_token(console: &mut Console) -> Option<RestrictedToken> {
    match RestrictedToken::of_this_process() {
        Ok(token) => Some(token),
        Err(error) => {
            stamping::err(console, &own_token_line(&error));
            None
        }
    }
}

/// The command's restricted token ([`restricted_token`]); for a run with LFS content, which never runs on the box's own
/// token, a token that cannot be made fails the start instead: `Err` with status 1, its line said.
pub(super) fn command_token(request: &Request<'_>, console: &mut Console) -> Result<Option<RestrictedToken>, u32> {
    if !request.carries_lfs() {
        return Ok(restricted_token(console));
    }
    RestrictedToken::of_this_process().map(Some).map_err(|error| {
        failed(
            console,
            &format!("cannot make the command's restricted token, and {LFS_OWN_TOKEN}: {error}"),
        )
    })
}

/// Why a run with LFS content does not fall back to the box's own token.
pub(super) const LFS_OWN_TOKEN: &str = "a run with LFS content never runs with the builder session's own token";

/// The line saying the command runs with the box's own token, as its restricted one could not be made or started
/// with, for `error`.
pub(super) fn own_token_line(error: &dyn std::fmt::Display) -> String {
    format!("gate: the command runs with the builder session's own token: {error}")
}

/// Win32's `ERROR_ACCESS_DENIED`, the refusal the token seam stands in for.
pub(super) const ACCESS_DENIED: u32 = 5;
