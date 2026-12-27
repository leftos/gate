//! Where the gate says its lines: each one written to stdout or stderr and flushed as it is said, so a waiting gate
//! can speak and a killed gate's lines survive. The gate's own lines are also notes for its log, each stamped when it
//! is said: written to the log as it is said while a [`LogWriter`] is attached, else held, in order, until one is
//! attached, a wait's line writes them ([`Console::wait`]) or a run appends them to the end of its log.

use std::io::{self, Write};
use std::sync::Arc;

use gate_wire::stamp::{self, Tag};

use crate::log::Log;
use crate::log_writer::LogWriter;

/// A note: the gate's own line as the log writes it, stamped and tagged as the gate's, and whether the log holds it.
pub(crate) struct Note {
    line: String,
    written: bool,
}

impl Note {
    /// A note the log does not hold yet.
    fn new(line: String) -> Note {
        Note { line, written: false }
    }

    /// The note as the log writes it: stamped when it was said, or by the box that said it, and tagged as the gate's.
    pub(crate) fn line(&self) -> String {
        self.line.clone()
    }
}

/// The gate's two output streams, the notes held since a run last took them, those a wait's line wrote to the log
/// among them, the log they are written to as they are said, when one is attached, and the log of a routed run whose
/// waits write theirs.
pub(crate) struct Console {
    stdout: io::Stdout,
    stderr: io::Stderr,
    notes: Vec<Note>,
    writer: Option<Arc<LogWriter>>,
    waits: Option<Log>,
}

impl Console {
    pub(crate) fn new() -> Console {
        Console {
            stdout: io::stdout(),
            stderr: io::stderr(),
            notes: Vec::new(),
            writer: None,
            waits: None,
        }
    }

    /// Has every later line of a wait ([`Console::wait`]) written to `log` as it is said, until
    /// [`Console::end_live_waits`].
    pub(crate) fn live_waits(&mut self, log: &Log) {
        self.waits = Some(Log::new(log.path()));
    }

    /// Holds a later wait's lines like any other note, as before [`Console::live_waits`].
    pub(crate) fn end_live_waits(&mut self) {
        self.waits = None;
    }

    /// Says `line`, one of a wait's, on stderr as [`Console::err`] does, then writes the log up to it
    /// ([`Console::write_waits`]).
    pub(crate) fn wait(&mut self, line: &str) {
        self.err(line);
        self.write_waits();
    }

    /// Gathers `line`, one of a wait's, as [`Console::note`] does, then writes the log up to it
    /// ([`Console::write_waits`]).
    pub(crate) fn wait_note(&mut self, line: &str) {
        self.note(line);
        self.write_waits();
    }

    /// Writes the held notes to the log of [`Console::live_waits`], when there is one. A log that cannot be appended to
    /// never fails a wait: its notes stay held for the next line or the run's end, which says why.
    fn write_waits(&mut self) {
        if let Some(log) = self.waits.take() {
            let _ = self.flush(&log);
            self.waits = Some(log);
        }
    }

    /// Appends to `log`, in one write and in the order they were said, the held notes it does not hold yet. They stay
    /// held, as written, so a log discarded later gets them again ([`Console::log_discarded`]).
    fn flush(&mut self, log: &Log) -> io::Result<()> {
        let unwritten: Vec<String> = self.notes.iter().filter(|note| !note.written).map(Note::line).collect();
        log.append(&unwritten)?;
        for note in &mut self.notes {
            note.written = true;
        }
        Ok(())
    }

    /// Has the next log get every held note, those written to the log just removed among them.
    pub(crate) fn log_discarded(&mut self) {
        for note in &mut self.notes {
            note.written = false;
        }
    }

    /// Says `line` on stdout, without gathering it: an answer, a marker line or a line of the log's tail.
    pub(crate) fn out(&mut self, line: &str) {
        write_line(&mut self.stdout.lock(), line);
    }

    /// Says the gate's own `line` on stdout, and gathers it as a note: the passed line.
    pub(crate) fn note_out(&mut self, line: &str) {
        self.out(line);
        self.gather(&[line]);
    }

    /// Says `line` on stderr, and gathers it as a note.
    pub(crate) fn err(&mut self, line: &str) {
        write_line(&mut self.stderr.lock(), line);
        self.gather(&[line]);
    }

    /// Gathers `line` as a note for the log without saying it on stdout or stderr.
    pub(crate) fn note(&mut self, line: &str) {
        self.gather(&[line]);
    }

