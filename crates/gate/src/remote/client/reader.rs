//! The threads that read a call's output, and the lines they log, show and keep.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use gate_wire::stamp::{self, Tag, Unstamped};
use gate_wire::{is_cross_not_brought_back, is_work_folder_waiting_line};

use super::called::Echo;
use super::feed::{Capped, Filled, PutDial, RawSink, pushing};
use super::heard::{Heard, Progress, Protocol, ProtocolLines};
use super::watched::Feeding;
use super::{HEARTBEAT, PAUSE_STEP, RAW_CHUNK};
use crate::remote::channel;
use crate::remote::drain;
use crate::remote::git::last_update;
use crate::remote::watchdog::{self, LINE_CAP};

/// What a call's two readers share with each other and its watcher: what they heard, behind a lock no write is made
/// under, their progress, how much of the call's output they wrote to the log, and whether the call's end has come.
pub(super) struct Shared {
    pub(super) heard: Mutex<Heard>,
    pub(super) progress: Progress,
    /// The bytes of the call's output the readers have charged to the log, both streams together, and whether one of
    /// them has said that they passed the log cap: the line is said once, by whichever reader passed it first. A charge
    /// and its write are not one step, so a piece the other reader was cleared to write just before can land after
    /// the cut line: at most one piece per stream, and the log still holds no more than the cap of the call's output.
    logged: AtomicU64,
    log_cut: AtomicBool,
    /// Set once the watch has returned: the call ended, so a reader still going writes nothing more into what the
    /// fetch is about to remove.
    stopped: AtomicBool,
}

/// What a reader does with a piece of the call's output it charged to the log: write it, say once that the call's
/// output passed the log cap, or drop it, as every piece after that one.
#[derive(Debug, PartialEq, Eq)]
enum Logged {
    Write,
    Cut,
    Drop,
}

impl Shared {
    pub(super) fn new() -> Shared {
        Shared {
            heard: Mutex::new(Heard::default()),
            progress: Progress::new(),
            logged: AtomicU64::new(0),
            log_cut: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }

    /// As [`Shared::new`], for a call whose clocks wait for a logged line that is `line`, when given.
    pub(super) fn cut_from(line: Option<&str>) -> Shared {
        let mut shared = Shared::new();
        shared.progress.cut_from = line.map(str::to_owned);
        shared
    }

    /// Charges `bytes` more of the call's output to the log, whose cap is `cap`: [`Logged::Write`] while all the call's
    /// output charged so far fits, else [`Logged::Cut`] for the one charge, of either reader, that first passes it, and
    /// [`Logged::Drop`] for every other.
    fn charged(&self, bytes: usize, cap: u64) -> Logged {
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        // The update always gives a value, so it never fails; either way it hands back the sum before it.
        let before = self
            .logged
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |sum| Some(sum.saturating_add(bytes)))
            .unwrap_or_else(|sum| sum);
        if before.saturating_add(bytes) <= cap {
            Logged::Write
        } else if self.log_cut.swap(true, Ordering::AcqRel) {
            Logged::Drop
        } else {
            Logged::Cut
        }
    }

    /// Marks that the call has ended.
    pub(super) fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    /// Whether the call has ended.
    pub(super) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }
}

/// Writes `text`, line end and all, to `stream` in one write, and flushes it.
pub(super) fn say_on(mut stream: impl Write, text: &str) -> io::Result<()> {
    stream.write_all(text.as_bytes())?;
    stream.flush()
}

pub(super) fn held(heard: &Mutex<Heard>) -> MutexGuard<'_, Heard> {
    heard.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a reader takes a call's lines: where they go, whether a line past the cap stops it, the run's start marker and
/// refusal tags its lines are matched against, `None` for every call but the run call, and the most bytes of the
/// call's output its log gets.
#[derive(Clone)]
pub(super) struct Reading {
    pub(super) echo: Echo,
    pub(super) capped: bool,
    pub(super) lines: Option<Arc<ProtocolLines>>,
    pub(super) log_cap: u64,
}

