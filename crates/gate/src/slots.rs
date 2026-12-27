//! A gate's slot: the gate's own identity, the pool its kind takes from, whether the gates the state root's tickets
//! and claims name still run, the take with its claim and its takeover from a gate that died holding the slot, and
//! the waking of the waiters.

use std::collections::HashSet;
use std::fmt::Display;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use gate_args::{RunRequest, Slot};
use gate_router::Builder;
use gate_state::v1::{self, Claim, ClaimKind, Counts, FormatError, PoolSetting, Ticket, TicketKind};
use gate_state::{JournalIdentity, KernelObject, PoolId, RemoteTag, SlotKind};
use gate_win32::{NamedEvent, OwnedMutexGuard, mutex_exists};
use jiff::Timestamp;
use serde_json::{Map, Value};

use crate::acquire;
use crate::console::{Console, Say};
use crate::resolve::ResolvedRoot;

/// The pool of slots a gate takes from: this machine's pool of one kind, or a builder's remote pool.
#[derive(Clone, Copy)]
pub(crate) enum Pool {
    Local(SlotKind),
    /// A builder's remote pool, whose waiters' tickets are heavy and marked remote.
    Remote(BuilderPool),
}

/// A builder's remote pool: its size and its id, which a `builders` or `hosts` entry's pool has and `host`'s lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BuilderPool {
    pub slots: u32,
    pub id: Option<PoolId>,
}

impl BuilderPool {
    /// The remote pool of `builder`: its slots, and its id for a `builders` or `hosts` entry ([`Builder::id`]); `host`'s
    /// pool has none.
    pub(crate) fn of(builder: &Builder) -> BuilderPool {
        let id = builder.id.as_deref().map(|text| {
            PoolId::parse(text).unwrap_or_else(|| unreachable!("remote.json's reader gives a builder's id as 8 lower-case hex digits, not {text:?}"))
        });
        BuilderPool { slots: builder.slots, id }
    }
}

/// What a gate of a slot kind takes here: a slot of a pool, the whole machine, or nothing.
#[derive(Clone, Copy)]
pub(crate) enum Takes {
    /// A slot of this machine's pool of the gate's kind.
    Pool(Pool),
    /// The machine, as a critical gate takes it ([`crate::machine`]).
    Machine,
    /// Nothing: a no-slot gate takes no slot and waits for none.
    Nothing,
}

impl Takes {
    /// What a gate of `slot` takes.
    pub(crate) fn of(slot: Slot) -> Takes {
        match slot {
            Slot::Heavy => Takes::Pool(Pool::Local(SlotKind::Heavy)),
            Slot::Light => Takes::Pool(Pool::Local(SlotKind::Light)),
            Slot::Critical => Takes::Machine,
            Slot::None => Takes::Nothing,
        }
    }
}

impl Pool {
    /// The kernel object of the pool's slot `index`.
    pub(crate) fn object(self, index: u32) -> KernelObject {
        match self {
            Pool::Local(SlotKind::Heavy) => KernelObject::HeavySlot(index),
            Pool::Local(SlotKind::Light) => KernelObject::LightSlot(index),
            Pool::Remote(BuilderPool { id: None, .. }) => KernelObject::RemoteSlot(index),
            Pool::Remote(BuilderPool { id: Some(pool), .. }) => KernelObject::PooledRemoteSlot { pool, index },
        }
    }

    /// The id of a builder's own remote pool; `None` for `host`'s pool and for a local one.
    pub(crate) fn remote_id(self) -> Option<PoolId> {
        match self {
            Pool::Remote(builder) => builder.id,
            Pool::Local(_) => None,
        }
    }

    /// The kind the tickets of the pool's waiters carry.
    pub(crate) fn ticket_kind(self) -> TicketKind {
        match self {
            Pool::Local(SlotKind::Heavy) | Pool::Remote(_) => TicketKind::Heavy,
            Pool::Local(SlotKind::Light) => TicketKind::Light,
        }
    }

    /// Whether the pool is the remote one.
    pub(crate) fn is_remote(self) -> bool {
        matches!(self, Pool::Remote(_))
    }

    /// The kind of the claim a gate holding a slot of the pool writes.
    pub(crate) fn claim_kind(self) -> ClaimKind {
        match self {
            Pool::Local(SlotKind::Heavy) => ClaimKind::Heavy,
            Pool::Local(SlotKind::Light) => ClaimKind::Light,
            Pool::Remote(_) => ClaimKind::Remote,
        }
    }

    /// The pool's kind as the wait lines name it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Pool::Local(kind) => kind.as_str(),
            Pool::Remote(_) => "remote",
        }
    }

    /// The threads one gate of the pool is taken to keep busy here; read of a local pool, where a light command is
    /// measured against them.
    pub(crate) fn threads(self) -> usize {
        match self {
            Pool::Local(kind) => kind.threads(),
            Pool::Remote(_) => unreachable!("nothing reads the threads of the remote pool"),
        }
    }
}

/// The setting of the local pool of `kind` in `counts`.
pub(crate) fn setting(kind: SlotKind, counts: &Counts) -> &PoolSetting {
    match kind {
        SlotKind::Heavy => &counts.heavy,
        SlotKind::Light => &counts.light,
    }
}

/// This gate as its journal lines, its ticket, its claim and its wake event name it, read once a run.
pub(crate) struct ThisGate {
    pub pid: u32,
    /// The gate's start, read the second way when the first fails, so it is always the gate's real start.
    pub start: Timestamp,
    /// `start` in Unix epoch milliseconds.
    pub start_ms: u64,
    kind: &'static str,
    cwd: Result<String, String>,
    /// The command's words as given, each quoted for the C runtime and joined by spaces ([`gate_args::command_text`]).
    command: String,
    /// Whether the gate runs a commit run ([`crate::commit::is_commit_run`]), which its slot's journal lines say.
    commit: bool,
}

impl ThisGate {
    /// This gate, running `request`, or the line to say when its own start cannot be read either way.
    pub(crate) fn read(request: &RunRequest) -> Result<ThisGate, String> {
        let command = gate_args::command_text(&request.command);
        let start = read_start(request).map_err(|error| format!("gate: cannot read this gate's own start: {error}; not running {command}"))?;
        let cwd = std::env::current_dir()
            .map(|cwd| cwd.to_string_lossy().into_owned())
            .map_err(|error| format!("cannot read the working directory: {error}"));
        Ok(ThisGate {
            pid: std::process::id(),
            start,
            start_ms: epoch_ms(start),
            kind: request.slot.as_str(),
            cwd,
            command,
            commit: crate::commit::is_commit_run(request),
        })
    }

