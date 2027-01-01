//! What the gates' markers and the box slots cache say of each builder: the measuring run that holds it, the runs
//! waiting behind a hold or a drain, and the builder's own slots.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use gate_state::{Behind, BuilderHold, BuilderPool, DashboardState, HeldBackRun, RemotePool, v1};
use serde_json::Value;

use crate::support::{HEAVY_GATE, Machine, START, remote_claim, ts};

/// A `remote.json` with `host` and two `builders` entries, the macOS `mac-1` whose pool id is [`MAC`] and the Windows
/// `win-a`.
const BUILDERS_REMOTE: &str = include_str!("fixtures/remote-builders.json");
const MAC: &str = "1f0efc62";
/// A pool id no entry of [`BUILDERS_REMOTE`] has.
const UNNAMED: &str = "abcdef01";
const SESSION: &str = "0123456789abcdef0123456789abcdef";
const OTHER_SESSION: &str = "fedcba9876543210fedcba9876543210";
/// How a hold-wait or a drain marker is held.
const SHARE_NOTHING: u32 = 0;
/// How a measuring marker is held: reading alone is shared.
const SHARE_READ: u32 = 1;
const MEASURED: &str = r#"{"repo":"app","command":"cargo bench"}"#;
const EARLY: &str = "2026-10-01T11:50:00Z";
const EARLY_ISO: &str = "2026-10-01T11:50:00.0000000Z";
const LATE: &str = "2026-10-01T11:55:00Z";
const LATE_ISO: &str = "2026-10-01T11:55:00.0000000Z";

/// A machine past the cutover whose `remote.json` is [`BUILDERS_REMOTE`].
fn machine(test: &str) -> Machine {
    let machine = Machine::v1(test);
    machine.write_remote(BUILDERS_REMOTE);
    machine
}

/// The marker `name` in `folder`, holding `text`, last written at `written`, and held open sharing `share` until dropped.
fn held(folder: &Path, name: &str, (share, text): (u32, &str), written: &str) -> File {
    fs::create_dir_all(folder).expect("the marker folder can be made");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(share)
        .open(folder.join(name))
        .expect("the marker can be held");
    file.write_all(text.as_bytes()).expect("the marker can be written");
    file.set_modified(SystemTime::from(ts(written)))
        .expect("the marker's last write can be set");
    file
}

/// The measuring marker of `pid`'s [`SESSION`] on `id`'s builder, held.
fn measuring(machine: &Machine, id: Option<&str>, pid: u32, written: &str) -> File {
    let folder = v1::measuring_marker_dir(&machine.v1_root(), id);
    held(&folder, &format!("{pid}-{SESSION}"), (SHARE_READ, MEASURED), written)
}

fn host(state: &DashboardState) -> &RemotePool {
    state.remote.as_ref().expect("the state has host's pool")
}

fn builder<'s>(state: &'s DashboardState, id: &str) -> &'s BuilderPool {
    state
        .builders
        .iter()
        .find(|pool| pool.id == id)
        .expect("the state has the builder's pool")
}

fn hold(pid: u32, since: &str) -> BuilderHold {
    BuilderHold {
        pid,
        since: Some(since.to_owned()),
        repo: Some("app".to_owned()),
        command: Some("cargo bench".to_owned()),
        admitted: None,
        still_going: None,
    }
}

#[test]
fn a_live_measuring_marker_is_the_builder_s_hold() {
    let machine = machine("a_live_measuring_marker_is_the_builder_s_hold");
    machine.write_v1_claim(&format!("gate-remote-{UNNAMED}-slot-0.json"), &remote_claim(800, 0).to_string());
    let on_host = measuring(&machine, None, 500, EARLY);
    let state = machine.state();
    assert_eq!(host(&state).hold, Some(hold(500, EARLY_ISO)));
    assert!(
        state.builders.iter().all(|pool| pool.hold.is_none()),
        "host's hold is on host's pool alone"
    );
    drop(on_host);

    let _on_mac = measuring(&machine, Some(MAC), 501, LATE);
    let _on_unnamed = measuring(&machine, Some(UNNAMED), 502, EARLY);
    let state = machine.state();
    assert_eq!(host(&state).hold, None, "host's marker is dead and a builder's is on its own pool");
    let holds: Vec<(&str, Option<BuilderHold>)> = state.builders.iter().map(|pool| (pool.id.as_str(), pool.hold.clone())).collect();
    assert_eq!(holds.len(), 3, "the file's two entries and the pool no entry names");
    assert_eq!(holds[0], (MAC, Some(hold(501, LATE_ISO))));
    assert_eq!(holds[1].1, None);
    assert_eq!(holds[2], (UNNAMED, Some(hold(502, EARLY_ISO))));
}

