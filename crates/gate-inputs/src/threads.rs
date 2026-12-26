//! Work over indexed items on several threads, answered in index order: [`in_order`] runs one call per index, stops
//! taking new indices once a call fails or `go_on` says no, and reports the error of the lowest failed index.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::Builder;
use std::time::Duration;

/// How long the calling thread waits for a worker's report before asking `go_on` again.
const POLL: Duration = Duration::from_millis(100);

/// Each index's answer, `None` until a worker sends it.
type Answers<T, E> = Vec<Option<Result<T, E>>>;

/// The number of threads to run at once: the machine's available parallelism, 1 when it cannot be read, and at most
/// `most`.
#[must_use]
pub fn parallelism(most: usize) -> usize {
    std::thread::available_parallelism().map_or(1, NonZeroUsize::get).min(most)
}

/// The shared state of one [`in_order`] run's workers: the count of indices, the next one to take, whether a call
/// failed (workers take no new index, and `work` never sees it), and whether `go_on` said no (workers take no new
/// index, and `work`'s second argument reads it).
struct Workers {
    count: usize,
    next: AtomicUsize,
    failed: AtomicBool,
    stopped: AtomicBool,
}

/// Runs `work` for each index of `0..count` on up to `threads` threads, answering each index's result in index order,
/// else the error of the lowest index that failed, or `None` once `go_on` said no.
///
/// Workers take the next index from a shared counter and take no new one once a call failed or `go_on` said no. A
/// failed call does not stop calls below it: every index below a failed one runs to its own end, so the lowest failed
/// index is the first error in order. `work`'s second argument says whether to go on: on a worker it reads the stop
/// flag that `go_on` sets, never the failure, and a `work` that runs long asks it between buffers. The calling thread
/// takes the results from a channel and asks `go_on` after each and at least every [`POLL`] while none comes. When no
/// worker could be started, or `threads` or `count` is 1 or less, the calling thread does the work itself, asking
/// `go_on` before each index and handing `go_on` itself to `work`. Every worker has stopped before it returns. A
/// worker's panic propagates once the other workers finish.
pub fn in_order<T: Send, E: Send>(
    count: usize,
    threads: usize,
    work: &(impl Fn(usize, &dyn Fn() -> bool) -> Result<T, E> + Sync),
    go_on: &dyn Fn() -> bool,
) -> Option<Result<Vec<T>, E>> {
    if count <= 1 || threads <= 1 {
        return sequential(count, work, go_on);
    }
    let workers = Workers {
        count,
        next: AtomicUsize::new(0),
        failed: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
    };
    let (sender, receiver) = mpsc::channel::<(usize, Result<T, E>)>();
    let outcome = std::thread::scope(|scope| -> Option<(Answers<T, E>, bool)> {
        let mut started = 0_usize;
        for _ in 0..threads.min(count) {
            let sender = sender.clone();
            let workers = &workers;
            let worker = move || work_all(workers, work, &sender);
            if Builder::new().spawn_scoped(scope, worker).is_ok() {
                started += 1;
            }
        }
        if started == 0 {
            return None;
        }
        drop(sender);
        Some(receive(&receiver, count, go_on, &workers.stopped))
    });
    let Some((answers, stopped)) = outcome else {
        return sequential(count, work, go_on);
    };
    if stopped {
        return None;
    }
    ordered(answers)
}

/// Takes the next index from `workers` and runs `work` on it until no index is left, a call failed or `go_on` said no.
/// A failed call marks `workers.failed`, which `work` never sees, and sends its answer so the lowest failed index is
/// reported in order.
fn work_all<T: Send, E: Send>(
    workers: &Workers,
    work: &(impl Fn(usize, &dyn Fn() -> bool) -> Result<T, E> + Sync),
    sender: &mpsc::Sender<(usize, Result<T, E>)>,
) {
    let going = || !workers.stopped.load(Ordering::Acquire);
    while !workers.failed.load(Ordering::Acquire) && !workers.stopped.load(Ordering::Acquire) {
        let index = workers.next.fetch_add(1, Ordering::Relaxed);
        if index >= workers.count {
            break;
        }
        let answer = work(index, &going);
        if answer.is_err() {
            workers.failed.store(true, Ordering::Release);
        }
        if sender.send((index, answer)).is_err() {
            break;
        }
    }
}

/// Takes the workers' answers into their indices, asking `go_on` after each and at least every [`POLL`] while none
/// comes; marks `stopped` and answers `true` once `go_on` says no. Stops once every worker has dropped its sender.
fn receive<T, E>(
    receiver: &mpsc::Receiver<(usize, Result<T, E>)>,
    count: usize,
    go_on: &dyn Fn() -> bool,
    stopped: &AtomicBool,
) -> (Answers<T, E>, bool) {
    let mut answers: Answers<T, E> = (0..count).map(|_| None).collect();
    loop {
        let asked = match receiver.recv_timeout(POLL) {
            Ok((index, answer)) => {
                answers[index] = Some(answer);
                true
            }
            Err(RecvTimeoutError::Timeout) => true,
            Err(RecvTimeoutError::Disconnected) => false,
        };
        if !asked {
            return (answers, false);
        }
        if !go_on() {
            stopped.store(true, Ordering::Release);
            return (answers, true);
        }
    }
}

