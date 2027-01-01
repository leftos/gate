//! The check of a builder `remote.json` lists: the repo's `.gate/toolchain.toml`, `.gate/siblings.toml` (or their
//! copies in its declarations folder) and root `global.json` read from disk as this PC's check reads them, then one
//! bounded call of the builder's `gate box preflight`, as a routed run's preflight is made, with the repo's own
//! work-folder key and the manifest's tools as its `Needs`, git-lfs among them when a `.gitattributes` git tracks in
//! the worktree, at any depth, names the LFS filter. The preflight readies only the work folder the next routed run of
//! the repo would ready, and its answer is read with the remote client's own readers: the builder's gate build, the
//! folders it created, its SDK list, what it found of each tool, and whether its work folder is warm for the
//! worktree's warm-up file. The warm-up's items are this PC's, its record said only when it names the builder checked.
//! A Windows builder with a `data` address then gets a second, bounded call, `gate box channel-check`, whose data channel
//! the PC dials at the port the box's channel line names, the box's lines read as they come.

use std::fs::File;
use std::io::BufReader;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gate_args::{BoxVerb, CheckRequest, CheckSeams};
use gate_router::{Builder, Config, Place, escaped, repo_name, work_folder_key};
use gate_state::v1;
use gate_win32::PipedConsole;
use gate_wire::slots::BoxSlots;
use jiff::Timestamp;

use crate::answer::{FAILED_STATUS, USAGE_STATUS};
use crate::check::local::{self, Declarations, Declared, SiblingsFile, WarmSources, Warmed};
use crate::check::report::{self, At, Checked, DataChannel, Problem, Tool, Warmup};
use crate::console::Console;
use crate::environment::Variables;
use crate::push;
use crate::remote::channel::{self, Probed};
use crate::remote::drain::{self, Drain};
use crate::remote::git::{self, GitError, ProgramCall, ProgramOutput, ProgramPlace};
use crate::remote::launch;
use crate::remote::lfs;
use crate::remote::payload::{self, Location};
use crate::remote::toolchain::{self, Reported};
use crate::remote::transport::ssh::Ssh;
use crate::remote::transport::{Program, Transport, Wire};
use crate::remote::{
    SSH_FAILED, Warm, box_slots_cached, box_slots_of, created_of, install_why, no_box, other_build, reboot_pending, root_busy_why, root_why, sdks_of,
    shell_said, their_version, warm_of,
};
use crate::route;
use crate::tailscale;
use gate_wire::{WEDGED_LINE, build_version, channel_prefix};

/// How long the builder's call may take before it is ended: the box's tool probes and SDK list take up to 30 s, and
/// ssh's connection up to 10 s more.
const BOUND: Duration = Duration::from_secs(120);
/// How long the data channel's probe call may take before it is ended: 45 s, the PC's 10 s connect wait, the box's 10 s
/// accept window and 10 s proof wait, and 15 s for ssh's connection and the box's start.
const CHANNEL_BOUND: Duration = Duration::from_secs(45);
/// What a failure to end a call that outlived its bound says after the late line, before why.
const NOT_STOPPED: &str = "could not be stopped: ";
/// The status of a preflight the box refused, its drain's among them ([`crate::remote::REFUSED`]).
const DRAIN_REFUSED: i32 = 75;

/// The one line of a check the builder's `drain` refused: the barrier's times, left out when the box said none stands.
fn drained_line(drain: Drain) -> String {
    let times = drain.times().map_or_default(|times| format!(" ({times})"));
    format!("gate: check: the builder is drained{times}; nothing was checked; check again after gate drain --lift")
}

/// Checks the builder `host` for the repo the working folder is in and says what it found through `console`; returns
/// the exit status: 0 when nothing is missing, 1 when something is or the check could not run, 2 for a host
/// `remote.json` does not list.
pub(crate) fn check(request: &CheckRequest, host: &str, console: &mut Console) -> u32 {
    let (builder, config) = match listed(host) {
        Ok(listed) => listed,
        Err((status, line)) => {
            console.err(&line);
            return u32::from(status);
        }
    };
    let host = builder.alias.as_str();
    let place = match local::placed() {
        Ok(Some(place)) => place,
        Ok(None) => return failed(console, "check: not in a git repository"),
        Err(why) => return failed(console, &format!("check: {why}")),
    };
    let mut transport = match transport(&request.seams, host, &config) {
        Ok(transport) => transport,
        Err(line) => return failed(console, &line),
    };
    // The worktree is known only now: a transport whose program lies inside it starts nothing.
    if let Err(why) = transport.judge(Path::new(&place.root)) {
        return failed(console, &format!("check: {host}: {why}"));
    }
    let bound = request.seams.remote_timeout_ms.map_or(BOUND, Duration::from_millis);
    let drain = request.seams.probe_drain_ms.map_or(launch::DRAIN, Duration::from_millis);
    match asked(&*transport, &builder, &place, bound, drain) {
        Ok(mut asked) => {
            for line in &asked.said {
                console.err(line);
            }
            // Read just after the preflight's ssh call, while the tailnet peer is active.
            let reads = tailscale::Reads {
                worktree: Path::new(&place.root),
                interrupt: None,
                launch_guard: None,
            };
            asked.checked.tailscale = Some(tailscale::path_to(host, request.seams.tailscale_status.as_deref(), reads));
            // A box that refused its work root refused the preflight: its channel is not probed either.
            if asked.checked.root_problem.is_none() {
                let channel_bound = request.seams.check_channel_ms.map_or(CHANNEL_BOUND, Duration::from_millis);
                asked.checked.data_channel = channel_probed(&*transport, &builder, channel_bound);
            }
            let at = At::Builder {
                host,
                key: &asked.key,
                os: builder.os,
            };
            super::say(&report::said(at, &asked.checked), console)
        }
        Err(line) => failed(console, &line),
    }
}

/// Says `line` on stderr; the status of a check that could not run.
fn failed(console: &mut Console, line: &str) -> u32 {
    console.err(line);
    u32::from(FAILED_STATUS)
}

/// The builder `remote.json` lists as `host` ([`gate_router::Config::named_builder`]), and the file read. Else the
/// status and the line: 2 for a host it does not list, 1 for a routing file that is not there or cannot be used.
fn listed(host: &str) -> Result<(Builder, Config), (u8, String)> {
    let cannot = |why: String| (FAILED_STATUS, format!("check: {}: remote.json {why}", escaped(host)));
    let path = route::remote_json_path(std::env::var_os("LOCALAPPDATA").as_deref())
        .ok_or_else(|| cannot("cannot be found: LOCALAPPDATA is not an absolute folder".to_owned()))?;
    let config = match route::read_remote_json(&path) {
        Ok(Some(config)) => config,
        Ok(None) => return Err(cannot(format!("not found at {}", path.display()))),
        Err(problem) => return Err(cannot(format!("is ignored: {}", problem.reason))),
    };
    let builder = config
        .named_builder(host)
        .map_err(|why| cannot(format!("is ignored: {why}")))?
        .ok_or_else(|| (USAGE_STATUS, format!("gate check: {} is not a builder remote.json lists", escaped(host))))?;
    Ok((builder, config))
}

/// The way to the builder `host`: the local transport `--test-remote-transport` names, else the ssh `config` names or
/// the one found along the gate's own `PATH`. Else the line saying why the local transport cannot be used, or why ssh
/// cannot be found.
#[cfg(feature = "test-seams")]
fn transport(seams: &CheckSeams, host: &str, config: &Config) -> Result<Box<dyn Transport>, String> {
    match &seams.remote_transport {
        Some(named) => crate::remote::local_transport(named, seams.remote_ssh.as_deref()).map(|local| Box::new(local) as Box<dyn Transport>),
        None => ssh(host, config),
    }
}

/// The way to the builder `host`: the ssh `config` names, else the one found along the gate's own `PATH`; else the
/// line saying why it cannot be found.
#[cfg(not(feature = "test-seams"))]
fn transport(_seams: &CheckSeams, host: &str, config: &Config) -> Result<Box<dyn Transport>, String> {
    ssh(host, config)
}

/// The ssh `config` names, else the one found along the gate's own `PATH`; else the line of the builder `host` saying
/// why it cannot be found.
fn ssh(host: &str, config: &Config) -> Result<Box<dyn Transport>, String> {
    Ssh::find(config.ssh())
        .map(|ssh| Box::new(ssh) as Box<dyn Transport>)
        .map_err(|why| format!("check: {host}: {why}"))
}

/// A builder that answered: what it has, the work-folder key it was asked about, and the lines to say on stderr of its
/// box slots line or their cache.
struct Asked {
    checked: Checked,
    key: String,
    said: Vec<String>,
}

