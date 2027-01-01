//! The one line a routed run waits in for every builder that can take it: which pools its ticket lists, and which
//! builder's slot it takes.

use std::fs;
use std::ops::Range;

use gate_router::work_folder_key;
use gate_state::{KernelObject, PoolId, StateRoot};
use gate_win32::{NamedMutex, OwnedMutexGuard};
use serde_json::{Value, json};

use crate::critical_builder::measuring;
use crate::remote_client::{CLIENT_IGNORED, Tuned, client_gate_tuned, write};
use crate::routing::{
    HOST, SLOT_FIRST, balance_case, counted_on, has_line_once, let_go, names, own, release_of, routed_words, several_pool_holder, stub, took_on,
    trial_case,
};
use crate::support::{Case, DenyEntry, Running, allow_breakaway, finish, git, hold_folder_mutex, log_texts, shown, ssh_steps, start};

/// The command of every run here.
const COMMAND: [&str; 3] = [r".\tool.exe", "out", "ran there"];

/// Holds the slots `slots` of this PC's pool of the builder `alias`, as gates that run there hold them.
fn hold_slots(case: &Case, alias: &str, slots: Range<u32>) -> Vec<OwnedMutexGuard> {
    let root = StateRoot::new(&shown(&case.root()), None);
    let object = |index| match alias {
        HOST => KernelObject::RemoteSlot(index),
        alias => KernelObject::PooledRemoteSlot {
            pool: PoolId::parse(&gate_router::builder_id(alias)).expect("a builder's id is a pool id"),
            index,
        },
    };
    let hold = |index| {
        NamedMutex::open(&root.object_name(object(index)))
            .expect("the slot's mutex opens")
            .acquire_owned(std::time::Duration::ZERO)
            .expect("the slot is free")
    };
    slots.map(hold).collect()
}

/// Starts a run of `case`, whose builders are [`SLOT_FIRST`] and [`HOST`], that has made its decision and waits for its
/// work folder, before it queues for a slot: the run, and the guard that holds the folder until it is dropped. A run that
/// then waited for a slot would give up after 1 ms and journal its fallback.
fn decided(case: &Case) -> (Running, OwnedMutexGuard) {
    allow_breakaway();
    write(case, ".gitignore", CLIENT_IGNORED);
    fs::create_dir_all(case.folder().join("ssh")).expect("the stand-in's folder can be made");
    let folder = |name: &str| {
        let folder = case.folder().join("builder").join(name);
        fs::create_dir_all(&folder).expect("the builder's folder can be made");
        shown(&folder)
    };
    let folders = format!("{SLOT_FIRST}={}|{HOST}={}", folder("a"), folder("b"));
    let steps = ssh_steps(case, "ssh", &["ok"; 8]);
    let tuned = Tuned {
        extra: &["--test-key-wait-ms", "600000", "--test-lanes", "1", "--test-remote-wait-ms", "1"],
        folders: Some(&folders),
        ..Tuned::default()
    };
    let key = work_folder_key(&git(case, &["rev-parse", "--show-toplevel"]));
    let held = hold_folder_mutex(case, &key);
    let run = start(client_gate_tuned(case, "out.log", &steps, &tuned, &COMMAND));
    run.wait_for_stderr("gate: waiting for this worktree's work folder");
    (run, held)
}

#[test]
fn a_run_whose_pick_filled_since_its_decision_takes_the_other_builder_at_once() {
    let case = balance_case("shared-line-filled");
    let (run, folder) = decided(&case);
    let pid = run.id();
    let slots = hold_slots(&case, SLOT_FIRST, 0..1);
    drop(folder);
    let outcome = run.finish();
    drop(slots);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "release"], "{own:#?}");
    assert_eq!(took_on(&case, pid), [HOST], "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: waiting for a remote slot"), "{outcome:?}");
    assert!(
        has_line_once(&outcome.stderr, &format!("gate: took a remote slot on {HOST}")),
        "it says where it went, though it waited for no slot: {outcome:?}"
    );
    assert_eq!(
        release_of(&case, pid)["balanced"][0]["builder"],
        SLOT_FIRST,
        "the balanced value stays the decision's"
    );
}

