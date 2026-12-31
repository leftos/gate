//! One child process from its start to its end, and the lines the attempt logs and says.

use std::fs::OpenOptions;
use std::io;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Instant;

use gate_win32::Job;

use super::called::{CallEnd, Called, Echo, Received, Unfinished, called_of};
use super::feed::{Fed, Feeder, PutDial, RawSink, console_of, fed};
use super::heard::{Progress, ProtocolLines};
use super::limits::Watch;
use super::reader::{Reader, Reading, Shared, first_logged, held, out_relayed, relayed};
use super::watched::{Feeding, Looks, Watched, Watching};
use super::{Attempt, End, PAUSE_STEP};
use crate::remote::channel;
use crate::remote::launch::{KILL_WAIT, KILLED, call_job, launched, piped_launch};

impl Attempt<'_, '_> {
    /// Starts `command` with no standard input, or one fed what `starts` gives on a thread of its own and then closed,
    /// created suspended and put in an anonymous job of its own before it runs, and reads its two streams line by line
    /// into the log, and onto the console as `echo` says, its standard output instead copied raw into the sink
    /// `starts` gives when it gives one, until both end and it has exited, watched as `watch` says meanwhile. Every
    /// call's line is capped at 64 KiB but the run call's, whose longer lines are passed on in pieces. A call the watch
    /// cuts has its whole job ended, and its readers are given [`DRAIN`](crate::remote::launch::DRAIN) to end; a Ctrl+C ends a call a bound does not
    /// limit the same way, as the attempt's interrupt.
    pub(super) fn started(&mut self, command: &Command, echo: Echo, watch: Watch, starts: Starts) -> Result<Called, End> {
        let shown = Path::new(command.get_program()).display().to_string();
        let shown_log = self.call.log.display();
        let cannot_log = |error: io::Error| End::Failed(format!("cannot write to {shown_log}: {error}"));
        let log = OpenOptions::new().append(true).create(true).open(self.call.log).map_err(cannot_log)?;
        let (out_log, err_log) = if echo == Echo::Unlogged {
            (None, None)
        } else {
            (Some(log.try_clone().map_err(cannot_log)?), Some(log))
        };
        let job = call_job(starts.breakaway).map_err(|error| End::Failed(format!("cannot make a job for {shown}: {error}")))?;
        let cannot_start = |error: String| End::Failed(format!("cannot start {shown}: {error}"));
        let launch = piped_launch(command, console_of(watch)).map_err(|error| cannot_start(error.to_string()))?;
        let (suspended, stdout, stderr, stdin) = launched(&launch, &job, starts.input.is_some()).map_err(|error| cannot_start(error.to_string()))?;
        let running = suspended.assign_and_resume(&job).map_err(|error| cannot_start(error.to_string()))?;
        let feeding = Arc::new(Feeding::default());
        // A put over a data channel is fed by its channel, whose thread says when the archive's last byte is written:
        // the feeder of its head counts its bytes, but its close of standard input after the head is no end of the put.
        let finishes = starts.put.is_none();
        let feeder = stdin
            .zip(starts.input)
            .map(|(stdin, input)| fed(stdin, input, (Arc::clone(&feeding), finishes)));
        // Only the run call carries the run's nonce.
        let run_call = starts.nonce.is_some();
        let shared = Arc::new(Shared::cut_from(self.cut_from_line.filter(|_| run_call)));
        // `--test-remote-interrupt-at kill-tag`: the console interrupt raised as the run call hears the box's kill tag.
        held(&shared.heard).raise_at_kill = self.call.interrupt.filter(|_| run_call && self.raises_at("kill-tag"));
        let (done, readers) = mpsc::channel();
        let reading = Reading {
            echo,
            capped: echo != Echo::Console,
            lines: match (starts.nonce.as_deref(), starts.tag_nonce.as_deref()) {
                (Some(nonce), _) => Some(Arc::new(ProtocolLines::new(nonce, self.call.host()))),
                (None, Some(nonce)) => Some(Arc::new(ProtocolLines::tags(nonce))),
                (None, None) => None,
            },
            log_cap: self.log_cap,
        };
        let copied = starts.sink.is_some();
        let asked_channel = starts.channel.is_some() || starts.put.is_some();
        let raw = out_relayed(
            stdout,
            (starts.sink, starts.channel, starts.put),
            Reader::new(false, reading.clone(), out_log).past(self.polled.clone()),
            (&shared, &feeding),
            &done,
        );
        relayed(stderr, Reader::new(true, reading, err_log).past(self.polled.clone()), &shared, done);
        let watched = Watched {
            running: &running,
            job: &job,
            progress: &shared.progress,
            feeding: &feeding,
            readers: &readers,
            shown: &shown,
            hang: self.run_hang(run_call),
            pull: self.pull_watch(),
        };
        let raise = self.call.interrupt.filter(|_| starts.raise);
        let watching = watched.watch(watch, self.call.interrupt, raise);
        let mut dialled = None;
        if let Some(raw) = raw {
            // The call's end has come: the copy writes nothing more into an archive the fetch is about to remove, and a
            // data channel's thread, which no drain waits on, gets the whole drain to close its sink and socket, which
            // it does within a slice of the stop, before it is joined.
            shared.stop();
            let drained = watching.ended.as_ref().is_ok_and(|(ended, _)| ended.drained());
            let joined = if finishes {
                "the outputs call's raw copy"
            } else {
                "the put's data channel thread"
            };
            dialled = self.ended_raw((raw, joined), drained && !asked_channel);
        }
        // A channel asked for whose thread gave no end, as one that did not end within the drain, counts as failed.
        let dialled = asked_channel.then(|| dialled.unwrap_or(channel::Dialled::NotEnded));
        let cut = watching.ended.as_ref().ok().and_then(|(_, looks)| looks.received);
        self.kept_from_watch(&shared.progress, copied, run_call, cut);
        let watched = self.watched_out(watching);
        // Kept whatever the call's end, so a warm-up that fails after the marker counts its commands as run.
        self.marker_seen |= held(&shared.heard).started;
        // So is the run call's kill tag, so a call a Ctrl+C cut after it still ends as the box's kill.
        if run_call {
            self.run_kill_heard = held(&shared.heard).box_killed;
        }
        let (ended, looks) = watched?;
        if let Some(line) = &looks.unread {
            self.logged(line);
        }
        if let Some(why) = &looks.unsaid {
            self.problem.get_or_insert_with(|| why.clone());
        }
        if watch.byte_cap().is_some() && !matches!(ended, CallEnd::Exited(0)) {
            self.emptied(&job, &shown);
        }
        let heard = std::mem::take(&mut *held(&shared.heard));
        let called = self.call_result(called_of(ended, shared.progress.raised(), heard), feeder, &looks, copied);
        called.map(|called| Called { channel: dialled, ..called })
    }