/// Each index's answer in index order, or the error of the lowest index that failed; `None` when an index has no
/// answer, which only a worker's panic leaves.
fn ordered<T, E>(answers: Answers<T, E>) -> Option<Result<Vec<T>, E>> {
    let mut results = Vec::with_capacity(answers.len());
    for answer in answers {
        match answer {
            Some(Ok(value)) => results.push(value),
            Some(Err(error)) => return Some(Err(error)),
            None => return None,
        }
    }
    Some(Ok(results))
}

/// Runs `work` for each index of `0..count` in order on the calling thread, asking `go_on` before each index and
/// handing `go_on` itself to `work`; `None` once `go_on` says no, else the results or the first error.
fn sequential<T, E>(count: usize, work: &impl Fn(usize, &dyn Fn() -> bool) -> Result<T, E>, go_on: &dyn Fn() -> bool) -> Option<Result<Vec<T>, E>> {
    let mut results = Vec::with_capacity(count);
    for index in 0..count {
        if !go_on() {
            return None;
        }
        match work(index, go_on) {
            Ok(value) => results.push(value),
            Err(error) => return Some(Err(error)),
        }
    }
    Some(Ok(results))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot take its locks must fail loudly")]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::thread::ThreadId;
    use std::time::{Duration, Instant};

    use super::in_order;

    /// A wait no passing test reaches: a wait that outlasts it fails as "hung".
    const HANG_GUARD: Duration = Duration::from_secs(60);

    /// The threads that reached a test's work and whether index 2 has been entered.
    #[derive(Default)]
    struct Arrivals {
        seen: Vec<ThreadId>,
        last_entered: bool,
    }

    /// Two thread ids reach the work together, and index 0 is held until index 2 has been entered, so results kept in
    /// arrival order fail. The answers come back in index order. A one-thread run holds index 0 at the condvar until
    /// the hang guard fails it as hung.
    #[test]
    fn in_order_runs_on_more_than_one_thread_in_index_order() {
        let arrivals = Mutex::new(Arrivals::default());
        let entered_last = Condvar::new();
        let work = |index: usize, _go_on: &dyn Fn() -> bool| -> io::Result<String> {
            let mut state = arrivals.lock().expect("the arrivals' lock is not poisoned");
            let id = std::thread::current().id();
            if !state.seen.contains(&id) {
                state.seen.push(id);
            }
            if index == 2 {
                state.last_entered = true;
                entered_last.notify_all();
            }
            if index == 0 {
                let deadline = Instant::now() + HANG_GUARD;
                while !state.last_entered {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let (guard, waited) = entered_last.wait_timeout(state, left).expect("the arrivals' lock is not poisoned");
                    state = guard;
                    if waited.timed_out() {
                        return Err(io::Error::other(format!("hung: index 2 was not entered within {HANG_GUARD:?}")));
                    }
                }
            }
            Ok(format!("value-{index}"))
        };

        let answers = in_order(3, 2, &work, &|| true).expect("go_on says yes").expect("all three finish");

        assert_eq!(answers, ["value-0", "value-1", "value-2"], "each index's answer in index order");
        let state = arrivals.lock().expect("the arrivals' lock is not poisoned");
        assert_eq!(state.seen.len(), 2, "two different threads ran the work");
    }

    /// Two failing indices, of which the later fails first while the earlier is held until it has, report the earlier
    /// index's error.
    #[test]
    fn in_order_reports_the_error_of_the_lowest_failed_index() {
        let later_failed = Mutex::new(false);
        let failed = Condvar::new();
        let work = |index: usize, _go_on: &dyn Fn() -> bool| -> io::Result<()> {
            if index == 0 {
                let mut state = later_failed.lock().expect("the failure's lock is not poisoned");
                let deadline = Instant::now() + HANG_GUARD;
                while !*state {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let (guard, waited) = failed.wait_timeout(state, left).expect("the failure's lock is not poisoned");
                    state = guard;
                    if waited.timed_out() {
                        return Err(io::Error::other(format!("hung: index 1 did not fail within {HANG_GUARD:?}")));
                    }
                }
                Err(io::Error::other("earlier"))
            } else {
                *later_failed.lock().expect("the failure's lock is not poisoned") = true;
                failed.notify_all();
                Err(io::Error::other("later"))
            }
        };

        let answer = in_order(2, 2, &work, &|| true);

        assert_eq!(
            answer.map(|result| result.map_err(|error| error.to_string())),
            Some(Err("earlier".to_owned()))
        );
    }

    /// After index 0 fails, not all 10,000 indices are run. The other indices sleep 10 ms each, so running them all
    /// would take most of a minute on two threads, while a stop that works ends far sooner on any machine. Nothing
    /// asserts a time.
    #[test]
    fn a_failed_call_stops_in_order_before_every_index_is_run() {
        let ran = AtomicUsize::new(0);
        let work = |index: usize, _go_on: &dyn Fn() -> bool| -> io::Result<()> {
            ran.fetch_add(1, Ordering::Relaxed);
            if index == 0 {
                Err(io::Error::other("denied"))
            } else {
                std::thread::sleep(Duration::from_millis(10));
                Ok(())
            }
        };

        let answer = in_order(10_000, 2, &work, &|| true);

        assert_eq!(
            answer.map(|result| result.map_err(|error| error.to_string())),
            Some(Err("denied".to_owned()))
        );
        let count = ran.load(Ordering::Relaxed);
        assert!(count < 10_000, "fewer calls than indices: {count}");
    }

    /// The gate between the test's work and its `go_on`: work waits until `go_on` has said no, and `go_on` waits until
    /// work has started.
    #[derive(Default)]
    struct Gate {
        started: usize,
        asked: bool,
    }

    /// The test's shared state: how many times `go_on` was asked, whether index 1 may run, whether index 1's call has
    /// returned, and whether index 0 may ask its second argument.
    #[derive(Default)]
    struct State {
        asks: usize,
        let_index_fail: bool,
        index_one_returned: bool,
        release_zero: bool,
    }

    /// Index 0 waits until index 1 has failed and its failure is recorded, then asks its second argument: the failure
    /// does not tell it to stop, so index 0 succeeds and the result is index 1's own error. The calling thread's first
    /// `go_on` ask (made while no answer comes) lets index 1 fail; its next ask, after index 1's answer has come and
    /// its worker has recorded the failure, releases index 0.
    #[test]
    fn a_failed_call_does_not_stop_a_lower_one_still_running() {
        let state = Mutex::new(State::default());
        let may_fail = Condvar::new();
        let may_ask = Condvar::new();
        let work = |index: usize, going: &dyn Fn() -> bool| -> io::Result<()> {
            let mut guard = state.lock().expect("the state's lock is not poisoned");
            let deadline = Instant::now() + HANG_GUARD;
            if index == 0 {
                while !guard.release_zero {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let (next, waited) = may_ask.wait_timeout(guard, left).expect("the state's lock is not poisoned");
                    guard = next;
                    if waited.timed_out() {
                        return Err(io::Error::other(format!("hung: index 0 was not released within {HANG_GUARD:?}")));
                    }
                }
                drop(guard);
                if going() { Ok(()) } else { Err(io::Error::other("told to stop")) }
            } else {
                while !guard.let_index_fail {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let (next, waited) = may_fail.wait_timeout(guard, left).expect("the state's lock is not poisoned");
                    guard = next;
                    if waited.timed_out() {
                        return Err(io::Error::other(format!("hung: go_on was not asked within {HANG_GUARD:?}")));
                    }
                }
                guard.index_one_returned = true;
                Err(io::Error::other("failed"))
            }
        };
        let go_on = || {
            let mut guard = state.lock().expect("the state's lock is not poisoned");
            guard.asks += 1;
            if guard.asks == 1 {
                guard.let_index_fail = true;
                may_fail.notify_all();
            } else if guard.index_one_returned && !guard.release_zero {
                guard.release_zero = true;
                may_ask.notify_all();
            }
            true
        };

        let answer = in_order(2, 2, &work, &go_on);

        assert_eq!(
            answer.map(|result| result.map_err(|error| error.to_string())),
            Some(Err("failed".to_owned())),
            "index 1's own error, not index 0 being told to stop"
        );
    }

    /// `go_on` says no once work has started: fewer than all 10,000 indices are run and the answer is `None`.
    #[test]
    fn a_go_on_that_says_no_stops_in_order_and_answers_none() {
        let gate = Mutex::new(Gate::default());
        let entered = Condvar::new();
        let release = Condvar::new();
        let ran = AtomicUsize::new(0);
        let work = |_index: usize, _go_on: &dyn Fn() -> bool| -> io::Result<()> {
            ran.fetch_add(1, Ordering::Relaxed);
            let mut state = gate.lock().expect("the gate's lock is not poisoned");
            state.started += 1;
            entered.notify_all();
            let deadline = Instant::now() + HANG_GUARD;
            while !state.asked {
                let left = deadline.saturating_duration_since(Instant::now());
                let (guard, waited) = release.wait_timeout(state, left).expect("the gate's lock is not poisoned");
                state = guard;
                if waited.timed_out() {
                    return Err(io::Error::other(format!("hung: go_on was never asked within {HANG_GUARD:?}")));
                }
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(10));
            Ok(())
        };
        let go_on = || {
            let mut state = gate.lock().expect("the gate's lock is not poisoned");
            let deadline = Instant::now() + HANG_GUARD;
            while state.started == 0 {
                let left = deadline.saturating_duration_since(Instant::now());
                let (guard, waited) = entered.wait_timeout(state, left).expect("the gate's lock is not poisoned");
                state = guard;
                assert!(!waited.timed_out(), "hung: no work started before go_on was asked");
            }
            state.asked = true;
            release.notify_all();
            false
        };

        let answer = in_order(10_000, 2, &work, &go_on);

        assert!(answer.is_none(), "a go_on that says no answers None");
        let count = ran.load(Ordering::Relaxed);
        assert!(count < 10_000, "fewer calls than indices: {count}");
    }
}
