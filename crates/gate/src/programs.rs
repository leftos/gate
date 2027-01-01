//! Which programs used a run's CPU: a tally of the processes of the command's job by the program each ran, and the
//! log line that names the ones that used the most.

use std::cmp::Reverse;
use std::collections::HashMap;

use gate_win32::JobEvent;
use gate_wire::stamp::{self, ProgramCpu};
use jiff::SignedDuration;

/// The most programs the line names.
const PROGRAMS_CAP: usize = 5;
/// What a process whose program could not be read counts under; no file name can be it.
const UNKNOWN: &str = "?";

/// What the processes of a command's job used, by program, told of each [`JobEvent`] in order.
#[derive(Debug, Default)]
pub(crate) struct Programs {
    /// The program of each process now in the job, by its pid: its key in [`Programs::used`].
    running: HashMap<u32, String>,
    /// What each program used, by its file name in lower case.
    used: HashMap<String, Used>,
}

/// What one program's processes used.
#[derive(Debug)]
struct Used {
    /// Its file name as it was first seen.
    name: String,
    /// The CPU of its processes that have ended with a known figure.
    cpu: SignedDuration,
    /// How many those are.
    processes: u32,
}

impl Programs {
    /// Takes `event`: a spawn says which program its pid runs, whatever ran under a reused pid before, and an exit
    /// adds the process and its CPU to that program, unless the CPU is unknown.
    pub(crate) fn add(&mut self, event: &JobEvent) {
        match event {
            JobEvent::Spawned { pid, image, .. } => {
                let key = self.seen(image.as_deref().unwrap_or(UNKNOWN));
                self.running.insert(*pid, key);
            }
            JobEvent::Exited { pid, cpu, .. } => {
                let key = self.running.remove(pid).unwrap_or_else(|| self.seen(UNKNOWN));
                if let (Some(cpu), Some(used)) = (cpu, self.used.get_mut(&key)) {
                    used.cpu = used.cpu.saturating_add(*cpu);
                    used.processes += 1;
                }
            }
            JobEvent::Missed { .. } | JobEvent::Left { .. } | JobEvent::Stopped { .. } => {}
        }
    }

    /// The key of the program `name` in [`Programs::used`], where it is put when it was not seen before.
    fn seen(&mut self, name: &str) -> String {
        let key = name.to_lowercase();
        self.used.entry(key.clone()).or_insert_with(|| Used {
            name: name.to_owned(),
            cpu: SignedDuration::ZERO,
            processes: 0,
        });
        key
    }

    /// The line naming the [`PROGRAMS_CAP`] programs that used the most CPU, most first, then by more processes, then
    /// by name ([`stamp::programs_text`]); `None` when no process ended with a known figure.
    pub(crate) fn text(&self) -> Option<String> {
        let mut known: Vec<(&String, &Used)> = self.used.iter().filter(|(_, used)| used.processes > 0).collect();
        known.sort_by_key(|(key, used)| (Reverse(used.cpu), Reverse(used.processes), *key));
        let most: Vec<ProgramCpu<'_>> = known
            .into_iter()
            .take(PROGRAMS_CAP)
            .map(|(_, used)| ProgramCpu {
                name: &used.name,
                cpu: used.cpu,
                processes: used.processes,
            })
            .collect();
        (!most.is_empty()).then(|| stamp::programs_text(&most))
    }
}

#[cfg(test)]
mod tests {
    use gate_win32::JobEvent;
    use jiff::{SignedDuration, Timestamp};

    use super::Programs;

    /// The process `pid` starting, running `image`.
    fn spawned(pid: u32, image: Option<&str>) -> JobEvent {
        JobEvent::Spawned {
            pid,
            ppid: None,
            image: image.map(str::to_owned),
            at: Timestamp::UNIX_EPOCH,
        }
    }

    /// The process `pid` ending, having used `tenths` tenths of a second of CPU.
    fn exited(pid: u32, tenths: Option<i64>) -> JobEvent {
        JobEvent::Exited {
            pid,
            code: Some(0),
            at: None,
            ran: None,
            cpu: tenths.map(|tenths| SignedDuration::from_millis(tenths * 100)),
        }
    }

    /// The line of a job whose events were `events`.
    fn text_of(events: &[JobEvent]) -> Option<String> {
        let mut programs = Programs::default();
        for event in events {
            programs.add(event);
        }
        programs.text()
    }

    #[test]
    fn a_reused_pid_counts_under_the_program_that_holds_it() {
        let after_an_exit = [
            spawned(7, Some("cl.exe")),
            exited(7, Some(20)),
            spawned(7, Some("link.exe")),
            exited(7, Some(10)),
        ];
        assert_eq!(
            text_of(&after_an_exit).as_deref(),
            Some("gate: cpu by program: cl.exe 2.0 s in 1, link.exe 1.0 s in 1")
        );

        let without_one = [spawned(7, Some("cl.exe")), spawned(7, Some("link.exe")), exited(7, Some(10))];
        assert_eq!(text_of(&without_one).as_deref(), Some("gate: cpu by program: link.exe 1.0 s in 1"));
    }

    #[test]
    fn names_differing_in_case_are_one_program() {
        let events = [
            spawned(1, Some("CL.exe")),
            spawned(2, Some("cl.EXE")),
            exited(2, Some(5)),
            exited(1, Some(10)),
        ];

        assert_eq!(
            text_of(&events).as_deref(),
            Some("gate: cpu by program: CL.exe 1.5 s in 2"),
            "the name as first seen"
        );
    }

    #[test]
    fn the_five_with_the_most_cpu_are_named_most_first() {
        // b.exe and c.exe used as much as a.exe's two processes; f.exe used the least.
        let events = [
            spawned(1, Some("f.exe")),
            spawned(2, Some("c.exe")),
            spawned(3, Some("b.exe")),
            spawned(4, Some("a.exe")),
            spawned(5, Some("a.exe")),
            spawned(6, None),
            spawned(7, Some("top.exe")),
            exited(1, Some(1)),
            exited(2, Some(20)),
            exited(3, Some(20)),
            exited(4, Some(10)),
            exited(5, Some(10)),
            exited(6, Some(5)),
            exited(7, Some(90)),
        ];

        assert_eq!(
            text_of(&events).as_deref(),
            Some("gate: cpu by program: top.exe 9.0 s in 1, a.exe 2.0 s in 2, b.exe 2.0 s in 1, c.exe 2.0 s in 1, ? 0.5 s in 1")
        );
    }

    #[test]
    fn an_exit_without_a_figure_is_left_out() {
        let events = [
            spawned(1, Some("cl.exe")),
            spawned(2, Some("cl.exe")),
            spawned(3, Some("link.exe")),
            exited(1, Some(10)),
            exited(2, None),
            exited(3, None),
        ];

        assert_eq!(text_of(&events).as_deref(), Some("gate: cpu by program: cl.exe 1.0 s in 1"));
    }

    #[test]
    fn no_figure_gives_no_line() {
        assert_eq!(text_of(&[]), None);
        let events = [
            spawned(1, Some("cl.exe")),
            exited(1, None),
            spawned(2, Some("link.exe")),
            JobEvent::Left { pid: 2 },
        ];
        assert_eq!(text_of(&events), None);
    }
}
