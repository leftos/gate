//! The processes a watched job starts, as life the heartbeats count.

use super::*;

/// A job that has used no CPU and has started as many processes as the case stored.
struct Starting(AtomicU64);

impl CpuSource for Starting {
    fn job_reading(&self) -> Result<JobReading, String> {
        Ok(JobReading {
            cpu_ticks: 0,
            started: self.0.load(Ordering::SeqCst),
        })
    }

    fn vm_cpu_ticks(&self) -> Result<Option<u64>, String> {
        Ok(None)
    }
}

#[test]
fn a_started_process_makes_one_beat_due_with_no_cpu() {
    let mut clock = BeatClock::new();
    clock.reset(0);
    assert!(clock.sample(0, 0, 1, 5 * SECOND), "a process started, so a beat is due");
    assert!(!clock.sample(0, 0, 0, 10 * SECOND), "none started since that beat");
}

#[test]
fn a_start_seen_when_no_time_passed_is_carried_to_the_next_sample() {
    let mut clock = BeatClock::new();
    clock.reset(1000);
    assert!(!clock.sample(0, 0, 1, 1000), "no time passed, so no beat");
    assert!(clock.sample(0, 0, 0, 1000 + 5 * SECOND), "the start is carried forward");
}

/// The processes counted before the watch are no beat, a count that stands still writes no line and one that rose
/// writes one.
#[test]
fn the_pump_beats_only_when_the_job_s_count_of_started_processes_rises() {
    let source = Arc::new(Starting(AtomicU64::new(7)));
    let ticker = SetTicker(AtomicU64::new(0));
    let mut state = State::new();
    state.watch(Arc::clone(&source) as Arc<dyn CpuSource>, &ticker);

    let lines: Vec<Option<String>> = (1_u64..)
        .zip([7, 8, 8])
        .map(|(at, started)| {
            source.0.store(started, Ordering::SeqCst);
            ticker.0.store(at * 5 * SECOND, Ordering::SeqCst);
            tick(&mut state, &ticker).line
        })
        .collect();

    assert_eq!(lines, [None, Some("gate-remote-heartbeat: 0".to_string()), None]);
}
