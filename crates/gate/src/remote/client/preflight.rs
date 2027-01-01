//! The preflight call, and the lines and ends of a builder that refuses the run.

use std::sync::Arc;
use std::time::Instant;

use gate_args::BoxVerb;
use gate_router::{BuilderOs, UsedTool, escaped};
use gate_state::v1;
use gate_state::{FallbackReason, LowDiskFacts, LowDiskPrune};
use gate_wire::floor::PruneStart;
use gate_wire::{GIB, VOLUME_ANSWERS, VOLUME_STUCK, build_version};
use jiff::Timestamp;

use super::called::{Called, Echo};
use super::feed::CallOnly;
use super::limits::Watch;
use super::said::{
    boot_time, box_slots_kept, created_of, new_work_tree, no_box, other_build, request_refused, sdks_of, shell_said, their_version, user_tools_of,
};
use super::{Attempt, End, Prepared, low_disk_of};
use crate::remote::git::{self, Git};
use crate::remote::payload::{self, Location};
use crate::remote::retry::SSH_FAILED;
use crate::remote::toolchain;
use crate::remote::watchdog::Cut;
use crate::remote::{INSTALL_UNTRUSTED, REFUSED, install_why, root_busy_why, root_why};
use crate::user_tool;

impl Attempt<'_, '_> {
    /// The preflight: readies the work folder, asks the builder to probe the tools of `needs`, and checks the builder
    /// runs this gate's version. Whether it created the bare repository just now, the builder's boot time, its SDKs and
    /// what it said of each tool sent. A builder with no `gate box` that takes the run is not routed, as one of another
    /// version is not. Says its start, and once it passed how long it took across every attempt; a refused one says its
    /// refusal alone, and no end line. A log-only call, the drain's and the slot wait's poll, says neither line.
    pub(super) fn preflight(&mut self, location: &Location, needs: &[(String, String)], user_tools: &[String]) -> Result<Prepared, End> {
        self.go_on()?;
        let said = self.polled.is_none();
        if said {
            self.say(format!("gate: preflighting {}", self.call.host()));
        }
        let started = Instant::now();
        let nonce: Arc<str> = Arc::from(payload::run_nonce());
        let input = payload::input(&payload::preflight_word(location, needs, user_tools, &nonce, self.call.critical), None);
        let sent: Vec<String> = needs.iter().map(|(name, _)| name.clone()).collect();
        let watch = Watch::Setup(self.limits_for("preflight"));
        let raise = self.raises_at("preflight");
        let (mut called, _) = self.with_retry(SSH_FAILED, |attempt| {
            let only = CallOnly {
                tag_nonce: Some(Arc::clone(&nonce)),
                ..CallOnly::plain(Arc::clone(&input))
            };
            attempt.ssh(BoxVerb::Preflight, Echo::LogOnly, watch, raise, only)
        })?;
        let at = Timestamp::now();
        let new_tree = new_work_tree(&called.lines);
        let created = created_of(&called.lines).map(str::to_owned).collect();
        let boot = boot_time(&called.lines).map(str::to_owned);
        let sdks = sdks_of(&called.lines);
        let tools = toolchain::reported(&called.lines, &sent);
        let user_tools = user_tools_of(&called.lines, user_tools);
        let low_disk = low_disk_of(&called.lines);
        let ended = preflight_ended(self.call.host(), self.profile().root(), &called);
        let cache = v1::box_slots_path(self.call.state_dir, self.call.builder.id.as_deref());
        let unkept = box_slots_kept(&called.lines, &ended, &cache, at);
        self.lines.append(&mut called.lines);
        // The cache is ops-tower's, not the run's: its problems go to the log alone.
        for problem in unkept {
            self.logged_kept(format!("gate: {problem}"));
        }
        self.not_started_if_killed("the preflight", &called)?;
        if let Err((line, end)) = ended {
            if let Some(line) = line {
                self.say(line);
            }
            return Err(end);
        }
        if said {
            self.say(format!(
                "gate: preflighted {} in {:.1} s",
                self.call.host(),
                started.elapsed().as_secs_f64()
            ));
        }
        self.low_disk_said(low_disk, said);
        Ok(Prepared {
            created,
            new_tree,
            boot,
            sdks,
            sent,
            tools,
            user_tools,
        })
    }

