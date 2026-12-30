//! The line of this PC's check that says when the last background prune sweep started, and, when the next one is due,
//! how many worktrees of the state root's records have no folder left.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gate_state::v1;
use jiff::{SignedDuration, Timestamp};

use crate::prune_cmd::{box_key, compared, drive_root};
use crate::prune_stamp::{LastSweep, last_sweep};
use crate::resolve::{self, Environment};
use crate::worktree_record::read_worktree_record;

/// The background prune sweep's line: its text, and whether it counts as ok; else it is only said.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PruneLine {
    pub text: String,
    pub ok: bool,
}

/// The line of this PC, its state root found with no `--state-dir`; `None` when there is no root, or no line to say.
pub(super) fn here() -> Option<PruneLine> {
    let state = resolve::root(None, &Environment::from_process()).ok()?;
    line(&state.path, Timestamp::now())
}

/// The line of the state root `state` at `now`; `None` when it has neither a sweep stamp nor a worktree record. Nothing
/// is written and no git is run.
fn line(state: &Path, now: Timestamp) -> Option<PruneLine> {
    let last = last_sweep(&v1::prune_sweep_stamp_path(state), now);
    let records = record_files(state);
    if last == LastSweep::Missing && records.is_empty() {
        return None;
    }
    let (text, ok) = match last {
        LastSweep::Missing => ("background prune: never started".to_owned(), false),
        LastSweep::Unusable => ("background prune: the time of its last start cannot be read".to_owned(), false),
        LastSweep::Started(at) => (format!("background prune: last started {} ago", age(now.duration_since(at))), true),
    };
    let gone = if last.due(now) {
        records.iter().filter_map(|path| gone_root(path)).collect::<HashSet<String>>().len()
    } else {
        0
    };
    let folders = match gone {
        0 => return Some(PruneLine { text, ok }),
        1 => "1 worktree's folder is".to_owned(),
        more => format!("{more} worktrees' folders are"),
    };
    Some(PruneLine {
        text: format!("{text}; overdue: {folders} gone; a routed run starts the next sweep"),
        ok: false,
    })
}

/// The regular files `remote\*.worktree` of the state root `state` whose stem is a key, as the sweep reads them
/// ([`box_key`]); none when the folder cannot be listed.
fn record_files(state: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(state.join("remote")) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "worktree"))
        .filter(|path| path.file_stem().and_then(OsStr::to_str).is_some_and(box_key))
        .collect()
}

/// The root, as roots are compared ([`compared`]), of the record at `path` when its folder is gone: nothing is at the
/// root while the root's drive is there. `None` otherwise, and for a file that cannot be read as a record.
fn gone_root(path: &Path) -> Option<String> {
    let record = read_worktree_record(path)?;
    let missing = fs::symlink_metadata(&record.root).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    let gone = missing && drive_root(&record.root).is_some_and(|drive| fs::metadata(drive).is_ok());
    gone.then(|| compared(&record.root))
}

