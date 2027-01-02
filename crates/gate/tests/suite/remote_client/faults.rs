//! Stalls, kills, lost connections and a wedged volume: the lines and helpers their cases share.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use gate_win32::NamedEvent;
use serde_json::Value;
use std::fs;

use super::client::{Tuned, client_gate_tuned, key_of, stuck_event_name};
use super::repo::HOST;
use crate::support::{Case, Go, Outcome, Running, calls, events, finish, log_texts, release, shown, start};

/// The start of every retry line of a transfer after the command; its reason and `n of 2` follow it.
pub(super) const TRANSFER_RETRY: &str = "gate: bringing the results back from builder failed (";

/// The stall window or ceiling a watchdog case gives the one call `--test-remote-watch-call` names, which sends nothing:
/// every other call keeps the run's own windows, which no case reaches.
pub(super) const WATCHED_MS: &str = "300";
/// The line of a run call the watchdog killed for a stall of [`WATCHED_MS`], in whole seconds rounded up.
pub(super) const STALLED_LINE: &str = "gate: STALLED: no output or remote CPU for 1 s";

/// Whether the stand-in's calls `made` are `expected`, or `expected` without the call `watched`: a call killed
/// [`WATCHED_MS`] after its start may be killed on a busy machine before the stand-in has logged it, and the next call
/// then takes its step.
pub(super) fn made_but_maybe(made: &[String], expected: &[&str], watched: &str) -> bool {
    let without: Vec<&str> = expected.iter().copied().filter(|verb| *verb != watched).collect();
    made == expected || made == without.as_slice()
}

/// The stand-in's calls for `steps` with the verb `held` of a call the client killed left out: the stand-in may be
/// killed before it logs that call, so the log need not hold it however many later calls it holds.
pub(super) fn calls_without(steps: &Path, held: &str) -> Vec<String> {
    calls(steps).into_iter().filter(|verb| verb != held).collect()
}

/// A path no case creates: a `hold` on it parks the stand-in until the client kills it.
pub(super) fn never(case: &Case) -> String {
    shown(&case.folder().join("ssh").join("never"))
}

/// The verdict the run's release journalled.
pub(super) fn verdict(case: &Case) -> String {
    release(case)["verdict"].as_str().expect("the release names its verdict").to_owned()
}

/// How long a box-kill case goes on with fresh runs while the box's ceiling kills each command before it marked its
/// file: a hang guard a passing run never reaches.
pub(crate) const MARKED_BEFORE_THE_KILL_GUARD: Duration = Duration::from_secs(300);

/// The builder's work folder the journal's queue line names, as [`work_folder`] has it, `None` when the journal is not
/// there or has yet to name a key: a run killed before its queue line has no work folder to look in.
pub(super) fn work_folder_if_queued(case: &Case) -> Option<PathBuf> {
    let journal = fs::read_to_string(case.root().join("events.jsonl")).ok()?;
    let key = serde_json::from_str::<Value>(journal.lines().next()?)
        .ok()?
        .get("key")?
        .as_str()?
        .to_owned();
    Some(case.folder().join("builder").join("work").join(key))
}

/// The builder's work folder of the case's first run.
pub(crate) fn work_folder(case: &Case) -> PathBuf {
    case.folder().join("builder").join("work").join(key_of(&events(case)))
}

/// [`FREE_BOX`] with the box's recorded start shifted 10 minutes later, so no load can bring a ceiling kill too near
/// the PC's backstop for the box to pack the killed run's failure outputs.
pub(super) const FREE_BOX_STARTED_LATER: &str = "--test-box-sample-ms 20 --test-box-free-percent 100 --test-box-start-shift-ms -600000";

/// The variable whose words the stand-in gives the box's `run` before its verb.
pub(super) const BOX_SEAMS_VARIABLE: &str = "GATE_FAKE_SSH_BOX_SEAMS";
/// The variable naming the step the stand-in gives a `volume` call in place of a counted one.
pub(super) const VOLUME_STEP_VARIABLE: &str = "GATE_FAKE_SSH_VOLUME_STEP";

