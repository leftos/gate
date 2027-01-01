//! What a builder says of itself, read from its lines, and the lines the client says of it.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gate_args::TestSeams;
use gate_router::escaped;
use gate_state::FallbackReason;
use gate_state::v1;
use gate_win32::Interrupt;
use gate_wire::slots::{BOX_SLOTS_LINE, BoxSlots};
use gate_wire::stamp;
use gate_wire::{
    CREATED_PREFIX, NEW_WORK_TREE, SDKS_PREFIX, SHA256_DIGITS, USER_TOOL_PREFIX, VERSION_PREFIX, WARM_PREFIX, build_version, is_lower_hex,
};
use jiff::Timestamp;

use super::{BOOT, BOOT_SLACK, End};
use crate::boxside::reboot::REBOOT_PENDING;
use crate::environment::Variables;
use crate::remote::git::{self, GitError};
use crate::remote::parity;
use crate::remote::watchdog::{self, Cut};
use crate::run::{is_within, resolved};

/// The statuses of a preflight whose builder has no `gate box` that takes the run: cmd's for a program it cannot find,
/// a gate's usage error for a payload it does not read, and a Unix shell's for a program it found but could not run and
/// for one it did not find, the last two only when the shell said no line of the box's own ([`no_box`]).
pub(crate) const NOT_RECOGNIZED: i32 = 9009;
pub(crate) const USAGE: i32 = 2;
pub(crate) const SHELL_CANNOT_EXECUTE: i32 = 126;
pub(crate) const SHELL_NOT_FOUND: i32 = 127;

/// Whether the preflight call that ended with `status`, its standard output `lines` and standard error `errors`, came
/// from a builder with no gate box that takes the run: cmd's status for a program it cannot find, a gate's usage
/// status, or a Unix shell's 126 or 127 with no line of the box's own on either stream, since a box that ran says
/// `gate: …` before it ends with a status.
pub(crate) fn no_box<'a>(status: i32, lines: &'a [String], errors: impl IntoIterator<Item = &'a str>) -> bool {
    if matches!(status, NOT_RECOGNIZED | USAGE) {
        return true;
    }
    matches!(status, SHELL_CANNOT_EXECUTE | SHELL_NOT_FOUND) && !box_spoke(lines, errors)
}

/// What a line says in place of the builder's name.
const THE_BUILDER: &str = "the builder";

/// Whether `byte` may be part of a host name, so a name next to it is not a whole word.
fn in_name(byte: Option<&u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b'.')
}

/// `why` with every whole-word occurrence of the builder's ssh `alias`, and of the host part of it after any `user@`,
/// said as "the builder", letter case aside, so no line names the builder; a word is bounded by anything but an ASCII
/// letter or digit, `-` or `.`.
pub(crate) fn unnamed(why: &str, alias: &str) -> String {
    let host = alias.rsplit_once('@').map_or(alias, |(_, host)| host);
    let mut names: Vec<String> = [alias, host]
        .iter()
        .filter(|name| !name.is_empty())
        .map(|name| name.to_ascii_lowercase())
        .collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    names.dedup();
    let lowered = why.to_ascii_lowercase();
    let bytes = lowered.as_bytes();
    let (mut text, mut copied, mut at) = (String::new(), 0, 0);
    while at < bytes.len() {
        let starts_word = at == 0 || !in_name(bytes.get(at - 1));
        let whole = |name: &&String| bytes[at..].starts_with(name.as_bytes()) && !in_name(bytes.get(at + name.len()));
        match names.iter().find(whole).filter(|_| starts_word) {
            Some(name) => {
                text.push_str(&why[copied..at]);
                text.push_str(THE_BUILDER);
                at += name.len();
                copied = at;
            }
            None => at += 1,
        }
    }
    text.push_str(&why[copied..]);
    text
}

/// Whether a preflight call said one of the box's own lines, `gate: …` once its stamp is taken off, on standard output
/// `lines` or standard error `errors`: both boxes stamp the lines they say themselves.
fn box_spoke<'a>(lines: &'a [String], errors: impl IntoIterator<Item = &'a str>) -> bool {
    lines
        .iter()
        .map(String::as_str)
        .chain(errors)
        .any(|line| stamp::unstamped(line).text.starts_with("gate:"))
}

/// How a no-box line ends for a call that ended with `status` and gave `last` on standard error: `: {last}`, escaped,
/// after a Unix shell's 126 or 127 only, whose statuses can be a program's own failure; nothing otherwise, and nothing
/// for a shell that said no line.
pub(crate) fn shell_said(status: i32, last: Option<&str>) -> String {
    match last.filter(|line| !line.trim().is_empty()) {
        Some(last) if matches!(status, SHELL_CANNOT_EXECUTE | SHELL_NOT_FOUND) => format!(": {}", git::failure_text(&[last])),
        _ => String::new(),
    }
}

