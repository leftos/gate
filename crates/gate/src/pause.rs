//! The pause markers: the empty file a gate waiting behind a critical request keeps under the pause folder while it
//! waits, so the gate whose slot it runs under can tell a wait that is progress from one that has stalled, and the
//! reader that gate's watchdog asks, which reads on a thread of its own: a call the volume holds must not hold the watch.

use std::fmt::Display;
use std::fs::{self, File};
use std::io::{self, Write};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SendError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gate_state::KernelObject;
use gate_state::v1::{self, Ticket};
use gate_win32::mutex_exists;
use jiff::Timestamp;

use crate::console::Console;
use crate::nesting::Parent;
use crate::resolve::ResolvedRoot;
use crate::slots::{self, Liveness, ThisGate};
use crate::wait::UnderParent;

/// How long a pause marker stays live without being rewritten: a waiting gate rewrites its marker on every pass of its
/// wait, so an older one is the marker of a gate that stopped waiting, or of one that died.
pub(crate) const PAUSE_STALE: Duration = Duration::from_secs(30);

/// [`PAUSE_STALE`] in whole milliseconds, which the markers' write times are read in.
const PAUSE_STALE_MS: u64 = PAUSE_STALE.as_secs() * 1_000;

/// The pause marker a gate keeps while it waits behind a critical request under a parent gate's slot: the file named
/// after both gates, written on every pass of the wait and deleted when the wait ends.
pub(crate) struct Pause {
    /// Where the marker is; `None` for a gate under no parent's slot, which keeps none.
    path: Option<PathBuf>,
    /// Whether a marker is there now: written some pass, and not deleted since.
    written: bool,
    /// Whether a write that failed has been said this wait.
    said_write: bool,
    /// Whether a delete that failed has been said this wait.
    said_delete: bool,
}

impl Pause {
    /// The marker of the gate `gate` waiting under `under`, or none for a gate under no parent's slot.
    pub(crate) fn of(root: &Path, under: Option<UnderParent>, gate: &ThisGate) -> Pause {
        Pause {
            path: under.map(|parent| v1::pause_path(root, parent.pid, parent.start_ms, gate.pid, gate.start_ms)),
            written: false,
            said_write: false,
            said_delete: false,
        }
    }

    /// Writes the marker while `waiting_behind` and deletes it otherwise, once a pass of the wait; nothing is deleted
    /// that was never written. A write or a delete that fails is said once a wait; the wait goes on either way.
    pub(crate) fn refresh(&mut self, waiting_behind: bool, console: &mut Console) {
        let Some(path) = self.path.as_deref() else {
            return;
        };
        if waiting_behind {
            match write(path) {
                Ok(()) => self.written = true,
                Err(error) if !self.said_write => {
                    self.said_write = true;
                    console.err(&format!("gate: could not write the pause marker {} ({error})", path.display()));
                }
                Err(_) => {}
            }
        } else if self.written {
            match slots::delete(path) {
                Ok(()) => self.written = false,
                Err(error) if !self.said_delete => {
                    self.said_delete = true;
                    console.err(&format!("gate: could not delete the pause marker {} ({error})", path.display()));
                }
                Err(_) => {}
            }
        }
    }

    /// Deletes the marker at the end of the wait, and forgets it, so [`Drop`] has nothing left to do on an ordinary
    /// end however the wait ended.
    pub(crate) fn end(&mut self, console: &mut Console) {
        self.refresh(false, console);
        self.path = None;
    }
}

impl Drop for Pause {
    /// Deletes a marker a panic left behind, [`Pause::end`] having cleared the path on every ordinary end. The line for
    /// a failure is said on stderr alone, the run's console being out of reach by now.
    fn drop(&mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        if let Err(error) = slots::delete(&path) {
            // Nothing is left to report the failure through but the stream itself; a failure to write there is lost.
            let _ = writeln!(io::stderr(), "gate: could not delete the pause marker {} ({error})", path.display());
        }
    }
}

/// Writes the empty marker at `path`, making its folder when it is missing. The empty write sets the marker's last
/// write time too, since that is what the parent reads to tell a waiting gate from a stuck one, and a write that
/// changes no byte of an already empty file would leave it where it was.
fn write(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    File::create(path)?.set_modified(SystemTime::now())
}

/// The facts one read of the pause markers turns on, so its rule can be tested without a folder, a process table or a
/// clock.
pub(crate) trait PauseFacts {
    /// The names of the entries in the pause folder; `Ok(None)` when it does not exist, and `Err` the line the gate
    /// says when it cannot be read.
    fn names(&mut self) -> Result<Option<Vec<String>>, String>;
    /// When the marker named `name` was last written, in Unix epoch milliseconds; `None` when it is not there any
    /// more, or its time cannot be read, since a marker gone as it is read is one whose gate is not waiting.
    fn written_ms(&mut self, name: &str) -> Option<u64>;
    /// Now, in Unix epoch milliseconds.
    fn now_ms(&mut self) -> u64;
    /// Whether a process of `pid` runs, started at `start_ms`; a start that cannot be read is not that process.
    fn runs(&mut self, pid: u32, start_ms: u64) -> bool;
    /// Whether a waiting ticket of the gate `pid` started at `start_ms` is under the state root; `Err` as
    /// [`PauseFacts::names`] when the waiting folder cannot be read.
    fn ticket_exists(&mut self, pid: u32, start_ms: u64) -> Result<bool, String>;
    /// Whether a critical request is pending, as [`slots::critical_pending`] reads it; `Err` as
    /// [`PauseFacts::names`] when the critical mutex cannot be probed.
    fn critical_pending(&mut self) -> Result<bool, String>;
    /// Whether the process `pid` runs in this gate's job; `Err` as [`PauseFacts::names`] when the job's processes
    /// cannot be listed.
    fn in_job(&mut self, pid: u32) -> Result<bool, String>;
}