    /// This gate once it runs `request` in place of the request it was read for: the same process, with `request`'s
    /// slot kind and command.
    pub(crate) fn running(&self, request: &RunRequest) -> ThisGate {
        ThisGate {
            pid: self.pid,
            start: self.start,
            start_ms: self.start_ms,
            kind: request.slot.as_str(),
            cwd: self.cwd.clone(),
            command: gate_args::command_text(&request.command),
            commit: crate::commit::is_commit_run(request),
        }
    }

    /// Whether the gate runs a commit run ([`crate::commit::is_commit_run`]).
    pub(crate) fn commit(&self) -> bool {
        self.commit
    }

    /// What every journal line of this gate carries, or why the journal cannot be written.
    pub(crate) fn journal_identity(&self) -> Result<JournalIdentity, String> {
        Ok(JournalIdentity {
            pid: self.pid,
            process_start: self.start,
            kind: self.kind.to_owned(),
            cwd: self.cwd.clone()?,
            command: self.command.clone(),
            commit: self.commit,
        })
    }
}

/// This gate's own start: [`gate_win32::process_start`] first, then [`gate_win32::process_start_of`] of this process,
/// the source the sweepers read, so a gate that reads its start this way is judged live by construction. The
/// `--test-own-start-fails` seam makes both reads fail.
fn read_start(request: &RunRequest) -> io::Result<Timestamp> {
    own_start(request.test_seams.own_start_fails)
}

/// This gate's own start, read as [`read_start`] reads it, with the `--test-own-start-fails` seam `seam`: what a part
/// of the gate that holds no request, only the seam, reads.
pub(crate) fn own_start(seam: bool) -> io::Result<Timestamp> {
    read_start_with(seam, gate_win32::process_start, gate_win32::process_start_of, std::process::id())
}

/// [`read_start`] over the reads `first` and `second`, with the `--test-own-start-fails` seam `seam`: a failed second
/// read's error is the one the caller sees, and `Ok(None)`, a pid no process runs as, is no start either, said with the
/// first read's error.
fn read_start_with(
    seam: bool,
    first: impl FnOnce() -> io::Result<Timestamp>,
    second: impl FnOnce(u32) -> io::Result<Option<Timestamp>>,
    pid: u32,
) -> io::Result<Timestamp> {
    if seam {
        return Err(seam_unreadable());
    }
    match first() {
        Ok(start) => Ok(start),
        Err(first) => match second(pid) {
            Ok(Some(start)) => Ok(start),
            Ok(None) => Err(io::Error::other(format!("{first}; then the process has no start"))),
            Err(second) => Err(second),
        },
    }
}

/// The error the `--test-own-start-fails` seam makes both reads of this gate's start fail with.
fn seam_unreadable() -> io::Error {
    io::Error::other("--test-own-start-fails makes the start unreadable (test seam only)")
}

/// `time` in whole Unix epoch milliseconds. A gate's times are all after the epoch, where truncation is the floor.
pub(crate) fn epoch_ms(time: Timestamp) -> u64 {
    time.as_millisecond().unsigned_abs()
}

/// A slot this gate holds: its mutex, released when this is dropped, its index and where its claim goes.
pub(crate) struct Held {
    guard: OwnedMutexGuard,
    index: u32,
    claim: Option<PathBuf>,
}

impl Held {
    /// The slot's full mutex name.
    pub(crate) fn name(&self) -> &str {
        self.guard.name()
    }

    /// The slot's index in its pool.
    pub(crate) fn index(&self) -> u32 {
        self.index
    }
}

/// A slot just taken, whether a gate that died holding it had left it held, and the beside mutex a local light gate
/// took it under, which it lets go once its claim is written ([`try_beside`]).
pub(crate) struct Taken {
    pub held: Held,
    pub abandoned: bool,
    pub beside: Option<OwnedMutexGuard>,
}

/// Whether a gate a ticket, a claim or a slot marker names still runs, as its pid's start tells.
#[derive(Debug)]
pub(crate) enum Liveness {
    /// A process of the pid runs, started when the gate did.
    Live,
    /// No process of the pid runs since the gate's start, or the pid is another user's process.
    Gone,
    /// The pid's start cannot be read, for this reason.
    Unknown(io::Error),
}

/// The liveness of the gate `pid` started at `start_ms` in Unix epoch milliseconds, its pid's start read on this machine.
pub(crate) fn gate_liveness(pid: u32, start_ms: u64) -> Liveness {
    liveness(pid, start_ms, gate_win32::process_start_of)
}

/// The liveness of the gate `pid` started at `start_ms`, its pid's start read through `start_of`, which gives `None` for
/// a pid no process runs as.
fn liveness(pid: u32, start_ms: u64, start_of: impl FnOnce(u32) -> io::Result<Option<Timestamp>>) -> Liveness {
    match start_of(pid) {
        Ok(Some(start)) if epoch_ms(start) == start_ms => Liveness::Live,
        Ok(_) => Liveness::Gone,
        // A gate of this user, elevated or not, opens with limited query rights. A pid that does not is another
        // user's process, such as a service that reused a dead gate's pid, so the gate it names is gone.
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Liveness::Gone,
        Err(error) => Liveness::Unknown(error),
    }
}

/// What this gate reads of the other gates under its state root: their tickets and claims, judged live or dead, with
/// each problem in reading them said once a wait for each name or path.
pub(crate) struct Survey {
    /// This gate's own pid and start, which it never judges.
    own: (u32, u64),
    /// The problem lines said already, each by what it says and of which name or path.
    said: HashSet<String>,
    /// Whether the last read of the tickets found one it could not read, or could not list the folder.
    unreadable_ticket: bool,
}

impl Survey {
    pub(crate) fn new(gate: &ThisGate) -> Survey {
        Survey {
            own: (gate.pid, gate.start_ms),
            said: HashSet::new(),
            unreadable_ticket: false,
        }
    }

    /// Whether the last read of the tickets ([`Survey::live_tickets`]) found one it could not read, or could not list
    /// the tickets folder, so a critical request's ticket may be among those it missed.
    pub(crate) fn unreadable_ticket(&self) -> bool {
        self.unreadable_ticket
    }

    /// Says `gate: <what> <subject>: <detail>`, unless this wait said `what` of `subject` already.
    pub(crate) fn say_once(&mut self, what: &str, subject: &str, detail: impl Display, console: &mut impl Say) {
        if self.said.insert(format!("{what} {subject}")) {
            console.say(&format!("gate: {what} {subject}: {detail}"));
        }
    }