    /// Says, unless `said` is false, that the builder is low on disk and what its preflight did about its age prune,
    /// as `low_disk` has it ([`low_disk_of`]), and keeps it for the release's `lowDisk` fact; nothing for `None`, as for
    /// an older box, which says neither line.
    fn low_disk_said(&mut self, low_disk: Option<(u64, u64, PruneStart)>, said: bool) {
        let Some((free, total, prune)) = low_disk else {
            return;
        };
        let host = self.call.host().to_owned();
        let (free_gib, total_gib) = (free / GIB, total / GIB);
        let (doing, kept) = match prune {
            PruneStart::Started => ("the builder is pruning".to_owned(), LowDiskPrune::Started),
            PruneStart::Recent(_) => ("the builder is pruning".to_owned(), LowDiskPrune::Recent),
            PruneStart::Failed(why) => (format!("its prune did not start: {why}"), LowDiskPrune::Failed),
        };
        if said {
            self.say(format!(
                "gate: remote {host} is low on disk: {free_gib} GiB free of {total_gib} GiB; {doing}"
            ));
        }
        self.low_disk = Some(LowDiskFacts {
            builder: host,
            free_gib,
            prune: kept,
        });
    }

    /// The run's preflight ([`Attempt::preflight`]), sent the user tools the route matched, the bare repositories it
    /// created kept; before it, this PC's fingerprint of each of those tools ([`Attempt::user_tool_prints`]), and after
    /// it the check that the builder's copy of each is this PC's ([`Attempt::user_tools_current`]). The time from
    /// `begun` is the run's snapshot, and the preflight's own time is timed however it ends.
    pub(super) fn preflighted(&mut self, location: &Location, needs: &[(String, String)], begun: Instant) -> Result<Prepared, End> {
        self.split.snapshot = Some(begun.elapsed());
        let started = Instant::now();
        let ended = self.preflight_step(location, needs);
        self.split.preflight = Some(started.elapsed());
        ended
    }

    /// The preflight [`Attempt::preflighted`] times, however it ends.
    fn preflight_step(&mut self, location: &Location, needs: &[(String, String)]) -> Result<Prepared, End> {
        let prints = self.user_tool_prints()?;
        let paths: Vec<String> = prints.iter().map(|(path, _)| path.clone()).collect();
        let prepared = self.preflight(location, needs, &paths)?;
        self.carried.add(self.call.host(), prepared.new_tree, &prepared.created);
        self.user_tools_current(&prints, &prepared)?;
        Ok(prepared)
    }

    /// This PC's fingerprint of each user tool the route matched for the command, with its path, in the route's order
    /// ([`user_tool::fingerprint`]); none when it matched none. A copy that cannot be read keeps the run here, saying why.
    fn user_tool_prints(&mut self) -> Result<Vec<(String, String)>, End> {
        let tools: &[UsedTool] = self.call.user_tools;
        let mut prints = Vec::with_capacity(tools.len());
        for tool in tools {
            match self.user_tool_print(tool) {
                Ok(fingerprint) => prints.push((tool.path.clone(), fingerprint)),
                Err(why) => {
                    // A copy this PC cannot read is the PC's own failure, which no other builder helps with.
                    self.say(format!("gate: not routed: cannot read this PC's {}: {why}", escaped(&tool.path)));
                    return Err(End::Refused(FallbackReason::Client));
                }
            }
        }
        Ok(prints)
    }

