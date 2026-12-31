//! The other calls to the builder: outputs, inputs, LFS files and archives, and git over the transport.

use std::io;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use gate_args::BoxVerb;
use gate_state::FallbackReason;

use super::called::{Called, Echo, channel_why};
use super::feed::{Archived, CallOnly, Fed, Input, PutDial, RawSink, Sent};
use super::limits::Watch;
use super::locks::call_command;
use super::preflight::install_refused;
use super::reader::say_on;
use super::started::{Head, Starts};
use super::watched::Pull;
use super::{Attempt, End};
use crate::outputs::archive::sent_limit;
use crate::remote::channel;
use crate::remote::git::Git;
use crate::remote::outputs;
use crate::remote::payload::{self, Location};
use crate::remote::retry::SSH_FAILED;
use crate::remote::transport::Wire;

impl Attempt<'_, '_> {
    /// Whether the console interrupt is raised after the first output byte of the call `verb`:
    /// `--test-remote-interrupt-at`.
    pub(in crate::remote) fn raises_at(&self, verb: &str) -> bool {
        self.interrupt_at == Some(verb)
    }

    /// Says `line` on stderr alone; the first failure to is kept.
    pub(super) fn told(&mut self, line: &str) {
        if let Err(error) = say_on(io::stderr().lock(), &format!("{line}\n")) {
            self.problem.get_or_insert_with(|| format!("cannot say a line: {error}"));
        }
    }

    /// One call of `gate box` on the builder for `verb`, its line [`Profile::line`](crate::remote::transport::Profile::line), fed its request on its
    /// standard input; watched as `watch` says; the console interrupt raised after its first output byte when `raise`; what only
    /// this call gives it, `only`.
    pub(super) fn ssh(&mut self, verb: BoxVerb, echo: Echo, watch: Watch, raise: bool, only: CallOnly) -> Result<Called, End> {
        let system = gate_win32::system_directory().map_err(|error| End::Failed(format!("cannot read the system folder: {error}")))?;
        let command = call_command(self.transport.call(self.call.host(), &self.profile().line(verb), only.wire), &system);
        let starts = Starts {
            breakaway: self.transport.box_runs_here(),
            raise,
            input: Some(Fed { verb, input: only.input }),
            nonce: only.nonce,
            tag_nonce: only.tag_nonce,
            sink: only.sink,
            channel: only.channel,
            put: only.put,
        };
        self.started(&command, echo, watch, starts)
    }

    /// The outputs call to the builder at `location` for the archive `name`: `gate box outputs`, made again when it
    /// failed before the banner, watched as `watch` says, a fetch's, and the console interrupt raised after its first
    /// output byte with `--test-remote-interrupt-at outputs`. Each attempt writes its standard output raw to the file
    /// `archive` makes new for it; its standard error lines go to the log. Each attempt is watched as the outputs pull
    /// `pull`, whose progress it says against the archive's size when the box said it. What the pull received is
    /// counted from nothing before the call, so a Ctrl+C that ends it before it starts leaves no earlier call's figures.
    /// The call that counts, its lines kept and still on it; else why the file or the call could not be made, or the
    /// interrupt.
    pub(in crate::remote) fn outputs_call(
        &mut self,
        location: &Location,
        name: &str,
        archive: &mut outputs::Archive,
        watch: Watch,
        pull: Pull,
    ) -> Result<Called, End> {
        self.pulled_bytes = 0;
        self.pulled_last = None;
        self.go_on()?;
        let input = payload::input(&payload::outputs_word(location, name, None, pull.cut_wait), None);
        let raise = self.raises_at("outputs");
        self.pull_periods_said.set(0);
        self.pulling = Some(pull);
        // A fetch after the PC's cut knows no size to dial with, so it takes the plain call.
        let towards = if pull.cut_wait.is_some() { None } else { self.channel_towards() };
        // Why the proofs could not be drawn, said once for the call when its last attempt could not draw them either.
        let mut undrawn = None;
        let retried = self.with_retry(SSH_FAILED, |attempt| {
            let cap = sent_limit(attempt.outputs_budget);
            let sink = Some(archive.create(cap).map_err(End::Failed)?);
            let only = match towards.map(|(data, local)| channel::Asked::drawn(data, local)) {
                Some(Ok(asked)) => {
                    undrawn = None;
                    // A nonce of the attempt's own, so only this attempt's reader takes its box's port line.
                    let nonce = payload::run_nonce();
                    let word = payload::outputs_word(location, name, Some((&asked, &nonce)), None);
                    CallOnly {
                        input: Input::Text(payload::input(&word, None)),
                        nonce: None,
                        tag_nonce: Some(Arc::from(nonce)),
                        sink,
                        wire: Wire::Plain,
                        channel: Some(channel::Dial {
                            asked,
                            size: pull.total,
                            fault: attempt.channel_fault.and_then(channel::Fault::named),
                        }),
                        put: None,
                    }
                }
                drawn => {
                    if let Some(Err(why)) = drawn {
                        undrawn = Some(why);
                    }
                    CallOnly {
                        sink,
                        ..CallOnly::plain(Arc::clone(&input))
                    }
                }
            };
            attempt.ssh(BoxVerb::Outputs, Echo::LogOnly, watch, raise, only)
        });
        if let Some(why) = undrawn {
            self.logged(&channel::not_used_line(&why));
        }
        let retried = match retried {
            Ok((called, _)) if called.channel_refused() => {
                self.logged(&channel::not_used_line(&channel_why(&called)));
                self.lines.extend_from_slice(&called.lines);
                self.counted_with_channel(|attempt| {
                    attempt.with_retry(SSH_FAILED, |attempt| {
                        let only = CallOnly {
                            sink: Some(archive.create(sent_limit(attempt.outputs_budget)).map_err(End::Failed)?),
                            ..CallOnly::plain(Arc::clone(&input))
                        };
                        attempt.ssh(BoxVerb::Outputs, Echo::LogOnly, watch, raise, only)
                    })
                })
            }
            other => other,
        };
        self.pulling = None;
        let (called, _) = retried?;
        self.lines.extend_from_slice(&called.lines);
        Ok(called)
    }