impl Reading {
    /// The box's start marker, refusal tag, kill tag, adjusted line, peak commit line, CPU line, status line or
    /// no-back-commit line for the run that `line` is, of standard error when `error`; `None` for a line of standard output, any line of a
    /// call that is no run call, and any other line.
    fn protocol(&self, line: &str, error: bool) -> Option<Protocol> {
        self.lines.as_deref().filter(|_| error).and_then(|lines| lines.of(line))
    }

    /// The PC's line, under the box's stamp, for the box's checkout line of the run call that `line` is, of standard error
    /// when `error` ([`CheckoutSaid::said`](super::heard::CheckoutSaid::said)); `None` for a line of standard output,
    /// any line of a call that is no run
    /// call, a checkout line once `progress` has the run started, as no command can have said one before then, and any
    /// other line.
    fn checkout(&self, line: &str, error: bool, progress: &Progress) -> Option<String> {
        let checkout = self.lines.as_deref().filter(|_| error)?.checkout.as_ref()?;
        checkout.said(line).filter(|_| progress.started_at().is_none())
    }
}

/// The texts, without their stamps, of the lines the drain polls of one wait logged.
#[derive(Default)]
pub(super) struct PolledLines(Mutex<HashSet<String>>);

/// Whether the log is to get the line `text`, stamped or not: always when `polled` is `None`, a call of no drain poll,
/// else only the first time a poll of that wait says it.
pub(super) fn first_logged(polled: Option<&PolledLines>, text: &str) -> bool {
    polled.is_none_or(|polled| {
        let mut logged = polled.0.lock().unwrap_or_else(PoisonError::into_inner);
        logged.insert(stamp::unstamped(text.trim_end_matches('\n')).text.to_owned())
    })
}

/// A reader's own handle to the log, and, for a drain poll, what the polls of its wait logged.
struct CallLog {
    file: File,
    polled: Option<Arc<PolledLines>>,
}

impl CallLog {
    /// Writes `text`, a line with its line end or a piece of one, but a line an earlier poll of the wait logged.
    fn write(&mut self, text: &str) -> io::Result<()> {
        if !first_logged(self.polled.as_deref(), text) {
            return Ok(());
        }
        self.file.write_all(text.as_bytes())
    }
}

/// One stream's reader: standard error when `error`; how it takes the lines; its own handle to the log, `None` when
/// the lines stay out of it; the line read so far; and, while a line past the cap is passed on in pieces, that line's
/// first 64 KiB as text.
pub(super) struct Reader {
    error: bool,
    reading: Reading,
    log: Option<CallLog>,
    /// At most [`LINE_CAP`] bytes and a carriage return; while a long line is passed on, only the start of a
    /// character the last piece cut.
    pending: Vec<u8>,
    head: Option<String>,
    /// Whether the last piece this reader wrote to the log left its line open, so a cut line it writes next starts on a
    /// line of its own.
    log_open: bool,
}

impl Reader {
    pub(super) fn new(error: bool, reading: Reading, log: Option<File>) -> Reader {
        Reader {
            error,
            reading,
            log: log.map(|file| CallLog { file, polled: None }),
            pending: Vec::new(),
            head: None,
            log_open: false,
        }
    }

    /// The reader, for a drain poll leaving out of the log each line in `polled`, what the polls of its wait logged.
    pub(super) fn past(mut self, polled: Option<Arc<PolledLines>>) -> Reader {
        if let Some(log) = &mut self.log {
            log.polled = polled;
        }
        self
    }

    /// Takes `part`, the stream's next bytes up to its next line end and without it, which ends the line when `ended`.
    /// A line past the cap stops a capped reading, `false`; an uncapped one passes it on in pieces as they come.
    pub(super) fn take(&mut self, part: &[u8], ended: bool, shared: &Shared) -> bool {
        let Some(part) = self.after_updates(part) else {
            shared.progress.cut_too_long();
            return false;
        };
        if self.head.is_none() && self.pending.len() + part.len() <= LINE_CAP + 1 {
            self.pending.extend_from_slice(part);
            if ended {
                let bytes = std::mem::take(&mut self.pending);
                return self.line_ended(&bytes, shared);
            }
            return true;
        }
        if self.head.is_none() && self.reading.capped {
            shared.progress.cut_too_long();
            return false;
        }
        let mut piece = std::mem::take(&mut self.pending);
        piece.extend_from_slice(part);
        let first = self.head.is_none();
        if first {
            let start = String::from_utf8_lossy(piece.get(..LINE_CAP).unwrap_or(&piece));
            self.head = Some(watchdog::truncated(stamp::unstamped(&start).text).to_owned());
        }
        self.mark_line(shared);
        self.streamed(piece, ended, first, shared);
        true
    }

