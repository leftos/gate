//! Warm-up and command lists (`each_command`, `CommandLines`).

use std::fs;
use std::io;
use std::path::Path;
use std::sync::PoisonError;
use std::thread;
use std::time::{Duration, Instant};

use gate_wire::{started_line, warm_line};

use crate::boxside::ceiling::KILLED;
use crate::boxside::preflight;
use crate::boxside::run::{
    Beat, CLOSED_STATUS, DesktopEnd, FAILED_STATUS, Of, One, REFUSED_STATUS, Ran, Request, STARTING_COMMAND, back_commits_failed, before_the_job,
    command, command_record, command_spent, desktop_run, ended_before, ended_clean, gap_spent, record_step, remaining_budget, removed_if_clean,
    warm_record, written_retrying,
};
use crate::console::Console;

#[cfg(doc)]
use crate::boxside::run::ended_whole;

/// The run's command seen to its end: on the builder's desktop for a run that asks for it
/// ([`desktop_run::desktop_command`]), else on the box's own session ([`command`]). `Err` with the status of a run that
/// ends before it, its lines said: a refusal of the builder's desktop, 75, says no back commits line; any other end is
/// followed by the box's back commits `failed` line on a pair run ([`back_commits_failed`]).
pub(super) fn ran_command(request: &Request<'_>, one: &One<'_>, beat: &Beat<'_>, console: &mut Console) -> Result<Ran, u32> {
    let Some(mode) = request.desktop else {
        return command(request, one, beat, console).inspect_err(|_| back_commits_failed(request, beat, console));
    };
    match desktop_run::desktop_command(request, one, mode, beat, console) {
        Ok(ran) => Ok(ran),
        Err(DesktopEnd::Refused) => Err(REFUSED_STATUS),
        Err(DesktopEnd::Ended(status)) => Err(ended_before(status, request, beat, console)),
    }
}

/// A warm-up once its work folder is ready, its tools and every pnpm, bun or npm lockfile its commands need restored: the warm
/// record `{Work}.warm` removed, the start marker said once, then each command run in `place` in order, as a run's
/// command is ([`command`]), with the stop signal looked at before each. The warm-up's `Timeout` is one budget: each
/// command's ceiling is what the earlier ones left of it ([`remaining_budget`]). The first command that ends non-zero,
/// is killed or finds no budget left ends the warm-up, said, with its status ([`KILLED`] for the last two). Once every
/// command passed, the record is written holding `hash` and `gate: remote warm <hash>` is said, last; 0. Nothing is
/// committed back and no outputs are packed. `Err` with the status of a warm-up that ended otherwise, its line said: 1
/// when the record could not be removed or written, or for a stop that came before a command started. A warm-up that
/// did not pass removes the record once more, so none a command wrote itself outlives it.
pub(super) fn warm_up(request: &Request<'_>, hash: &str, place: &Path, beat: &Beat<'_>, console: &mut Console) -> Result<u32, u32> {
    let record = warm_record(request.work);
    record_step(preflight::remove_entry(Path::new(&record)), "remove", &record, beat, console)?;
    beat.say_protocol(console, &started_line(request.nonce));
    let commands = Commands {
        list: &request.commands,
        place,
        budget: request.timeout,
        of: Of::WarmUp,
    };
    let ended = match each_command(request, &commands, &WarmLines, beat, console) {
        Ok(0) => {
            let written = written_retrying(&record, hash, || thread::sleep(WARM_WRITE_WAIT));
            record_step(written, "write", &record, beat, console).map(|()| 0)
        }
        other => other,
    };
    if ended == Ok(0) {
        beat.say(console, &warm_line(Some(hash)));
    } else {
        // Said when it fails; the warm-up's own status stands.
        let _ = record_step(preflight::remove_entry(Path::new(&record)), "remove", &record, beat, console);
    }
    ended
}

/// How long the warm record's write waits before it tries again while another process has the record open, and how
/// many times it waits.
pub(super) const WARM_WRITE_WAIT: Duration = Duration::from_millis(100);
pub(super) const WARM_WRITE_WAITS: u32 = 10;