/// What the watch asks one read of the pause markers with, all of it read on the watch's own thread.
struct Ask {
    /// The wall clock, in Unix epoch milliseconds, the markers' ages are counted to.
    now_ms: u64,
    /// The processes in this gate's job, or why they could not be listed; `None` for a gate that hands its command no
    /// parent's marker, whose read never asks for them.
    members: Option<Result<Vec<u32>, String>>,
}

/// What one read answers: whether a gate under this one waits behind a critical request, and the line to say, if any.
type Answer = (bool, Option<String>);

/// One read of the pause markers, as the reader thread makes it.
type Read = Box<dyn FnMut(Ask) -> Answer + Send>;

/// The watch's view of the pause markers of the gates under this one. The reads are made by a thread of its own, started
/// at the first one, so a file call the volume holds costs the watch one wait of [`PauseWatch::sample`] and never a
/// sample. While a read is in hand the last answer stands for it, for at most [`PAUSE_STALE`] from when that answer was
/// asked for: a pause nobody can confirm may not stop the clocks without bound. The thread is never joined, since that
/// would hold the run's end on the same call; it writes nothing, and ends once its read is over and the watch is gone.
pub(crate) struct PauseWatch {
    reader: Reader,
    /// Whether an ask carries the job's processes ([`Ask::members`]).
    lists_members: bool,
    /// How long a sample waits for the answer to the read it asked for.
    wait: Duration,
    /// When the read in hand was asked for; `None` with none in hand.
    in_hand: Option<Instant>,
    /// When the last answer was asked for, if it was paused; `None` when it was not, or there is none.
    paused_as_of: Option<Instant>,
}

/// Who makes the reads of a [`PauseWatch`].
enum Reader {
    /// Nobody yet: the first sample starts the thread.
    NotStarted(Read),
    /// The thread, which answers each ask in turn.
    Thread { asks: Sender<Ask>, answers: Receiver<Answer> },
    /// The caller's own thread, the reader's having failed to start.
    Inline(Read),
    /// Nobody any more: the thread panicked, which was reported as it happened.
    Gone,
}

impl PauseWatch {
    /// The watch of the markers under `root` of the gates under `gate`, which hands its command the marker of
    /// `hands_on` when it runs on that parent's slot; each sample waits at most `wait` for its answer.
    pub(crate) fn new(root: &ResolvedRoot, gate: &ThisGate, hands_on: Option<&Parent>, wait: Duration) -> PauseWatch {
        let mut reader = PauseReader::new(root.clone(), gate, hands_on);
        PauseWatch::of(move |ask| reader.sample(&ask), hands_on.is_some(), wait)
    }

    /// The watch whose reads are made by `read`, which is given the job's processes when it `lists_members`.
    fn of(read: impl FnMut(Ask) -> Answer + Send + 'static, lists_members: bool, wait: Duration) -> PauseWatch {
        PauseWatch {
            reader: Reader::NotStarted(Box::new(read)),
            lists_members,
            wait,
            in_hand: None,
            paused_as_of: None,
        }
    }

    /// Whether a gate under this one waits behind a critical request, for the sample at `now`. A late answer is taken
    /// first; then, with no read in hand, one is asked for, `members` listing the job's processes for it, and its answer
    /// waited for. A read that failed counts as not paused, and its line is said through `say` even when it came late.
    pub(crate) fn sample(&mut self, now: Instant, members: impl FnOnce() -> io::Result<Vec<u32>>, mut say: impl FnMut(&str)) -> bool {
        self.collect(Duration::ZERO, &mut say);
        if self.in_hand.is_none() && !matches!(self.reader, Reader::Gone) {
            let ask = Ask {
                now_ms: slots::epoch_ms(Timestamp::now()),
                members: self.lists_members.then(|| members().map_err(|error| error.to_string())),
            };
            self.ask(now, ask, &mut say);
        }
        self.paused_as_of.is_some_and(|asked| now.saturating_duration_since(asked) <= PAUSE_STALE)
    }

    /// Says through `say` the line of a read that failed since the last sample, as the watch ends with no sample left to
    /// say it. A read still in hand is not waited for, and its line is lost with it.
    pub(crate) fn last_line(&mut self, mut say: impl FnMut(&str)) {
        self.collect(Duration::ZERO, &mut say);
    }

    /// Has the read `ask` made at `now`, the thread started first when this is the watch's first, and takes its answer
    /// if it comes within the wait.
    fn ask(&mut self, now: Instant, ask: Ask, say: &mut impl FnMut(&str)) {
        self.reader = match mem::replace(&mut self.reader, Reader::Gone) {
            Reader::NotStarted(read) => Reader::started(read, on_its_own_thread),
            reader => reader,
        };
        match &mut self.reader {
            Reader::Thread { asks, .. } => {
                // A thread that is gone takes no ask, and the answer's channel says so as it is collected.
                let _ = asks.send(ask);
                self.in_hand = Some(now);
                self.collect(self.wait, say);
            }
            Reader::Inline(read) => {
                let answer = read(ask);
                self.book(now, answer, say);
            }
            Reader::NotStarted(_) | Reader::Gone => {}
        }
    }

