//! Raw copies, the channel, the feeder, and the pull of the outputs.

use super::*;

#[test]
fn a_raw_copy_passes_binary_whole_and_marks_progress_and_output_per_chunk() {
    // No line end, and bytes no UTF-8 reading would keep: the zstd magic, NUL, a carriage return, 0x80 and 0xff.
    let pattern = [0x28_u8, 0xb5, 0x2f, 0xfd, 0, b'\r', 0x80, 0xff];
    let binary = |length: usize| -> Vec<u8> { pattern.iter().copied().cycle().take(length).collect() };
    let chunks = [binary(64 * 1024), binary(40_000), binary(1_234)];
    let whole = chunks.concat();
    assert!(whole.len() > 64 * 1024 && !whole.contains(&b'\n'), "past a line's cap, with no line end");
    let shared = Shared::new();
    shared.progress.last_byte.store(UNMARKED, Ordering::Relaxed);
    let mut stream = Chunks {
        left: chunks.into_iter().collect(),
        shared: &shared,
        seen: Vec::new(),
    };
    let mut sink = Vec::new();

    relay_raw(&mut stream, &mut sink, "the archive", &shared);

    assert_eq!(sink, whole, "every byte, in order, none cut");
    let before_any_byte = (false, false);
    let after_a_chunk = (true, true);
    assert_eq!(stream.seen, [before_any_byte, after_a_chunk, after_a_chunk, after_a_chunk]);
    assert!(!shared.progress.too_long(), "no line is read, so no cap cuts it");
    assert_eq!(held(&shared.heard).problem, None);
}

/// A sink that, once dropped, waits a while before it marks itself closed: an end said before the drop is seen
/// before the mark.
struct SlowToClose(Arc<AtomicBool>);