    /// Whether the gate `pid` started at `start_ms`, named by the file at `path`, still runs. This gate's own ticket
    /// counts as live unjudged. A gate that cannot be checked counts as live, said once for `path`: a gate never
    /// deletes what it cannot judge.
    fn is_live(&mut self, path: &Path, pid: u32, start_ms: u64, console: &mut impl Say) -> bool {
        if (pid, start_ms) == self.own {
            return true;
        }
        match gate_liveness(pid, start_ms) {
            Liveness::Live => true,
            Liveness::Gone => false,
            Liveness::Unknown(error) => {
                self.say_once("cannot check the gate of", &path.display().to_string(), error, console);
                true
            }
        }
    }

    /// The live tickets under `root`, and whether a dead one was deleted on the way. An unreadable ticket is said once
    /// and left in place. A tickets folder that cannot be read holds none, said once. The dead gates' covered markers
    /// are deleted first ([`Survey::sweep_covered`]).
    pub(crate) fn live_tickets(&mut self, root: &Path, console: &mut impl Say) -> (Vec<Ticket>, bool) {
        self.sweep_covered(root, console);
        let dir = v1::tickets_dir(root);
        let listed = match listed_tickets(root, self.own) {
            Ok(listed) => listed,
            Err(error) => {
                self.unreadable_ticket = true;
                self.say_once("cannot read the tickets in", &dir.display().to_string(), error, console);
                return (Vec::new(), false);
            }
        };
        self.unreadable_ticket = listed.iter().any(|entry| matches!(entry, Listed::Unreadable(..)));
        let mut live = Vec::new();
        let mut deleted = false;
        for entry in listed {
            match entry {
                Listed::Live(ticket) => live.push(ticket),
                Listed::Unknown(ticket, path, error) => {
                    self.say_once("cannot check the gate of", &path.display().to_string(), error, console);
                    live.push(ticket);
                }
                Listed::Unreadable(path, reason) => {
                    self.say_once("ignored the ticket", &path.display().to_string(), reason, console);
                }
                Listed::Dead(path) => match delete_dead(&path) {
                    Ok(Swept::Deleted) => deleted = true,
                    Ok(Swept::Refused) => {}
                    Err(error) => self.say_once("cannot delete the dead gate's ticket", &path.display().to_string(), error, console),
                },
            }
        }
        (live, deleted)
    }

    /// Deletes the covered markers under `root` whose gates are gone, judged as tickets are ([`Survey::is_live`]). A
    /// marker that cannot be read is left in place unsaid, as the reader skips it; a covered folder that cannot be listed
    /// or a marker that cannot be deleted is said once.
    fn sweep_covered(&mut self, root: &Path, console: &mut impl Say) {
        let dir = v1::covered_dir(root);
        let markers = match v1::read_covered(&dir) {
            Ok(markers) => markers,
            Err(error) => {
                self.say_once("cannot read the covered markers in", &dir.display().to_string(), error, console);
                return;
            }
        };
        for (path, marker) in markers {
            if !self.is_live(&path, marker.pid, marker.process_start, console)
                && let Err(error) = delete_dead(&path)
            {
                self.say_once(
                    "cannot delete the dead gate's covered marker",
                    &path.display().to_string(),
                    error,
                    console,
                );
            }
        }
    }

    /// The live tickets under `root` of the other gates, this gate's own left out, and whether a dead one was deleted
    /// on the way, as [`Survey::live_tickets`] reads them.
    pub(crate) fn others(&mut self, root: &Path, console: &mut impl Say) -> (Vec<Ticket>, bool) {
        let (live, deleted) = self.live_tickets(root, console);
        (others(live, self.own), deleted)
    }

