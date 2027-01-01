//! What a run says of its end: the verdict, the passed lines, the phases and the cores hint.

use std::fs::OpenOptions;
use std::io;
use std::time::Duration;

use gate_args::Slot;
use gate_state::{RunFacts, Verdict};
use gate_watchdog::{Cores, Hint, SlotKind, hint};
use gate_win32::Interrupt;
use gate_wire::stamp;

use crate::console::Console;
use crate::nesting::Parent;
use crate::remote::{CpuUsed, RemoteOutcome, Split};

use super::remote_call::Marker;
use super::{Ended, HINT_MIN_WALL, LOG_FAILURE, Pass, Passing, Run, Said, Timing, say, takes_own_slot};

impl Run<'_> {
    /// Ends a run the client ran to its end: the verdict with the passed line on the run's host and, when the verdict
    /// passes, the lines naming the folders the run left stale ([`stale_lines`](super::restore_hints::stale_lines)); its markers not scanned when the
    /// client killed the run or the console was interrupted, and the facts its release carries, with the adjusted
    /// seconds, the peak committed memory and the CPU the box said, the CPU's line the log's last before the verdict
    /// ([`Run::cpu_said`]). Its verdict is the PC's own cut of the run call first, a stall or the backstop
    /// ([`RemoteOutcome::pc_cut`]), which a later kill line of a fetch after the cut never replaces; then the kill the
    /// box's kill tag named; then a transfer that failed; else the client's kill, by the kill line in the log, or the
    /// status.
    pub(super) fn remote_ended(&mut self, outcome: &RemoteOutcome, passing: Passing<'_>, wall: Duration, console: &mut Console) -> Ended {
        self.trace.phases = phases(&outcome.split);
        self.trace.peak_commit_bytes = outcome.peak_commit;
        let interrupted = self.host.interrupt.is_some_and(Interrupt::is_raised);
        // A client that wrote nothing left no log; the verdict reads one.
        if let Err(error) = OpenOptions::new().append(true).create(true).open(self.log.path()) {
            let problem = format!("cannot create the log {}: {error}", self.log.path().display());
            return self.gate_failed(&problem, None, console);
        }
        if let Some(used) = outcome.cpu {
            self.cpu_said(used, console);
        }
        match self.verdict(outcome.status, Some(passing), outcome.killed || interrupted, &[], console) {
            Ok(status) => {
                let verdict = if let Some(kill) = outcome.pc_cut {
                    crate::remote::pc_cut_verdict(kill)
                } else if let Some(kill) = outcome.box_killed {
                    crate::remote::box_kill_verdict(kill)
                } else if outcome.transfer_failed {
                    Verdict::TransferFailed
                } else {
                    let kill = if outcome.killed { self.kill_line(console) } else { None };
                    Verdict::of(kill.as_deref(), outcome.status, status)
                };
                Ended {
                    status,
                    facts: Some(RunFacts {
                        wall_seconds: wall.as_secs_f64(),
                        adjusted_seconds: outcome.adjusted,
                        avg_cores: None,
                        peak_cores: None,
                        free_cores: None,
                        verdict,
                    }),
                }
            }
            Err(problem) => self.gate_failed(&problem, None, console),
        }
    }

    /// Puts `used`, what the run's command used, here or on a builder, in the run's trace and writes its line
    /// ([`stamp::cpu_text`]) to the log alone.
    pub(super) fn cpu_said(&mut self, used: CpuUsed, console: &mut Console) {
        let (user, system) = (used.user_time(), used.system_time());
        self.trace.cpu_seconds = Some(user.saturating_add(system).as_secs_f64());
        self.trace.cpu_user_seconds = Some(user.as_secs_f64());
        self.trace.cpu_system_seconds = Some(system.as_secs_f64());
        self.trace.processes = Some(used.processes);
        console.note(&stamp::cpu_text(user, system, used.processes, used.at_least));
    }

    /// The log's last kill line, as the client's watchdog wrote it; `None` when it holds none, or, said, when it cannot
    /// be read.
    fn kill_line(&self, console: &mut Console) -> Option<String> {
        let is_kill = |line: &str| Verdict::of(Some(line), 0, 0) != Verdict::Passed;
        self.log
            .last_line(is_kill)
            .inspect_err(|error| console.err(&format!("gate: cannot read the log {}: {error}", self.log.path().display())))
            .ok()
            .flatten()
    }

    /// Completes the log with the notes so far, and says the marker lines of a failure, the log's tail and the verdict
    /// line; the gate's status. `exited` is the command's status, and `passing` how long it ran and under what ceiling
    /// for the passed line, `None` when it never started; a run the gate ended itself is `unscanned`, its markers not
    /// read. `diagnostics` is the block a kill wrote to the log: the log keeps it, and the tail leaves exactly its lines
    /// out. A routed run's tail is not said: its command's output was already shown live, as the box sent it, so saying
    /// the last lines again would repeat them. The failed line of a run on a builder names the builder.
    pub(super) fn verdict(
        &mut self,
        exited: i64,
        passing: Option<Passing<'_>>,
        unscanned: bool,
        diagnostics: &[String],
        console: &mut Console,
    ) -> Result<i64, String> {
        let shown = self.log.path().display().to_string();
        self.log
            .finish(console)
            .map_err(|error| format!("cannot complete the log {shown}: {error}"))?;
        let (found, tail) = self
            .read_back(unscanned, diagnostics)
            .map_err(|error| format!("cannot read the log {shown}: {error}"))?;
        let mut status = exited;
        if status == 0 && !found.is_empty() {
            console.err(&format!("gate: command exited 0 but its log reports a failure -> {shown}"));
            status = LOG_FAILURE;
        }
        if status != 0 {
            for (number, line) in &found {
                console.out(&format!("{number}:{line}"));
            }
        }
        let routed = matches!(passing, Some(Passing { pass: Pass::On(..), .. }));
        if !routed {
            for line in &tail {
                console.out(line);
            }
        }
        let closing = match passing {
            Some(passed) if status == 0 => self.passed_lines(passed, &shown),
            _ => vec![Said::Err(failed_line(passing, status, &shown))],
        };
        // A routed build whose restore here is still to run, and a failed routed run whose hint is still to be checked,
        // keep their verdict line for after it ([`Run::restore_and_close`]).
        if self.restore_after.is_some() || self.hint_after.is_some() {
            self.closing = closing;
        } else {
            say(closing, console);
        }
        Ok(status)
    }

    /// What a passed run says: the lines naming the folders it left stale when it has any, the cores hint, the route
    /// line, and the passed line.
    fn passed_lines(&self, passing: Passing<'_>, shown: &str) -> Vec<Said> {
        let Passing { pass, ceiling, stale } = passing;
        let mut lines: Vec<Said> = stale.iter().map(|line| Said::Err(line.clone())).collect();
        lines.extend(self.cores_hint(pass).map(Said::NoteOut));
        lines.push(Said::NoteOut(passed_line(pass, ceiling, shown)));
        lines
    }

    /// The cores line of a passed run that ran as `pass` says, when its slot did not fit ([`cores_hint_for`]).
    fn cores_hint(&self, pass: Pass<'_>) -> Option<String> {
        cores_hint_for(Judged {
            passed: true,
            own_slot: takes_own_slot(self.nesting, self.lent),
            slot: self.request.slot,
            commit: self.gate.commit(),
            timing: match pass {
                Pass::Here(timing) => Some(timing),
                Pass::On(..) => None,
            },
        })
    }

    /// The log's first marker lines, none when the run turned the scan off or is `unscanned`, and its tail: the last
    /// [`RunRequest::tail`](gate_args::RunRequest::tail) lines of the log from [`Run::tail_from`] with the block
    /// `diagnostics` a kill wrote dropped by position, so the command's own output and the kill's lines fill the tail
    /// whatever the block's size.
    fn read_back(&self, unscanned: bool, diagnostics: &[String]) -> io::Result<(Vec<Marker>, Vec<String>)> {
        let found = if self.request.no_markers || unscanned {
            Vec::new()
        } else {
            self.log.markers()?
        };
        let dropped = diagnostics.len() + self.load_blocks.iter().map(Vec::len).sum::<usize>();
        let wanted = self.request.tail.saturating_add(u64::try_from(dropped).unwrap_or(u64::MAX));
        let mut lines = self.log.tail(self.tail_from, wanted)?;
        for block in &self.load_blocks {
            if let Some(at) = last_run(&lines, block) {
                lines.drain(at..at + block.len());
            }
        }
        Ok((found, tail_without_block(lines, diagnostics, self.request.tail)))
    }
}

