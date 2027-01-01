//! The record of a worktree's outputs on the PC ([`super::outputs_from_path`]): which builder's run last brought them back
//! whole and into which work folder, and the installs of them that did not finish.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{parse_strict, versioned_text};
use crate::counts::write_replacing;

/// The most of the record that is read, 64 KiB: a longer file is unreadable.
pub const OUTPUTS_FROM_LIMIT: u64 = 64 * 1024;

/// `FILE_FLAG_OPEN_REPARSE_POINT`: a link or junction is opened as itself. Kept here, as gate-state has no windows-sys
/// feature that names it.
#[cfg(windows)]
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// What the record holds, as the JSON object
/// `{"v":1,"id":…,"whole":{"builder":…,"folder":…,"list":…},"mixed":[{"id":…,"host":…,"build":…,…}]}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputsFrom {
    /// 32 hex digits that name the state of the outputs: a claim of the whole set keeps them, anything else that changes
    /// the outputs writes new ones.
    pub id: String,
    /// Whose outputs the PC holds whole; left out when no run's are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whole: Option<Whole>,
    /// The installs that did not finish; left out when there is none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mixed: Vec<Unfinished>,
}

/// The run whose outputs the PC holds whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Whole {
    /// The builder's alias, `host`'s or an entry's as the routing file names it.
    pub builder: String,
    /// The key of the work folder the run ran in: the worktree's own or a later one.
    pub folder: String,
    /// The digest of the output list of the worktree's own `.gate/routing.toml` that its outputs came back under, lower-case
    /// hex; left out when the list was the PC's, and by a gate that knows no such list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<String>,
}

/// An install of outputs that moved bins and did not finish, or may not have.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unfinished {
    /// The record's id as the install wrote it before its first move.
    pub id: String,
    /// The alias of the builder whose outputs it was installing.
    pub host: String,
    /// What its run built: `tree`, `project <key>`, `elsewhere <hash>` or `command <hash>`.
    pub build: String,
    /// The configuration, framework and runtime the run's words set, each left out when they set none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

/// What a read of the record found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputsFromRead {
    /// No record, or an empty one.
    Missing,
    /// A bare builder's alias, as a gate that knows no record of this format writes: it says nothing of the work folder
    /// or of an unfinished install.
    Alias(String),
    /// A record of this format.
    Record(OutputsFrom),
    /// Something else: a file that cannot be opened or read, one over [`OUTPUTS_FROM_LIMIT`], text that is not UTF-8, and
    /// JSON of another version or shape.
    Unreadable,
}

/// The record at `path` ([`super::outputs_from_path`]), a link or junction at its name read as itself.
#[must_use]
pub fn outputs_from_read(path: &Path) -> OutputsFromRead {
    let bytes = match record_bytes(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return OutputsFromRead::Missing,
        Err(_) => return OutputsFromRead::Unreadable,
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return OutputsFromRead::Unreadable;
    };
    match text.trim() {
        "" => OutputsFromRead::Missing,
        text if text.starts_with('{') => parse_strict(text).map_or(OutputsFromRead::Unreadable, OutputsFromRead::Record),
        alias => OutputsFromRead::Alias(alias.to_owned()),
    }
}

