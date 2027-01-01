//! Named job objects: a job holds a command and every process it starts, and can end them all at once.

use std::collections::HashMap;
use std::io;
use std::os::windows::io::BorrowedHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use jiff::{SignedDuration, Timestamp};
use proc_table::filetime_to_timestamp;
use proc_table::win32::OwnedHandle;
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, SetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus, OVERLAPPED, PostQueuedCompletionStatus};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicAccountingInformation, JobObjectBasicAndIoAccountingInformation, JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::SystemServices::{JOB_OBJECT_MSG_ABNORMAL_EXIT_PROCESS, JOB_OBJECT_MSG_EXIT_PROCESS, JOB_OBJECT_MSG_NEW_PROCESS};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForMultipleObjects,
    WaitForSingleObject,
};

use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

use crate::launch::struct_size;
use crate::security::Descriptor;
use crate::times::file_time_now;
use crate::traced::{self, Naming, ProcessSpan, TracedMember, Traces, span_of};
use crate::{own_handle, start_and_exit_of, timestamp_of, wide};

/// The completion key a job's drop posts to its port to wake its drain thread; the job's own messages carry the key 0
/// the port was associated with.
const CLOSE_KEY: usize = 1;

/// The completion key [`Job::finish_events`] posts to the job's port to have the drain thread finish the events. The port
/// queues its packets in order, and the drain thread is the one thread that takes them, so it takes them in that order:
/// every message the job posted before the finish is taken first. Order across several dequeuing threads is not kept.
const FINISH_KEY: usize = 2;

/// The longest the drain thread waits for a message before it looks again, in milliseconds: a port found empty for that
/// long lets the members that have exited settle, and the job's drop is seen within it.
const DRAIN_WAIT_MS: u32 = 100;

/// The least time [`Job::finish_events`] gives the drain thread to take the messages queued before the finish, on top
/// of the caller's `wait`: a member that lives through the whole `wait` still leaves the thread this long, so a finish
/// takes at most this much longer.
const FINISH_FLOOR: Duration = Duration::from_millis(100);

/// How many of the members a memory could not read its trouble names; the rest it counts.
const UNREAD_NAMED: usize = 3;

/// How many joined members can wait for the naming thread; one that finds the queue full is left unnamed, so the drain
/// thread never waits for a name.
const NAMING_QUEUE: usize = 256;

/// How many times a job's process id list is read before a job that keeps outgrowing its buffer is an error.
const PROCESS_ID_READS: usize = 8;

/// The most handles one `WaitForMultipleObjects` call waits on (`MAXIMUM_WAIT_OBJECTS`).
const WAIT_CHUNK: usize = 64;

/// How long [`Job::finish_events`] waits for the members a job termination took off the job's list to run their end: a
/// hang guard a passing run never reaches; a member a kill took off the job ends whatever the load.
const ENDING_GUARD: Duration = Duration::from_secs(120);

/// A member's identity: its pid and its start.
type Key = (u32, Timestamp);

/// What a job has used and holds: its CPU time, its live processes and every process it has held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Accounting {
    /// The user time of every process that has ever been in the job, those that have exited and those in the jobs nested
    /// inside it included, in 100 ns ticks.
    pub user: u64,
    /// The kernel time of the same processes, in 100 ns ticks.
    pub system: u64,
    /// The processes in the job now.
    pub active_processes: u32,
    /// The processes that have ever been in the job, those that have exited included (`TotalProcesses`).
    pub total_processes: u32,
}

impl Accounting {
    /// The user and kernel time of every process that has ever been in the job, in 100 ns ticks.
    #[must_use]
    pub fn cpu(&self) -> u64 {
        self.user + self.system
    }

    /// [`Accounting::user`] as a duration.
    #[must_use]
    pub fn user_time(&self) -> SignedDuration {
        duration_of(self.user)
    }

    /// [`Accounting::system`] as a duration.
    #[must_use]
    pub fn system_time(&self) -> SignedDuration {
        duration_of(self.system)
    }
}

/// `ticks` of 100 ns as a duration.
fn duration_of(ticks: u64) -> SignedDuration {
    SignedDuration::from_nanos_i128(i128::from(ticks) * 100)
}

/// A member a job remembers that has ended ([`Job::departed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Departure {
    /// Its pid.
    pub pid: u32,
    /// Its start, read while its process object lived: with its pid, it tells the member from a later holder of the pid.
    pub start: Timestamp,
    /// The first moment it can have started a process as a member: the later of its start and the job's creation, for a
    /// process put in the job from outside it.
    pub from: Timestamp,
    /// Its exit, the last moment it can have started a process.
    pub until: Timestamp,
}

/// The members a job remembers that have ended, with why what it remembers may lack a member, when it may
/// ([`Job::departed`]).
pub type Departures = (Vec<Departure>, Option<String>);

/// A process joining or leaving a remembering job, as the sink given to [`Job::remember`] is told of it. Each is sent
/// under the memory's lock, so a member's [`JobEvent::Spawned`] always comes before its [`JobEvent::Exited`] or
/// [`JobEvent::Left`], whichever thread settles it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobEvent {
    /// The process `pid` joined the job: started by `ppid`, running the program file named `image` (its file name
    /// alone), created at `at`, its kernel create time. A parent or an image that cannot be read is `None`.
    Spawned {
        /// Its pid.
        pid: u32,
        /// The pid of the process that started it.
        ppid: Option<u32>,
        /// Its program's file name.
        image: Option<String>,
        /// Its kernel create time.
        at: Timestamp,
    },
    /// The member `pid` ended: its exit code, its kernel exit time `at`, its run time `ran`, exit less create, and the
    /// `cpu` it used; each `None` when its end could not be read, and `cpu` also when its times could not.
    Exited {
        /// Its pid.
        pid: u32,
        /// Its exit code.
        code: Option<u32>,
        /// Its kernel exit time.
        at: Option<Timestamp>,
        /// Its exit time less its create time.
        ran: Option<SignedDuration>,
        /// The user and kernel time it used itself, as read once its exit time was set: it can miss the last clock ticks
        /// its end took.
        cpu: Option<SignedDuration>,
    },
    /// The process `pid` joined the job, but it is no member the job remembers, for the reason `why`, in words.
    Missed {
        /// Its pid.
        pid: u32,
        /// Why it was missed.
        why: String,
    },
    /// The member `pid` was still running when [`Job::finish_events`] ended the events.
    Left {
        /// Its pid.
        pid: u32,
    },
    /// The events ended without [`Job::finish_events`], for the reason `why`: the drain thread stopped on a failure,
    /// or the job was dropped first. It is the last event; members still running get no [`JobEvent::Left`].
    Stopped {
        /// Why the events stopped.
        why: String,
    },
}

/// Why a job's events stopped when it was dropped before [`Job::finish_events`].
const DROPPED_UNFINISHED: &str = "the job was dropped before its events were finished";

/// A job object, named or anonymous. One made by [`Job::create`] or [`Job::create_breakaway`] has no other limits, and
/// nothing is killed when it is dropped, which only closes this handle; one made by [`Job::create_kill_on_close`] or
/// [`Job::anonymous_kill_on_close`] ends every process in it when its last handle is closed. A process in a job cannot
/// break away from it, unless the job was made by [`Job::create_breakaway`] or
/// [`Job::anonymous_kill_on_close_breakaway`].
///
/// A job told to [`Job::remember`] before any process is put in it remembers the processes that join it: a completion
/// port reports each one, and a thread of the job's own takes each report as it comes and remembers the process with
/// the stretch of time in which it can have started a process, so that [`Job::departed`] still names a member that
/// started and ended between two looks at the job.
pub struct Job {
    handle: OwnedHandle,
    name: String,
    kill_on_close: bool,
    /// When the job was created, as the process table gives start times: no member started before it.
    created_at: Timestamp,
    /// What it remembers of the processes that joined it, once told to.
    memory: Option<Memory>,
}

/// What a job remembers of the processes that joined it, and the thread that remembers them.
struct Memory {
    shared: Arc<Shared>,
    /// The thread that takes the port's messages, until the job's drop ends it.
    drainer: Option<JoinHandle<()>>,
    /// What names the members, shared with the naming thread, which the job's drop closes and never waits for.
    traces: Arc<Mutex<Traces<Key>>>,
    /// Where [`Job::assign`] hands the naming thread what it is to name of a member it remembers.
    namer: SyncSender<Naming<Key>>,
}

/// What a remembering job shares with its drain thread.
struct Shared {
    /// A copy of the job's handle, for the thread to tell whether the job holds a process the port reported.
    job: OwnedHandle,
    /// The completion port the job posts its messages to.
    port: OwnedHandle,
    /// Set by the job's drop: the drain thread ends at its next look at the port.
    closing: AtomicBool,
    remembered: Mutex<Remembered>,
    /// Signalled, with `remembered`, once the drain thread has dropped the sink: on the finish, or on a failure.
    sink_dropped: Condvar,
    /// What a test holds the drain thread on before it takes each message.
    #[cfg(test)]
    hold: Hold,
}

/// A test's hold on the drain thread: while it is held, the thread waits before it takes its next message, outside the
/// memory's locks, and says it is parked.
#[cfg(test)]
#[derive(Default)]
struct Hold {
    state: Mutex<HoldState>,
    changed: Condvar,
}