    /// Takes the answer to the read in hand, if there is one and it comes within `wait`. A thread that panicked leaves
    /// the watch not paused.
    fn collect(&mut self, wait: Duration, say: &mut impl FnMut(&str)) {
        let (Some(asked), Reader::Thread { answers, .. }) = (self.in_hand, &self.reader) else {
            return;
        };
        match answers.recv_timeout(wait) {
            Ok(answer) => {
                self.in_hand = None;
                self.book(asked, answer, say);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                self.reader = Reader::Gone;
                self.in_hand = None;
                self.paused_as_of = None;
            }
        }
    }

    /// Has the answer to the read asked for at `asked` stand in place of the last one, and says its line.
    fn book(&mut self, asked: Instant, (paused, line): Answer, say: &mut impl FnMut(&str)) {
        self.paused_as_of = paused.then_some(asked);
        if let Some(line) = line {
            say(&line);
        }
    }
}

impl Reader {
    /// The thread that makes each read asked for by `read`, started by `start`; the caller's own when it cannot be.
    fn started(read: Read, start: impl FnOnce(Box<dyn FnOnce() + Send>) -> io::Result<()>) -> Reader {
        let (asks, asked) = channel();
        let (answer, answers) = channel();
        let (hand, handed) = channel::<Read>();
        let serve = move || {
            if let Ok(read) = handed.recv() {
                answer_all(read, &asked, &answer);
            }
        };
        if start(Box::new(serve)).is_err() {
            return Reader::Inline(read);
        }
        // The read is handed over only once the thread runs: one moved into a thread that failed to start is lost.
        match hand.send(read) {
            Ok(()) => Reader::Thread { asks, answers },
            Err(SendError(read)) => Reader::Inline(read),
        }
    }
}

/// Starts the reader thread on `serve`, and leaves it to end by itself.
fn on_its_own_thread(serve: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    thread::Builder::new().name("pause-markers".to_owned()).spawn(serve).map(drop)
}

/// The reader thread: answers each ask by `read`, one at a time, until the watch is gone.
fn answer_all(mut read: Read, asked: &Receiver<Ask>, answer: &Sender<Answer>) {
    for ask in asked {
        if answer.send(read(ask)).is_err() {
            return;
        }
    }
}

/// The reads of the pause markers of the gates under this one, and whether a read that failed has been said this watch,
/// which it says once.
struct PauseReader {
    root: ResolvedRoot,
    /// This gate, as its ticket names it, which is never a child's.
    own: (u32, u64),
    /// The parent whose marker this gate hands its command, as its pid and start, when that parent's slot covers it:
    /// a gate under that command names its markers after the parent.
    hands_on: Option<(u32, u64)>,
    said: bool,
}

impl PauseReader {
    /// The reader of the markers under `root` of the gates under `gate`, which hands its command the marker of
    /// `hands_on` when it runs on that parent's slot; it has said nothing yet.
    fn new(root: ResolvedRoot, gate: &ThisGate, hands_on: Option<&Parent>) -> Self {
        PauseReader {
            root,
            own: (gate.pid, gate.start_ms),
            hands_on: hands_on.map(|parent| (parent.pid, parent.start_ms)),
            said: false,
        }
    }

    /// The read `ask` asks for: whether a gate under this one waits behind a critical request
    /// ([`live_child_pause_with`]), and the line to say when this is the first read of the watch that failed. A read that
    /// fails counts as not paused, and the next ask reads again.
    fn sample(&mut self, ask: &Ask) -> Answer {
        let members = || match &ask.members {
            Some(Ok(members)) => Ok(members.clone()),
            Some(Err(error)) => Err(io::Error::other(error.clone())),
            None => Ok(Vec::new()),
        };
        let mut disk = Disk {
            root: &self.root,
            own: self.own,
            now_ms: ask.now_ms,
            listed: None,
            members: &members,
        };
        match live_child_pause_with(&mut disk, self.own, self.hands_on) {
            Ok(paused) => (paused, None),
            Err(line) if !self.said => {
                self.said = true;
                (false, Some(line))
            }
            Err(_) => (false, None),
        }
    }
}

/// Whether a gate under the gate `own` waits behind a critical request now, out of the markers the pause folder holds:
/// the first marker named after `own`, or after the parent `hands_on` whose marker this gate hands its command, whose
/// child gate waits ([`waits`]); each gate is its pid and start in Unix epoch milliseconds. A marker named after
/// `hands_on` counts only for a child in this gate's job, since a sibling gate the parent started beside this one names
/// it too. `Ok(false)` when none names such a child; `Err` the line to say once when the folder, the tickets, the job
/// or the critical mutex cannot be read.
pub(crate) fn live_child_pause_with(facts: &mut impl PauseFacts, own: (u32, u64), hands_on: Option<(u32, u64)>) -> Result<bool, String> {
    let Some(names) = facts.names()? else {
        return Ok(false);
    };
    let now = facts.now_ms();
    for name in names {
        let Some(marker) = v1::parse_pause_name(&name) else {
            continue;
        };
        let parent = (marker.parent_pid, marker.parent_start_ms);
        let handed = parent != own && Some(parent) == hands_on;
        if parent != own && !handed {
            continue;
        }
        if waits(facts, &name, (marker.pid, marker.start_ms), handed, now)? {
            return facts.critical_pending();
        }
    }
    Ok(false)
}

