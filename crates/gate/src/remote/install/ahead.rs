//! The installed record around the moves of an install. Before the first move every staged file takes the last write it
//! will have and its stamp is read back ([`stamp_ahead`]), and the record is saved naming them as moving
//! ([`save_ahead`]), so no file an install moved is left undescribed however the install ends. After the moves what
//! moved is folded into the record's files and the moving ones are cleared ([`remembered`]).

use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::SystemTime;

use gate_inputs::archive::Item;
use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES};

use super::Moved;
use crate::outputs::archive::below;
use crate::outputs::cache::file_time_now;
use crate::outputs::installed::{InstalledFile, InstalledRecord};
use crate::outputs::manifest::Wrote;
use crate::outputs::walk::{Stamp, stamp_of};

/// What the staged file of an item is once it has its final last write.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ahead {
    /// The stamp read back after the last write was set; none when that read failed.
    pub(super) stamp: Option<Stamp>,
    /// The box's own last write of the file, as a Windows file time, read before it was overwritten.
    pub(super) builder: u64,
}

/// An item with what its staged file is ([`Ahead`]), or why its last write could not be set, which its move fails with.
pub(super) type Stamped<'a> = (&'a Item, io::Result<Ahead>);

/// Sets on the staged file below `stage` of each of `items` the last write it will have once moved. Each file the run
/// wrote ([`Wrote::ThisRun`]) takes the `snapshot` time, or this PC's clock now, as the moves begin, when that is
/// earlier; each written before it ([`Wrote::Earlier`]) keeps the box's last write when that is earlier still.
pub(super) fn stamp_ahead<'a>(stage: &Path, items: &'a [Item], snapshot: SystemTime) -> Vec<Stamped<'a>> {
    let clamp = snapshot.min(SystemTime::now());
    items.iter().map(|item| (item, stamp_one(stage, item, clamp))).collect()
}

/// [`stamp_ahead`] for one item, `clamp` the last write the moves clamp to.
fn stamp_one(stage: &Path, item: &Item, clamp: SystemTime) -> io::Result<Ahead> {
    // Its attributes alone: a handle open on the staged file, sharing its deletion, then neither refuses nor is moved.
    let staged = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .open(below(stage, &item.entry.path))?;
    // The unpack set the box's last write on the staged file; one the run did not write keeps it when it is earlier.
    let written = staged.metadata()?;
    let last_write = match item.wrote {
        Wrote::ThisRun => clamp,
        Wrote::Earlier => written.modified()?.min(clamp),
    };
    staged.set_modified(last_write)?;
    // No stamp is the right answer for a file that cannot be read back: it is installed, its hash not kept.
    Ok(Ahead {
        stamp: staged.metadata().ok().map(|metadata| stamp_of(&metadata)),
        builder: stamp_of(&written).modified,
    })
}