/// Whether a test holds the drain thread, whether the thread waits on the hold, and whether the hold is released once
/// the caller starts waiting for the sink.
#[cfg(test)]
#[derive(Default)]
struct HoldState {
    held: bool,
    parked: bool,
    release_on_wait: bool,
}

#[cfg(test)]
impl Hold {
    /// Waits while the hold is held, parked.
    fn wait_while_held(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while state.held {
            state.parked = true;
            self.changed.notify_all();
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        state.parked = false;
    }

    /// Releases the hold when the caller starts waiting for the sink, if a test asked for that.
    fn release_if_asked(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.release_on_wait {
            state.held = false;
            self.changed.notify_all();
        }
    }
}

/// The members the drain thread has found, and what keeps the memory from being whole.
#[derive(Default)]
struct Remembered {
    /// Each process [`Job::assign`] put in the job or the port has reported joining it, and not yet forgotten, in the
    /// order remembered, each once.
    members: Vec<Member>,
    /// Why the drain thread stopped, once it has on a failure: nothing that joins the job is remembered after it.
    stopped: Option<String>,
    /// The members dropped from the memory, or never remembered, because their times could not be read.
    unread: Unread,
    /// What names each running member, and the members that have ended worth naming, their last times read before
    /// their handles closed ([`Job::traced`]); the naming thread fills in the names.
    traces: Arc<Mutex<Traces<Key>>>,
    /// Where each [`JobEvent`] is sent, under this lock, until [`Job::finish_events`], the job's drop or a stopped
    /// drain thread drops it; `None` for a job given no sink.
    events: Option<Sender<JobEvent>>,
    /// Whether the finish is posted to the drain thread already ([`Job::post_finish`]), so it is posted once.
    finish_posted: bool,
    /// The pids of the processes [`Job::assign`] put in the job, each with its start when it could be read, until the
    /// drain thread takes its join message, which says nothing for it, or a recording that failed takes the mark away.
    assigned: HashMap<u32, Option<Timestamp>>,
}

/// What a member's join read of it: for [`Job::traced`], a copy of its handle for the naming thread and its times
/// when it had ended already; for its [`JobEvent`]s, its parent's pid, its image's file name and, when it had ended
/// already, its exit code.
#[derive(Default)]
struct Joined {
    process: Option<OwnedHandle>,
    span: Option<ProcessSpan>,
    ppid: Option<u32>,
    image: Option<String>,
    code: Option<u32>,
}

/// The members a memory could not read: how many, and a line for each of the first [`UNREAD_NAMED`].
#[derive(Debug, Default, PartialEq, Eq)]
struct Unread {
    count: usize,
    named: Vec<String>,
}

/// A process the port reported joining the job, and the stretch of time in which it can have started a process.
#[derive(Debug, PartialEq, Eq)]
struct Member<H = OwnedHandle> {
    pid: u32,
    /// Its start, read while its process object lived.
    start: Timestamp,
    /// The later of its start and the job's creation: a process put in the job from outside it was no member before.
    from: Timestamp,
    until: Until<H>,
}

/// Until when a member can have started a process.
#[derive(Debug, PartialEq, Eq)]
enum Until<H> {
    /// It still runs: its handle is kept open, so that no other process can take its pid, until it has exited.
    Running(H),
    /// Its exit, read from its process.
    Ended(Timestamp),
}

/// A message taken from a job's completion port.
#[derive(Debug, PartialEq, Eq)]
enum Message {
    /// The process of this id joined the job.
    NewProcess(u32),
    /// The process of this id, in the job, exited.
    Exited(u32),
    /// Another of the job's messages.
    Other,
    /// The job's drop asks the drain thread to end.
    Close,
    /// [`Job::finish_events`] asks the drain thread to finish the events, after every message posted before it.
    Finish,
    /// No message came within the wait.
    Empty,
}

/// What the drain thread finds at the pid of a process the port reported joining the job.
#[derive(Debug, PartialEq, Eq)]
enum Opened<H> {
    /// The process itself, in the job, running or exited while its process object lives.
    Held(H),
    /// A process outside the job, which has taken the pid since the member ended.
    Holder(H),
    /// A process holds the pid, but whether it is the member cannot be told.
    Unknown,
    /// No process holds the pid.
    Gone,
}

/// Why the drain thread, or [`Job::assign`], remembers a process that joined the job as no member: it takes no one.
#[derive(Debug, PartialEq, Eq)]
enum Missed {
    /// It had ended and its process object was gone, or a process outside the job held its pid, when the drain thread
    /// opened it: its start is unknown, and without it no stretch of time bounds what it started.
    Gone,
    /// A process holds its pid, but whether it is the member cannot be told.
    Unknown,
    /// Its start or its exit could not be read, for this reason.
    Unread(String),
}

/// What a member's process times say of its end.
#[derive(Debug, PartialEq, Eq)]
enum Settled {
    Running,
    Ended(Timestamp),
    /// The times could not be read, for this reason.
    Unread(String),
}

/// What a member's process has come to, as its settle reads it: its times, and for one whose times carry no exit, its
/// handle.
#[derive(Debug, PartialEq, Eq)]
enum Ending {
    Running,
    /// Its end, at its exit.
    Ended(Timestamp),
    /// Its end, at the moment it was read: its handle is signalled, though its times carry no exit, as a member that
    /// never had a thread has none. The moment as the clock's `FILETIME` ticks, which its span keeps, and as a
    /// timestamp.
    Signalled {
        /// The moment, in the `FILETIME` ticks a span counts.
        ticks: u64,
        /// The same moment as a timestamp.
        at: Timestamp,
    },
    /// Its end could not be read, for this reason.
    Unread(String),
}

// SAFETY: a job handle, a completion port handle and a process handle are kernel object references with no thread
// affinity: every call made through them (`QueryInformationJobObject`, `AssignProcessToJobObject`,
// `TerminateJobObject`, `GetQueuedCompletionStatus`, `PostQueuedCompletionStatus`, `IsProcessInJob`,
// `GetProcessTimes`) may come from any thread, and the kernel serialises them on the object. Each handle is closed
// once, when the one owner holding it drops or forgets the member it belongs to, so moving the owner to another thread
// cannot close it twice.
unsafe impl Send for Job {}

// SAFETY: every `&self` method only passes the handles to the thread-safe calls above, reads the name and the creation
// time, which are never changed after creation, or reaches the remembered members through their mutex, under which
// alone a member's handle is closed; so sharing one between threads is sound.
unsafe impl Sync for Job {}

// SAFETY: as for `Job`: the job copy and the port are only passed to the thread-safe calls above and closed once, when
// the last `Arc` holding them drops; the members, with their handles, are reached only through the mutex.
unsafe impl Send for Shared {}

// SAFETY: as for `Send`; no `&Shared` closes a handle but under the mutex.
unsafe impl Sync for Shared {}

impl Drop for Job {
    fn drop(&mut self) {
        let Some(memory) = &mut self.memory else {
            return;
        };
        // The job posts nothing more; a failure leaves the association to end when the port's last handle closes.
        let _ = associate(&self.handle, std::ptr::null_mut());
        memory.shared.closing.store(true, Ordering::Release);
        // No event is sent after the drop begins; a job dropped without `finish_events` says no `Left`, only that its
        // events stopped.
        memory.shared.lock().stop_events(DROPPED_UNFINISHED);
        traced::lock(&memory.traces).close();
        // Wakes the thread at once; without the message, it sees `closing` when its current wait ends.
        // SAFETY: the port is open for the whole call, and no `OVERLAPPED` is passed.
        let _ = unsafe { PostQueuedCompletionStatus(memory.shared.port.raw(), 0, CLOSE_KEY, std::ptr::null()) };
        if let Some(drainer) = memory.drainer.take() {
            // A drain thread that panicked has ended too.
            let _ = drainer.join();
        }
    }
}

impl Job {
    /// Creates the job `name` (such as `Local\gate-job-<pid>`), with no limits and no kill-on-close.
    ///
    /// # Errors
    ///
    /// An error of kind [`io::ErrorKind::AlreadyExists`] when a job of that name exists already, whose handle is
    /// closed again at once; the system's error when the job cannot be created.
    pub fn create(name: &str) -> io::Result<Job> {
        Job::created(Some(name), None)
    }

    /// Creates the job `name` as [`Job::create`] does, made with the security `descriptor` in place of the default
    /// DACL of this process's token.
    ///
    /// # Errors
    ///
    /// As [`Job::create`].
    pub fn create_secured(name: &str, descriptor: &Descriptor) -> io::Result<Job> {
        Job::created(Some(name), Some(descriptor))
    }

    /// Creates the job `name` as [`Job::create_kill_on_close`] does, made with the security `descriptor` in place of
    /// the default DACL of this process's token.
    ///
    /// # Errors
    ///
    /// As [`Job::create_kill_on_close`].
    pub fn create_kill_on_close_secured(name: &str, descriptor: &Descriptor) -> io::Result<Job> {
        Job::create_limited(Some(name), JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, Some(descriptor))
    }