/// Whether the child gate `child`, its pid and start, of the marker `name` waits at `now`: it still runs with the
/// start in the marker's name, the marker was written within [`PAUSE_STALE`], it still holds its ticket, and, for a
/// marker named after the parent this gate hands its command (`handed`), it runs in this gate's job.
fn waits(facts: &mut impl PauseFacts, name: &str, child: (u32, u64), handed: bool, now: u64) -> Result<bool, String> {
    let (pid, start_ms) = child;
    if !facts.runs(pid, start_ms) {
        return Ok(false);
    }
    // A marker gone as its time is read is one whose gate stopped waiting, not a failed read: the next marker is asked.
    let Some(written) = facts.written_ms(name) else {
        return Ok(false);
    };
    if now.saturating_sub(written) > PAUSE_STALE_MS || !facts.ticket_exists(pid, start_ms)? {
        return Ok(false);
    }
    Ok(!handed || facts.in_job(pid)?)
}

/// The pause facts as the machine has them: the pause folder, the waiting tickets and the critical mutex under `root`,
/// the process table, and the wall clock `now_ms` the caller read.
struct Disk<'a> {
    root: &'a ResolvedRoot,
    /// The gate the read answers for, whose own ticket is never the child's.
    own: (u32, u64),
    now_ms: u64,
    /// The waiting tickets as this read listed them, once it has: one listing answers every ticket and the critical
    /// request it asks about.
    listed: Option<Vec<slots::Listed>>,
    /// Lists the processes in this gate's job.
    members: &'a dyn Fn() -> io::Result<Vec<u32>>,
}

impl PauseFacts for Disk<'_> {
    fn names(&mut self) -> Result<Option<Vec<String>>, String> {
        let folder = v1::paused_dir(&self.root.path);
        names(&folder).map_err(|error| line("the pause markers in", folder.display(), &error))
    }

    fn written_ms(&mut self, name: &str) -> Option<u64> {
        written_ms(&v1::paused_dir(&self.root.path).join(name))
    }

    fn now_ms(&mut self) -> u64 {
        self.now_ms
    }

    fn runs(&mut self, pid: u32, start_ms: u64) -> bool {
        matches!(slots::gate_liveness(pid, start_ms), Liveness::Live)
    }

    fn ticket_exists(&mut self, pid: u32, start_ms: u64) -> Result<bool, String> {
        let names_it = |entry: &slots::Listed| entry.live().is_some_and(|ticket| (ticket.pid, ticket.start_ms) == (pid, start_ms));
        Ok(self.tickets()?.iter().any(names_it))
    }

    fn critical_pending(&mut self) -> Result<bool, String> {
        let root = self.root;
        let live: Vec<Ticket> = self.tickets()?.iter().filter_map(slots::Listed::live).cloned().collect();
        let name = root.root.object_name(KernelObject::Critical);
        // A probe that fails cannot be read as no critical request: the read ends, and the parent pauses nothing.
        let mut failed = None;
        let pending = slots::critical_pending(&live, || match mutex_exists(&name) {
            Ok(open) => open,
            Err(error) => {
                failed = Some(error);
                false
            }
        });
        failed.map_or(Ok(pending), |error| Err(line("the critical mutex", name, &error)))
    }

    fn in_job(&mut self, pid: u32) -> Result<bool, String> {
        (self.members)()
            .map(|members| members.contains(&pid))
            .map_err(|error| format!("gate: could not read the processes in this gate's job ({error}); a gate under this one pauses nothing"))
    }
}

impl Disk<'_> {
    /// The waiting tickets under the state root, listed on this read's first ask ([`Disk::list`]) and kept for the
    /// rest of it.
    fn tickets(&mut self) -> Result<&[slots::Listed], String> {
        let listed = self.listed.take().map_or_else(|| self.list(), Ok)?;
        Ok(self.listed.insert(listed).as_slice())
    }

    /// The waiting tickets under the state root ([`slots::listed_tickets`]), the waiting folder named in the line when
    /// it cannot be read.
    fn list(&self) -> Result<Vec<slots::Listed>, String> {
        let root = self.root;
        let folder = v1::tickets_dir(&root.path);
        slots::listed_tickets(&root.path, self.own).map_err(|error| line("the waiting tickets in", folder.display(), &error))
    }
}

/// The line the caller says once when part of a state root cannot be read: `gate: could not read <what> <subject>
/// (<reason>); a gate under this one pauses nothing`, the subject being the folder or the mutex that failed.
fn line(what: &str, subject: impl Display, error: &dyn Display) -> String {
    format!("gate: could not read {what} {subject} ({error}); a gate under this one pauses nothing")
}

/// The names of the entries in the pause folder `folder`, sorted; `Ok(None)` when the folder is not there.
fn names(folder: &Path) -> io::Result<Option<Vec<String>>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(Some(names))
}

/// When the file at `path` was last written, in Unix epoch milliseconds; `None` when it is not there, or its time
/// cannot be read, since a marker gone as it is read is one whose gate is not waiting.
fn written_ms(path: &Path) -> Option<u64> {
    let written = fs::metadata(path).ok()?.modified().ok()?;
    Some(slots::epoch_ms(Timestamp::try_from(written).ok()?))
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "a test that cannot build its state root, its markers or its facts must fail loudly"
)]
mod tests {
    use std::cell::Cell;
    use std::collections::{HashMap, HashSet};
    use std::fs::{self, File};
    use std::mem;
    use std::panic::resume_unwind;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use gate_state::StateRoot;
    use gate_state::v1;