/// Saves at `path`, before the moves, `record` as the install read it, or a new one when there was none, naming as
/// moving each of `stamped` whose stamp was read, and returns it. Nothing is written when none is, nor when the line to
/// save would be longer than `limit` bytes, the most a load reads: the record that stood stays, and the returned one
/// names nothing as moving. The caller holds the worktree's lock.
pub(super) fn save_ahead(path: &Path, record: Option<InstalledRecord>, stamped: &[Stamped<'_>], limit: usize) -> InstalledRecord {
    let mut record = record.unwrap_or_else(|| InstalledRecord::new(file_time_now()));
    record.set_moving(stamped.iter().filter_map(|(item, ahead)| {
        let ahead = ahead.as_ref().ok()?;
        let installed = InstalledFile {
            stamp: ahead.stamp?,
            builder: ahead.builder,
        };
        Some((item.entry.path.clone(), installed))
    }));
    if record.has_moving() {
        if record.line().len() <= limit {
            record.save(path);
        } else {
            record.set_moving(Vec::new());
        }
    }
    record
}

/// Writes the installed record at `path`, `record` as [`save_ahead`] returned it, for the files `moved` put in place
/// below the worktree `root`: each one's entry added or replaced, or dropped when its stamp could not be read, the others
/// left, those of files no longer there dropped and the moving ones cleared. Nothing is written when no file was moved and
/// none was saved as moving. The caller holds the worktree's lock from before it read the record, so no other install's
/// entries are lost.
pub(super) fn remembered(path: &Path, root: &Path, mut record: InstalledRecord, moved: &[Moved]) {
    if moved.is_empty() && !record.has_moving() {
        return;
    }
    record.set_moving(Vec::new());
    for file in moved {
        match file.stamp {
            Some(stamp) => {
                let builder = file.builder;
                record.insert(file.entry.path.clone(), InstalledFile { stamp, builder });
            }
            None => record.remove(&file.entry.path),
        }
    }
    record.drop_missing(root);
    record.save(path);
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::collections::HashMap;
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, UNIX_EPOCH};

    use gate_inputs::archive::Item;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    use super::{Ahead, remembered, save_ahead, stamp_ahead};
    use crate::outputs::installed::{InstalledFile, InstalledRecord};
    use crate::outputs::manifest::{MANIFEST_LIMIT, Manifest, Wrote};
    use crate::outputs::walk::Stamp;
    use crate::remote::install::tests::{BOX_WRITTEN, an_hour_ago, entry, manifest_of, member, put, scratch, set_written, stamp, this_run};
    use crate::remote::install::{TICKS_PER_SECOND, Unmoved, moved, newer_here};

    /// An install cut after its first move, before its moves are written to the record: the pieces `install` calls,
    /// run up to the fold, on `items` staged under `folder` into `root`, over the record saved at the returned path, which
    /// an earlier install created at the file time 1.
    fn cut_install(folder: &Path, root: &Path, manifest: &Manifest, items: &[Item]) -> PathBuf {
        let path = folder.join("app.outputs-installed");
        InstalledRecord::new(1).save(&path);
        let stage = folder.join("stage");
        let stamped = stamp_ahead(&stage, items, an_hour_ago());
        save_ahead(&path, InstalledRecord::load(&path), &stamped, MANIFEST_LIMIT);
        let (_, ended) = moved((&stage, root), stamped, manifest, &HashMap::new(), |done| done < 1);
        assert_eq!(ended, Err(Unmoved::Interrupted { done: 1 }));
        path
    }

    /// A record no reader would load again is not saved ahead: the one that stood stays, and nothing is left moving.
    #[test]
    fn a_record_saved_ahead_past_the_limit_a_load_reads_is_not_saved() {
        let path = scratch("ahead-limit").join("app.outputs-installed");
        InstalledRecord::new(1).save(&path);
        let stood = fs::read_to_string(&path).expect("the record can be read");
        let items = this_run(&[entry("bin/a.txt")]);
        let ahead = Ahead {
            stamp: Some(Stamp { size: 1, modified: 2 }),
            builder: 3,
        };
        let stamped = || vec![(&items[0], Ok(ahead))];
        let whole = {
            let mut record = InstalledRecord::new(1);
            record.set_moving([(
                "bin/a.txt".to_owned(),
                InstalledFile {
                    stamp: Stamp { size: 1, modified: 2 },
                    builder: 3,
                },
            )]);
            record.line().len()
        };

        let record = save_ahead(&path, InstalledRecord::load(&path), &stamped(), whole - 1);

        assert!(!record.has_moving(), "{record:?}");
        assert_eq!(fs::read_to_string(&path).expect("the record can be read"), stood);

        let record = save_ahead(&path, InstalledRecord::load(&path), &stamped(), whole);

        assert!(record.has_moving(), "{record:?}");
        assert_eq!(InstalledRecord::load(&path), Some(record), "a record of just the limit is saved");
    }

    /// An install whose members all end in place or in use moves nothing, and still clears what it saved as moving.
    #[test]
    fn an_install_that_moved_nothing_leaves_no_moving_files() {
        let folder = scratch("nothing-moved");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        for name in ["bin/a.txt", "bin/b.txt"] {
            put(&stage, name, b"box");
        }
        put(&root, "bin/a.txt", b"box");
        put(&root, "bin/b.txt", b"pc!");
        let manifest = manifest_of(&root, &["bin/b.txt"]);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(root.join("bin").join("b.txt"))
            .expect("the file can be held");
        let items = this_run(&[member("bin/a.txt", b"box"), member("bin/b.txt", b"box")]);
        let path = folder.join("app.outputs-installed");
        let stamped = stamp_ahead(&stage, &items, an_hour_ago());
        let record = save_ahead(&path, None, &stamped, MANIFEST_LIMIT);
        assert!(record.has_moving(), "{record:?}");

        let (moves, ended) = moved((&stage, &root), stamped, &manifest, &HashMap::new(), |_| true);
        drop(held);
        remembered(&path, &root, record, &moves.moved);

        assert_eq!(ended, Ok(()));
        assert!(moves.moved.is_empty(), "{moves:?}");
        assert_eq!(moves.in_use, ["bin/b.txt"]);
        let left = InstalledRecord::load(&path).expect("the record is there");
        assert!(!left.has_moving(), "{left:?}");
        assert_eq!((left.get("bin/a.txt"), left.get("bin/b.txt")), (None, None));
    }

    #[test]
    fn an_install_cut_before_its_record_is_read_leaves_each_moved_file_known() {
        let folder = scratch("cut-known");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        let box_written = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN);
        for name in ["bin/a.txt", "bin/b.txt"] {
            set_written(&put(&stage, name, b"box"), box_written);
        }
        fs::create_dir_all(&root).expect("the root can be made");
        let items = this_run(&[entry("bin/a.txt"), entry("bin/b.txt")]);
        let path = cut_install(&folder, &root, &Manifest::default(), &items);

        let mut record = InstalledRecord::load(&path).expect("the record was saved before the moves");
        record.resolve(&root);

        let builder = (BOX_WRITTEN + 11_644_473_600) * TICKS_PER_SECOND;
        let moved = InstalledFile {
            stamp: stamp(&root.join("bin").join("a.txt")),
            builder,
        };
        assert_eq!(record.get("bin/a.txt"), Some(&moved));
        assert_eq!(record.get("bin/b.txt"), None);
    }

    /// A package file keeps its source's old time on the builder while the install stamps it with the run's snapshot
    /// time, so a kill during the moves must not leave it read as written here.
    #[test]
    fn a_package_file_moved_by_a_cut_install_gives_way_to_a_newer_one() {
        let folder = scratch("cut-package");
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        let old = UNIX_EPOCH + Duration::from_secs(BOX_WRITTEN);
        for name in ["bin/a.dll", "bin/b.dll"] {
            set_written(&put(&stage, name, b"old"), old);
        }
        fs::create_dir_all(&root).expect("the root can be made");
        let items = this_run(&[entry("bin/a.dll"), entry("bin/b.dll")]);
        let path = cut_install(&folder, &root, &Manifest::default(), &items);
        let manifest = manifest_of(&root, &["bin/a.dll"]);
        set_written(&put(&stage, "bin/a.dll", b"new"), old + Duration::from_secs(60));
        let newer = vec![Item {
            entry: entry("bin/a.dll"),
            copy: None,
            wrote: Wrote::Earlier,
        }];
        let mut record = InstalledRecord::load(&path).expect("the record was saved before the moves");
        record.resolve(&root);
        let mut skipped = Vec::new();

        let going = newer_here((&stage, &root), newer, &manifest, Some(&record), &mut skipped).expect("the staged file reads");

        assert_eq!((skipped.len(), going.len()), (0, 1), "{skipped:?}");
    }
}
