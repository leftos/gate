//! The builder's own slot pool on the Windows box: the count `{root}\slots.json`, and the claims `slots\{n}.json` in
//! `{root}\slots\`, a protected folder made as `drain\` is. A routed run's preflight takes a slot for its drain session
//! ([`taken`]), its run holds it, taking a free one again for a session whose claim lapsed and was taken
//! ([`run_taken`]), and the run's end lets it go ([`Release`]); `gate box hold` takes one for a command it runs
//! ([`hold`]), keeping `slots\{n}.lock` open, shared with no one, for its whole life. Every take and judge runs under the
//! drain's lock ([`drain::under_drain_lock`]), so two takers never get one slot: a session claim is live while its
//! session is live for a call of its own, a hold claim while its lock is held, and a dead claim is removed by the taker
//! that finds it. Every claim in `slots\` counts against the count, one past a lowered count too. With no count file,
//! nothing here takes a slot.
//!
//! A critical run, which measures, takes the whole builder with a critical claim at an index of its own
//! ([`gate_wire::slots::CRITICAL_SLOT`]): it gets it once nothing else is live, and until it ends no other session and no hold gets a
//! slot, whatever the count ([`decided`]). A desktop hold keeps a marker `slots\desktop-{pid}.lock` open the same way
//! ([`desktop_marked`]), so neither starts beside the other. A prune asks whether a critical claim stands without
//! writing anything ([`critical_stands`]).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use gate_args::{BoxRequest, BoxSeams, HoldRequest};
use gate_win32::{Descriptor, Job, Launch, LaunchOutput, Running};
use gate_wire::drain::{DRAIN, LOCK, LOCK_RETRY};
use gate_wire::slots::{
    Asker, BoxSlots, COUNT_FILE, CRITICAL_SLOT, Claim, Decision, HOLD_LINE_POLLS, HOLD_POLL, HoldClaim, Live, NO_COUNT_LINE, Pool, SLOTS,
    SessionClaim, UNCOUNTED_LINE, ceiling_line, claim_index, claim_name, count_of, critical_dead, critical_line, decided, full_line, going_line,
    hold_behind_line, holder_line, holder_refusal, lock_name, unread_count_line, waiting_line,
};
use gate_wire::{Payload, Refusal, escaped, refused_line};
use jiff::Timestamp;
use windows_sys::Win32::Storage::FileSystem::FILE_GENERIC_READ;

use crate::answer::{FAILED_STATUS, USAGE_STATUS};
use crate::boxside::drain::{self, DrainError, HeldRoot, Session, cannot};
use crate::boxside::inputs::{Leftover, protected_folder, protected_security};
use crate::boxside::preflight;
use crate::boxside::run::REFUSED_STATUS;
use crate::boxside::stamping;
use crate::console::Console;
use crate::environment::Variables;
use crate::run::{Written, find_program, written};

/// The nonce a hold's `full` refusal tag carries, a hold having no payload to take one from.
const HOLD_NONCE: &str = "hold";
/// A hold's status when its ceiling ended its command.
const CEILING_STATUS: u32 = 124;
/// A hold's status when its command could not be started.
const NOT_STARTED_STATUS: u32 = 127;

/// The slot count of the held root `held` at `root`: `None` with no count file. Else why the file cannot be read or is
/// malformed, which counts as no file.
fn count_at(held: &File, root: &Path) -> Result<Option<u32>, String> {
    let path = root.join(COUNT_FILE);
    let Some(mut file) = drain::existing(held, COUNT_FILE).map_err(|error| cannot("open", &path, &error))? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|error| cannot("read", &path, &error))?;
    count_of(&String::from_utf8_lossy(&bytes))
        .map(Some)
        .map_err(|why| format!("{}: {why}", escaped(&path.to_string_lossy())))
}

/// `slots\` beneath the held root `held` at `root`, made as a protected folder when missing and refused as another
/// account's or a link, with the security its files are written with.
fn slots_folder(held: &File, root: &Path) -> Result<(File, Descriptor), String> {
    let security = protected_security()?;
    let folder = protected_folder(held, &root.join(SLOTS), FILE_GENERIC_READ, &security, Leftover::Refuse)?;
    Ok((folder, security))
}