    /// The fingerprint of this PC's copy of the user tool `tool` by its kind ([`user_tool::fingerprint`]): a git
    /// folder's tracked files, as `git ls-files -z` run in its folder lists them, asked with no worktree's variables,
    /// or an installed folder's `VERSION` and `current`; else why it cannot be read.
    fn user_tool_print(&self, tool: &UsedTool) -> Result<String, String> {
        user_tool::fingerprint(tool, |folder| {
            Git::find(folder)?
                .output_bytes_within(&self.git_call(folder, &["ls-files", "-z"], &[], None), git::OUTPUT_CAP)
                .map_err(String::from)
        })
    }

    /// Keeps the run here when the builder's copy of a user tool of `prints`, this PC's fingerprints, is not this
    /// PC's: the first one it has no copy of, or whose copy records another fingerprint, says so. Nothing for copies
    /// that match.
    fn user_tools_current(&mut self, prints: &[(String, String)], prepared: &Prepared) -> Result<(), End> {
        let host = self.call.host();
        for (path, ours) in prints {
            let theirs = prepared
                .user_tools
                .iter()
                .find(|(sent, _)| sent == path)
                .and_then(|(_, recorded)| recorded.as_deref());
            let line = match theirs {
                None => missing_copy_line(host, path, self.call.builder.os),
                Some(theirs) if theirs != ours => {
                    format!(
                        "gate: not routed: {host}'s copy of {} differs from this PC's; run gate push",
                        escaped(path)
                    )
                }
                Some(_) => continue,
            };
            self.say(line);
            return Err(End::Refused(FallbackReason::Tools));
        }
        Ok(())
    }
}

/// The line refusing the builder `host`, of the system `os`, that has no copy of the user tool at `path`: a macOS
/// builder, which `gate push` gives no user tools, is told so; a Windows builder is told to run `gate push`.
pub(super) fn missing_copy_line(host: &str, path: &str, os: BuilderOs) -> String {
    match os {
        BuilderOs::Macos => format!("gate: not routed: {host} is a macOS builder, which gets no user tools from gate push"),
        BuilderOs::Windows => format!("gate: not routed: {host} has no copy of {}; run gate push", escaped(path)),
    }
}

/// The line refusing a builder `host` whose version, `theirs`, is not `ours`; `None` when they are the same. A
/// builder that said no version runs one unknown; one that did is shown by its first 4 KiB, escaped.
pub(super) fn version_refusal(host: &str, theirs: Option<&str>, ours: &str) -> Option<String> {
    other_build(theirs, ours).map(|shown| format!("gate: not routed: {host} runs gate {shown}, this PC {ours}; run gate push"))
}

/// The line refusing a builder `host` whose box refused its install in the call `called`: one that exited 1 having
/// said [`INSTALL_UNTRUSTED`] before any start marker ([`install_refusal`]); `None` for any other call, and for one
/// past the start marker, which a command's own output may have said.
pub(super) fn install_refused(host: &str, called: &Called) -> Option<String> {
    if called.started {
        return None;
    }
    install_refusal(host, called.status, called.lines.iter().chain(&called.last_error).map(String::as_str))
}

/// What the PC's check of a builder's work volume found: a write to the work volume that has not returned, a volume
/// that answered a write, or no evidence either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Volume {
    Stuck,
    Answers,
    Unknown,
}

/// What the volume check's call `called` said, read from its lines whatever its cut or status: a line equal to
/// [`gate_wire::VOLUME_STUCK`] is a stuck write, and a line starting with [`gate_wire::VOLUME_ANSWERS`] an answer;
/// anything else is no evidence.
pub(super) fn volume_said(called: &Called) -> Volume {
    if called.lines.iter().any(|line| line == VOLUME_STUCK) {
        Volume::Stuck
    } else if called.lines.iter().any(|line| line.starts_with(VOLUME_ANSWERS)) {
        Volume::Answers
    } else {
        Volume::Unknown
    }
}

/// The line naming `host` as what a run call or an outputs fetch cut for a stall was stuck on, its work volume not
/// answering a write.
pub(super) fn builder_stuck_line(host: &str) -> String {
    format!("gate: {host} answers, but its work volume has not answered a write for 20 s: the builder is stuck, not the command")
}