    /// Gathers a line a routed attempt kept for the log, without saying it: one that carries the box's stamp, tagged
    /// `gat`, is logged as it is, so it stands on the box's clock; any other is a note said now.
    pub(crate) fn note_kept(&mut self, line: &str) {
        let read = stamp::unstamped(line);
        let (Some(_), Some(Tag::Gat)) = (read.stamp, read.tag) else {
            self.note(line);
            return;
        };
        if let Some(writer) = &self.writer
            && writer.gate(&[line.to_owned()])
        {
            return;
        }
        self.notes.push(Note::new(line.to_owned()));
    }

    /// Gathers `lines` as notes for the log, without saying them, written in one hold of the attached log so they
    /// stand together there: a kill's diagnostics, a load block.
    pub(crate) fn note_block(&mut self, lines: &[String]) {
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        self.gather(&lines);
    }

    /// Writes `lines` to the attached log in one hold, stamped there, or stamps them now and holds them when none is
    /// attached or it was closed.
    fn gather(&mut self, lines: &[&str]) {
        if let Some(writer) = &self.writer
            && writer.gate_now(lines)
        {
            return;
        }
        let at = stamp::now();
        self.notes.extend(lines.iter().map(|text| Note::new(stamp::stamped(&at, Tag::Gat, text))));
    }

    /// Writes the held notes the log does not hold yet to `writer` in order, each with the stamp of when it was said,
    /// then writes every later note to it as it is said, until [`Console::detach`]. Notes the writer does not take stay
    /// held.
    pub(crate) fn attach(&mut self, writer: &Arc<LogWriter>) {
        let notes = self.take_held();
        if !writer.gate(&notes.iter().map(Note::line).collect::<Vec<_>>()) {
            self.put_back_notes(notes);
        }
        self.writer = Some(Arc::clone(writer));
    }

    /// Holds every later note again, as before [`Console::attach`].
    pub(crate) fn detach(&mut self) {
        self.writer = None;
    }

    /// The texts of the notes held since the last take, in the order they were said.
    #[cfg(test)]
    pub(crate) fn take_notes(&mut self) -> Vec<String> {
        let notes = std::mem::take(&mut self.notes);
        notes.iter().map(|note| stamp::unstamped(&note.line).text.to_owned()).collect()
    }

    /// The notes held since the last take that the log does not hold yet, in the order they were said; the written ones
    /// are held no more.
    pub(crate) fn take_held(&mut self) -> Vec<Note> {
        let mut notes = std::mem::take(&mut self.notes);
        notes.retain(|note| !note.written);
        notes
    }

    /// Puts back `notes` a run took but could not write, before any gathered since, so the next take has them.
    pub(crate) fn put_back_notes(&mut self, mut notes: Vec<Note>) {
        notes.append(&mut self.notes);
        self.notes = notes;
    }
}

/// Where a reader of the state root says a problem line it meets: on stderr and in the log, through a [`Console`], or
/// kept in a list, as a routing decision keeps its figures' problems among its notes for the log.
pub(crate) trait Say {
    /// Says `line`, or keeps it.
    fn say(&mut self, line: &str);
}

impl Say for Console {
    fn say(&mut self, line: &str) {
        self.err(line);
    }
}

impl Say for Vec<String> {
    fn say(&mut self, line: &str) {
        self.push(line.to_owned());
    }
}