/// The index of a slot's claim `{n}.json` or lock `{n}.lock` named `name`; `None` for any other name.
fn slot_index(name: &str) -> Option<usize> {
    let (stem, extension) = name.rsplit_once('.')?;
    let known = extension.eq_ignore_ascii_case("json") || extension.eq_ignore_ascii_case("lock");
    if !known || stem.is_empty() || !stem.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

/// What a desktop hold's marker is named before its process id ([`marker_name`]).
const MARKER_START: &str = "desktop-";
/// What a desktop hold's marker is named after its process id.
const MARKER_END: &str = ".lock";

/// The file name of the marker of the desktop hold whose process is `pid`, which names no slot ([`slot_index`]).
fn marker_name(pid: u32) -> String {
    format!("{MARKER_START}{pid}{MARKER_END}")
}

/// Whether `name` is a desktop hold's marker ([`marker_name`]).
fn is_marker(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.strip_prefix(MARKER_START)
        .and_then(|rest| rest.strip_suffix(MARKER_END))
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The judge of the slots in `folder` at `path`, under the drain lock: `session_live` says whether a session is live,
/// and a critical claim's age is read at `now`.
struct Judge<'a> {
    folder: &'a File,
    path: &'a Path,
    session_live: &'a dyn Fn(&str) -> Result<bool, String>,
    now: Timestamp,
}

impl Judge<'_> {
    /// Every slot found live, whatever its index ([`Judge::slot`]), and how many desktop holds are: a marker is live
    /// while it is held open ([`drain::held_open`]), and a dead one is removed.
    fn pool(&self) -> Result<Pool, String> {
        let names = gate_win32::names_beneath(self.folder).map_err(|error| cannot("list", self.path, &error))?;
        let names: Vec<&str> = names.iter().filter_map(|name| name.to_str()).collect();
        let indexes: BTreeSet<usize> = names.iter().filter_map(|name| slot_index(name)).collect();
        let mut pool = Pool::default();
        for n in indexes {
            pool.live.extend(self.slot(n)?);
        }
        for name in names.into_iter().filter(|name| is_marker(name)) {
            pool.desktops += usize::from(self.held(name)?);
        }
        Ok(pool)
    }

    /// Slot `n` when it is live: its lock is held, or its claim is live ([`Judge::claim_live`]). A dead claim is removed.
    fn slot(&self, n: usize) -> Result<Option<Live>, String> {
        let name = claim_name(n);
        let held = self.held(&lock_name(n))?;
        let read = drain::read_text(self.folder, &name).map_err(|error| cannot("read", &self.path.join(&name), &error))?;
        // A claim that does not read names no session, and is live only while its lock is held.
        let claim = read.as_ref().and_then(|(text, _)| Claim::of(text).ok());
        let claim = match claim {
            Some(claim) if self.claim_live(&claim, held)? => Some(claim),
            _ => None,
        };
        if !held && claim.is_none() {
            if read.is_some() {
                drain::removed(self.folder, &name).map_err(|error| cannot("remove", &self.path.join(&name), &error))?;
            }
            return Ok(None);
        }
        Ok(Some(Live { n, claim }))
    }

    /// Whether `claim`, whose slot's lock is `held` or not, is live: a critical one while its session is and it is not
    /// too old ([`critical_dead`]); any other while the lock is held or its session is live.
    fn claim_live(&self, claim: &Claim, held: bool) -> Result<bool, String> {
        if claim.critical().is_some_and(|critical| critical_dead(critical, self.now)) {
            return Ok(false);
        }
        if held && claim.critical().is_none() {
            return Ok(true);
        }
        claim.session().map_or(Ok(false), |id| (self.session_live)(id))
    }

    /// Whether the lock or marker `name` is held open; a dead one is removed.
    fn held(&self, name: &str) -> Result<bool, String> {
        drain::held_open(self.folder, name).map_err(|error| cannot("remove", &self.path.join(name), &error))
    }
}

/// Now, or `--test-box-now`'s second.
pub(super) fn now(seams: &BoxSeams) -> Timestamp {
    seams
        .now
        .and_then(|second| i64::try_from(second).ok())
        .and_then(|second| Timestamp::from_second(second).ok())
        .unwrap_or_else(Timestamp::now)
}

/// The slot count of the root `root`; `None` with no count file, and for one that cannot be read, said on `console`.
fn count_said(root: &HeldRoot<'_>, console: &mut Console) -> Option<u32> {
    match count_at(root.held, root.path) {
        Ok(count) => count,
        Err(why) => {
            stamping::err(console, &unread_count_line(&why));
            None
        }
    }
}

/// Takes a slot, or for a `critical` run the whole builder, for `session` under the root `root`, as [`decided`] says of
/// its count ([`count_said`]) and its slots as they are judged under the drain lock, and writes the claim it says to. A
/// root with no count file that reads refuses a critical run and changes nothing, and one with no `slots\` either holds
/// no critical claim, so an ordinary run needs no slot and no lock is taken. Else [`DrainError::Busy`] for a drain lock
/// another process held past its retry, or why the slot pool could not be read or written.
fn session_took(
    root: &HeldRoot<'_>,
    (session, critical): (&Session<'_>, bool),
    seams: &BoxSeams,
    console: &mut Console,
) -> Result<Decision, DrainError> {
    let count = count_said(root, console);
    let path = root.path.join(SLOTS);
    if count.is_none()
        && let Some(decision) = unjudged(root, critical)?
    {
        return Ok(decision);
    }
    let now = now(seams);
    let fresh = SessionClaim::capped(session.id, session.pc, session.repo, session.command, &now.to_string());
    let fresh = if critical { fresh.critical() } else { fresh };
    drain::under_drain_lock(root, seams, console, |session_live| {
        let (folder, security) = slots_folder(root.held, root.path)?;
        let judge = Judge {
            folder: &folder,
            path: &path,
            session_live,
            now,
        };
        let asker = if critical { Asker::Critical(&fresh) } else { Asker::Session(session.id) };
        let decision = decided(asker, &judge.pool()?, count);
        if let Some((n, claim)) = to_write(&decision, &fresh) {
            let name = claim_name(n);
            drain::write_text(&folder, &name, &Claim::Session(claim.clone()).text(), &security)
                .map_err(|error| cannot("write", &path.join(&name), &error))?;
        }
        Ok(decision)
    })
}

/// What a session gets of the root `root`, which has no count that reads, without a judge of its slots: a `critical` one
/// is refused, and an ordinary one needs no slot where there is no `slots\` to hold a critical claim. `None` when its
/// slots are to be judged. Else why `slots\` could not be opened.
fn unjudged(root: &HeldRoot<'_>, critical: bool) -> Result<Option<Decision>, String> {
    if critical {
        return Ok(Some(Decision::Uncounted));
    }
    let folder = drain::existing(root.held, SLOTS).map_err(|error| cannot("open", &root.path.join(SLOTS), &error))?;
    Ok(folder.is_none().then_some(Decision::Unneeded))
}

/// The claim `decision` says to write and the slot it goes at, `fresh` being the one its session would make now.
fn to_write<'a>(decision: &'a Decision, fresh: &'a SessionClaim) -> Option<(usize, &'a SessionClaim)> {
    match decision {
        Decision::Free(n) | Decision::Going { at: Some(n), .. } => Some((*n, fresh)),
        Decision::Admitted { claim, at: Some(n) } => Some((*n, claim)),
        _ => None,
    }
}

