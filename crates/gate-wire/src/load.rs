//! The wording of a load window from plain figures, shared by the PC's block of a run holding the machine alone and by
//! the blocks each box says of a critical run. No operating system call is made here.

use std::collections::HashSet;
use std::time::Duration;

use crate::slots::{CRITICAL_SLOT, Claim};

/// How long a window measures, unless the suite's seam shortens it.
pub const WINDOW: Duration = Duration::from_secs(3);
/// How many processes a window lists at most, busiest first.
pub const LISTED: usize = 8;
/// The cores a process must use, strictly more than, to be listed.
pub const LISTED_FLOOR: f64 = 0.01;
/// The characters of another run's command its load line shows at most, so the line stays far shorter than the
/// console tail's cut and the tail still finds the block.
pub const COMMAND_SHOWN: usize = 200;
/// Ticks of 100 ns in a second.
const TICKS_PER_SECOND: f64 = 10_000_000.0;

/// Which end of the held machine a window measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// Before the command starts.
    Start,
    /// After the command and what it left have ended.
    End,
}

impl When {
    /// The start of every line of the window.
    #[must_use]
    pub fn prefix(self) -> &'static str {
        match self {
            When::Start => "gate: load at start",
            When::End => "gate: load at end",
        }
    }
}

/// One process's CPU over a window.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessLoad {
    pub name: String,
    pub pid: u32,
    pub cores: f64,
}

/// What a window read of the machine's CPU.
#[derive(Clone, Copy, Debug)]
pub struct CpuFigures<'a> {
    pub seconds: f64,
    pub processors: usize,
    /// The share of the machine's processors that were busy, from 0 to 1, or why it cannot be read.
    pub busy: &'a Result<f64, String>,
    /// Every process listed at both ends of the window, those of the run's own tree among them.
    pub processes: &'a [ProcessLoad],
    /// The pids of the run's own tree.
    pub own: &'a HashSet<u32>,
}

/// The CPU lines of the window at `when`: the headline, the busiest processes outside the run's own tree and the
/// unattributed remainder; when the machine's busy cores cannot be read, the line saying why and the processes.
#[must_use]
pub fn cpu_lines(when: When, figures: &CpuFigures<'_>) -> Vec<String> {
    let at = when.prefix();
    let (own, outside): (Vec<&ProcessLoad>, Vec<&ProcessLoad>) = figures.processes.iter().partition(|process| figures.own.contains(&process.pid));
    let mut busiest: Vec<&ProcessLoad> = outside.into_iter().filter(|process| process.cores > LISTED_FLOOR).collect();
    busiest.sort_by(|a, b| b.cores.total_cmp(&a.cores).then(a.pid.cmp(&b.pid)));
    busiest.truncate(LISTED);
    let listed = busiest
        .iter()
        .map(|process| format!("{at}:   {} {} {:.2} cores", process.name, process.pid, process.cores));
    let share = match figures.busy {
        Ok(share) => *share,
        Err(why) => return std::iter::once(format!("{at}: {why}")).chain(listed).collect(),
    };
    let own_cores: f64 = own.iter().map(|process| process.cores).sum();
    let listed_cores: f64 = busiest.iter().map(|process| process.cores).sum();
    let busy = (share * processors_f64(figures.processors) - own_cores).max(0.0);
    let unattributed = (busy - listed_cores).max(0.0);
    let headline = format!(
        "{at} over {:.1} s: {busy:.2} of {} cores busy outside this gate",
        figures.seconds, figures.processors
    );
    std::iter::once(headline)
        .chain(listed)
        .chain(std::iter::once(format!("{at}:   unattributed {unattributed:.2} cores")))
        .collect()
}

/// The lines of the builder's other slot claims at `when`, `claims` being each claim file's slot and text as a look
/// without the drain lock reads them, or why the slots could not be read. The critical claim is the run's own and is
/// left out; with no other claim, `other gates: none`.
#[must_use]
pub fn builder_claim_lines(when: When, claims: Result<Vec<(usize, Option<String>)>, String>) -> Vec<String> {
    let at = when.prefix();
    let mut claims = match claims {
        Ok(claims) => claims,
        Err(why) => return vec![format!("{at}: other gates: {why}")],
    };
    claims.retain(|(slot, _)| *slot != CRITICAL_SLOT);
    claims.sort_by_key(|(slot, _)| *slot);
    if claims.is_empty() {
        return vec![format!("{at}: other gates: none")];
    }
    claims
        .into_iter()
        .map(|(slot, text)| match text.and_then(|text| Claim::of(&text).ok()) {
            Some(claim) => format!("{at}: other gate holds slot {slot}: {}", claim.named()),
            None => format!("{at}: other gates: the claim of slot {slot} cannot be read"),
        })
        .collect()
}