/// Keeps every file the gates of `case` write in the tickets folder there until it is dropped: none can be deleted or
/// renamed, so the file a gate writes beside its ticket, before it moves it there, stays with the whole text.
fn keep_tickets(case: &Case) -> DenyEntry {
    let waiting = case.root().join("waiting");
    fs::create_dir_all(&waiting).expect("the waiting folder can be made");
    DenyEntry::new(&waiting, "(OI)(CI)(DE,DC)")
}

/// The one ticket kept in the tickets folder of `case` ([`keep_tickets`]).
fn kept_ticket(case: &Case) -> Value {
    let written: Vec<Value> = fs::read_dir(case.root().join("waiting"))
        .expect("the waiting folder lists")
        .map(|entry| fs::read_to_string(entry.expect("an entry can be read").path()).expect("the ticket can be read"))
        .map(|text| serde_json::from_str(&text).expect("the ticket is JSON"))
        .collect();
    assert_eq!(written.len(), 1, "one ticket for the whole wait: {written:#?}");
    written.into_iter().next().expect("there is one ticket")
}

/// The ticket of a run of `case` given `extra` that took a slot at once.
fn ticket_of_a_run(case: &Case, extra: &[&str]) -> Value {
    let denied = keep_tickets(case);
    let steps = shown(&stub(case, &["status 0"]));
    let outcome = finish(case.gate(&routed_words("out.log", &steps, extra, &COMMAND)));
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate: waiting for a remote slot"), "{outcome:?}");
    let ticket = kept_ticket(case);
    drop(denied);
    ticket
}

#[test]
fn a_run_s_ticket_lists_every_builder_though_each_has_room() {
    let case = balance_case("shared-line-ticket");

    let ticket = ticket_of_a_run(&case, &[]);

    assert_eq!(ticket["pool"], json!(gate_router::builder_id(SLOT_FIRST)), "{ticket}");
    assert_eq!(ticket["alsoPools"], json!(["host"]), "{ticket}");
}

#[test]
fn a_pinned_run_s_ticket_lists_its_builder_alone() {
    let case = balance_case("shared-line-pinned");

    let ticket = ticket_of_a_run(&case, &["--builder", SLOT_FIRST]);

    assert_eq!(ticket["pool"], json!(gate_router::builder_id(SLOT_FIRST)), "{ticket}");
    assert_eq!(ticket.get("alsoPools"), None, "{ticket}");
}

#[test]
fn of_two_waiting_runs_the_earlier_takes_the_first_slot_freed_on_either_builder() {
    let case = balance_case("shared-line-order");
    let go = |name: &str| case.folder().join(name);
    let (first_go, host_go, earlier_go) = (go("first-go"), go("host-go"), go("earlier-go"));
    let first = several_pool_holder(&case, "first.log", r".\tool.exe", &["--builder", SLOT_FIRST], &first_go);
    let host = several_pool_holder(&case, "host.log", r".\tool.exe", &["--builder", HOST], &host_go);
    let waiter = |log: &str, steps: &[&str]| {
        let steps = shown(&stub(&case, steps));
        let run = case.start(&routed_words(log, &steps, &["--test-remote-wait-ms", "3600000"], &COMMAND));
        run.wait_for_stderr(&format!("gate: waiting for a remote slot on {SLOT_FIRST} or {HOST} (2 busy"));
        run
    };
    let earlier = waiter("earlier.log", &[&format!("wait {}", shown(&earlier_go)), "status 0"]);
    let later = waiter("later.log", &["status 0"]);
    let (earlier_pid, later_pid) = (earlier.id(), later.id());

    let_go(&host_go);
    earlier.wait_for_journal_event("take");
    // The earlier run keeps the slot it took, so the later one gets the next to free, on the other builder.
    let_go(&first_go);
    later.wait_for_journal_event("take");
    let_go(&earlier_go);
    let ended = [first, host, earlier, later].map(|run| run.finish().code);

    assert_eq!(ended, [Some(0); 4]);
    assert_eq!(took_on(&case, earlier_pid), [HOST]);
    assert_eq!(took_on(&case, later_pid), [SLOT_FIRST]);
}