    /// Marks the call's progress for a line, or a piece of one, of a run call, whose bytes are not marked as they come
    /// ([`relay`]): the box's lines then mark it, its process lines excepted, so a command that only starts processes
    /// still stalls.
    fn mark_line(&self, shared: &Shared) {
        if self.marks_lines() {
            shared.progress.mark();
        }
    }

    /// Whether this reader marks the call's progress per line rather than per chunk read: a run call's does. A setup
    /// call's git progress ends its updates with a carriage return and no line feed, so its chunks mark it.
    fn marks_lines(&self) -> bool {
        self.reading.lines.as_deref().is_some_and(ProtocolLines::run_call)
    }

    /// The box's place or barrier line `line` is, of standard error, once the call's drain tag was heard and before
    /// any start marker: the two lines the box says after the tag ([`drain::line_of`]); `None` for any other line.
    fn drain_line(&self, line: &str, shared: &Shared) -> Option<Protocol> {
        if !self.error || self.reading.lines.is_none() {
            return None;
        }
        let heard = held(&shared.heard);
        if heard.drain.is_none() || heard.started {
            return None;
        }
        drain::line_of(line).map(Protocol::DrainLine)
    }

    /// `part` less what a git call's reading drops of its progress updates: at a carriage return that more bytes
    /// follow, the line read so far and the bytes up to it go, as [`last_update`] drops them, so only the last
    /// update counts against the cap. A carriage return at the end of `part` may start a line end, and waits. `None`
    /// when the update a carriage return ends is past the cap, however the pipe split it.
    fn after_updates<'p>(&mut self, part: &'p [u8]) -> Option<&'p [u8]> {
        if !matches!(self.reading.echo, Echo::Progress | Echo::Unlogged) || part.is_empty() {
            return Some(part);
        }
        // A carriage return that ended the last part ended its update too, so none of the line read so far is carried.
        let carried = if self.pending.last() == Some(&b'\r') { 0 } else { self.pending.len() };
        let followed = part.get(..part.len() - 1).unwrap_or_default();
        if let Some(at) = followed.iter().rposition(|byte| *byte == b'\r') {
            // The updates the part's carriage returns end, the first of them the one the line read so far started.
            let mut ended = followed.get(..at).unwrap_or_default().split(|byte| *byte == b'\r').map(<[u8]>::len);
            let first = ended.next().unwrap_or_default();
            if carried + first > LINE_CAP || ended.any(|length| length > LINE_CAP) {
                return None;
            }
            self.pending.clear();
            return part.get(at + 1..);
        }
        if carried == 0 {
            self.pending.clear();
        }
        Some(part)
    }

    /// The stream ended: the line read so far is its last.
    fn finish(&mut self, shared: &Shared) {
        let bytes = std::mem::take(&mut self.pending);
        if self.head.is_some() {
            self.streamed(bytes, true, false, shared);
        } else if !bytes.is_empty() {
            self.line_ended(&bytes, shared);
        }
    }

    /// A whole line, `bytes`, came: it is passed on and kept, unless it is past the cap of a capped reading, which
    /// stops, `false`. The box's heartbeat, start marker, refusal tag, kill tag, adjusted line, peak commit line, CPU
    /// line, status line and no-back-commit line, matched on the line as it came, are kept but never passed on. The box's checkout line,
    /// stamped and tagged `gat`, is never passed on either: the PC's line for it is passed on and kept in its place,
    /// under the box's stamp. Every other line is read once without its stamp: the log gets it as it came, stamped `gat`
    /// now when it came with none, and the console and what is kept get its text. A process line or a load line of the
    /// box's is logged alone ([`Self::logged_alone`]). The box's word that it waits for the work folder reaches the
    /// console even in a call whose lines are only logged ([`Self::lifted`]).
    fn line_ended(&mut self, bytes: &[u8], shared: &Shared) -> bool {
        if self.reading.capped && watchdog::too_long(bytes) {
            shared.progress.cut_too_long();
            return false;
        }
        let line = line_of(bytes, self.reading.echo);
        // Matched before any unstamping, so a command's own line, stamped by the box, never reads as one.
        // The box's checkout line is hidden, and the PC's line for it passed on and kept in its place.
        if let Some(said) = self.reading.checkout(&line, self.error, &shared.progress) {
            self.mark_line(shared);
            self.passed(&said, Some(stamp::unstamped(&said).text), true, shared);
            held(&shared.heard).record_checkout(&said);
            return true;
        }
        let protocol = self.reading.protocol(&line, self.error).or_else(|| self.drain_line(&line, shared));
        if protocol == Some(Protocol::Started) {
            shared.progress.mark_started();
        }
        if protocol.is_some() || (self.error && is_heartbeat(&line)) {
            self.mark_line(shared);
            held(&shared.heard).record(&line, self.error, protocol);
            return true;
        }
        let read = stamp::unstamped(&line);
        if self.logged_alone(&line, &read, shared) {
            return true;
        }
        self.mark_line(shared);
        self.passed(&logged_line(&line, read.tag), Some(read.text), true, shared);
        if self.lifted(&read) {
            self.shown(&format!("{}\n", read.text), shared);
        }
        // Only once the log has the line: a cut that follows it at once must still find it there.
        shared.progress.mark_logged(read.text);
        let mut heard = held(&shared.heard);
        heard.record(read.text, self.error, None);
        // Only the box's own stamp tells its line from a copy of it the command printed on the same stream.
        heard.cross_not_brought_back |= self.error && read.tag == Some(Tag::Gat) && is_cross_not_brought_back(read.text);
        true
    }

    /// Logs the line `line`, read as `read`, when it is one the box says for the log alone, a process line or a load
    /// line under its own `gat` tag: it is neither echoed nor kept. A load line marks the call's progress, as output does;
    /// a process line marks none. A load line is logged past the log cap too ([`Self::logged_uncharged`]); an attempt that
    /// ends before its command starts has its log rebuilt from the kept lines, so that builder's load and process lines go.
    /// `false` for any other line, which is left to the caller.
    fn logged_alone(&mut self, line: &str, read: &Unstamped<'_>, shared: &Shared) -> bool {
        if read.tag != Some(Tag::Gat) {
            return false;
        }
        let load = crate::load::is_load_line(read.text);
        if !load && !stamp::is_process_line(read.text) {
            return false;
        }
        if load {
            self.mark_line(shared);
            self.logged_uncharged(line, shared);
        } else {
            self.passed(line, None, true, shared);
        }
        true
    }

    /// Writes `line` and its line end to the log, neither charged to the log cap nor stopped by it: for the box's load
    /// lines, too few to unbound the log. A cut line ends with its own line end, so the line starts on its own.
    fn logged_uncharged(&mut self, line: &str, shared: &Shared) {
        if let Some(log) = &mut self.log
            && let Err(error) = log.write(&format!("{line}\n"))
        {
            held(&shared.heard).failed(format!("cannot write to the log: {error}"));
        }
    }

    /// Whether a call whose lines are only logged still shows the line `read`: the box's word that it waits for the work
    /// folder, on standard error, so the wait is not silent. Its tag is `gat`, or absent as every verb but the run says
    /// its lines.
    fn lifted(&self, read: &Unstamped<'_>) -> bool {
        self.reading.echo == Echo::LogOnly && self.error && matches!(read.tag, None | Some(Tag::Gat)) && is_work_folder_waiting_line(read.text)
    }

    /// Passes on `piece`, the next of a line past the cap, which ends it when `ended`; else the start of a character
    /// it cuts waits for the next piece. The `first` piece alone may carry the line's stamp: the log gets it as it
    /// came, stamped `gat` now when it came with none, and the console its text. The line's head is kept once it ends.
    fn streamed(&mut self, mut piece: Vec<u8>, ended: bool, first: bool, shared: &Shared) {
        let text = if ended {
            line_of(&piece, self.reading.echo)
        } else {
            let mut whole = watchdog::complete(&piece);
            // A carriage return may start the line end the next piece finishes: it waits for it.
            if whole > 0 && piece.get(whole - 1) == Some(&b'\r') {
                whole -= 1;
            }
            self.pending = piece.split_off(whole);
            String::from_utf8_lossy(&piece).into_owned()
        };
        if first {
            let read = stamp::unstamped(&text);
            self.passed(&logged_line(&text, read.tag), Some(read.text), ended, shared);
        } else {
            self.passed(&text, Some(&text), ended, shared);
        }
        if ended && let Some(head) = self.head.take() {
            held(&shared.heard).record(&head, self.error, None);
        }
    }

    /// Writes `logged`, with a line end when `end`, to the log unless the reading keeps it out or the call's output
    /// has passed the log cap, which the log is told once, its bytes as written counting toward the cap; and `shown`,
    /// when there is one, on its own stream when it echoes to the console, past the cap too; the first failure to is
    /// kept.
    fn passed(&mut self, logged: &str, shown: Option<&str>, end: bool, shared: &Shared) {
        let line_end = if end { "\n" } else { "" };
        if let Some(log) = &mut self.log {
            let said = format!("{logged}{line_end}");
            let written = match shared.charged(said.len(), self.reading.log_cap) {
                Logged::Write => {
                    self.log_open = !end;
                    log.write(&said)
                }
                Logged::Cut => {
                    let line = log_cut_line(self.reading.log_cap);
                    let line = if self.log_open { format!("\n{line}") } else { line };
                    log.write(&line)
                }
                Logged::Drop => Ok(()),
            };
            if let Err(error) = written {
                held(&shared.heard).failed(format!("cannot write to the log: {error}"));
            }
        }
        if let Some(shown) = shown
            && self.reading.echo == Echo::Console
        {
            self.shown(&format!("{shown}{line_end}"), shared);
        }
    }

    /// Writes `said` on the console stream this one stands for; a failure to is kept.
    fn shown(&self, said: &str, shared: &Shared) {
        let written = if self.error {
            say_on(io::stderr().lock(), said)
        } else {
            say_on(io::stdout().lock(), said)
        };
        if let Err(error) = written {
            held(&shared.heard).failed(format!("cannot say a line: {error}"));
        }
    }
}

