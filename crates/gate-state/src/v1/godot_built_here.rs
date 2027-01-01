//! The record of the Godot projects of a worktree whose last known Debug build ran on the PC
//! ([`godot_built_here_path`]).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{FormatError, parse_strict, remote_dir, versioned_text};
use crate::counts::write_replacing;

/// The Godot built-here record of the work folder `key`, `<root>\remote\<key>.godot-built-here`: the JSON object
/// `{"v":1,"projects":{"<project key>":"<nonce>"}}` ([`GodotBuiltHere`]). A passing Debug build here of a Godot project
/// marks it, and a passing routed Debug build of the project removes the mark it saw before it was sent, so a play of a
/// marked project runs here. The file goes with its last mark.
#[must_use]
pub fn godot_built_here_path(root: &Path, key: &str) -> PathBuf {
    remote_dir(root).join(format!("{key}.godot-built-here"))
}

/// What a Godot built-here record holds after its `v`: each marked project, by its key, with the nonce of its mark, new
/// at each build here, so a routed build removes no mark made while it ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GodotBuiltHere {
    pub projects: BTreeMap<String, String>,
}

/// The Godot built-here record at `path` ([`godot_built_here_path`]), read strictly as every file of this module is; one
/// with no marks when there is no file.
///
/// # Errors
///
/// A file that cannot be read, or that is not of the record's format.
pub fn read_godot_built_here(path: &Path) -> Result<GodotBuiltHere, FormatError> {
    let bytes = match fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(GodotBuiltHere::default()),
        read => read?,
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| FormatError::Syntax("not UTF-8".to_owned()))?;
    parse_strict(text)
}

/// Writes `record` at `path` ([`godot_built_here_path`]) whole or not at all, the move over the record tried
/// again while another program holds it, since a lost mark lets the next play load an older build. A read and rewrite of
/// the record is made under the worktree's records lock.
///
/// # Errors
///
/// A folder, temp file or move that fails.
pub fn write_godot_built_here(path: &Path, record: &GodotBuiltHere) -> io::Result<()> {
    write_replacing(path, &versioned_text(record)?)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{GodotBuiltHere, godot_built_here_path, read_godot_built_here, write_godot_built_here};

    /// The path of a record under a new state root of the test `name`, its folder made and no file there yet.
    fn record_path(name: &str) -> PathBuf {
        let root = crate::test_support::temp_dir().join(format!("godot-built-here-{}-{name}", std::process::id()));
        // A folder left by an earlier run of the test may not be there.
        let _ = fs::remove_dir_all(&root);
        let path = godot_built_here_path(&root, "app-1a2b3c4d");
        fs::create_dir_all(path.parent().expect("a record has a folder")).expect("the folder can be made");
        path
    }

    #[test]
    fn a_written_record_reads_back_as_it_was() {
        let path = record_path("round-trip");
        let record = GodotBuiltHere {
            projects: [("src/game.client".to_owned(), "0123abcd".to_owned())].into(),
        };
        write_godot_built_here(&path, &record).expect("the record can be written");

        let text = fs::read_to_string(&path).expect("the record can be read");
        assert_eq!(text, r#"{"v":1,"projects":{"src/game.client":"0123abcd"}}"#);
        assert_eq!(read_godot_built_here(&path).expect("the record reads"), record);
        assert!(path.ends_with(r"remote\app-1a2b3c4d.godot-built-here"), "{}", path.display());
    }

    #[test]
    fn an_absent_record_holds_no_mark() {
        let read = read_godot_built_here(&record_path("absent")).expect("no file is no error");
        assert_eq!(read, GodotBuiltHere::default());
    }

    #[test]
    fn a_record_of_another_version_or_shape_is_an_error() {
        let path = record_path("bad");
        for text in [
            r#"{"v":2,"projects":{}}"#,
            r#"{"projects":{}}"#,
            r#"{"v":1}"#,
            r#"{"v":1,"projects":{"a":1}}"#,
            r#"{"v":1,"proj"#,
            "",
        ] {
            fs::write(&path, text).expect("the record can be written");
            assert!(read_godot_built_here(&path).is_err(), "{text}");
        }
        fs::write(&path, b"\xFF").expect("the record can be written");
        assert!(read_godot_built_here(&path).is_err(), "text that is not UTF-8");
    }
}
