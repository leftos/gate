//! The system's process list, as `NtQuerySystemInformation(SystemProcessInformation)` gives it: every process with its
//! id, its parent's id, its image name, its creation time, its CPU times and its threads, read in one call that needs no
//! access to any process. The offsets are x64.

use std::io;
use std::mem::offset_of;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};
use windows_sys::Win32::Foundation::{STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING};
use windows_sys::Win32::System::WindowsProgramming::{CLIENT_ID, SYSTEM_PROCESS_INFORMATION, SYSTEM_THREAD_INFORMATION};

use crate::{ProcessInfo, filetime_to_timestamp};

/// What the process list is called in an error.
pub const PROCESS_LIST: &str = "NtQuerySystemInformation(SystemProcessInformation)";
/// Where an entry of the process list keeps its creation, user and kernel times (each an `i64` of 100 ns ticks), inside
/// the `Reserved1` bytes of `SYSTEM_PROCESS_INFORMATION`.
const CREATE_TIME_AT: usize = 32;
const USER_TIME_AT: usize = 40;
const KERNEL_TIME_AT: usize = 48;
/// Where an entry keeps the link to the next one, and its image name.
const NEXT_AT: usize = offset_of!(SYSTEM_PROCESS_INFORMATION, NextEntryOffset);
const NAME_AT: usize = offset_of!(SYSTEM_PROCESS_INFORMATION, ImageName);
const NAME_BUFFER_AT: usize = NAME_AT + offset_of!(UNICODE_STRING, Buffer);
/// Where an entry keeps its process id.
const PID_AT: usize = offset_of!(SYSTEM_PROCESS_INFORMATION, UniqueProcessId);
/// Where an entry keeps the id of the process that started it (`InheritedFromUniqueProcessId`), in its `Reserved2`.
const PARENT_PID_AT: usize = offset_of!(SYSTEM_PROCESS_INFORMATION, Reserved2);
/// The bytes of an entry this reader reads: everything up to the end of the parent's id.
const ENTRY_READ: usize = PARENT_PID_AT + size_of::<usize>();
/// Where an entry keeps the number of its threads, and where its thread array starts: right after the entry's fixed part.
const THREAD_COUNT_AT: usize = offset_of!(SYSTEM_PROCESS_INFORMATION, NumberOfThreads);
const THREADS_AT: usize = size_of::<SYSTEM_PROCESS_INFORMATION>();
/// The size of one entry of the thread array, and where it keeps each field this reader reads: the tick count at which
/// the thread began its wait (`WaitTime`, in `Reserved2`), its start address, its id, its state and its wait reason.
const THREAD_SIZE: usize = size_of::<SYSTEM_THREAD_INFORMATION>();
const THREAD_WAIT_TIME_AT: usize = offset_of!(SYSTEM_THREAD_INFORMATION, Reserved2);
const THREAD_START_AT: usize = offset_of!(SYSTEM_THREAD_INFORMATION, StartAddress);
const THREAD_ID_AT: usize = offset_of!(SYSTEM_THREAD_INFORMATION, ClientId) + offset_of!(CLIENT_ID, UniqueThread);
const THREAD_STATE_AT: usize = offset_of!(SYSTEM_THREAD_INFORMATION, ThreadState);
const THREAD_WAIT_REASON_AT: usize = offset_of!(SYSTEM_THREAD_INFORMATION, WaitReason);
/// What the buffer grows by over the size the system last asked for, as the list can grow between two calls.
const LIST_SLACK: usize = 64 * 1024;
/// How many times the list is asked for before a list that keeps outgrowing its buffer is an error.
const LIST_ATTEMPTS: usize = 8;

/// The size in bytes of the last buffer the process list fit in, which the next read starts at, so a steady machine
/// asks for the list once a read.
static LIST_SIZE: AtomicUsize = AtomicUsize::new(LIST_SLACK);

/// One entry of the process list, as [`walk`] decodes it; the times are `i64`s of 100 ns ticks, as the list holds them.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    /// The process id.
    pub pid: usize,
    /// The id of the process that started it.
    pub parent_pid: usize,
    /// The image name, UTF-16 in the list's byte order; empty for the idle process.
    pub name: &'a [u8],
    /// When it was created, in 100 ns ticks since 1601; zero for the idle and system processes.
    pub create: i64,
    /// Its kernel time.
    pub kernel: i64,
    /// Its user time.
    pub user: i64,
    /// How many threads it says it has, and the bytes from its thread array's start to the next entry, or to the
    /// buffer's end for the last: checked only by [`Entry::threads`], so a reader that needs no threads never loses an
    /// entry to them.
    thread_count: usize,
    thread_room: &'a [u8],
}

