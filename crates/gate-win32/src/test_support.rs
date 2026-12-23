//! Helpers the unit tests of more than one module share.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CREATE_PROCESS_DEBUG_EVENT, ContinueDebugEvent, DEBUG_EVENT, DebugActiveProcess, DebugSetProcessKillOnExit, EXCEPTION_DEBUG_EVENT,
    EXIT_PROCESS_DEBUG_EVENT, LOAD_DLL_DEBUG_EVENT, WaitForDebugEvent,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

/// The folder the unit tests make their own folders and files in, in place of the system temp folder:
/// `target\tmp\unit-gate-win32` in the workspace, made on first use, under the worktree so no virus scanner of the
/// system temp folder reads what they write. Each test makes its own subfolder or file in it.
#[expect(clippy::expect_used, reason = "a test with no folder to work in must fail loudly")]
pub(crate) fn temp_dir() -> &'static Path {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER.get_or_init(|| {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join(r"..\..\target\tmp\unit-gate-win32");
        let folder = std::path::absolute(folder).expect("the unit tests' temp folder has an absolute path");
        fs::create_dir_all(&folder).expect("the unit tests' temp folder can be made");
        folder
    })
}

/// How long the exit hold waits for any one debug event or release before it fails as hung.
const EXIT_HOLD_GUARD: Duration = Duration::from_secs(600);
/// The exception code of a breakpoint (`STATUS_BREAKPOINT`).
const STATUS_BREAKPOINT: u32 = 0x8000_0003;

/// A process's end held open as its debugger holds it: every debug event but its exit is continued, and the exit is
/// held until this is dropped, so meanwhile the process is ending, listed, and its handle unsignalled.
pub(crate) struct ExitHeld {
    release: Option<mpsc::Sender<()>>,
    debugger: Option<std::thread::JoinHandle<()>>,
}

impl ExitHeld {
    /// Attaches to the running process `pid`, ends it with `status`, and returns once its exit is held.
    #[expect(clippy::expect_used, reason = "a test whose debugger attach or exit hold fails must fail loudly")]
    pub(crate) fn end_and_hold(pid: u32, status: u32) -> ExitHeld {
        let (attached_tx, attached) = mpsc::channel();
        let (held_tx, held) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let debugger = std::thread::spawn(move || hold_exit(pid, &attached_tx, &held_tx, &released));
        attached
            .recv_timeout(EXIT_HOLD_GUARD)
            .expect("the test attaches as the process's debugger");
        // SAFETY: takes no pointers; a null handle fails the assert below.
        let process = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        assert!(!process.is_null(), "the test opens {pid} to end it");
        // SAFETY: `process` is open with PROCESS_TERMINATE and closed right after.
        let ended = unsafe { TerminateProcess(process, status) };
        // SAFETY: as above.
        unsafe { CloseHandle(process) };
        assert_ne!(ended, 0, "the test ends {pid}, as a job's termination does");
        held.recv_timeout(EXIT_HOLD_GUARD).expect("the process's exit is held");
        ExitHeld {
            release: Some(release),
            debugger: Some(debugger),
        }
    }
}

impl Drop for ExitHeld {
    fn drop(&mut self) {
        drop(self.release.take());
        if let Some(debugger) = self.debugger.take() {
            let _ = debugger.join();
        }
    }
}

/// Debugs `pid` until its exit process event, says so on `held`, and keeps it held until `released` lets it go.
#[expect(
    clippy::expect_used,
    reason = "a test whose debugger thread cannot report its attach or hold must fail loudly"
)]
fn hold_exit(pid: u32, attached: &mpsc::Sender<()>, held: &mpsc::Sender<()>, released: &mpsc::Receiver<()>) {
    // SAFETY: takes no pointers; this thread is the debugger and waits for the events below.
    assert_ne!(unsafe { DebugActiveProcess(pid) }, 0, "attach to {pid}");
    // SAFETY: takes no pointers; this thread's end detaches rather than kills.
    unsafe { DebugSetProcessKillOnExit(0) };
    attached.send(()).expect("the test waits for the attach");
    let guard = u32::try_from(EXIT_HOLD_GUARD.as_millis()).expect("the guard fits a u32");
    loop {
        let mut event = DEBUG_EVENT::default();
        // SAFETY: `event` is a writable DEBUG_EVENT that outlives the call.
        assert_ne!(
            unsafe { WaitForDebugEvent(&raw mut event, guard) },
            0,
            "no debug event from {pid} within the hang guard"
        );
        // SAFETY: the union member read is the one the event code names; the file handles are the debugger's to close.
        unsafe {
            match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => CloseHandle(event.u.CreateProcessInfo.hFile),
                LOAD_DLL_DEBUG_EVENT => CloseHandle(event.u.LoadDll.hFile),
                _ => 0,
            };
        }
        if event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT {
            held.send(()).expect("the test waits for the hold");
            // A release, or a test that failed and dropped its sender, lets the exit go.
            let _ = released.recv_timeout(EXIT_HOLD_GUARD);
            // SAFETY: continues the event this thread received.
            unsafe { ContinueDebugEvent(event.dwProcessId, event.dwThreadId, DBG_CONTINUE) };
            return;
        }
        // SAFETY: the exception member is the one an exception event carries.
        let foreign = event.dwDebugEventCode == EXCEPTION_DEBUG_EVENT
            && unsafe { event.u.Exception.ExceptionRecord.ExceptionCode }.cast_unsigned() != STATUS_BREAKPOINT;
        let status = if foreign { DBG_EXCEPTION_NOT_HANDLED } else { DBG_CONTINUE };
        // SAFETY: continues the event this thread received.
        unsafe { ContinueDebugEvent(event.dwProcessId, event.dwThreadId, status) };
    }
}