/// `line` as the log gets it: as it came when it came stamped, its read `tag` given, else stamped now and tagged
/// `gat`, as a line of an older box or of a setup call comes.
fn logged_line(line: &str, tag: Option<Tag>) -> Cow<'_, str> {
    match tag {
        Some(_) => Cow::Borrowed(line),
        None => Cow::Owned(stamp::stamped(&stamp::now(), Tag::Gat, line)),
    }
}

/// The line the log of a call whose output passed the log cap `cap` gets, once, stamped and tagged `gat`, with its
/// line end.
fn log_cut_line(cap: u64) -> String {
    let text = format!("gate: the builder's output passed {}; the rest is not logged", watchdog::whole_size(cap));
    format!("{}\n", stamp::stamped(&stamp::now(), Tag::Gat, &text))
}

/// Reads `stream` on a thread of its own as [`relay`] does, then says so on `done`.
pub(super) fn relayed(stream: impl Read + Send + 'static, reader: Reader, shared: &Arc<Shared>, done: Sender<()>) {
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        relay(stream, reader, &shared);
        // A killed call's watcher stops listening once its drain is over: a reader that ends later has no one to tell.
        done.send(()).ok();
    });
}

/// Reads a call's `stdout`: copied raw into the sink when one is given and no data channel fills it, else as lines
/// through `reader`; and starts the data channel's thread, a pull's into the sink or a put's out of its archive, when
/// one is asked, the put's counting into `feeding`. The thread a fetch joins before it removes its archive, the raw
/// copy's or the channel's; `None` for a call with neither.
pub(super) fn out_relayed(
    stdout: impl Read + Send + 'static,
    (sink, channel, put): (Option<RawSink>, Option<channel::Dial>, Option<PutDial>),
    reader: Reader,
    (shared, feeding): (&Arc<Shared>, &Arc<Feeding>),
    done: &Sender<()>,
) -> Option<thread::JoinHandle<Option<channel::Dialled>>> {
    let Some(sink) = sink else {
        relayed(stdout, reader, shared, done.clone());
        return put.map(|put| pushing(put, Arc::clone(feeding), shared));
    };
    let capped = Capped {
        inner: sink.file,
        cap: sink.cap,
        shared: Arc::clone(shared),
        written: 0,
    };
    Some(match channel {
        // The archive comes over the channel: the call's standard output is read as lines, as any call's.
        Some(dial) => {
            relayed(stdout, reader, shared, done.clone());
            dialled(dial, capped, sink.shown, shared)
        }
        None => relayed_raw(stdout, capped, sink.shown, shared, done.clone()),
    })
}

