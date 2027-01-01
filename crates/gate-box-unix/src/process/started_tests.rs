//! What a run says about the command it started: never while the command is still unwatched.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use super::tests::{recorded_watch, sh};
use super::{Forward, GroupRecord, Watch, run_watched};
use crate::console::{Forwarding, LineSink, Output, Stamp, Stream};
use crate::files::held_for_test;

/// A sink that notes, as each "keeps no leader start" line arrives, whether the command's last file is there yet.
struct EndNotingSink {
    done: PathBuf,
    ended: Arc<Mutex<Vec<bool>>>,
}

impl LineSink for EndNotingSink {
    fn write_line(&self, _stream: Stream, line: &str) -> io::Result<()> {
        if line.contains("keeps no leader start") {
            self.ended.lock().unwrap_or_else(PoisonError::into_inner).push(self.done.exists());
        }
        Ok(())
    }
}

fn c_path(path: &Path) -> CString {
    CString::new(path.as_os_str().as_bytes()).expect("the path holds no NUL")
}

#[test]
fn a_record_that_cannot_take_its_leader_s_start_is_said_after_the_command_ended() {
    let folder = std::env::temp_dir().join(format!("gate-box-unix-unstamped-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("the case folder is made");
    let lock_path = folder.join("k.lock");
    let lock = held_for_test(&lock_path);
    let record = GroupRecord::new(folder.join("k.pgid"), "gate-remote-k-0123456789ab", &lock);
    let ended = Arc::new(Mutex::new(Vec::new()));
    let output: Arc<dyn Forwarding> = Arc::new(Output::new(EndNotingSink {
        done: folder.join("done"),
        ended: Arc::clone(&ended),
    }));
    let mut command = sh("sleep 0.5; : > done");
    command.current_dir(&folder);
    let (from, to) = (c_path(&lock_path), c_path(&folder.join("k.lock.moved")));
    // SAFETY: the closure runs in the child between fork and exec and calls only `rename` on names made before the
    // fork; it allocates nothing and takes no lock.
    unsafe {
        command.pre_exec(move || {
            if libc::rename(from.as_ptr(), to.as_ptr()) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
    }
    let watch = Watch {
        output: Some(output),
        forward: Forward::Err(Stamp::Bare),
        ..recorded_watch(&record)
    };
    let ran = run_watched(command, &watch);
    // Best effort: a folder left behind is in the temp folder and named for this process.
    let _ = std::fs::remove_dir_all(&folder);
    // The run itself ends in an error: its record cannot be removed once the lock is lost.
    let noted = ended.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(noted, [true], "the line came once, after the command ended: {ran:?}");
}