    use super::{Answer, Ask, Disk, PAUSE_STALE, PauseFacts, PauseWatch, Reader, live_child_pause_with};
    use crate::resolve::ResolvedRoot;

    /// The gate the reader answers for and the child gate of the marker under it, each with its start in Unix epoch
    /// milliseconds, and the wall clock the read happens at.
    const OWN_PID: u32 = 4242;
    const OWN_START: u64 = 1_759_439_760_571;
    const CHILD_PID: u32 = 5151;
    const CHILD_START: u64 = 1_759_439_800_001;
    const NOW: u64 = 1_759_439_900_000;

    /// The pause facts of one read, known up front: the names the folder lists, the last write of each marker it
    /// holds, the processes that run with the start they run since, the tickets that exist, and whether a critical
    /// request is pending.
    struct Fake {
        names: Result<Option<Vec<String>>, String>,
        /// When each marker was last written; a marker not in it is gone.
        written: HashMap<String, u64>,
        running: HashSet<(u32, u64)>,
        tickets: Result<HashSet<(u32, u64)>, String>,
        pending: Result<bool, String>,
    }

    /// A fake whose one marker is live: the child runs, its ticket exists, it was written a moment ago, and a critical
    /// request is pending.
    fn live() -> Fake {
        let marker = v1::pause_name(OWN_PID, OWN_START, CHILD_PID, CHILD_START);
        Fake {
            names: Ok(Some(vec![marker.clone()])),
            written: HashMap::from([(marker, NOW - 1_000)]),
            running: HashSet::from([(CHILD_PID, CHILD_START)]),
            tickets: Ok(HashSet::from([(CHILD_PID, CHILD_START)])),
            pending: Ok(true),
        }
    }

    impl PauseFacts for Fake {
        fn names(&mut self) -> Result<Option<Vec<String>>, String> {
            self.names.clone()
        }

        fn written_ms(&mut self, name: &str) -> Option<u64> {
            self.written.get(name).copied()
        }

        fn now_ms(&mut self) -> u64 {
            NOW
        }

        fn runs(&mut self, pid: u32, start_ms: u64) -> bool {
            self.running.contains(&(pid, start_ms))
        }

        fn ticket_exists(&mut self, pid: u32, start_ms: u64) -> Result<bool, String> {
            self.tickets.clone().map(|tickets| tickets.contains(&(pid, start_ms)))
        }

        fn critical_pending(&mut self) -> Result<bool, String> {
            self.pending.clone()
        }

        fn in_job(&mut self, pid: u32) -> Result<bool, String> {
            Ok(self.running.iter().any(|&(running, _)| running == pid))
        }
    }

    /// What the reader answers for the gate [`OWN_PID`] under `facts`.
    fn read(facts: &mut Fake) -> Result<bool, String> {
        live_child_pause_with(facts, (OWN_PID, OWN_START), None)
    }

    #[test]
    fn a_live_marker_answers_whether_a_critical_request_is_pending() {
        assert_eq!(
            read(&mut live()),
            Ok(true),
            "a pending critical request is what the marker pauses the parent for"
        );
        let mut idle = Fake {
            pending: Ok(false),
            ..live()
        };
        assert_eq!(read(&mut idle), Ok(false), "a marker with no critical request pending pauses nothing");
    }

    #[test]
    fn a_marker_whose_child_ended_is_not_live() {
        let mut ended = Fake {
            running: HashSet::new(),
            ..live()
        };

        assert_eq!(read(&mut ended), Ok(false));
    }

    #[test]
    fn a_marker_whose_child_pid_a_later_process_reused_is_not_live() {
        let mut reused = Fake {
            running: HashSet::from([(CHILD_PID, CHILD_START + 1)]),
            ..live()
        };

        assert_eq!(
            read(&mut reused),
            Ok(false),
            "the pid runs since another start, and one that cannot be read is no better"
        );
    }

    #[test]
    fn a_marker_of_a_child_that_holds_no_ticket_is_not_live() {
        let mut taken = Fake {
            tickets: Ok(HashSet::new()),
            ..live()
        };

        assert_eq!(read(&mut taken), Ok(false), "the child took its slot and left the queue");
    }

    #[test]
    fn a_marker_is_live_while_it_is_no_older_than_the_stale_window() {
        let marker = v1::pause_name(OWN_PID, OWN_START, CHILD_PID, CHILD_START);
        for (age_ms, expected) in [(0, true), (29_999, true), (30_000, true), (30_001, false)] {
            let mut aged = Fake {
                written: HashMap::from([(marker.clone(), NOW - age_ms)]),
                ..live()
            };

            assert_eq!(read(&mut aged), Ok(expected), "a marker written {age_ms} ms ago");
        }
    }

    #[test]
    fn a_marker_gone_as_it_is_read_is_passed_over_and_the_next_one_answers() {
        // Two children of the same parent wait; the first's marker is gone by the time its write time is read.
        let gone = v1::pause_name(OWN_PID, OWN_START, CHILD_PID - 1, CHILD_START);
        let here = v1::pause_name(OWN_PID, OWN_START, CHILD_PID, CHILD_START);
        let mut facts = Fake {
            names: Ok(Some(vec![gone.clone(), here.clone()])),
            written: HashMap::from([(here, NOW - 1_000)]),
            running: HashSet::from([(CHILD_PID - 1, CHILD_START), (CHILD_PID, CHILD_START)]),
            tickets: Ok(HashSet::from([(CHILD_PID - 1, CHILD_START), (CHILD_PID, CHILD_START)])),
            ..live()
        };

        assert_eq!(read(&mut facts), Ok(true), "the marker gone as it was read is skipped, not an Err");
        assert_eq!(read(&mut facts), Ok(true), "and the write times are asked again on the next read");
    }