/// An age as the line says it: whole minutes, at least 1, under an hour; whole hours under 48; else whole days.
fn age(age: SignedDuration) -> String {
    let hours = age.as_hours();
    if hours < 1 {
        format!("{} min", age.as_mins().max(1))
    } else if hours < 48 {
        format!("{hours} h")
    } else {
        format!("{} d", hours / 24)
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its folders must fail loudly")]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use gate_state::v1;
    use jiff::{SignedDuration, Timestamp};

    use super::{PruneLine, line};

    const OVERDUE_ONE: &str = "; overdue: 1 worktree's folder is gone; a routed run starts the next sweep";
    const OVERDUE_TWO: &str = "; overdue: 2 worktrees' folders are gone; a routed run starts the next sweep";

    fn now() -> Timestamp {
        Timestamp::from_second(1_800_000_000).expect("a time in range")
    }

    /// A state root of this test process's own named `name`, with its `remote` folder, empty.
    fn state(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-check-prune-{name}-{}", std::process::id()));
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("a folder left by an earlier run can be removed");
        }
        fs::create_dir_all(folder.join("remote")).expect("the folder can be made");
        folder
    }

    /// Writes the sweep stamp of `state`, started `age` before [`now`].
    fn stamp(state: &Path, age: SignedDuration) {
        let at = now() - age;
        v1::write_prune_sweep_stamp(&v1::prune_sweep_stamp_path(state), &v1::PruneSweepStamp { at }).expect("the stamp can be written");
    }

    /// Writes the worktree record `key` of `state` for the worktree at `root`.
    fn record(state: &Path, key: &str, root: &str) {
        let record = v1::WorktreeRecord {
            root: root.to_owned(),
            common_dir: format!("{root}/.git"),
            repo: "app".to_owned(),
            last_routed: now(),
            gone_since: None,
            builders: Vec::new(),
        };
        v1::write_worktree_record(&v1::worktree_record_path(state, key), &record).expect("the record can be written");
    }

    /// Writes a record of a folder of `state` that does not exist.
    fn gone(state: &Path, key: &str) {
        record(state, key, &state.join(key).to_string_lossy());
    }

    fn ok(text: &str) -> PruneLine {
        PruneLine {
            text: text.to_owned(),
            ok: true,
        }
    }

    fn said(text: String) -> PruneLine {
        PruneLine { text, ok: false }
    }

    #[test]
    fn no_stamp_and_no_record_say_nothing() {
        assert_eq!(line(&state("nothing"), now()), None);
    }

    #[test]
    fn a_fresh_stamp_says_its_age_and_counts_no_gone_worktree() {
        let state = state("fresh");
        gone(&state, "a");
        for (age, text) in [
            (SignedDuration::from_secs(10), "background prune: last started 1 min ago"),
            (SignedDuration::from_mins(59), "background prune: last started 59 min ago"),
            (SignedDuration::from_hours(5), "background prune: last started 5 h ago"),
        ] {
            stamp(&state, age);
            assert_eq!(line(&state, now()), Some(ok(text)), "{age:?}");
        }
    }

    #[test]
    fn a_due_stamp_with_no_gone_worktree_says_its_age_alone() {
        let state = state("due-none-gone");
        record(&state, "live", &state.to_string_lossy());
        for (age, text) in [
            (SignedDuration::from_hours(7), "background prune: last started 7 h ago"),
            (SignedDuration::from_hours(47), "background prune: last started 47 h ago"),
            (SignedDuration::from_hours(96), "background prune: last started 4 d ago"),
        ] {
            stamp(&state, age);
            assert_eq!(line(&state, now()), Some(ok(text)), "{age:?}");
        }
    }

    #[test]
    fn a_due_stamp_says_how_many_worktrees_are_gone() {
        let state = state("due-gone");
        stamp(&state, SignedDuration::from_hours(7));
        record(&state, "live", &state.to_string_lossy());
        gone(&state, "a");
        assert_eq!(
            line(&state, now()),
            Some(said(format!("background prune: last started 7 h ago{OVERDUE_ONE}")))
        );
        gone(&state, "b");
        assert_eq!(
            line(&state, now()),
            Some(said(format!("background prune: last started 7 h ago{OVERDUE_TWO}")))
        );
    }

    #[test]
    fn a_missing_stamp_says_never_started() {
        let state = state("never");
        record(&state, "live", &state.to_string_lossy());
        assert_eq!(line(&state, now()), Some(said("background prune: never started".to_owned())));
        gone(&state, "a");
        assert_eq!(line(&state, now()), Some(said(format!("background prune: never started{OVERDUE_ONE}"))));
    }

    #[test]
    fn the_records_of_one_gone_root_count_as_one_worktree() {
        let state = state("one-root");
        stamp(&state, SignedDuration::from_hours(7));
        let root = state.join("a").to_string_lossy().into_owned();
        record(&state, "a", &root);
        record(&state, "a-2", &root.replace('\\', "/"));
        assert_eq!(
            line(&state, now()),
            Some(said(format!("background prune: last started 7 h ago{OVERDUE_ONE}")))
        );
    }

    #[test]
    fn a_record_under_a_name_that_is_no_key_is_skipped() {
        let state = state("no-key");
        gone(&state, "a.b");
        assert_eq!(line(&state, now()), None);
        stamp(&state, SignedDuration::from_hours(7));
        assert_eq!(line(&state, now()), Some(ok("background prune: last started 7 h ago")));
    }

    #[test]
    fn a_stamp_that_cannot_be_read_says_so() {
        let state = state("garbage");
        fs::write(v1::prune_sweep_stamp_path(&state), "not a stamp").expect("the stamp can be written");
        let unreadable = "background prune: the time of its last start cannot be read";
        assert_eq!(line(&state, now()), Some(said(unreadable.to_owned())));
        gone(&state, "a");
        assert_eq!(line(&state, now()), Some(said(format!("{unreadable}{OVERDUE_ONE}"))));
    }

    #[test]
    fn a_record_on_a_drive_that_is_not_there_is_not_counted() {
        let state = state("no-drive");
        stamp(&state, SignedDuration::from_hours(7));
        let drive = ('A'..='Z')
            .find(|letter| fs::metadata(format!(r"{letter}:\")).is_err())
            .expect("a drive letter with no drive");
        record(&state, "away", &format!("{drive}:/gone"));
        assert_eq!(line(&state, now()), Some(ok("background prune: last started 7 h ago")));
    }
}