    /// Creates the job `name`, or an anonymous one, which no other process can open by a name, for `None`, with the
    /// security `security` when given, else with the default DACL of this process's token.
    fn created(name: Option<&str>, security: Option<&Descriptor>) -> io::Result<Job> {
        let created_at = now()?;
        let wide_name = name.map(wide);
        let name_pointer = wide_name.as_ref().map_or(std::ptr::null(), Vec::as_ptr);
        let attributes = security.map(|descriptor| SECURITY_ATTRIBUTES {
            nLength: struct_size::<SECURITY_ATTRIBUTES>(),
            lpSecurityDescriptor: descriptor.as_ptr(),
            bInheritHandle: 0,
        });
        let attributes_pointer = attributes.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: `SetLastError` takes no pointers. It clears the last error so that a stale `ERROR_ALREADY_EXISTS`
        // cannot pass for this call's.
        unsafe { SetLastError(0) };
        // SAFETY: `name_pointer` is null or points to `wide_name`, which is NUL-terminated and outlives the call;
        // `attributes_pointer` is null, which is allowed, or points to `attributes`, whose descriptor `security` keeps
        // alive for the call.
        let created = unsafe { CreateJobObjectW(attributes_pointer, name_pointer) };
        // SAFETY: `GetLastError` takes no pointers; it is read before anything else can set it.
        let error = unsafe { GetLastError() };
        // SAFETY: a success is a fresh handle nothing else owns, to a new job or to the one the name already held.
        let handle = unsafe { own_handle(created) }?;
        let name = name.unwrap_or_default();
        if error == ERROR_ALREADY_EXISTS {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("a job named {name} exists already")));
        }
        Ok(Job {
            handle,
            name: name.to_owned(),
            kill_on_close: false,
            created_at,
            memory: None,
        })
    }

    /// Has the job remember every process that joins it from now on, through a completion port associated with it now,
    /// before any process is put in it, and a thread that takes each of the port's messages as it comes; both stay until
    /// the job is dropped. A job that remembers already is left as it is, and `events` dropped.
    ///
    /// Given `events`, the job sends a [`JobEvent`] to it for each process that joins it and each member that ends,
    /// until [`Job::finish_events`] or its drop. The sink is given here, before any process joins, so no member's exit
    /// comes without its spawn.
    ///
    /// # Errors
    ///
    /// The system's error when the port cannot be created or associated with the job, the job's handle cannot be
    /// copied for the thread, or the thread cannot be started.
    pub fn remember(&mut self, events: Option<Sender<JobEvent>>) -> io::Result<()> {
        if self.memory.is_some() {
            return Ok(());
        }
        // SAFETY: an invalid file handle with no existing port asks for a new port, which takes no pointers. A success is
        // a fresh handle nothing else owns.
        let port = unsafe { own_handle(CreateIoCompletionPort(INVALID_HANDLE_VALUE, std::ptr::null_mut(), 0, 1)) }?;
        let traces = Arc::new(Mutex::new(Traces::default()));
        let shared = Arc::new(Shared {
            job: duplicate(&self.handle)?,
            port,
            closing: AtomicBool::new(false),
            remembered: Mutex::new(Remembered {
                traces: Arc::clone(&traces),
                events,
                ..Remembered::default()
            }),
            sink_dropped: Condvar::new(),
            #[cfg(test)]
            hold: Hold::default(),
        });
        let (namer, joins) = std::sync::mpsc::sync_channel(NAMING_QUEUE);
        let assigner = namer.clone();
        let named = Arc::clone(&traces);
        // Never joined: it holds no handle of the job's, and ends when the drain thread and the job drop `namer`.
        std::thread::Builder::new()
            .name("job-naming".to_owned())
            .spawn(move || traced::name_each(&named, &joins))?;
        associate(&self.handle, shared.port.raw())?;
        let drained = Arc::clone(&shared);
        let created_at = self.created_at;
        let spawned = std::thread::Builder::new()
            .name("job-memory".to_owned())
            .spawn(move || drained.drain(created_at, &namer));
        let drainer = match spawned {
            Ok(drainer) => drainer,
            Err(error) => {
                // A failure leaves the association to end when the port's last handle closes, at this return.
                let _ = associate(&self.handle, std::ptr::null_mut());
                return Err(error);
            }
        };
        self.memory = Some(Memory {
            shared,
            drainer: Some(drainer),
            traces,
            namer: assigner,
        });
        Ok(())
    }

    /// Creates the job `name` as [`Job::create`] does, then has it end every process in it when its last handle is
    /// closed (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`): once this handle is dropped, or the process holding it ends, no
    /// process in the job outlives it unless another handle to the job is open. A [`crate::PipedLaunch`] started in
    /// it gives the command no handle to it, so the command cannot keep its own job open.
    ///
    /// # Errors
    ///
    /// As [`Job::create`]; and the system's error when the limit cannot be set, the job's handle closed again.
    pub fn create_kill_on_close(name: &str) -> io::Result<Job> {
        Job::create_limited(Some(name), JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, None)
    }

    /// Creates an anonymous job that ends every process in it when its last handle is closed, as
    /// [`Job::create_kill_on_close`] does: having no name, no other process can open it, or take its name first.
    ///
    /// # Errors
    ///
    /// The system's error when the job cannot be created, or its limit cannot be set.
    pub fn anonymous_kill_on_close() -> io::Result<Job> {
        Job::create_limited(None, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, None)
    }

    /// Creates an anonymous job as [`Job::anonymous_kill_on_close`] does, and lets a process in it create one outside
    /// it (`JOB_OBJECT_LIMIT_BREAKAWAY_OK`), as a [`crate::PipedLaunch`] started from inside it needs: the process it
    /// creates is not ended with the job.
    ///
    /// # Errors
    ///
    /// As [`Job::anonymous_kill_on_close`].
    pub fn anonymous_kill_on_close_breakaway() -> io::Result<Job> {
        Job::create_limited(None, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK, None)
    }

    /// Creates the job `name` as [`Job::create`] does, with nothing killed when it is dropped, and lets a process in it
    /// create one outside it with `CREATE_BREAKAWAY_FROM_JOB` (`JOB_OBJECT_LIMIT_BREAKAWAY_OK`): the process it creates
    /// is not in the job, as a packaged app a process of the job starts is not.
    ///
    /// # Errors
    ///
    /// As [`Job::create`]; and the system's error when the limit cannot be set, the job's handle closed again.
    pub fn create_breakaway(name: &str) -> io::Result<Job> {
        Job::create_limited(Some(name), JOB_OBJECT_LIMIT_BREAKAWAY_OK, None)
    }

    /// Creates the job `name`, or an anonymous one for `None`, with the limits `flags`; it ends every process in it when
    /// its last handle is closed only when they hold `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
    fn create_limited(name: Option<&str>, flags: u32, security: Option<&Descriptor>) -> io::Result<Job> {
        let mut job = Job::created(name, security)?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = flags;
        // SAFETY: the handle is open for the whole call, with the `JOB_OBJECT_SET_ATTRIBUTES` access a new job's
        // handle has; `limits` is a whole extended limit structure of the size passed, read only.
        let set = unsafe {
            SetInformationJobObject(
                job.handle.raw(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                struct_size::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(),
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        job.kill_on_close = flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE != 0;
        Ok(job)
    }

    /// Whether it ends every process in it when its last handle is closed ([`Job::create_kill_on_close`]).
    pub(crate) fn kills_on_close(&self) -> bool {
        self.kill_on_close
    }

    /// The name it was created by; empty for an anonymous job.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Puts the process behind `process` in the job, and with it every process it starts from then on. A job that
    /// remembers remembers the process at once, from `process`, while it is still suspended: its spawn is sent now,
    /// and its own join message, when the drain thread takes it, says nothing more.
    pub(crate) fn assign(&self, process: &OwnedHandle, pid: u32) -> io::Result<()> {
        let Some(memory) = &self.memory else {
            return assign_to(&self.handle, process);
        };
        // Marked, with its start, before the join message can be posted, so the drain thread, whenever it takes that
        // message, knows it, and a failed recording can tell whether it has taken it.
        memory.shared.lock().assigned.insert(pid, start_of_process(process));
        if let Err(error) = assign_to(&self.handle, process) {
            memory.shared.lock().assigned.remove(&pid);
            return Err(error);
        }
        memory.record(pid, duplicate_query(process), self.created_at);
        Ok(())
    }

    /// The ids of every process in the job now, those in the jobs nested inside it included.
    ///
    /// # Errors
    ///
    /// The system's error when the job cannot be queried.
    pub fn process_ids(&self) -> io::Result<Vec<u32>> {
        process_ids(&self.handle)
    }

    /// Whether the process behind `process`, open with `PROCESS_QUERY_LIMITED_INFORMATION`, is in the job, or in a job
    /// nested inside it (`IsProcessInJob`).
    pub(crate) fn holds(&self, process: &OwnedHandle) -> io::Result<bool> {
        holds(&self.handle, process)
    }

    /// Whether the process behind `process`, open with `PROCESS_QUERY_LIMITED_INFORMATION`, is in this job, or in a job
    /// nested inside it (`IsProcessInJob` on this job, not on any job).
    ///
    /// # Errors
    ///
    /// The system's error when that cannot be read.
    pub fn holds_process(&self, process: std::os::windows::io::BorrowedHandle<'_>) -> io::Result<bool> {
        let process = std::os::windows::io::AsRawHandle::as_raw_handle(&process);
        // SAFETY: the handle is borrowed open for the whole call, and the guard made from it is never dropped, so it
        // never closes a handle it does not own.
        let guard = std::mem::ManuallyDrop::new(unsafe { own_handle(process) }?);
        self.holds(&guard)
    }

    /// The CPU time the job has used, every process ever in it counted, and the processes it holds now.
    ///
    /// # Errors
    ///
    /// The system's error when the job cannot be queried.
    pub fn accounting(&self) -> io::Result<Accounting> {
        accounting(&self.handle)
    }

    /// The bytes every process ever in the job has written, to files, pipes and devices alike, those that have exited
    /// and those in the jobs nested inside it included.
    ///
    /// # Errors
    ///
    /// The system's error when the job cannot be queried.
    pub fn written_bytes(&self) -> io::Result<u64> {
        written_bytes(&self.handle)
    }

    /// The most memory the processes of the job had committed at once, in bytes, since the job was made: committed
    /// memory, not memory in use, so pages reserved in the page file but never touched count. The processes of the jobs
    /// nested inside it count, and the figure stays once they have exited; a process outside the job, one that broke
    /// away or that a service started, does not.
    ///
    /// # Errors
    ///
    /// The system's error when the job cannot be queried.
    pub fn peak_commit(&self) -> io::Result<u64> {
        peak_commit(&self.handle)
    }

    /// Ends every process in the job, and in the jobs nested inside it, with `exit_code`.
    ///
    /// # Errors
    ///
    /// The system's error when the job cannot be terminated.
    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        terminate(&self.handle, exit_code)
    }

    /// Each remembered member that has ended, in the order the port reported them, with why the memory may lack a
    /// member: its drain thread stopped on a failure or a panic, or a member's times could not be read. A member found
    /// to have exited has its exit kept and its handle closed. Empty for a job not told to [`Job::remember`].
    ///
    /// A member that had ended and whose process object was gone, or whose pid a process outside the job held, when the
    /// drain thread opened it is not remembered, and not said: its start is unknown, so no stretch of time bounds what
    /// it started, and a process under its pid may be a stranger's. The system does not guarantee it posts every
    /// message either ("messages are intended only as notifications and their delivery to the completion port is not
    /// guaranteed", `JOBOBJECT_ASSOCIATE_COMPLETION_PORT`), so a process the job held may be missing from what it
    /// remembers.
    #[must_use]
    pub fn departed(&self) -> Departures {
        let Some(memory) = &self.memory else {
            return (Vec::new(), None);
        };
        let finished = memory.drainer.as_ref().is_some_and(JoinHandle::is_finished);
        let mut remembered = memory.shared.lock();
        remembered.settle();
        let ended = remembered.members.iter().filter_map(Member::departed).collect();
        (ended, trouble(remembered.stopped.as_deref(), finished, &remembered.unread))
    }

    /// Forgets each remembered member named in `gone` by its pid, its start and its exit: a look has taken what it
    /// started, and a process that has ended starts nothing more. The kill memory keeps nothing of a member forgotten;
    /// its trace stays, so the ended record still names it.
    pub fn forget(&self, gone: &[(u32, Timestamp, Timestamp)]) {
        if let Some(memory) = &self.memory {
            memory
                .shared
                .lock()
                .members
                .retain(|member| !member.last().is_some_and(|last| gone.contains(&(member.pid, member.start, last))));
        }
    }

    /// The members the job remembers as its release can name them: each running one, its times read now through the
    /// handle the memory holds, and each that has ended worth naming, its times as they were read before its handle
    /// closed (at most 256, those with the most CPU). A member whose times cannot be read is
    /// left out. Empty for a job not told to [`Job::remember`].
    #[must_use]
    pub fn traced(&self) -> Vec<TracedMember> {
        let Some(memory) = &self.memory else {
            return Vec::new();
        };
        let remembered = memory.shared.lock();
        let traces = traced::lock(&remembered.traces);
        let running = remembered.members.iter().filter_map(|member| {
            let Until::Running(process) = &member.until else {
                return None;
            };
            Some(traces.running(&member.key())?.with(span_of(process).ok()?))
        });
        running.chain(traces.ended_members()).collect()
    }

    /// Ends the [`JobEvent`]s given to [`Job::remember`]: waits at most `wait` for the members still running to end,
    /// settles them, sending [`JobEvent::Exited`] for each that has, sends [`JobEvent::Left`] for each still running,
    /// then drops the sink, so a receiver's iterator ends. No event is sent after it. The memory's lock is not held
    /// through the wait. A second call, or a call on a job given no sink, does nothing.
    ///
    /// The finish is run by the drain thread, after every message the job posted before it, so a member the drain
    /// thread had not taken yet still gets its [`JobEvent::Spawned`]. The drain thread gets at least [`FINISH_FLOOR`]
    /// after `wait` to take those messages, so a finish takes at most that much longer. A drain thread that has ended,
    /// or has not run the finish by then, leaves the finish to this call.
    ///
    /// A member still running after `wait` that the job no longer lists has begun to end: a job termination took it off
    /// the list, though a member starved of a processor runs its end seconds later. Those are waited for up to
    /// [`ENDING_GUARD`], `waiting` told their pids first, once, so each gets its [`JobEvent::Exited`]; `waiting` is not
    /// called when there are none. A member the job still lists, or every member when the list cannot be read, gets
    /// its [`JobEvent::Left`] after `wait` alone.
    pub fn finish_events(&self, wait: Duration, waiting: impl FnOnce(&[u32])) {
        self.finish_events_within(wait, FINISH_FLOOR, waiting);
    }

    /// [`Job::finish_events`], with `floor` as the least time the drain thread gets after `wait` to take the messages
    /// queued before the finish.
    fn finish_events_within(&self, wait: Duration, floor: Duration, waiting: impl FnOnce(&[u32])) {
        let Some(memory) = &self.memory else {
            return;
        };
        let begun = Instant::now();
        let waitable = {
            let remembered = memory.shared.lock();
            if remembered.events.is_none() {
                return;
            }
            remembered.waitable()
        };
        wait_for_all(&waitable, wait);
        self.wait_for_ending(memory, waiting);
        let draining = !memory.drainer.as_ref().is_some_and(JoinHandle::is_finished);
        let mut remembered = if self.post_finish() && draining {
            let left = drain_turn(wait, begun.elapsed(), floor);
            let waited = memory.shared.sink_dropped.wait_timeout_while(memory.shared.lock(), left, |remembered| {
                #[cfg(test)]
                memory.shared.hold.release_if_asked();
                remembered.events.is_some()
            });
            waited.unwrap_or_else(PoisonError::into_inner).0
        } else {
            memory.shared.lock()
        };
        remembered.finish();
    }

    /// Waits up to [`ENDING_GUARD`] for the running members the job no longer lists whose handle is not signalled yet,
    /// telling `waiting` their pids first; nothing when there are none, the sink is gone, or the job's list cannot be
    /// read.
    fn wait_for_ending(&self, memory: &Memory, waiting: impl FnOnce(&[u32])) {
        // The running members are copied before the list is read: each was on the list when it was recorded, so one
        // missing from the later read was taken off it, and a process that joins between the two is not in the copy.
        let running = {
            let remembered = memory.shared.lock();
            if remembered.events.is_none() {
                return;
            }
            remembered.waitable_by_pid()
        };
        let Ok(listed) = self.process_ids() else {
            return;
        };
        let (pids, handles): (Vec<u32>, Vec<OwnedHandle>) = running
            .into_iter()
            .filter(|(pid, _)| !listed.contains(pid))
            // SAFETY: the handle is open with `SYNCHRONIZE` access for the whole call, which takes no pointers.
            .filter(|(_, process)| unsafe { WaitForSingleObject(process.raw(), 0) } != WAIT_OBJECT_0)
            .unzip();
        if pids.is_empty() {
            return;
        }
        waiting(&pids);
        wait_for_all(&handles, ENDING_GUARD);
    }

    /// Posts the finish to the drain thread, once, behind every message the job has posted; nothing for a job whose
    /// sink is gone. Whether a finish is on its way to the drain thread, posted now or before.
    fn post_finish(&self) -> bool {
        let Some(memory) = &self.memory else {
            return false;
        };
        let mut remembered = memory.shared.lock();
        if remembered.events.is_none() {
            return false;
        }
        if remembered.finish_posted {
            return true;
        }
        // SAFETY: the port is open for the whole call, and no `OVERLAPPED` is passed.
        let posted = unsafe { PostQueuedCompletionStatus(memory.shared.port.raw(), 0, FINISH_KEY, std::ptr::null()) } != 0;
        remembered.finish_posted = posted;
        posted
    }
}

impl Shared {
    /// The remembered members, for one change or one read.
    fn lock(&self) -> MutexGuard<'_, Remembered> {
        // A panic under the lock leaves no member half added or half removed: each change is one call.
        self.remembered.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The drain thread: remembers each process the port reports joining the job, the job having been created at
    /// `created_at`, until the job's drop asks it to end; a failure is kept for [`Job::departed`] to say. A member's exit
    /// message, and each wait that finds no message, keep the exits of the members that have ended, closing their
    /// handles. Each member is remembered before it is named: a copy of its handle goes to the naming thread through
    /// `namer`, and a full queue or an ended naming thread leaves it unnamed.
    fn drain(&self, created_at: Timestamp, namer: &SyncSender<Naming<Key>>) {
        let take = |wait| {
            #[cfg(test)]
            self.hold.wait_while_held();
            if self.closing.load(Ordering::Acquire) {
                Ok(Message::Close)
            } else {
                take_message(&self.port, wait)
            }
        };
        let found = |pid| {
            // A process put in the job by `Job::assign` was remembered there; its join message says nothing more.
            let marked = self.lock().assigned.remove(&pid);
            // A mark without a start cannot be told from the process at its pid, so it is taken for it.
            if marked.is_some_and(|start| start.is_none_or(|start| remembered_at_assignment(pid, start))) {
                return;
            }
            match member(&self.job, pid, created_at) {
                Ok((member, joined)) => {
                    let naming = self.lock().add(member, joined);
                    // An unnamed member is still traced, under its image's file name or its pid.
                    if let Some(naming) = naming {
                        drop(namer.try_send(naming));
                    }
                }
                Err(missed) => self.lock().missed(pid, missed),
            }
        };
        let exited = |pid| self.lock().exited(pid);
        let finish = || {
            self.lock().finish();
            self.sink_dropped.notify_all();
        };
        if let Err(error) = drain_loop(take, found, exited, || self.lock().settle(), finish) {
            let mut remembered = self.lock();
            let why = error.to_string();
            // Nothing that joins the job is remembered from here, so no event is sent either.
            remembered.stop_events(&why);
            remembered.stopped = Some(why);
            drop(remembered);
            self.sink_dropped.notify_all();
        }
    }
}

impl Memory {
    /// Remembers the process `pid`, just put in the job created at `created_at`, through `copied`, a copy of its handle
    /// with query access, as the drain thread remembers a process the port reports: read now, while it is still
    /// suspended, so its spawn names its parent and its image however late the drain thread runs, and the copy is kept
    /// while it runs.
    ///
    /// Nothing is recorded once the drain thread has stopped. A recording whose copy or read fails sends nothing of its
    /// own: while the pid's mark is still there, it takes the mark away, so the drain thread reads the process as its
    /// own when it takes its join message; once the drain thread has taken the message and passed the process by, the
    /// recording reads the process at its pid, as the drain thread would have, and reports what that gives.
    fn record(&self, pid: u32, copied: io::Result<OwnedHandle>, created_at: Timestamp) {
        let read = copied.ok().and_then(|copy| read_member(pid, Opened::Held(copy), created_at).ok());
        let read = if let Some(read) = read {
            Ok(read)
        } else {
            let mut remembered = self.shared.lock();
            if remembered.assigned.remove(&pid).is_some() || remembered.stopped.is_some() {
                return;
            }
            drop(remembered);
            member(&self.shared.job, pid, created_at)
        };
        let naming = {
            let mut remembered = self.shared.lock();
            if remembered.stopped.is_some() {
                remembered.assigned.remove(&pid);
                return;
            }
            match read {
                Ok((member, joined)) => remembered.add(member, joined),
                Err(missed) => {
                    remembered.missed(pid, missed);
                    None
                }
            }
        };
        // An unnamed member is still traced, under its image's file name or its pid.
        if let Some(naming) = naming {
            drop(self.namer.try_send(naming));
        }
    }
}

impl Remembered {
    /// Adds `member`, with what its join read of it, `joined`, unless the same member, by its pid and start, is
    /// remembered already: a running member is traced until it ends, and one that had ended already goes to the book
    /// when it is worth naming. Its [`JobEvent::Spawned`] is sent, and for one that had ended already its
    /// [`JobEvent::Exited`] with it. What the naming thread is to name, when the member is traced and its handle was
    /// copied.
    fn add(&mut self, member: Member, joined: Joined) -> Option<Naming<Key>> {
        if self.members.iter().any(|known| known.key() == member.key()) {
            return None;
        }
        let Joined {
            process,
            span,
            ppid,
            image,
            code,
        } = joined;
        let events = self.events.as_ref();
        tell(
            events,
            JobEvent::Spawned {
                pid: member.pid,
                ppid,
                image,
                at: member.start,
            },
        );
        if let Until::Ended(exit) = member.until {
            tell(events, exited(&member, code, exit, span));
        }
        let key = member.key();
        let traced = {
            let mut traces = traced::lock(&self.traces);
            match (&member.until, span) {
                (Until::Running(_), _) => {
                    traces.joined(key, member.pid);
                    true
                }
                (Until::Ended(_), Some(span)) => traces.joined_ended(key, member.pid, span),
                (Until::Ended(_), None) => false,
            }
        };
        self.members.push(member);
        process.filter(|_| traced).map(|process| Naming { key, process })
    }

    /// Notes the process `pid` that [`Job::assign`] put in the job or the port reported joining it, which is remembered
    /// as no member for `missed`: its [`JobEvent::Missed`] is sent whatever the reason; one whose times could not be
    /// read is also said in [`Remembered::unread`]; one found gone, or whose holder cannot be told, is not.
    fn missed(&mut self, pid: u32, missed: Missed) {
        let why = match &missed {
            Missed::Gone => "ended before it could be opened".to_owned(),
            Missed::Unknown => "whether the process at its pid is the member could not be told".to_owned(),
            Missed::Unread(why) => format!("its times could not be read: {why}"),
        };
        tell(self.events.as_ref(), JobEvent::Missed { pid, why });
        if let Missed::Unread(why) = missed {
            self.unread.add(format!("the times of member {pid} could not be read: {why}"));
        }
    }

    /// Keeps the exit of each running member that has exited, closing its handle; one whose exit cannot be read is
    /// dropped, and said in [`Remembered::unread`].
    fn settle(&mut self) {
        self.settle_where(|_| true);
    }

    /// Keeps the exit of the running member `pid`, which the port reported exiting, closing its handle, as
    /// [`Remembered::settle`] does; no other member is touched.
    fn exited(&mut self, pid: u32) {
        self.settle_where(|member| member.pid == pid);
    }

    /// Settles each running member `chosen` picks, as [`Remembered::settle`] says. One that has ended has its last
    /// times and its exit code read through its handle before it closes, goes to the book with its name, and has its
    /// [`JobEvent::Exited`] sent; one whose exit cannot be read is sent one that knows nothing of its end. A member
    /// whose times carry no exit settles as ended once its handle is signalled, at the moment it is read, with no exit
    /// code of its own.
    fn settle_where(&mut self, chosen: impl Fn(&Member) -> bool) {
        let unread = &mut self.unread;
        let events = self.events.as_ref();
        let mut traces = traced::lock(&self.traces);
        self.members.retain_mut(|member| {
            if !chosen(member) {
                return true;
            }
            let Until::Running(process) = &member.until else {
                return true;
            };
            let (exit, code, by_handle) = match ending(process) {
                Ending::Running => return true,
                Ending::Ended(exit) => (exit, exit_code(process), None),
                // A member that never had a thread has no exit code of its own: what it reads is `STILL_ACTIVE`.
                Ending::Signalled { ticks, at } => (at, None, Some(ticks)),
                Ending::Unread(why) => {
                    tell(
                        events,
                        JobEvent::Exited {
                            pid: member.pid,
                            code: None,
                            at: None,
                            ran: None,
                            cpu: None,
                        },
                    );
                    traces.forget(member.key());
                    unread.add(format!("the exit of member {} could not be read: {why}", member.pid));
                    return false;
                }
            };
            // An exited process's exit time is final, but its CPU can still grow by the ticks its last thread takes until
            // the handle is signalled, which this read may miss. One whose times carry no exit ends at the moment its
            // signalled handle was read.
            let mut span = span_of(process).ok();
            if let (Some(span), Some(ticks)) = (&mut span, by_handle) {
                span.exited = Some(ticks);
            }
            traces.ended(member.key(), span);
            tell(events, exited(member, code, exit, span));
            member.until = Until::Ended(exit);
            true
        });
    }

    /// A handle to wait on for each running member: a copy of the member's own handle, with the `SYNCHRONIZE` access the
    /// wait asks for, which a handle opened with query access alone refuses. A member whose own handle carries no
    /// `SYNCHRONIZE` is opened by its pid instead, which the member's open handle keeps its own. A member neither gives
    /// a handle for is not waited on.
    fn waitable(&self) -> Vec<OwnedHandle> {
        self.waitable_by_pid().into_iter().map(|(_, process)| process).collect()
    }

    /// The pid and a handle to wait on, as [`Remembered::waitable`] gives it, of each running member.
    fn waitable_by_pid(&self) -> Vec<(u32, OwnedHandle)> {
        self.members
            .iter()
            .filter_map(|member| {
                let Until::Running(process) = &member.until else {
                    return None;
                };
                copy_of(process, PROCESS_SYNCHRONIZE, 0)
                    // SAFETY: `OpenProcess` takes no pointers. A success is a fresh handle nothing else owns.
                    .or_else(|_| unsafe { own_handle(OpenProcess(PROCESS_SYNCHRONIZE, 0, member.pid)) })
                    .ok()
                    .map(|process| (member.pid, process))
            })
            .collect()
    }

    /// Settles every running member, sends [`JobEvent::Left`] for each still running, and drops the sink; nothing
    /// once the sink is gone.
    fn finish(&mut self) {
        if self.events.is_none() {
            return;
        }
        self.settle();
        let events = self.events.take();
        for member in &self.members {
            if matches!(member.until, Until::Running(_)) {
                tell(events.as_ref(), JobEvent::Left { pid: member.pid });
            }
        }
    }

    /// Sends [`JobEvent::Stopped`] for `why` and drops the sink; nothing once the sink is gone.
    fn stop_events(&mut self, why: &str) {
        if let Some(events) = self.events.take() {
            tell(Some(&events), JobEvent::Stopped { why: why.to_owned() });
        }
    }
}

/// Sends `event` to `events`, when there is a sink. A receiver that has gone wants no more events, and the memory is
/// the same either way, so a failed send is dropped.
fn tell(events: Option<&Sender<JobEvent>>, event: JobEvent) {
    if let Some(events) = events {
        drop(events.send(event));
    }
}

/// The [`JobEvent::Exited`] of `member`, which exited at `exit` with `code`, its last times `span` when they were read.
fn exited<H>(member: &Member<H>, code: Option<u32>, exit: Timestamp, span: Option<ProcessSpan>) -> JobEvent {
    JobEvent::Exited {
        pid: member.pid,
        code,
        at: Some(exit),
        ran: Some(exit.duration_since(member.start)),
        cpu: span.map(|span| duration_of(span.cpu)),
    }
}

/// The exit code of the exited process behind `process`, open with query access; `None` when it cannot be read.
fn exit_code(process: &OwnedHandle) -> Option<u32> {
    let mut code = 0;
    // SAFETY: the handle is open for the whole call with `PROCESS_QUERY_LIMITED_INFORMATION` access, which the call
    // asks for, and `code` is writable.
    let read = unsafe { GetExitCodeProcess(process.raw(), &raw mut code) };
    (read != 0).then_some(code)
}

/// The file name of the program the process behind `process` runs, open with query access; `None` when it cannot be
/// read.
fn image_name(process: &OwnedHandle) -> Option<String> {
    // SAFETY: the handle is open for the whole borrow, which ends with this call.
    let path = crate::image_path_of(unsafe { BorrowedHandle::borrow_raw(process.raw()) }).ok()?;
    Some(path.file_name()?.to_string_lossy().into_owned())
}

/// How long the drain thread gets to take the messages queued before the finish, `spent` of the caller's `wait` having
/// passed: what is left of it, and never less than `floor`.
fn drain_turn(wait: Duration, spent: Duration, floor: Duration) -> Duration {
    wait.saturating_sub(spent).max(floor)
}

/// Waits until every process behind `processes`, open with `SYNCHRONIZE` access, has ended, or `wait` has passed,
/// [`WAIT_CHUNK`] at a time. A wait that times out or fails only ends early: what has not ended is still running.
fn wait_for_all(processes: &[OwnedHandle], wait: Duration) {
    let deadline = Instant::now().checked_add(wait);
    for chunk in processes.chunks(WAIT_CHUNK) {
        let left = deadline.map_or(Duration::MAX, |deadline| deadline.saturating_duration_since(Instant::now()));
        // Below `INFINITE`, so even the longest wait ends.
        let millis = u32::try_from(left.as_millis()).unwrap_or(u32::MAX).min(u32::MAX - 1);
        let handles: Vec<HANDLE> = chunk.iter().map(OwnedHandle::raw).collect();
        let Ok(count) = u32::try_from(handles.len()) else {
            return;
        };
        // SAFETY: `handles` holds `count` handles, each open for the whole call with `SYNCHRONIZE` access, and outlives
        // the call; at most `MAXIMUM_WAIT_OBJECTS` are passed.
        let _ = unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 1, millis) };
    }
}