/// `command` as one line of at most [`COMMAND_SHOWN`] characters: its line breaks become spaces, and a longer one is
/// cut after a whole character and ends in `…`.
#[must_use]
pub fn shown_command(command: &str) -> String {
    let one_line = command.replace(['\r', '\n'], " ");
    if one_line.chars().count() <= COMMAND_SHOWN {
        return one_line;
    }
    one_line.chars().take(COMMAND_SHOWN - 1).chain(['…']).collect()
}

/// The share of the processors' time spent busy, from 0 to 1, when `total` ticks of it passed, `idle` of them idle; or
/// that the times did not move.
///
/// # Errors
///
/// `total` is 0.
pub fn busy_share(idle: u64, total: u64) -> Result<f64, String> {
    if total == 0 {
        return Err("the system's CPU times did not move over the window".to_owned());
    }
    Ok(ticks_f64(total.saturating_sub(idle)) / ticks_f64(total))
}

/// The cores a process used gaining `after - before` ticks of 100 ns of CPU over `seconds`.
#[must_use]
pub fn gained_cores(before: u64, after: u64, seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return 0.0;
    }
    ticks_f64(after.saturating_sub(before)) / TICKS_PER_SECOND / seconds
}

/// A count of ticks as a float; a count past 2^53 loses its lowest digits, which no window's gain reaches.
#[expect(clippy::cast_precision_loss, reason = "a window's ticks stay far below 2^53")]
fn ticks_f64(ticks: u64) -> f64 {
    ticks as f64
}

/// A processor count as a float.
#[expect(clippy::cast_precision_loss, reason = "a processor count stays far below 2^53")]
fn processors_f64(processors: usize) -> f64 {
    processors as f64
}

#[cfg(test)]
mod tests {
    use super::{When, builder_claim_lines};
    use crate::slots::{CRITICAL_SLOT, Claim, HoldClaim, SessionClaim, SessionKind};

    fn hold(holder: &str) -> String {
        Claim::Hold(HoldClaim {
            holder: holder.to_owned(),
            ceiling: 60,
            pid: 7,
            started: "2026-01-01T00:00:00Z".to_owned(),
        })
        .text()
    }

    #[test]
    fn the_builder_s_load_claims_leave_out_the_critical_one_and_say_none() {
        let own = vec![(CRITICAL_SLOT, Some(hold("own")))];

        assert_eq!(builder_claim_lines(When::Start, Ok(own)), ["gate: load at start: other gates: none"]);
    }

    #[test]
    fn the_builder_s_load_claims_are_said_by_slot() {
        let claims = vec![(2, Some("{".to_owned())), (0, Some(hold("ci")))];

        assert_eq!(
            builder_claim_lines(When::End, Ok(claims)),
            [
                "gate: load at end: other gate holds slot 0: ci",
                "gate: load at end: other gates: the claim of slot 2 cannot be read",
            ]
        );
    }

    fn session(repo: &str, command: &str) -> Vec<(usize, Option<String>)> {
        let claim = Claim::Session(SessionClaim {
            session: "s1".to_owned(),
            pc: "pc1".to_owned(),
            repo: repo.to_owned(),
            command: command.to_owned(),
            taken: "2026-01-01T00:00:00Z".to_owned(),
            kind: SessionKind::Ordinary,
        });
        vec![(1, Some(claim.text()))]
    }

    #[test]
    fn a_session_claim_with_no_command_is_named_by_its_repo() {
        assert_eq!(
            builder_claim_lines(When::Start, Ok(session("repo1", ""))),
            ["gate: load at start: other gate holds slot 1: repo1"]
        );
    }

    #[test]
    fn a_session_claim_is_named_by_its_repo_and_command() {
        assert_eq!(
            builder_claim_lines(When::Start, Ok(session("repo1", "cargo test"))),
            ["gate: load at start: other gate holds slot 1: repo1: cargo test"]
        );
    }

    #[test]
    fn a_claim_s_repo_holding_a_control_character_is_escaped() {
        assert_eq!(
            builder_claim_lines(When::End, Ok(session("re\u{1b}po", ""))),
            [format!("gate: load at end: other gate holds slot 1: {}", crate::escaped("re\u{1b}po"))]
        );
    }

    #[test]
    fn a_builder_whose_slots_cannot_be_read_says_why() {
        assert_eq!(
            builder_claim_lines(When::Start, Err("cannot list x".to_owned())),
            ["gate: load at start: other gates: cannot list x"]
        );
    }
}