/// The refusal `decision` is, and the line said after its tag; `None` for one that lets the session go on.
fn refusal_of(decision: &Decision) -> Option<(Refusal, String)> {
    match decision {
        Decision::Full { held, count } => Some((Refusal::Full, full_line(*held, *count))),
        Decision::Critical(claim) => Some((Refusal::Critical, critical_line(claim))),
        Decision::Going { names, .. } => Some((Refusal::Going, going_line(names))),
        Decision::Uncounted => Some((Refusal::Uncounted, UNCOUNTED_LINE.to_owned())),
        Decision::Kept(_) | Decision::Free(_) | Decision::Unneeded | Decision::Admitted { .. } => None,
    }
}

/// Says the refusal tag `refusal` of `payload`'s nonce, unstamped as every refusal tag is, and `line`;
/// [`REFUSED_STATUS`].
fn refused_said(payload: &Payload, (refusal, line): (Refusal, &str), console: &mut Console) -> u32 {
    if let Ok(nonce) = payload.nonce() {
        stamping::protocol(console, &refused_line(nonce, refusal));
    }
    stamping::protocol(console, line);
    REFUSED_STATUS
}

/// Says `gate: slots failed: {why}`; [`FAILED_STATUS`].
fn slots_failed(why: &str, console: &mut Console) -> u32 {
    stamping::err(console, &format!("gate: slots failed: {why}"));
    u32::from(FAILED_STATUS)
}

/// Takes a slot, or for a payload that is `Critical` the whole builder, for the admitted preflight of `session` under the
/// root `root` ([`session_took`]): whether the session now holds a claim to let go should the preflight fail, which is
/// false with no session or for an ordinary run on a root with no count file. Refused: `version` and the box slots line
/// ([`looked`]) on stdout, then the refusal's tag and line ([`refusal_of`]), and [`REFUSED_STATUS`]; a critical run
/// refused `going` has its claim there all the same, and it stays. A drain lock another process held past its retry is
/// refused `busy`: `version`, then the busy tag and line ([`drain::busy_said`]), and [`REFUSED_STATUS`]. A slot pool
/// that cannot be read or written fails the preflight: `version`, its line, and [`FAILED_STATUS`].
pub(super) fn taken(
    root: &HeldRoot<'_>,
    session: Option<&Session<'_>>,
    payload: &Payload,
    version: &str,
    seams: &BoxSeams,
    console: &mut Console,
) -> Result<bool, u32> {
    let Some(session) = session else {
        return Ok(false);
    };
    let critical = match payload.critical() {
        Ok(critical) => critical,
        Err(line) => {
            stamping::err(console, &line);
            return Err(u32::from(USAGE_STATUS));
        }
    };
    let took = session_took(root, (session, critical), seams, console);
    let refused = took.as_ref().is_ok_and(|decision| refusal_of(decision).is_some());
    if refused || took.is_err() {
        stamping::out(console, version);
    }
    if refused {
        look_said(looked(root, seams), console);
    }
    claimed(took, payload, console).map(|taken| taken.holds)
}

/// The builder's own slots under the root `root` as a look without the drain lock finds them, at the box's clock
/// (`--test-box-now`'s second): its count, or why its count file does not read, and every claim in `slots\` judged
/// by nobody, none removed; one that does not read is counted unreadable. `None` for a root with neither a count file
/// nor a `slots\` folder. Else why `slots\` could not be opened or listed.
pub(super) fn looked(root: &HeldRoot<'_>, seams: &BoxSeams) -> Result<Option<BoxSlots>, String> {
    let count = count_at(root.held, root.path);
    let path = root.path.join(SLOTS);
    let folder = drain::existing(root.held, SLOTS).map_err(|error| cannot("open", &path, &error))?;
    let claims = match folder {
        Some(folder) => claims_read(&folder, &path)?,
        None if matches!(count, Ok(None)) => return Ok(None),
        None => Vec::new(),
    };
    Ok(Some(BoxSlots::looked(&now(seams).to_string(), count, claims)))
}

/// Each claim `{n}.json` in `folder` at `path`, its slot and its text, `None` for one that could not be read; one
/// gone since the listing is left out. Else why the folder could not be listed.
fn claims_read(folder: &File, path: &Path) -> Result<Vec<(usize, Option<String>)>, String> {
    let names = gate_win32::names_beneath(folder).map_err(|error| cannot("list", path, &error))?;
    let mut claims = Vec::new();
    for name in names.iter().filter_map(|name| name.to_str()) {
        // Only the name a claim is written under, in any case, as the judge reads it.
        let Some(n) = claim_index(&name.to_ascii_lowercase()) else {
            continue;
        };
        match drain::read_text(folder, name) {
            Ok(Some((text, _))) => claims.push((n, Some(text))),
            Ok(None) => {}
            // Counted as unreadable in the line, which is all a look says of a claim it cannot read.
            Err(_) => claims.push((n, None)),
        }
    }
    Ok(claims)
}

/// Says the look `look` ([`looked`]): its box slots line on stdout, nothing for a root without slots, or
/// `gate: slots look failed: {why}` on stderr.
pub(super) fn look_said(look: Result<Option<BoxSlots>, String>, console: &mut Console) {
    match look {
        Ok(Some(slots)) => stamping::out(console, &slots.line()),
        Ok(None) => {}
        Err(why) => stamping::err(console, &format!("gate: slots look failed: {why}")),
    }
}

/// What a session that was let go on holds.
#[derive(Debug, Default)]
pub(crate) struct Taken {
    /// Whether it holds a claim, which its run's end lets go.
    pub(crate) holds: bool,
    /// When a critical one got the builder, in UTC, as its claim says.
    pub(crate) admitted: Option<String>,
}