/// The tail of `lines` for a kill that wrote `block`: the last contiguous run equal to `block` is dropped by position,
/// and the last `count` lines of what is left are the tail. Nothing is dropped by content, so a command line equal to a
/// block line is still shown.
fn tail_without_block(mut lines: Vec<String>, block: &[String], count: u64) -> Vec<String> {
    if let Some(at) = last_run(&lines, block) {
        lines.drain(at..at + block.len());
    }
    let wanted = usize::try_from(count).unwrap_or(usize::MAX);
    let extra = lines.len().saturating_sub(wanted);
    lines.drain(..extra);
    lines
}

/// The index the last run of `lines` equal to `block` starts at, or `None` when `block` occurs nowhere.
fn last_run(lines: &[String], block: &[String]) -> Option<usize> {
    (0..=lines.len().checked_sub(block.len())?)
        .rev()
        .find(|&at| &lines[at..at + block.len()] == block)
}

/// The failed line of a run that ended with `status`, its log shown as `shown`: a run on a builder, as `passing` says,
/// names the builder after the status.
fn failed_line(passing: Option<Passing<'_>>, status: i64, shown: &str) -> String {
    let on = match passing {
        Some(Passing {
            pass: Pass::On(host, ..), ..
        }) => format!(" on {host}"),
        _ => String::new(),
    };
    format!("gate: FAILED (status {status}){on}. Full output: {shown}")
}