/// What `builder`, reached over `transport` within `bound`, the call's readers given `drain` once it has exited, and laid
/// out by its profile ([`Transport::profile`]), has of what the repo at `place` declares; else the line saying why it
/// could not be checked.
fn asked(transport: &dyn Transport, builder: &Builder, place: &Place, bound: Duration, drain: Duration) -> Result<Asked, String> {
    let host = builder.alias.as_str();
    let profile = transport.profile(builder);
    let root = Path::new(&place.root);
    let repo = repo_name(&place.checkout);
    let mut declarations = Declarations::from_process(&repo);
    let mut declared = local::declared(root, &mut declarations);
    if uses_lfs(root)? {
        toolchain::add_git_lfs(&mut declared.manifest);
    }
    let needs = toolchain::needs_of(&declared.manifest);
    let key = work_folder_key(&place.root);
    // A check takes no place in the drain's line: it sends no session and asks for no ticket.
    let location = Location {
        no_ticket: true,
        ..Location::under(&profile, &repo, &key, &payload::job_nonce())
    };
    let input = payload::input(&payload::preflight_word(&location, &needs, &[], &payload::run_nonce(), false), None);
    let sent: Vec<String> = needs.into_iter().map(|(name, _)| name).collect();
    let program = transport.call(host, &profile.line(BoxVerb::Preflight), Wire::Plain);
    let heard = called(&program, bound, drain, input.as_bytes()).map_err(|failure| failure.line(host))?;
    let at = Timestamp::now();
    if let Some(line) = refusal(host, profile.root(), &heard) {
        return Err(line);
    }
    let answer = Answer {
        host,
        sent: &sent,
        lines: &heard.lines,
        last_error: heard.last_error.as_deref(),
    };
    let siblings = local::read_siblings_file(root, &mut declarations, &mut declared.problems);
    let sources = WarmSources::from_process(&repo, declarations);
    let (box_slots, problems) = box_slots_heard(&heard, builder.id.as_deref(), &sources.state, at);
    let said = problems.into_iter().map(|problem| format!("check: {host}: {problem}")).collect();
    let warmed = warm_items(&place.root, sources, host, &heard.lines, &mut declared.problems);
    let mut checked = answer.checked(declared, repo, place.root.clone(), &siblings, warmed.unreadable);
    checked.warmup = warmed.items;
    checked.read_from = warmed.declarations.read_from;
    checked.shadowed = warmed.declarations.shadowed;
    checked.declarations_problem = warmed.declarations.problem;
    checked.root_problem = root_problem(&heard);
    checked.box_slots = box_slots;
    Ok(Asked { checked, key, said })
}

/// [`box_slots_read`] of the preflight `heard`, unless its box refused its work root: a routed run takes that preflight
/// as a refusal and leaves the cache as it is, so the check reads no slots and leaves it too.
fn box_slots_heard(heard: &Heard, id: Option<&str>, state: &Result<PathBuf, String>, at: Timestamp) -> (Option<BoxSlots>, Vec<String>) {
    if root_problem(heard).is_some() {
        return (None, Vec::new());
    }
    box_slots_read(&heard.lines, id, state, at)
}

/// The builder's own slots its preflight `lines` said, for the report, and the problems to say, with no prefix. They
/// are cached, read at `at`, as the builder whose id is `id`'s in the state root `state`, or that cache removed when
/// they said none or a malformed line, as a routed run's preflight does ([`box_slots_cached`]); with no state root,
/// a malformed line is said and slots that read are said as not cached.
fn box_slots_read(lines: &[String], id: Option<&str>, state: &Result<PathBuf, String>, at: Timestamp) -> (Option<BoxSlots>, Vec<String>) {
    let state = match state {
        Ok(state) => return box_slots_cached(lines, &v1::box_slots_path(state, id), at),
        Err(why) => why,
    };
    match box_slots_of(lines) {
        Ok(Some(slots)) => (Some(slots), vec![format!("cannot write the box slots cache: {}", escaped(state))]),
        Ok(None) => (None, Vec::new()),
        Err(problem) => (None, vec![problem]),
    }
}

/// Whether the repo at the worktree `root` uses LFS, as routing judges it ([`lfs::tracks_lfs_filter`]); else the line
/// saying why git could not list its `.gitattributes` files.
fn uses_lfs(root: &Path) -> Result<bool, String> {
    // The call is given no interrupt.
    lfs::tracks_lfs_filter(root, git::GitBounds::DEFAULT, None).map_err(|error| {
        let why = match error {
            GitError::Failed(why) | GitError::OverCap(why) => why,
            GitError::Interrupted => "git was interrupted".to_owned(),
        };
        format!("check: cannot list the worktree's .gitattributes files: {why}")
    })
}

/// The warm-up of a builder check of `host` for the worktree root `root`, from `sources`: this PC's
/// ([`local::warmup`]), the record said only when it names `host` or cannot be read, then, when the repo consents and
/// its warm-up file parsed, what the preflight's `lines` say of the builder's work folder against that file's hash.
/// Each problem of the file is added to `problems`.
fn warm_items(root: &str, sources: WarmSources, host: &str, lines: &[String], problems: &mut Vec<Problem>) -> Warmed {
    let mut warmed = local::warmup(root, sources, Some(host), problems);
    let builder = warmed.hash.as_deref().map(|hash| builder_warmth(lines, hash));
    warmed.items.extend(builder);
    warmed
}

/// What the builder's preflight `lines` say of its work folder's warm-up, as the client reads them ([`warm_of`]): warm
/// only when its `.warm` holds `hash`, the hash of the worktree's warm-up file.
fn builder_warmth(lines: &[String], hash: &str) -> Warmup {
    Warmup::Builder {
        warm: matches!(warm_of(lines), Warm::Hash(said) if said == hash),
    }
}

/// What the builder's call said: its exit status, its standard output's lines, its standard error's lines, and the last
/// of those that is not blank.
struct Heard {
    status: Option<i32>,
    lines: Vec<String>,
    errors: Vec<String>,
    last_error: Option<String>,
}

/// Why the builder's call gave no answer: an unreachable builder, or any other failure of the call.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Unreachable(String),
    Other(String),
}

impl Failure {
    /// The line of the builder `host` saying it.
    fn line(&self, host: &str) -> String {
        match self {
            Failure::Unreachable(why) => format!("check: {host}: unreachable: {why}"),
            Failure::Other(why) => format!("check: {host}: {why}"),
        }
    }
}

/// Makes the one call `program`, fed `input` on its standard input, bounded at `bound`, its readers given `drain` once
/// it has exited, and never made again, as the client's programs other than git run ([`git::program_output`]); else why
/// it could not be made or did not end in time.
fn called(program: &Program, bound: Duration, drain: Duration, input: &[u8]) -> Result<Heard, Failure> {
    let shown = program.program.to_string_lossy();
    let words: Vec<String> = program.args.iter().map(|word| word.to_string_lossy().into_owned()).collect();
    let args: Vec<&str> = words.iter().map(String::as_str).collect();
    let call = ProgramCall {
        program: &shown,
        args: &args,
        limit: bound,
        drain,
        interrupt: None,
        worktrees: &[],
        console: PipedConsole::Attached,
        stdin: Some(input),
        launch_guard: None,
    };
    let place = ProgramPlace::new(Variables::from_process()).map_err(Failure::Other)?;
    match git::program_output(&call, &place) {
        Ok(Some(output)) => Ok(heard(&output)),
        Ok(None) => Err(Failure::Other(format!("cannot run {shown}: it is not found"))),
        Err(error) => Err(failure(error, &call.late_line(), &shown, bound)),
    }
}

/// Why a call ended in `error` gave no answer, its program shown as `shown`: an unreachable builder for the line it is
/// ended with past its `bound`, `late`, alone; any other failure as it is, the whole call's words, which `late` starts
/// with, shown as the program alone, so no line carries ssh's options. A late call whose job could not be
/// ended says why, read from what follows `late` alone, in either form git's calls say it: `, and could not be
/// stopped: <why>` or `, and <program> could not be stopped: <why>`.
fn failure(error: GitError, late: &str, shown: &str, bound: Duration) -> Failure {
    let limit = git::spelled_limit(bound);
    let named = late.strip_suffix(&format!(" did not answer in {limit}")).unwrap_or(late);
    match error {
        GitError::Failed(why) if why == late => Failure::Unreachable(format!("no answer in {limit}")),
        GitError::Failed(why) => match not_stopped(&why, late, shown) {
            Some(kill) => Failure::Other(format!("no answer in {limit}, and ssh {NOT_STOPPED}{kill}")),
            None => Failure::Other(why.replace(named, shown)),
        },
        GitError::OverCap(why) => Failure::Other(why.replace(named, shown)),
        GitError::Interrupted => Failure::Other("the call was interrupted".to_owned()),
    }
}

/// Why the job of a call that outlived its bound could not be ended, from `why`, its end: what follows the late line
/// `late` and `, and `, then `could not be stopped: ` or the program `shown` and it; `None` for any other end.
fn not_stopped<'a>(why: &'a str, late: &str, shown: &str) -> Option<&'a str> {
    let rest = why.strip_prefix(late)?.strip_prefix(", and ")?;
    rest.strip_prefix(NOT_STOPPED)
        .or_else(|| rest.strip_prefix(shown)?.strip_prefix(' ')?.strip_prefix(NOT_STOPPED))
}

/// What `output` says, read as text.
fn heard(output: &ProgramOutput) -> Heard {
    let lines = String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect();
    let errors: Vec<String> = String::from_utf8_lossy(&output.stderr).lines().map(str::to_owned).collect();
    let last_error = errors.iter().rev().find(|line| !line.trim().is_empty()).cloned();
    Heard {
        status: output.status.code(),
        lines,
        errors,
        last_error,
    }
}