impl Unread {
    /// Counts one more member that could not be read, keeping its `line` while fewer than [`UNREAD_NAMED`] are kept.
    fn add(&mut self, line: String) {
        self.count += 1;
        if self.named.len() < UNREAD_NAMED {
            self.named.push(line);
        }
    }
}

impl<H> Member<H> {
    /// Its last moment, once it has ended; `None` while it runs.
    fn last(&self) -> Option<Timestamp> {
        match &self.until {
            Until::Running(_) => None,
            Until::Ended(last) => Some(*last),
        }
    }

    /// Its identity: its pid and its start.
    fn key(&self) -> (u32, Timestamp) {
        (self.pid, self.start)
    }

    /// It as a member that has ended; `None` while it runs.
    fn departed(&self) -> Option<Departure> {
        Some(Departure {
            pid: self.pid,
            start: self.start,
            from: self.from,
            until: self.last()?,
        })
    }
}

/// The drain thread's loop: takes each message ([`take_message`], waiting at most [`DRAIN_WAIT_MS`]), hands each
/// process reported joining the job to `found` and each reported exiting to `exited`, runs `idle` after each wait
/// that found no message and `finish` on the finish. Returns when a message asks it to close.
fn drain_loop(
    mut take: impl FnMut(u32) -> io::Result<Message>,
    mut found: impl FnMut(u32),
    mut exited: impl FnMut(u32),
    mut idle: impl FnMut(),
    mut finish: impl FnMut(),
) -> io::Result<()> {
    loop {
        match take(DRAIN_WAIT_MS)? {
            Message::Close => return Ok(()),
            Message::Finish => finish(),
            Message::Empty => idle(),
            Message::NewProcess(pid) => found(pid),
            Message::Exited(pid) => exited(pid),
            Message::Other => {}
        }
    }
}

