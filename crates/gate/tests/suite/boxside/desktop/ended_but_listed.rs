//! The desktop cases' look at what a run left running, staged against a process that has ended and that the system
//! still lists.

use std::fs;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use gate_win32::StoppableProcess;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetProcessAffinityMask, SetThreadAffinityMask, SetThreadPriority,
    THREAD_PRIORITY_TIME_CRITICAL,
};

use super::left_by;
use crate::support::Case;

/// The processors this process may use, one bit each.
fn own_processors() -> usize {
    let (mut own, mut system) = (0, 0);
    // SAFETY: the pseudo handle names this process, and both pointers are writable.
    let read = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &raw mut own, &raw mut system) };
    assert!(read != 0, "GetProcessAffinityMask failed: {}", io::Error::last_os_error());
    own
}

/// A process that has ended, its handle signalled, and that the system still lists: its last thread signals the process
/// before it is done ending, and here it gets no processor from that moment until this drops, as on a busy machine. The
/// thread that keeps the processor waits on the process's handle at the top priority on the one processor the process
/// may use, so the signal itself hands the processor over.
struct EndedButListed {
    child: Child,
    let_go: Arc<AtomicBool>,
    keeper: Option<JoinHandle<()>>,
}

impl EndedButListed {
    /// Stages it on the highest of the processors `own`, of which there are at least two.
    fn stage(own: usize) -> EndedButListed {
        let kept = own.isolate_highest_one();
        // SAFETY: the pseudo handle names this thread, which looks from the other processors.
        let moved = unsafe { SetThreadAffinityMask(GetCurrentThread(), own & !kept) };
        assert!(moved != 0, "SetThreadAffinityMask failed: {}", io::Error::last_os_error());
        // It ends when its stdin closes, so it is pinned before it can end.
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/q", "/c", "set /p line="])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the process starts");
        // SAFETY: `child` keeps its handle open, with every access its creator has.
        let pinned = unsafe { SetProcessAffinityMask(child.as_raw_handle(), kept) };
        assert!(pinned != 0, "SetProcessAffinityMask failed: {}", io::Error::last_os_error());

        let let_go = Arc::new(AtomicBool::new(false));
        let keeper = keep_processor(child.id(), kept, Arc::clone(&let_go));
        drop(child.stdin.take());
        child.wait().expect("the process ends");
        EndedButListed {
            child,
            let_go,
            keeper: Some(keeper),
        }
    }
}

/// Starts the thread that waits on the process `pid` on the processor `kept` at the top priority, then keeps that
/// processor until `let_go`; it returns once the thread is placed. The process still waits for its stdin, so the pid is
/// its own.
fn keep_processor(pid: u32, kept: usize, let_go: Arc<AtomicBool>) -> JoinHandle<()> {
    let (ready, readied) = mpsc::channel();
    let keeper = std::thread::spawn(move || {
        let process = StoppableProcess::open(pid).expect("the process opens").expect("it runs");
        // SAFETY: the pseudo handle names this thread.
        let placed = unsafe {
            SetThreadAffinityMask(GetCurrentThread(), kept) != 0 && SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) != 0
        };
        ready.send(placed).expect("the case waits for the keeper");
        let _ended = process.wait(Duration::from_secs(600));
        while !let_go.load(Ordering::Acquire) {
            std::hint::spin_loop();
        }
    });
    assert!(
        readied.recv().expect("the keeper says whether it is placed"),
        "the keeper takes the processor"
    );
    keeper
}

impl Drop for EndedButListed {
    fn drop(&mut self) {
        self.let_go.store(true, Ordering::Release);
        if let Some(keeper) = self.keeper.take() {
            let _ = keeper.join();
        }
    }
}

#[test]
#[expect(clippy::print_stderr, reason = "a case this machine cannot test says so in its output")]
fn a_stand_in_that_ended_but_is_still_listed_is_not_left_running() {
    let own = own_processors();
    if own.count_ones() < 2 {
        eprintln!("skipped: on one processor the thread that keeps it would leave none for the case to look from");
        return;
    }
    let case = Case::new("desktop_ended_but_listed");
    let ended = EndedButListed::stage(own);
    let process = StoppableProcess::open(ended.child.id())
        .expect("an ended process opens")
        .expect("it is held open");
    let record = case.folder().join("children-box");
    let created = process.created().expect("its start is read");
    fs::write(&record, format!("stand-in {} {created}\n", ended.child.id())).expect("the record is written");

    let left = left_by(&record);

    drop(ended);
    assert!(
        !left.stand_in_running,
        "the stand-in ended before the look: {} created {}",
        left.stand_in, left.stand_in_created
    );
}
