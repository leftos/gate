//! The builder's load over a short window, said before a critical run's command starts and after it ended, as the
//! Windows box says it: the machine's busy cores outside the box, the busiest processes, the builder's other slot
//! claims. A process another user owns cannot be read and is left out, its CPU counted unattributed. Every value that
//! cannot be read becomes a line saying so; nothing here fails the run.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use gate_wire::load::{CpuFigures, ProcessLoad, When, builder_claim_lines, busy_share, cpu_lines, gained_cores};
use gate_wire::slots::SLOTS;

use crate::command::Launch;
use crate::console::{GAT, LineSink, Output, Stream};
use crate::cpu::{LoadTotals, ProcessSnapshot, all_processes, host_cpu_load};
use crate::lines::CommandEnd;
use crate::run::stop_marked;
use crate::slots;

/// Says the start window of a critical run, just before its command starts; true when it was said. Nothing for any
/// other run, and nothing when less than the window's length is left of the hold or the run is stopped, which the
/// existing checks then decide.
pub(crate) fn started<S: LineSink>(launch: &Launch<'_>, output: &Output<S>) -> bool {
    let due = launch.hold.is_some_and(|hold| hold.left() >= hold.window) && !stopped(launch);
    if due {
        said(launch, When::Start, output);
    }
    due
}

/// Says the end window of a run that said its start window, as `measured` tells, once its command and what it left have
/// ended as `end`; nothing for a command that never ran, once the run is stopped, or once the client is gone.
pub(crate) fn ended<S: LineSink>(measured: bool, launch: &Launch<'_>, end: CommandEnd, output: &Output<S>) {
    let ran = matches!(end, CommandEnd::Exited(_) | CommandEnd::Signalled(_) | CommandEnd::Killed(_));
    if measured && ran && !output.client_gone() && !stopped(launch) {
        said(launch, When::End, output);
    }
}

/// Whether a `box stop` marked the run `launch` is of. A marker that cannot be read counts as none; the look before the
/// command starts says so.
fn stopped(launch: &Launch<'_>) -> bool {
    matches!(stop_marked(launch.work, launch.job), Ok(true))
}

/// Measures the window `when` of the run `launch` and says its lines together.
fn said<S: LineSink>(launch: &Launch<'_>, when: When, output: &Output<S>) {
    let Some(hold) = launch.hold else {
        return;
    };
    let lines = window_lines(when, hold.window, launch.sampler_fails(), Path::new(hold.root));
    let lines: Vec<_> = lines.iter().map(|line| (Stream::Err, GAT, line.as_str())).collect();
    // A client that has gone has no one left to tell; the run's own next look finds it gone.
    let _ = output.say_together(&lines);
}

/// The lines of one window of `length` under the box's root `root`; a `failing` sampler's window says it cannot read the
/// CPU counters.
fn window_lines(when: When, length: Duration, failing: bool, root: &Path) -> Vec<String> {
    let at = when.prefix();
    let mut problems = Vec::new();
    let before = listed(&mut problems, "cannot list the processes");
    let mut totals = LoadTotals::default();
    let first = cpu_times(&mut totals, failing);
    let began = Instant::now();
    thread::sleep(length);
    let second = cpu_times(&mut totals, failing);
    let after = listed(&mut problems, "cannot list the processes at the window's end");
    let seconds = began.elapsed().as_secs_f64();
    let processes = loads(&before, &after, seconds);
    let busy = first.and_then(|(idle, total)| {
        let (later_idle, later_total) = second?;
        busy_share(later_idle.saturating_sub(idle), later_total.saturating_sub(total))
    });
    let mut lines = cpu_lines(
        when,
        &CpuFigures {
            seconds,
            processors: thread::available_parallelism().map_or(1, std::num::NonZero::get),
            busy: &busy,
            processes: &processes,
            own: &HashSet::from([std::process::id()]),
        },
    );
    lines.push(format!("{at}: GPU use is not read on macOS"));
    lines.extend(builder_claim_lines(when, claims(root)));
    lines.extend(problems.iter().map(|problem| format!("{at}: {problem}")));
    lines
}

/// The processes now, or none, `what` and why added to `problems`.
fn listed(problems: &mut Vec<String>, what: &str) -> Vec<ProcessSnapshot> {
    all_processes().unwrap_or_else(|why| {
        problems.push(format!("{what}: {why}"));
        Vec::new()
    })
}

/// The machine's idle and total ticks since the first read into `totals`, or why they cannot be read.
fn cpu_times(totals: &mut LoadTotals, failing: bool) -> Result<(u64, u64), String> {
    if failing {
        return Err("cannot read the system's CPU times: --test-box-sampler-fail (test seam only)".to_owned());
    }
    let ticks = host_cpu_load().map_err(|why| format!("cannot read the system's CPU times: {why}"))?;
    let times = totals.add(ticks);
    Ok((times.idle, times.kernel.saturating_add(times.user)))
}

/// The processes of both lists, matched by pid and start, each with the cores it used over `seconds`.
fn loads(before: &[ProcessSnapshot], after: &[ProcessSnapshot], seconds: f64) -> Vec<ProcessLoad> {
    let after: HashMap<(u32, u64), u64> = after.iter().map(|process| ((process.pid, process.start), process.cpu)).collect();
    before
        .iter()
        .filter_map(|process| {
            let now = after.get(&(process.pid, process.start))?;
            Some(ProcessLoad {
                name: process.name.clone(),
                pid: process.pid,
                cores: gained_cores(process.cpu, *now, seconds),
            })
        })
        .collect()
}

/// The builder's slot claims under `root`, none for a root with no `slots/`.
fn claims(root: &Path) -> Result<Vec<(usize, Option<String>)>, String> {
    Ok(slots::claims_at(&root.join(SLOTS))?.unwrap_or_default())
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a case whose root or file cannot be made or removed must fail loudly")]
mod tests {
    use gate_wire::slots::SLOTS;

    use super::{claims, loads};
    use crate::cpu::ProcessSnapshot;

    fn process(pid: u32, start: u64, cpu: u64) -> ProcessSnapshot {
        ProcessSnapshot {
            pid,
            start,
            name: format!("p{pid}"),
            cpu,
        }
    }

    #[test]
    fn a_plain_file_where_the_slots_folder_belongs_is_said() {
        let root = std::env::temp_dir().join(format!("gate-load-slots-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("the root is made");
        std::fs::write(root.join(SLOTS), "not a folder").expect("the file is written");

        let claims = claims(&root);

        std::fs::remove_dir_all(&root).expect("the root is removed");
        assert!(matches!(&claims, Err(why) if why.ends_with("it is not a plain folder")), "{claims:?}");
    }

    #[test]
    fn loads_match_processes_by_pid_and_start() {
        let before = [process(1, 10, 0), process(2, 10, 0), process(3, 10, 0)];
        let after = [process(1, 10, 20_000_000), process(2, 11, 30_000_000)];

        let loads = loads(&before, &after, 2.0);

        assert_eq!(loads.len(), 1, "a reused pid and an ended process are left out: {loads:?}");
        assert!((loads[0].cores - 1.0).abs() < 1e-9, "{loads:?}");
    }
}