/// The next message on `port`, waiting at most `wait` milliseconds for one.
fn take_message(port: &OwnedHandle, wait: u32) -> io::Result<Message> {
    let mut message = 0_u32;
    let mut key = 0_usize;
    let mut overlapped: *mut OVERLAPPED = std::ptr::null_mut();
    // SAFETY: the port is open for the whole call, and every pointer is to a writable local.
    let taken = unsafe { GetQueuedCompletionStatus(port.raw(), &raw mut message, &raw mut key, &raw mut overlapped, wait) };
    if taken == 0 {
        // SAFETY: `GetLastError` takes no pointers; it is read before anything else can set it.
        let error = unsafe { GetLastError() };
        // No message taken and a timeout: the port is empty.
        if overlapped.is_null() && error == WAIT_TIMEOUT {
            return Ok(Message::Empty);
        }
        return Err(io::Error::from_raw_os_error(error.cast_signed()));
    }
    if key == CLOSE_KEY {
        return Ok(Message::Close);
    }
    if key == FINISH_KEY {
        return Ok(Message::Finish);
    }
    if ![
        JOB_OBJECT_MSG_NEW_PROCESS,
        JOB_OBJECT_MSG_EXIT_PROCESS,
        JOB_OBJECT_MSG_ABNORMAL_EXIT_PROCESS,
    ]
    .contains(&message)
    {
        return Ok(Message::Other);
    }
    // A job's message carries the process id where an I/O completion carries its `OVERLAPPED`.
    let pid = u32::try_from(overlapped.addr()).map_err(io::Error::other)?;
    Ok(if message == JOB_OBJECT_MSG_NEW_PROCESS {
        Message::NewProcess(pid)
    } else {
        Message::Exited(pid)
    })
}