/// Why the box of a preflight that ended with `status`, `last` its last line on standard error, did not take the
/// request: the first [`git::FAILURE_BYTES`] of that line without its stamp and its `gate: `, escaped, after a usage
/// status and a line that says the box request or its payload was refused; `None` otherwise.
pub(super) fn request_refused(status: i32, last: Option<&str>) -> Option<String> {
    if status != USAGE {
        return None;
    }
    let why = stamp::unstamped(last?).text.strip_prefix("gate: ")?;
    let refused = ["the box request ", "box payload "].iter().any(|start| why.starts_with(start));
    refused.then(|| escaped(git::first_bytes(why, git::FAILURE_BYTES)))
}

/// What the builder's preflight said of the work folder's warm-up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Warm {
    /// Warm with the warm-up file of this hash.
    Hash(String),
    /// Not warm: `none`.
    NoHash,
    /// No warm line where one is read, or one that is neither `none` nor a hash: counted as not warm.
    Unseen,
}

/// The paths of the preflight's `gate: remote created <bare>` lines among `lines`, in order, as the box said them:
/// escaped ([`gate_wire::created_line`]), the rest of each line untrimmed.
pub(crate) fn created_of(lines: &[String]) -> impl Iterator<Item = &str> {
    lines.iter().filter_map(|line| line.strip_prefix(CREATED_PREFIX))
}

/// Whether the preflight said it created the bare repository `bare`: one of the `created` lines' paths is `bare` as the
/// box says it, escaped ([`gate_wire::created_line`]). `escaped` leaves `\` alone, so a folder named with the text
/// `\u{202e}` and one holding the real mark at that spot compare equal; accepted, as it needs two such bares in one pair.
pub(super) fn said_created(created: &[String], bare: &str) -> bool {
    created.contains(&escaped(bare))
}

/// The work folder's warm-up, from the line right after the preflight's last `gate: remote version` line alone, when it
/// is exactly `gate: remote warm none` or `gate: remote warm ` and 64 lower-case hex digits.
pub(crate) fn warm_of(lines: &[String]) -> Warm {
    let Some(version) = lines.iter().rposition(|line| line.starts_with(VERSION_PREFIX)) else {
        return Warm::Unseen;
    };
    match lines.get(version + 1).and_then(|line| line.strip_prefix(WARM_PREFIX)) {
        Some("none") => Warm::NoHash,
        Some(hash) if is_lower_hex(hash, SHA256_DIGITS) => Warm::Hash(hash.to_owned()),
        _ => Warm::Unseen,
    }
}

/// Whether the preflight said the work folder's tree is new: [`NEW_WORK_TREE`] exactly, right after the warm line that
/// follows its last `gate: remote version` line. A box that never says it reads as not new.
pub(super) fn new_work_tree(lines: &[String]) -> bool {
    let Some(version) = lines.iter().rposition(|line| line.starts_with(VERSION_PREFIX)) else {
        return false;
    };
    let warm_said = lines.get(version + 1).is_some_and(|line| line.starts_with(WARM_PREFIX));
    warm_said && lines.get(version + 2).is_some_and(|line| line == NEW_WORK_TREE)
}

/// The note a run whose work folder on the builder is new says before its run call, its ceiling raised from `from` to
/// `to` whole seconds: naming `gate warm` when the repo's warm-up is set up (`warm_up`), else the warm-up file it needs.
pub(crate) fn cold_line(from: u64, to: u64, warm_up: bool) -> String {
    let prewarm = if warm_up {
        "prewarm the next new worktree with gate warm"
    } else {
        "a .gate/warmup.toml lets gate warm prewarm the next new worktree"
    };
    format!(
        "gate: remote cold: this worktree's work folder on the builder is new or was cleared; \
         the ceiling is raised from {from} s to {to} s; {prewarm}"
    )
}

/// The builder's own slots its preflight `lines` said, from the last box slots line ([`BOX_SLOTS_LINE`]); `None` when
/// it said none. Else why the one it said is ignored, with no prefix.
pub(crate) fn box_slots_of(lines: &[String]) -> Result<Option<BoxSlots>, String> {
    let Some(line) = lines.iter().rev().find(|line| line.starts_with(BOX_SLOTS_LINE)) else {
        return Ok(None);
    };
    BoxSlots::of_line(line)
        .map(Some)
        .map_err(|why| format!("ignored a malformed box slots line: {}", escaped(&why)))
}

/// Writes the builder's own slots `slots`, read at `at`, as its cache at `path` ([`v1::box_slots_path`]).
fn cache_box_slots(path: &Path, at: Timestamp, slots: &BoxSlots) -> io::Result<()> {
    v1::write_box_slots(path, &v1::BoxSlotsRecord::read_at(at, slots))
}