/// The passed line of a run that ran as `pass`, its ceiling as `ceiling` whole seconds and its log shown as `shown`.
///
/// A run here whose clock has reached its ceiling says so, naming the ceiling it ran past: the load-adjusted clock the
/// ceiling kill is enforced on, or the wall time the watch falls back to once the sampler has failed. The comparison is
/// the kill's own, so the line says it ran past exactly when the kill would have fired. A run on a builder says the
/// same of the clock the builder counted, then its parts.
pub(super) fn passed_line(pass: Pass<'_>, ceiling: u64, shown: &str) -> String {
    match pass {
        Pass::Here(timing) => format!(
            "gate: passed in {} s ({}). Full output: {shown}",
            whole_seconds(timing.wall.as_secs_f64()),
            against_ceiling(timing.adjusted, timing.wall, ceiling)
        ),
        Pass::On(host, wall, split, adjusted) => format!(
            "gate: passed in {} s on {host} ({}; {}). Full output: {shown}",
            whole_seconds(wall.as_secs_f64()),
            against_ceiling(adjusted, split.command, ceiling),
            split_said(split)
        ),
    }
}

/// What a passed line says of the command's clock against its ceiling of `ceiling` whole seconds: its `adjusted`
/// seconds, or that they are unknown as the sampler failed, and the ceiling, or that the clock ran past it: the
/// load-adjusted clock, or the command's `wall` time once the sampler failed.
#[expect(
    clippy::cast_precision_loss,
    reason = "the ceiling is read as the double the clock counts in, as the ceiling kill reads it"
)]
fn against_ceiling(adjusted: Option<f64>, wall: Duration, ceiling: u64) -> String {
    let (adjusted, over) = match adjusted {
        Some(adjusted) => (format!("{} s", whole_seconds(adjusted)), adjusted >= ceiling as f64),
        None => ("unknown: the sampler failed".to_owned(), wall.as_secs_f64() >= ceiling as f64),
    };
    if over {
        format!("load-adjusted {adjusted}, past its ceiling of {ceiling} s")
    } else {
        format!("load-adjusted {adjusted}, ceiling {ceiling} s")
    }
}

/// One part of a routed run's time, as its passed line and its release's `phases` both name it.
struct Part {
    /// Its name in the passed line, such as `sent build`.
    said: &'static str,
    /// Its name in the release's `phases`, such as `sentBuild`.
    journalled: &'static str,
    /// How long it took.
    took: Duration,
    /// Whether the passed line names it however long it took; one it does not is named once it took a second or more.
    always: bool,
}

/// The parts of a routed run's time, `split`: the command and the push come first, then the other parts in the order
/// they ran: the snapshot, the preflight, the inputs, the LFS content and the sent build, the back check, the
/// sync-back, the outputs and the install. The one list the passed line ([`split_said`]) and the release ([`phases`])
/// both read.
fn split_parts(split: Split) -> Vec<Part> {
    let part = |said, journalled, took, always| Part {
        said,
        journalled,
        took,
        always,
    };
    let optional = [
        ("snapshot", "snapshot", split.snapshot, false),
        ("preflight", "preflight", split.preflight, false),
        ("inputs", "inputs", split.inputs, true),
        ("lfs", "lfs", split.lfs, true),
        ("sent build", "sentBuild", split.sent_build, true),
        ("back check", "backCheck", split.back_check, false),
        ("sync-back", "syncBack", split.sync_back, true),
        ("outputs", "outputs", split.outputs, true),
        ("install", "install", split.install, false),
    ];
    let mut parts = vec![part("command", "command", split.command, true), part("push", "push", split.push, true)];
    parts.extend(
        optional
            .into_iter()
            .filter_map(|(said, journalled, took, always)| took.map(|took| part(said, journalled, took, always))),
    );
    parts
}

