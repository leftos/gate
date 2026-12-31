//! What a call is fed on standard input, and the raw copy of what it sends back.

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::num::NonZeroU64;
use std::os::windows::fs::FileExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Instant;

use gate_args::BoxVerb;
use gate_win32::PipedConsole;

use super::called::Called;
use super::limits::Watch;
use super::reader::{Shared, held, port_heard};
use super::watched::Feeding;
use super::{Attempt, PAUSE_STEP};
use crate::remote::channel;
use crate::remote::launch::DRAIN;
use crate::remote::retry::SSH_FAILED;
use crate::remote::transport::Wire;

impl Attempt<'_, '_> {
    /// For a call that ended as `called` having reached the box's banner, not refused and not with ssh's 255, joins its
    /// `feeder`, given at most [`DRAIN`] to end, and notes in the log a write of its input that failed, naming the call's
    /// verb. A call that ended any of the other ways says why on its own lines, and its unread input is no news, so its
    /// feeder, whose write ends with the call's input pipe, is let go unread. A failed write never fails the call, whose
    /// own end stands; the note is a logged line, so a log it cannot be appended to fails the call as any logged line does.
    pub(super) fn fed_out(&mut self, feeder: Feeder, called: &Called) {
        // A call that ended before the banner ended with ssh's 255, so the status alone rules it out.
        let reached = called.status != SSH_FAILED && called.refusal().is_none();
        if !reached {
            return;
        }
        let deadline = Instant::now() + DRAIN;
        while !feeder.thread.is_finished() && Instant::now() < deadline {
            thread::sleep(PAUSE_STEP);
        }
        let verb = feeder.verb.as_str();
        if !feeder.thread.is_finished() {
            self.logged(&format!(
                "gate: the {verb} call's input was still being sent {} s after the call ended",
                DRAIN.as_secs()
            ));
            return;
        }
        match feeder.thread.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => self.logged(&format!("gate: the {verb} call's input was not sent: {error}")),
            Err(_) => self.logged(&format!("gate: the {verb} call's input feeder panicked")),
        }
    }

    /// Gives the raw copy's reader `raw` the rest of its [`DRAIN`] to end, when the call's own end did not already
    /// drain it (`drained`, never so for a data channel's thread, which says no drain), joins it, and says, naming it as
    /// `joined` does, a thread that panicked or one that has not ended by then. The sink has already been made to stop writing, so nothing more
    /// goes into the archive the fetch is about to remove.
    /// How the data channel the thread fed the sink from ended, for a channel's thread; `None` for a raw copy, and for a
    /// thread that panicked or did not end.
    pub(super) fn ended_raw(
        &mut self,
        (raw, joined): (thread::JoinHandle<Option<channel::Dialled>>, &str),
        drained: bool,
    ) -> Option<channel::Dialled> {
        let deadline = if drained { Instant::now() } else { Instant::now() + DRAIN };
        while !raw.is_finished() && Instant::now() < deadline {
            thread::sleep(PAUSE_STEP);
        }
        if raw.is_finished() {
            if let Ok(dialled) = raw.join() {
                dialled
            } else {
                self.logged(&format!("gate: {joined} panicked"));
                None
            }
        } else {
            self.logged(&format!("gate: {joined} did not end within {} s", DRAIN.as_secs()));
            None
        }
    }
}

/// The archive a put feeds: the open file, its packed `length`, and its `sha256` when the put may go over the builder's
/// data channel; `None` keeps it on ssh.
#[derive(Clone, Copy)]
pub(in crate::remote) struct Sent<'f> {
    pub(in crate::remote) file: &'f File,
    pub(in crate::remote) length: u64,
    pub(in crate::remote) sha256: Option<&'f [u8; 32]>,
}

/// What a put's data channel sends: the channel and what the request declares of the archive, and the archive as
/// this attempt reads it.
pub(super) struct PutDial {
    pub(super) put: channel::Put,
    pub(super) archive: Archived,
}

/// What a call of `gate box` is fed on its standard input, `input`, and the `verb` of the call, which the line saying
/// it could not be sent names.
pub(super) struct Fed {
    pub(super) verb: BoxVerb,
    pub(super) input: Input,
}

/// What a call of `gate box` is fed: a text alone, or a text and then a file to its end, the inputs' put's request,
/// manifest and archive.
pub(in crate::remote) enum Input {
    Text(Arc<str>),
    Streamed(Arc<str>, Archived),
}

/// The inputs archive as one put attempt reads it: a handle on the held file, read by positional reads at an offset of
/// this reader's own, so the position the handle shares with its clones, which a feeder of an earlier attempt may still
/// move, never moves this one; up to the packed `length`.
pub(in crate::remote) struct Archived {
    file: File,
    offset: u64,
    length: u64,
}