/// What the look `took` left the session holding; for one refused, its tag and line ([`refused_said`]) and
/// [`REFUSED_STATUS`]; a drain lock another process held past its retry, the `busy` refusal ([`drain::busy_said`]); a
/// pool that could not be read or written, `gate: slots failed: {why}` and [`FAILED_STATUS`].
fn claimed(took: Result<Decision, DrainError>, payload: &Payload, console: &mut Console) -> Result<Taken, u32> {
    let decision = match took {
        Ok(decision) => decision,
        Err(DrainError::Busy(why)) => return Err(drain::busy_said(payload, &why, console)),
        Err(DrainError::Failed(why)) => return Err(slots_failed(&why, console)),
    };
    if let Some((refusal, line)) = refusal_of(&decision) {
        return Err(refused_said(payload, (refusal, &line), console));
    }
    Ok(Taken {
        holds: !matches!(decision, Decision::Unneeded),
        admitted: match &decision {
            Decision::Admitted { claim, .. } => claim.admitted().map(str::to_owned),
            _ => None,
        },
    })
}

/// Holds a slot, or for a payload that is `Critical` the whole builder, for the admitted run of the session `payload`
/// names, its command text `command` and job `job`, under the work folder `work`'s root: the claim its preflight took,
/// or a new one when that lapsed ([`session_took`]). Refused: the refusal's tag and line ([`refusal_of`]), and
/// [`REFUSED_STATUS`]; a drain lock another process held past its retry, the `busy` tag and line
/// ([`drain::busy_said`]), and [`REFUSED_STATUS`]. A run with no session takes nothing, and so does an ordinary one under
/// a root not there or with no count file. Else `gate: slots failed: {why}` and [`FAILED_STATUS`].
pub(crate) fn run_taken(work: &str, payload: &Payload, run: (&str, &str), seams: &BoxSeams, console: &mut Console) -> Result<Taken, u32> {
    let read = drain::session_of(payload, run.0, run.1).and_then(|session| Ok((session, payload.critical()?)));
    let (session, critical) = read.map_err(|why| slots_failed(&why, console))?;
    let Some(session) = session else {
        return Ok(Taken::default());
    };
    let (path, held) = match drain::held_root_of(work) {
        Ok(Some(held)) => held,
        Ok(None) if critical => return claimed(Ok(Decision::Uncounted), payload, console),
        Ok(None) => return Ok(Taken::default()),
        Err(why) => return Err(slots_failed(&why, console)),
    };
    let root = HeldRoot { held: &held, path: &path };
    claimed(session_took(&root, (&session, critical), seams, console), payload, console)
}

/// Whether a critical claim stands under the root `root` at the time `seams` give, read only, as
/// [`drain::barrier_stands`] reads the barrier: no lock is taken and nothing is written or removed, so the prune can ask.
/// A claim stands while its session does ([`drain::session_stands`]) and it is not too old ([`critical_dead`]). A claim
/// that cannot be read is read again over about a second ([`critical_claim_text`]); else why it could not be read.
pub(super) fn critical_stands(root: &Path, seams: &BoxSeams) -> Result<bool, String> {
    if !preflight::is_real_folder(root) {
        return Ok(false);
    }
    let Some(held) = preflight::held_folder_at(root).map_err(|error| cannot("open", root, &error))? else {
        return Ok(false);
    };
    let now = now(seams);
    let text = critical_claim_text(&held, &root.join(SLOTS), || thread::sleep(CLAIM_WAIT))?;
    let claim = text.and_then(|text| Claim::of(&text).ok());
    match claim.as_ref().and_then(Claim::critical) {
        Some(critical) if !critical_dead(critical, now) => drain::session_stands(&held, root, &critical.session, seams),
        _ => Ok(false),
    }
}

/// How many times [`critical_claim_text`] reads the critical claim again after a read of it failed.
const CLAIM_WAITS: u32 = 4;
/// How long [`critical_stands`] waits before each of those reads.
const CLAIM_WAIT: Duration = Duration::from_millis(250);

/// The text of the critical claim in `slots\` at `path` beneath the held root `held`, read again after `between` while
/// it cannot be read, at most [`CLAIM_WAITS`] times; `None` for a claim that is gone, and for a root with no such folder
/// of its own. Else why it could not be read.
fn critical_claim_text(held: &File, path: &Path, mut between: impl FnMut()) -> Result<Option<String>, String> {
    let unread = |error: io::Error| cannot("read", path, &error);
    let Some(folder) = drain::existing(held, SLOTS).map_err(unread)? else {
        return Ok(None);
    };
    if !preflight::is_folder_itself(&folder).map_err(unread)? {
        return Ok(None);
    }
    let name = claim_name(CRITICAL_SLOT);
    let mut waits = 0;
    loop {
        match drain::read_text(&folder, &name) {
            Ok(read) => return Ok(read.map(|(text, _)| text)),
            Err(error) if waits >= CLAIM_WAITS => return Err(cannot("read", &path.join(&name), &error)),
            Err(_) => {
                between();
                waits += 1;
            }
        }
    }
}

/// A desktop hold's marker, open and shared with no one, removed when it drops, a failure said as
/// `gate: slot release failed: {why}` on the box's stderr.
pub(super) struct DesktopMarker {
    file: File,
    name: String,
}

impl Drop for DesktopMarker {
    fn drop(&mut self) {
        // One left behind is dead once this process ends, and the next taker removes it.
        if let Err(error) = gate_win32::delete_opened(&self.file) {
            unremoved_said(&self.name, &error);
        }
    }
}

/// What a desktop hold's look for its marker found.
pub(super) enum Marking {
    /// Its marker, held from now on, so no critical run gets the builder.
    Marked(DesktopMarker),
    /// A builder that counts no slots, which takes no critical run and so no marker.
    Unneeded,
    /// This critical claim stands: no desktop hold begins beside it.
    Behind(SessionClaim),
}

