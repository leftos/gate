//! The installed record of a worktree: for each output file an install put in place here, the stamp it has here and the
//! last write it had on the builder it came from. An install stamps a file its run wrote with the run's own snapshot
//! time, so the file here does not say how old its content is; this record does, for as long as the file still has the
//! stamp it was recorded at. It also holds when it was first created: a file it lacks that was last written by then may
//! be one an install put here before there was a record, so its last write does not say how old it is either. One that
//! cannot be read counts as none, and one that cannot be written leaves none.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;

use gate_wire::ordinal_upper;
use serde_json::{Map, Value, json};

use crate::outputs::archive::below;
use crate::outputs::cache::{read_line, temp_of, write_then_rename};
use crate::outputs::walk::Stamp;

/// The version of the record's format, its `v`.
const VERSION: u64 = 1;

/// A file an install put in place: its stamp here once placed, and the box's own last write of it, as a Windows file
/// time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InstalledFile {
    pub(crate) stamp: Stamp,
    pub(crate) builder: u64,
}

/// The files the installs of a worktree put in place, whichever builder each came from, by path found without regard to
/// case. Saved as one line of JSON:
/// `{"v":1,"since":<file time>,"files":{"<path>":{"size":<bytes>,"modified":<file time>,"builder":<file time>}}}`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InstalledRecord {
    /// This PC's clock as the moves of the install that first created the record began, as a Windows file time; every
    /// later save keeps it.
    since: u64,
    /// Each file by its path's simple uppercase: its path as given, and what the install put there.
    files: BTreeMap<String, (String, InstalledFile)>,
}

impl InstalledRecord {
    /// A record of no file, first created at the file time `since`.
    pub(crate) fn new(since: u64) -> InstalledRecord {
        InstalledRecord {
            since,
            files: BTreeMap::new(),
        }
    }

    /// When the record was first created, as a Windows file time.
    pub(crate) fn since(&self) -> u64 {
        self.since
    }

    /// The record saved at `path`. `None` when there is none, and when the file cannot be read, is longer than an outputs
    /// manifest may be or is not a record.
    pub(crate) fn load(path: &Path) -> Option<InstalledRecord> {
        // A record that cannot be read says nothing of any file, as one that is not there: the install goes on without.
        let line = read_line(File::open(path).ok()?)?;
        InstalledRecord::parse(&line)
    }

    /// The record `line` holds; `None` when it is not one, any entry of it among them, or its `since` is missing or 0,
    /// which is what a clock that cannot be told reads as.
    fn parse(line: &str) -> Option<InstalledRecord> {
        let value: Value = serde_json::from_str(line).ok()?;
        if value.get("v")?.as_u64()? != VERSION {
            return None;
        }
        let since = value.get("since")?.as_u64().filter(|since| *since > 0)?;
        let mut record = InstalledRecord::new(since);
        for (path, file) in value.get("files")?.as_object()? {
            let number = |key: &str| file.get(key).and_then(Value::as_u64);
            let stamp = Stamp {
                size: number("size")?,
                modified: number("modified")?,
            };
            let builder = number("builder")?;
            record.insert(path.clone(), InstalledFile { stamp, builder });
        }
        Some(record)
    }

    /// The record as it is saved: one line of JSON, and a newline.
    fn line(&self) -> String {
        let files: Map<String, Value> = self
            .files
            .values()
            .map(|(path, file)| {
                let entry = json!({ "size": file.stamp.size, "modified": file.stamp.modified, "builder": file.builder });
                (path.clone(), entry)
            })
            .collect();
        format!("{}\n", json!({ "v": VERSION, "since": self.since, "files": files }))
    }

    /// What an install put at `path`, found without regard to case. It is the file there now only while that file has the
    /// entry's stamp, which is the caller's to compare.
    pub(crate) fn get(&self, path: &str) -> Option<&InstalledFile> {
        self.files.get(&ordinal_upper(path)).map(|(_, file)| file)
    }

    /// Records `file` as put at `path`, in place of any entry whose path differs from it only in case.
    pub(crate) fn insert(&mut self, path: String, file: InstalledFile) {
        self.files.insert(ordinal_upper(&path), (path, file));
    }

    /// Drops the entry of `path`, found without regard to case, when there is one.
    pub(crate) fn remove(&mut self, path: &str) {
        self.files.remove(&ordinal_upper(path));
    }