/// The line of a run or a fetch cut for a stall on a builder whose work volume check finds its write stuck.
pub(super) fn builder_stuck_line() -> String {
    format!("gate: {HOST} answers, but its work volume has not answered a write for 20 s: the builder is stuck, not the command")
}

/// How many lines of `outcome`'s standard error are [`builder_stuck_line`].
pub(super) fn builder_stuck_lines(outcome: &Outcome) -> usize {
    let line = builder_stuck_line();
    outcome.stderr.lines().filter(|said| *said == line).count()
}

/// Gives `gate` of `case` a builder whose work volume check is parked until the go file is written, its box given the
/// seams `seams` too: the go file, released when it drops so a failing case never leaves the write parked.
pub(super) fn park_the_volume(case: &Case, gate: &mut Command, seams: &str) -> Go {
    let go = Go(case.folder().join("ssh").join("go"));
    gate.env(VOLUME_STEP_VARIABLE, "ok").env(
        BOX_SEAMS_VARIABLE,
        format!("{seams} --test-volume-park {} --test-volume-window-ms 200", shown(go.path())),
    );
    go
}

/// The outcome of `gate`, whose Ctrl+C is raised during its work volume check: the write stays parked until the gate has
/// ended, so the check cannot end before the interrupt. The stuck event is not waited for, as the interrupt ends the box
/// that holds it.
pub(super) fn interrupted_on_a_wedged_volume(case: &Case, mut gate: Command, seams: &str) -> Outcome {
    let _go = park_the_volume(case, &mut gate, seams);
    finish(gate)
}

/// Starts `gate` of `case` with its volume parked ([`park_the_volume`]): the running gate once the check's stuck event
/// stands, and the go file.
pub(super) fn started_with_a_parked_volume(case: &Case, mut gate: Command, seams: &str) -> (Running, Go) {
    let event = stuck_event_name(&case.folder().join("builder"));
    let go = park_the_volume(case, &mut gate, seams);
    let running = start(gate);
    running.wait_until("the volume check's stuck event", || {
        NamedEvent::open_existing(&event).expect("the event can be looked for").is_some()
    });
    (running, go)
}

/// The outcome of `gate` started as [`started_with_a_parked_volume`] says, its parked write let go once it is stuck.
pub(super) fn finished_on_a_wedged_volume(case: &Case, gate: Command, seams: &str) -> Outcome {
    let (running, go) = started_with_a_parked_volume(case, gate, seams);
    fs::write(go.path(), "").expect("the parked write can be let go");
    running.finish()
}

/// The status Windows reports for a process Ctrl+C ended, `STATUS_CONTROL_C_EXIT`, as a signed exit code.
pub(super) const CONTROL_C_EXIT: i32 = 0xC000_013A_u32.cast_signed();

/// The case's log, `out.log`.
pub(super) fn out_log(case: &Case) -> String {
    log_texts(&case.folder().join("out.log"))
}

/// The bound of the `stop` and `boot` calls in a lost-connection case: 600 s, a hang guard, in place of their 30 s,
/// which a starved run could pass.
pub(super) const HANG_GUARD_BOUND: [&str; 2] = ["--test-remote-bound-ms", "600000"];
/// A boot time a minute after [`BOOTED`]: a builder that restarted.
pub(super) const REBOOTED: &str = "2026-10-10T08:01:00.0000000Z";

/// The gate of a lost-connection case logging to `out.log`: [`client_gate_tuned`] through the transport form `kind`,
/// its bounded calls bound by [`HANG_GUARD_BOUND`].
pub(super) fn lost_gate(case: &Case, kind: &str, steps: &Path, command: &[&str]) -> Command {
    let tuned = Tuned {
        kind,
        extra: &HANG_GUARD_BOUND,
        ..Tuned::default()
    };
    client_gate_tuned(case, "out.log", steps, &tuned, command)
}