/// One look, under the drain lock, for whether a desktop hold may begin on the builder whose `work` folder is `work`,
/// its slots beside it. Else why the slots could not be read or the marker made.
pub(super) fn desktop_marked(work: &Path, seams: &BoxSeams, console: &mut Console) -> Result<Marking, String> {
    let Some((path, held)) = root_above(work)? else {
        return Ok(Marking::Unneeded);
    };
    let slots = path.join(SLOTS);
    let there = drain::existing(&held, SLOTS).map_err(|error| cannot("open", &slots, &error))?;
    if there.is_none() && matches!(count_at(&held, &path), Ok(None)) {
        return Ok(Marking::Unneeded);
    }
    let root = HeldRoot { held: &held, path: &path };
    drain::under_drain_lock(&root, seams, console, |session_live| {
        let (folder, security) = slots_folder(&held, &path)?;
        let judge = Judge {
            folder: &folder,
            path: &slots,
            session_live,
            now: now(seams),
        };
        if let Some(critical) = judge.pool()?.critical() {
            return Ok(Marking::Behind(critical.clone()));
        }
        let name = marker_name(std::process::id());
        let file = drain::held_share_none(&folder, &name, &security).map_err(|error| cannot("hold", &slots.join(&name), &error))?;
        Ok(Marking::Marked(DesktopMarker { file, name }))
    })
    .map_err(DrainError::into_text)
}

/// The root whose `work` folder is `work`, held ([`drain::held_root_at`]); `None` for one that is not there or a folder
/// with none above it. Else why it cannot be held.
fn root_above(work: &Path) -> Result<Option<(PathBuf, File)>, String> {
    let Some(root) = work.parent().filter(|root| !root.as_os_str().is_empty()) else {
        return Ok(None);
    };
    Ok(drain::held_root_at(root)?.map(|held| (root.to_path_buf(), held)))
}

/// Says that the file `name` of `slots\` could not be removed for `error`, on the box's stderr: a drop is given no
/// console.
fn unremoved_said(name: &str, error: &io::Error) {
    let why = format!("cannot remove {}: {}", escaped(name), escaped(&error.to_string()));
    stamping::err(&mut Console::new(), &format!("gate: slot release failed: {why}"));
}

/// The end of a run of a session, or of its preflight that failed: dropped, it removes the session's claim under the
/// drain lock, so the slot is free for the next taker, and says `gate: slot release failed: {why}` on the box's stderr
/// when it could not. Made after the call's admission and so dropped before it, while the session's holder is still
/// held.
pub(crate) struct Release {
    work: String,
    session: Option<String>,
}

impl Release {
    /// The end of the run in the work folder `work` of the session `payload` names; one with no session lets nothing
    /// go.
    pub(crate) fn at_end(work: &str, payload: &Payload) -> Release {
        Release {
            work: work.to_owned(),
            session: payload.session().ok().flatten().map(str::to_owned),
        }
    }

    /// Keeps the session's slot: dropped now, it lets nothing go, as a preflight that passed needs.
    pub(crate) fn kept(mut self) {
        self.session = None;
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        if let Some(session) = &self.session
            && let Err(why) = released(&self.work, session)
        {
            // A drop is given no console; the box's own streams are the run's. A claim left behind is judged by its
            // session, which lapses at its lease.
            stamping::err(&mut Console::new(), &format!("gate: slot release failed: {why}"));
        }
    }
}