/// What the probe of `builder`'s data channel over `transport` found, its call bounded at `bound`; `None` for a builder
/// whose entry has no `data` and for one that is not a Windows builder, neither of which is probed. The why of a closed
/// channel is cut here, once, as a line shows it; the report escapes it.
fn channel_probed(transport: &dyn Transport, builder: &Builder, bound: Duration) -> Option<DataChannel> {
    let opened = match channel::planned(builder) {
        Ok(Some(data)) => channel_dialled(transport, builder, data, bound).map(|()| data),
        Ok(None) => return None,
        Err(why) => Err(why),
    };
    Some(match opened {
        Ok(data) => DataChannel::Open(data),
        Err(why) => DataChannel::Closed(shown(&why)),
    })
}

/// Probes the data channel to `data` of `builder`: draws the channel's proofs, makes the `channel-check` call over
/// `transport` within `bound` and dials the port the box's channel line names; else why the channel is closed, which
/// never holds a proof.
fn channel_dialled(transport: &dyn Transport, builder: &Builder, data: Ipv4Addr, bound: Duration) -> Result<(), String> {
    let host = builder.alias.as_str();
    let asked = channel::Asked::drawn(data, channel::local_toward(data)?)?;
    let nonce = payload::run_nonce();
    let input = payload::input(&payload::channel_check_word(&asked, &nonce), None);
    let profile = transport.profile(builder);
    let program = transport.call(host, &profile.line(BoxVerb::ChannelCheck), Wire::Plain);
    probe_heard(&program, input.as_bytes(), (asked, &nonce), bound, host)?.verdict(host)
}

/// The why of a probe call that failed for `failure`: its line for `host` without the line's `check: {host}: `.
fn failed_call(failure: &Failure, host: &str) -> String {
    let line = failure.line(host);
    let why = line.strip_prefix(&format!("check: {host}: ")).unwrap_or(&line);
    format!("the probe call failed: {why}")
}

/// What the probe call said: its exit status, the last line of its standard error that is not blank and is not the
/// channel line, as it was read, and how the PC's dial ended, `None` when no channel line named a port.
#[derive(Debug)]
struct ProbeHeard {
    status: Option<i32>,
    last: Option<String>,
    dial: Option<Probed>,
}

impl ProbeHeard {
    /// Whether the channel opened, else why not: the PC's own failure first, then ssh's, then the box's line without its
    /// `gate: `.
    fn verdict(self, host: &str) -> Result<(), String> {
        if let Some(Probed::Failed(why)) = self.dial {
            return Err(why);
        }
        let last = self.last.filter(|line| !line.trim().is_empty());
        match self.status {
            Some(0) if self.dial == Some(Probed::Proved) => Ok(()),
            Some(0) => Err("the box named no data channel port".to_owned()),
            Some(SSH_FAILED) => {
                let why = last.unwrap_or_else(|| format!("ssh exited {SSH_FAILED} with no message"));
                Err(failed_call(&Failure::Unreachable(why), host))
            }
            status => Err(box_why(status, last)),
        }
    }
}

/// Why a probe call that ended with `status`, its last line `last`, failed: the box's line without its `gate: `, or
/// else the status and the line.
fn box_why(status: Option<i32>, last: Option<String>) -> String {
    match last {
        Some(line) if line.starts_with("gate: ") => line["gate: ".len()..].to_owned(),
        last => {
            let status = status.map_or_else(|| "unknown".to_owned(), |status| status.to_string());
            let said = last.map_or_default(|line| format!(": {line}"));
            format!("the probe call failed: the box exited with status {status}{said}")
        }
    }
}

/// Makes the probe call `program`, fed `input` on its standard input, within `bound`, as the client's other programs
/// are made ([`git::bounded_stderr`]): where [`ProgramPlace`] runs a program, so nothing is found by name in the
/// worktree, in a kill-on-close job of its own, ended past its bound. Its standard error is read as it comes through a
/// line-capped reader, which dials the channel `asked` once the box's channel line of `nonce` names its port, the dial
/// ended too at the bound's end; so once the program exited the reader is given the whole bound, as the dial may still
/// wait then, but never more than one drain past the bound's end, so the whole call ends by then. What it said; else
/// why the channel is closed ([`probe_end`]).
fn probe_heard(program: &Program, input: &[u8], (asked, nonce): (channel::Asked, &str), bound: Duration, host: &str) -> Result<ProbeHeard, String> {
    let end = Instant::now() + bound;
    let late = format!("the probe call did not end within {} s", bound.as_secs_f64());
    let name = program.program.to_string_lossy().into_owned();
    let place = ProgramPlace::new(Variables::from_process()).map_err(|why| failed_call(&Failure::Other(why), host))?;
    let call = git::Call {
        stdin: Some(input),
        exit_drain: Some(bound),
        drain_deadline: Some(end),
        // No call made from a launch reads its folder: the launch says where the program runs.
        ..git::Call::plain(Path::new(""), &[], bound)
    };
    let (dialled, dial) = mpsc::channel();
    let prefix = channel_prefix(nonce);
    let read = move |pipe: File| {
        Ok(stderr_read(pipe, &prefix, |port| {
            // The receiver is gone only once the call's end was said without it.
            dialled.send(port_dialled(&asked, port, &|| Instant::now() >= end)).ok();
        }))
    };
    let launch = place.launch_of(&program.program, &program.args, PipedConsole::Attached);
    match git::bounded_stderr(&name, late.clone(), launch, &call, read) {
        Ok((status, last)) => probe_said(status.code(), last, dial.try_recv().ok(), &late),
        // A reader the call gave up on may still hold the dial's sender: a dial that has not ended by now says nothing.
        Err(error) => Err(probe_end(error, &late, &name, dial.try_recv().ok(), host)),
    }
}

/// What the probe call that exited with `status` said, its last line `last` and its dial `dial`; else, for a dial that
/// gave up at the bound, the `late` line: the call outlived its bound by the dial's clock, however its program ended.
fn probe_said(status: Option<i32>, last: Option<String>, dial: Option<Probed>, late: &str) -> Result<ProbeHeard, String> {
    if dial == Some(Probed::CallEnded) {
        return Err(late.to_owned());
    }
    Ok(ProbeHeard { status, last, dial })
}

/// Why the probe call that ended in `error` gave no answer, its program named `name` in the call's lines. One that
/// outlived its bound says the `late` line; then the PC's own failure when its dial, `dial`, failed; then why the call's
/// job could not be ended when it could not, its program said as ssh, as the preflight's line says it
/// ([`not_stopped`]). Any other failure is the call's.
fn probe_end(error: GitError, late: &str, name: &str, dial: Option<Probed>, host: &str) -> String {
    let why = match error {
        GitError::Failed(why) | GitError::OverCap(why) => why,
        GitError::Interrupted => "the call was interrupted".to_owned(),
    };
    let unstopped = not_stopped(&why, late, name);
    if why != late && unstopped.is_none() {
        return failed_call(&Failure::Other(why), host);
    }
    let after = match dial {
        Some(Probed::Failed(pc)) => format!(" after {pc}"),
        _ => String::new(),
    };
    let unstopped = unstopped.map_or_default(|kill| format!(", and ssh {NOT_STOPPED}{kill}"));
    format!("{late}{after}{unstopped}")
}

/// How the PC's dial of the channel `asked` at the port its channel line said, `port`, ended, given up once `ended`.
fn port_dialled(asked: &channel::Asked, port: &str, ended: &dyn Fn() -> bool) -> Probed {
    match port.trim().parse() {
        Ok(port) => channel::probe_dialled(asked, port, ended),
        Err(_) => Probed::Failed(format!("the box's channel line names no port: {port}")),
    }
}

/// Reads the probe call's `stderr` to its end, each line cut as [`push::next_line`] cuts it, and has `dial` dial the
/// port of the first line that starts with `prefix`, the box's channel line, before it reads on; its last other line
/// that is not blank. A read that fails ends the stream as its end does: the call's status says the rest.
fn stderr_read(stderr: File, prefix: &str, dial: impl FnOnce(&str)) -> Option<String> {
    let mut reader = BufReader::new(stderr);
    let mut dial = Some(dial);
    let mut last = None;
    while let Ok(Some(line)) = push::next_line(&mut reader) {
        match (line.strip_prefix(prefix), dial.take()) {
            (Some(port), Some(dial)) => dial(port),
            (_, left) => {
                dial = left;
                if !line.trim().is_empty() {
                    last = Some(line);
                }
            }
        }
    }
    last
}