impl Archived {
    /// The first `length` bytes of `file`, read from its start.
    pub(in crate::remote) fn new(file: File, length: u64) -> Archived {
        Archived { file, offset: 0, length }
    }
}

impl Read for Archived {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = usize::try_from(self.length.saturating_sub(self.offset)).unwrap_or(usize::MAX);
        let most = left.min(buffer.len());
        let Some(into) = buffer.get_mut(..most).filter(|into| !into.is_empty()) else {
            return Ok(0);
        };
        let read = self.file.seek_read(into, self.offset)?;
        self.offset += read as u64;
        Ok(read)
    }
}

/// The bytes a feeder writes to a call's standard input at a time.
const FEED_BUFFER: usize = 64 * 1024;

/// The thread feeding a call of `gate box` the `verb` its input, which gives back how the write went.
pub(super) struct Feeder {
    verb: BoxVerb,
    thread: thread::JoinHandle<io::Result<()>>,
}

/// What one call of `gate box` alone gives it: what is fed on its standard input, the request ([`payload::input`](crate::remote::payload::input))
/// every call carries; the run call the run's nonce and a compressed connection, a preflight, inputs or LFS call the
/// nonce its word carries, which its refusal tags name, the outputs call the sink its standard output is copied to
/// raw; none of them, and a plain connection, for any other call.
pub(super) struct CallOnly {
    pub(super) input: Input,
    pub(super) nonce: Option<Arc<str>>,
    pub(super) tag_nonce: Option<Arc<str>>,
    pub(super) sink: Option<RawSink>,
    pub(super) wire: Wire,
    /// The data channel the outputs call's archive comes over instead of its standard output, when it asks for one.
    pub(super) channel: Option<channel::Dial>,
    /// The data channel a put's archive goes over instead of its standard input, when it asks for one.
    pub(super) put: Option<PutDial>,
}

impl CallOnly {
    /// A call fed `input` alone, over a plain connection.
    pub(super) fn plain(input: Arc<str>) -> CallOnly {
        CallOnly {
            input: Input::Text(input),
            nonce: None,
            tag_nonce: None,
            sink: None,
            wire: Wire::Plain,
            channel: None,
            put: None,
        }
    }
}

/// Where a call's standard output is copied raw, byte for byte, rather than read as lines: the outputs call's archive
/// file, its path as the line saying it cannot be written shows it, and the most bytes the copy may write into it.
pub(in crate::remote) struct RawSink {
    pub(in crate::remote) file: File,
    pub(in crate::remote) shown: String,
    pub(in crate::remote) cap: NonZeroU64,
}

/// The sink a raw copy writes through: the archive's file and the cap it may write, with the call's progress to raise
/// the passed flag on. Past the cap no further byte reaches the file, and the copy reports no failure, so it ends with
/// its stream rather than on a write error; the watch cuts the call for the flag. Once the call's end has come, nothing
/// more is written either: the archive is about to be removed.
pub(super) struct Capped<W: Write> {
    pub(super) inner: W,
    pub(super) cap: NonZeroU64,
    pub(super) shared: Arc<Shared>,
    pub(super) written: u64,
}

impl<W: Write> Write for Capped<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.shared.stopped() {
            return Ok(buffer.len());
        }
        let room = self.cap.get().saturating_sub(self.written);
        if room == 0 {
            self.shared.progress.cap_passed(self.cap.get());
            return Ok(buffer.len());
        }
        let taken = usize::try_from(room).unwrap_or(usize::MAX).min(buffer.len());
        let written = self.inner.write(buffer.get(..taken).unwrap_or(buffer))?;
        self.written += written as u64;
        self.shared.progress.took(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A writer that adds each byte it writes through to `sent`, which the watch reads as the put's progress.
pub(super) struct Counted<'s, W: Write> {
    pub(super) inner: W,
    pub(super) sent: &'s AtomicU64,
}

impl<W: Write> Write for Counted<'_, W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.sent.fetch_add(written as u64, Ordering::Relaxed);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Writes what `fed` gives to a call's `stdin` on a thread of its own, through a [`FEED_BUFFER`] buffer, each byte that
/// reaches it counted in `feeding`, then closes it and, when it `finishes` the call's feeding, marks `feeding`
/// finished, which a put over a data channel leaves to its channel; the thread gives back how the write went, which
/// [`Attempt::fed_out`] reads once the call has ended.
pub(super) fn fed(stdin: File, fed: Fed, (feeding, finishes): (Arc<Feeding>, bool)) -> Feeder {
    let Fed { verb, input } = fed;
    let thread = thread::spawn(move || {
        let mut stdin = feeder_writer(stdin, &feeding.sent);
        let written = fed_with(&mut stdin, input);
        drop(stdin);
        if finishes {
            feeding.finished.store(true, Ordering::Release);
        }
        written
    });
    Feeder { verb, thread }
}