    /// The claims folder under `root` as one listing reads it ([`ClaimsFolder`]): the other gates' live claims, only
    /// the files a claim is named as ([`is_claim_file`]), this gate's own claims and a claim that cannot be read left
    /// out, and the live lend markers, judged by their names alone, a dead gate's deleted ([`Survey::judge_lend_marker`]).
    /// An entry of the folder that cannot be read is said once and noted, and a claim that cannot be read is noted.
    /// Else why the claims folder cannot be listed;
    /// a missing one holds none.
    pub(crate) fn claims_folder(&mut self, root: &Path, console: &mut impl Say) -> io::Result<ClaimsFolder> {
        let dir = v1::slots_dir(root);
        let mut folder = ClaimsFolder::default();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(folder),
            Err(error) => return Err(error),
        };
        for entry in entries {
            let Some(entry) = self.file_entry(entry, &dir, &mut folder, console) else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_lend_marker(&name) {
                self.judge_lend_marker(entry.path(), &name, &mut folder.lent, console);
            } else if is_claim_file(&name)
                && let Some(claim) = self.live_other_claim(&entry.path(), &mut folder, console)
            {
                folder.claims.push((name, claim));
            }
        }
        folder.claims.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(folder)
    }

    /// The listed `entry` of the claims folder `dir` when it is a file; `None` for one that is not, and for one that
    /// cannot be read, said once and noted in `folder`.
    fn file_entry(&mut self, entry: io::Result<fs::DirEntry>, dir: &Path, folder: &mut ClaimsFolder, console: &mut impl Say) -> Option<fs::DirEntry> {
        match entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) {
            Ok((entry, kind)) if kind.is_file() => Some(entry),
            Ok(_) => None,
            Err(error) => {
                self.say_once("cannot read the claims in", &dir.display().to_string(), error, console);
                folder.entry_failed = true;
                None
            }
        }
    }

    /// The claim at `path` when it can be read and names another gate that still runs; else `None`, one that cannot be
    /// read noted in `folder` unsaid. A claim that is gone is not noted, as its slot was let go: one missing since the
    /// folder was listed, or one refused as access denied because its delete is pending ([`gate_win32::delete_pending`]).
    fn live_other_claim(&mut self, path: &Path, folder: &mut ClaimsFolder, console: &mut impl Say) -> Option<Claim> {
        let claim = match v1::read_claim(path) {
            Ok(claim) => claim,
            Err(FormatError::Io(error)) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(FormatError::Io(error))
                if error.kind() == io::ErrorKind::PermissionDenied && matches!(gate_win32::delete_pending(path), Ok(true)) =>
            {
                return None;
            }
            Err(_) => {
                folder.claim_unread = true;
                return None;
            }
        };
        let start_ms = epoch_ms(claim.process_start);
        ((claim.pid, start_ms) != self.own && self.is_live(path, claim.pid, start_ms, console)).then_some(claim)
    }

    /// Keeps the lend marker at `path`, named `name`, in `lent` when the gate its name names still runs, whatever its
    /// content, and deletes it when that gate is gone, saying once a delete that fails. A name that names no gate is
    /// said once and passed over.
    fn judge_lend_marker(&mut self, path: PathBuf, name: &str, lent: &mut Vec<PathBuf>, console: &mut impl Say) {
        let shown = path.display().to_string();
        let Some((pid, start_ms)) = lend_marker_gate(name) else {
            self.say_once("ignored the lend marker", &shown, "its name names no gate", console);
            return;
        };
        if self.is_live(&path, pid, start_ms, console) {
            lent.push(path);
        } else if let Err(error) = delete_dead(&path) {
            self.say_once("cannot delete the dead gate's lend marker", &shown, error, console);
        }
    }

    /// The live claims under `root` of the other gates, each with its file name, sorted by it, as
    /// [`Survey::claims_folder`] reads them; else why the claims folder cannot be listed.
    pub(crate) fn other_claims(&mut self, root: &Path, console: &mut impl Say) -> io::Result<Vec<(String, Claim)>> {
        self.claims_folder(root, console).map(|folder| folder.claims)
    }

    /// The other gates' live claims under `root`, as [`Survey::other_claims`] reads them; else why the claims folder
    /// cannot be listed, said once.
    pub(crate) fn live_claims(&mut self, root: &Path, console: &mut Console) -> io::Result<Vec<Claim>> {
        self.said_claims_folder(root, console)
            .map(|folder| folder.claims.into_iter().map(|(_, claim)| claim).collect())
    }

    /// The claims folder under `root`, as [`Survey::claims_folder`] reads it; else why it cannot be listed, said once.
    pub(crate) fn said_claims_folder(&mut self, root: &Path, console: &mut Console) -> io::Result<ClaimsFolder> {
        self.claims_folder(root, console)
            .inspect_err(|error| self.say_once("cannot read the claims in", &v1::slots_dir(root).display().to_string(), error, console))
    }

    /// What the durations store expects of the run of each other gate's live light claim under `root`, as
    /// [`Survey::live_claims`] reads them, `None` for a run without history; else why the claims folder cannot be listed,
    /// said once.
    pub(crate) fn light_claims(&mut self, root: &Path, console: &mut Console) -> io::Result<Vec<Option<Map<String, Value>>>> {
        Ok(self
            .live_claims(root, console)?
            .into_iter()
            .filter(|claim| claim.kind == ClaimKind::Light)
            .map(|claim| claim.expected)
            .collect())
    }

    /// How many live gates under `root` run lent their light parent's slot, by their lend markers ([`LendMarker`]),
    /// judged by their names as [`Survey::claims_folder`] judges them. Else why the claims folder cannot be listed, or
    /// that an entry of it cannot be read, either said once.
    pub(crate) fn lent_children(&mut self, root: &Path, console: &mut Console) -> io::Result<usize> {
        let folder = self.said_claims_folder(root, console)?;
        if folder.entry_failed {
            return Err(io::Error::other("an entry of the claims folder cannot be read"));
        }
        Ok(folder.lent.len())
    }

    /// The pid and start, in epoch milliseconds, of every gate a live claim under `root` names: the gates that hold a
    /// slot. Only the files a claim is named as are read ([`is_claim_file`]), so a lend marker names none; nor does an
    /// unreadable claim. A claims folder that cannot be read holds none, said once.
    pub(crate) fn holders(&mut self, root: &Path, console: &mut Console) -> HashSet<(u32, u64)> {
        let dir = v1::slots_dir(root);
        let mut holders = HashSet::new();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return holders,
            Err(error) => {
                self.say_once("cannot read the claims in", &dir.display().to_string(), error, console);
                return holders;
            }
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(error) => {
                    self.say_once("cannot read the claims in", &dir.display().to_string(), error, console);
                    continue;
                }
            };
            if !path.file_name().is_some_and(|name| is_claim_file(&name.to_string_lossy())) {
                continue;
            }
            let Ok(claim) = v1::read_claim(&path) else { continue };
            let start_ms = epoch_ms(claim.process_start);
            if self.is_live(&path, claim.pid, start_ms, console) {
                holders.insert((claim.pid, start_ms));
            }
        }
        holders
    }

    /// Whether the claim at `path` names a gate that is no longer alive.
    fn left_by_a_dead_gate(&mut self, path: &Path, console: &mut Console) -> bool {
        // An unreadable or missing claim is no takeover; the gate overwrites it with its own claim.
        let Ok(claim) = v1::read_claim(path) else {
            return false;
        };
        !self.is_live(path, claim.pid, epoch_ms(claim.process_start), console)
    }
}

/// Tries the pool's slots `indices` in order and takes the first free one. The take is a takeover when the mutex
/// comes back abandoned, or when the slot's claim names a gate no longer alive. A slot that cannot be tried is said
/// once and passed over.
pub(crate) fn try_pool(root: &ResolvedRoot, pool: Pool, indices: Range<u32>, survey: &mut Survey, console: &mut Console) -> Option<Taken> {
    indices
        .into_iter()
        .find_map(|index| try_object(root, pool.object(index), index, survey, console))
}

/// Whether a critical request is pending among the other gates' live tickets `others`: a critical ticket of theirs, or
/// else the critical mutex open, which `critical_open` reads only when no such ticket settles it.
pub(crate) fn critical_pending(others: &[Ticket], critical_open: impl FnOnce() -> bool) -> bool {
    others.iter().any(|ticket| ticket.kind == TicketKind::Critical) || critical_open()
}

/// Whether a critical request among the other gates' live tickets `others` refuses every new lend, as its ticket says:
/// it holds the machine, or holds every slot it takes and waits only for the gates lent a slot already. A request to
/// hold the machine alone closes lends exactly then too: a light gate whose heavy child it refused would wait for that
/// child while the request waits for the light gate's slot.
pub(crate) fn critical_refuses_lends(others: &[Ticket]) -> bool {
    others
        .iter()
        .any(|ticket| ticket.kind == TicketKind::Critical && (ticket.holds || ticket.lends_closed))
}

