//! An install over files another install put into the worktree since the run's manifest: which of them give way to the
//! run's own ([`Merge`]), by the snapshots the two came from, and what the checks make of each member ([`Checked::noted`]).

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gate_inputs::archive::{Entry, Item};
use gate_wire::ordinal_upper;

use super::{Checked, Kind, Pc, Skip, TICKS_PER_SECOND, Unmet, records_a_root, transient, unlocked, writable};
use crate::outputs::archive::below;
use crate::outputs::installed::{InstalledFile, InstalledRecord};
use crate::outputs::manifest::Wrote;
use crate::outputs::walk::{Stamp, in_context, stamp_of};
use crate::remote::client::Attempt;
use crate::remote::outputs::from;
use crate::remote::outputs::rewalk::Own;

/// The Windows file time of the start of 1970.
const UNIX_EPOCH_TICKS: u64 = 11_644_473_600 * TICKS_PER_SECOND;

/// What an install does with a member whose PC file another install put there since the run's manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Merged {
    /// The member is installed over that file.
    Accepted,
    /// That file is kept, and the member skipped for this reason: [`Skip::LaterRun`] or [`Skip::NewerHere`].
    Kept(Skip),
}

/// What the install judges a changed PC file by: its stage folder, what the installs put into the worktree, and when the
/// run began its snapshot, as a Windows file time.
pub(super) struct Merge<'i> {
    stage: &'i Path,
    record: Option<&'i InstalledRecord>,
    snapshot: u64,
}

impl<'i> Merge<'i> {
    /// The merge of an install from `stage` of a run that began its snapshot at `snapshot`, `record` read under the
    /// worktree's lock the install holds and its moving files taken ([`InstalledRecord::resolve`]).
    pub(super) fn new(stage: &'i Path, record: Option<&'i InstalledRecord>, snapshot: SystemTime) -> Merge<'i> {
        Merge {
            stage,
            record,
            snapshot: file_time_of(snapshot),
        }
    }

    /// What becomes of `item`, whose PC file changed since the manifest and now has the stamp `now` ([`merged`]); `None`
    /// for one no install put there. Else why its staged file cannot be read.
    pub(super) fn of(&self, item: &Item, now: Stamp) -> Result<Option<Merged>, String> {
        let Some(installed) = self.record.and_then(|record| record.get(&item.entry.path)) else {
            return Ok(None);
        };
        let staged = below(self.stage, &item.entry.path);
        let metadata = fs::metadata(&staged).map_err(|error| in_context(&staged, &error).to_string())?;
        Ok(merged(item.wrote, *installed, now, (stamp_of(&metadata).modified, self.snapshot)))
    }
}

/// What becomes of a member the run `wrote` or not, whose PC file now has the stamp `now`, over `installed`, what an install
/// last put at its path; `staged` is the box's last write of the member and `snapshot` when the run began its snapshot, all
/// Windows file times. A file at another stamp is no install's: `None`. One the run wrote goes in over an earlier
/// snapshot's, whose time a file its run wrote is stamped with, and never over one of the same time. One it did not write
/// goes in unless the box the PC's file came from wrote that in a later whole second.
fn merged(wrote: Wrote, installed: InstalledFile, now: Stamp, (staged, snapshot): (u64, u64)) -> Option<Merged> {
    if installed.stamp != now {
        return None;
    }
    let (goes_in, kept) = match wrote {
        Wrote::ThisRun => (installed.stamp.modified < snapshot, Skip::LaterRun),
        Wrote::Earlier => (installed.builder / TICKS_PER_SECOND <= staged / TICKS_PER_SECOND, Skip::NewerHere),
    };
    Some(if goes_in { Merged::Accepted } else { Merged::Kept(kept) })
}

/// What the second walk must still find of `files`, each a member the install moved into place or found there, with the stamp
/// it was left with or judged at: its content, or for one that records a root, which may be rewritten or the PC's own, that
/// stamp. One of those whose stamp could not be read is left out, and the walk then holds it against the manifest.
pub(super) fn own_of<'e>(files: impl IntoIterator<Item = (&'e Entry, Option<Stamp>)>) -> HashMap<String, Own> {
    let own = |(entry, stamp): (&Entry, Option<Stamp>)| {
        let own = if records_a_root(&entry.path) {
            Own::At(stamp?)
        } else {
            Own::Content(entry.sha256.clone())
        };
        Some((ordinal_upper(&entry.path), own))
    };
    files.into_iter().filter_map(own).collect()
}