    /// The watched call's result from what it came to, `ended`: a call that finished, its feeder's end checked when
    /// `feeder` fed it, with the bytes its job wrote and, for a call with a raw copy (`copied`), what that copy had
    /// received at a cut, as `looks` found; else why it failed, or the interrupt, its note said first.
    fn call_result(&mut self, ended: Result<Called, Unfinished>, feeder: Option<Feeder>, looks: &Looks, copied: bool) -> Result<Called, End> {
        match ended {
            Ok(called) => {
                if let Some(feeder) = feeder {
                    self.fed_out(feeder, &called);
                }
                Ok(Called {
                    written: looks.written,
                    received: looks.received.filter(|_| copied),
                    ..called
                })
            }
            Err(Unfinished::Failed(why)) => Err(End::Failed(why)),
            Err(Unfinished::Interrupted(note)) => {
                // The interrupt stays the run's end, whose caller stops a command the call may have started.
                if let Some(note) = note {
                    self.say(format!("gate: {note}"));
                }
                Err(End::Interrupted)
            }
        }
    }

    /// Keeps what a watched call's `progress` says the attempt reads after it, once its raw copy has stopped: for a call
    /// with a raw copy (`copied`), the bytes it received and when the last of them came, or, for a call the watch cut,
    /// the bytes at the cut, `cut`, and the cut's moment, the figure the watchdog's line says; and for the run call
    /// (`run_call`), when the box's start marker came, once it did.
    fn kept_from_watch(&mut self, progress: &Progress, copied: bool, run_call: bool, cut: Option<Received>) {
        if copied {
            (self.pulled_bytes, self.pulled_last) = match cut {
                Some(Received { bytes, after }) => (bytes, Some(progress.begun + after)),
                None => (progress.received(), progress.last_received()),
            };
        }
        if run_call && let Some(started) = progress.started_at() {
            self.command_started = Some(started);
        }
    }