/// Copies `stream` into `sink`, shown as `shown`, on a thread of its own as [`relay_raw`] does, then says so on `done`,
/// and hands the thread back, so the fetch can join it before it removes the archive the copy wrote to.
pub(super) fn relayed_raw(
    stream: impl Read + Send + 'static,
    mut sink: impl Write + Send + 'static,
    shown: String,
    shared: &Arc<Shared>,
    done: Sender<()>,
) -> thread::JoinHandle<Option<channel::Dialled>> {
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        relay_raw(stream, &mut sink, &shown, &shared);
        // Closed before the end is said: a retry removes the file and makes it anew, which an open handle would refuse.
        drop(sink);
        // A killed call's watcher stops listening once its drain is over: a reader that ends later has no one to tell.
        done.send(()).ok();
        None
    })
}

/// Fills `sink`, shown as `shown`, from the data channel `dial` on a thread of its own, once the call's standard error
/// said the box's port line ([`Heard::channel_port`]), and hands the thread back; it gives how the channel ended. Each
/// piece read, once written into the sink, marks the call's progress as a raw copy's chunk does ([`relay_raw`]), and so
/// do the connect and the proof exchange, so the stall watch covers a silent channel. The thread ends within a
/// [`channel::pulled`] slice of the call's end ([`Shared::stopped`]), the sink dropped and then the socket shut down and
/// closed before then; it is no reader of the call's streams, so it says nothing on their channel.
fn dialled(
    dial: channel::Dial,
    sink: impl Write + Send + 'static,
    shown: String,
    shared: &Arc<Shared>,
) -> thread::JoinHandle<Option<channel::Dialled>> {
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        let Some(port) = port_heard(&shared) else {
            return Some(channel::Dialled::NoPort);
        };
        // With no size from the box's run call, the PC cannot tell where the archive ends: it does not dial, and the
        // box's own `channel` refusal at its accept window sends the pull over ssh.
        let Some(size) = dial.size else {
            return Some(channel::Dialled::NoSize);
        };
        let mut fill = Filled {
            sink: Some(sink),
            shown,
            shared: &shared,
        };
        let ended = || shared.stopped();
        Some(channel::pulled(&dial.asked, (port, size, dial.fault), &mut fill, &ended))
    })
}