/// The one line of a builder `host`, whose root is `root`, that cannot be checked, as its call `heard` ended: ssh's
/// failure, a builder whose drain refused the check ([`drained_line`]), a builder with no `gate box` that takes the
/// call, a preflight that failed, or a builder that runs another
/// gate build than this PC's; `None` for one that answered, and for one whose box refused its work root, which the
/// report says as an item ([`root_problem`]).
fn refusal(host: &str, root: &str, heard: &Heard) -> Option<String> {
    let last = heard.last_error.as_deref().map(|line| git::failure_text(&[line]));
    let said = heard.lines.iter().chain(&heard.errors).map(String::as_str);
    if let Some(why) = heard.status.and_then(|status| install_why(status, said)) {
        return Some(format!(
            "check: {host}: its gate install is not trusted ({}); reinstall with gate push",
            escaped(why)
        ));
    }
    if root_problem(heard).is_some() {
        return None;
    }
    if let Some(line) = wedged_said(host, heard) {
        return Some(line);
    }
    match heard.status {
        Some(0) => {}
        Some(SSH_FAILED) => {
            let why = last
                .filter(|shown| !shown.trim().is_empty())
                .unwrap_or_else(|| format!("ssh exited {SSH_FAILED} with no message"));
            return Some(format!("check: {host}: unreachable: {why}"));
        }
        Some(status) if no_box(status, &heard.lines, heard.errors.iter().map(String::as_str)) => {
            let said = shell_said(status, heard.last_error.as_deref());
            return Some(format!(
                "check: {host}: has no gate box that takes this call (status {status}); run gate push{said}"
            ));
        }
        status => {
            let status = status.map_or_else(|| "unknown".to_owned(), |status| status.to_string());
            let why = last.map_or_default(|last| format!(": {last}"));
            return Some(format!("check: {host}: preparing {root} failed (status {status}){why}"));
        }
    }
    let ours = build_version();
    other_build(their_version(&heard.lines), &ours).map(|theirs| format!("check: {host}: runs gate {theirs}, this PC runs {ours}; run gate push"))
}

/// The line of the builder `host` whose preflight was refused at status 75, as its call `heard` ended: the `wedged`
/// line when its lines hold [`WEDGED_LINE`] (its work volume has not answered a write, which a reboot frees), else the
/// drain's line when its standard error carries the drain's place and barrier lines ([`drained_line`]). `None` for any
/// other status, or a 75 that is neither.
fn wedged_said(host: &str, heard: &Heard) -> Option<String> {
    if heard.status != Some(DRAIN_REFUSED) {
        return None;
    }
    if heard.lines.iter().chain(&heard.errors).any(|line| line == WEDGED_LINE) {
        return Some(format!(
            "check: {host}: wedged: its work volume has not answered a write; a reboot of the builder frees it"
        ));
    }
    drain::said_in(heard.errors.iter().map(String::as_str)).map(drained_line)
}

/// Why the builder's box refused its work root as its call `heard` ended, as the client reads the refusal: not locked
/// down, the box's why naming the installer step that locks it ([`root_why`]), or busy, its why naming none
/// ([`root_busy_why`]); `None` for a call that refused neither.
fn root_problem(heard: &Heard) -> Option<String> {
    let status = heard.status?;
    let said = || heard.lines.iter().chain(&heard.errors).map(String::as_str);
    if let Some(why) = root_why(status, said()) {
        return Some(format!("the work root is not locked down: {why}"));
    }
    root_busy_why(status, said()).map(|why| format!("the work root is busy: {why}"))
}

/// The preflight's answer: the builder `host`, the tools `sent` in its `Needs`, the lines its standard output said, and
/// the last line its standard error said.
struct Answer<'a> {
    host: &'a str,
    sent: &'a [String],
    lines: &'a [String],
    last_error: Option<&'a str>,
}

impl Answer<'_> {
    /// What the builder has of what the repo named `repo`, whose worktree root is `root`, `declared`, what its
    /// `siblings` file declares (the sibling folders are not checked on a builder), and whether its warm-up file is
    /// there but `warmup_unreadable` whole.
    fn checked(&self, declared: Declared, repo: String, root: String, siblings: &SiblingsFile, warmup_unreadable: bool) -> Checked {
        let reported = toolchain::reported(self.lines, self.sent);
        let tools = declared
            .manifest
            .tools
            .iter()
            .map(|need| Tool {
                need: need.clone(),
                reported: toolchain::with_rust_pin(
                    Self::found(&reported, &need.name),
                    declared.rust_pin.filter(|_| need.name == toolchain::RUST),
                ),
                not_checked: None,
            })
            .collect();
        let sdk = local::sdk_listed(declared.pin.as_ref(), || match sdks_of(self.lines) {
            Some(sdks) => Ok(sdks.iter().map(|sdk| escaped(&shown(sdk))).collect()),
            None => Err(self.no_sdk_list()),
        });
        let created = created_of(self.lines).map(|folder| shown(folder.trim())).collect();
        Checked {
            repo,
            root,
            declares_toolchain: declared.declares_toolchain,
            unreadable: declared.unreadable(siblings.unreadable, warmup_unreadable),
            problems: declared.problems,
            tools,
            godot: declared.godot,
            unreal: declared.unreal,
            blender: declared.blender,
            sdk,
            workloads: declared.manifest.workloads,
            consent_problem: None,
            hooks_problem: None,
            carried_folders_problem: None,
            user_tools_problem: None,
            commits_problem: None,
            require_siblings_problem: None,
            siblings_required: false,
            ssh_problem: None,
            desktop_session_problem: None,
            critical_problem: None,
            outputs_problems: Vec::new(),
            cross_build_problems: Vec::new(),
            routing: None,
            root_problem: None,
            read_from: Vec::new(),
            shadowed: Vec::new(),
            declarations_problem: None,
            siblings: Vec::new(),
            created,
            siblings_skipped: siblings.declares,
            warmup: Vec::new(),
            tailscale: None,
            box_slots: None,
            reboot_pending: reboot_pending(self.lines),
            data_channel: None,
        }
    }

    /// Why the SDK pin is skipped when the builder sent no SDK list: that, and the last line its call said on standard
    /// error when it said one, cut as a line shows it.
    fn no_sdk_list(&self) -> String {
        let why = self.last_error.map_or_default(|line| format!(": {}", shown(line)));
        format!("{} sent no SDK list{why}", self.host)
    }

    /// What the builder said of the tool `name`, as `reported` reads its lines, its texts cut as a line shows them.
    fn found(reported: &[(String, Reported)], name: &str) -> Reported {
        match reported.iter().find(|(sent, _)| sent == name).map(|(_, answer)| answer) {
            Some(Reported::Version(found)) => Reported::Version(shown(found)),
            Some(Reported::Skipped(why)) => Reported::Skipped(shown(why)),
            Some(answer) => answer.clone(),
            None => Reported::Skipped(toolchain::NO_ANSWER.to_owned()),
        }
    }
}