fn write_line(stream: &mut impl Write, line: &str) {
    // A write that fails leaves no stream to say so on; the status still carries the gate's answer.
    let _ = writeln!(stream, "{line}").and_then(|()| stream.flush());
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot write or read its files must fail loudly")]
mod tests {
    use std::fs;

    use gate_wire::stamp::{Tag, unstamped};

    use super::Console;
    use crate::log::Log;
    use crate::log_writer::LogWriter;

    /// The texts of the log at `log`, a line each.
    fn texts(log: &Log) -> Vec<String> {
        let text = fs::read_to_string(log.path()).expect("the log reads");
        text.lines().map(|line| unstamped(line).text.to_owned()).collect()
    }

    /// An empty folder of the test `name`'s own.
    fn folder(name: &str) -> std::path::PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-console-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the test folder can be made");
        folder
    }

    #[test]
    fn a_waits_line_is_in_the_log_as_it_is_said_after_the_notes_before_it_and_not_again_at_the_end() {
        let folder = folder("waits");
        let log = Log::new(&folder.join("out.log"));
        let mut console = Console::new();
        console.live_waits(&log);
        console.err("gate: before");
        assert!(!log.path().exists(), "a line of no wait is held");

        console.wait("gate: waiting");
        assert_eq!(texts(&log), ["gate: before", "gate: waiting"]);
        console.wait_note("gate: noted");
        assert_eq!(texts(&log), ["gate: before", "gate: waiting", "gate: noted"]);
        console.err("gate: after");
        log.finish(&mut console).expect("the log completes");

        assert_eq!(texts(&log), ["gate: before", "gate: waiting", "gate: noted", "gate: after"]);
        fs::remove_dir_all(&folder).expect("the test folder can be removed");
    }

    #[test]
    fn a_discarded_log_gets_the_written_notes_back_once() {
        let folder = folder("discard");
        let log = Log::new(&folder.join("out.log"));
        let mut console = Console::new();
        console.live_waits(&log);
        console.err("gate: before");
        console.wait("gate: waiting");

        log.discard().expect("the log can be removed");
        console.log_discarded();
        console.wait("gate: waiting again");
        log.finish(&mut console).expect("the log completes");

        assert_eq!(texts(&log), ["gate: before", "gate: waiting", "gate: waiting again"]);
        fs::remove_dir_all(&folder).expect("the test folder can be removed");
    }

    #[test]
    fn a_waits_lines_stay_held_while_the_log_cannot_be_appended_to() {
        let folder = folder("unwritable");
        // A folder where the log should be: no append can open it.
        let log = Log::new(&folder.join("out.log"));
        fs::create_dir(log.path()).expect("the folder can be made");
        let mut console = Console::new();
        console.live_waits(&log);
        console.wait("gate: waiting");
        fs::remove_dir(log.path()).expect("the folder can be removed");

        log.finish(&mut console).expect("the log completes");

        assert_eq!(texts(&log), ["gate: waiting"]);
        fs::remove_dir_all(&folder).expect("the test folder can be removed");
    }

    #[test]
    fn a_waits_line_outside_a_routed_run_is_held() {
        let mut console = Console::new();
        console.wait("gate: waiting");
        assert_eq!(console.take_notes(), ["gate: waiting"]);
    }

    #[test]
    fn a_note_is_gathered_in_order_with_the_lines_said() {
        let mut console = Console::new();
        console.err("gate: said first");
        console.note("gate: noted, not said");
        console.err("gate: said last");

        assert_eq!(console.take_notes(), ["gate: said first", "gate: noted, not said", "gate: said last"]);
        assert!(console.take_notes().is_empty(), "a take empties the notes");
    }

    #[test]
    fn a_held_note_keeps_the_stamp_of_when_it_was_said() {
        let mut console = Console::new();
        console.err("gate: first");

        let held = console.take_held();

        let line = held[0].line();
        let parts = unstamped(&line);
        assert_eq!((parts.tag, parts.text), (Some(Tag::Gat), "gate: first"), "{line}");
    }

    #[test]
    fn an_attached_console_writes_its_held_notes_then_each_new_one_until_detached() {
        let folder = crate::test_support::temp_dir().join(format!("gate-console-attach-{}", std::process::id()));
        fs::create_dir_all(&folder).expect("the test folder can be made");
        let path = folder.join("out.log");
        let _ = fs::remove_file(&path);
        let writer = LogWriter::open(&path).expect("the log opens");
        let mut console = Console::new();
        console.err("gate: held");

        console.attach(&writer);
        console.note("gate: live");
        console.note_block(&["gate: one".to_owned(), "gate: two".to_owned()]);
        writer.close();
        console.note("gate: after the close");
        console.detach();
        console.note("gate: detached");

        let text = String::from_utf8(fs::read(&path).expect("the log reads")).expect("the log is UTF-8");
        let texts: Vec<_> = text.lines().map(|line| unstamped(line).text.to_owned()).collect();
        assert_eq!(texts, ["gate: held", "gate: live", "gate: one", "gate: two"], "{text}");
        assert!(text.lines().all(|line| unstamped(line).tag == Some(Tag::Gat)), "{text}");
        assert_eq!(console.take_notes(), ["gate: after the close", "gate: detached"]);
        fs::remove_dir_all(&folder).expect("the test folder can be removed");
    }
}