impl Entry<'_> {
    /// The process's threads, decoded from its thread array.
    ///
    /// # Errors
    ///
    /// An error naming the process when its thread array runs past its link to the next entry or the buffer, or when
    /// a thread entry cannot be decoded.
    pub fn threads(&self) -> io::Result<Vec<Thread>> {
        let array = self
            .thread_count
            .checked_mul(THREAD_SIZE)
            .and_then(|size| self.thread_room.get(..size))
            .ok_or_else(|| {
                io::Error::other(format!(
                    "{PROCESS_LIST}: process {}'s {} threads run past its entry; the list layout is not the one expected",
                    self.pid, self.thread_count
                ))
            })?;
        array.as_chunks::<THREAD_SIZE>().0.iter().map(|thread| thread_at(thread)).collect()
    }
}

/// One thread of a process in the list, as [`Entry::threads`] decodes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thread {
    /// The thread id.
    pub tid: usize,
    /// Its scheduling state, a `KTHREAD_STATE` value (2 is running, 5 waiting).
    pub state: u32,
    /// Why it waits, a `KWAIT_REASON` value; meaningful only while it waits.
    pub wait_reason: u32,
    /// The system's tick count, in clock ticks, at which it began its current or last wait.
    pub wait_time: u32,
    /// The address the kernel started it at (for a user thread, usually `RtlUserThreadStart`).
    pub start_address: usize,
}

/// Whether a thread in the `KTHREAD_STATE` `state` waits for a processor: `Ready` (1), `Standby` (3, picked to run
/// next on a processor), `Transition` (6, ready but its kernel stack paged out) or `DeferredReady` (7, readied but not
/// yet given a processor). A running, waiting, terminated or new thread waits for none.
#[must_use]
pub fn is_runnable(state: u32) -> bool {
    matches!(state, 1 | 3 | 6 | 7)
}

/// The thread of the thread entry `bytes`, one whole entry of a thread array.
fn thread_at(bytes: &[u8]) -> io::Result<Thread> {
    Ok(Thread {
        tid: read_usize(bytes, THREAD_ID_AT)?,
        state: read_u32(bytes, THREAD_STATE_AT)?,
        wait_reason: read_u32(bytes, THREAD_WAIT_REASON_AT)?,
        wait_time: read_u32(bytes, THREAD_WAIT_TIME_AT)?,
        start_address: read_usize(bytes, THREAD_START_AT)?,
    })
}

/// The system's process list, as `NtQuerySystemInformation` writes it, in a buffer aligned for its entries; the read
/// starts at the size the last list fit in.
///
/// # Errors
///
/// An error naming the call and its status when the list cannot be read, or when it keeps outgrowing its buffer.
pub fn process_list() -> io::Result<Vec<u64>> {
    let mut list: Vec<u64> = vec![0; LIST_SIZE.load(Ordering::Relaxed).div_ceil(size_of::<u64>())];
    for _ in 0..LIST_ATTEMPTS {
        let bytes = size_of_val(list.as_slice());
        let size = u32::try_from(bytes).map_err(io::Error::other)?;
        let mut needed = 0_u32;
        // SAFETY: the buffer is writable for `size` bytes, aligned for the entries the call writes, and `needed` is
        // writable; the call writes at most `size` bytes.
        let status = unsafe { NtQuerySystemInformation(SystemProcessInformation, list.as_mut_ptr().cast(), size, &raw mut needed) };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let bytes = usize::try_from(needed).map_err(io::Error::other)? + LIST_SLACK;
            list.resize(bytes.div_ceil(size_of::<u64>()), 0);
            continue;
        }
        if status < 0 {
            return Err(io::Error::other(format!("{PROCESS_LIST} failed with status 0x{status:08X}")));
        }
        LIST_SIZE.store(bytes, Ordering::Relaxed);
        return Ok(list);
    }
    Err(io::Error::other(format!(
        "{PROCESS_LIST} kept outgrowing its buffer (status 0x{STATUS_INFO_LENGTH_MISMATCH:08X}) after {LIST_ATTEMPTS} attempts"
    )))
}