/// What a routed run's passed line says of its parts, `split` ([`split_parts`]), each in whole seconds: every part the
/// line always names, and each other one that took a second or more.
fn split_said(split: Split) -> String {
    let parts: Vec<String> = split_parts(split)
        .into_iter()
        .filter(|part| part.always || part.took >= Duration::from_secs(1))
        .map(|part| format!("{} {} s", part.said, whole_seconds(part.took.as_secs_f64())))
        .collect();
    parts.join(", ")
}

/// The `phases` a routed run's release gives of its parts, `split`: every part it reached ([`split_parts`]), in their
/// order, by their journal names, in seconds, whatever it took; none for a client that reached neither the push nor the
/// run call, `command` and `push` both zero.
pub(super) fn phases(split: &Split) -> Vec<(&'static str, f64)> {
    if split.command.is_zero() && split.push.is_zero() {
        return Vec::new();
    }
    split_parts(*split)
        .into_iter()
        .map(|part| (part.journalled, part.took.as_secs_f64()))
        .collect()
}

/// `seconds` in whole seconds, rounded half to even as the PowerShell gate's `[math]::Round` rounds.
fn whole_seconds(seconds: f64) -> f64 {
    seconds.round_ties_even()
}

/// What the cores line of a run is decided from: whether it passed, whether it took its own slot (not covered by a
/// parent's, nor lent one), the slot kind it asked for, whether it is a commit run ([`ThisGate::commit`](crate::slots::ThisGate::commit)), and
/// how long it ran here, `None` for a run on a builder.
#[derive(Clone, Copy)]
pub(super) struct Judged {
    pub(super) passed: bool,
    pub(super) own_slot: bool,
    pub(super) slot: Slot,
    pub(super) commit: bool,
    pub(super) timing: Option<Timing>,
}

/// The line a run says as it drops its `--no-build` for `reason`: building on the slot of `parent`, the parent gate that
/// covers or lent it, on no slot when it runs inside a box run (`in_box`), else on its critical slot when the run is of
/// the `slot` kind critical, and on a heavy slot of its own otherwise.
pub(super) fn dropped_line(reason: &str, parent: Option<&Parent>, in_box: bool, slot: Slot) -> String {
    let building = match parent {
        Some(parent) => format!("building on the parent gate's {} slot", parent.held.as_str()),
        None if in_box => "building on no slot".to_owned(),
        None if slot == Slot::Critical => "building on its critical slot".to_owned(),
        None => "building on a heavy slot".to_owned(),
    };
    format!("gate: dropped --no-build: {reason}; {building}")
}

/// The cores line of `judged`, when its slot did not fit: only a passed run that ran here on its own light or heavy
/// slot, or on no slot, for at least [`HINT_MIN_WALL`] of unpaused wall time, with no gate under it that took a slot of
/// its own, is judged, and only when its cores are known.
pub(super) fn cores_hint_for(judged: Judged) -> Option<String> {
    let timing = judged.timing.filter(|_| judged.passed && judged.own_slot)?;
    if timing.nested_took_slot || timing.wall.saturating_sub(timing.paused) < HINT_MIN_WALL {
        return None;
    }
    let slot = match judged.slot {
        Slot::Light => SlotKind::Light,
        Slot::Heavy => SlotKind::Heavy,
        Slot::Critical => SlotKind::Critical,
        Slot::None => SlotKind::None,
    };
    let cores = timing.cores?;
    hint(cores, slot).map(|misfit| cores_line(cores, misfit, judged.commit))
}

/// The line that tells a run its slot did not fit, `misfit` as `cores` show it: the average and free cores to one
/// decimal, the peak to a whole number, halves to even. A run on no slot is told without the free cores. A commit run
/// (`commit`) is told of its hooks and of the `--slot` to pass.
pub(super) fn cores_line(cores: Cores, misfit: Hint, commit: bool) -> String {
    let who = if commit { "the commit's hooks used" } else { "used" };
    let used = format!("gate: {who} {:.1} cores on average (peak {}", cores.avg, cores.peak.round_ties_even());
    let free = cores.free;
    match (misfit, commit) {
        (Hint::Hot, false) => format!("{used}, {free:.1} free) on a light slot; work that keeps more than 2 busy belongs on heavy"),
        (Hint::Hot, true) => format!("{used}, {free:.1} free) on a light slot; hooks that keep more than 2 busy belong on --slot heavy"),
        (Hint::Cold, false) => format!("{used}, {free:.1} free) on a heavy slot; work that keeps under 1.5 busy fits on light"),
        (Hint::Cold, true) => format!("{used}, {free:.1} free) on a heavy slot; hooks that keep under 1.5 busy fit on --slot light"),
        (Hint::Busy, _) => format!("{used}) on no slot; work that keeps 1.5 or more busy belongs on light or heavy"),
    }
}