impl Write for SlowToClose {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for SlowToClose {
    fn drop(&mut self) {
        thread::sleep(Duration::from_millis(200));
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A sink that takes `room` bytes, then fails every write.
struct Full {
    room: usize,
}

impl Write for Full {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.room == 0 {
            return Err(io::Error::other("the disk is full"));
        }
        let taken = bytes.len().min(self.room);
        self.room -= taken;
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A retry's make removes the file the first attempt wrote: a handle still open would leave its name pending
/// deletion, and the new file could not be made.
#[test]
fn a_raw_copy_closes_its_sink_before_it_says_it_ended() {
    let closed = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared::new());
    let (done, ended) = mpsc::channel();

    let raw = relayed_raw(
        &b"archive bytes"[..],
        SlowToClose(Arc::clone(&closed)),
        "the archive".to_owned(),
        &shared,
        done,
    );

    ended.recv().expect("the copy says it ended");
    assert!(closed.load(Ordering::SeqCst), "the sink was closed first");
    raw.join().expect("the copy's thread ended");
}

/// A sink that records what it is written, so a copy's bytes can be checked once its thread has ended.
struct Recording(Arc<Mutex<Vec<u8>>>);

impl Write for Recording {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("the sink is not poisoned").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A sink that notes, at each write, whether the call's progress was marked already and whether the call counts as
/// having written on standard output.
struct MarkedAtWrite<'s> {
    shared: &'s Shared,
    seen: Vec<(bool, bool)>,
}

impl Write for MarkedAtWrite<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let output_seen = held(&self.shared.heard).output_seen;
        self.seen.push((self.shared.progress.heard_any(), output_seen));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A raw copy marks a chunk only once it is written into the sink, which counts it, so the interrupt raised at the
/// call's first mark finds that chunk counted.
#[test]
fn a_raw_copy_marks_a_chunk_only_once_it_is_written() {
    let shared = Shared::new();
    let mut sink = MarkedAtWrite {
        shared: &shared,
        seen: Vec::new(),
    };

    relay_raw(&b"archive bytes"[..], &mut sink, "the archive", &shared);

    assert_eq!(sink.seen, [(false, false)], "the one chunk is written before any mark");
    assert!(shared.progress.heard_any(), "then marked");
    assert!(
        held(&shared.heard).output_seen,
        "and the call counts as having written on standard output"
    );
}

/// The raw copy hands back the thread that writes the archive, so the fetch can join it within the drain before the
/// archive it wrote to is removed.
#[test]
fn a_raw_copy_hands_back_its_reader_thread_to_be_joined() {
    let shared = Arc::new(Shared::new());
    let (done, ended) = mpsc::channel();
    let written = Arc::new(Mutex::new(Vec::new()));

    let raw = relayed_raw(
        &b"archive bytes"[..],
        Recording(Arc::clone(&written)),
        "the archive".to_owned(),
        &shared,
        done,
    );

    ended.recv().expect("the copy says it ended");
    raw.join().expect("the copy's thread ended without panicking");
    assert_eq!(&*written.lock().expect("the sink is not poisoned"), b"archive bytes");
}

#[test]
fn a_raw_copy_whose_sink_fails_says_why_and_ends() {
    let shared = Arc::new(Shared::new());
    let (done, ended) = mpsc::channel();

    let raw = relayed_raw(
        Cursor::new(vec![0x28_u8; 200_000]),
        Full { room: 70_000 },
        "the archive".to_owned(),
        &shared,
        done,
    );

    ended.recv().expect("the copy says it ended");
    raw.join().expect("the copy's thread ended");
    let problem = held(&shared.heard).problem.clone();
    assert_eq!(problem.as_deref(), Some("cannot write the archive: the disk is full"));
}

/// The raw copy writes no byte past its cap, raises the call's passed flag rather than failing the write, and ends.
#[test]
fn a_raw_copy_past_its_cap_writes_no_further_byte_and_raises_the_call_s_flag() {
    let cap = NonZeroU64::new(1_000).expect("the cap is above 0");
    let room = usize::try_from(cap.get()).expect("the cap fits a usize");
    let shared = Arc::new(Shared::new());
    let mut stream = Cursor::new(vec![b'x'; 3 * room]);
    let mut sink = Capped {
        inner: Vec::new(),
        cap,
        shared: Arc::clone(&shared),
        written: 0,
    };

    relay_raw(&mut stream, &mut sink, "the archive", &shared);

    assert_eq!(sink.inner.len(), room, "no byte past the cap is written");
    assert_eq!(shared.progress.passed(), Some(cap.get()), "the cap is raised on the call's progress");
    assert_eq!(shared.progress.raised().cut(), Some(Cut::ArchiveTooBig(cap.get())));
    assert_eq!(held(&shared.heard).problem, None, "the cap is no write failure");
}

/// A stream of exactly the cap is not past it: every byte is written and no flag is raised.
#[test]
fn a_raw_copy_of_exactly_its_cap_writes_all_of_it_and_raises_nothing() {
    let cap = NonZeroU64::new(1_000).expect("the cap is above 0");
    let room = usize::try_from(cap.get()).expect("the cap fits a usize");
    let shared = Arc::new(Shared::new());
    let mut stream = Cursor::new(vec![b'x'; room]);
    let mut sink = Capped {
        inner: Vec::new(),
        cap,
        shared: Arc::clone(&shared),
        written: 0,
    };

    relay_raw(&mut stream, &mut sink, "the archive", &shared);

    assert_eq!(sink.inner.len(), room, "the cap's own bytes all reach the archive");
    assert_eq!(shared.progress.passed(), None, "at the cap is not past it");
    assert_eq!(shared.progress.raised().cut(), None);
}

/// One byte past the cap is past it: the cap's bytes reach the archive, no more do, and the flag is raised.
#[test]
fn a_raw_copy_one_byte_past_its_cap_writes_the_cap_and_raises_the_flag() {
    let cap = NonZeroU64::new(1_000).expect("the cap is above 0");
    let room = usize::try_from(cap.get()).expect("the cap fits a usize");
    let shared = Arc::new(Shared::new());
    let mut stream = Cursor::new(vec![b'x'; room + 1]);
    let mut sink = Capped {
        inner: Vec::new(),
        cap,
        shared: Arc::clone(&shared),
        written: 0,
    };

    relay_raw(&mut stream, &mut sink, "the archive", &shared);

    assert_eq!(sink.inner.len(), room, "the byte past the cap does not reach the archive");
    assert_eq!(shared.progress.passed(), Some(cap.get()), "the cap is raised on the call's progress");
    assert_eq!(shared.progress.raised().cut(), Some(Cut::ArchiveTooBig(cap.get())));
}

/// Once the call has ended, the copy writes nothing more into the archive the fetch is about to remove.
#[test]
fn a_raw_copy_of_a_call_that_has_stopped_writes_nothing() {
    let cap = NonZeroU64::new(1_000).expect("the cap is above 0");
    let shared = Arc::new(Shared::new());
    let mut stream = Cursor::new(vec![b'x'; 500]);
    let mut sink = Capped {
        inner: Vec::new(),
        cap,
        shared: Arc::clone(&shared),
        written: 0,
    };
    shared.stop();

    relay_raw(&mut stream, &mut sink, "the archive", &shared);

    assert_eq!(sink.inner.len(), 0, "nothing is written into an archive the fetch is about to remove");
    assert_eq!(shared.progress.passed(), None, "the cap is not raised by a copy that writes nothing");
    assert_eq!(held(&shared.heard).problem, None, "and it is no write failure");
    assert_eq!(shared.progress.received(), 0, "a copy that writes nothing counts nothing");
}

/// The call's progress counts the bytes the copy wrote into the archive, and none it kept out past the cap.
#[test]
fn a_raw_copy_counts_the_bytes_it_wrote_into_its_sink() {
    let cap = NonZeroU64::new(1_000).expect("the cap is above 0");
    let shared = Arc::new(Shared::new());
    let mut sink = Capped {
        inner: Vec::new(),
        cap,
        shared: Arc::clone(&shared),
        written: 0,
    };

    relay_raw(&mut Cursor::new(vec![b'x'; 100]), &mut sink, "the archive", &shared);
    let under = shared.progress.received();
    relay_raw(&mut Cursor::new(vec![b'x'; 3_000]), &mut sink, "the archive", &shared);

    assert_eq!(under, 100, "every byte under the cap is counted");
    assert_eq!(shared.progress.received(), cap.get(), "no byte past the cap is counted");
}

/// An outputs call the watchdog stopped once its raw copy had written 100 bytes into the archive says them, with
/// the seconds the call ran and the rate over them.
#[test]
fn an_outputs_call_the_watchdog_stopped_says_what_its_copy_had_written() {
    let log = unwritten_log();
    let mut given = call(&log);
    given.interrupt = None;
    let transport = nowhere();
    let mut attempt = attempt(&given, &transport);
    let archive = outputs::Archive::new(
        Path::new(r"C:\gate-client-tests-no-such-folder"),
        PathBuf::from(r"C:\gate-client-tests-no-such-folder\app.tar.zst"),
    );
    let mut stalled = ended_with(KILLED, "");
    stalled.cut = Some(Cut::Silent(Duration::from_millis(300)));
    stalled.received = Some(Received {
        bytes: 100,
        after: Duration::from_millis(2_500),
    });

    let end = outputs::judged(
        &mut attempt,
        (&archive, outputs::Bringing::Outputs),
        (&stalled, false),
        End::Status(0),
        false,
    );

    assert!(matches!(end, End::Killed), "{end:?}");
    assert_eq!(
        attempt.lines,
        [
            "gate: STALLED: no output or remote CPU for 1 s",
            "gate: remote outputs not brought back: the fetch was stopped by the watchdog after 100 B in 2 s (50 B/s)"
        ]
    );
}

/// A Ctrl+C come before the outputs call leaves no figure of an earlier raw copy (an inputs or LFS diff) as the pull's:
/// the call makes nothing, and the pull has received nothing.
#[test]
fn an_outputs_call_a_ctrl_c_ends_before_it_starts_has_received_nothing() {
    let log = unwritten_log();
    let given = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&given, &transport);
    attempt.pulled_bytes = 300_000;
    attempt.pulled_last = Some(Instant::now());
    let mut archive = outputs::Archive::new(
        Path::new(r"C:\gate-client-tests-no-such-folder"),
        PathBuf::from(r"C:\gate-client-tests-no-such-folder\app.tar.zst"),
    );
    let pull = super::Pull {
        cut_wait: None,
        bringing: outputs::Bringing::Outputs,
        total: None,
        started: Instant::now(),
    };

    let called = attempt.outputs_call(&location(), "app.tar.zst", &mut archive, Watch::Fetch(Limits::for_tests(), None), pull);

    assert!(matches!(called, Err(End::Interrupted)), "the raised Ctrl+C ends it");
    assert_eq!(attempt.pulled_bytes, 0, "no earlier call's bytes");
    assert_eq!(attempt.pulled_last, None, "no earlier call's last byte");
}

/// What came over a refused data channel counts once in the pull's total, whether the ssh fallback ended before its
/// watch ran, leaving the figure alone, or after, setting it to the ssh call's own.
#[test]
fn the_channel_s_bytes_count_once_in_the_pull_whatever_way_the_ssh_fallback_ends() {
    let log = unwritten_log();
    let given = call(&log);
    let transport = nowhere();
    let mut attempt = attempt(&given, &transport);

    attempt.pulled_bytes = 300;
    attempt.counted_with_channel(|_| ());
    assert_eq!(attempt.pulled_bytes, 300, "a fallback that ended before its watch adds nothing");

    attempt.pulled_bytes = 300;
    attempt.counted_with_channel(|attempt| attempt.pulled_bytes = 4096);
    assert_eq!(attempt.pulled_bytes, 4396, "the channel's bytes and the ssh call's");
}

/// An outputs call refused by the box's `channel` tag whose PC side ended as `channel`, the box having said
/// `box_why` on its not-completed line, or nothing.
fn channel_refused_with(channel: super::channel::Dialled, box_why: Option<&str>) -> Called {
    let mut called = Called::exited_for_tests(0);
    called.channel = Some(channel);
    called.lines = box_why.map(gate_wire::channel_not_completed_line).into_iter().collect();
    called
}

/// The not-used reason takes the PC's own failure first, then a missing size, then the box's text, then a channel
/// that did not end, then that the box did not complete it; a PC side the call's end stopped has no reason of its own.
#[test]
fn a_refused_channel_s_reason_ranks_the_pc_s_failure_the_size_the_box_s_text_and_a_channel_that_did_not_end() {
    use super::channel::Dialled;

    let box_why = Some("no connection from the PC within 10000 ms");
    let why = |channel, said| super::channel_why(&channel_refused_with(channel, said));
    assert_eq!(why(Dialled::Failed("the PC's own".to_owned()), box_why), "the PC's own");
    assert_eq!(why(Dialled::NoSize, box_why), "the box said no archive size");
    assert_eq!(why(Dialled::CallEnded, box_why), "no connection from the PC within 10000 ms");
    assert_eq!(why(Dialled::NotEnded, box_why), "no connection from the PC within 10000 ms");
    assert_eq!(why(Dialled::NoPort, box_why), "no connection from the PC within 10000 ms");
    assert_eq!(why(Dialled::NotEnded, None), "the channel did not end");
    assert_eq!(why(Dialled::CallEnded, None), "the box did not complete it");
}

/// The box's data channel line is taken only whole, for this call's nonce, with the port as a number is written.
#[test]
fn the_channel_port_line_is_taken_only_whole_without_a_leading_zero() {
    let nonce = "0123456789abcdef0123456789abcdef";
    let lines = super::ProtocolLines::tags(nonce);
    assert_eq!(lines.channel_port(&gate_wire::channel_line(nonce, 47100)), Some(47100));
    assert_eq!(lines.channel_port(&gate_wire::channel_line(nonce, 0)), Some(0));
    let prefix = gate_wire::channel_prefix(nonce);
    for refused in ["047100", "00", "", "70000", "47100 ", "4710x"] {
        assert_eq!(lines.channel_port(&format!("{prefix}{refused}")), None, "{refused:?}");
    }
    let other = gate_wire::channel_line("fedcba9876543210fedcba9876543210", 47100);
    assert_eq!(lines.channel_port(&other), None, "another call's line");
}

/// A pull says each progress period once across its calls: the call made again after one that said period 1 finds
/// no line due at the same elapsed time.
#[test]
fn a_call_made_again_says_no_progress_period_an_earlier_call_of_the_pull_said() {
    let log = Path::new(r"C:\no-such-log.log");
    let given = call(log);
    let transport = nowhere();
    let mut attempt = attempt(&given, &transport);
    attempt.outputs_progress = Duration::from_secs(1);
    attempt.pulling = Some(super::Pull {
        cut_wait: None,
        bringing: outputs::Bringing::Outputs,
        total: None,
        started: Instant::now(),
    });
    let past_period_1 = Duration::from_millis(1_500);

    let first = attempt.pull_watch().expect("an outputs call watches its pull").due(past_period_1);
    let again = attempt.pull_watch().expect("so does the call made again").due(past_period_1);

    assert_eq!([first, again], [true, false], "period 1 is said once across the pull's calls");
}

#[test]
fn a_put_is_cut_as_silent_only_once_its_feeder_stops_writing() {
    let second = Duration::from_secs(1);
    let begun = Instant::now();
    let limits = Limits {
        started: begun,
        stall: 10 * second,
        command: 60 * second,
        backstop: 360 * second,
        transfer: 1800 * second,
        bound: 30 * second,
        transfer_from: None,
    };
    let put = Watch::Put(limits);
    let mut sending = super::Sending::new(begun);
    // Its output says nothing the whole time; only the bytes its feeder wrote tell a live put from a dead one.
    for look in 1..=60_u32 {
        let now = begun + look * 5 * second;
        let quiet = sending.quiet(u64::from(look) * 65_536, now);
        assert_eq!(
            put.cut(now, begun, quiet, Raised::default(), None),
            None,
            "the feeder still writes at look {look}"
        );
    }
    let last = begun + 300 * second;
    let before = last + 9 * second;
    assert_eq!(put.cut(before, begun, sending.quiet(60 * 65_536, before), Raised::default(), None), None);
    let past = last + 10 * second;
    assert_eq!(
        put.cut(past, begun, sending.quiet(60 * 65_536, past), Raised::default(), None),
        Some(Cut::Silent(10 * second)),
        "a feeder that stopped writing is a stalled put"
    );
}

#[test]
fn a_put_counts_its_output_while_it_feeds_and_no_silence_once_fed() {
    let second = Duration::from_secs(1);
    let begun = Instant::now();
    let limits = Limits {
        started: begun,
        stall: 10 * second,
        command: 60 * second,
        backstop: 360 * second,
        transfer: 1800 * second,
        bound: 30 * second,
        transfer_from: None,
    };
    let put = Watch::Put(limits);
    let mut sending = super::Sending::new(begun);
    let at = begun + 30 * second;
    let heard_lately = sending.idle(0, false, 2 * second, at);
    assert_eq!(heard_lately, 2 * second, "the box's output keeps a put whose feeder is blocked alive");
    assert_eq!(put.cut(at, begun, heard_lately, Raised::default(), None), None);
    let both_silent = sending.idle(0, false, 30 * second, at);
    assert_eq!(
        put.cut(at, begun, both_silent, Raised::default(), None),
        Some(Cut::Silent(10 * second)),
        "silent both ways while feeding is a stalled put"
    );
    let installing = begun + 1700 * second;
    let fed = sending.idle(0, true, 1700 * second, installing);
    assert_eq!(fed, Duration::ZERO, "a fed put is never silent");
    assert_eq!(put.cut(installing, begun, fed, Raised::default(), None), None);
    let late = begun + 1800 * second;
    assert_eq!(
        put.cut(late, begun, sending.idle(0, true, 1800 * second, late), Raised::default(), None),
        Some(Cut::Ceiling(1800 * second)),
        "the transfer ceiling alone watches a fed put"
    );
}

/// A writer that takes `room` bytes, then fails each write as a closed pipe does.
struct ClosesAfter {
    room: usize,
}

impl Write for ClosesAfter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.room == 0 {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        let taken = buffer.len().min(self.room);
        self.room -= taken;
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_feeder_ends_quietly_on_a_pipe_closed_in_its_archive_but_not_in_its_head() {
    let folder = crate::test_support::temp_dir().join(format!("gate-client-feeder-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the scratch folder can be made");
    let path = folder.join("archive");
    fs::write(&path, vec![b'a'; 200_000]).expect("the archive can be written");
    let streamed = |head: &str| {
        let file = fs::File::open(&path).expect("the archive can be opened");
        super::Input::Streamed(Arc::from(head), super::Archived::new(file, 200_000))
    };
    // Each through the writer stack a feeder writes through, its buffer included.
    let fed = |room: usize| {
        let sent = std::sync::atomic::AtomicU64::new(0);
        super::fed_with(&mut super::feeder_writer(ClosesAfter { room }, &sent), streamed("request\n"))
    };

    let in_head = fed(4);
    let in_archive = fed(100);

    assert_eq!(in_head.map_err(|error| error.kind()), Err(io::ErrorKind::BrokenPipe));
    assert_eq!(in_archive.map_err(|error| error.kind()), Ok(()));
    fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
}

#[test]
fn two_put_attempts_over_one_handle_each_read_the_whole_archive() {
    let folder = crate::test_support::temp_dir().join(format!("gate-client-archived-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the scratch folder can be made");
    let path = folder.join("archive");
    let archive: Vec<u8> = (0..100_000_u32).map(|at| at.to_le_bytes()[0] ^ at.to_le_bytes()[1]).collect();
    fs::write(&path, &archive).expect("the archive can be written");
    let held = fs::File::open(&path).expect("the archive can be opened");
    let packed = 90_000;
    let clone = || held.try_clone().expect("the handle can be cloned");
    let mut first = super::Archived::new(clone(), packed);
    let mut second = super::Archived::new(clone(), packed);
    let (mut read_first, mut read_second) = (Vec::new(), Vec::new());

    let mut chunk = [0_u8; 7_000];
    loop {
        let one = first.read(&mut chunk).expect("the first attempt reads");
        read_first.extend_from_slice(chunk.get(..one).unwrap_or_default());
        let two = second.read(chunk.get_mut(..3_000).unwrap_or_default()).expect("the second attempt reads");
        read_second.extend_from_slice(chunk.get(..two).unwrap_or_default());
        if one == 0 && two == 0 {
            break;
        }
    }

    assert_eq!(
        Some(read_first.as_slice()),
        archive.get(..90_000),
        "the first attempt reads the packed length from the start"
    );
    assert_eq!(
        Some(read_second.as_slice()),
        archive.get(..90_000),
        "and so does the second, read between its reads"
    );
    drop(held);
    fs::remove_dir_all(&folder).expect("the scratch folder can be removed");
}

#[test]
fn a_feeder_counts_every_byte_it_writes() {
    let sent = std::sync::atomic::AtomicU64::new(0);
    let mut sink = Vec::new();
    let mut counted = super::Counted {
        inner: &mut sink,
        sent: &sent,
    };

    counted.write_all(b"request\n").expect("the head is written");
    io::copy(&mut &b"0123456789"[..], &mut counted).expect("the file is copied");

    assert_eq!(sent.load(Ordering::Relaxed), 18);
    assert_eq!(sink, b"request\n0123456789");
}

#[test]
fn a_call_that_passed_a_raw_copy_s_cap_is_cut_for_it_even_after_its_exit() {
    let second = Duration::from_secs(1);
    let started = Instant::now();
    let limits = Limits {
        started,
        stall: 10 * second,
        command: 60 * second,
        backstop: 360 * second,
        transfer: 60 * second,
        bound: 30 * second,
        transfer_from: None,
    };
    let cap = 262_144;
    let raised = Raised {
        too_long: false,
        passed: Some(cap),
    };
    let fetched = Watch::Fetch(limits, None);

    assert_eq!(
        fetched.cut(started + second, started, Duration::ZERO, raised, None),
        Some(Cut::ArchiveTooBig(cap)),
        "the watch cuts it for the archive it passed"
    );
    assert_eq!(
        fetched.cut(started + second, started, Duration::ZERO, Raised { too_long: true, ..raised }, None),
        Some(Cut::TooLong),
        "a line past the line cap comes first"
    );
    let over = called_of(CallEnd::Exited(0), raised, Heard::default()).expect("a cut call");
    assert_eq!((over.status, over.cut), (124, Some(Cut::ArchiveTooBig(cap))), "the look after the exit");
}

#[test]
fn an_outputs_call_cut_for_the_archive_it_passed_keeps_the_run_s_status() {
    let state = fresh_state("first-cap");

    let (end, lines) = cap_hit(&state);

    assert!(matches!(end, End::Status(0)), "the run keeps its status: {end:?}");
    assert_eq!(lines, [CAPPED_LINE]);
    let bytes = fs::read(capped_record(&state)).expect("the record is written");
    assert_eq!(String::from_utf8_lossy(&bytes), r#"{"v":1,"hits":1}"#);
}

#[test]
fn a_second_outputs_call_cut_for_the_archive_in_a_row_fails_the_run_and_so_does_a_third() {
    let state = fresh_state("caps-in-a-row");

    let (first, _) = cap_hit(&state);
    let (second, second_lines) = cap_hit(&state);
    let (third, third_lines) = cap_hit(&state);

    assert!(matches!(first, End::Status(0)), "{first:?}");
    assert!(matches!(second, End::Status(1)), "{second:?}");
    let again = "gate: the builder's outputs passed the cap again, 2 runs in a row; this run fails";
    assert_eq!(second_lines, [CAPPED_LINE, again]);
    assert!(matches!(third, End::Status(1)), "{third:?}");
    let again = "gate: the builder's outputs passed the cap again, 3 runs in a row; this run fails";
    assert_eq!(third_lines, [CAPPED_LINE, again]);
    let bytes = fs::read(capped_record(&state)).expect("the record is kept");
    assert_eq!(String::from_utf8_lossy(&bytes), r#"{"v":1,"hits":3}"#);
}

#[test]
fn an_outputs_cap_record_that_cannot_be_read_counts_no_hit() {
    let state = fresh_state("unreadable-cap");
    let record = capped_record(&state);
    fs::create_dir_all(record.parent().expect("the record has a folder")).expect("the folder can be made");
    fs::write(&record, "not a record").expect("the record can be spoiled");

    let (end, lines) = cap_hit(&state);

    assert!(matches!(end, End::Status(0)), "{end:?}");
    assert_eq!(lines, [CAPPED_LINE]);
    assert_eq!(fs::read_to_string(&record).expect("the record is rewritten"), r#"{"v":1,"hits":1}"#);
}