/// The process `pid` the port reported joining the job behind `job`, which was created at `created_at`, as
/// [`remembered_as`] remembers it, with a copy of its handle for the naming thread, its parent's pid, its image's file
/// name and, when it has ended already, its times and its exit code, read while its process object is held; nothing
/// is read of a process that is no member.
fn member(job: &OwnedHandle, pid: u32, created_at: Timestamp) -> Result<(Member, Joined), Missed> {
    read_member(pid, kept(open_any(pid), |process| holds(job, process)), created_at)
}

/// The process `pid` that joined the job created at `created_at`, `opened` at its pid or from the handle it was put in
/// the job by, as [`remembered_as`] remembers it, with what its join reads of it ([`joined_of`]).
fn read_member(pid: u32, opened: Opened<OwnedHandle>, created_at: Timestamp) -> Result<(Member, Joined), Missed> {
    let mut joined = Joined::default();
    let times = |process: &OwnedHandle| {
        let (times, read) = joined_of(process);
        joined = read;
        times
    };
    let member = remembered_as(pid, opened, times, created_at)?;
    Ok((member, joined))
}

/// Whether the process the port reported joining the job as `pid` is the one [`Job::assign`] remembered, which
/// started at `start`: the process at the pid started then, or it cannot be opened, or its start cannot be read, to
/// tell it from that one.
fn remembered_at_assignment(pid: u32, start: Timestamp) -> bool {
    match open_any(pid) {
        Ok(Some(process)) => start_of_process(&process).is_none_or(|found| found == start),
        Ok(None) | Err(_) => true,
    }
}

/// The start of the process behind `process`, open with query access; `None` when it cannot be read.
fn start_of_process(process: &OwnedHandle) -> Option<Timestamp> {
    // SAFETY: the handle has `PROCESS_QUERY_LIMITED_INFORMATION` access and stays open for the whole call.
    let (start, _) = unsafe { start_and_exit_of(process.raw()) }.ok()?;
    timestamp_of(start)
}