#[test]
fn the_oldest_measuring_marker_is_the_hold_then_the_lowest_pid() {
    let machine = machine("the_oldest_measuring_marker_is_the_hold_then_the_lowest_pid");
    let _late = measuring(&machine, None, 400, LATE);
    let _high = measuring(&machine, None, 1000, EARLY);
    let _low = measuring(&machine, None, 600, EARLY);

    assert_eq!(host(&machine.state()).hold, Some(hold(600, EARLY_ISO)));
}

#[test]
fn a_dead_marker_is_no_hold_and_stays_on_disk() {
    let machine = machine("a_dead_marker_is_no_hold_and_stays_on_disk");
    let root = machine.v1_root();
    let markers: Vec<PathBuf> = [
        v1::measuring_marker_dir(&root, None),
        v1::hold_wait_marker_dir(&root, None),
        v1::drain_marker_dir(&root, None),
    ]
    .into_iter()
    .map(|folder| {
        drop(held(&folder, &format!("500-{SESSION}"), (SHARE_NOTHING, MEASURED), EARLY));
        folder.join(format!("500-{SESSION}"))
    })
    .collect();

    let state = machine.state();

    assert_eq!(host(&state).hold, None);
    assert_eq!(host(&state).held_back, []);
    for marker in markers {
        let text = fs::read_to_string(&marker).expect("the dead marker is still there");
        assert_eq!(text, MEASURED, "{}", marker.display());
    }
}

#[test]
fn runs_behind_a_hold_and_a_drain_are_listed_oldest_first() {
    let mut machine = machine("runs_behind_a_hold_and_a_drain_are_listed_oldest_first");
    for pid in [601, 602, 603] {
        machine.add_process(pid, 1, "gate.exe", Some(HEAVY_GATE), Some(START));
        machine.cwds.insert(pid, format!(r"C:\work\{pid}"));
    }
    let root = machine.v1_root();
    let behind_hold = v1::hold_wait_marker_dir(&root, None);
    let behind_drain = v1::drain_marker_dir(&root, None);
    let name = |pid: u32| format!("{pid}-{SESSION}");
    let _held = [
        held(&behind_hold, &name(601), (SHARE_NOTHING, ""), LATE),
        held(&behind_drain, &name(602), (SHARE_NOTHING, ""), EARLY),
        held(&behind_hold, &name(603), (SHARE_NOTHING, ""), EARLY),
        held(&behind_drain, &name(604), (SHARE_NOTHING, ""), LATE),
        held(&v1::drain_marker_dir(&root, Some(MAC)), &name(601), (SHARE_NOTHING, ""), LATE),
    ];
    let row = |pid: u32, behind: Behind, since: &str| HeldBackRun {
        pid,
        behind,
        since: Some(since.to_owned()),
        cwd: Some(format!(r"C:\work\{pid}")),
        command_line: Some(HEAVY_GATE.to_owned()),
    };

    let state = machine.state();

    let unknown = HeldBackRun {
        cwd: None,
        command_line: None,
        ..row(604, Behind::Drain, LATE_ISO)
    };
    assert_eq!(
        host(&state).held_back,
        [
            row(602, Behind::Drain, EARLY_ISO),
            row(603, Behind::Hold, EARLY_ISO),
            row(601, Behind::Hold, LATE_ISO),
            unknown,
        ],
        "a pid the process table lacks keeps its row"
    );
    assert_eq!(builder(&state, MAC).held_back, [row(601, Behind::Drain, LATE_ISO)]);
    assert_eq!(host(&state).hold, None, "a waiting run is no hold");
}