/// The builder's own slots its preflight `lines` said ([`box_slots_of`]), read at `at`, cached at `path`, or the cache
/// there removed when they said none or a malformed line, so no stale one stays. The slots read, and the problems to
/// say, with no prefix: a malformed line, a cache that cannot be written or removed.
pub(crate) fn box_slots_cached(lines: &[String], path: &Path, at: Timestamp) -> (Option<BoxSlots>, Vec<String>) {
    let mut problems = Vec::new();
    let slots = box_slots_of(lines).unwrap_or_else(|problem| {
        problems.push(problem);
        None
    });
    let (verb, kept) = match &slots {
        Some(slots) => ("write", cache_box_slots(path, at, slots)),
        None => ("remove", v1::remove_box_slots(path)),
    };
    if let Err(error) = kept {
        problems.push(format!(
            "cannot {verb} the box slots cache {}: {error}",
            escaped(&path.display().to_string())
        ));
    }
    (slots, problems)
}

/// Caches at `path`, read at `at`, the builder's own slots a preflight that ended `ended` said among its `lines`
/// ([`box_slots_cached`]): for one that passed, or was refused `full`, `critical`, `going` or `uncounted` by a builder of
/// this build, each of which says its slots; for any other, a version refusal among them, the cache is neither
/// written nor removed. The problems to say, with no prefix.
pub(super) fn box_slots_kept(lines: &[String], ended: &Result<(), (Option<String>, End)>, path: &Path, at: Timestamp) -> Vec<String> {
    let answered = match ended {
        Ok(()) => true,
        Err((_, End::Refused(reason))) => matches!(
            reason,
            FallbackReason::Full | FallbackReason::Critical | FallbackReason::Going | FallbackReason::Uncounted
        ),
        Err(_) => false,
    };
    if !answered || other_build(their_version(lines), &build_version()).is_some() {
        return Vec::new();
    }
    box_slots_cached(lines, path, at).1
}

/// What the preflight `lines` say of each user tool path of `sent`, in its order: the fingerprint of the last user tool
/// line naming it, its path escaped as the box says it ([`gate_wire::user_tool_line`]); `None` when that line says
/// `missing` or no line names it.
pub(super) fn user_tools_of(lines: &[String], sent: &[String]) -> Vec<(String, Option<String>)> {
    sent.iter()
        .map(|path| {
            let shown = escaped(path);
            let said = lines.iter().rev().find_map(|line| {
                let rest = line
                    .strip_prefix(USER_TOOL_PREFIX)?
                    .strip_prefix(shown.as_str())?
                    .strip_prefix(' ')?
                    .trim();
                (!rest.contains(' ')).then_some(rest)
            });
            (path.clone(), said.filter(|said| *said != "missing").map(str::to_owned))
        })
        .collect()
}

/// The builder's version, from the last `gate: remote version <v>` line of its preflight; `None` when it said none.
pub(crate) fn their_version(lines: &[String]) -> Option<&str> {
    lines.iter().rev().find_map(|line| line.strip_prefix(VERSION_PREFIX)).map(str::trim)
}

/// The SDKs the builder lists, from the last `gate: remote sdks <v1,v2|none>` line of its preflight, without `none`;
/// `None` when it said no such line, or one with no list, which skips the parity check.
pub(crate) fn sdks_of(lines: &[String]) -> Option<Vec<String>> {
    lines
        .iter()
        .rev()
        .find_map(|line| line.strip_prefix(SDKS_PREFIX))
        .map(str::trim)
        .filter(|listing| !listing.is_empty())
        .map(parity::listed)
}

/// Whether the builder's preflight said a reboot is pending, from a `gate: remote reboot pending` line matched whole;
/// `false` when it said none.
pub(crate) fn reboot_pending(lines: &[String]) -> bool {
    lines.iter().any(|line| line == REBOOT_PENDING)
}

/// How long this PC's `dotnet --list-sdks` may take: `--test-dotnet-limit-ms` when given, else [`git::DOTNET_LIMIT`].
pub(super) fn dotnet_limit(seams: &TestSeams) -> Duration {
    seams.dotnet_limit_ms.map_or(git::DOTNET_LIMIT, Duration::from_millis)
}

/// What `dotnet --list-sdks` lists on this PC, as [`git::sdk_listing`] reads it within `limit` and `drain`, with the folders inside each of
/// `worktrees` dropped from the `PATH` of `variables`, each compared by its canonical path so a junction does not get
/// around it, and a dotnet found that still lies inside any of them refused. A `PATH` that cannot be read that way
/// cannot be read at all.
pub(crate) fn local_sdk_listing(
    variables: Variables,
    worktrees: &[&Path],
    limit: Duration,
    drain: Duration,
    interrupt: Option<Interrupt>,
) -> Result<String, GitError> {
    let variables = worktrees
        .iter()
        .try_fold(variables, |variables, worktree| outside_worktree(variables, worktree))
        .map_err(GitError::Failed)?;
    git::sdk_listing(variables, limit, drain, interrupt, worktrees)
}