/// The port the box's line on the call's standard error names once it said it ([`Heard::channel_port`]); `None` once
/// the call ended first.
pub(super) fn port_heard(shared: &Shared) -> Option<u16> {
    loop {
        if let Some(port) = held(&shared.heard).channel_port {
            return Some(port);
        }
        if shared.stopped() {
            return None;
        }
        thread::sleep(PAUSE_STEP);
    }
}

/// Copies `stream` into `sink`, shown as `shown`, byte for byte until it ends, in chunks of at most [`RAW_CHUNK`]: no
/// line is read, so no length cuts it. Each chunk, once written into the sink, marks the call's progress, and marks that
/// the call wrote on standard output, so a call that sent a byte is past the banner, and a chunk whose write failed marks
/// nothing. A capped sink has counted the chunk by then: the count is added with `Release` and the mark stored with
/// `Release` after it, so the interrupt raised once [`Progress::heard_any`] reads the mark with `Acquire` finds the chunk
/// counted by [`Progress::received`], which reads with `Acquire` too. A read or a write that fails is the call's problem,
/// and ends the copy. No write is made under the lock the watcher could take.
pub(super) fn relay_raw(mut stream: impl Read, sink: &mut impl Write, shown: &str, shared: &Shared) {
    let mut buffer = vec![0_u8; RAW_CHUNK];
    loop {
        let read = match stream.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => read,
            Err(failure) if failure.kind() == io::ErrorKind::Interrupted => continue,
            Err(failure) => {
                held(&shared.heard).failed(format!("cannot read a call's output: {failure}"));
                return;
            }
        };
        if let Err(error) = sink.write_all(buffer.get(..read).unwrap_or_default()) {
            held(&shared.heard).failed(format!("cannot write {shown}: {error}"));
            return;
        }
        shared.progress.mark();
        held(&shared.heard).output_seen = true;
    }
}