/// The bytes of the process list `list`.
#[must_use]
pub fn as_bytes(list: &[u64]) -> &[u8] {
    // SAFETY: the bytes are those of `list`, which outlives the slice, and any byte is a valid `u8`.
    unsafe { std::slice::from_raw_parts(list.as_ptr().cast::<u8>(), size_of_val(list)) }
}

/// The entries of the process list `bytes` that `keep` keeps, walked by each entry's link to the next and checked
/// against the buffer at every step. An entry that cannot be decoded (one of its fields, or its image name, leaves the
/// buffer) is skipped, and the walk goes on by its link. Its threads are not checked here ([`Entry::threads`]).
///
/// # Errors
///
/// An error naming the entry when the list cannot be walked: an entry whose link to the next cannot be read, is shorter
/// than an entry, or leaves the address space.
pub fn walk<'a>(bytes: &'a [u8], keep: impl Fn(&Entry<'a>) -> bool) -> io::Result<Vec<Entry<'a>>> {
    let mut kept = Vec::new();
    let mut at = 0_usize;
    loop {
        let next = usize::try_from(read_u32(bytes, at + NEXT_AT)?).map_err(io::Error::other)?;
        if next != 0 && next < ENTRY_READ {
            return Err(outside(at, bytes.len()));
        }
        if let Ok(entry) = entry_at(bytes, at, next)
            && keep(&entry)
        {
            kept.push(entry);
        }
        if next == 0 {
            return Ok(kept);
        }
        at = at.checked_add(next).ok_or_else(|| outside(at, bytes.len()))?;
    }
}

/// Every process of the process list `list`, in list order: its pid, its parent's, its image name (empty for the idle
/// process, which has none) and its start, `None` when the list gives it no creation time, as for the idle process; no
/// command line, which the list does not hold. A process this user cannot open is listed as any other. An entry that
/// cannot be decoded is skipped, as [`walk`] skips it.
///
/// # Errors
///
/// The error of a list that cannot be walked ([`walk`]).
pub fn processes(list: &[u64]) -> io::Result<Vec<ProcessInfo>> {
    let entries = walk(as_bytes(list), |_| true)?;
    Ok(entries.iter().filter_map(process_of).collect())
}

/// One process's creation time and CPU time, as [`cpu_times`] gives them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessCpu {
    /// The process id.
    pub pid: u32,
    /// The image name, empty for the idle process.
    pub name: String,
    /// When it was created, in 100 ns ticks since 1601; zero for the idle and system processes.
    pub created: i64,
    /// Its kernel and user time, in 100 ns ticks.
    pub cpu: u64,
}

/// The process id, the parent's id and image name of the list's `entry`, decoded as [`processes`] gives them, or `None`
/// when one of its ids does not fit a pid.
fn ids_and_name(entry: &Entry<'_>) -> Option<(u32, u32, String)> {
    let units: Vec<u16> = entry.name.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    Some((
        u32::try_from(entry.pid).ok()?,
        u32::try_from(entry.parent_pid).ok()?,
        String::from_utf16_lossy(&units),
    ))
}

/// The process of the list's `entry`, or `None` when one of its ids does not fit a pid.
fn process_of(entry: &Entry<'_>) -> Option<ProcessInfo> {
    let (pid, parent_pid, name) = ids_and_name(entry)?;
    Some(ProcessInfo {
        pid,
        parent_pid,
        name,
        command_line: None,
        created: (entry.create > 0).then(|| filetime_to_timestamp(entry.create)).flatten(),
    })
}

/// The creation time and CPU time of every process of the process list `list`, in list order: its pid, image name,
/// creation time and kernel plus user time in 100 ns ticks. An entry [`processes`] leaves out is left out here too, as
/// is one whose CPU time does not fit; an entry that cannot be decoded is skipped, as [`walk`] skips it.
///
/// # Errors
///
/// The error of a list that cannot be walked ([`walk`]).
pub fn cpu_times(list: &[u64]) -> io::Result<Vec<ProcessCpu>> {
    let entries = walk(as_bytes(list), |_| true)?;
    Ok(entries.iter().filter_map(cpu_of).collect())
}