/// The bytes of the file at `path`, opened as itself; an error for one over [`OUTPUTS_FROM_LIMIT`].
fn record_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let bytes = outputs_from_bytes(path)?;
    if u64::try_from(bytes.len()).map_or(true, |read| read > OUTPUTS_FROM_LIMIT) {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// The bytes of the record at `path` ([`super::outputs_from_path`]) whatever they say, a link or junction at its name opened
/// as itself: at most one past [`OUTPUTS_FROM_LIMIT`], which tells a longer file.
///
/// # Errors
///
/// A file that is missing, or cannot be opened or read.
pub fn outputs_from_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, OPEN_REPARSE_POINT);
    let mut bytes = Vec::new();
    options.open(path)?.take(OUTPUTS_FROM_LIMIT + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Writes `record` at `path` ([`super::outputs_from_path`]) whole or not at all, as [`super::write_nothing_back`] writes,
/// its move over the record tried again while a reader holds it, as a build here whose write failed would leave a whole
/// set named that it built over: the temp file beside it is made new, a link or junction standing at its name opened as
/// itself rather than followed, then moved over any record there. A read and rewrite of the record is made under the
/// worktree's records lock.
///
/// # Errors
///
/// A folder, temp file or move that fails.
pub fn write_outputs_from(path: &Path, record: &OutputsFrom) -> io::Result<()> {
    write_replacing(path, &versioned_text(record)?)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{OUTPUTS_FROM_LIMIT, OutputsFrom, OutputsFromRead, Unfinished, Whole, outputs_from_read, write_outputs_from};

    const ID: &str = "0123456789abcdef0123456789abcdef";

    /// The path of a record in a new folder of the test `name`, no file there yet.
    fn record_path(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("outputs-from-{}-{name}", std::process::id()));
        // A folder left by an earlier run of the test may not be there.
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the folder can be made");
        folder.join("app-1a2b3c4d.outputs-from")
    }

    /// A record of a whole set with nothing unfinished.
    fn whole() -> OutputsFrom {
        OutputsFrom {
            id: ID.to_owned(),
            whole: Some(Whole {
                builder: "mac-1".to_owned(),
                folder: "app-1a2b3c4d-2".to_owned(),
                list: None,
            }),
            mixed: Vec::new(),
        }
    }

    /// [`whole`] under a list of the worktree's own file.
    fn whole_under_a_list() -> OutputsFrom {
        let mut record = whole();
        record.whole.as_mut().expect("the set is whole").list = Some("ab12".to_owned());
        record
    }

    #[test]
    fn each_text_reads_as_what_it_is() {
        let path = record_path("texts");
        let whole_text = format!(r#"{{"v":1,"id":"{ID}","whole":{{"builder":"mac-1","folder":"app-1a2b3c4d-2"}}}}"#);
        let alias = || OutputsFromRead::Alias("mac-1".to_owned());
        let limit = usize::try_from(OUTPUTS_FROM_LIMIT).expect("the limit fits");
        for (what, text, expected) in [
            ("an alias", "mac-1".to_owned(), alias()),
            ("an alias with white space about it", " mac-1\r\n".to_owned(), alias()),
            ("an empty file", String::new(), OutputsFromRead::Missing),
            ("white space alone", " \n".to_owned(), OutputsFromRead::Missing),
            ("a record", whole_text.clone(), OutputsFromRead::Record(whole())),
            (
                "a record at the limit",
                format!("{whole_text}{}", " ".repeat(limit - whole_text.len())),
                OutputsFromRead::Record(whole()),
            ),
            (
                "a record over the limit",
                format!("{whole_text}{}", " ".repeat(limit + 1 - whole_text.len())),
                OutputsFromRead::Unreadable,
            ),
            ("cut JSON", r#"{"v":1,"id":"#.to_owned(), OutputsFromRead::Unreadable),
            ("a later version", format!(r#"{{"v":2,"id":"{ID}"}}"#), OutputsFromRead::Unreadable),
            ("no version", format!(r#"{{"id":"{ID}"}}"#), OutputsFromRead::Unreadable),
            ("no id", r#"{"v":1}"#.to_owned(), OutputsFromRead::Unreadable),
        ] {
            fs::write(&path, text).expect("the record can be written");
            assert_eq!(outputs_from_read(&path), expected, "{what}");
        }
        fs::write(&path, b"mac-\xFF").expect("the record can be written");
        assert_eq!(outputs_from_read(&path), OutputsFromRead::Unreadable, "text that is not UTF-8");
    }

    #[test]
    fn a_missing_record_is_missing_and_a_folder_at_its_name_is_unreadable() {
        let path = record_path("places");
        assert_eq!(outputs_from_read(&path), OutputsFromRead::Missing, "no file");
        fs::create_dir(&path).expect("the folder can be made");
        assert_eq!(outputs_from_read(&path), OutputsFromRead::Unreadable, "a folder");
        assert!(write_outputs_from(&path, &whole()).is_err(), "no record can be written over a folder");
    }

    #[test]
    fn a_written_record_reads_back_as_it_was_with_its_empty_parts_left_out() {
        let path = record_path("round-trip");
        let unfinished = OutputsFrom {
            whole: None,
            mixed: vec![Unfinished {
                id: ID.to_owned(),
                host: "builder".to_owned(),
                build: "project src/app".to_owned(),
                configuration: Some("Release".to_owned()),
                framework: None,
                runtime: None,
            }],
            ..whole()
        };
        for (record, text) in [
            (
                whole(),
                format!(r#"{{"v":1,"id":"{ID}","whole":{{"builder":"mac-1","folder":"app-1a2b3c4d-2"}}}}"#),
            ),
            (
                whole_under_a_list(),
                format!(r#"{{"v":1,"id":"{ID}","whole":{{"builder":"mac-1","folder":"app-1a2b3c4d-2","list":"ab12"}}}}"#),
            ),
            (
                unfinished,
                format!(r#"{{"v":1,"id":"{ID}","mixed":[{{"id":"{ID}","host":"builder","build":"project src/app","configuration":"Release"}}]}}"#),
            ),
        ] {
            write_outputs_from(&path, &record).expect("the record can be written");
            assert_eq!(fs::read_to_string(&path).expect("the record is there"), text);
            assert_eq!(outputs_from_read(&path), OutputsFromRead::Record(record));
        }
    }
}