/// The line saying the call `what`, a preflight or a push, to `host` was cut at `cut`, worded with what the volume
/// check found, `volume`: a stuck volume names the builder wedged, an answering one is added to the unreachable line,
/// and no evidence leaves the line as it was.
pub(super) fn volume_line(host: &str, what: &str, cut: Cut, volume: Volume) -> String {
    match volume {
        Volume::Stuck => format!(
            "gate: remote {host} wedged: {} and a write to its work volume has not returned",
            cut.reason(what)
        ),
        Volume::Answers => format!("gate: remote {host} unreachable: {}; its work volume answers", cut.reason(what)),
        Volume::Unknown => format!("gate: remote {host} unreachable: {}", cut.reason(what)),
    }
}

/// How the preflight call `called` to the builder `host` under `root` ends the attempt, a kill ruled out first by its
/// caller: the drain's refusal, read before anything else the box said, its version line included; then a refusal
/// tag with the refusal's status, `full` a builder whose own slots are all held; then a refusal of its install or work
/// root; then the ends [`preflight_status_ended`] gives for its status (a box that says why it did not take the
/// request, a failed connection, a builder with no `gate box`, or another failure line); and then the version compare, a
/// builder that stated another version refused, which also reads a status 75
/// with an unreadable refusal tag of another build. `Ok` for a preflight that passed.
pub(super) fn preflight_ended(host: &str, root: &str, called: &Called) -> Result<(), (Option<String>, End)> {
    if let Some(drain) = called.draining() {
        return Err((None, End::Draining(drain)));
    }
    // A refusal tag, read as the run call reads one: the box said its own line after it.
    if let Some(reason) = called.refusal()
        && i64::from(called.status) == REFUSED
    {
        return Err((None, End::Refused(reason)));
    }
    if let Some((line, reason)) = preflight_refusal(host, called) {
        return Err((Some(line), End::Refused(reason)));
    }
    if let Some(ended) = preflight_status_ended(host, root, called) {
        return Err(ended);
    }
    // The builder's whole text must be this build's, so another build of the same package version is refused too.
    let theirs = their_version(&called.lines);
    match version_refusal(host, theirs, &build_version()) {
        Some(line) => Err((Some(line), End::OtherBuild(theirs.map(str::to_owned)))),
        None => Ok(()),
    }
}

/// The end the preflight call `called` to the builder `host` under `root` takes for its status and, at a usage status,
/// its last error line: a box that says why it did not take the request, a failed connection, a builder with no
/// `gate box`, or any other status with its failure line; `None` for a status 0, and for a status 75 with no refusal
/// tag this build reads and a stated builder version other than this build's, which [`preflight_ended`] reads as
/// another build's refusal.
fn preflight_status_ended(host: &str, root: &str, called: &Called) -> Option<(Option<String>, End)> {
    if let Some(why) = request_refused(called.status, called.last_error.as_deref()) {
        let line = format!(
            "gate: not routed: {host}'s gate box did not take this run (preflight status {}): {why}",
            called.status
        );
        return Some((Some(line), End::Refused(FallbackReason::Version)));
    }
    match called.status {
        0 => None,
        SSH_FAILED => {
            let last = git::failure_text(&[called.last_error.as_deref().unwrap_or_default()]);
            let line = format!("gate: remote {host} unreachable: {last}");
            Some((Some(line), End::Refused(FallbackReason::Unreachable)))
        }
        status if no_box(status, &called.lines, called.last_error.as_deref()) => {
            let said = shell_said(status, called.last_error.as_deref());
            let line = format!("gate: not routed: {host} has no gate box that takes this run (preflight status {status}){said}");
            Some((Some(line), End::Refused(FallbackReason::Version)))
        }
        // Status 75 with no refusal this build reads and a stated version other than this build's, newer or older:
        // the version compare reads it as another build's refusal.
        _ if unreadable_refusal_for_other_build(called) => None,
        status => {
            let line = format!("gate: preparing {root} on {host} failed (status {status})");
            Some((Some(line), End::Status(i64::from(status))))
        }
    }
}