/// A box slots cache whose one holder is a session of `session`.
fn cache(session: &str, critical: bool, admitted: Option<&str>) -> v1::BoxSlotsRecord {
    v1::BoxSlotsRecord {
        at: ts(LATE),
        now: LATE.to_owned(),
        count: Some(2),
        count_problem: None,
        unreadable: 0,
        more: 0,
        holders: vec![v1::BoxSlotHolder::Session {
            slot: 0,
            session: session.to_owned(),
            pc: "PC-1".to_owned(),
            repo: "app".to_owned(),
            command: "cargo bench".to_owned(),
            taken: EARLY.to_owned(),
            critical,
            admitted: admitted.map(str::to_owned),
        }],
    }
}

#[test]
fn a_hold_says_when_the_builder_became_its_own() {
    let machine = machine("a_hold_says_when_the_builder_became_its_own");
    let _marker = measuring(&machine, None, 500, EARLY);
    let admitted = || host(&machine.state()).hold.clone().expect("the marker is live").admitted;
    assert_eq!(admitted(), None, "no cache");

    let rows = [
        ("admitted", cache(SESSION, true, Some(LATE)), Some(LATE.to_owned())),
        ("still waiting", cache(SESSION, true, None), None),
        ("another session", cache(OTHER_SESSION, true, Some(LATE)), None),
        ("no critical holder", cache(SESSION, false, None), None),
    ];
    for (label, record, expected) in rows {
        v1::write_box_slots(&v1::box_slots_path(&machine.v1_root(), None), &record).expect("the cache can be written");
        assert_eq!(admitted(), expected, "{label}");
    }
}

#[test]
fn a_marker_text_that_does_not_parse_keeps_the_hold() {
    let machine = machine("a_marker_text_that_does_not_parse_keeps_the_hold");
    let folder = v1::measuring_marker_dir(&machine.v1_root(), None);
    for text in ["", r#"{"repo":"app","comm"#, "[]"] {
        let marker = held(&folder, &format!("500-{SESSION}"), (SHARE_READ, text), EARLY);
        let expected = BuilderHold {
            repo: None,
            command: None,
            ..hold(500, EARLY_ISO)
        };
        assert_eq!(host(&machine.state()).hold, Some(expected), "{text:?}");
        marker.set_len(0).expect("the marker can be emptied for the next text");
    }
}

#[test]
fn a_marker_of_another_name_is_skipped() {
    let machine = machine("a_marker_of_another_name_is_skipped");
    let root = machine.v1_root();
    let mut markers = Vec::new();
    for name in ["notes", "500", "500-", "+500-abc", "-abc", "pid-abc", "99999999999-abc"] {
        markers.push(held(&v1::measuring_marker_dir(&root, None), name, (SHARE_READ, MEASURED), EARLY));
        markers.push(held(&v1::hold_wait_marker_dir(&root, None), name, (SHARE_NOTHING, ""), EARLY));
        markers.push(held(&v1::drain_marker_dir(&root, None), name, (SHARE_NOTHING, ""), EARLY));
    }

    let state = machine.state();

    assert_eq!(host(&state).hold, None);
    assert_eq!(host(&state).held_back, []);
}