/// The times of the process behind `process`, open with query access, its start and its exit as FILETIME ticks, and
/// what its join reads of it: a copy of its handle for the naming thread, its parent's pid, its image's file name and,
/// when it has ended already, its span and its exit code.
fn joined_of(process: &OwnedHandle) -> (io::Result<(u64, u64)>, Joined) {
    // SAFETY: the handle passed has `PROCESS_QUERY_LIMITED_INFORMATION` access, borrowed, so open, for the whole call.
    let times = unsafe { start_and_exit_of(process.raw()) };
    let ended = matches!(times, Ok((_, exit)) if exit != 0);
    // Read after the exit: one the exit saw ended is ended in its span too, and its code is final; one that ends
    // between the two reads stays running, for its settle to book.
    let joined = Joined {
        process: duplicate_query(process).ok(),
        span: span_of(process).ok().filter(|span| span.exited.is_some()),
        ppid: proc_table::win32::parent_pid_of(process).ok(),
        image: image_name(process),
        code: if ended { exit_code(process) } else { None },
    };
    (times, joined)
}

/// Puts the process behind `process` in the job behind `job`.
fn assign_to(job: &OwnedHandle, process: &OwnedHandle) -> io::Result<()> {
    // SAFETY: both handles are open for the whole call; the process handle `CreateProcessW` or `CreateProcessAsUserW`
    // returned has the `PROCESS_SET_QUOTA` and `PROCESS_TERMINATE` access the call asks for.
    let assigned = unsafe { AssignProcessToJobObject(job.raw(), process.raw()) };
    if assigned == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The process `pid` the port reported joining the job created at `created_at`, `opened` at its pid: while the job
/// holds it, a member from the later of its start and the job's creation until its exit, as its `times` say them, its
/// handle kept while it runs; else, or when its times cannot be read, why it is no member. A member found gone takes no
/// one: its start is unknown, and a window guessed for it could hold a process a stranger that held its pid started.
fn remembered_as<H>(
    pid: u32,
    opened: Opened<H>,
    times: impl FnOnce(&H) -> io::Result<(u64, u64)>,
    created_at: Timestamp,
) -> Result<Member<H>, Missed> {
    let process = match opened {
        Opened::Held(process) => process,
        Opened::Holder(_) | Opened::Gone => return Err(Missed::Gone),
        Opened::Unknown => return Err(Missed::Unknown),
    };
    let times = times(&process);
    let start = start_of(&times)?;
    let until = match settled(times) {
        Settled::Running => Until::Running(process),
        Settled::Ended(exit) => Until::Ended(exit),
        Settled::Unread(why) => return Err(Missed::Unread(why)),
    };
    Ok(Member {
        pid,
        start,
        from: start.max(created_at),
        until,
    })
}

/// The start a process's `times`, its start and its exit as FILETIME ticks, give.
fn start_of(times: &io::Result<(u64, u64)>) -> Result<Timestamp, Missed> {
    match times {
        Ok((start, _)) => timestamp_of(*start).ok_or_else(|| Missed::Unread("the start time is out of range".to_owned())),
        Err(error) => Err(Missed::Unread(error.to_string())),
    }
}

/// What the drain thread finds of a process the port reported joining the job, `opened` at its pid: the process,
/// while the job `holds` it; the process that took its pid, while the job does not; [`Opened::Unknown`] when the pid
/// could not be opened, or whether the job holds what holds it cannot be told; [`Opened::Gone`] when no process holds
/// it.
fn kept<H>(opened: io::Result<Option<H>>, holds: impl FnOnce(&H) -> io::Result<bool>) -> Opened<H> {
    let process = match opened {
        Ok(Some(process)) => process,
        Ok(None) => return Opened::Gone,
        Err(_) => return Opened::Unknown,
    };
    match holds(&process) {
        Ok(true) => Opened::Held(process),
        Ok(false) => Opened::Holder(process),
        Err(_) => Opened::Unknown,
    }
}

/// What the member behind `process`, open with query and synchronize access, has come to: its times as [`settled`]
/// reads them, and for one whose times carry no exit, its handle.
fn ending(process: &OwnedHandle) -> Ending {
    // SAFETY: the handle has `PROCESS_QUERY_LIMITED_INFORMATION` access and stays open for the whole call.
    match settled(unsafe { start_and_exit_of(process.raw()) }) {
        Settled::Running => signalled(process),
        Settled::Ended(exit) => Ending::Ended(exit),
        Settled::Unread(why) => Ending::Unread(why),
    }
}

/// What the handle of a member whose times carry no exit says: one that is signalled has ended, its times read once
/// more for the exit an ordinary process writes as it ends; one that is not still runs, and so does one whose wait
/// fails, as a handle opened with query access alone fails it (`PROCESS_SYNCHRONIZE` missing).
fn signalled(process: &OwnedHandle) -> Ending {
    // SAFETY: the handle stays open for the whole call, with the `PROCESS_SYNCHRONIZE` access the wait asks for unless
    // it was opened without it.
    if unsafe { WaitForSingleObject(process.raw(), 0) } != WAIT_OBJECT_0 {
        return Ending::Running;
    }
    // SAFETY: the handle has `PROCESS_QUERY_LIMITED_INFORMATION` access and stays open for the whole call.
    match settled(unsafe { start_and_exit_of(process.raw()) }) {
        // A process that ended between the two reads has written its exit time: it settles as any member does.
        Settled::Ended(exit) => Ending::Ended(exit),
        // A member that never had a thread never carries an exit: it ends at the moment its handle was read.
        Settled::Running | Settled::Unread(_) => ended_now(),
    }
}

/// The end of a member whose times carry no exit, at the moment it is read: the clock's `FILETIME` ticks, which its
/// span keeps, and the same moment as a timestamp.
fn ended_now() -> Ending {
    let ticks = file_time_now();
    match timestamp_of(ticks) {
        Some(at) => Ending::Signalled { ticks, at },
        None => Ending::Unread("the system time is outside the range a timestamp holds".to_owned()),
    }
}

/// What a process's `times`, its start and its exit as FILETIME ticks, say of its end.
fn settled(times: io::Result<(u64, u64)>) -> Settled {
    match times {
        // A process that still runs has no exit time: its FILETIME is zero.
        Ok((_, 0)) => Settled::Running,
        Ok((_, exit)) => timestamp_of(exit).map_or_else(|| Settled::Unread("the exit time is out of range".to_owned()), Settled::Ended),
        Err(error) => Settled::Unread(error.to_string()),
    }
}

/// Why a memory may lack a member: its drain thread `stopped` on a failure, or ended on a panic, `finished` while the
/// job is still in use, and the members whose times could not be read, `unread`, the first few named and the rest
/// counted; `None` when nothing is missing.
fn trouble(stopped: Option<&str>, finished: bool, unread: &Unread) -> Option<String> {
    let stop = stopped
        .map(|why| format!("its drain thread stopped: {why}"))
        .or_else(|| finished.then(|| "its drain thread ended on a panic".to_owned()));
    let more = unread.count.saturating_sub(unread.named.len());
    let rest = (more > 0).then(|| format!("{more} more member(s) could not be read"));
    let all: Vec<String> = stop.into_iter().chain(unread.named.iter().cloned()).chain(rest).collect();
    (!all.is_empty()).then(|| all.join("; "))
}

/// The process `pid`, running or exited while its process object lives, opened with `PROCESS_QUERY_LIMITED_INFORMATION`
/// and `PROCESS_SYNCHRONIZE` access, so that its end can be waited for, else with query access alone when the system
/// refuses the wait's access; `None` when no process has that pid.
fn open_any(pid: u32) -> io::Result<Option<OwnedHandle>> {
    opened(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE)
}

/// The process `pid`, opened with `access`, else with `PROCESS_QUERY_LIMITED_INFORMATION` alone when `access` asks for
/// more and the system refuses it, as a process whose descriptor allows reading but not waiting does; `None` when no
/// process has that pid.
fn opened(pid: u32, access: u32) -> io::Result<Option<OwnedHandle>> {
    // SAFETY: `OpenProcess` takes no pointers. A success is a fresh handle nothing else owns.
    match unsafe { own_handle(OpenProcess(access, 0, pid)) } {
        Ok(process) => Ok(Some(process)),
        Err(error) if access != PROCESS_QUERY_LIMITED_INFORMATION && is_denied(&error) => opened(pid, PROCESS_QUERY_LIMITED_INFORMATION),
        // `OpenProcess` reports a pid no process has as `ERROR_INVALID_PARAMETER`.
        Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER.cast_signed()) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether `error` is the system's refusal of an access the caller asked for (`ERROR_ACCESS_DENIED`).
fn is_denied(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_ACCESS_DENIED.cast_signed())
}

/// Now, as the process table gives start times.
fn now() -> io::Result<Timestamp> {
    i64::try_from(file_time_now())
        .ok()
        .and_then(filetime_to_timestamp)
        .ok_or_else(|| io::Error::other("the system time is outside the range a timestamp holds"))
}

/// A copy of `handle`, with the same access, that this process alone owns.
fn duplicate(handle: &OwnedHandle) -> io::Result<OwnedHandle> {
    copy_of(handle, 0, DUPLICATE_SAME_ACCESS)
}

/// A copy of the process handle `process`, with `PROCESS_QUERY_LIMITED_INFORMATION` and `PROCESS_SYNCHRONIZE` access
/// alone, that this process alone owns: a member's kept handle, which can be waited on for its end as well as read. A
/// handle whose own access refuses the wait is copied with query access alone, as [`open_any`] opens it.
fn duplicate_query(process: &OwnedHandle) -> io::Result<OwnedHandle> {
    copy_of(process, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0).or_else(|error| {
        if is_denied(&error) {
            copy_of(process, PROCESS_QUERY_LIMITED_INFORMATION, 0)
        } else {
            Err(error)
        }
    })
}

/// A copy of `handle` with the `access` and the `options` `DuplicateHandle` takes, that this process alone owns.
fn copy_of(handle: &OwnedHandle, access: u32, options: u32) -> io::Result<OwnedHandle> {
    let mut copy: HANDLE = std::ptr::null_mut();
    // SAFETY: both process handles are this process's pseudo-handle, which is always open; `handle` stays open for the
    // whole call, and `copy` is writable. The copy is not inheritable.
    let copied = unsafe { DuplicateHandle(GetCurrentProcess(), handle.raw(), GetCurrentProcess(), &raw mut copy, access, 0, options) };
    if copied == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a success is a fresh handle nothing else owns.
    unsafe { own_handle(copy) }
}

/// Associates the completion port `port` with the job behind `job`, which posts every message of the job to it from
/// now on; a null `port` ends the job's association. The system's error when it cannot be set.
fn associate(job: &OwnedHandle, port: HANDLE) -> io::Result<()> {
    let association = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
        CompletionKey: std::ptr::null_mut(),
        CompletionPort: port,
    };
    // SAFETY: the job's handle is open for the whole call, with the `JOB_OBJECT_SET_ATTRIBUTES` access a new job's handle
    // has, and `port` is the caller's open port or null; `association` is a whole structure of the size passed, read
    // only.
    let set = unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectAssociateCompletionPortInformation,
            (&raw const association).cast(),
            struct_size::<JOBOBJECT_ASSOCIATE_COMPLETION_PORT>(),
        )
    };
    if set == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The ids of every process in the job behind `job` now, those in the jobs nested inside it included. A handle