/// Reads `stream` line by line through `reader` until it ends, or a capped reading meets a line past the cap, each
/// chunk that comes marking the call's progress, or for a run call each line but a process line ([`Reader::take`]);
/// each line without its line end, read as UTF-8 with U+FFFD for what is not. Neither a write nor a wait for one is
/// made under the lock the watcher could take.
pub(super) fn relay(stream: impl Read, mut reader: Reader, shared: &Shared) {
    let mut buffered = BufReader::new(stream);
    loop {
        let chunk = match buffered.fill_buf() {
            Ok([]) => {
                reader.finish(shared);
                return;
            }
            Ok(chunk) => chunk,
            Err(failure) => {
                held(&shared.heard).failed(format!("cannot read a call's output: {failure}"));
                return;
            }
        };
        if !reader.marks_lines() {
            shared.progress.mark();
        }
        let (part, used, ended) = match chunk.iter().position(|byte| *byte == b'\n') {
            Some(end) => (chunk.get(..end).unwrap_or(chunk), end + 1, true),
            None => (chunk, chunk.len(), false),
        };
        let going = reader.take(part, ended, shared);
        buffered.consume(used);
        if !going {
            return;
        }
    }
}

/// The line `bytes` holds, without its line end, as UTF-8 with U+FFFD for what is not; a progress line as its last
/// update shows it.
fn line_of(bytes: &[u8], echo: Echo) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text.strip_suffix('\n').unwrap_or(&text);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line = if echo == Echo::Progress { last_update(line) } else { line };
    line.to_owned()
}

/// The seconds `text` spells when it is exactly what the box's adjusted line carries: one or more digits, a point and
/// three digits, making a finite number of seconds; `None` for anything else, a whole part too long for a double
/// included.
pub(super) fn adjusted_seconds(text: &str) -> Option<f64> {
    let (whole, decimals) = text.split_once('.')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !(digits(whole) && decimals.len() == 3 && digits(decimals)) {
        return None;
    }
    text.parse::<f64>().ok().filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// The bytes `text` spells when it is exactly what the box's peak commit line carries: ASCII digits alone, at least one,
/// fitting an unsigned 64-bit count; `None` for anything else.
pub(super) fn peak_commit_bytes(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// The code `text` spells when it is exactly what the box's status line carries: one or more ASCII digits, no leading
/// zero but a lone `0`, fitting an unsigned 32-bit code; `None` for anything else.
pub(super) fn whole_code(text: &str) -> Option<u32> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
    digits.then(|| text.parse().ok()).flatten()
}

/// Whether `line` is exactly the box's heartbeat: its prefix and one or more digits.
pub(super) fn is_heartbeat(line: &str) -> bool {
    line.strip_prefix(HEARTBEAT)
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
}