/// The CPU of the list's `entry`, or `None` when [`processes`] would leave it out or its CPU time does not fit.
fn cpu_of(entry: &Entry<'_>) -> Option<ProcessCpu> {
    let (pid, _, name) = ids_and_name(entry)?;
    let cpu = u64::try_from(entry.kernel).ok()?.checked_add(u64::try_from(entry.user).ok()?)?;
    Some(ProcessCpu {
        pid,
        name,
        created: entry.create,
        cpu,
    })
}

/// The entry at `at` of the process list `bytes`, whose link to the next entry is `next` (0 for the last).
fn entry_at(bytes: &[u8], at: usize, next: usize) -> io::Result<Entry<'_>> {
    Ok(Entry {
        pid: read_usize(bytes, at + PID_AT)?,
        parent_pid: read_usize(bytes, at + PARENT_PID_AT)?,
        name: image_name(bytes, at)?,
        create: read_i64(bytes, at + CREATE_TIME_AT)?,
        kernel: read_i64(bytes, at + KERNEL_TIME_AT)?,
        user: read_i64(bytes, at + USER_TIME_AT)?,
        thread_count: usize::try_from(read_u32(bytes, at + THREAD_COUNT_AT)?).map_err(io::Error::other)?,
        thread_room: thread_room(bytes, at, next),
    })
}

/// The bytes from the thread array's start of the entry at `at` of the process list `bytes`, whose link to the next
/// entry is `next`, to that next entry, or to the buffer's end for the last; empty when the array would start past
/// them, which [`Entry::threads`] then refuses for any thread.
fn thread_room(bytes: &[u8], at: usize, next: usize) -> &[u8] {
    let limit = if next == 0 {
        bytes.len()
    } else {
        at.saturating_add(next).min(bytes.len())
    };
    at.checked_add(THREADS_AT).and_then(|start| bytes.get(start..limit)).unwrap_or_default()
}

/// The image name of the entry at `at` of the process list `bytes`, whose characters the system wrote into the same
/// buffer: read from there, bounds-checked, and empty for the idle process, which has none.
fn image_name(bytes: &[u8], at: usize) -> io::Result<&[u8]> {
    let length = usize::from(read_u16(bytes, at + NAME_AT)?);
    if length == 0 {
        return Ok(&[]);
    }
    let start = read_usize(bytes, at + NAME_BUFFER_AT)?.wrapping_sub(bytes.as_ptr().addr());
    start
        .checked_add(length)
        .and_then(|end| bytes.get(start..end))
        .ok_or_else(|| outside(at, bytes.len()))
}

/// The `N` bytes at `at` of the process list `bytes`, or the error of a read that would leave it.
fn read_bytes<const N: usize>(bytes: &[u8], at: usize) -> io::Result<[u8; N]> {
    at.checked_add(N)
        .and_then(|end| bytes.get(at..end))
        .and_then(|slice| <[u8; N]>::try_from(slice).ok())
        .ok_or_else(|| outside(at, bytes.len()))
}

/// The `u16` at `at` of the process list `bytes`.
fn read_u16(bytes: &[u8], at: usize) -> io::Result<u16> {
    read_bytes(bytes, at).map(u16::from_le_bytes)
}

/// The `u32` at `at` of the process list `bytes`.
fn read_u32(bytes: &[u8], at: usize) -> io::Result<u32> {
    read_bytes(bytes, at).map(u32::from_le_bytes)
}

/// The `usize` (a pointer or a process id) at `at` of the process list `bytes`.
fn read_usize(bytes: &[u8], at: usize) -> io::Result<usize> {
    read_bytes::<{ size_of::<usize>() }>(bytes, at).map(usize::from_le_bytes)
}

/// The `i64` at `at` of the process list `bytes`.
fn read_i64(bytes: &[u8], at: usize) -> io::Result<i64> {
    read_bytes(bytes, at).map(i64::from_le_bytes)
}

