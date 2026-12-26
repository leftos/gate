//! A file call that fails while Windows is short of memory, tried again for a bounded time in a box that waits
//! ([`wait_here`]) and made once everywhere else: [`patient`] for a call that can be made again as it is, [`Patient`]
//! for the reads of a file.

use std::io::{self, Read, Seek, SeekFrom};
use std::mem;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use gate_args::BoxSeams;
use windows_sys::Win32::Foundation::{ERROR_COMMITMENT_LIMIT, ERROR_NO_SYSTEM_RESOURCES, ERROR_WORKING_SET_QUOTA};

/// The most waits one call is given while Windows is short of memory.
const WAITS: u32 = 60;

/// The wait before such a call is tried again.
const WAIT: Duration = Duration::from_millis(500);

/// How this process waits for memory, set once in a box ([`wait_here`]); a process it is not set in, the PC's, waits for
/// none.
static HERE: OnceLock<Waiting> = OnceLock::new();

/// How a process that waits does it: the length of each wait, and whether the first try of each call fails for want of
/// memory without being made, as `--test-box-short-memory-ms` asks.
#[derive(Clone, Copy)]
struct Waiting {
    wait: Duration,
    first_try_fails: bool,
}

impl Waiting {
    /// What `step` gave, tried again after each wait while it fails for want of memory ([`retried`]).
    fn retried<T>(self, mut step: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        let mut fault = self.first_try_fails;
        let faulted = move || {
            if mem::take(&mut fault) {
                Err(io::Error::from_raw_os_error(ERROR_WORKING_SET_QUOTA.cast_signed()))
            } else {
                step()
            }
        };
        retried(faulted, || thread::sleep(self.wait))
    }
}

/// Makes this process, a box, wait while Windows is short of memory, as `seams` says; called once, before the box's verb
/// runs.
pub(crate) fn wait_here(seams: &BoxSeams) {
    let asked = seams.short_memory_ms.map(Duration::from_millis);
    HERE.get_or_init(|| Waiting {
        wait: asked.unwrap_or(WAIT),
        first_try_fails: asked.is_some(),
    });
}

/// How the calls of this thread wait; `None` when they are made once.
fn waiting() -> Option<Waiting> {
    #[cfg(test)]
    if let Some(injected) = faults::injected() {
        return Some(injected);
    }
    HERE.get().copied()
}

/// What `step`, a file call, gave. In a box that waits it is tried again every half second while it fails for want of
/// memory, for at most half a minute of waits, the last try's error given else; on the PC it is made once, so that the
/// PC's interrupt check, asked between calls, is never held up.
pub(crate) fn patient<T>(mut step: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    match waiting() {
        Some(waiting) => waiting.retried(step),
        None => step(),
    }
}

/// What `step` gave, tried again after `between` while it fails for want of memory, at most [`WAITS`] times; else the
/// last try's error.
fn retried<T>(mut step: impl FnMut() -> io::Result<T>, mut between: impl FnMut()) -> io::Result<T> {
    let mut waits = 0;
    loop {
        match step() {
            Err(error) if short_of_memory(&error) && waits < WAITS => {
                between();
                waits += 1;
            }
            done => return done,
        }
    }
}

/// Whether `error` says Windows was short of the memory a call needs, which passes by itself.
fn short_of_memory(error: &io::Error) -> bool {
    let code = error.raw_os_error().and_then(|code| u32::try_from(code).ok());
    matches!(code, Some(ERROR_NO_SYSTEM_RESOURCES | ERROR_WORKING_SET_QUOTA | ERROR_COMMITMENT_LIMIT))
}

/// A reader of a file whose every read is [`patient`]: in a box that waits, a read that failed is made again from the
/// byte it started at.
pub(crate) struct Patient<R> {
    inner: R,
    offset: u64,
}

impl<R> Patient<R> {
    /// `inner`, which stands at its start.
    pub(crate) fn new(inner: R) -> Patient<R> {
        Patient { inner, offset: 0 }
    }
}

impl<R: Read + Seek> Read for Patient<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let Patient { inner, offset } = self;
        let mut failed = false;
        let read = patient(|| {
            // A failed read may have moved the position.
            if failed {
                inner.seek(SeekFrom::Start(*offset))?;
            }
            let read = inner.read(buffer);
            failed = read.is_err();
            read
        })?;
        *offset += read as u64;
        Ok(read)
    }
}

/// The faults a unit test injects into [`patient`].
#[cfg(test)]
mod faults {
    use std::cell::Cell;
    use std::time::Duration;