/// without `JOB_OBJECT_QUERY` access gets the system's error.
pub(crate) fn process_ids(job: &OwnedHandle) -> io::Result<Vec<u32>> {
    listed_ids(|buffer, length| {
        // SAFETY: the handle is open for the whole call, and one without the `JOB_OBJECT_QUERY` access the call asks
        // for only makes it fail; `buffer` is writable for `length` bytes and aligned as the list is, relying on
        // `listed_ids` to pass the buffer's own byte length, and no returned length is asked for.
        let read = unsafe {
            QueryInformationJobObject(
                job.raw(),
                JobObjectBasicProcessIdList,
                buffer.as_mut_ptr().cast(),
                length,
                std::ptr::null_mut(),
            )
        } != 0;
        if read {
            Ok(())
        } else {
            // SAFETY: `GetLastError` takes no pointers; it is read before anything else can set it.
            Err(unsafe { GetLastError() })
        }
    })
}

/// The ids of a job's processes, read through `query`, which fills `buffer` — a whole
/// `JOBOBJECT_BASIC_PROCESS_ID_LIST` and its ids — `length` bytes long, and returns the system's error code when the
/// read fails.
///
/// A read that succeeds with room to spare is complete whatever its assigned count says: a process counted while it
/// exits is not listed, so a list shorter than its assigned count has not outgrown its buffer. Only a read that fails
/// with `ERROR_MORE_DATA`, or one that fills the buffer exactly while listing fewer ids than assigned, asks to be read
/// again into a buffer the assigned count and a margin fit; a job still outgrowing its buffer after
/// `PROCESS_ID_READS` reads is an error rather than a further growth.
fn listed_ids(mut query: impl FnMut(&mut [usize], u32) -> Result<(), u32>) -> io::Result<Vec<u32>> {
    let first = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
    let mut capacity = 64;
    let mut assigned = 0;
    for _ in 0..PROCESS_ID_READS {
        let mut buffer = vec![0_usize; first + capacity];
        let length = u32::try_from(size_of_val(buffer.as_slice())).map_err(io::Error::other)?;
        let read = match query(&mut buffer, length) {
            Ok(()) => true,
            Err(error) if error == ERROR_MORE_DATA => false,
            Err(error) => return Err(io::Error::from_raw_os_error(error.cast_signed())),
        };
        // SAFETY: `buffer` is aligned as the list is and longer than it, and the call wrote its two counts.
        let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        assigned = list.NumberOfAssignedProcesses as usize;
        let listed = list.NumberOfProcessIdsInList as usize;
        if read && (listed >= assigned || listed < capacity) {
            let ids = buffer
                .get(first..first + listed)
                .ok_or_else(|| io::Error::other("the job listed more process ids than its buffer holds"))?;
            return ids.iter().map(|&id| u32::try_from(id).map_err(io::Error::other)).collect();
        }
        capacity = (assigned + 16).max(capacity + 16);
    }
    Err(io::Error::other(format!(
        "the job's process list kept growing past {assigned} entries over {PROCESS_ID_READS} reads"
    )))
}

/// The accounting of the job behind `job`: the user and the kernel time of every process ever in it, and the processes
/// it holds now. A handle without `JOB_OBJECT_QUERY` access gets the system's error.
pub(crate) fn accounting(job: &OwnedHandle) -> io::Result<Accounting> {
    let mut information = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    let length = u32::try_from(size_of_val(&information)).map_err(io::Error::other)?;
    // SAFETY: the handle is open for the whole call, and one without the `JOB_OBJECT_QUERY` access the call asks for
    // only makes it fail; `information` is writable for `length` bytes, and no returned length is asked for.
    let read = unsafe {
        QueryInformationJobObject(
            job.raw(),
            JobObjectBasicAccountingInformation,
            (&raw mut information).cast(),
            length,
            std::ptr::null_mut(),
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    let user = u64::try_from(information.TotalUserTime).map_err(io::Error::other)?;
    let system = u64::try_from(information.TotalKernelTime).map_err(io::Error::other)?;
    Ok(Accounting {
        user,
        system,
        active_processes: information.ActiveProcesses,
        total_processes: information.TotalProcesses,
    })
}

/// The bytes every process ever in the job behind `job` has written: its I/O accounting's write transfer count. A
/// handle without `JOB_OBJECT_QUERY` access gets the system's error.
pub(crate) fn written_bytes(job: &OwnedHandle) -> io::Result<u64> {
    let mut information = JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION::default();
    let length = u32::try_from(size_of_val(&information)).map_err(io::Error::other)?;
    // SAFETY: the handle is open for the whole call, and one without the `JOB_OBJECT_QUERY` access the call asks for
    // only makes it fail; `information` is writable for `length` bytes, and no returned length is asked for.
    let read = unsafe {
        QueryInformationJobObject(
            job.raw(),
            JobObjectBasicAndIoAccountingInformation,
            (&raw mut information).cast(),
            length,
            std::ptr::null_mut(),
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(information.IoInfo.WriteTransferCount)
}

/// The most memory the processes of the job behind `job` had committed at once, in bytes: its extended limit
/// information's `PeakJobMemoryUsed`, which the system keeps with no limit set. A handle without `JOB_OBJECT_QUERY`
/// access gets the system's error.
pub(crate) fn peak_commit(job: &OwnedHandle) -> io::Result<u64> {
    let mut information = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let length = u32::try_from(size_of_val(&information)).map_err(io::Error::other)?;
    // SAFETY: the handle is open for the whole call, and one without the `JOB_OBJECT_QUERY` access the call asks for
    // only makes it fail; `information` is writable for `length` bytes, and no returned length is asked for.
    let read = unsafe {
        QueryInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            (&raw mut information).cast(),
            length,
            std::ptr::null_mut(),
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    u64::try_from(information.PeakJobMemoryUsed).map_err(io::Error::other)
}

/// Whether the process behind `process` is in the job behind `job`, or in a job nested inside it (`IsProcessInJob`). A
/// process handle without `PROCESS_QUERY_LIMITED_INFORMATION` access, or a job handle without `JOB_OBJECT_QUERY`
/// access, gets the system's error.
pub(crate) fn holds(job: &OwnedHandle, process: &OwnedHandle) -> io::Result<bool> {
    let mut inside = 0;
    // SAFETY: both handles are open for the whole call, and one without the access the call asks for only makes it
    // fail; `inside` is writable.
    if unsafe { IsProcessInJob(process.raw(), job.raw(), &raw mut inside) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(inside != 0)
}

/// Ends every process in the job behind `job`, and in the jobs nested inside it, with `exit_code`. A handle without
/// `JOB_OBJECT_TERMINATE` access gets the system's error.
pub(crate) fn terminate(job: &OwnedHandle, exit_code: u32) -> io::Result<()> {
    // SAFETY: the handle is open for the whole call, and one without the `JOB_OBJECT_TERMINATE` access the call asks
    // for only makes it fail.
    let terminated = unsafe { TerminateJobObject(job.raw(), exit_code) };
    if terminated == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot start its member must fail loudly")]
mod tests;
