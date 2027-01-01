//! The quarantine a back commit is fetched into: its name, its sweep and its removal.

use super::*;

/// A new, empty object store of the test `name`'s own, holding only its `pack` folder.
fn store(name: &str) -> PathBuf {
    let objects = crate::test_support::temp_dir().join(format!("gate-quarantine-{name}-{}", std::process::id()));
    if objects.exists() {
        std::fs::remove_dir_all(&objects).expect("an earlier run's store is removed");
    }
    std::fs::create_dir_all(objects.join("pack")).expect("the store can be made");
    objects
}

/// The store of the test `name`'s own and this process's quarantine in it, started at 1.
fn quarantined(name: &str) -> (PathBuf, Quarantine) {
    let objects = store(name);
    let quarantine = Quarantine::made(&objects, &incoming_name(std::process::id(), 1, NONCE)).expect("the quarantine is made");
    (objects, quarantine)
}

#[test]
fn the_quarantine_is_named_for_the_gate_s_pid_start_and_nonce() {
    assert_eq!(
        incoming_name(4242, 1_760_000_000_123, NONCE),
        "incoming-gate-4242-1760000000123-0123456789ab"
    );
    assert_eq!(
        incoming_owner("incoming-gate-4242-1760000000123-0123456789ab"),
        Some((4242, 1_760_000_000_123))
    );
    for name in [
        "incoming-gate-x-1-ab",
        "incoming-gate-4242-1760000000123",
        "incoming-gate-4242-1760000000123-",
        "incoming-gate-4242--ab",
        "incoming-gate-",
        "incoming-1-2-ab",
    ] {
        assert_eq!(incoming_owner(name), None, "{name}");
    }
    let (objects, quarantine) = quarantined("name");
    let folder = objects.join(format!("incoming-gate-{}-1-{NONCE}", std::process::id()));
    assert_eq!(quarantine.folder, folder);
    assert!(folder.is_dir(), "the folder is made");
    assert_eq!(
        quarantine.env(),
        [
            ("GIT_OBJECT_DIRECTORY", folder.as_os_str()),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects.as_os_str())
        ]
    );
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// The packs go in first, every `.idx` after every other file of the packs and a `.keep` or a `tmp_*` never, then
/// the loose objects, into a two-digit folder made when missing; a file the store already holds is not replaced,
/// and its copy stays in the quarantine until the quarantine is removed.
#[test]
fn the_move_puts_the_indexes_last_never_a_keep_and_replaces_nothing() {
    let (objects, quarantine) = quarantined("order");
    let folder = quarantine.folder.clone();
    let pack = folder.join("pack");
    for name in [
        "pack-aa.idx",
        "pack-aa.pack",
        "pack-aa.rev",
        "pack-aa.keep",
        "pack-bb.idx",
        "pack-bb.pack",
        "tmp_pack_x1",
    ] {
        put(&pack.join(name), name);
    }
    put(&folder.join("ab").join("cdef"), "new loose");
    put(&folder.join("12").join("3456"), "loose copy");
    put(&objects.join("12").join("3456"), "loose held");
    put(&objects.join("pack").join("pack-bb.pack"), "pack held");

    let plan: Vec<PathBuf> = move_plan(&folder, &objects)
        .expect("the quarantine can be listed")
        .into_iter()
        .map(|(source, _)| source)
        .collect();
    let moved = quarantine.moved_in(HANG_GUARD, || {});

    let sources = ["pack-aa.pack", "pack-aa.rev", "pack-bb.pack", "pack-aa.idx", "pack-bb.idx"].map(|name| pack.join(name));
    let loose = [folder.join("12").join("3456"), folder.join("ab").join("cdef")];
    assert_eq!(plan, [&sources[..], &loose[..]].concat());
    assert_eq!(moved, Ok(()));
    let read = |path: PathBuf| std::fs::read_to_string(path).expect("the file is there");
    for name in ["pack-aa.pack", "pack-aa.rev", "pack-aa.idx", "pack-bb.idx"] {
        assert_eq!(read(objects.join("pack").join(name)), name, "{name} went in");
    }
    assert!(!objects.join("pack").join("pack-aa.keep").exists(), "a .keep never goes in");
    assert!(pack.join("pack-aa.keep").exists(), "the .keep stays for the quarantine's removal");
    assert_eq!(
        read(objects.join("pack").join("pack-bb.pack")),
        "pack held",
        "a pack the store holds is not replaced"
    );
    assert_eq!(
        read(objects.join("ab").join("cdef")),
        "new loose",
        "a loose object went in, its folder made"
    );
    assert_eq!(
        read(objects.join("12").join("3456")),
        "loose held",
        "a loose object the store holds is not replaced"
    );
    assert!(folder.join("12").join("3456").exists(), "its copy is left to the quarantine's removal");
    assert_eq!(quarantine.removed(HANG_GUARD, || {}), None);
    assert!(!folder.exists(), "the quarantine is removed whole");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// A file held open when the move first tries it is let go at its first wait: it is moved then.
#[test]
fn a_file_let_go_while_the_move_waits_is_moved() {
    let (objects, quarantine) = quarantined("let-go");
    let source = quarantine.folder.join("pack").join("pack-cc.pack");
    put(&source, "pack");
    let mut held = Some(held_open(&source));
    let mut waits = 0;

    let moved = quarantine.moved_in(HANG_GUARD, || {
        waits += 1;
        held.take();
    });

    assert_eq!(moved, Ok(()));
    assert!(objects.join("pack").join("pack-cc.pack").exists(), "the pack went in");
    assert!(waits >= 1, "the move waited for the held file");
    assert_eq!(quarantine.removed(HANG_GUARD, || {}), None);
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// A pack held open past the move's wait stops the move before its index goes in: the quarantine is marked kept and
/// is not removed, and the reason names the file and the folder it is kept in.
#[test]
fn a_file_held_past_the_wait_keeps_the_quarantine_and_says_where() {
    let (objects, quarantine) = quarantined("held");
    let folder = quarantine.folder.clone();
    let source = folder.join("pack").join("pack-dd.pack");
    put(&source, "pack");
    put(&folder.join("pack").join("pack-dd.idx"), "idx");
    let handle = held_open(&source);

    let moved = quarantine.moved_in(Duration::from_millis(50), || {});

    let why = moved.expect_err("a file held past the wait cannot move");
    let start = format!(
        "the fetched objects could not be moved into the repository: {}: ",
        escaped(&Path::new("pack").join("pack-dd.pack").display().to_string())
    );
    assert!(why.starts_with(&start), "{why}");
    let end = format!("(os error 32); they are kept in {}", escaped(&folder.display().to_string()));
    assert!(why.ends_with(&end), "{why}");
    assert_eq!(unmoved_line(&why), format!("gate: remote changes not applied: {why}"));
    assert!(
        !objects.join("pack").join("pack-dd.idx").exists(),
        "the index never goes in before its pack"
    );
    assert!(folder.join("gate-kept").exists(), "the quarantine is marked kept");
    drop(handle);
    assert_eq!(
        quarantine.removed(HANG_GUARD, || {}),
        None,
        "a kept quarantine is not removed, and nothing is said"
    );
    assert!(source.exists(), "the kept quarantine holds the pack");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// A pid no process has: Windows pids are multiples of 4.
const DEAD_PID: u32 = u32::MAX - 1;
/// A day.
const DAY: Duration = Duration::from_hours(24);

/// A folder `name` in the store `objects` holding a pack: the folder.
fn leftover(objects: &Path, name: &str) -> PathBuf {
    let folder = objects.join(name);
    put(&folder.join("pack").join("pack-ee.pack"), "pack");
    folder
}

/// Marks the quarantine `folder` kept, its mark last written at `at`.
fn marked(folder: &Path, at: SystemTime) {
    let mark = folder.join("gate-kept");
    std::fs::write(&mark, "").expect("the mark can be written");
    let file = OpenOptions::new().write(true).open(&mark).expect("the mark can be opened");
    file.set_modified(at).expect("the mark's last write can be set");
}

/// The sweep removes the quarantine of a gate whose pid no process has, and of one whose pid a process started at
/// another time has, and a kept one whose mark is over 7 days old; it leaves this live gate's own, a kept one whose
/// mark is younger, and every folder whose name does not read as a quarantine's, and says nothing.
#[test]
fn the_sweep_removes_the_quarantines_of_gates_that_ended_and_leaves_the_rest() {
    let objects = store("sweep");
    let pid = std::process::id();
    let start = slots::epoch_ms(gate_win32::process_start().expect("this process's start can be read"));
    let now = SystemTime::now();
    let dead = leftover(&objects, &incoming_name(DEAD_PID, 1, NONCE));
    let reused = leftover(&objects, &incoming_name(pid, start + 1, NONCE));
    let live = leftover(&objects, &incoming_name(pid, start, NONCE));
    let young = leftover(&objects, &incoming_name(DEAD_PID, 2, NONCE));
    marked(&young, now - 6 * DAY);
    let old = leftover(&objects, &incoming_name(DEAD_PID, 3, NONCE));
    marked(&old, now - 8 * DAY);
    let unreadable = leftover(&objects, &format!("incoming-gate-x-1-{NONCE}"));
    let other = leftover(&objects, "info");

    let said = swept(&objects, now, slots::gate_liveness);

    assert_eq!(said, Vec::<String>::new(), "a removal says nothing");
    assert!(!dead.exists(), "a dead pid's quarantine is removed");
    assert!(!reused.exists(), "a quarantine whose pid another process now has is removed");
    assert!(live.exists(), "a live gate's quarantine is left");
    assert!(young.exists(), "a kept quarantine under 7 days old is left");
    assert!(!old.exists(), "a kept quarantine over 7 days old is removed");
    assert!(unreadable.exists(), "a name that does not read as a quarantine's is left");
    assert!(other.exists(), "a folder that is no quarantine is left");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// A dead gate's quarantine holding a file another process holds open cannot be removed: one line says so.
#[test]
fn a_quarantine_the_sweep_cannot_remove_is_said_once() {
    let objects = store("sweep-held");
    let folder = leftover(&objects, &incoming_name(DEAD_PID, 1, NONCE));
    put(&folder.join("pack").join("pack-ee.idx"), "idx");
    let handle = held_open(&folder.join("pack").join("pack-ee.pack"));

    let said = swept(&objects, SystemTime::now(), slots::gate_liveness);

    let start = format!("gate: remote could not remove {}: ", escaped(&folder.display().to_string()));
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with(&start), "{said:?}");
    assert!(folder.exists(), "the folder stays");
    drop(handle);
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// A quarantine whose `pack` is a file cannot be listed: the move fails as any move that fails does, the folder
/// kept and marked, and the reason says the listing failed.
#[test]
fn a_quarantine_that_cannot_be_listed_is_kept_as_a_failed_move() {
    let (objects, quarantine) = quarantined("unlisted");
    let folder = quarantine.folder.clone();
    put(&folder.join("pack"), "not a folder");

    let moved = quarantine.moved_in(HANG_GUARD, || {});

    let why = moved.expect_err("a quarantine that cannot be listed cannot be moved");
    let start = "the fetched objects could not be moved into the repository: cannot list the quarantine: ";
    assert!(why.starts_with(start), "{why}");
    let end = format!("; they are kept in {}", escaped(&folder.display().to_string()));
    assert!(why.ends_with(&end), "{why}");
    assert!(folder.join("gate-kept").exists(), "the quarantine is marked kept");
    assert_eq!(quarantine.removed(HANG_GUARD, || {}), None);
    assert!(folder.exists(), "a kept quarantine is not removed");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// A pack's index held open past the wait stops the move after its other files went in: they are returned to the
/// quarantine, so the store holds no file of the pack, and the quarantine is kept whole.
#[test]
fn a_move_that_fails_part_way_returns_what_it_moved() {
    let (objects, quarantine) = quarantined("rollback");
    let folder = quarantine.folder.clone();
    let pack = folder.join("pack");
    let names = ["pack-ff.pack", "pack-ff.rev", "pack-ff.idx"];
    for name in names {
        put(&pack.join(name), name);
    }
    put(&folder.join("ab").join("cdef"), "loose");
    let handle = held_open(&pack.join("pack-ff.idx"));

    let moved = quarantine.moved_in(Duration::from_millis(50), || {});

    drop(handle);
    let why = moved.expect_err("an index held past the wait cannot move");
    assert!(why.contains("pack-ff.idx"), "{why}");
    assert!(!why.contains("could not be returned"), "{why}");
    let store: Vec<_> = std::fs::read_dir(objects.join("pack"))
        .expect("the store's pack folder can be listed")
        .collect();
    assert!(store.is_empty(), "the store holds no file of the pack: {store:?}");
    for name in names {
        assert!(pack.join(name).exists(), "{name} is in the quarantine");
    }
    assert!(!objects.join("ab").join("cdef").exists(), "no loose object went in");
    assert!(folder.join("gate-kept").exists(), "the quarantine is marked kept");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// A quarantine folder that is gone by the move fails it: nothing is kept, and the reason says the folder is gone.
#[test]
fn a_quarantine_that_is_gone_fails_the_move() {
    let (objects, quarantine) = quarantined("gone");
    std::fs::remove_dir(&quarantine.folder).expect("the quarantine can be removed");

    let moved = quarantine.moved_in(HANG_GUARD, || {});

    assert_eq!(
        moved,
        Err("the fetched objects could not be moved into the repository: the quarantine folder is gone".to_owned())
    );
    assert_eq!(quarantine.removed(HANG_GUARD, || {}), None, "a folder already gone counts as removed");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// Sets the creation time of the folder `folder` to `at`.
fn created(folder: &Path, at: SystemTime) {
    let handle = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .expect("the folder can be opened");
    handle
        .set_times(FileTimes::new().set_created(at))
        .expect("the folder's creation time can be set");
}

/// A kept quarantine whose mark was last written in the future is aged by its folder's creation instead: one made 8
/// days ago is removed, one made now is left.
#[test]
fn a_kept_quarantine_whose_mark_lies_in_the_future_is_aged_by_its_folder() {
    let objects = store("sweep-future");
    let now = SystemTime::now();
    let old = leftover(&objects, &incoming_name(DEAD_PID, 1, NONCE));
    marked(&old, now + DAY);
    created(&old, now - 8 * DAY);
    let young = leftover(&objects, &incoming_name(DEAD_PID, 2, NONCE));
    marked(&young, now + DAY);

    let said = swept(&objects, now, slots::gate_liveness);

    assert_eq!(said, Vec::<String>::new());
    assert!(!old.exists(), "a folder made 8 days ago is removed");
    assert!(young.exists(), "a folder made now is left");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// The sweep leaves at most 3 kept quarantines of gates that ended, the newest, whatever their age; a live gate's
/// kept quarantine is neither touched nor counted.
#[test]
fn the_sweep_leaves_the_three_newest_kept_quarantines() {
    let objects = store("sweep-most");
    let now = SystemTime::now();
    let kept: Vec<PathBuf> = (1..=5_u64)
        .map(|days| {
            let folder = leftover(&objects, &incoming_name(DEAD_PID, days, NONCE));
            marked(&folder, now - u32::try_from(days).expect("a few days") * DAY);
            folder
        })
        .collect();
    let start = slots::epoch_ms(gate_win32::process_start().expect("this process's start can be read"));
    let live = leftover(&objects, &incoming_name(std::process::id(), start, NONCE));
    marked(&live, now);

    let said = swept(&objects, now, slots::gate_liveness);

    assert_eq!(said, Vec::<String>::new());
    let left: Vec<bool> = kept.iter().map(|folder| folder.exists()).collect();
    assert_eq!(left, [true, true, true, false, false], "the two oldest are removed");
    assert!(live.exists(), "a live gate's quarantine is left");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}

/// Each repository's fetch writes into a quarantine of its own in its own store: each back commit is in its own
/// repository's store once applied, and no quarantine is left in either.
#[test]
fn each_repo_of_a_pair_gets_its_own_quarantine_and_all_are_removed() {
    let case = PairCase::new("quarantines");
    let app = case.plant(0, &[("b.txt", "b\n")]);
    let lib = case.plant(1, &[("c.txt", "c\n")]);

    let ended = case.synced(Some(&line_of([Some(&app), Some(&lib)])));

    assert!(matches!(&ended, Ok(Synced { end: End::Status(0), .. })), "{ended:?}");
    for (at, back) in [(0, &app), (1, &lib)] {
        assert_eq!(
            asked(case.root(at), &[], &["cat-file", "-e", back]),
            Ok(String::new()),
            "{}'s store holds {back}",
            PAIR[at]
        );
        assert_eq!(case.quarantines(at), 0, "no quarantine is left in {}", PAIR[at]);
    }
    assert!(
        asked(case.root(0), &[], &["cat-file", "-e", &lib]).is_err(),
        "lib's commit never reached app's store"
    );
    case.remove();
}

#[test]
fn the_sweep_reads_a_quarantine_with_a_repo_suffix() {
    let suffixed = format!("incoming-gate-4242-1760000000123-{NONCE}-1");
    assert_eq!(incoming_owner(&suffixed), Some((4242, 1_760_000_000_123)));
    let objects = store("suffix");
    let folder = objects.join(&suffixed);
    std::fs::create_dir(&folder).expect("the leftover can be made");

    let said = swept(&objects, SystemTime::now(), |_, _| slots::Liveness::Gone);

    assert_eq!(said, Vec::<String>::new());
    assert!(!folder.exists(), "the leftover of a gate that ended is swept");
    std::fs::remove_dir_all(&objects).expect("the test's store can be removed");
}