#[test]
fn a_trial_the_run_missed_by_taking_another_builder_s_slot_counts_nowhere() {
    let case = trial_case("shared-line-trial", None);
    let (run, folder) = decided(&case);
    let pid = run.id();
    // Two of the four slots of the builder on trial are left, which its trial no longer takes.
    let slots = hold_slots(&case, HOST, 0..2);
    drop(folder);
    let outcome = run.finish();
    drop(slots);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains(&format!("gate: balanced to {HOST}: ")), "{outcome:?}");
    assert!(
        outcome.stderr.contains(" free, trial ("),
        "the decision sent it there on trial: {outcome:?}"
    );
    assert_eq!(took_on(&case, pid), [SLOT_FIRST], "{outcome:?}");
    let release = release_of(&case, pid);
    assert_eq!(release["balanced"][0]["builder"], HOST, "{release}");
    assert_eq!(release["balanced"][0].get("trial"), None, "no trial is told: {release}");
    assert_eq!(counted_on(&case, HOST), [], "no failure is counted on the builder never tried");
    assert_eq!(
        counted_on(&case, SLOT_FIRST),
        [(0, 5)],
        "nor on the one that ran it, whose cold run is no sample"
    );
}

#[test]
fn a_run_whose_pick_came_to_be_held_since_its_decision_lines_up_for_both_builders() {
    let case = balance_case("shared-line-held-since");
    let (run, folder) = decided(&case);
    let pid = run.id();
    let denied = keep_tickets(&case);
    let marker = measuring(&case, SLOT_FIRST);
    drop(folder);
    let outcome = run.finish();
    drop(marker);
    let ticket = kept_ticket(&case);
    drop(denied);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(ticket["pool"], json!(gate_router::builder_id(SLOT_FIRST)), "{ticket}");
    assert_eq!(ticket["alsoPools"], json!(["host"]), "{ticket}");
    let own = own(&case, pid);
    assert_eq!(names(&own), ["queue", "take", "release"], "no fallback: {own:#?}");
    assert_eq!(took_on(&case, pid), [HOST], "{outcome:?}");
    let passes = format!("gate: not trying {SLOT_FIRST}: held for a measuring run of measured");
    assert!(!outcome.stderr.contains(&passes), "{outcome:?}");
    assert!(has_line_once(&log_texts(&case.folder().join("out.log")), &passes), "{outcome:?}");
}

#[test]
fn a_run_behind_a_hold_and_a_full_pool_takes_the_held_builder_once_its_hold_ends_first() {
    let case = balance_case("shared-line-hold-ends");
    let host_go = case.folder().join("host-go");
    let host = several_pool_holder(&case, "host.log", r".\tool.exe", &["--builder", HOST], &host_go);
    let marker = measuring(&case, SLOT_FIRST);
    let steps = shown(&stub(&case, &["status 0"]));
    let extra = ["--test-remote-wait-ms", "3600000", "--test-poll-ms", "20"];
    let run = case.start(&routed_words("out.log", &steps, &extra, &COMMAND));
    let pid = run.id();
    run.wait_for_stderr(&format!("gate: waiting for a remote slot on {SLOT_FIRST} or {HOST} (1 busy"));
    drop(marker);
    let outcome = run.finish();
    let_go(&host_go);
    assert_eq!(host.finish().code, Some(0));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(names(&own(&case, pid)), ["queue", "take", "release"], "{outcome:?}");
    assert_eq!(took_on(&case, pid), [SLOT_FIRST], "{outcome:?}");
}

#[test]
fn a_run_that_starts_while_its_first_builder_is_held_is_balanced_to_the_other() {
    let case = balance_case("shared-line-held-start");
    let marker = measuring(&case, SLOT_FIRST);
    let steps = shown(&stub(&case, &["status 0"]));
    let run = case.start(&routed_words("out.log", &steps, &[], &COMMAND));
    let pid = run.id();
    let outcome = run.finish();
    drop(marker);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(names(&own(&case, pid)), ["queue", "take", "release"], "{outcome:?}");
    assert_eq!(took_on(&case, pid), [HOST], "{outcome:?}");
    assert_eq!(release_of(&case, pid)["balanced"][0]["builder"], HOST, "{outcome:?}");
    assert!(!outcome.stderr.contains("held for a measuring run"), "{outcome:?}");
}