/// A list of commands [`each_command`] runs in order under one budget.
pub(in crate::boxside) struct Commands<'a> {
    pub(in crate::boxside) list: &'a [Vec<String>],
    /// The folder they run in.
    pub(in crate::boxside) place: &'a Path,
    /// The budget all of them share, in load-adjusted seconds, `None` for none.
    pub(in crate::boxside) budget: Option<u64>,
    pub(in crate::boxside) of: Of,
}

/// Which of its list's commands a line of [`CommandLines`] speaks of.
pub(in crate::boxside) struct At<'a> {
    pub(in crate::boxside) words: &'a [String],
    /// Its place in the list, from 1.
    pub(in crate::boxside) number: usize,
    pub(in crate::boxside) count: usize,
}

/// What [`each_command`] says as its list runs.
pub(in crate::boxside) trait CommandLines {
    /// The line before a command, if any.
    fn running(&self, at: &At<'_>) -> Option<String>;
    /// The line after a command that passed, in `took`, if any.
    fn passed(&self, at: &At<'_>, took: Duration) -> Option<String>;
    /// The line of a list whose `budget` is spent before a command.
    fn ran_out(&self, budget: u64, at: &At<'_>) -> String;
    /// The line of a command that did not pass, if any; `clean` as [`ended_clean`] says.
    fn failed(&self, ran: &Ran, at: &At<'_>, clean: bool) -> Option<String>;
}

/// A warm-up's lines.
struct WarmLines;

impl CommandLines for WarmLines {
    fn running(&self, _at: &At<'_>) -> Option<String> {
        None
    }

    fn passed(&self, _at: &At<'_>, _took: Duration) -> Option<String> {
        None
    }

    fn ran_out(&self, budget: u64, At { number, count, .. }: &At<'_>) -> String {
        format!("gate: remote warm-up ran out of its {budget} s budget before command {number} of {count}")
    }

    fn failed(&self, _ran: &Ran, At { number, count, .. }: &At<'_>, _clean: bool) -> Option<String> {
        Some(format!("gate: remote warm-up stopped at command {number} of {count}"))
    }
}

/// One list's run of [`each_command`].
struct ListRun<'a, 'b, L> {
    request: &'a Request<'b>,
    commands: &'a Commands<'a>,
    lines: &'a L,
    beat: &'a Beat<'b>,
}

impl<L: CommandLines> ListRun<'_, '_, L> {
    /// The command at `at` run under `timeout`, its lines said: its status and the seconds of the budget it spent; `Err`
    /// as [`command`] gives it.
    fn one(&self, at: &At<'_>, timeout: Option<u64>, console: &mut Console) -> Result<(u32, f64), u32> {
        let beat = self.beat;
        if let Some(line) = self.lines.running(at) {
            beat.say(console, &line);
        }
        beat.adjusted.set(None);
        let began = Instant::now();
        let one = One {
            words: at.words,
            place: self.commands.place,
            timeout,
            of: self.commands.of,
            recorded: false,
        };
        let ran = warm_command(self.request, &one, beat, console)?;
        let spent = command_spent(beat.adjusted.get(), began.elapsed());
        let status = match ran {
            Ran::Exited(status) | Ran::NotStarted(status) => status,
            Ran::Killed(_) => KILLED,
            // A list's command whose client went ends the list as a closed connection, and packs nothing.
            Ran::Gone => return Err(CLOSED_STATUS),
        };
        let said = if status == 0 {
            self.lines.passed(at, began.elapsed())
        } else {
            self.lines.failed(&ran, at, ended_clean(beat))
        };
        if let Some(line) = said {
            beat.say(console, &line);
        }
        Ok((status, spent))
    }
}

/// Each command of `commands` run in order, as a run's command is ([`command`]), `lines` saying how they go: 0 once all
/// passed, else the status of the first that did not, or of a budget spent before a command, said; `Err` as [`command`]
/// gives it, or [`CLOSED_STATUS`] for a client found gone before a command, which is then not started.
pub(in crate::boxside) fn each_command(
    request: &Request<'_>,
    commands: &Commands<'_>,
    lines: &impl CommandLines,
    beat: &Beat<'_>,
    console: &mut Console,
) -> Result<u32, u32> {
    let run = ListRun {
        request,
        commands,
        lines,
        beat,
    };
    let count = commands.list.len();
    let mut spent = 0.0;
    for (index, words) in commands.list.iter().enumerate() {
        if beat.client_gone() {
            return Err(CLOSED_STATUS);
        }
        let at = At {
            words,
            number: index + 1,
            count,
        };
        let budget = commands.budget.map(|budget| (budget, remaining_budget(budget, spent)));
        if let Some((budget, None)) = budget {
            beat.say(console, &lines.ran_out(budget, &at));
            return Ok(KILLED);
        }
        let (status, command) = run.one(&at, budget.and_then(|(_, left)| left), console)?;
        spent += command;
        if status != 0 {
            return Ok(status);
        }
        let left = commands.budget.and_then(|budget| remaining_budget(budget, spent));
        if let (true, Some(left)) = (at.number < count, left) {
            let waited = Instant::now();
            job_name_freed(request.job, beat, Duration::from_secs(left.saturating_mul(BACKSTOP_TIMES)), console);
            spent += gap_spent(waited.elapsed());
        }
    }
    Ok(0)
}

/// The status a run ends on when something other than its own work ended it ([`ended_clean`]) and no status of a
/// command says so: [`CLOSED_STATUS`] for a client gone, else the stop said as one before a command ([`before_the_job`]).
pub(in crate::boxside) fn stopped_status(request: &Request<'_>, beat: &Beat<'_>, console: &mut Console) -> u32 {
    if beat.client_gone() {
        return CLOSED_STATUS;
    }
    before_the_job(beat.stop.look(STARTING_COMMAND), request.job, beat.lock, console).map_or_else(|status| status, |()| FAILED_STATUS)
}

/// One of a list's commands seen to its end as [`command`] sees it, under the interrupted-command record
/// ([`command_record`]): written while the command is still suspended when there is none ([`One::recorded`]), and then
/// removed once the command ended clean ([`removed_if_clean`]); one already there, or a name that cannot be looked at,
/// is left as it is. `Err` as [`command`] gives it.
fn warm_command(request: &Request<'_>, one: &One<'_>, beat: &Beat<'_>, console: &mut Console) -> Result<Ran, u32> {
    let record = command_record(request.work);
    let wrote = fs::symlink_metadata(&record).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    let one = One { recorded: wrote, ..*one };
    let ran = command(request, &one, beat, console)?;
    if wrote {
        removed_if_clean(&record, &ran, beat, console);
    }
    Ok(ran)
}

/// How often a warm-up looks for the name of a command's job to be free before the next.
const JOB_GONE_STEP: Duration = Duration::from_millis(20);
/// How many times the budget left a warm-up waits for a job's name at most, in wall time: the backstop a command's
/// ceiling has.
const BACKSTOP_TIMES: u64 = 5;

/// Returns, whether the name is free, once no job has the name `job`, a stop came (`beat`'s stop signal, its unread line
/// said the first time under the box's output lock), or `limit` of
/// wall time passed: a process its command left and the box ended ([`ended_whole`]) leaves its job's count before its
/// handles close, an inherited handle to the job among them, so the job can outlive its last process for as long as
/// the machine takes to tear those down. A stop is then the next command's stop outcome ([`before_the_job`]); a job
/// still there, or one that cannot be looked for, is left to the next command's job creation, which refuses its name
/// with its own line. A client gone meanwhile, which the heartbeat finds, is not looked for here: [`each_command`]
/// looks for it before the next command.
pub(in crate::boxside) fn job_name_freed(job: &str, beat: &Beat<'_>, limit: Duration, console: &mut Console) -> bool {
    let started = Instant::now();
    while matches!(gate_win32::OpenedJob::open(job), Ok(Some(_))) {
        if started.elapsed() >= limit {
            return false;
        }
        let stopped = {
            // Held, so the line saying the signal cannot be read never lands inside a heartbeat line.
            let _held = beat.lock.lock().unwrap_or_else(PoisonError::into_inner);
            beat.stop.seen(STARTING_COMMAND, console)
        };
        if stopped {
            return false;
        }
        thread::sleep(JOB_GONE_STEP);
    }
    true
}