/// `variables` with the folders inside `worktree` dropped from their `PATH`, as [`path_outside`] rebuilds it, so a
/// program of the repo's own is never found along it; else why the `PATH` cannot be rebuilt. This PC's SDK list and
/// `gate check`'s tool probes look for their programs along it.
pub(crate) fn outside_worktree(variables: Variables, worktree: &Path) -> Result<Variables, String> {
    let path = path_outside(&variables, worktree)?;
    Ok(variables.with("PATH", &path))
}

/// The `PATH` of `variables` without the folders inside `worktree`, each compared by its canonical path: an `npm run`
/// or an activated venv puts folders of the repo first on `PATH`, where a `dotnet.cmd` of the repo would be found.
/// Else why it cannot be rebuilt: an unmatched quote reads every folder after it as one, which no search finds a
/// dotnet in, so a list read along it would look empty rather than unreadable.
pub(super) fn path_outside(variables: &Variables, worktree: &Path) -> Result<String, String> {
    let worktree = resolved(worktree);
    let path = variables.get("PATH").unwrap_or_default();
    if path.to_string_lossy().matches('"').count() % 2 == 1 {
        return Err("PATH holds an unmatched quote, so the folders after it read as one".to_owned());
    }
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|folder| !is_within(&resolved(folder), &worktree))
        .collect();
    std::env::join_paths(kept)
        .map(|joined| joined.to_string_lossy().into_owned())
        .map_err(|error| format!("PATH cannot be rebuilt without the worktree's folders: {error}"))
}

/// The builder's boot time, from the last `gate: remote boot <time>` line of a preflight or a `boot` call; `None` when
/// it said none, or one with no time. A time that is no timestamp is kept as it is, for [`after_loss`] to refuse.
pub(super) fn boot_time(lines: &[String]) -> Option<&str> {
    lines
        .iter()
        .rev()
        .find_map(|line| line.strip_prefix(BOOT))
        .map(str::trim)
        .filter(|time| !time.is_empty())
}

/// What a lost connection turned out to be.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Loss<'n> {
    /// The builder runs the same boot, or its boot time is unknown: only the connection was lost.
    Lost,
    /// The builder booted again, at this time.
    Restarted(&'n str),
    /// The builder gave no boot time to compare by.
    Unreachable,
}

/// What a lost connection was, from the builder's boot time its preflight said, `before`, and the one it gave after
/// the loss, `now`: a restart when both are timestamps and `now` is more than 30 s later, the slack the box's reading
/// of its boot time needs; no answer when it gave none, or either is no timestamp; else, and with no time `before`, a
/// lost connection. An earlier boot is no restart: a clock that stepped back is not one.
pub(super) fn after_loss<'n>(before: Option<&str>, now: Option<&'n str>) -> Loss<'n> {
    match (before, now) {
        (None, _) => Loss::Lost,
        (Some(_), None) => Loss::Unreachable,
        (Some(before), Some(now)) => match (before.parse::<Timestamp>(), now.parse::<Timestamp>()) {
            (Ok(was), Ok(is)) if is.duration_since(was) > BOOT_SLACK => Loss::Restarted(now),
            (Ok(_), Ok(_)) => Loss::Lost,
            _ => Loss::Unreachable,
        },
    }
}

/// The builder's version, `theirs`, as a line shows it when it is not `ours`; `None` when they are the same. A builder
/// that said no version runs one unknown; one that did is shown by its first 4 KiB, escaped.
pub(crate) fn other_build(theirs: Option<&str>, ours: &str) -> Option<String> {
    (theirs != Some(ours)).then(|| theirs.map_or_else(|| "unknown".to_owned(), |theirs| escaped(git::first_bytes(theirs, git::FAILURE_BYTES))))
}

/// The watchdog's line for a call watched as a fetch, `doing` what it was cut for `cut` doing: STALLED for one that sent
/// nothing for the stall window, TRANSFER TIMED OUT for one still running at its transfer ceiling; `None` for any other
/// cut.
pub(in crate::remote) fn watchdog_line(cut: Cut, doing: &str) -> Option<String> {
    match cut {
        Cut::Silent(window) => Some(watchdog::stalled_line(window)),
        Cut::Ceiling(ceiling) => Some(watchdog::transfer_line(ceiling, doing)),
        Cut::Watchdog(_) | Cut::Late(_) | Cut::TooLong | Cut::TooBig(_) | Cut::ArchiveTooBig(_) => None,
    }
}