    /// Drops the entry of each file no longer below the worktree `root`; one whose presence cannot be read stays.
    pub(crate) fn drop_missing(&mut self, root: &Path) {
        self.files.retain(|_, (path, _)| {
            !fs::symlink_metadata(below(root, path)).is_err_and(|error| matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory))
        });
    }

    /// Saves the record at `path`, its folder made when missing, through a temporary sibling moved over it, so a reader
    /// never sees a torn file. A save that fails is not said: it removes its temporary sibling and the record that stood,
    /// whose entries no longer say which files the installs put here, so the next install finds none.
    pub(crate) fn save(&self, path: &Path) {
        let temp = temp_of(path);
        if write_then_rename(&temp, path, &self.line()).is_err() {
            // Neither removal can be helped by a retry: a temporary sibling left is overwritten by the next save of this
            // process id, and a record left is one every entry of which still has to match its file's stamp.
            let _ = fs::remove_file(&temp);
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::{InstalledFile, InstalledRecord};
    use crate::outputs::walk::Stamp;

    /// A scratch folder for one test, emptied first.
    fn scratch(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-outputs-installed-{}-{name}", std::process::id()));
        // A folder left by an earlier run of the test may not be there.
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).expect("the scratch folder can be made");
        folder
    }

    fn file(size: u64, modified: u64, builder: u64) -> InstalledFile {
        InstalledFile {
            stamp: Stamp { size, modified },
            builder,
        }
    }

    #[test]
    fn a_saved_record_loads_back_equal_and_an_entry_is_found_without_regard_to_case() {
        let path = scratch("save").join("remote").join("app-1a2b3c4d.outputs-installed");
        assert_eq!(InstalledRecord::load(&path), None, "no record");
        let mut record = InstalledRecord::new(7);
        record.insert("bin/A.dll".to_owned(), file(3, 10, 5));
        record.insert("bin/Ünïcødé.dll".to_owned(), file(0, 1, 2));

        record.save(&path);

        let mut record = InstalledRecord::load(&path).expect("the record loads");
        assert_eq!(record.since(), 7);
        assert_eq!(record.get("BIN/a.DLL"), Some(&file(3, 10, 5)));
        assert_eq!(record.get("bin/Ünïcødé.dll"), Some(&file(0, 1, 2)));
        record.insert("bin/a.dll".to_owned(), file(4, 11, 6));
        record.remove("bin/ünïcødé.dll");
        record.save(&path);
        let text = fs::read_to_string(&path).expect("the record can be read");
        let value: serde_json::Value = serde_json::from_str(&text).expect("the record is JSON");
        let wanted = serde_json::json!({ "v": 1, "since": 7, "files": { "bin/a.dll": { "size": 4, "modified": 11, "builder": 6 } } });
        assert_eq!(value, wanted, "a later install replaces the entry and keeps since");
    }

    #[test]
    fn a_malformed_record_reads_as_none() {
        let path = scratch("malformed").join("app-1a2b3c4d.outputs-installed");
        for text in [
            "",
            "not json",
            r#"{"since":1,"files":{}}"#,
            r#"{"v":2,"since":1,"files":{}}"#,
            r#"{"v":1,"since":1,"files":[]}"#,
            r#"{"v":1,"since":1,"files":{"bin/a.dll":{"size":1,"modified":1}}}"#,
            r#"{"v":1,"files":{}}"#,
            r#"{"v":1,"since":0,"files":{}}"#,
            r#"{"v":1,"since":"1","files":{}}"#,
        ] {
            fs::write(&path, text).expect("the record can be written");
            assert_eq!(InstalledRecord::load(&path), None, "{text:?}");
        }
    }

    #[test]
    fn the_entries_of_files_no_longer_there_are_dropped() {
        let root = scratch("dropped");
        fs::create_dir_all(root.join("bin")).expect("the folder can be made");
        fs::write(root.join("bin").join("a.dll"), "a").expect("the file can be written");
        let mut record = InstalledRecord::new(1);
        for path in ["bin/a.dll", "bin/gone.dll", "gone/b.dll"] {
            record.insert(path.to_owned(), file(1, 1, 1));
        }

        record.drop_missing(&root);

        let mut left = InstalledRecord::new(1);
        left.insert("bin/a.dll".to_owned(), file(1, 1, 1));
        assert_eq!(record, left);
    }
}