    #[test]
    fn a_marker_of_another_parent_gate_is_ignored() {
        let names = [
            v1::pause_name(OWN_PID, OWN_START + 1, CHILD_PID, CHILD_START),
            v1::pause_name(OWN_PID + 1, OWN_START, CHILD_PID, CHILD_START),
        ];
        for name in names {
            let mut other = Fake {
                names: Ok(Some(vec![name.clone()])),
                ..live()
            };

            assert_eq!(read(&mut other), Ok(false), "{name}");
        }
    }

    #[test]
    fn a_name_the_pause_folder_cannot_hold_is_no_marker() {
        for name in ["not-a-marker", "4242-1759439760571-5151.pause", "4242-1759439760571-5151-1.txt"] {
            let mut odd = Fake {
                names: Ok(Some(vec![name.to_owned()])),
                ..live()
            };

            assert_eq!(read(&mut odd), Ok(false), "{name}");
        }
    }

    #[test]
    fn no_pause_folder_pauses_nothing() {
        let mut gone = Fake { names: Ok(None), ..live() };

        assert_eq!(read(&mut gone), Ok(false));
    }

    #[test]
    fn a_read_that_cannot_be_made_ends_the_answer_with_its_line() {
        let line = "gate: could not read the pause markers in C:\\state\\paused (denied); a gate under this one pauses nothing";
        let mut no_folder = Fake {
            names: Err(line.to_owned()),
            ..live()
        };
        assert_eq!(read(&mut no_folder), Err(line.to_owned()));

        let line = "gate: could not read the waiting tickets in C:\\state\\waiting (denied); a gate under this one pauses nothing";
        let mut no_tickets = Fake {
            tickets: Err(line.to_owned()),
            ..live()
        };
        assert_eq!(read(&mut no_tickets), Err(line.to_owned()));

        let line = "gate: could not read the critical mutex Local\\gate-ab12-critical (denied); a gate under this one pauses nothing";
        let mut no_mutex = Fake {
            pending: Err(line.to_owned()),
            ..live()
        };
        assert_eq!(read(&mut no_mutex), Err(line.to_owned()));
    }

    /// A folder for one test, removed when it ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let folder = crate::test_support::temp_dir().join(format!("gate-pause-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).expect("the scratch folder can be made");
            Scratch(folder)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The state root at `folder`, its identity taken from the path as a case's is.
    fn state_root(folder: &Path) -> ResolvedRoot {
        ResolvedRoot {
            path: folder.to_owned(),
            root: StateRoot::new(folder.to_str().expect("the scratch folder has a Unicode path"), None),
        }
    }

