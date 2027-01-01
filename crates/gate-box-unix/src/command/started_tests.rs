//! What a command's run says about the command it started: never while the command is still unwatched.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use super::tests::Case;
use crate::console::{LineSink, Output, Stream};

/// A sink that notes, as each "could not write" line of the ran record arrives, whether the command's last file is
/// there yet.
struct EndNotingSink {
    done: PathBuf,
    ended: Mutex<Vec<bool>>,
}

impl LineSink for EndNotingSink {
    fn write_line(&self, _stream: Stream, line: &str) -> io::Result<()> {
        if line.contains("could not write") && line.contains(".ran") {
            self.ended.lock().unwrap_or_else(PoisonError::into_inner).push(self.done.exists());
        }
        Ok(())
    }
}

#[test]
fn a_ran_record_that_cannot_be_written_is_said_after_the_command_ended() {
    let case = Case::new("ran-unwritten");
    fs::create_dir(format!("{}.ran", case.work)).expect("a folder takes the ran record's name");
    let output = Arc::new(Output::new(EndNotingSink {
        done: case.place.join("done"),
        ended: Mutex::default(),
    }));
    assert_eq!(case.run(&["/bin/sh", "-c", "sleep 0.5; : > done"], &[], None, &output), 0);
    let noted = output.sink().ended.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(noted, [true], "the line came once, after the command ended");
}