    /// How the watched call ended, as `watching` says, once the attempt has kept the run call's hang hint: the line said
    /// among its lines, or why it could not be said as its problem, and either way the hint as said, so the attempt never
    /// says it again; also when the watch itself failed after the hint was said.
    pub(super) fn watched_out(&mut self, watching: Watching) -> Result<(CallEnd, Looks), End> {
        let Watching { ended, hinted } = watching;
        match hinted {
            Some(Ok(line)) => {
                self.hang_said = true;
                self.lines.push(line);
            }
            Some(Err(why)) => {
                self.hang_said = true;
                self.problem.get_or_insert(why);
            }
            None => {}
        }
        ended
    }

    /// Appends the gate's own `line` to the log alone and keeps it among the attempt's lines, so the log of a run here
    /// after a fallback, which starts without what the attempt wrote, says it again; the first failure to is kept.
    pub(in crate::remote) fn logged_kept(&mut self, line: String) {
        self.logged(&line);
        self.lines.push(line);
    }

    /// Appends the gate's own `line` to the log and says it on stderr, or to the log alone for a drain poll; the first
    /// failure to is kept.
    pub(in crate::remote) fn say(&mut self, line: String) {
        if self.polled.is_some() {
            self.logged(&line);
        } else if let Err(why) = super::say(self.call.log, &[&line], io::stderr().lock()) {
            self.problem.get_or_insert(why);
        }
        self.lines.push(line);
    }

    /// Ends every process of `job`, the job of the capped call `shown` that did not exit cleanly, and waits at most
    /// [`KILL_WAIT`] for them to be gone, so the files they hold open are let go before the sync-back removes what they
    /// left: a process that outlived the call's own exit is ended at once rather than waited for. Logs why it could
    /// not end them, or stopped waiting before they were gone.
    fn emptied(&mut self, job: &Job, shown: &str) {
        if let Err(error) = job.terminate(KILLED.cast_unsigned()) {
            self.logged(&format!("gate: cannot end {shown}: {error}"));
        }
        let deadline = Instant::now() + KILL_WAIT;
        loop {
            match job.accounting() {
                Ok(held) if held.active_processes == 0 => return,
                Ok(_) if Instant::now() >= deadline => {
                    self.logged(&format!("gate: the processes of {shown} did not end within {} s", KILL_WAIT.as_secs()));
                    return;
                }
                Ok(_) => thread::sleep(PAUSE_STEP),
                Err(error) => {
                    self.logged(&format!("gate: cannot read the processes of {shown}: {error}"));
                    return;
                }
            }
        }
    }

    /// Appends the gate's own `line` to the log alone, but one an earlier poll of a drain poll's wait logged; the first
    /// failure to is kept.
    pub(in crate::remote) fn logged(&mut self, line: &str) {
        if !first_logged(self.polled.as_deref(), line) {
            return;
        }
        if let Err(why) = super::say(self.call.log, &[line], io::sink()) {
            self.problem.get_or_insert(why);
        }
    }
}

/// How a call starts: whether its job lets a process in it start one outside it, which only the ssh of a transport
/// whose `gate box` runs on this machine needs; and whether the console interrupt is raised after its first output
/// byte; and what is fed on its standard input, `None` for none, as git's calls are; and the run's nonce its readers
/// match the box's start marker and refusal tags by, `None` for every call but the run call; the nonce of a preflight,
/// inputs or LFS call its readers match the box's refusal tags by, which makes it no run call; and the sink its
/// standard output is copied to raw, `None` for every call but the outputs call.
pub(super) struct Starts {
    pub(super) breakaway: bool,
    pub(super) raise: bool,
    pub(super) input: Option<Fed>,
    pub(super) nonce: Option<Arc<str>>,
    pub(super) tag_nonce: Option<Arc<str>>,
    pub(super) sink: Option<RawSink>,
    /// The data channel the sink is filled from instead of the call's standard output, for an outputs call asking one.
    pub(super) channel: Option<channel::Dial>,
    /// The data channel a put's archive is sent over instead of the call's standard input, for a put asking one.
    pub(super) put: Option<PutDial>,
}

/// What makes one attempt of an archive call its request: given the data channel the attempt asks for, when it asks
/// one, a nonce new to the attempt, which its word carries and the box's refusal tags name, and the head fed on the
/// call's standard input.
pub(in crate::remote) type Head<'h> = &'h dyn Fn(Option<&channel::Asked>) -> (String, Arc<str>);