    /// Makes `fallback`, the pull over ssh after the box refused the data channel, counting what came over the channel
    /// before it, the pull's figure as the channel's call left it, into the pull's total once, however the fallback
    /// ends: before its watch ran, or after it, which sets the figure to the ssh call's own.
    pub(super) fn counted_with_channel<T>(&mut self, fallback: impl FnOnce(&mut Self) -> T) -> T {
        let over_channel = self.pulled_bytes;
        self.pulled_bytes = 0;
        let ended = fallback(self);
        self.pulled_bytes += over_channel;
        ended
    }

    /// The builder's `data` address and this PC's own address toward it, when an outputs pull or a put goes over a data channel
    /// ([`channel::planned`]); `None` when it goes over ssh, the line saying why logged when the builder has `data`.
    fn channel_towards(&mut self) -> Option<(Ipv4Addr, Ipv4Addr)> {
        let towards = channel::planned(self.call.builder).and_then(|data| match data {
            Some(data) => channel::local_toward(data).map(|local| Some((data, local))),
            None => Ok(None),
        });
        match towards {
            Ok(towards) => towards,
            Err(why) => {
                self.logged(&channel::not_used_line(&why));
                None
            }
        }
    }

    /// One inputs call, `gate box inputs`, made again when it failed before the banner, watched as `watch` says,
    /// and the console interrupt raised after its first output byte with `--test-remote-interrupt-at inputs`. Each
    /// attempt is fed the head `head` makes for it, then, when an archive is given, the open file's first bytes up to
    /// its packed length, read from its start at a position of its own, on its standard input or, for a put whose
    /// builder has a data channel, over that channel; its standard output goes raw into the sink `sink` makes anew
    /// when one is given, else to the log with its standard error. The call that counts, its lines kept; else why the
    /// archive, the sink or the call could not be made, or the interrupt.
    pub(in crate::remote) fn inputs_call(
        &mut self,
        head: Head<'_>,
        archive: Option<Sent<'_>>,
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        let raise = self.raises_at("inputs");
        self.archive_call(BoxVerb::Inputs, raise, (head, archive), sink, watch)
    }

    /// One LFS call, `gate box lfs`, made as [`Attempt::inputs_call`] makes an inputs call but for the verb and the
    /// console interrupt, which `--test-remote-interrupt-at lfs` raises at the LFS phase's start instead: each attempt
    /// is fed the head `head` makes for it and, when an archive is given, its bytes on standard input or, for a put
    /// whose builder has a data channel, over that channel.
    pub(in crate::remote) fn lfs_call(
        &mut self,
        head: Head<'_>,
        archive: Option<Sent<'_>>,
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        self.archive_call(BoxVerb::Lfs, false, (head, archive), sink, watch)
    }