/// Whether some gate has the critical mutex under `root` open. A mutex that cannot be probed is said once and counts as
/// not open.
pub(crate) fn critical_open(root: &ResolvedRoot, survey: &mut Survey, console: &mut Console) -> bool {
    let name = root.root.object_name(KernelObject::Critical);
    mutex_exists(&name)
        .inspect_err(|error| survey.say_once("cannot probe", &name, error, console))
        .unwrap_or(false)
}

/// Tries the beside mutex under `root`, `Local\gate-critical-beside`, once, without waiting. A local light gate holds
/// it from before its try to after its claim, a gate lent its parent's slot from its lend decision to its lend marker,
/// and a critical gate around its count of the light gates and its light takes, and around its count of the lent gates
/// and its ticket's rewrites, so no gate between a take and its claim or marker is missed by a count. Busy when another
/// gate holds it, so the caller finds no room this pass and counts again on its next; failed when it cannot be taken,
/// said once. One a killed gate left held is said and kept.
pub(crate) fn try_beside(root: &ResolvedRoot, survey: &mut Survey, console: &mut Console) -> BesideTry {
    let name = root.root.object_name(KernelObject::CriticalBeside);
    match acquire::try_slot(&name) {
        Ok(Some(guard)) => {
            if guard.abandoned() {
                acquire::say_taken_abandoned(console, &name);
            }
            BesideTry::Held(guard)
        }
        Ok(None) => BesideTry::Busy,
        Err(error) => {
            survey.say_once("could not take", &name, error, console);
            BesideTry::Failed
        }
    }
}

/// How a try of the beside mutex went ([`try_beside`]).
pub(crate) enum BesideTry {
    /// This gate holds it.
    Held(OwnedMutexGuard),
    /// Another gate holds it.
    Busy,
    /// It cannot be taken, for a reason other than another gate holding it, said once.
    Failed,
}

impl BesideTry {
    /// The mutex, when this gate holds it.
    pub(crate) fn held(self) -> Option<OwnedMutexGuard> {
        match self {
            BesideTry::Held(guard) => Some(guard),
            BesideTry::Busy | BesideTry::Failed => None,
        }
    }
}

/// The claims folder under a root as one listing of it reads it ([`Survey::claims_folder`]).
#[derive(Default)]
pub(crate) struct ClaimsFolder {
    /// The other gates' live claims, each with its file name, sorted by it.
    pub claims: Vec<(String, Claim)>,
    /// The lend markers of the gates that still run lent their light parent's slot ([`LendMarker`]).
    pub lent: Vec<PathBuf>,
    /// Whether an entry of the folder could not be read, said once.
    pub entry_failed: bool,
    /// Whether a claim file was there and could not be read as a claim, which no reader says.
    pub claim_unread: bool,
}

/// The marker a gate lent its light parent's slot keeps while a critical request drains, from before its command
/// starts until after it ends: `slots\gate-lent-<parent pid>-<pid>-<start ms>.json`, named after its parent gate, whose
/// one light slot it runs on, and itself, in the claim format, of kind heavy and index 0 as a claim of no slot of its
/// own. A critical gate's drain counts each live one as a heavy holder it waits for, judged by its name alone
/// ([`Survey::lent_children`]).
pub(crate) struct LendMarker {
    path: PathBuf,
}

impl LendMarker {
    /// Writes the marker under `root` of the gate `of` names, lent the slot of the parent gate `parent_pid`; `None` when
    /// it cannot be written, said, so the gate is not lent.
    pub(crate) fn write(root: &Path, parent_pid: u32, of: &ClaimOf<'_>, console: &mut Console) -> Option<LendMarker> {
        let file = format!("gate-lent-{parent_pid}-{}-{}.json", of.gate.pid, of.gate.start_ms);
        let path = v1::slots_dir(root).join(file);
        let written = claim_of(ClaimKind::Heavy, 0, of).and_then(|claim| v1::write_claim(&path, &claim));
        match written {
            Ok(()) => Some(LendMarker { path }),
            Err(error) => {
                console.err(&format!("gate: cannot write the lend marker {}: {error}", path.display()));
                None
            }
        }
    }

    /// Deletes the marker, then wakes the waiters, so a critical gate that waited for this gate counts again.
    pub(crate) fn end(self, root: &ResolvedRoot, survey: &mut Survey, console: &mut Console) {
        if let Err(error) = delete(&self.path) {
            console.err(&format!("gate: cannot delete the lend marker {}: {error}", self.path.display()));
        }
        wake_waiters(root, survey, console);
    }
}

/// Whether a file of the claims folder named `name` is a lend marker ([`LendMarker`]).
fn is_lend_marker(name: &str) -> bool {
    name.starts_with("gate-lent-") && Path::new(name).extension().is_some_and(|extension| extension == "json")
}