    /// The pause facts over the state root `root`, read at [`NOW`].
    fn disk(root: &ResolvedRoot) -> Disk<'_> {
        Disk {
            root,
            own: (OWN_PID, OWN_START),
            now_ms: NOW,
            listed: None,
            members: &no_members,
        }
    }

    /// A job that holds no process.
    #[expect(clippy::unnecessary_wraps, reason = "it stands in for the job's lister, which returns a Result")]
    fn no_members() -> std::io::Result<Vec<u32>> {
        Ok(Vec::new())
    }

    /// Makes the file at `path` and sets its last write time to `ms` past the epoch, without sleeping.
    fn write_ms(path: &Path, ms: u64) {
        File::create(path)
            .expect("the marker can be made")
            .set_modified(UNIX_EPOCH + Duration::from_millis(ms))
            .expect("the marker's last write can be set");
    }

    #[test]
    fn the_disk_facts_read_a_real_pause_folder_and_its_markers() {
        let scratch = Scratch::new("pause-folder");
        let root = state_root(&scratch.0);
        let ours = v1::pause_name(OWN_PID, OWN_START, CHILD_PID, CHILD_START);
        let other = v1::pause_name(OWN_PID + 1, OWN_START, CHILD_PID, CHILD_START);

        assert_eq!(disk(&root).names(), Ok(None), "a pause folder that is not there holds none");

        let paused = v1::paused_dir(&scratch.0);
        fs::create_dir_all(&paused).expect("the pause folder can be made");
        write_ms(&paused.join(&other), NOW - 1_000);
        write_ms(&paused.join(&ours), NOW - 2_000);

        assert_eq!(disk(&root).names(), Ok(Some(vec![ours.clone(), other])), "the folder's names, sorted");
        assert_eq!(
            disk(&root).written_ms(&ours),
            Some(NOW - 2_000),
            "a marker's last write, to the millisecond"
        );
        assert_eq!(
            disk(&root).written_ms("no-such-marker.pause"),
            None,
            "a marker gone as it is read is no marker"
        );
    }

    #[test]
    fn a_pause_folder_that_cannot_be_listed_ends_the_read_with_its_line() {
        let scratch = Scratch::new("pause-folder-a-file");
        let root = state_root(&scratch.0);
        let paused = v1::paused_dir(&scratch.0);
        fs::write(&paused, "").expect("the pause folder can be made a file");

        let error = disk(&root).names().expect_err("a folder that is a file cannot be listed");

        assert!(
            error.starts_with(&format!("gate: could not read the pause markers in {} (", paused.display())),
            "{error}"
        );
        assert!(error.ends_with("); a gate under this one pauses nothing"), "{error}");
    }

    /// The times [`NOW`] and the marks around it are read as, so a test can see what a set write time comes back as.
    #[test]
    fn a_set_write_time_is_read_back_as_the_same_millisecond() {
        let scratch = Scratch::new("write-time");
        let path = scratch.0.join("marker.pause");
        let written = SystemTime::UNIX_EPOCH + Duration::from_millis(NOW);

        write_ms(&path, NOW);

        assert_eq!(
            fs::metadata(&path).expect("the marker is there").modified().expect("it has a write time"),
            written
        );
    }

    /// How long a test waits for the reader thread before it fails as hung.
    const HANG_GUARD: Duration = Duration::from_mins(5);
    /// The shortest time past the stale window.
    const JUST_PAST: Duration = Duration::from_millis(1);
    /// The line of a read that failed.
    const FAILED: &str = "gate: could not read the pause markers";

    /// A read the test holds: the read, the asks it began on, and the sender of its answers. A read is held until an
    /// answer is sent, and one whose answer was sent before it began is not held at all.
    fn held() -> (impl FnMut(Ask) -> Answer + Send + 'static, Receiver<Ask>, Sender<Answer>) {
        let (began, has_begun) = channel();
        let (answer, answers) = channel();
        let read = move |ask| {
            began.send(ask).expect("the test keeps the asks");
            answers.recv_timeout(HANG_GUARD).expect("the test answers the read")
        };
        (read, has_begun, answer)
    }

    /// The `say` of a read that did not fail.
    fn nothing_said(line: &str) {
        assert_eq!(line, "", "a read that succeeds says nothing");
    }

    /// A sample at `now` whose read is answered at once with `answer`.
    fn answered(pause: &mut PauseWatch, now: Instant, answers: &Sender<Answer>, answer: Answer) -> (bool, Vec<String>) {
        answers.send(answer).expect("the reader waits for its answer");
        pause.wait = HANG_GUARD;
        let sampled = sampled(pause, now);
        pause.wait = Duration::ZERO;
        sampled
    }

    /// A sample at `now` in a job that holds no process: its answer and the lines it said.
    fn sampled(pause: &mut PauseWatch, now: Instant) -> (bool, Vec<String>) {
        let mut said = Vec::new();
        let paused = pause.sample(now, no_members, |line| said.push(line.to_owned()));
        (paused, said)
    }

    /// The first sample at `now` that finds the late answer to the read in hand, with every line said until then. The
    /// answer comes from the reader thread, so samples are taken until one has it.
    fn sampled_once_late_answer_came(pause: &mut PauseWatch, now: Instant) -> (bool, Vec<String>) {
        let asked = pause.in_hand.expect("a read is in hand");
        let hung = Instant::now() + HANG_GUARD;
        let mut all = Vec::new();
        loop {
            let (paused, said) = sampled(pause, now);
            all.extend(said);
            if pause.in_hand != Some(asked) {
                return (paused, all);
            }
            assert!(Instant::now() < hung, "the late answer never came");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_held_first_read_is_not_paused_and_no_second_one_is_asked() {
        let (read, begun, answers) = held();
        let mut pause = PauseWatch::of(read, true, Duration::ZERO);
        let start = Instant::now();
        let listings = Cell::new(0);

        // Each job lists the second its sample is taken at, which tells the asks apart.
        let sample_at = |pause: &mut PauseWatch, second: u32| {
            let list = || {
                listings.set(listings.get() + 1);
                Ok(vec![second])
            };
            pause.sample(start + Duration::from_secs(second.into()), list, nothing_said)
        };

        // Each sample returns with the read still held: only the answer below lets it go.
        for second in [0, 5, 10] {
            assert!(!sample_at(&mut pause, second), "nothing was ever read, {second} s in");
        }
        let first = begun.recv_timeout(HANG_GUARD).expect("the first read begins");
        assert_eq!(first.members, Some(Ok(vec![0])), "the job's processes travel in the ask");

        // The thread takes the asks in order, so one made behind the held read would begin before the next sample's.
        answers.send((false, None)).expect("the read is still held");
        pause.collect(HANG_GUARD, &mut nothing_said);
        assert_eq!(pause.in_hand, None, "the held answer is collected");
        assert!(!sample_at(&mut pause, 15), "the second read is held");
        let second = begun.recv_timeout(HANG_GUARD).expect("the second read begins");
        assert_eq!(
            second.members,
            Some(Ok(vec![15])),
            "one read alone had begun, or been asked for, before the release"
        );
        assert_eq!(listings.get(), 2, "the job is listed for an ask alone");
        answers.send((false, None)).expect("the second read is still held");
    }

    #[test]
    fn a_read_held_after_a_paused_answer_stays_paused_until_that_answer_is_stale() {
        let (read, _begun, answers) = held();
        let mut pause = PauseWatch::of(read, false, Duration::ZERO);
        let start = Instant::now();
        assert_eq!(answered(&mut pause, start, &answers, (true, None)), (true, vec![]));

        let next = start + Duration::from_secs(5);
        assert_eq!(sampled(&mut pause, next), (true, vec![]), "the last answer stands for the held read");
        assert_eq!(pause.in_hand, Some(next), "the second read is held");
        assert_eq!(sampled(&mut pause, start + PAUSE_STALE), (true, vec![]));
        let stale = sampled(&mut pause, start + PAUSE_STALE + JUST_PAST);
        assert_eq!(stale, (false, vec![]), "the answer's age counts from its own ask, not from the later one");
        answers.send((false, None)).expect("the read is still held");
    }

    #[test]
    fn a_read_held_after_a_failed_one_is_not_paused_and_the_failure_is_said_once() {
        let (read, _begun, answers) = held();
        let mut pause = PauseWatch::of(read, false, Duration::ZERO);
        let start = Instant::now();
        assert_eq!(answered(&mut pause, start, &answers, (true, None)), (true, vec![]));

        let failed = answered(&mut pause, start + Duration::from_secs(1), &answers, (false, Some(FAILED.to_owned())));
        assert_eq!(failed, (false, vec![FAILED.to_owned()]), "a failed read ends the pause before it");
        for seconds in [2, 3] {
            let after = sampled(&mut pause, start + Duration::from_secs(seconds));
            assert_eq!(after, (false, vec![]), "held {seconds} s in");
        }
        answers.send((false, None)).expect("the read is still held");
    }

    #[test]
    fn a_late_answer_is_booked_only_within_the_stale_window_and_its_line_is_said_either_way() {
        for (age, expected) in [(PAUSE_STALE, true), (PAUSE_STALE + JUST_PAST, false)] {
            let (read, _begun, answers) = held();
            let mut pause = PauseWatch::of(read, false, Duration::ZERO);
            let start = Instant::now();
            assert_eq!(sampled(&mut pause, start), (false, vec![]), "the first read is held");

            answers.send((true, Some(FAILED.to_owned()))).expect("the read is still held");
            let late = sampled_once_late_answer_came(&mut pause, start + age);

            assert_eq!(late, (expected, vec![FAILED.to_owned()]), "an answer asked for {age:?} ago");
            answers.send((false, None)).expect("the read asked for since is held");
        }
    }

    #[test]
    fn a_read_that_fails_after_the_last_sample_has_its_line_said_at_the_end() {
        let (read, _begun, answers) = held();
        let mut pause = PauseWatch::of(read, false, Duration::ZERO);
        assert_eq!(sampled(&mut pause, Instant::now()), (false, vec![]));

        // It returns with the read still held: only the answer below lets it go.
        pause.last_line(nothing_said);
        assert!(pause.in_hand.is_some(), "the read is still in hand");

        answers.send((false, Some(FAILED.to_owned()))).expect("the read is still held");
        let hung = Instant::now() + HANG_GUARD;
        let mut said = Vec::new();
        // The answer comes from the reader thread, so the end is asked until it has come.
        while pause.in_hand.is_some() {
            assert!(Instant::now() < hung, "the late answer never came");
            pause.last_line(|line| said.push(line.to_owned()));
            std::thread::yield_now();
        }
        pause.last_line(nothing_said);
        assert_eq!(said, [FAILED]);
    }

    #[test]
    fn a_read_that_panics_leaves_the_watch_not_paused_and_nothing_more_is_asked() {
        let (began, begun) = channel();
        let mut paused_once = false;
        let read = move |_: Ask| {
            began.send(()).expect("the test keeps the reads");
            if mem::replace(&mut paused_once, true) {
                // Unlike a panic, this runs no panic hook, so nothing is printed among the other tests' output.
                resume_unwind(Box::new("the read panics"));
            }
            (true, None)
        };
        let mut pause = PauseWatch::of(read, true, HANG_GUARD);
        let start = Instant::now();
        let listings = Cell::new(0);
        let mut sample_at = |second: u64| {
            let list = || {
                listings.set(listings.get() + 1);
                Ok(Vec::new())
            };
            pause.sample(start + Duration::from_secs(second), list, nothing_said)
        };

        assert!(sample_at(0), "the first read answers paused");
        for second in [1, 2, 3] {
            assert!(!sample_at(second), "the pause before the panic does not stand, {second} s in");
        }

        assert_eq!(begun.try_iter().count(), 2, "no read after the one that panicked");
        assert_eq!(listings.get(), 2, "nor an ask for one");
    }

    #[test]
    fn the_end_of_the_watch_does_not_wait_for_a_held_read() {
        let (read, begun, answers) = held();
        let mut pause = PauseWatch::of(read, false, Duration::ZERO);
        assert_eq!(sampled(&mut pause, Instant::now()), (false, vec![]));
        begun.recv_timeout(HANG_GUARD).expect("the read begins");

        drop(pause);

        answers.send((true, None)).expect("the read is still held after the watch is gone");
    }

    #[test]
    fn a_reader_whose_thread_cannot_start_reads_on_the_caller_s_thread() {
        let (read_on, was_read_on) = channel();
        let read = move |_: Ask| {
            read_on.send(std::thread::current().id()).expect("the test keeps the thread ids");
            (true, None)
        };
        let mut pause = PauseWatch::of(read, false, Duration::ZERO);
        let Reader::NotStarted(read) = pause.reader else {
            unreachable!("no thread before the first sample");
        };
        pause.reader = Reader::started(read, |_| Err(std::io::Error::other("no thread")));

        assert_eq!(sampled(&mut pause, Instant::now()), (true, vec![]));

        assert_eq!(was_read_on.try_recv(), Ok(std::thread::current().id()), "read before the sample returned");
    }
}