/// The writer a feeder writes a call's input through to `inner`: a [`FEED_BUFFER`] buffer over a count, in `sent`, of
/// each byte that reaches `inner`.
pub(super) fn feeder_writer<W: Write>(inner: W, sent: &AtomicU64) -> BufWriter<Counted<'_, W>> {
    BufWriter::with_capacity(FEED_BUFFER, Counted { inner, sent })
}

/// Writes `input` to `stdin` and flushes it: its text, and then the file it streams, to its packed length or until the box closes it.
pub(super) fn fed_with(stdin: &mut impl Write, input: Input) -> io::Result<()> {
    match input {
        Input::Text(text) => {
            stdin.write_all(text.as_bytes())?;
            stdin.flush()
        }
        Input::Streamed(head, mut file) => {
            // The head reaches the pipe before the archive does, so a pipe closed during it is the failure it is.
            stdin.write_all(head.as_bytes())?;
            stdin.flush()?;
            // A box that refuses before it reads the file closes its input early: the write ends there, and the
            // call's own status and output say how it went.
            match io::copy(&mut file, stdin).and_then(|_| stdin.flush()) {
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
                copied => copied,
            }
        }
    }
}

/// The console a call watched as `watch` is created on: this process's, whose Ctrl+C reaches it too, for every call a
/// Ctrl+C ends; a hidden one of its own for a bounded call, the `stop` or the `boot`, so that a second Ctrl+C cannot
/// end it. ssh in batch mode reads nothing from a console.
pub(super) fn console_of(watch: Watch) -> PipedConsole {
    if watch.interruptible() {
        PipedConsole::Attached
    } else {
        PipedConsole::Hidden
    }
}

/// Sends a put's archive over the data channel `dial` on a thread of its own, once the call's standard error said the
/// box's port line, and hands the thread back; it gives how the channel ended. The connect and the proof exchange
/// mark the call's progress, each piece written counts into `feeding` as a feeder's write does, and the archive's last
/// byte written marks `feeding` finished, as a feeder's close does, so the stall watch covers a silent channel up to
/// then and the wait for the box's ack and verdict after it falls to the transfer ceiling, as the ssh put's does. The thread ends within a
/// [`channel::pushed`] slice of the call's end ([`Shared::stopped`]), the socket shut down and closed before then; it is
/// no reader of the call's streams, so it says nothing on their channel.
pub(super) fn pushing(dial: PutDial, feeding: Arc<Feeding>, shared: &Arc<Shared>) -> thread::JoinHandle<Option<channel::Dialled>> {
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        let Some(port) = port_heard(&shared) else {
            return Some(channel::Dialled::NoPort);
        };
        let PutDial { put, mut archive } = dial;
        let mut feed = Pushing {
            feeding: &feeding,
            shared: &shared,
        };
        let ended = || shared.stopped();
        Some(channel::pushed(&put, port, &mut archive, &mut feed, &ended))
    })
}

/// What a put's data channel tells the call it belongs to: its feeding, which the stall watch reads for a put, and its
/// shared state, whose progress the exchange's steps mark.
struct Pushing<'s> {
    feeding: &'s Feeding,
    shared: &'s Shared,
}

impl channel::Feed for Pushing<'_> {
    fn mark(&mut self) {
        self.shared.progress.mark();
    }

    fn sent(&mut self, bytes: u64) {
        self.feeding.sent.fetch_add(bytes, Ordering::Relaxed);
    }

    fn finished(&mut self) {
        self.feeding.finished.store(true, Ordering::Release);
    }
}

/// The sink a data channel's thread fills, shown as `shown`, with the call's `shared` state whose progress each step
/// marks; the sink is dropped, closing the archive's file, once the pull ends, before the connection is shut down.
pub(super) struct Filled<'s, W> {
    pub(super) sink: Option<W>,
    pub(super) shown: String,
    pub(super) shared: &'s Shared,
}

impl<W: Write> channel::Fill for Filled<'_, W> {
    fn chunk(&mut self, bytes: &[u8]) -> Result<(), String> {
        let Some(sink) = self.sink.as_mut() else {
            return Err(format!("{} was closed before the pull ended", self.shown));
        };
        sink.write_all(bytes).map_err(|error| format!("cannot write {}: {error}", self.shown))?;
        self.shared.progress.mark();
        held(&self.shared.heard).output_seen = true;
        Ok(())
    }

    fn mark(&mut self) {
        self.shared.progress.mark();
    }

    fn close(&mut self) {
        drop(self.sink.take());
    }
}