/// The end of `attempt`'s install whose archive lists a copy of a content no PC file holds any more, as `why` says: one
/// another run stopped where something else changed the outputs since the manifest ([`from::moved_to`]), else a refusal a
/// refetch may clear. Another install may hold or replace the copy's source before it gives the record its new id, so the
/// record is read under the worktree's lock, waited for up to `limit`; one that cannot be had ends the install for that.
pub(super) fn lost(attempt: &mut Attempt<'_, '_>, limit: Duration, why: String) -> Unmet {
    match attempt.main_held(limit) {
        Err(end) => unlocked(end),
        Ok(_worktree) if from::moved_to(attempt).is_some() => Unmet::Unlocked(why),
        Ok(_worktree) => transient(why),
    }
}

/// `time` as a Windows file time; 0 for one before 1970, which no install's snapshot has: every file another install put
/// here is then kept.
fn file_time_of(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos() / 100).ok())
        .and_then(|ticks| ticks.checked_add(UNIX_EPOCH_TICKS))
        .unwrap_or(0)
}

impl Checked {
    /// Notes the member `entry` below `root`, whose PC file is `pc` against the manifest and, for a changed one, is `merged`
    /// with another install's. Else why the install is refused for it, and the kind of that refusal.
    pub(super) fn noted(&mut self, root: &Path, entry: &Entry, (pc, merged): (Pc, Option<Merged>)) -> Result<(), (String, Kind)> {
        let path = &entry.path;
        match (pc, merged) {
            (Pc::AsHeld, _) => self.noted_writable(root, entry),
            (Pc::InPlace(now), _) => self.in_place.push((entry.clone(), now)),
            (Pc::Changed(now), Some(Merged::Accepted)) => {
                self.accepted.insert(path.clone(), now);
                self.noted_writable(root, entry);
            }
            (Pc::Changed(_), Some(Merged::Kept(skip))) => self.kept.push((path.clone(), skip)),
            (Pc::Changed(_), None) => return Err((format!("{path} changed during the run"), Kind::PcChanged)),
            (Pc::Deleted, _) => return Err((format!("{path} was deleted during the run"), Kind::Transient)),
        }
        Ok(())
    }