    /// One call of `gate box <verb>` fed the head `head` makes for each attempt and, when given, an archive
    /// ([`Attempt::inputs_call`]), the console interrupt raised after its first output byte when `raise`. A put whose
    /// archive carries its SHA-256 asks for the builder's data channel when the builder has one, each attempt with
    /// proofs of its own; when the box refused that channel by its `channel` tag, the put is made again over ssh with
    /// a head of its own, its nonce new, the line saying why logged. A call the builder's install refused, or its
    /// drain by its tag for the attempt's nonce, ends the attempt, judged before the channel's tag.
    fn archive_call(
        &mut self,
        verb: BoxVerb,
        raise: bool,
        (head, archive): (Head<'_>, Option<Sent<'_>>),
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        self.go_on()?;
        let towards = if archive.is_some_and(|sent| sent.sha256.is_some()) {
            self.channel_towards()
        } else {
            None
        };
        // Why the proofs could not be drawn, said once for the call when its last attempt could not draw them either.
        let mut undrawn = None;
        let retried = self.with_retry(SSH_FAILED, |attempt| {
            let asked = match towards.map(|(data, local)| channel::Asked::drawn(data, local)) {
                Some(Ok(asked)) => {
                    undrawn = None;
                    Some(asked)
                }
                Some(Err(why)) => {
                    undrawn = Some(why);
                    None
                }
                None => None,
            };
            attempt.archive_attempt(verb, raise, (head, archive, asked), sink, watch)
        });
        if let Some(why) = undrawn {
            self.logged(&channel::not_used_line(&why));
        }
        let (called, _) = retried?;
        let called = self.archive_judged(called)?;
        if !called.channel_refused() {
            if let Some(channel::Dialled::Pushed { bytes, took }) = &called.channel {
                self.logged(&channel::put_line(*bytes, *took));
            }
            return Ok(called);
        }
        self.logged(&channel::not_used_line(&channel_why(&called)));
        let (called, _) = self.with_retry(SSH_FAILED, |attempt| {
            attempt.archive_attempt(verb, raise, (head, archive, None), sink, watch)
        })?;
        self.archive_judged(called)
    }

    /// One attempt of an archive call ([`Attempt::archive_call`]): its nonce and head made anew, with the data channel
    /// `asked` when given, which the archive then goes over instead of the call's standard input.
    fn archive_attempt(
        &mut self,
        verb: BoxVerb,
        raise: bool,
        (head, archive, asked): (Head<'_>, Option<Sent<'_>>, Option<channel::Asked>),
        sink: Option<&dyn Fn() -> Result<RawSink, String>>,
        watch: Watch,
    ) -> Result<Called, End> {
        let (nonce, text) = head(asked.as_ref());
        let (input, put) = match archive {
            Some(sent) => {
                let file = sent
                    .file
                    .try_clone()
                    .map_err(|error| End::Failed(format!("cannot read the archive sent: {error}")))?;
                let archived = Archived::new(file, sent.length);
                match (asked, sent.sha256) {
                    (Some(asked), Some(sha256)) => {
                        let put = channel::Put {
                            asked,
                            length: sent.length,
                            sha256: *sha256,
                            send_buffer: self.channel_send_buffer.map_or(channel::SEND_BUFFER, u32::cast_signed),
                            fault: self.channel_fault.and_then(channel::Fault::named),
                        };
                        (Input::Text(text), Some(PutDial { put, archive: archived }))
                    }
                    _ => (Input::Streamed(text, archived), None),
                }
            }
            None => (Input::Text(text), None),
        };
        let sink = sink.map(|make| make()).transpose().map_err(End::Failed)?;
        let only = CallOnly {
            input,
            nonce: None,
            tag_nonce: Some(Arc::from(nonce)),
            sink,
            wire: Wire::Plain,
            channel: None,
            put,
        };
        self.ssh(verb, Echo::LogOnly, watch, raise, only)
    }

    /// The archive call's attempt that ended as `called`, its lines kept: ended [`End::Refused`] when the builder's
    /// install refused it, and [`End::Draining`] when its drain did by its tag; else the call.
    fn archive_judged(&mut self, called: Called) -> Result<Called, End> {
        self.lines.extend(called.lines.iter().cloned());
        if let Some(line) = install_refused(self.call.host(), &called) {
            self.say(line);
            return Err(End::Refused(FallbackReason::Install));
        }
        if let Some(drain) = called.draining() {
            return Err(End::Draining(drain));
        }
        Ok(called)
    }

    /// git with `args` in the worktree at `folder`, a pair's sibling's among them, made as [`Attempt::git_started`]
    /// makes its call, its lines kept out of the log.
    pub(in crate::remote) fn git_in(
        &mut self,
        folder: &Path,
        git: &Git,
        args: &[String],
        set: &[(&str, &std::ffi::OsStr)],
        watch: Watch,
    ) -> Result<Called, End> {
        self.git_started(git.command(folder), args, set, Echo::Unlogged, watch)
    }

    /// The git `command` with `args`, given the variables `set` beside the ones every call is given, among them the ssh
    /// it runs as `GIT_SSH_COMMAND` when there is one, its lines going where `echo` says, watched as `watch` says.
    pub(super) fn git_started(
        &mut self,
        mut command: Command,
        args: &[String],
        set: &[(&str, &std::ffi::OsStr)],
        echo: Echo,
        watch: Watch,
    ) -> Result<Called, End> {
        command.args(args).envs(set.iter().copied());
        let starts = Starts {
            breakaway: false,
            raise: false,
            input: None,
            nonce: None,
            tag_nonce: None,
            sink: None,
            channel: None,
            put: None,
        };
        self.started(&command, echo, watch, starts)
    }
}