#[test]
fn the_box_slots_cache_is_on_its_pool() {
    let machine = machine("the_box_slots_cache_is_on_its_pool");
    let root = machine.v1_root();
    let record = cache(SESSION, false, None);
    v1::write_box_slots(&v1::box_slots_path(&root, Some(MAC)), &record).expect("the cache can be written");

    let state = machine.state();
    assert_eq!(builder(&state, MAC).box_slots, Some(record));
    assert_eq!(host(&state).box_slots, None, "a missing cache");

    fs::write(v1::box_slots_path(&root, Some(MAC)), r#"{"v":1,"holders":"#).expect("a torn cache can be written");
    assert_eq!(builder(&machine.state(), MAC).box_slots, None, "a malformed cache");
}

#[test]
fn no_marker_is_read_for_the_powershell_gate_or_under_a_prefix() {
    let mut prefixed = machine("no_marker_is_read_under_a_prefix");
    prefixed.prefix = "t1-".to_owned();
    let powershell = Machine::new("no_marker_is_read_for_the_powershell_gate");
    powershell.write_remote(BUILDERS_REMOTE);
    for machine in [prefixed, powershell] {
        let mut markers = Vec::new();
        for root in [machine.v1_root(), machine.dir.join("gate")] {
            for id in [None, Some(MAC)] {
                let name = format!("500-{SESSION}");
                markers.push(held(&v1::measuring_marker_dir(&root, id), &name, (SHARE_READ, MEASURED), EARLY));
                markers.push(held(&v1::hold_wait_marker_dir(&root, id), &name, (SHARE_NOTHING, ""), EARLY));
                markers.push(held(&v1::drain_marker_dir(&root, id), &name, (SHARE_NOTHING, ""), EARLY));
                v1::write_box_slots(&v1::box_slots_path(&root, id), &cache(SESSION, false, None)).expect("the cache can be written");
            }
        }

        let state = machine.state();

        let remote = host(&state);
        assert_eq!((&remote.hold, remote.held_back.len(), &remote.box_slots), (&None, 0, &None));
        let mac = builder(&state, MAC);
        assert_eq!((&mac.hold, mac.held_back.len(), &mac.box_slots), (&None, 0, &None));
    }
}

/// A regular file where the measuring markers' folder of `id`'s builder stands, and the folder's path.
fn unlistable(machine: &Machine, id: Option<&str>) -> PathBuf {
    let folder = v1::measuring_marker_dir(&machine.v1_root(), id);
    fs::create_dir_all(folder.parent().expect("the folder has a parent")).expect("the parent can be made");
    fs::write(&folder, "").expect("a file can stand in the folder's place");
    folder
}

#[test]
fn a_marker_folder_that_cannot_be_listed_is_said_on_its_pool() {
    let machine = machine("a_marker_folder_that_cannot_be_listed_is_said_on_its_pool");
    let on_host = unlistable(&machine, None);
    let on_mac = unlistable(&machine, Some(MAC));

    let state = machine.state();

    for (problem, folder) in [(&host(&state).problem, on_host), (&builder(&state, MAC).problem, on_mac)] {
        let problem = problem.as_deref().expect("the pool says its folder cannot be listed");
        let start = format!("cannot list the markers in {}: ", folder.display());
        assert!(problem.starts_with(&start), "{problem}");
    }
}

#[test]
fn a_marker_that_cannot_be_judged_is_said_and_is_no_hold() {
    let machine = machine("a_marker_that_cannot_be_judged_is_said_and_is_no_hold");
    let marker = v1::measuring_marker_dir(&machine.v1_root(), None).join(format!("500-{SESSION}"));
    fs::create_dir_all(&marker).expect("a folder can stand under a marker's name");

    let state = machine.state();

    assert_eq!(host(&state).hold, None);
    let problem = host(&state).problem.as_deref().expect("the pool says the marker cannot be judged");
    let start = format!("cannot tell whether a run holds the marker {}: ", marker.display());
    assert!(problem.starts_with(&start), "{problem}");
}

#[test]
fn a_missing_marker_folder_is_no_problem() {
    let machine = machine("a_missing_marker_folder_is_no_problem");
    let state = machine.state();
    assert_eq!(host(&state).problem, None);
    assert_eq!(builder(&state, MAC).problem, None);
}

#[test]
fn a_marker_problem_follows_the_pool_s_own() {
    let machine = machine("a_marker_problem_follows_the_pool_s_own");
    machine.write_v1_claim(&format!("gate-remote-{UNNAMED}-slot-0.json"), &remote_claim(800, 0).to_string());
    let folder = unlistable(&machine, Some(UNNAMED));

    let state = machine.state();

    let problem = builder(&state, UNNAMED)
        .problem
        .as_deref()
        .expect("the pool no entry names has a problem");
    let start = format!(
        "no builders or hosts entry has pool id {UNNAMED}; cannot list the markers in {}: ",
        folder.display()
    );
    assert!(problem.starts_with(&start), "{problem}");
}

/// The measured run's hold as JSON says `stillGoing`, over a cache of `record`.
fn still_going(machine: &Machine, record: &v1::BoxSlotsRecord) -> Value {
    v1::write_box_slots(&v1::box_slots_path(&machine.v1_root(), None), record).expect("the cache can be written");
    let hold = host(&machine.state()).hold.clone().expect("the marker is live");
    serde_json::to_value(hold).expect("a hold serialises")["stillGoing"].clone()
}

/// A session of another run, which is no critical one.
fn other_session(slot: usize) -> v1::BoxSlotHolder {
    v1::BoxSlotHolder::Session {
        slot,
        session: OTHER_SESSION.to_owned(),
        pc: "PC-2".to_owned(),
        repo: "app".to_owned(),
        command: "cargo build".to_owned(),
        taken: EARLY.to_owned(),
        critical: false,
        admitted: None,
    }
}

#[test]
fn a_hold_that_waits_says_how_many_claims_are_still_held() {
    let machine = machine("a_hold_that_waits_says_how_many_claims_are_still_held");
    let _marker = measuring(&machine, None, 500, EARLY);
    let mut record = cache(SESSION, true, None);
    record.holders.extend([
        other_session(1),
        other_session(2),
        v1::BoxSlotHolder::Hold {
            slot: 3,
            holder: "bench".to_owned(),
            ceiling: 600,
            builder_pid: 42,
            started: EARLY.to_owned(),
        },
    ]);
    record.unreadable = 1;
    record.more = 2;

    assert_eq!(still_going(&machine, &record), 6);
}

#[test]
fn a_hold_with_nothing_left_before_it_says_none_are() {
    let machine = machine("a_hold_with_nothing_left_before_it_says_none_are");
    let _marker = measuring(&machine, None, 500, EARLY);
    assert_eq!(still_going(&machine, &cache(SESSION, true, None)), 0);
}

#[test]
fn an_admitted_hold_and_one_the_cache_does_not_show_say_no_count() {
    let machine = machine("an_admitted_hold_and_one_the_cache_does_not_show_say_no_count");
    let _marker = measuring(&machine, None, 500, EARLY);
    let unread = serde_json::to_value(host(&machine.state()).hold.clone().expect("the marker is live")).expect("a hold serialises");
    assert_eq!(unread.get("stillGoing"), Some(&Value::Null), "no cache");

    let rows = [
        ("admitted", cache(SESSION, true, Some(LATE))),
        ("another session", cache(OTHER_SESSION, true, None)),
        ("no critical holder", cache(SESSION, false, None)),
    ];
    for (label, record) in rows {
        assert_eq!(still_going(&machine, &record), Value::Null, "{label}");
    }
}

#[test]
fn the_problems_of_a_builder_s_marker_folders_are_said_in_order() {
    let machine = machine("the_problems_of_a_builder_s_marker_folders_are_said_in_order");
    let root = machine.v1_root();
    for pid in [500, 501] {
        let marker = v1::measuring_marker_dir(&root, None).join(format!("{pid}-{SESSION}"));
        fs::create_dir_all(marker).expect("a folder can stand under a marker's name");
    }
    let hold_wait = v1::hold_wait_marker_dir(&root, None);
    fs::create_dir_all(hold_wait.parent().expect("the folder has a parent")).expect("the parent can be made");
    fs::write(&hold_wait, "").expect("a file can stand in the folder's place");

    let state = machine.state();

    let problem = host(&state).problem.as_deref().expect("the pool says what it cannot read");
    assert!(problem.starts_with("cannot tell whether a run holds the marker "), "{problem}");
    assert!(problem.contains(" (and 1 more); cannot list the markers in "), "{problem}");
}