/// The error of a walk of the process list that would leave its `size`-byte buffer at `at`.
fn outside(at: usize, size: usize) -> io::Error {
    io::Error::other(format!(
        "{PROCESS_LIST}: the entry at byte {at} leaves the {size}-byte buffer; the list layout is not the one expected"
    ))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a list that cannot be read must fail the test loudly")]
mod tests {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle as _;
    use std::process::{Command, Stdio};
    use std::ptr;

    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Security::Authorization::{SE_KERNEL_OBJECT, SetSecurityInfo};
    use windows_sys::Win32::Security::{ACL, ACL_REVISION, DACL_SECURITY_INFORMATION, InitializeAcl, PROTECTED_DACL_SECURITY_INFORMATION};
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, GetProcessTimes, PROCESS_QUERY_LIMITED_INFORMATION};

    use super::{
        CREATE_TIME_AT, KERNEL_TIME_AT, NAME_AT, NAME_BUFFER_AT, NEXT_AT, PARENT_PID_AT, PID_AT, ProcessCpu, THREAD_COUNT_AT, THREAD_ID_AT,
        THREAD_SIZE, THREAD_STATE_AT, THREADS_AT, Thread, USER_TIME_AT, as_bytes, cpu_times, is_runnable, process_list, processes, walk,
    };
    use crate::win32::{Win32ProcessTable, open_process, parent_pid_of};
    use crate::{ProcessInfo, filetime_to_timestamp};

    #[test]
    fn only_a_thread_waiting_for_a_processor_is_runnable() {
        // KTHREAD_STATE: 0 Initialized, 1 Ready, 2 Running, 3 Standby, 4 Terminated, 5 Waiting, 6 Transition,
        // 7 DeferredReady, 8 GateWaitObsolete, 9 WaitingForProcessOutSwap.
        let rows: [(u32, bool); 11] = [
            (0, false),
            (1, true),
            (2, false),
            (3, true),
            (4, false),
            (5, false),
            (6, true),
            (7, true),
            (8, false),
            (9, false),
            (u32::MAX, false),
        ];
        for (state, want) in rows {
            assert_eq!(is_runnable(state), want, "state {state}");
        }
    }

    /// A list of one entry, the last, for process `pid`, that says it has `count` threads and holds room for one: the
    /// thread of id `tid` in state `state`.
    fn one_entry_list(pid: usize, count: u32, tid: usize, state: u32) -> Vec<u8> {
        let mut bytes = vec![0_u8; THREADS_AT + THREAD_SIZE];
        bytes[PID_AT..PID_AT + size_of::<usize>()].copy_from_slice(&pid.to_le_bytes());
        bytes[THREAD_COUNT_AT..THREAD_COUNT_AT + 4].copy_from_slice(&count.to_le_bytes());
        let tid_at = THREADS_AT + THREAD_ID_AT;
        bytes[tid_at..tid_at + size_of::<usize>()].copy_from_slice(&tid.to_le_bytes());
        let state_at = THREADS_AT + THREAD_STATE_AT;
        bytes[state_at..state_at + 4].copy_from_slice(&state.to_le_bytes());
        bytes
    }

    /// One entry of a synthetic process list.
    struct Listed {
        pid: usize,
        parent_pid: usize,
        create: i64,
        kernel: i64,
        user: i64,
        name: &'static str,
    }

    /// A process-list buffer of `entries` linked in order, each built by [`one_entry_list`] with no threads, their image
    /// names stored after them in the same buffer.
    fn entry_list(entries: &[Listed]) -> Vec<u64> {
        let names: Vec<Vec<u8>> = entries
            .iter()
            .map(|entry| entry.name.encode_utf16().flat_map(u16::to_le_bytes).collect())
            .collect();
        let entry_size = THREADS_AT + THREAD_SIZE;
        let names_at = entries.len() * entry_size;
        let total = names_at + names.iter().map(Vec::len).sum::<usize>();
        let mut bytes = vec![0_u8; total.div_ceil(size_of::<u64>()) * size_of::<u64>()];
        let mut list = vec![0_u64; bytes.len() / size_of::<u64>()];
        let base = list.as_ptr().addr();
        let mut name_at = names_at;
        for (index, entry) in entries.iter().enumerate() {
            let at = index * entry_size;
            let next = if index + 1 == entries.len() { 0 } else { entry_size };
            bytes[at..at + entry_size].copy_from_slice(&one_entry_list(entry.pid, 0, 0, 0));
            let next_at = at + NEXT_AT;
            bytes[next_at..next_at + size_of::<u32>()].copy_from_slice(&u32::try_from(next).expect("an entry fits a u32").to_le_bytes());
            let parent_at = at + PARENT_PID_AT;
            bytes[parent_at..parent_at + size_of::<usize>()].copy_from_slice(&entry.parent_pid.to_le_bytes());
            bytes[at + CREATE_TIME_AT..at + CREATE_TIME_AT + 8].copy_from_slice(&entry.create.to_le_bytes());
            bytes[at + USER_TIME_AT..at + USER_TIME_AT + 8].copy_from_slice(&entry.user.to_le_bytes());
            bytes[at + KERNEL_TIME_AT..at + KERNEL_TIME_AT + 8].copy_from_slice(&entry.kernel.to_le_bytes());
            let name = &names[index];
            let length = u16::try_from(name.len()).expect("a test name fits a u16");
            let length_at = at + NAME_AT;
            bytes[length_at..length_at + size_of::<u16>()].copy_from_slice(&length.to_le_bytes());
            let buffer_at = at + NAME_BUFFER_AT;
            bytes[buffer_at..buffer_at + size_of::<usize>()].copy_from_slice(&(base + name_at).to_le_bytes());
            bytes[name_at..name_at + name.len()].copy_from_slice(name);
            name_at += name.len();
        }
        for (word, chunk) in list.iter_mut().zip(bytes.as_chunks::<{ size_of::<u64>() }>().0) {
            *word = u64::from_le_bytes(*chunk);
        }
        list
    }

    #[test]
    fn the_walk_lists_the_current_thread_of_this_process_as_running() {
        // SAFETY: the call takes no arguments and cannot fail.
        let tid = usize::try_from(unsafe { GetCurrentThreadId() }).expect("a thread id fits a usize");
        let list = process_list().expect("the process list reads unelevated");
        let pid = usize::try_from(std::process::id()).expect("a pid fits a usize");
        let found = walk(as_bytes(&list), |entry| entry.pid == pid).expect("the list walks");
        let me = found.first().expect("this process is listed");
        let threads = me.threads().expect("this process's threads decode");
        let current: Vec<&Thread> = threads.iter().filter(|thread| thread.tid == tid).collect();
        assert_eq!(current.len(), 1, "the current thread {tid} is listed once among {threads:?}");
        assert_eq!(
            current.first().map(|thread| thread.state),
            Some(2),
            "the thread that reads the list is running as the list is taken: {current:?}"
        );
    }

    #[test]
    fn a_thread_count_that_overruns_the_entry_is_refused() {
        let fits = one_entry_list(4242, 1, 77, 5);
        let listed = walk(&fits, |_| true).expect("the list walks");
        let threads = listed.first().expect("an entry whose one thread fits is decoded").threads();
        assert_eq!(
            threads
                .expect("its thread decodes")
                .iter()
                .map(|thread| (thread.tid, thread.state))
                .collect::<Vec<_>>(),
            [(77, 5)],
            "the one thread is the one written"
        );

        let overrun = one_entry_list(4242, 2, 77, 5);
        let listed = walk(&overrun, |_| true).expect("the list walks");
        let entry = listed.first().expect("an entry whose thread array overruns is still walked");
        assert_eq!((entry.pid, entry.name), (4242, &[][..]), "its pid and name are read");
        assert!(
            entry.threads().is_err(),
            "its threads, two said with room for one, are refused, never read past its end"
        );
    }

    /// A `FILETIME`'s two halves as one count of 100 ns ticks.
    fn ticks(time: FILETIME) -> u64 {
        (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
    }

    /// The time now on the system clock, in 100 ns ticks since 1601.
    fn now() -> u64 {
        let mut now = FILETIME::default();
        // SAFETY: the pointer is to a writable FILETIME that outlives the call, which cannot fail.
        unsafe { GetSystemTimeAsFileTime(&raw mut now) };
        ticks(now)
    }

    /// The process list's entries for `pid`, read now.
    fn listed(pid: u32) -> Vec<(usize, usize, i64)> {
        let list = process_list().expect("the process list reads unelevated");
        let pid = usize::try_from(pid).expect("a pid fits a usize");
        walk(as_bytes(&list), |entry| entry.pid == pid)
            .expect("the list walks")
            .iter()
            .map(|entry| (entry.pid, entry.parent_pid, entry.create))
            .collect()
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "gate_win32::spawn depends on this crate; a test starts its child directly: what it checks is the child itself"
    )]
    fn the_list_gives_the_start_of_a_process_this_user_cannot_open() {
        // cmd.exe reads its piped stdin, so it runs until the test ends it.
        let mut child = Command::new("cmd.exe")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("cmd.exe starts");
        let handle = child.as_raw_handle();
        let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: the child's handle is open with full access until `child` drops; each pointer is a writable FILETIME.
        let read = unsafe { GetProcessTimes(handle, &raw mut created, &raw mut exited, &raw mut kernel, &raw mut user) };
        assert_ne!(read, 0, "the child's start can be read through its own handle");
        // An empty DACL: no new handle is granted to this user, as csrss.exe and wininit.exe grant none to a user that is
        // not elevated, though the system still lists them and their starts.
        let mut acl = ACL::default();
        let size = u32::try_from(size_of::<ACL>()).expect("an ACL's size fits a u32");
        // SAFETY: `acl` is a writable ACL of `size` bytes.
        assert_ne!(unsafe { InitializeAcl(&raw mut acl, size, ACL_REVISION) }, 0, "the empty ACL is built");
        // SAFETY: the handle is open with WRITE_DAC; the DACL points to a valid ACL that outlives the call.
        let set = unsafe {
            SetSecurityInfo(
                handle,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw const acl,
                ptr::null(),
            )
        };
        assert_eq!(set, 0, "the child's DACL is emptied");
        assert!(
            open_process(child.id(), PROCESS_QUERY_LIMITED_INFORMATION).is_none(),
            "this user can no longer open the child (a session holding SeDebugPrivilege could, and proves nothing here)"
        );

        let found = listed(child.id());
        child.kill().expect("the child is ended through the handle that started it");
        child.wait().expect("the child is waited for");

        let &(_, _, create) = found.first().expect("the list holds the child");
        assert_eq!(found.len(), 1, "the child is listed once");
        assert_eq!(
            u64::try_from(create).ok(),
            Some(ticks(created)),
            "the list gives the start of a process this user cannot open, as its own handle reads it"
        );
    }

    /// The entry of `pid` among `processes`, which list it once.
    fn entry_of(pid: u32, processes: &[ProcessInfo]) -> ProcessInfo {
        let mut found = processes.iter().filter(|process| process.pid == pid);
        let entry = found.next().expect("the process is listed").clone();
        assert!(found.next().is_none(), "process {pid} is listed once");
        entry
    }

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "gate_win32::spawn depends on this crate; a test starts its child directly: what it checks is the child itself"
    )]
    fn the_list_s_processes_are_the_ones_the_process_table_gives() {
        // cmd.exe reads its piped stdin, so it runs until the test ends it.
        let mut child = Command::new("cmd.exe")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("cmd.exe starts");
        let list = process_list();
        let table = Win32ProcessTable.try_snapshot_without_command_lines();
        child.kill().expect("the child is ended through the handle that started it");
        child.wait().expect("the child is waited for");

        let from_list = processes(&list.expect("the process list reads unelevated")).expect("the list walks");
        let from_table = table.expect("the snapshot is taken");
        for pid in [std::process::id(), child.id()] {
            let entry = entry_of(pid, &from_list);
            assert!(entry.created.is_some(), "process {pid} has a start");
            assert_eq!(
                entry,
                entry_of(pid, &from_table),
                "the list and the table give process {pid} the same pid, parent, name and start"
            );
        }
        assert_eq!(
            entry_of(child.id(), &from_list).parent_pid,
            std::process::id(),
            "this process started the child"
        );
    }

    #[test]
    fn a_process_with_no_creation_time_has_no_start() {
        for (create, start) in [
            (0_i64, None),
            (-1, None),
            (133_000_000_000_000_000, filetime_to_timestamp(133_000_000_000_000_000)),
        ] {
            let mut bytes = one_entry_list(4242, 1, 77, 5);
            bytes[CREATE_TIME_AT..CREATE_TIME_AT + 8].copy_from_slice(&create.to_le_bytes());
            let list: Vec<u64> = bytes.as_chunks::<8>().0.iter().map(|word| u64::from_le_bytes(*word)).collect();

            let listed = processes(&list).expect("the list walks");

            let want = ProcessInfo {
                pid: 4242,
                parent_pid: 0,
                name: String::new(),
                command_line: None,
                created: start,
            };
            assert_eq!(listed, [want], "created at {create}, with an empty image name");
        }
    }

    #[test]
    fn the_cpu_times_of_the_list_give_each_entry_s_pid_name_start_and_cpu() {
        let list = entry_list(&[
            Listed {
                pid: 100,
                parent_pid: 0,
                create: 133_000_000_000_000_000,
                kernel: 300,
                user: 700,
                name: "first.exe",
            },
            Listed {
                pid: 200,
                parent_pid: 100,
                create: 133_000_000_100_000_000,
                kernel: 1_000_000,
                user: 2_000_000,
                name: "second.exe",
            },
            Listed {
                pid: usize::MAX,
                parent_pid: 0,
                create: 133_000_000_200_000_000,
                kernel: 5,
                user: 5,
                name: "unlisted.exe",
            },
        ]);

        assert_eq!(
            cpu_times(&list).expect("the list walks"),
            [
                ProcessCpu {
                    pid: 100,
                    name: "first.exe".to_owned(),
                    created: 133_000_000_000_000_000,
                    cpu: 1_000,
                },
                ProcessCpu {
                    pid: 200,
                    name: "second.exe".to_owned(),
                    created: 133_000_000_100_000_000,
                    cpu: 3_000_000,
                },
            ],
            "each entry's pid, name, start and kernel plus user time, with the pid that does not fit left out"
        );
        let pids: Vec<u32> = processes(&list).expect("the list walks").iter().map(|process| process.pid).collect();
        assert_eq!(
            pids,
            [100, 200],
            "the entry whose pid does not fit a pid is left out of the processes as it is of the cpu times"
        );
    }

    #[test]
    fn the_cpu_times_of_a_live_list_hold_this_process_and_the_system_process() {
        let list = process_list().expect("the process list reads unelevated");
        let listed = cpu_times(&list).expect("the list walks");
        let own = std::process::id();
        for pid in [own, 4] {
            assert!(listed.iter().any(|process| process.pid == pid), "process {pid} is listed");
        }
    }

    #[test]
    fn the_walk_decodes_this_process_from_the_real_list() {
        let list = process_list().expect("the process list reads unelevated");
        let pid = usize::try_from(std::process::id()).expect("a pid fits a usize");
        let found = walk(as_bytes(&list), |entry| entry.pid == pid).expect("the list walks");
        let now = now();
        assert_eq!(found.len(), 1, "this process is listed once");
        let me = found.first().expect("this process is listed");

        let exe = std::env::current_exe().expect("the test executable has a path");
        let file = exe.file_name().expect("the path names a file").to_string_lossy().into_owned();
        let units: Vec<u16> = me.name.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
        let name = String::from_utf16_lossy(&units);
        assert!(
            name.eq_ignore_ascii_case(&file),
            "the image name {name:?} is the test executable's {file:?}"
        );

        let created = u64::try_from(me.create).expect("a create time is not negative");
        assert!(created > 0 && created <= now, "created at {created}, now {now}");
        let me_open = open_process(std::process::id(), PROCESS_QUERY_LIMITED_INFORMATION).expect("this process opens");
        let parent = parent_pid_of(&me_open).expect("this process's parent reads");
        assert_eq!(
            u32::try_from(me.parent_pid).ok(),
            Some(parent),
            "the list's parent is the one the process's own record holds"
        );
        // CPU is charged in whole 15.625 ms clock ticks, so a young process can hold more CPU than wall age: the list is
        // checked against `GetProcessTimes` of this process instead, read after it.
        let (mut own_created, mut exited, mut kernel, mut user) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: the pseudo-handle of this process needs no closing; each pointer is a writable FILETIME.
        let read = unsafe { GetProcessTimes(GetCurrentProcess(), &raw mut own_created, &raw mut exited, &raw mut kernel, &raw mut user) };
        assert_ne!(read, 0, "this process's times read");
        assert_eq!(created, ticks(own_created), "the list's create time is the one GetProcessTimes reads");
        let cpu = u64::try_from(me.kernel + me.user).expect("CPU time is not negative");
        let own_cpu = ticks(kernel) + ticks(user);
        assert!(
            cpu <= own_cpu,
            "the list's {cpu} ticks of CPU, read first, exceed the {own_cpu} read after"
        );
    }
}
