//! `gate box volume`: whether the volume of the builder's work root answers a write.
//!
//! A worker thread writes one small file in the root, and the verb's own thread waits for it with a bound. Only a write
//! that does not return is a stuck volume: an error is an answer. While a write is stuck the box holds a named event
//! ([`stuck_event_name`]) and stays until the write returns, so the event exists only while a real write is pending,
//! and the kernel drops it with the box.
//!
//! The verb's own thread never touches the work volume, not even to look at the root: whatever must answer while the
//! volume is stuck cannot wait on it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use gate_args::BoxSeams;
use gate_state::{normalize_root, root_hash};
use gate_win32::NamedEvent;
use gate_wire::{Payload, VOLUME_ANSWERS, VOLUME_STUCK, escaped};

use crate::answer::{FAILED_STATUS, USAGE_STATUS};
use crate::boxside::run::REFUSED_STATUS;
use crate::boxside::stamping;
use crate::console::Console;

/// How long the write may take before the volume is said to be stuck.
const WINDOW: Duration = Duration::from_secs(20);
/// What the name of a check's file starts with; the pid of its box follows.
const FILE_PREFIX: &str = "volume-check-";
/// How often a parked write looks for its path.
const PARK_STEP: Duration = Duration::from_millis(20);
/// How long a write stays parked at most, so a box whose test died ends.
const PARK_LIMIT: Duration = Duration::from_secs(600);

/// The name of the event that exists while a write to the volume of the work root `root` is stuck. It comes from the
/// root's text alone, in any case and with either slash, since resolving the root would need the volume. `Local\` is
/// one namespace for every ssh logon of the builder, as it is for a run's job and stop event.
pub(super) fn stuck_event_name(root: &str) -> String {
    format!(r"Local\gate-volume-stuck-{}", root_hash(&normalize_root(root)))
}

/// Answers `gate box volume` for the request's `Root`. The status: 0 once the write returned, late or not, with or
/// without an error; [`REFUSED_STATUS`] at once, no write started, while another check's write is stuck; the usage
/// status for a request without a root; the failure status, with no line about the volume, when the check itself could
/// not run.
pub(super) fn volume(payload: &Payload, seams: &BoxSeams, console: &mut Console) -> u32 {
    let root = match payload.path("Root") {
        Ok(root) => root,
        Err(line) => {
            stamping::err(console, &line);
            return u32::from(USAGE_STATUS);
        }
    };
    let event = stuck_event_name(root);
    match NamedEvent::open_existing(&event).map(|found| found.is_some()) {
        Ok(true) => {
            stamping::out(console, VOLUME_STUCK);
            return REFUSED_STATUS;
        }
        Ok(false) => {}
        // No evidence of a stuck write, so this check's own write judges the volume.
        Err(error) => stamping::err(console, &format!("gate: remote cannot look for the event {event}: {error}")),
    }
    match started(PathBuf::from(root), seams.volume_park.clone()) {
        Ok(answer) => judged(&answer, seams.volume_window_ms.map_or(WINDOW, Duration::from_millis), &event, console),
        Err(error) => failed(&format!("cannot start its thread: {error}"), console),
    }
}

/// Says how the write whose end comes on `answer` went. One that has not returned within `window` raises the event
/// `event` before it is said stuck, so whoever reads the line finds the event, and is then waited for without a bound:
/// this process holding the event is what keeps it.
fn judged(answer: &Receiver<io::Result<()>>, window: Duration, event: &str, console: &mut Console) -> u32 {
    match answer.recv_timeout(window) {
        Ok(Ok(())) => stamping::out(console, VOLUME_ANSWERS),
        Ok(Err(error)) => stamping::out(console, &format!("{VOLUME_ANSWERS} ({})", escaped(&error.to_string()))),
        Err(RecvTimeoutError::Disconnected) => return failed("its thread ended without an answer", console),
        Err(RecvTimeoutError::Timeout) => {
            // Opened when another check raised it since the look, so it stands until the last stuck write returns.
            let raised = NamedEvent::create(event);
            if let Err(error) = &raised {
                stamping::err(console, &format!("gate: remote cannot create the event {event}: {error}"));
            }
            stamping::out(console, VOLUME_STUCK);
            // However the write ended, it is no longer stuck.
            drop(answer.recv());
            drop(raised);
        }
    }
    0
}

/// Says why the check itself could not run; the failure status.
fn failed(why: &str, console: &mut Console) -> u32 {
    stamping::err(console, &format!("gate: remote volume check failed: {why}"));
    u32::from(FAILED_STATUS)
}

/// Starts the thread that writes the check's file in `root`, once `park` exists when it is given; its answer comes on
/// the receiver. The thread is never joined: a stuck one would hold whoever joins it.
fn started(root: PathBuf, park: Option<PathBuf>) -> io::Result<Receiver<io::Result<()>>> {
    let (sender, answer) = mpsc::channel();
    thread::Builder::new().name("box volume check".to_owned()).spawn(move || {
        if let Some(park) = park {
            parked(&park);
        }
        // The receiver is gone only when the box is ending.
        drop(sender.send(checked(&root)));
    })?;
    Ok(answer)
}

/// Waits until `park` exists, at most [`PARK_LIMIT`], making `<park>.parked` first.
fn parked(park: &Path) {
    let mut mark = park.as_os_str().to_owned();
    mark.push(".parked");
    // A mark that cannot be made fails the case that looks for it.
    drop(File::create(mark));
    let started = Instant::now();
    while !park.exists() && started.elapsed() < PARK_LIMIT {
        thread::sleep(PARK_STEP);
    }
}

/// Writes this process's own check file in `root` through to the disk and removes it; the first error. It touches
/// nothing else there, so only this write decides the verdict: a file a dead check left stays.
fn checked(root: &Path) -> io::Result<()> {
    let path = root.join(format!("{FILE_PREFIX}{}", std::process::id()));
    let written = written(&path);
    // After a failed write too, which may have made the file.
    let removed = fs::remove_file(&path);
    written.and(removed)
}

/// Makes the file `path` and writes a few bytes through to the disk. The file is always a new one, so a link planted at
/// its name is never followed; a leftover of an earlier process with this pid is removed first.
fn written(path: &Path) -> io::Result<()> {
    let create = || OpenOptions::new().write(true).create_new(true).open(path);
    let mut file = match create() {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            fs::remove_file(path)?;
            create()?
        }
        created => created?,
    };
    file.write_all(b"gate volume check\n")?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::stuck_event_name;

    #[test]
    fn two_spellings_of_one_root_name_one_event() {
        let name = stuck_event_name(r"D:\gate-remote");

        assert!(name.starts_with(r"Local\gate-volume-stuck-"), "{name}");
        for spelling in ["d:/Gate-Remote", r"D:\gate-remote\", r"\\?\D:\GATE-REMOTE"] {
            assert_eq!(stuck_event_name(spelling), name, "{spelling}");
        }
    }

    #[test]
    fn two_roots_name_two_events() {
        assert_ne!(stuck_event_name(r"D:\gate-remote"), stuck_event_name(r"E:\gate-remote"));
        assert_ne!(stuck_event_name(r"D:\gate-remote"), stuck_event_name(r"D:\gate-remote2"));
    }
}