    use super::Waiting;

    thread_local! {
        static ON: Cell<bool> = const { Cell::new(false) };
        static FAULTS: Cell<usize> = const { Cell::new(0) };
    }

    /// While this thread's faults are on, how its calls wait: with no time between tries, the first try of each failing
    /// for want of memory, the call counted as a fault.
    pub(super) fn injected() -> Option<Waiting> {
        ON.get().then(|| {
            FAULTS.set(FAULTS.get() + 1);
            Waiting {
                wait: Duration::ZERO,
                first_try_fails: true,
            }
        })
    }

    /// What `body` gave with this thread waiting and the first try of every [`patient`](super::patient) call on it
    /// failing, and how many faults that made. The faults are off again afterwards, also when `body` panics.
    pub(crate) fn with_faults<T>(body: impl FnOnce() -> T) -> (T, usize) {
        struct Off;
        impl Drop for Off {
            fn drop(&mut self) {
                ON.set(false);
            }
        }
        FAULTS.set(0);
        ON.set(true);
        let _off = Off;
        let value = body();
        (value, FAULTS.get())
    }
}

#[cfg(test)]
pub(crate) use faults::with_faults;

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose call or reader fails must fail loudly")]
mod tests {
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    use super::{Patient, patient, retried, with_faults};

    /// What `retried` gave for a step failing with each error of `failures` in turn and then succeeding with the count
    /// of its tries, beside the tries made and the waits.
    fn run(mut failures: Vec<io::Error>) -> (io::Result<usize>, usize, usize) {
        failures.reverse();
        let (mut tries, mut waits) = (0, 0);
        let given = retried(
            || {
                tries += 1;
                failures.pop().map_or(Ok(tries), Err)
            },
            || waits += 1,
        );
        (given, tries, waits)
    }

    #[test]
    fn a_call_that_fails_for_want_of_memory_is_tried_again() {
        for code in [1450, 1453, 1455] {
            let (given, tries, waits) = run(vec![io::Error::from_raw_os_error(code)]);
            assert_eq!(given.ok(), Some(2), "{code}");
            assert_eq!((tries, waits), (2, 1), "{code}");
        }
    }

    #[test]
    fn any_other_error_comes_back_at_once() {
        let others = [5, 8, 32]
            .map(io::Error::from_raw_os_error)
            .into_iter()
            .chain([io::Error::other("no code")]);
        for other in others {
            let (kind, code) = (other.kind(), other.raw_os_error());
            let (given, tries, waits) = run(vec![other]);
            let error = given.expect_err("the error comes back");
            assert_eq!((error.kind(), error.raw_os_error()), (kind, code));
            assert_eq!((tries, waits), (1, 0), "{error}");
        }
    }

    #[test]
    fn a_shortage_that_outlasts_the_waits_is_the_last_try_s_error() {
        let (given, tries, waits) = run((0..100).map(|_| io::Error::from_raw_os_error(1453)).collect());
        assert_eq!(given.expect_err("the shortage comes back").raw_os_error(), Some(1453));
        assert_eq!((tries, waits), (61, 60));
    }

    #[test]
    fn a_process_that_does_not_wait_makes_each_call_once() {
        let mut tries = 0;
        let given: io::Result<()> = patient(|| {
            tries += 1;
            Err(io::Error::from_raw_os_error(1453))
        });
        assert_eq!(given.expect_err("the shortage comes back").raw_os_error(), Some(1453));
        assert_eq!(tries, 1);
    }

    /// A reader whose second read moves its position on and then fails for want of memory.
    struct Faltering {
        inner: Cursor<Vec<u8>>,
        reads: u32,
    }

    impl Read for Faltering {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.reads == 2 {
                self.inner.seek(SeekFrom::Current(2))?;
                return Err(io::Error::from_raw_os_error(1453));
            }
            let most = buffer.len().min(4);
            self.inner.read(&mut buffer[..most])
        }
    }

    impl Seek for Faltering {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.inner.seek(to)
        }
    }

    #[test]
    fn a_read_that_failed_part_way_loses_and_repeats_no_byte() {
        let faltering = Faltering {
            inner: Cursor::new((0..10).collect()),
            reads: 0,
        };
        let mut read = Vec::new();
        let (done, _) = with_faults(|| Patient::new(faltering).read_to_end(&mut read));
        done.expect("the failed read is tried again");
        assert_eq!(read, (0..10).collect::<Vec<u8>>());
    }
}