/// The pid and start, in epoch milliseconds, of the gate a lend marker named `name` names,
/// `gate-lent-<parent pid>-<pid>-<start ms>.json`; `None` for a name of another shape.
fn lend_marker_gate(name: &str) -> Option<(u32, u64)> {
    let figures = name.strip_prefix("gate-lent-")?.strip_suffix(".json")?;
    let mut parts = figures.split('-');
    let (_parent, pid, start_ms) = (parts.next()?.parse::<u32>().ok()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    Some((pid.parse().ok()?, start_ms.parse().ok()?))
}

/// Tries the mutex of `object`, the slot `index` of its pool or the critical mutex at index 0, once, and takes it when
/// it is free. The take is a takeover when the mutex comes back abandoned, or when its claim names a gate no longer
/// alive. A mutex that cannot be tried is said once and counts as not free.
pub(crate) fn try_object(root: &ResolvedRoot, object: KernelObject, index: u32, survey: &mut Survey, console: &mut Console) -> Option<Taken> {
    let name = root.root.object_name(object);
    match acquire::try_slot(&name) {
        Ok(Some(guard)) => {
            let claim = v1::claim_path(&root.path, object);
            let abandoned = guard.abandoned() || claim.as_deref().is_some_and(|path| survey.left_by_a_dead_gate(path, console));
            Some(Taken {
                held: Held { guard, index, claim },
                abandoned,
                beside: None,
            })
        }
        Ok(None) => None,
        Err(error) => {
            survey.say_once("could not take", &name, error, console);
            None
        }
    }
}

/// Whether a file of the claims folder named `name` is a claim of this root: `gate-<slot>.json`, as
/// [`KernelObject::claim_file_name`] names them, so a claim's `*.tmp` file, another prefix's claim and a lend marker
/// ([`LendMarker`]) are not.
pub(crate) fn is_claim_file(name: &str) -> bool {
    name.starts_with("gate-") && !is_lend_marker(name) && Path::new(name).extension().is_some_and(|extension| extension == "json")
}

/// `tickets` less the one of the gate `own`, its pid and start in epoch milliseconds.
pub(crate) fn others(tickets: Vec<Ticket>, own: (u32, u64)) -> Vec<Ticket> {
    tickets.into_iter().filter(|ticket| (ticket.pid, ticket.start_ms) != own).collect()
}

/// One waiting ticket under a state root, as [`listed_tickets`] reads it.
pub(crate) enum Listed {
    /// The ticket of a gate that still runs.
    Live(Ticket),
    /// The ticket of a gate that is gone, at this path, for the caller to delete.
    Dead(PathBuf),
    /// The ticket of a gate whose start cannot be read, which counts as live, at this path, with the reason to say.
    Unknown(Ticket, PathBuf, io::Error),
    /// A ticket that cannot be read, at this path, with the reason to say.
    Unreadable(PathBuf, FormatError),
}

impl Listed {
    /// The ticket of a gate that still runs, as [`Listed::Live`] and [`Listed::Unknown`] carry it.
    pub(crate) fn live(&self) -> Option<&Ticket> {
        match self {
            Listed::Live(ticket) | Listed::Unknown(ticket, ..) => Some(ticket),
            Listed::Dead(_) | Listed::Unreadable(..) => None,
        }
    }
}

/// Each ticket under `root` in file order, judged against this gate's own pid and start `own`, which is never judged: a
/// ticket this gate is deleting as it is read comes back access denied and is passed over, since it is going away. A
/// tickets folder that cannot be listed is the io error; a missing one holds none.
pub(crate) fn listed_tickets(root: &Path, own: (u32, u64)) -> io::Result<Vec<Listed>> {
    let mut listed = Vec::new();
    for (path, read) in v1::read_tickets(&v1::tickets_dir(root))? {
        match read {
            // Windows refuses to open a file whose delete is pending, so a ticket its gate is deleting as this gate
            // reads it comes back access denied: it is going away, not unreadable, and is passed over unsaid. A
            // skipped ticket never counts as ahead, so one that stays denied cannot block the queue either.
            Err(FormatError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied => {}
            Err(reason) => listed.push(Listed::Unreadable(path, reason)),
            Ok(ticket) if (ticket.pid, ticket.start_ms) == own => listed.push(Listed::Live(ticket)),
            Ok(ticket) => match gate_liveness(ticket.pid, ticket.start_ms) {
                Liveness::Live => listed.push(Listed::Live(ticket)),
                Liveness::Gone => listed.push(Listed::Dead(path)),
                Liveness::Unknown(error) => listed.push(Listed::Unknown(ticket, path, error)),
            },
        }
    }
    Ok(listed)
}

/// Whose claim a slot holds: the gate, its ceiling in whole seconds as the run resolved it, its log, the remote tag of a
/// routed run's remote slot, the free text the run gave `--reason`, and what the durations store expects of the run,
/// `None` without history.
pub(crate) struct ClaimOf<'a> {
    pub gate: &'a ThisGate,
    pub ceiling: u64,
    pub log: &'a Path,
    pub remote: Option<&'a RemoteTag>,
    pub reason: Option<&'a str>,
    pub expected: Option<&'a Map<String, Value>>,
}

/// Writes this gate's claim of `kind` on `held`, saying so when it cannot be written; the run goes on either way.
pub(crate) fn write_claim(held: &Held, kind: ClaimKind, of: &ClaimOf<'_>, console: &mut Console) {
    let Some(path) = &held.claim else {
        return;
    };
    let written = claim_of(kind, held.index, of).and_then(|claim| v1::write_claim(path, &claim));
    if let Err(error) = written {
        console.err(&format!("gate: cannot write the claim {}: {error}", path.display()));
    }
}

/// The claim of `kind` on the slot `index` of the gate `of` names, taken now.
fn claim_of(kind: ClaimKind, index: u32, of: &ClaimOf<'_>) -> io::Result<Claim> {
    let ClaimOf {
        gate,
        ceiling,
        log,
        remote,
        reason,
        expected,
    } = *of;
    Ok(Claim {
        kind,
        index,
        pid: gate.pid,
        process_start: gate.start,
        started: Timestamp::now(),
        cwd: gate.cwd.clone().map_err(io::Error::other)?,
        command: gate.command.clone(),
        log: log.to_string_lossy().into_owned(),
        timeout_seconds: seconds(ceiling),
        remote: remote.map(|_| true),
        host: remote.map(|tag| tag.host.clone()),
        key: remote.map(|tag| tag.key.clone()),
        reason: reason.map(str::to_owned),
        expected: expected.cloned(),
    })
}

#[expect(clippy::cast_precision_loss, reason = "the CLI bounds a timeout to 2^31 - 1, which an f64 holds exactly")]
fn seconds(timeout: u64) -> f64 {
    timeout as f64
}

/// Deletes this gate's claim on `held`, before its mutex is let go so it never deletes the next holder's.
pub(crate) fn delete_claim(held: &Held, console: &mut Console) {
    if let Some(path) = &held.claim
        && let Err(error) = delete(path)
    {
        console.err(&format!("gate: cannot delete the claim {}: {error}", path.display()));
    }
}

/// Signals the wake event of every live ticket's waiter under `root`.
pub(crate) fn wake_waiters(root: &ResolvedRoot, survey: &mut Survey, console: &mut Console) {
    let (live, _) = survey.live_tickets(&root.path, console);
    signal(root, &live);
}

/// Signals the wake event of the waiter of each of `tickets`.
pub(crate) fn signal<'t>(root: &ResolvedRoot, tickets: impl IntoIterator<Item = &'t Ticket>) {
    for ticket in tickets {
        let name = root.root.object_name(KernelObject::WakeEvent {
            pid: ticket.pid,
            start_ms: ticket.start_ms,
        });
        if let Ok(Some(event)) = NamedEvent::open_existing(&name) {
            // A wake that cannot be set is deliberately not said: the waiter's fallback poll re-reads the slots in
            // a moment, so the lost wake costs it one poll at most. An event that cannot be opened is skipped the same.
            let _ = event.set();
        }
    }
}

