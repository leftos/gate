//! SHA-256 of a file on this PC; the stream hash itself is [`gate_inputs::hash`]'s, re-exported here.

use std::fs::File;
use std::io;
use std::path::Path;

pub(crate) use gate_inputs::hash::{Hashing, sha256_of};

use crate::outputs::short_memory::{Patient, patient};
use crate::outputs::walk::in_context;

/// The SHA-256 of the file at `path`; else why it cannot be read, its path named. In a box that waits, the open and
/// each read are tried again while Windows is short of memory.
pub(crate) fn file_sha256(path: &Path) -> io::Result<String> {
    let file = patient(|| File::open(path)).map_err(|error| in_context(path, &error))?;
    sha256_of(Patient::new(file))
        .map(|(sha256, _)| sha256)
        .map_err(|error| in_context(path, &error))
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test whose reader fails must fail loudly")]
mod tests {
    use super::file_sha256;
    use crate::outputs::short_memory::with_faults;

    #[test]
    fn the_open_and_each_read_of_a_hash_are_tried_again_when_memory_is_short() {
        let file = crate::test_support::temp_dir().join(format!("gate-hash-{}-short", std::process::id()));
        std::fs::write(&file, "abc").expect("the file can be written");
        let (sha256, faults) = with_faults(|| file_sha256(&file));
        assert_eq!(
            sha256.expect("a shortage that passes does not fail the hash"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(faults, 3, "the open, the read of the bytes and the read of the end");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_named() {
        let missing = crate::test_support::temp_dir().join(format!("gate-hash-{}-absent", std::process::id()));
        let error = file_sha256(&missing).expect_err("a missing file does not hash");
        assert!(error.to_string().starts_with(&missing.display().to_string()), "{error}");
    }
}