    /// Notes `entry`, whose member the install would move over its PC file below `root`, as in use when it cannot.
    fn noted_writable(&mut self, root: &Path, entry: &Entry) {
        if !writable(root, entry) {
            self.in_use.push(entry.path.clone());
        }
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    #[cfg(feature = "test-seams")]
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    #[cfg(feature = "test-seams")]
    use std::thread;
    #[cfg(feature = "test-seams")]
    use std::time::Instant;
    use std::time::{Duration, UNIX_EPOCH};

    use gate_inputs::archive::Item;
    #[cfg(feature = "test-seams")]
    use gate_state::v1::{self, OutputsFrom};

    use super::{Merge, Merged, file_time_of, merged, own_of};
    use crate::outputs::glob::Globs;
    use crate::outputs::installed::{InstalledFile, InstalledRecord};
    use crate::outputs::manifest::{Manifest, Wrote};
    use crate::outputs::walk::Stamp;
    use crate::remote::install::tests::{an_hour_ago, member, put, scratch, set_written, stamp, this_run};
    use crate::remote::install::{Bringing, Checked, Installed, Kind, Refused, Skip, TICKS_PER_SECOND, Unmoved, checked, moved, said, stamp_ahead};
    use crate::remote::outputs::rewalk::Own;
    #[cfg(feature = "test-seams")]
    use crate::remote::{
        client::{Attempt, End},
        git::TEST_HANG_GUARD,
        install::tests::seams::{STATE, call_in, nowhere},
        install::tests::{BOX_WORK, deduplicated, manifest_hashed},
        install::{Fetched, installing},
        outputs::{Archive, from},
        worktree_lock::tests::{held_elsewhere, lock_name},
    };

    /// The work-folder key of every call here.
    #[cfg(feature = "test-seams")]
    const KEY: &str = "app-1a2b3c4d";

    #[test]
    fn a_file_another_install_put_here_gives_way_by_the_two_snapshots_or_the_two_box_times() {
        let second = TICKS_PER_SECOND;
        let (snapshot, staged) = (100 * second, 50 * second);
        for (name, wrote, stamped, builder, expected) in [
            ("an earlier snapshot's", Wrote::ThisRun, snapshot - 1, 60 * second, Merged::Accepted),
            ("the same tick's", Wrote::ThisRun, snapshot, 10 * second, Merged::Kept(Skip::LaterRun)),
            (
                "a later snapshot's",
                Wrote::ThisRun,
                snapshot + 1,
                10 * second,
                Merged::Kept(Skip::LaterRun),
            ),
            ("an older box file's", Wrote::Earlier, snapshot + 1, 49 * second, Merged::Accepted),
            (
                "one of the same second",
                Wrote::Earlier,
                snapshot + 1,
                staged + second - 1,
                Merged::Accepted,
            ),
            (
                "a newer box file's",
                Wrote::Earlier,
                snapshot - 1,
                51 * second,
                Merged::Kept(Skip::NewerHere),
            ),
        ] {
            let now = Stamp { size: 3, modified: stamped };
            let installed = InstalledFile { stamp: now, builder };
            assert_eq!(merged(wrote, installed, now, (staged, snapshot)), Some(expected), "{name}");

            for other in [
                Stamp { size: 4, ..now },
                Stamp {
                    modified: stamped + 1,
                    ..now
                },
            ] {
                assert_eq!(
                    merged(wrote, installed, other, (staged, snapshot)),
                    None,
                    "{name}, changed here since: {other:?}"
                );
            }
        }
    }

    /// A worktree whose `bin/a.txt` another install put there, its stage holding the run's own, and the record of that
    /// install, whose snapshot was two hours ago and whose box wrote the file a day ago.
    fn put_by_another(name: &str) -> (PathBuf, PathBuf, InstalledRecord) {
        let folder = scratch(name);
        let (stage, root) = (folder.join("stage"), folder.join("root"));
        put(&stage, "bin/a.txt", b"this run's");
        let here = put(&root, "bin/a.txt", b"another's");
        set_written(&here, an_hour_ago() - Duration::from_hours(1));
        let mut record = InstalledRecord::new(1);
        let builder = file_time_of(an_hour_ago() - Duration::from_hours(24));
        record.insert(
            "bin/a.txt".to_owned(),
            InstalledFile {
                stamp: stamp(&here),
                builder,
            },
        );
        (stage, root, record)
    }

    /// What the checks find of `items`, staged below `stage`, over the files below `root`, which the manifest lacked.
    fn checked_over(stage: &Path, root: &Path, items: &[Item], record: Option<&InstalledRecord>) -> Result<Checked, Refused> {
        let globs = Globs::new(&["**/bin/**".to_owned()]).expect("the globs are well formed");
        let merge = Merge::new(stage, record, an_hour_ago());
        checked(root, items, &globs, &Manifest::default(), |item, now| merge.of(item, now))
    }

    #[test]
    fn the_checks_accept_keep_or_refuse_a_file_the_manifest_lacked_by_who_put_it_there() {
        let (stage, root, mut record) = put_by_another("merge-checks");
        let items = this_run(&[member("bin/a.txt", b"this run's")]);
        let here = stamp(&root.join("bin").join("a.txt"));

        let accepted = checked_over(&stage, &root, &items, Some(&record)).expect("an earlier snapshot's gives way");

        assert_eq!(accepted.accepted, HashMap::from([("bin/a.txt".to_owned(), here)]));
        assert!(accepted.kept.is_empty() && accepted.in_use.is_empty(), "{accepted:?}");
        let changed = Err(Refused::changed(vec!["bin/a.txt changed during the run".to_owned()], Kind::PcChanged));
        assert_eq!(checked_over(&stage, &root, &items, None), changed, "no record");
        assert_eq!(
            checked_over(&stage, &root, &items, Some(&InstalledRecord::new(1))),
            changed,
            "no entry of it"
        );

        set_written(&root.join("bin").join("a.txt"), an_hour_ago() + Duration::from_mins(1));
        assert_eq!(checked_over(&stage, &root, &items, Some(&record)), changed, "written here since");
        let later = InstalledFile {
            stamp: stamp(&root.join("bin").join("a.txt")),
            builder: 1,
        };
        record.insert("bin/a.txt".to_owned(), later);
        let kept = checked_over(&stage, &root, &items, Some(&record)).expect("a later snapshot's stays");
        assert_eq!(
            (kept.kept.as_slice(), kept.accepted.len()),
            (&[("bin/a.txt".to_owned(), Skip::LaterRun)][..], 0),
            "{kept:?}"
        );
    }

    #[test]
    fn the_walk_holds_a_member_to_its_content_and_one_that_records_a_root_to_its_stamp() {
        let (plain, roots, unread) = (
            member("bin/A.dll", b"a"),
            member("bin/MvcTestingAppManifest.json", b"roots"),
            member("lib/MvcTestingAppManifest.json", b"roots"),
        );
        let at = Stamp { size: 5, modified: 7 };

        let own = own_of([(&plain, Some(at)), (&roots, Some(at)), (&unread, None)]);

        let expected = HashMap::from([
            ("BIN/A.DLL".to_owned(), Own::Content(plain.sha256.clone())),
            ("BIN/MVCTESTINGAPPMANIFEST.JSON".to_owned(), Own::At(at)),
        ]);
        assert_eq!(own, expected);
    }

    #[test]
    fn an_accepted_read_only_file_counts_as_in_use() {
        let (stage, root, record) = put_by_another("merge-read-only");
        let here = root.join("bin").join("a.txt");
        let set = |read_only| {
            let mut permissions = fs::metadata(&here).expect("the file is there").permissions();
            permissions.set_readonly(read_only);
            fs::set_permissions(&here, permissions).expect("the file's attribute can be set");
        };
        set(true);

        let checks = checked_over(&stage, &root, &this_run(&[member("bin/a.txt", b"this run's")]), Some(&record));
        set(false);

        assert_eq!(checks.expect("the install goes on").in_use, ["bin/a.txt"]);
    }

    #[test]
    fn an_accepted_member_replaces_the_file_it_was_accepted_over_and_no_later_one() {
        for (name, changed) in [("as-accepted", false), ("changed-again", true)] {
            let (stage, root, record) = put_by_another(&format!("merge-moved-{name}"));
            let items = this_run(&[member("bin/a.txt", b"this run's")]);
            let checks = checked_over(&stage, &root, &items, Some(&record)).expect("the file gives way");
            if changed {
                put(&root, "bin/a.txt", b"edited here");
            }
            let stamped = stamp_ahead(&stage, &items, an_hour_ago());

            let (_, ended) = moved((&stage, &root), stamped, &Manifest::default(), &checks.accepted, |_| true);

            let here = fs::read(root.join("bin").join("a.txt")).expect("the file is there");
            if changed {
                let refused = Unmoved::PcChanged("bin/a.txt changed during the run".to_owned());
                assert_eq!((ended, here.as_slice()), (Err(refused), &b"edited here"[..]), "{name}");
            } else {
                assert_eq!((ended, here.as_slice()), (Ok(()), &b"this run's"[..]), "{name}");
            }
        }
    }

    #[test]
    fn the_files_kept_over_this_run_s_are_said_in_one_line_for_each_reason() {
        let kept = |path: &str, skip| (path.to_owned(), skip);
        let lines = |skipped| {
            let installed = Installed {
                count: 0,
                bytes: 0,
                compressed: 0,
                skipped,
                moved: Vec::new(),
            };
            let mut lines = said(Bringing::Outputs, &installed, 1.0, 1.0);
            lines.pop().expect("the success line is last");
            lines
        };

        assert_eq!(
            lines(vec![kept("a.txt", Skip::LaterRun)]),
            ["gate: outputs: kept a.txt, brought back by a later run"]
        );
        let both = vec![
            kept("a.txt", Skip::LaterRun),
            kept("b.txt", Skip::NewerHere),
            kept("c.txt", Skip::LaterRun),
            kept("d.txt", Skip::LaterRun),
        ];
        let newer = "gate: outputs: kept b.txt, newer here than the builder's copy";
        assert_eq!(lines(both), [newer, "gate: outputs: kept a.txt and 2 more, brought back by a later run"]);
    }

    /// Who else is at the worktree of a [`lost_copy`].
    #[cfg(feature = "test-seams")]
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Other {
        /// Nobody, and the record of the outputs has the id the run read.
        Nobody,
        /// Another install, ended, which gave the record a new id.
        Ended,
        /// Another install, which holds the worktree's lock and gives the record a new id once the run waits for it.
        Installing,
        /// Another install, which holds the worktree's lock for longer than the run waits.
        Staying,
    }

    /// Lets the install that holds the worktree's lock go by `release` once `log` says the run waits for it, `change` made
    /// first; or once the run `ended` without waiting.
    #[cfg(feature = "test-seams")]
    fn let_go_once_waited_for(log: &Path, ended: &AtomicBool, change: impl Fn(), release: &mpsc::Sender<()>) {
        let waits = || fs::read_to_string(log).is_ok_and(|said| said.contains("waiting for the worktree app"));
        while !waits() && !ended.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(5));
        }
        change();
        release.send(()).expect("the other install is still there");
    }

    /// How an install ended whose archive lists a copy of a PC file replaced since the manifest, beside `other`: its end and
    /// log, whether the marker stays, and whether the copy is in the worktree.
    #[cfg(feature = "test-seams")]
    fn lost_copy(name: &str, other: Other) -> (End, String, bool, bool) {
        let folder = scratch(name);
        let (root, source, state) = (folder.join("root"), folder.join("source"), folder.join("state"));
        fs::create_dir_all(state.join("remote")).expect("the remote folder can be made");
        put(&root, "bin/held.dll", b"kept");
        put(&source, "bin/new.dll", b"kept");
        let manifest = manifest_hashed(&root, &["bin/held.dll"]);
        let packed = put(&folder, "outputs.tar.zst", &deduplicated(&source, &manifest));
        let archive = Archive::new(&root, packed);
        let (root_text, log, globs) = (root.to_string_lossy().into_owned(), folder.join("out.log"), ["**/bin/**".to_owned()]);
        let mut call = call_in(&root_text, &state, &log);
        call.outputs = &globs;
        let transport = nowhere();
        let mut attempt = Attempt::for_tests(&call, &transport);
        from::at_manifest(&mut attempt);
        let marker = put(&folder, "marker", b"");
        put(&root, "bin/held.dll", b"knot");
        let change = || {
            let moved = OutputsFrom {
                id: "1".repeat(32),
                whole: None,
                mixed: Vec::new(),
            };
            v1::write_outputs_from(&v1::outputs_from_path(&state, KEY), &moved).expect("the record can be written");
        };
        if other == Other::Ended {
            change();
        }
        let holder = matches!(other, Other::Installing | Other::Staying).then(|| held_elsewhere(&lock_name(&STATE, &root_text)));
        let fetched = Fetched {
            archive: &archive,
            stage: folder.join("stage"),
            marker: Some(&marker),
            manifest: &manifest,
            globs: &globs,
            count: Some(1),
            main_tree: BOX_WORK.to_owned(),
            sibling_trees: Vec::new(),
            started: Instant::now(),
            snapshot: an_hour_ago(),
            pulled: Duration::ZERO,
            reports: None,
            names_skipped: false,
        };

        let limit = if other == Other::Staying { Duration::ZERO } else { TEST_HANG_GUARD };
        let ended = AtomicBool::new(false);
        let (end, complete) = thread::scope(|scope| {
            if let (Other::Installing, Some((release, _))) = (other, &holder) {
                let (release, log, ended) = (release.clone(), &log, &ended);
                scope.spawn(move || let_go_once_waited_for(log, ended, change, &release));
            }
            let left = installing(&mut attempt, &fetched, limit);
            ended.store(true, Ordering::SeqCst);
            left
        });
        if let Some((release, holder)) = holder {
            if other == Other::Staying {
                release.send(()).expect("the other install is still there");
            }
            holder.join().expect("the other install ends");
        }

        assert!(!complete, "{name}");
        let said = fs::read_to_string(&log).expect("the log can be read");
        (end, said, marker.exists(), root.join("bin").join("new.dll").exists())
    }

    #[test]
    #[cfg(feature = "test-seams")]
    fn a_copy_whose_pc_source_is_gone_ends_0_only_beside_another_install() {
        let lost = "the outputs archive outputs.tar.zst cannot be opened: no PC file still holds";
        for (name, other, status, why) in [
            ("lost-copy-moved", Other::Ended, 0, lost),
            ("lost-copy", Other::Nobody, 1, lost),
            ("lost-copy-installing", Other::Installing, 0, lost),
            ("lost-copy-held", Other::Staying, 0, "another run held the worktree app for more than"),
        ] {
            let (end, said, marked, copied) = lost_copy(name, other);

            assert!(matches!(end, End::Status(ended) if ended == status), "{name}: {end:?}: {said}");
            assert!(said.contains(&format!("gate: remote outputs not brought back: {why}")), "{name}: {said}");
            assert_eq!((marked, copied), (true, false), "{name}: {said}");
        }
    }

    #[test]
    fn the_file_time_of_a_moment_is_the_stamp_a_file_written_then_has() {
        let folder = scratch("merge-file-time");
        let at = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_700);
        let file = put(&folder, "a.txt", b"a");
        set_written(&file, at);

        assert_eq!(file_time_of(at), stamp(&file).modified);
    }
}