/// Deletes the file at `path`. A file already gone is no failure.
pub(crate) fn delete(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// What [`delete_dead`] did with the file it was given.
#[derive(Debug, PartialEq, Eq)]
enum Swept {
    /// The file is gone: this gate deleted it, or it was already gone.
    Deleted,
    /// The delete was refused access denied: another gate is deleting the same file, whose delete is then pending, or
    /// the file cannot be deleted at all. Nothing was deleted here.
    Refused,
}

/// Deletes the file at `path`, as [`delete`] does, and says what became of it: [`Swept::Deleted`] for the file this
/// gate deleted or one already gone, [`Swept::Refused`] for one whose delete came back access denied. A refused delete
/// is passed over unsaid and never counts as a delete, so no waiter is woken for it: the gate that really deletes the
/// file gets [`Swept::Deleted`] and sends the wake itself. On this Windows `fs::remove_file` takes the POSIX delete and
/// clears the read-only attribute, so the usual cause is another gate deleting the same dead gate's ticket, whose delete
/// is then pending, which every open and delete of it refuses until that gate's handle closes. The accepted cost: a
/// dead gate's file that can never be deleted stays in place unsaid, and each pass tries it once more; it never blocks
/// the queue, since a dead ticket is never ahead. Any error other than access denied comes back as [`delete`] returns
/// it.
fn delete_dead(path: &Path) -> io::Result<Swept> {
    match delete(path) {
        Ok(()) => Ok(Swept::Deleted),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(Swept::Refused),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose fixed times cannot be built must fail loudly")]
mod tests {
    use std::ffi::OsString;
    use std::io;

    use gate_args::Invocation;
    use gate_state::normalize_command;
    use jiff::Timestamp;

    use super::{Liveness, ThisGate, is_claim_file, liveness, read_start_with};

    #[test]
    fn only_this_roots_claim_files_are_claims() {
        assert!(is_claim_file("gate-slot-0.json"));
        assert!(is_claim_file("gate-light-slot-1.json"));
        assert!(is_claim_file("gate-critical.json"));
        assert!(!is_claim_file("gate-light-slot-0.json.4242.1.tmp"), "a claim being written");
        assert!(!is_claim_file("t1-gate-slot-0.json"), "another prefix's claim");
        assert!(!is_claim_file("notes.json"));
        assert!(!is_claim_file("gate-lent-5-6-7.json"), "a lend marker");
    }

    #[test]
    fn a_gate_is_live_only_while_its_pid_runs_since_its_start_and_unknown_when_its_start_cannot_be_read() {
        let start = Timestamp::from_millisecond(1_759_439_760_571).expect("a time after the epoch");
        let start_ms = 1_759_439_760_571;
        let of = |answer: io::Result<Option<Timestamp>>| liveness(7, start_ms, move |_| answer);

        assert!(matches!(of(Ok(Some(start))), Liveness::Live), "running since its start");
        let later = Timestamp::from_millisecond(1_759_439_760_572).expect("a time after the epoch");
        assert!(matches!(of(Ok(Some(later))), Liveness::Gone), "its pid reused by a later process");
        assert!(matches!(of(Ok(None)), Liveness::Gone), "no process of its pid");
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(matches!(of(Err(denied)), Liveness::Gone), "another user's process on its pid");
        let failed = of(Err(io::Error::other("the system failed")));
        assert!(
            matches!(&failed, Liveness::Unknown(error) if error.to_string() == "the system failed"),
            "{failed:?}"
        );
    }

    /// What the PowerShell gate's `Format-CommandText` writes for the command below.
    const POWERSHELL: &str = "cargo test --manifest-path X:/dev/ops.wt/ops-61/Cargo.toml -- --exact \"a b\" \"a\u{a0}b\" .tmp/out.txt";

    /// The journal history keys one command's runs together whichever gate wrote them.
    #[test]
    fn this_gate_carries_the_command_as_the_powershell_gate_writes_it() {
        let words = [
            "run",
            "--slot",
            "light",
            "--timeout",
            "5",
            "--log",
            "out.log",
            "--",
            "cargo",
            "test",
            "--manifest-path",
            "X:/dev/ops.wt/ops-61/Cargo.toml",
            "--",
            "--exact",
            "a b",
            "a\u{a0}b",
            ".tmp/out.txt",
        ];
        let request = match gate_args::parse(words.into_iter().map(OsString::from).collect()) {
            Ok(Invocation::Run(request)) => request,
            other => unreachable!("the words are a run: {other:?}"),
        };

        let gate = ThisGate::read(&request).expect("this gate's start reads");

        assert_eq!(gate.command, POWERSHELL);
        assert_eq!(normalize_command(&gate.command), normalize_command(POWERSHELL));
        assert_eq!(normalize_command(&gate.command), "cargo test -- --exact \"a b\" \"a\u{a0}b\" \u{2026}");
    }

    /// The survey of a gate of this process.
    #[cfg(windows)]
    fn survey() -> super::Survey {
        let request = crate::wait::scratch::request(gate_args::Slot::Light);
        super::Survey::new(&ThisGate::read(&request).expect("this gate's start reads"))
    }

    #[cfg(windows)]
    #[test]
    fn a_claim_file_that_is_no_claim_is_noted_unsaid() {
        let root = scratch("claim-unread");
        let slots = gate_state::v1::slots_dir(&root);
        std::fs::create_dir_all(&slots).expect("the claims folder can be made");
        let mut said = Vec::new();
        let empty = survey().claims_folder(&root, &mut said).expect("the folder lists");
        assert!(!empty.claim_unread, "no claim file is there");
        std::fs::write(slots.join("gate-slot-0.json"), "not a claim").expect("the file can be written");

        let folder = survey().claims_folder(&root, &mut said).expect("the folder lists");

        assert!(folder.claim_unread, "a claim file could not be read");
        assert!(folder.claims.is_empty() && !folder.entry_failed);
        assert!(said.is_empty(), "{said:?}");
        std::fs::remove_dir_all(&root).expect("the scratch folder can be removed");
    }

    /// A claim another gate is deleting refuses to open with access denied: its slot is being let go.
    #[cfg(windows)]
    #[test]
    fn a_claim_whose_delete_is_pending_is_not_noted() {
        let root = scratch("claim-delete-pending");
        let slots = gate_state::v1::slots_dir(&root);
        std::fs::create_dir_all(&slots).expect("the claims folder can be made");
        let path = slots.join("gate-slot-0.json");
        std::fs::write(&path, "a claim going away").expect("the file can be written");
        let staged = stage_delete_pending(&path);

        let folder = survey().claims_folder(&root, &mut Vec::new()).expect("the folder lists");

        assert!(!folder.claim_unread, "its slot is being let go");
        assert!(folder.claims.is_empty() && !folder.entry_failed);
        drop(staged);
        std::fs::remove_dir_all(&root).expect("the scratch folder can be removed");
    }

    #[cfg(windows)]
    #[test]
    fn a_claim_gone_before_its_read_is_not_noted() {
        let root = scratch("claim-gone");
        let mut folder = super::ClaimsFolder::default();

        let claim = survey().live_other_claim(&root.join("gate-slot-0.json"), &mut folder, &mut Vec::new());

        assert!(claim.is_none() && !folder.claim_unread, "its slot was let go");
        std::fs::remove_dir_all(&root).expect("the scratch folder can be removed");
    }

    #[test]
    fn a_gate_reads_its_start_the_second_way_when_the_first_read_fails() {
        let start = Timestamp::from_millisecond(1_759_439_760_571).expect("a time after the epoch");
        let read = read_start_with(false, || Err(io::Error::other("the first way failed")), |_| Ok(Some(start)), 7);

        assert_eq!(read.expect("the second read gives the start"), start);
    }

    #[test]
    fn a_gate_whose_start_cannot_be_read_either_way_fails_with_the_second_reads_error() {
        let read = read_start_with(
            false,
            || Err(io::Error::other("the first way failed")),
            |_| Err(io::Error::other("the second way failed")),
            7,
        );

        assert_eq!(read.expect_err("no start is an error").to_string(), "the second way failed");
    }

    #[test]
    fn a_gate_whose_pid_runs_as_no_process_fails_with_the_first_reads_error_and_no_start() {
        let read = read_start_with(false, || Err(io::Error::other("the first way failed")), |_| Ok(None), 7);

        assert_eq!(
            read.expect_err("no start is an error").to_string(),
            "the first way failed; then the process has no start"
        );
    }

    #[test]
    fn the_own_start_seam_makes_both_reads_fail() {
        let start = Timestamp::from_millisecond(1_759_439_760_571).expect("a time after the epoch");
        let read = read_start_with(true, || Ok(start), |_| Ok(Some(start)), 7);

        assert_eq!(
            read.expect_err("the seam makes both reads fail").to_string(),
            "--test-own-start-fails makes the start unreadable (test seam only)"
        );
    }

    /// A scratch folder for one delete test, emptied first.
    #[cfg(windows)]
    fn scratch(test: &str) -> std::path::PathBuf {
        use std::fs;

        let folder = crate::test_support::temp_dir().join(format!("gate-slots-{}-{test}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the scratch folder can be made");
        folder
    }

    /// The handle of a staged delete-pending, closed however the test ends.
    #[cfg(windows)]
    struct DeletePending(windows_sys::Win32::Foundation::HANDLE);

    #[cfg(windows)]
    impl Drop for DeletePending {
        fn drop(&mut self) {
            // SAFETY: `self.0` is the handle `stage_delete_pending` opened, which nothing else closes.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }

    /// Marks the file at `path` for deletion through a handle it returns, so its delete is pending until that is dropped.
    /// The classic mark-for-deletion-on-close, not the POSIX delete `fs::remove_file` takes on this Windows: it leaves the
    /// file's name in the folder and makes a later open of it fail with access denied, which is what a gate that reads or
    /// deletes a file another gate is deleting runs into.
    #[cfg(windows)]
    fn stage_delete_pending(path: &std::path::Path) -> DeletePending {
        use std::ffi::c_void;
        use std::fs;
        use std::os::windows::ffi::OsStrExt as _;
        use std::ptr;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            FileDispositionInfo, OPEN_EXISTING, SetFileInformationByHandle,
        };

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call, the security attributes and template
        // handle are null, and the access and share modes are the constants CreateFileW takes.
        let held = unsafe {
            CreateFileW(
                wide.as_ptr(),
                DELETE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        assert_ne!(held, INVALID_HANDLE_VALUE, "the file can be opened for its delete");
        let staged = DeletePending(held);
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        let size = u32::try_from(size_of::<FILE_DISPOSITION_INFO>()).expect("the info fits in a u32");
        // SAFETY: `held` is the handle just opened with DELETE access, `info` is a FILE_DISPOSITION_INFO that outlives
        // the call, and `size` is its size in bytes.
        let set = unsafe { SetFileInformationByHandle(held, FileDispositionInfo, ptr::from_ref(&info).cast::<c_void>(), size) };
        assert_ne!(set, 0, "the file's delete can be set: {}", io::Error::last_os_error());
        let error = fs::read(path).expect_err("a file whose delete is pending cannot be read");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "the staging the test needs: {error}");
        staged
    }

    /// A dead gate's ticket whose delete another gate has already started: this gate's own delete comes back access
    /// denied, which is refused rather than counted, so no waiter is woken for it.
    #[cfg(windows)]
    #[test]
    fn a_dead_file_whose_delete_is_pending_is_refused() {
        use std::fs;

        use super::{Swept, delete, delete_dead};

        let folder = scratch("delete-pending");
        let path = folder.join("32232-1791776169671.json");
        fs::write(&path, "a dead gate's ticket").expect("the ticket can be written");
        let staged = stage_delete_pending(&path);

        assert_eq!(
            delete_dead(&path).map_err(|error| error.kind()),
            Ok(Swept::Refused),
            "a ticket whose delete is pending is refused, never counted as a delete this gate made"
        );
        assert_eq!(
            delete(&path).map_err(|error| error.kind()),
            Err(io::ErrorKind::PermissionDenied),
            "deleting it plainly is the access denial this test pins"
        );
        drop(staged);
        let _ = fs::remove_dir_all(&folder);
    }

    /// A dead gate's ticket that is deleted, or was already gone: either way this gate's delete counts, and it is the
    /// one that sends the wake.
    #[cfg(windows)]
    #[test]
    fn a_deleted_dead_file_counts_as_deleted() {
        use std::fs;

        use super::{Swept, delete_dead};

        let folder = scratch("deleted");
        let path = folder.join("32232-1791776169671.json");
        fs::write(&path, "a dead gate's ticket").expect("the ticket can be written");

        assert_eq!(
            delete_dead(&path).map_err(|error| error.kind()),
            Ok(Swept::Deleted),
            "a ticket this gate deletes counts"
        );
        assert!(!path.exists(), "and it is gone");
        assert_eq!(
            delete_dead(&path).map_err(|error| error.kind()),
            Ok(Swept::Deleted),
            "a ticket already gone counts too, as `delete` maps a missing file to success"
        );
        let _ = fs::remove_dir_all(&folder);
    }
}