/// Removes every claim of `session` in the `slots\` of the work folder `work`'s root, under the drain lock; a root with
/// no `slots\` or no `drain\` holds none, no slot having been taken without them, and takes no lock. Else why not.
fn released(work: &str, session: &str) -> Result<(), String> {
    let Some((root, held)) = drain::held_root_of(work)? else {
        return Ok(());
    };
    let path = root.join(SLOTS);
    let Some(folder) = drain::existing(&held, SLOTS).map_err(|error| cannot("read", &path, &error))? else {
        return Ok(());
    };
    let drain_path = root.join(DRAIN);
    if drain::existing(&held, DRAIN)
        .map_err(|error| cannot("read", &drain_path, &error))?
        .is_none()
    {
        return Ok(());
    }
    let _lock = drain::take_drain_lock(&drain_path.join(LOCK), LOCK_RETRY).map_err(DrainError::into_text)?;
    let names = gate_win32::names_beneath(&folder).map_err(|error| cannot("list", &path, &error))?;
    for name in names.iter().filter_map(|name| name.to_str()).filter(|name| {
        Path::new(name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
    }) {
        let read = drain::read_text(&folder, name).map_err(|error| cannot("read", &path.join(name), &error))?;
        let own = read.is_some_and(|(text, _)| Claim::of(&text).is_ok_and(|claim| claim.session() == Some(session)));
        if own {
            drain::removed(&folder, name).map_err(|error| cannot("remove", &path.join(name), &error))?;
        }
    }
    Ok(())
}

/// A slot a hold holds: its lock, open and shared with no one, and its claim, both let go when it drops, a failure said
/// as `gate: slot release failed: {why}` on the box's stderr.
struct HeldSlot {
    lock: File,
    folder: File,
    n: usize,
}

impl Drop for HeldSlot {
    fn drop(&mut self) {
        // While the lock is held no taker judges the slot free, so the claim is removed without the drain lock; a claim
        // or lock left behind is dead once this process ends, and the next taker removes it.
        let name = claim_name(self.n);
        let failures = [
            drain::removed(&self.folder, &name).err().map(|error| (name, error)),
            gate_win32::delete_opened(&self.lock).err().map(|error| (lock_name(self.n), error)),
        ];
        for (name, error) in failures.into_iter().flatten() {
            unremoved_said(&name, &error);
        }
    }
}

/// What one look for a free slot found.
enum Looked {
    /// A slot, held from now on.
    Slot(HeldSlot),
    /// None: this many slots are held.
    Full(usize),
    /// None: this critical claim holds the whole builder.
    Behind(SessionClaim),
}

/// One look, under the drain lock, for a free slot of the `count` under the root `root` for the hold `hold`.
fn look(root: &HeldRoot<'_>, count: u32, hold: &HoldRequest, seams: &BoxSeams, console: &mut Console) -> Result<Looked, String> {
    let claim = Claim::Hold(HoldClaim {
        holder: hold.holder.clone(),
        ceiling: hold.ceiling,
        pid: std::process::id(),
        started: Timestamp::now().to_string(),
    });
    drain::under_drain_lock(root, seams, console, |session_live| {
        let (folder, security) = slots_folder(root.held, root.path)?;
        let path = root.path.join(SLOTS);
        let judge = Judge {
            folder: &folder,
            path: &path,
            session_live,
            now: now(seams),
        };
        let n = match decided(Asker::Hold, &judge.pool()?, Some(count)) {
            Decision::Free(n) | Decision::Kept(n) => n,
            Decision::Full { held, .. } => return Ok(Looked::Full(held)),
            Decision::Critical(claim) => return Ok(Looked::Behind(claim)),
            decision => return Err(format!("a hold cannot be judged {decision:?}")),
        };
        let (lock_file, name) = (lock_name(n), claim_name(n));
        let lock = drain::held_share_none(&folder, &lock_file, &security).map_err(|error| cannot("hold", &path.join(&lock_file), &error))?;
        let slot = HeldSlot { lock, folder, n };
        drain::write_text(&slot.folder, &name, &claim.text(), &security).map_err(|error| cannot("write", &path.join(&name), &error))?;
        Ok(Looked::Slot(slot))
    })
    .map_err(DrainError::into_text)
}

/// Answers `gate box hold`: takes one of the builder's own slots under its root and runs its command while it holds
/// it, then lets it go. The exit status: the command's own; [`USAGE_STATUS`] after [`NO_COUNT_LINE`] for a root with
/// no count file (after the line saying why, for one that cannot be read), or after the holder line for a holder
/// [`holder_refusal`] refuses; [`REFUSED_STATUS`] after the `full` tag and the full line when no slot came within its
/// wait ([`waited`]); [`CEILING_STATUS`] after the ceiling line when its ceiling ended the command;
/// [`NOT_STARTED_STATUS`] after the line saying why the command could not start; [`FAILED_STATUS`] after
/// `gate: hold failed: {why}`.
pub(super) fn hold(request: &BoxRequest, console: &mut Console) -> u32 {
    let (Some(root), Some(hold)) = (request.root.as_deref(), request.hold.as_ref()) else {
        // The parse gives `hold` its root and its words always; a request without them is the box's usage error.
        stamping::err(console, &gate_args::Problem::BoxUsage.to_string());
        return u32::from(USAGE_STATUS);
    };
    let seams = &request.seams;
    let (held, count) = match counted(root, console) {
        Ok(counted) => counted,
        Err(status) => return status,
    };
    if let Some(why) = holder_refusal(&hold.holder) {
        stamping::err(console, &holder_line(&hold.holder, &why));
        return u32::from(USAGE_STATUS);
    }
    if let Err(why) = gate_win32::check_work_root(root, seams.root_walk_stop.as_deref()) {
        return failed(&why.to_string(), console);
    }
    let held_root = HeldRoot { held: &held, path: root };
    match waited(&held_root, count, hold, seams, console) {
        Ok(slot) => {
            let status = held_run(&hold.command, hold.ceiling, console);
            drop(slot);
            status
        }
        Err(status) => status,
    }
}

/// A slot of the `count` under the root `root` for the hold `hold`, looked for until its wait ends, each look
/// [`HOLD_POLL`] apart (`--test-box-hold-poll-ms`) and the waiting line said every [`HOLD_LINE_POLLS`] looks, naming the
/// measuring run a critical claim holds the builder for. Else the status to exit with, its lines said: the `full` tag,
/// then the full line or the critical claim's ([`critical_line`]), and [`REFUSED_STATUS`] when none came, or
/// `gate: hold failed: {why}` and [`FAILED_STATUS`].
fn waited(root: &HeldRoot<'_>, count: u32, hold: &HoldRequest, seams: &BoxSeams, console: &mut Console) -> Result<HeldSlot, u32> {
    let Some(until) = Instant::now().checked_add(Duration::from_secs(hold.wait)) else {
        return Err(failed(&format!("its wait of {} s cannot be timed", hold.wait), console));
    };
    let mut looks: u64 = 0;
    loop {
        let (waiting, refused) = match look(root, count, hold, seams, console) {
            Ok(Looked::Slot(slot)) => return Ok(slot),
            Ok(Looked::Full(held)) => (waiting_line(held, count), full_line(held, count)),
            Ok(Looked::Behind(claim)) => (hold_behind_line(&claim), critical_line(&claim)),
            Err(why) => return Err(failed(&why, console)),
        };
        if Instant::now() >= until {
            stamping::protocol(console, &refused_line(HOLD_NONCE, Refusal::Full));
            stamping::protocol(console, &refused);
            return Err(REFUSED_STATUS);
        }
        if looks.is_multiple_of(HOLD_LINE_POLLS) {
            stamping::err(console, &waiting);
        }
        looks = looks.saturating_add(1);
        thread::sleep(hold_poll(seams));
    }
}

/// How long a hold waits between its looks: [`HOLD_POLL`], or `--test-box-hold-poll-ms`.
pub(super) fn hold_poll(seams: &BoxSeams) -> Duration {
    seams.hold_poll_ms.map_or(HOLD_POLL, Duration::from_millis)
}

/// The root `root`, held ([`drain::held_root_at`]), and its slot count; else the status to exit with, its lines said:
/// [`NO_COUNT_LINE`] and [`USAGE_STATUS`] for a root that is not there or has no count file that reads, after the line
/// saying why for one that does not read; `gate: hold failed: {why}` and [`FAILED_STATUS`] for a root that cannot be
/// held.
fn counted(root: &Path, console: &mut Console) -> Result<(File, u32), u32> {
    let no_count = |console: &mut Console| {
        stamping::err(console, NO_COUNT_LINE);
        u32::from(USAGE_STATUS)
    };
    let held = match drain::held_root_at(root) {
        Ok(Some(held)) => held,
        Ok(None) => return Err(no_count(console)),
        Err(why) => return Err(failed(&why, console)),
    };
    match count_at(&held, root) {
        Ok(Some(count)) => Ok((held, count)),
        Ok(None) => Err(no_count(console)),
        Err(why) => {
            stamping::err(console, &unread_count_line(&why));
            Err(no_count(console))
        }
    }
}

/// Says `gate: hold failed: {why}`; [`FAILED_STATUS`].
fn failed(why: &str, console: &mut Console) -> u32 {
    stamping::err(console, &format!("gate: hold failed: {why}"));
    u32::from(FAILED_STATUS)
}

/// Runs `command` in a job of its own that ends every process in it once closed, its stdout and stderr passed on to
/// the hold's own, and ends the job at `ceiling` seconds; the command's status, or [`CEILING_STATUS`] after the ceiling
/// line, or [`NOT_STARTED_STATUS`] after the line saying why it could not start.
fn held_run(command: &[OsString], ceiling: u64, console: &mut Console) -> u32 {
    let shown = command.first().map_or_default(|word| word.to_string_lossy().into_owned());
    let (job, running, stdout, stderr) = match launched(command) {
        Ok(launched) => launched,
        Err(why) => {
            stamping::err(console, &format!("gate: hold could not start {}: {}", escaped(&shown), escaped(&why)));
            return NOT_STARTED_STATUS;
        }
    };
    let (ended, passed) = thread::scope(|scope| {
        let out = scope.spawn(move || passed_on(stdout, io::stdout()));
        let err = scope.spawn(move || passed_on(stderr, io::stderr()));
        let ended = ended_by(&running, &job, ceiling);
        // Closing the job's one handle ends every process left in it, so no pipe stays open past here.
        drop(job);
        let passed: Vec<io::Result<()>> = [out.join(), err.join()]
            .into_iter()
            .map(|joined| joined.unwrap_or_else(|_| Err(io::Error::other("its reader panicked"))))
            .collect();
        (ended, passed)
    });
    for error in passed.into_iter().filter_map(Result::err) {
        stamping::err(console, &format!("gate: hold could not pass on its command's output: {error}"));
    }
    match ended {
        Ended::Status(code) => code,
        Ended::Ceiling(ended) => {
            if let Err(error) = ended {
                stamping::err(console, &format!("gate: hold could not end its command's job: {error}"));
            }
            stamping::err(console, &ceiling_line(ceiling));
            CEILING_STATUS
        }
        Ended::Unwaited(error) => failed(&format!("cannot wait for its command: {error}"), console),
    }
}

/// How a hold's command ended.
enum Ended {
    /// With its own status.
    Status(u32),
    /// At the ceiling, its job ended, or why it could not be.
    Ceiling(io::Result<()>),
    /// The wait for it failed.
    Unwaited(io::Error),
}

/// Waits for `running` up to `ceiling` seconds; at the ceiling, ends `job` with [`CEILING_STATUS`].
fn ended_by(running: &Running, job: &Job, ceiling: u64) -> Ended {
    match running.wait(Duration::from_secs(ceiling)) {
        Ok(Some(code)) => Ended::Status(code),
        Ok(None) => Ended::Ceiling(job.terminate(CEILING_STATUS)),
        Err(error) => Ended::Unwaited(error),
    }
}

/// `command` started in a new kill-on-close job, its program found along the hold's `PATH` from its working folder,
/// with the hold's environment, its stdin `NUL` and its stdout and stderr pipes: the job, the command, and the read
/// ends of its stdout and stderr. Else why not.
fn launched(command: &[OsString]) -> Result<(Job, Running, File, File), String> {
    let (first, rest) = command.split_first().ok_or("the hold has no command")?;
    let word = first.to_str().ok_or("its program's name is not Unicode")?;
    let variables = Variables::from_process();
    let directory = std::env::current_dir().map_err(|error| format!("cannot read the working folder: {error}"))?;
    let program = find_program(word, &variables, &directory)?;
    let (application, command_line) = match written(&program, rest, &variables) {
        Written::Line(application, command_line) => (application, command_line),
        Written::Refused(line) | Written::NoShell(line) => return Err(line),
    };
    let environment = variables.block().map_err(|error| format!("cannot build its environment: {error}"))?;
    let launch = Launch {
        application,
        command_line,
        directory,
        environment,
        output: LaunchOutput::Pipes,
        priority: None,
    };
    let job = Job::anonymous_kill_on_close().map_err(|error| format!("cannot create its job: {error}"))?;
    let mut suspended = launch.start_suspended().map_err(|error| error.to_string())?;
    let (stdout, stderr) = suspended.take_output().ok_or("its output pipes were not made")?;
    let running = suspended.assign_and_resume(&job).map_err(|error| error.to_string())?;
    Ok((job, running, stdout, stderr))
}

/// Copies `from` to `to` until its end, each read written and flushed as it comes, so the hold's own lines between
/// interleave with it; a pipe whose writers all closed is its end.
fn passed_on(mut from: File, mut to: impl Write) -> io::Result<()> {
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => return Ok(()),
            Err(error) => return Err(error),
        };
        to.write_all(&buffer[..read])?;
        to.flush()?;
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make or read its slots must fail loudly")]
mod tests {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::path::{Path, PathBuf};

    use base64::Engine as _;
    use gate_args::BoxSeams;
    use gate_wire::PathForm;
    use serde_json::json;

    use super::{HeldRoot, Session, critical_claim_text, critical_stands, taken};
    use crate::answer::FAILED_STATUS;
    use crate::boxside::drain::admit;
    use crate::boxside::preflight;
    use crate::boxside::run::REFUSED_STATUS;
    use crate::console::Console;

    const NONCE: &str = "0123456789abcdef0123456789abcdef";
    const VERSION: &str = "gate: remote version x";

    /// A scratch root `gate-slots-{name}-{pid}` under the temp folder, made empty and held as the preflight holds one,
    /// its `drain\` readied and a count file of two slots: the root and its held folder.
    fn counted_root(name: &str) -> (PathBuf, fs::File) {
        let root = crate::test_support::temp_dir().join(format!("gate-slots-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).expect("an earlier scratch root can be removed");
        }
        fs::create_dir_all(&root).expect("the scratch root can be made");
        let held = preflight::held_folder_at(&root)
            .expect("the scratch root can be opened")
            .expect("the scratch root is a folder");
        let held_root = HeldRoot { held: &held, path: &root };
        let mut console = Console::new();
        drop(admit(&held_root, Some(&session()), true, &BoxSeams::default(), &mut console).expect("the drain can be readied"));
        let count = root.join(gate_wire::slots::COUNT_FILE);
        fs::write(&count, json!({ "v": 1, "slots": 2 }).to_string()).expect("the count file can be written");
        (root, held)
    }

    /// The session every case takes a slot for.
    fn session() -> Session<'static> {
        Session {
            id: "s1",
            pc: "pc1",
            repo: "repo1",
            command: "",
            job: "",
        }
    }

    /// A payload naming the session `s1`, with a nonce.
    fn payload() -> gate_wire::Payload {
        let word = base64::engine::general_purpose::STANDARD.encode(json!({ "Nonce": NONCE, "Session": "s1" }).to_string());
        gate_wire::Payload::decode(&word, PathForm::Windows).expect("the payload decodes")
    }

    /// The seams a case uses so a drain lock held past its retry gives up in milliseconds.
    fn quick_retry() -> BoxSeams {
        BoxSeams {
            drain_lock_ms: Some(50),
            ..BoxSeams::default()
        }
    }

    /// The drain lock of `root`, held open and shared with no one, as a box process frozen in a file operation under
    /// the lock holds it.
    fn frozen_lock(root: &Path) -> fs::File {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(root.join("drain").join("lock"))
            .expect("the drain lock can be held")
    }

    /// The line a busy refusal says for the lock at `lock`.
    fn busy_line(lock: &Path) -> String {
        gate_wire::drain::builder_busy_line(&format!(
            "the drain lock {} is held by another process",
            gate_wire::escaped(&lock.to_string_lossy())
        ))
    }

    #[test]
    fn a_slot_take_that_finds_the_drain_lock_held_is_refused_busy() {
        let (root, held) = counted_root("lock-held");
        let held_root = HeldRoot { held: &held, path: &root };
        let mut console = Console::new();
        let lock = root.join("drain").join("lock");
        let _frozen = frozen_lock(&root);

        let said = taken(&held_root, Some(&session()), &payload(), VERSION, &quick_retry(), &mut console);
        let notes = console.take_notes();

        assert_eq!(
            said.err(),
            Some(REFUSED_STATUS),
            "a slot take whose drain lock stays held is busy, not failed"
        );
        assert_eq!(
            notes,
            [gate_wire::refused_line(NONCE, gate_wire::Refusal::Busy), busy_line(&lock)],
            "the busy tag and line are said on stderr"
        );
    }

    #[test]
    fn a_slot_take_whose_pool_cannot_be_written_still_fails() {
        let (root, held) = counted_root("pool-file");
        let held_root = HeldRoot { held: &held, path: &root };
        let mut console = Console::new();
        fs::write(root.join("slots"), "not a folder").expect("a file can stand where the slots folder belongs");

        let said = taken(&held_root, Some(&session()), &payload(), VERSION, &quick_retry(), &mut console);
        let notes = console.take_notes();

        assert_eq!(
            said.err(),
            Some(u32::from(FAILED_STATUS)),
            "a slot pool that cannot be read is no busy builder"
        );
        assert!(
            notes.iter().any(|line| line.starts_with("gate: slots failed: ")),
            "the slot pool's failure is said: {notes:?}"
        );
    }

    /// The critical claim of `root`, written and held open shared with no one, as a rewrite of it holds it.
    fn unread_claim(root: &Path) -> fs::File {
        let claim = root.join("slots").join("64.json");
        fs::create_dir_all(root.join("slots")).expect("the slots folder can be made");
        fs::write(&claim, "a claim").expect("the claim can be written");
        fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(claim)
            .expect("the claim can be held")
    }

    #[test]
    fn a_critical_claim_that_cannot_be_read_is_an_error() {
        let (root, held) = counted_root("claim-unread");
        let _rewriting = unread_claim(&root);

        let stands = critical_stands(&root, &BoxSeams::default());
        drop(held);

        assert!(
            stands
                .as_ref()
                .is_err_and(|why| why.starts_with("cannot read ") && why.contains("64.json")),
            "a claim that cannot be read is not no claim: {stands:?}"
        );
    }

    #[test]
    fn a_critical_claim_let_go_between_reads_is_read() {
        let (root, held) = counted_root("claim-let-go");
        let mut rewriting = Some(unread_claim(&root));

        let read = critical_claim_text(&held, &root.join("slots"), || drop(rewriting.take()));

        assert_eq!(read, Ok(Some("a claim".to_owned())));
    }
}