/// Whether the preflight call `called` ended with status 75 and no refusal tag this build reads, with a stated builder
/// version other than this build's, newer or older: another build's refusal, which the version compare reads.
fn unreadable_refusal_for_other_build(called: &Called) -> bool {
    i64::from(called.status) == REFUSED && called.refusal().is_none() && their_version(&called.lines).is_some_and(|theirs| theirs != build_version())
}

/// The line refusing a builder `host` whose box refused the preflight call `called`, and the reason the run falls back
/// for: its install, read first ([`install_refused`]), then its work root ([`root_refused`]); `None` for any other call.
pub(super) fn preflight_refusal(host: &str, called: &Called) -> Option<(String, FallbackReason)> {
    install_refused(host, called)
        .map(|line| (line, FallbackReason::Install))
        .or_else(|| root_refused(host, called).map(|line| (line, FallbackReason::Root)))
}

/// The line refusing a builder `host` whose box refused its work root in the preflight call `called`: one that exited
/// [`super::ROOT_STATUS`](crate::remote::ROOT_STATUS) having said, before any start marker, that the root is not locked down ([`root_why`]),
/// which names the installer step that locks it, or that another process holds it open ([`root_busy_why`]), which
/// names none. `None` for any other call, and for an older box, which says neither.
pub(super) fn root_refused(host: &str, called: &Called) -> Option<String> {
    if called.started {
        return None;
    }
    let said = || called.lines.iter().chain(&called.last_error).map(String::as_str);
    if let Some(why) = root_why(called.status, said()) {
        return Some(format!("gate: not routed: {host}'s work root is not locked down: {}", escaped(why)));
    }
    root_busy_why(called.status, said()).map(|why| format!("gate: not routed: {host}'s work root is busy: {}", escaped(why)))
}

/// [`install_refused`] for the run call, whose lines before the start marker relay the work folder's checkout, restore
/// and hooks: the plain line counts only as the call's one line, as the box says it when it refuses before reading the
/// run's request. Once it has read it, the box refuses for its install with the run's `install` refusal tag instead.
pub(super) fn run_install_refused(host: &str, called: &Called) -> Option<String> {
    if called.lines.len() != 1 {
        return None;
    }
    install_refused(host, called)
}

/// The line refusing a builder `host` whose box refused its install: its call exited [`INSTALL_STATUS`] with one of
/// `said`, the lines it wrote, starting [`INSTALL_UNTRUSTED`] ([`install_why`]); `None` for any other call. The box's
/// why is shown escaped.
pub(super) fn install_refusal<'a>(host: &str, status: i32, said: impl IntoIterator<Item = &'a str>) -> Option<String> {
    Some(install_refusal_line(host, install_why(status, said)?))
}

/// The line refusing a builder `host` whose gate install is not trusted, for `why`; the line the preflight's plain
/// refusal and the run call's `install` tag both end in ([`install_refusal`], [`install_tag_refusal`]).
fn install_refusal_line(host: &str, why: &str) -> String {
    format!(
        "gate: not routed: {host}'s gate is not installed where only administrators can change it ({}); run gate check --builder",
        escaped(why)
    )
}

/// The line refusing a builder `host` whose run call was refused with the run's `install` tag: the box's
/// [`INSTALL_UNTRUSTED`] line said after the tag, shown escaped; `None` when the box said none. The call ends at 75, not
/// [`INSTALL_STATUS`], so [`install_refusal`] does not read it.
pub(super) fn install_tag_refusal<'a>(host: &str, said: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let why = said.into_iter().find_map(|line| line.strip_prefix(INSTALL_UNTRUSTED))?;
    Some(install_refusal_line(host, git::first_bytes(why, git::FAILURE_BYTES)))
}