/// A text the builder said, cut to its first [`git::FAILURE_BYTES`] so a builder cannot flood the console. The report
/// escapes every such text it says, but the SDK names, which its caller escapes.
fn shown(text: &str) -> String {
    git::first_bytes(text, git::FAILURE_BYTES).to_owned()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::fs;
    use std::path::{Path, PathBuf};

    use gate_router::warm::warmup_hash;
    use gate_router::work_folder_key;
    use gate_state::v1::{self, WarmRecord, WarmState};
    use gate_wire::{WEDGED_LINE, build_version, root_busy_line, root_unsafe_line};
    use jiff::Timestamp;

    use super::{Answer, Failure, Heard, ProbeHeard, box_slots_heard, builder_warmth, failure, probe_end, refusal, root_problem, warm_items};
    use crate::boxside::WORK_ROOT_STEP;
    use crate::check::local::{Consent, Declarations, Declared, SiblingsFile, WarmSources};
    use crate::check::report::{At, Checked, Line, Sdk, Warmup, said};
    use crate::remote::channel::Probed;
    use crate::remote::git::GitError;
    use crate::remote::install_untrusted_line;
    use crate::remote::parity::pin_of;
    use crate::remote::toolchain::{self, Manifest, Pin, Reported, ToolNeed, Version};
    use gate_wire::slots::BoxSlots;

    const HOST: &str = "builder-1";

    const AT: At<'static> = At::Builder {
        host: HOST,
        key: "app-1a2b3c4d",
        os: gate_router::BuilderOs::Windows,
    };

    fn need(name: &str, min: &str) -> ToolNeed {
        ToolNeed {
            name: name.to_owned(),
            min: Version::parse(min),
            known: true,
        }
    }

    /// What a repo declaring the tools `tools` and pinning `pin`, when given, reads as.
    fn declared(tools: Vec<ToolNeed>, pin: Option<&str>) -> Declared {
        Declared {
            declares_toolchain: true,
            manifest: Manifest {
                tools,
                ..Manifest::default()
            },
            godot: None,
            unreal: None,
            blender: None,
            rust_pin: None,
            pin: pin.map(|version| pin_of(Some(&format!(r#"{{"sdk": {{"version": "{version}"}}}}"#)))),
            problems: Vec::new(),
            toolchain_unreadable: false,
            pin_unreadable: false,
        }
    }

    fn lines(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| (*text).to_owned()).collect()
    }

    /// What the builder's `answer` of the tools `sent` is read as against `declared`.
    fn checked(declared: Declared, sent: &[&str], answer: &[String], last_error: Option<&str>) -> Checked {
        let sent: Vec<String> = sent.iter().map(|name| (*name).to_owned()).collect();
        Answer {
            host: HOST,
            sent: &sent,
            lines: answer,
            last_error,
        }
        .checked(declared, "app".to_owned(), "X:/dev/app".to_owned(), &SiblingsFile::default(), false)
    }

    fn reported(checked: &Checked) -> Vec<(&str, &Reported)> {
        checked.tools.iter().map(|tool| (tool.need.name.as_str(), &tool.reported)).collect()
    }

    /// The verdict of a probe call that ended with `status`, said `last` last and dialled as `dial`.
    fn probe_verdict(status: Option<i32>, last: Option<&str>, dial: Option<Probed>) -> Result<(), String> {
        ProbeHeard {
            status,
            last: last.map(str::to_owned),
            dial,
        }
        .verdict(HOST)
    }

    /// The PC's own dial failure beats every line the box said; then ssh's status 255 is an unreachable builder; then
    /// the box's own line is said without its `gate: `, any other line with the box's status; an exit 0 that named no
    /// port is no open channel.
    #[test]
    fn a_probe_s_verdict_takes_the_pc_s_failure_then_ssh_s_then_the_box_s_line() {
        let pc_failed = Some(Probed::Failed("the box's proof does not match".to_owned()));
        assert_eq!(
            probe_verdict(Some(1), Some("gate: the PC closed the channel before its proof"), pc_failed.clone()),
            Err("the box's proof does not match".to_owned())
        );
        assert_eq!(
            probe_verdict(Some(255), Some("gate: no data channel port is free"), pc_failed),
            Err("the box's proof does not match".to_owned()),
            "the PC's failure beats ssh's status too"
        );
        assert_eq!(
            probe_verdict(Some(255), Some("ssh: connect to host builder-1 port 22: Connection refused"), None),
            Err("the probe call failed: unreachable: ssh: connect to host builder-1 port 22: Connection refused".to_owned())
        );
        assert_eq!(
            probe_verdict(Some(255), None, None),
            Err("the probe call failed: unreachable: ssh exited 255 with no message".to_owned())
        );
        assert_eq!(
            probe_verdict(Some(1), Some("gate: no data channel port is free"), None),
            Err("no data channel port is free".to_owned())
        );
        assert_eq!(
            probe_verdict(Some(9009), Some("'gate' is not recognized"), None),
            Err("the probe call failed: the box exited with status 9009: 'gate' is not recognized".to_owned())
        );
        assert_eq!(
            probe_verdict(Some(3), None, None),
            Err("the probe call failed: the box exited with status 3".to_owned())
        );
        assert_eq!(
            probe_verdict(Some(0), Some("said something"), None),
            Err("the box named no data channel port".to_owned())
        );
        assert_eq!(probe_verdict(Some(0), None, Some(Probed::Proved)), Ok(()));
        assert_eq!(
            probe_verdict(Some(1), Some("gate: the PC's proof does not match"), Some(Probed::Proved)),
            Err("the PC's proof does not match".to_owned()),
            "a box that failed after the PC's dial says why"
        );
    }

    /// A probe call past its bound says the bound, then the PC's own dial failure when the dial failed, then why its job
    /// could not be ended when it could not, its program said as ssh in either form the call's line names it. Any other
    /// failure of the call is the call's.
    #[test]
    fn a_probe_past_its_bound_says_the_bound_then_the_pc_s_own_failure() {
        const SSH: &str = r"C:\Windows\System32\OpenSSH\ssh.exe";
        let late = "the probe call did not end within 45 s";
        let failed = |why: &str| GitError::Failed(why.to_owned());
        let pc_failed = Some(Probed::Failed("the box's proof does not match".to_owned()));
        let after_pc = format!("{late} after the box's proof does not match");
        assert_eq!(probe_end(failed(late), late, SSH, pc_failed.clone(), HOST), after_pc);
        assert_eq!(probe_end(failed(late), late, SSH, None, HOST), late);
        assert_eq!(probe_end(failed(late), late, SSH, Some(Probed::Proved), HOST), late);
        let unkilled = format!("{late}, and could not be stopped: Access is denied.");
        let named = format!("{late}, and {SSH} could not be stopped: Access is denied.");
        let said = format!("{late}, and ssh could not be stopped: Access is denied.");
        assert_eq!(probe_end(failed(&unkilled), late, SSH, None, HOST), said);
        assert_eq!(
            probe_end(failed(&named), late, SSH, None, HOST),
            said,
            "the program is said as ssh, never its path"
        );
        assert_eq!(
            probe_end(failed(&named), late, SSH, pc_failed.clone(), HOST),
            format!("{after_pc}, and ssh could not be stopped: Access is denied."),
            "the PC's failure keeps why the call could not be stopped"
        );
        assert_eq!(
            super::probe_said(
                Some(1),
                Some("gate: no connection from the PC within 10000 ms".to_owned()),
                Some(Probed::CallEnded),
                late
            )
            .map(|heard| heard.status),
            Err(late.to_owned()),
            "a dial that gave up at the bound is late, whatever the box said"
        );
        assert_eq!(
            probe_end(
                failed("cannot wait for ssh: The handle is invalid., and ssh could not be stopped: Access is denied."),
                late,
                SSH,
                pc_failed,
                HOST
            ),
            "the probe call failed: cannot wait for ssh: The handle is invalid., and ssh could not be stopped: Access is denied."
        );
    }

    /// A probe call whose program exits while the PC's dial still waits for the box's proof gets the dial's own verdict,
    /// never a reader cut short at the program's exit: the box's side here sends a wrong proof only after the program
    /// printed its channel line and exited, and more than the readers' drain has passed since.
    #[cfg(feature = "test-seams")]
    #[test]
    #[expect(clippy::expect_used, reason = "a case that cannot make its files or sockets must fail loudly")]
    fn a_probe_whose_program_exits_during_the_dial_says_the_dial_s_failure() {
        use std::io::{Read, Write};
        use std::net::{Ipv4Addr, TcpListener};

        const GUARD: Duration = Duration::from_secs(60);
        let nonce = "00112233445566778899aabbccddeeff";
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("a loopback listener binds");
        let port = listener.local_addr().expect("the listener's address is read").port();
        let folder = std::env::temp_dir().join(format!("gate-probe-exit-{}", std::process::id()));
        fs::create_dir_all(&folder).expect("the case folder can be made");
        let script = folder.join("box.cmd");
        fs::write(&script, format!("@echo gate-remote-channel: {nonce} {port} 1>&2\r\n")).expect("the box script can be written");
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("the PC connects");
            stream.set_read_timeout(Some(GUARD)).expect("the read guard is set");
            // The program exits as soon as it printed its line; the proof comes once its readers' drain has passed.
            std::thread::sleep(crate::remote::launch::DRAIN + Duration::from_secs(1));
            stream.write_all(&[1_u8; 16]).expect("the box sends a wrong proof");
            let mut rest = Vec::new();
            stream.read_to_end(&mut rest).expect("the PC closes");
            rest
        });
        let system = gate_win32::system_directory().expect("the system folder is read");
        let program = crate::remote::transport::Program {
            program: system.join("cmd.exe"),
            args: vec!["/d".into(), "/c".into(), script.into_os_string()],
        };
        let asked = crate::remote::channel::Asked {
            data: Ipv4Addr::LOCALHOST,
            local: Ipv4Addr::LOCALHOST,
            box_proof: gate_wire::Proof::new([7_u8; 16]),
            pc_proof: gate_wire::Proof::new([9_u8; 16]),
        };

        let heard = super::probe_heard(&program, b"", (asked, nonce), GUARD, HOST);

        let verdict = heard.and_then(|heard| heard.verdict(HOST));
        assert_eq!(verdict, Err("the box's proof does not match".to_owned()));
        assert_eq!(served.join().expect("the box's side ends"), Vec::<u8>::new(), "the PC sent no proof");
        fs::remove_dir_all(&folder).ok();
    }

    #[test]
    fn a_tool_is_what_the_builder_reported_and_one_it_did_not_answer_is_skipped() {
        let answer = lines(&[
            "gate: remote version x",
            "gate: remote tool node 22.1.0",
            "gate: remote tool ffmpeg missing",
        ]);
        let checked = checked(
            declared(vec![need("node", "24"), need("pnpm", "10"), need("ffmpeg", "")], None),
            &["node", "pnpm", "ffmpeg"],
            &answer,
            None,
        );
        assert_eq!(
            reported(&checked),
            [
                ("node", &Reported::Version("22.1.0".to_owned())),
                ("pnpm", &Reported::Skipped(toolchain::NO_ANSWER.to_owned())),
                ("ffmpeg", &Reported::Missing),
            ]
        );
    }

    /// A builder's godot is judged against the manifest's exact pin, as a routed run judges it: another version is
    /// missing, and a builder that gives no answer is missing for its text.
    #[test]
    fn a_pinned_godot_on_a_builder_is_missing_when_it_does_not_serve_the_pin() {
        let Some(pin) = Pin::parse("4.7.2") else {
            unreachable!("4.7.2 is a pin");
        };
        let mut serving = declared(vec![need("godot", "4.7.2")], None);
        serving.godot = Some(vec![pin]);
        let answer = lines(&["gate: remote tool godot 4.7.3"]);
        let other = checked(serving, &["godot"], &answer, None);
        assert_eq!(
            said(AT, &other).lines,
            [
                Line::Out("check: builder-1: app (work folder app-1a2b3c4d)".to_owned()),
                Line::Out("check: builder-1: godot missing (needs 4.7.2 exactly: 4.7.3)".to_owned()),
                Line::Out("check: builder-1: 1 missing, 0 too old".to_owned()),
            ]
        );
        assert_eq!(said(AT, &other).status, 1);

        let mut silent = declared(vec![need("godot", "4.7.2")], None);
        silent.godot = Some(vec![pin]);
        let quiet = checked(silent, &["godot"], &lines(&[]), None);
        assert_eq!(
            said(AT, &quiet).lines,
            [
                Line::Out("check: builder-1: app (work folder app-1a2b3c4d)".to_owned()),
                Line::Out("check: builder-1: godot missing (needs 4.7.2 exactly: not probed (the builder gave no answer))".to_owned()),
                Line::Out("check: builder-1: 1 missing, 0 too old".to_owned()),
            ]
        );
        assert_eq!(said(AT, &quiet).status, 1);
    }

    /// A builder's rust below the minimum is ok when the repo's own toolchain file pins one that reaches it, and too old
    /// at its own version when that pin falls short too.
    #[test]
    fn a_builder_s_older_rust_is_ok_when_the_repo_s_toolchain_file_pins_one_that_serves() {
        let answer = lines(&["gate: remote tool rust 1.99.1"]);
        let pinning = |pin: &str| {
            let mut pinning = declared(vec![need("rust", "1.100")], None);
            pinning.rust_pin = Version::parse(pin);
            checked(pinning, &["rust"], &answer, None)
        };
        let served = said(AT, &pinning("1.100.0"));
        assert!(
            served.lines.contains(&Line::Out(
                "check: builder-1: rust 1.99.1 ok (the repo's toolchain file pins 1.100.0; needs 1.100.0 or later)".to_owned()
            )),
            "{:?}",
            served.lines
        );
        assert_eq!(served.status, 0);

        let short = said(AT, &pinning("1.99.2"));
        assert!(
            short
                .lines
                .contains(&Line::Out("check: builder-1: rust 1.99.1 too old (needs 1.100.0 or later)".to_owned())),
            "{:?}",
            short.lines
        );
        assert_eq!(short.status, 1);
    }

    /// A builder's unreal is judged against the manifest's exact pin, as a routed run judges it: a later engine is
    /// missing, and a builder whose probe was skipped is missing saying why.
    #[test]
    fn a_pinned_unreal_on_a_builder_is_missing_when_it_does_not_serve_the_pin() {
        let Some(pin) = Pin::parse("5.8") else {
            unreachable!("5.8 is a pin");
        };
        let mut later = declared(vec![need("unreal", "5.8")], None);
        later.unreal = Some(vec![pin]);
        let answer = lines(&["gate: remote tool unreal 5.9.0"]);
        let other = checked(later, &["unreal"], &answer, None);
        assert_eq!(
            said(AT, &other).lines,
            [
                Line::Out("check: builder-1: app (work folder app-1a2b3c4d)".to_owned()),
                Line::Out("check: builder-1: unreal missing (needs 5.8 exactly: 5.9.0)".to_owned()),
                Line::Out("check: builder-1: 1 missing, 0 too old".to_owned()),
            ]
        );
        assert_eq!(said(AT, &other).status, 1);

        let mut skipped = declared(vec![need("unreal", "5.8")], None);
        skipped.unreal = Some(vec![pin]);
        let answer = lines(&["gate: remote tool unreal skipped: GATE_UNREAL_ROOT u is not an absolute path on a drive"]);
        let refused = checked(skipped, &["unreal"], &answer, None);
        assert_eq!(
            said(AT, &refused).lines,
            [
                Line::Out("check: builder-1: app (work folder app-1a2b3c4d)".to_owned()),
                Line::Out(
                    "check: builder-1: unreal missing (needs 5.8 exactly: not probed (GATE_UNREAL_ROOT u is not an absolute path on a drive))"
                        .to_owned()
                ),
                Line::Out("check: builder-1: 1 missing, 0 too old".to_owned()),
            ]
        );
        assert_eq!(said(AT, &refused).status, 1);
    }

    #[test]
    fn a_pin_with_no_sdk_line_is_skipped_saying_the_builder_sent_none() {
        let answer = lines(&["gate: remote version x"]);
        let quiet = checked(declared(Vec::new(), Some("10.0.401")), &[], &answer, None);
        assert!(
            matches!(&quiet.sdk, Some(Sdk::Skipped(why)) if why == "builder-1 sent no SDK list"),
            "{:?}",
            quiet.sdk
        );
        let said_why = checked(
            declared(Vec::new(), Some("10.0.401")),
            &[],
            &answer,
            Some("gate: remote could not read the SDK list: dotnet hung"),
        );
        assert!(
            matches!(&said_why.sdk, Some(Sdk::Skipped(why))
                if why == "builder-1 sent no SDK list: gate: remote could not read the SDK list: dotnet hung"),
            "{:?}",
            said_why.sdk
        );
    }

    #[test]
    fn a_builder_s_sdk_names_cannot_forge_a_line() {
        let answer = lines(&["gate: remote sdks 8.0.404\u{1b}[2K\rcheck: builder-1: nothing missing,10.0.300\u{202e}"]);
        let checked = checked(declared(Vec::new(), Some("10.0.401")), &[], &answer, None);
        let texts: Vec<String> = said(AT, &checked)
            .lines
            .into_iter()
            .map(|line| match line {
                Line::Out(text) | Line::Err(text) => text,
            })
            .collect();
        assert!(
            texts.iter().all(|text| !text.contains(['\u{1b}', '\r', '\u{202e}'])),
            "no raw mark is said: {texts:?}"
        );
        assert!(
            texts.contains(
                &r"check: builder-1: .NET SDK 10.0.401 (rollForward patch) missing (builder-1 has 8.0.404\u{1b}[2K\rcheck: builder-1: nothing missing, 10.0.300\u{202e})"
                    .to_owned()
            ),
            "{texts:?}"
        );
    }

    /// The builder's `.warm` is warm only when its preflight's warm line holds the warm-up file's hash: another hash and
    /// `none` are not warm, and neither counts against the check.
    #[test]
    fn the_builder_s_work_folder_is_warm_only_for_the_warm_up_file_s_hash() {
        const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        const OTHER: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        let version = format!("gate: remote version {}", build_version());
        for (name, warm_line, line) in [
            (
                "warm",
                format!("gate: remote warm {HASH}"),
                "check: builder-1: warm-up: the work folder is warm",
            ),
            (
                "another hash",
                format!("gate: remote warm {OTHER}"),
                "check: builder-1: warm-up: the work folder is not warm",
            ),
            (
                "none",
                "gate: remote warm none".to_owned(),
                "check: builder-1: warm-up: the work folder is not warm",
            ),
        ] {
            let answer = lines(&[version.as_str(), warm_line.as_str()]);
            let mut checked = checked(declared(Vec::new(), None), &[], &answer, None);
            checked.warmup = vec![builder_warmth(&answer, HASH)];
            assert_eq!(
                said(AT, &checked).lines,
                [
                    Line::Out("check: builder-1: app (work folder app-1a2b3c4d)".to_owned()),
                    Line::Out(line.to_owned()),
                    Line::Out("check: builder-1: nothing missing".to_owned()),
                ],
                "{name}"
            );
            assert_eq!(said(AT, &checked).status, 0, "{name}");
        }
        assert_eq!(
            builder_warmth(&lines(&["gate: remote warm none"]), HASH),
            Warmup::Builder { warm: false },
            "a warm line with no version line before it is unseen"
        );
    }

    /// A warm-up file that reads.
    const WARMUP_FILE: &[u8] = b"commands = [[\"dotnet\", \"build\"]]\n";

    /// A scratch worktree root holding [`WARMUP_FILE`] as its `.gate/warmup.toml`, and a state root beside it, both
    /// made new for the test `name`.
    #[expect(clippy::expect_used, reason = "a test that cannot make its folders must fail loudly")]
    fn warm_scratch(name: &str) -> (String, PathBuf) {
        let folder = crate::test_support::temp_dir().join(format!("gate-check-builder-{name}-{}", std::process::id()));
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("an earlier scratch folder can be removed");
        }
        let root = folder.join("app");
        fs::create_dir_all(root.join(".gate")).expect("the .gate folder can be made");
        fs::write(root.join(".gate").join("warmup.toml"), WARMUP_FILE).expect("the warm-up file can be written");
        let state = folder.join("state");
        fs::create_dir_all(v1::warm_dir(&state)).expect("the warm-up folder can be made");
        (root.to_string_lossy().into_owned(), state)
    }

    /// The sources of a repo consenting to warm-ups on `builder-1`, its state root `state`.
    fn consenting(state: &Path) -> WarmSources {
        WarmSources {
            consent: Consent::Given { host: HOST.to_owned() },
            state: Ok(state.to_path_buf()),
            declarations: Declarations::new("g", None),
        }
    }

    /// A preflight's lines whose warm line holds `hash`.
    fn warm_said(hash: &str) -> Vec<String> {
        lines(&[
            format!("gate: remote version {}", build_version()).as_str(),
            format!("gate: remote warm {hash}").as_str(),
        ])
    }

    /// The builder's line is judged against the hash of the worktree's own warm-up file, read from disk.
    #[test]
    fn the_builder_s_warm_line_is_compared_with_the_hash_of_the_worktree_s_file() {
        let (root, state) = warm_scratch("hash");
        let mut problems = Vec::new();
        let file_hash = warmup_hash(WARMUP_FILE);
        assert_eq!(
            warm_items(&root, consenting(&state), HOST, &warm_said(&file_hash), &mut problems).items,
            [Warmup::Builder { warm: true }],
            "the hash of the file's bytes"
        );
        let other = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        assert_eq!(
            warm_items(&root, consenting(&state), HOST, &warm_said(other), &mut problems).items,
            [Warmup::Builder { warm: false }],
            "another hash"
        );
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// This PC's record is said on a builder check when it names the builder checked, and not when it names another.
    #[test]
    #[expect(clippy::expect_used, reason = "a test that cannot write its record must fail loudly")]
    fn a_pc_record_is_said_on_a_builder_check_only_when_it_names_that_builder() {
        let (root, state) = warm_scratch("record");
        let at = Timestamp::from_second(1_700_000_000).expect("a time in range");
        let record = WarmRecord {
            host: HOST.to_owned(),
            state: WarmState::Warm,
            at,
            hash: warmup_hash(WARMUP_FILE),
            gate: build_version(),
            pid: 1,
            started: at,
            failure: None,
            reason: None,
        };
        v1::write_warm_record(&v1::warm_record_path(&state, &work_folder_key(&root)), &record).expect("the record can be written");
        let said = warm_said(&warmup_hash(WARMUP_FILE));
        let mut problems = Vec::new();
        assert_eq!(
            warm_items(&root, consenting(&state), HOST, &said, &mut problems).items,
            [Warmup::Warm { host: HOST.to_owned() }, Warmup::Builder { warm: true }],
            "a record of the builder checked"
        );
        assert_eq!(
            warm_items(&root, consenting(&state), "builder-2", &said, &mut problems).items,
            [Warmup::Builder { warm: true }],
            "a record of another builder"
        );
    }

    fn heard(status: Option<i32>, lines: Vec<String>, last_error: Option<&str>) -> Heard {
        Heard {
            status,
            lines,
            errors: last_error.iter().map(|line| (*line).to_owned()).collect(),
            last_error: last_error.map(str::to_owned),
        }
    }

    /// A 75 whose stderr carries the drain's place and barrier lines is the drain, said as one line; the same lines
    /// with another status are a failed preparation, and a drain with no barrier leaves the times out.
    #[test]
    fn a_drained_box_is_reported_not_failed() {
        let root = r"D:\gate-remote";
        let drained = |status: i32, barrier: &str| Heard {
            status: Some(status),
            lines: Vec::new(),
            errors: lines(&["gate-remote-refused: n drain", "gate: drain place none", barrier]),
            last_error: Some(barrier.to_owned()),
        };
        assert_eq!(
            refusal(HOST, root, &drained(75, "gate: drain barrier 100 1900")),
            Some(
                "gate: check: the builder is drained (raised 00:01 UTC, lapses 00:31 UTC); nothing was checked; check again after gate drain --lift"
                    .to_owned()
            )
        );
        assert_eq!(
            refusal(HOST, root, &drained(75, "gate: drain barrier none")),
            Some("gate: check: the builder is drained; nothing was checked; check again after gate drain --lift".to_owned())
        );
        assert_eq!(
            refusal(HOST, root, &drained(3, "gate: drain barrier 100 1900")),
            Some(r"check: builder-1: preparing D:\gate-remote failed (status 3): gate: drain barrier 100 1900".to_owned()),
            "another status is no drain"
        );
    }

    #[test]
    fn a_wedged_box_is_reported_as_wedged() {
        let root = r"D:\gate-remote";
        let wedged = heard(Some(75), Vec::new(), Some(WEDGED_LINE));
        assert_eq!(
            refusal(HOST, root, &wedged),
            Some("check: builder-1: wedged: its work volume has not answered a write; a reboot of the builder frees it".to_owned())
        );
        assert_eq!(
            refusal(HOST, root, &heard(Some(3), Vec::new(), Some(WEDGED_LINE))),
            Some(format!(r"check: builder-1: preparing D:\gate-remote failed (status 3): {WEDGED_LINE}")),
            "another status is no wedged refusal"
        );
    }

    #[test]
    fn each_status_of_the_call_is_said_as_it_ended() {
        let root = r"D:\gate-remote";
        let ours = lines(&[&format!("gate: remote version {}", build_version())]);
        assert_eq!(refusal(HOST, root, &heard(Some(0), ours, None)), None, "the same build answered");
        assert_eq!(
            refusal(HOST, root, &heard(Some(0), lines(&["gate: remote version 0.0.0-old"]), None)),
            Some(format!(
                "check: builder-1: runs gate 0.0.0-old, this PC runs {}; run gate push",
                build_version()
            ))
        );
        assert_eq!(
            refusal(
                HOST,
                root,
                &heard(Some(255), Vec::new(), Some("ssh: connect to host builder-1 port 22: Connection refused"))
            ),
            Some("check: builder-1: unreachable: ssh: connect to host builder-1 port 22: Connection refused".to_owned())
        );
        for status in [9009, 2, 126, 127] {
            assert_eq!(
                refusal(HOST, root, &heard(Some(status), Vec::new(), None)),
                Some(format!(
                    "check: builder-1: has no gate box that takes this call (status {status}); run gate push"
                ))
            );
        }
        assert_eq!(
            refusal(HOST, root, &heard(Some(127), Vec::new(), Some("zsh: command not found: gate-box"))),
            Some("check: builder-1: has no gate box that takes this call (status 127); run gate push: zsh: command not found: gate-box".to_owned()),
            "a shell's line of its own is kept"
        );
        assert_eq!(
            refusal(
                HOST,
                root,
                &heard(Some(127), Vec::new(), Some("gate: remote git init failed (status 127)"))
            ),
            Some(r"check: builder-1: preparing D:\gate-remote failed (status 127): gate: remote git init failed (status 127)".to_owned()),
            "a box that spoke on standard error is not a missing box"
        );
        assert_eq!(
            refusal(HOST, root, &heard(Some(127), lines(&["gate: remote git init failed (status 127)"]), None)),
            Some(r"check: builder-1: preparing D:\gate-remote failed (status 127)".to_owned()),
            "a box that spoke on standard output is not a missing box"
        );
        let stamped = "2026-10-25T00:00:00.000000+00:00 gat gate: remote git init failed (status 127)";
        assert_eq!(
            refusal(HOST, root, &heard(Some(127), Vec::new(), Some(stamped))),
            Some(format!(r"check: builder-1: preparing D:\gate-remote failed (status 127): {stamped}")),
            "a stamped box line is read without its stamp"
        );
        assert_eq!(
            refusal(
                HOST,
                root,
                &heard(
                    Some(1),
                    Vec::new(),
                    Some("gate: remote could not create the folder D:\\gate-remote\\work")
                )
            ),
            Some(
                r"check: builder-1: preparing D:\gate-remote failed (status 1): gate: remote could not create the folder D:\gate-remote\work"
                    .to_owned()
            )
        );
        assert_eq!(
            refusal(HOST, root, &heard(Some(3), Vec::new(), None)),
            Some(r"check: builder-1: preparing D:\gate-remote failed (status 3)".to_owned())
        );
    }

    /// A box that refused its own install is said as that, with its why, in place of a failed preparation; another
    /// status with the same line is not that refusal.
    #[test]
    fn a_box_that_refuses_its_install_is_said_as_untrusted() {
        let root = r"D:\gate-remote";
        let line = install_untrusted_line(r"C:\gate\gate.exe is owned by S-1-5-21-1, not SYSTEM");
        assert_eq!(
            refusal(HOST, root, &heard(Some(1), Vec::new(), Some(&line))),
            Some(
                r"check: builder-1: its gate install is not trusted (C:\gate\gate.exe is owned by S-1-5-21-1, not SYSTEM); reinstall with gate push"
                    .to_owned()
            )
        );
        assert_eq!(
            refusal(HOST, root, &heard(Some(3), Vec::new(), Some(&line))),
            Some(format!(r"check: builder-1: preparing D:\gate-remote failed (status 3): {line}"))
        );
        let mut followed = heard(Some(1), Vec::new(), Some("ssh: a later line"));
        followed.errors.insert(0, line);
        assert_eq!(
            refusal(HOST, root, &followed),
            Some(
                r"check: builder-1: its gate install is not trusted (C:\gate\gate.exe is owned by S-1-5-21-1, not SYSTEM); reinstall with gate push"
                    .to_owned()
            ),
            "every line is read, as the client reads them, not the last alone"
        );
    }

    /// A box that refused its work root, as unsafe or as busy, ends no check: the report says it as an item. Another
    /// status with the same line is a failed preparation.
    #[test]
    fn a_box_that_refuses_its_work_root_is_no_refusal_of_the_check() {
        let root = r"D:\gate-remote";
        let version = format!("gate: remote version {}", build_version());
        let unsafe_root = root_unsafe_line(r"D:\gate-remote lets S-1-5-11 add files to it", WORK_ROOT_STEP);
        let busy_root = root_busy_line(r"D:\gate-remote is open in another process; retry when it is closed");
        for line in [unsafe_root.as_str(), busy_root.as_str()] {
            assert_eq!(refusal(HOST, root, &heard(Some(1), lines(&[&version]), Some(line))), None, "{line}");
            assert_eq!(
                refusal(HOST, root, &heard(Some(3), Vec::new(), Some(line))),
                Some(format!(r"check: builder-1: preparing D:\gate-remote failed (status 3): {line}")),
                "{line}"
            );
        }
    }

    /// A box's refusal of its work root is said as the report's problem: unsafe with the installer step, busy with
    /// none; another status, the install refusal or no refusal is none.
    #[test]
    #[expect(clippy::expect_used, reason = "a test that cannot write its cache must fail loudly")]
    fn a_box_that_refuses_its_work_root_leaves_the_box_slots_cache_as_it_was() {
        let (_, state) = warm_scratch("root-refused-box-slots");
        let cache = v1::box_slots_path(&state, None);
        let slots_line = r#"gate: remote box slots {"v":1,"now":"2026-10-28T12:00:04Z","count":1,"holders":[]}"#;
        let slots = BoxSlots::of_line(slots_line).expect("the line reads");
        v1::write_box_slots(&cache, &v1::BoxSlotsRecord::read_at(Timestamp::UNIX_EPOCH, &slots)).expect("the cache can be written");
        let version = format!("gate: remote version {}", build_version());
        let line = root_unsafe_line(r"D:\gate-remote lets S-1-5-11 add files to it", WORK_ROOT_STEP);
        let refused = heard(Some(1), lines(&[&version]), Some(&line));

        let read = box_slots_heard(&refused, None, &Ok(state), Timestamp::now());

        assert_eq!(read, (None, Vec::new()));
        assert!(cache.exists(), "a refused work root leaves the cache");
    }

    #[test]
    fn a_box_that_refuses_its_work_root_is_said_as_its_problem() {
        let version = format!("gate: remote version {}", build_version());
        let unsafe_root = root_unsafe_line(r"D:\gate-remote lets S-1-5-11 add files to it", WORK_ROOT_STEP);
        let busy_root = root_busy_line(r"D:\gate-remote is open in another process; retry when it is closed");
        assert_eq!(
            root_problem(&heard(Some(1), lines(&[&version]), Some(&unsafe_root))),
            Some(
                "the work root is not locked down: D:\\gate-remote lets S-1-5-11 add files to it; run the installer's \
                 \"Gate work root\" step (install-toolchains.ps1 -Only \"Gate work root\")"
                    .to_owned()
            )
        );
        assert_eq!(
            root_problem(&heard(Some(1), lines(&[&version]), Some(&busy_root))),
            Some(r"the work root is busy: D:\gate-remote is open in another process; retry when it is closed".to_owned())
        );
        assert_eq!(root_problem(&heard(Some(3), Vec::new(), Some(&unsafe_root))), None, "another status");
        assert_eq!(root_problem(&heard(None, Vec::new(), Some(&busy_root))), None, "no status");
        let install = install_untrusted_line(r"C:\gate\gate.exe is owned by S-1-5-21-1, not SYSTEM");
        assert_eq!(root_problem(&heard(Some(1), Vec::new(), Some(&install))), None, "the install refusal");
        assert_eq!(root_problem(&heard(Some(0), lines(&[&version]), None)), None, "an answer");
    }

    /// A builder that refused its work root answered no probe and read no warm-up: its pinned godot is skipped, not
    /// missing, and the builder's warm-up is not said, so only the root counts as missing.
    #[test]
    fn a_refused_work_root_skips_every_tool_and_the_builder_s_warm_up() {
        let Some(pin) = Pin::parse("4.7.2") else {
            unreachable!("4.7.2 is a pin");
        };
        let (root, state) = warm_scratch("refused-root");
        let version = format!("gate: remote version {}", build_version());
        let line = root_unsafe_line(r"D:\gate-remote lets S-1-5-11 add files to it", WORK_ROOT_STEP);
        let refused = heard(Some(1), lines(&[&version]), Some(&line));
        let mut pinned = declared(vec![need("godot", "4.7.2")], None);
        pinned.godot = Some(vec![pin]);
        let mut problems = Vec::new();
        let mut refusing = checked(pinned, &["godot"], &refused.lines, refused.last_error.as_deref());
        refusing.root_problem = root_problem(&refused);
        refusing.warmup = warm_items(&root, consenting(&state), HOST, &refused.lines, &mut problems).items;

        assert_eq!(
            said(AT, &refusing).lines,
            [
                Line::Out("check: builder-1: app (work folder app-1a2b3c4d)".to_owned()),
                Line::Out("check: builder-1: godot skipped: the builder gave no answer".to_owned()),
                Line::Out(
                    "check: builder-1: the work root is not locked down: D:\\gate-remote lets S-1-5-11 add files to it; run \
                     the installer's \"Gate work root\" step (install-toolchains.ps1 -Only \"Gate work root\")"
                        .to_owned()
                ),
                Line::Out("check: builder-1: 1 missing, 0 too old, 1 skipped".to_owned()),
            ]
        );
        assert_eq!(said(AT, &refusing).status, 1);
        assert!(problems.is_empty(), "{problems:?}");
    }

    /// An ssh that exits 255 with nothing on its standard error still says why the builder is unreachable.
    #[test]
    fn an_ssh_failure_with_no_message_says_ssh_exited_255() {
        let root = r"D:\gate-remote";
        assert_eq!(
            refusal(HOST, root, &heard(Some(255), Vec::new(), None)),
            Some("check: builder-1: unreachable: ssh exited 255 with no message".to_owned())
        );
        assert_eq!(
            refusal(HOST, root, &heard(Some(255), Vec::new(), Some("ssh: connection lost\r"))),
            Some("check: builder-1: unreachable: ssh exited 255 with no message".to_owned()),
            "a line a carriage return ends shows as nothing"
        );
    }

    #[test]
    fn only_a_call_ended_at_its_bound_is_unreachable() {
        let bound = Duration::from_millis(500);
        let named = "C:\\ssh.exe -o BatchMode=yes -- builder-1 \"gate.exe\" box preflight eyJLZXkiOiJhcHAifQ==";
        let late = format!("{named} did not answer in 500 ms");
        let shown = "C:\\ssh.exe";
        assert_eq!(
            failure(GitError::Failed(late.clone()), &late, shown, bound),
            Failure::Unreachable("no answer in 500 ms".to_owned())
        );
        assert_eq!(
            failure(
                GitError::Failed(format!("{late}, and could not be stopped: access denied")),
                &late,
                shown,
                bound
            ),
            Failure::Other("no answer in 500 ms, and ssh could not be stopped: access denied".to_owned())
        );
        assert_eq!(
            failure(
                GitError::Failed(format!("{late}, and {shown} could not be stopped: access denied")),
                &late,
                shown,
                bound
            ),
            Failure::Other("no answer in 500 ms, and ssh could not be stopped: access denied".to_owned())
        );
        let odd_named = "C:\\could not be stopped: x\\ssh.exe -- builder-1 \"gate.exe\" box preflight eyJLZXkiOiJhcHAifQ==";
        let odd_late = format!("{odd_named} did not answer in 500 ms");
        let odd_shown = "C:\\could not be stopped: x\\ssh.exe";
        assert_eq!(
            failure(
                GitError::Failed(format!("{odd_late}, and could not be stopped: access denied")),
                &odd_late,
                odd_shown,
                bound
            ),
            Failure::Other("no answer in 500 ms, and ssh could not be stopped: access denied".to_owned()),
            "only what follows the late line is read for why the kill failed"
        );
        assert_eq!(
            failure(GitError::Failed(format!("{odd_late}; then something else")), &odd_late, odd_shown, bound),
            Failure::Other(format!("{odd_shown} did not answer in 500 ms; then something else")),
            "a late line with no kill failure after it never shows the payload"
        );
        assert_eq!(
            failure(GitError::OverCap(format!("{named} wrote more than 16 MiB")), &late, shown, bound),
            Failure::Other("C:\\ssh.exe wrote more than 16 MiB".to_owned()),
            "the line's payload is never said"
        );
        assert_eq!(
            failure(GitError::Failed("cannot run C:\\ssh.exe: access denied".to_owned()), &late, shown, bound),
            Failure::Other("cannot run C:\\ssh.exe: access denied".to_owned())
        );
        assert_eq!(
            Failure::Other("cannot run C:\\ssh.exe: access denied".to_owned()).line(HOST),
            "check: builder-1: cannot run C:\\ssh.exe: access denied"
        );
        assert_eq!(
            Failure::Unreachable("no answer in 500 ms".to_owned()).line(HOST),
            "check: builder-1: unreachable: no answer in 500 ms"
        );
    }
}
