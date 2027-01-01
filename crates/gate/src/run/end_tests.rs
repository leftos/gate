//! Tests of the passes that end what a command left in its job.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::io;
use std::time::Duration;

use jiff::Timestamp;
use proc_table::{ProcessInfo, ProcessTree};

use gate_state::{KernelObject, StateRoot};

use super::END_PASSES;
use super::ending::{ByStart, EndPass, Endable, Origin, by_start, end_and_wait, end_found, in_passes, job_under_roots, opened_member, spared_gates};
use crate::escaped::EMPTY_SNAPSHOT;

/// `ERROR_ACCESS_DENIED`, as a refused terminate reports it.
const ACCESS_DENIED: i32 = 5;

/// A process a pass ends, which records each call made to it in `calls`: it refuses the terminate when `refuses`,
/// and its waits see it ended from the `ends_at`th one on, never when `None`.
struct Fake<'a> {
    pid: u32,
    refuses: bool,
    ends_at: Option<usize>,
    waits: Cell<usize>,
    calls: &'a RefCell<Vec<String>>,
}

impl Endable for Fake<'_> {
    fn terminate(&self, _status: u32) -> io::Result<()> {
        self.calls.borrow_mut().push(format!("terminate {}", self.pid));
        if self.refuses {
            Err(io::Error::from_raw_os_error(ACCESS_DENIED))
        } else {
            Ok(())
        }
    }

    fn wait(&self, _timeout: Duration) -> io::Result<bool> {
        self.calls.borrow_mut().push(format!("wait {}", self.pid));
        self.waits.set(self.waits.get() + 1);
        Ok(self.ends_at.is_some_and(|ends_at| ends_at <= self.waits.get()))
    }
}

fn at(second: i64) -> Timestamp {
    Timestamp::from_second(1_791_900_000 + second).expect("a test timestamp is in range")
}

fn listed(pid: u32, parent_pid: u32, name: &str) -> ProcessInfo {
    ProcessInfo {
        pid,
        parent_pid,
        name: name.to_owned(),
        command_line: None,
        created: Some(at(i64::from(pid))),
    }
}

#[expect(clippy::unnecessary_wraps, reason = "every pass a case fakes is one that ran")]
fn pass(left: usize, problems: &[&str]) -> Result<EndPass, String> {
    Ok(EndPass {
        left,
        going: false,
        problems: problems.iter().map(|&problem| problem.to_owned()).collect(),
    })
}

#[test]
fn an_empty_snapshot_spares_nothing_and_ends_nothing() {
    let mut problems = Vec::new();

    let spared = spared_gates(&[2, 3], &ProcessTree::new(Vec::new()), |_| Ok(None), &mut problems);

    assert_eq!(
        spared,
        Err(EMPTY_SNAPSHOT.to_owned()),
        "a pass with no snapshot fails before it ends anything"
    );
}

#[test]
fn a_gate_is_spared_with_what_runs_under_it_and_in_its_job() {
    let tree = ProcessTree::new(vec![
        listed(1, 0, "fake-tool.exe"),
        listed(2, 1, "gate.exe"),
        listed(3, 2, "fake-tool.exe"),
        listed(4, 1, "VBCSCompiler.exe"),
    ]);
    let mut problems = Vec::new();

    let spared = spared_gates(&[2, 3, 4, 9], &tree, |gate| Ok((gate == 2).then(|| vec![3, 9])), &mut problems);

    assert_eq!(
        spared,
        Ok(HashSet::from([2, 3, 9])),
        "the gate, its child, and its job's orphan; not the server"
    );
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn a_gate_s_launcher_in_the_job_is_spared_with_it() {
    let tree = ProcessTree::new(vec![
        listed(1, 0, "fake-tool.exe"),
        listed(2, 1, "cmd.exe"),
        listed(3, 2, "gate.exe"),
        listed(4, 1, "fake-tool.exe"),
    ]);
    let mut problems = Vec::new();

    let spared = spared_gates(&[2, 3, 4], &tree, |_| Ok(None), &mut problems);

    assert_eq!(
        spared,
        Ok(HashSet::from([2, 3])),
        "the gate and its launcher in the job; not the command outside the job above them, nor the sibling leftover"
    );
    assert!(problems.is_empty(), "{problems:?}");
}

/// What [`job_under_roots`] finds for the gate 7 under `root` among `jobs`, each a job name with the processes in
/// it, or `None` for a name another object holds, which fails to open; and the names it looked up, in order.
fn looked_up(root: &StateRoot, jobs: &[(&str, Option<Vec<u32>>)]) -> (Result<Option<Vec<u32>>, String>, Vec<String>) {
    let looked = RefCell::new(Vec::new());
    let found = job_under_roots(root, 7, |name| {
        looked.borrow_mut().push(name.to_owned());
        match jobs.iter().find(|(held, _)| *held == name) {
            None => Ok(None),
            Some((_, Some(inside))) => Ok(Some(inside.clone())),
            Some((_, None)) => Err(io::Error::other("the name is held by another object")),
        }
    });
    (found.map_err(|error| error.to_string()), looked.into_inner())
}

#[test]
fn a_spared_gate_s_job_is_found_under_the_default_root() {
    let default_path = r"C:\Users\me\AppData\Local\gate\v1";
    let custom = StateRoot::new(r"D:\state", Some(default_path));
    let default = StateRoot::new(default_path, Some(default_path));
    let own = custom.object_name(KernelObject::Job { gate_pid: 7 });
    let under_default = r"Local\gate-job-7";

    assert_eq!(
        looked_up(&custom, &[(under_default, Some(vec![8]))]),
        (Ok(Some(vec![8])), vec![own.clone(), under_default.to_owned()]),
        "a nested gate under the default root has its job found"
    );
    assert_eq!(
        looked_up(&default, &[]),
        (Ok(None), vec![under_default.to_owned()]),
        "an ender under the default root looks once"
    );
    assert_eq!(
        looked_up(&custom, &[(&own, Some(vec![9])), (under_default, Some(vec![8]))]),
        (Ok(Some(vec![9])), vec![own.clone()]),
        "a job found under the ender's root is not looked for again"
    );
    assert_eq!(
        looked_up(&custom, &[(&own, None)]),
        (Err("the name is held by another object".to_owned()), vec![own.clone()]),
        "a failure under the ender's root is said, and the default root is not looked at"
    );
}

#[test]
fn a_console_host_in_the_job_is_never_ended() {
    let tree = ProcessTree::new(vec![
        listed(1, 0, "fake-tool.exe"),
        listed(2, 1, "ConHost.exe"),
        listed(3, 1, "conhost.exe"),
        listed(4, 1, "VBCSCompiler.exe"),
    ]);
    let mut problems = Vec::new();

    let spared = spared_gates(
        &[2, 3, 4],
        &tree,
        |pid| Err(io::Error::other(format!("the job of {pid} was looked for"))),
        &mut problems,
    );

    assert_eq!(spared, Ok(HashSet::from([2, 3])), "each console host, in any letter case; not the server");
    assert!(
        problems.is_empty(),
        "a console host is no gate, so no job of its own is looked for: {problems:?}"
    );
}

#[test]
fn a_console_host_name_is_compared_ascii_case_insensitively() {
    let tree = ProcessTree::new(vec![
        listed(1, 0, "fake-tool.exe"),
        listed(2, 1, "CONHOST.EXE"),
        listed(3, 1, "conho\u{17F}t.exe"),
        listed(4, 1, "GATE.EXE"),
    ]);
    let mut problems = Vec::new();

    let spared = spared_gates(&[2, 3, 4], &tree, |_| Ok(None), &mut problems);

    assert_eq!(
        spared,
        Ok(HashSet::from([2, 4])),
        "the console host and the gate in ASCII capitals; not a long s standing in for an s"
    );
}

#[test]
fn a_refused_terminate_does_not_delay_the_others() {
    let calls = RefCell::new(Vec::new());
    let fake = |pid, refuses, ends: bool| Fake {
        pid,
        refuses,
        ends_at: ends.then_some(1),
        waits: Cell::new(0),
        calls: &calls,
    };
    let doomed = vec![(7, fake(7, true, false)), (8, fake(8, false, true)), (9, fake(9, true, true))];
    let mut problems = Vec::new();

    end_and_wait(doomed, Vec::new(), &mut problems);

    assert_eq!(
        calls.into_inner(),
        ["terminate 7", "terminate 8", "terminate 9", "wait 7", "wait 8", "wait 9"],
        "every member is terminated before any is waited for"
    );
    assert_eq!(problems.len(), 1, "only the refusal of one still running is a problem: {problems:?}");
    assert!(
        problems.first().is_some_and(|problem| problem.starts_with("TerminateProcess(7) failed")),
        "{problems:?}"
    );
}

/// What the run's end says of a job whose members its pass `n`, counted from 1, lists as `listing(n)`, each refusing that
/// pass's terminate when `refuses(n)` and seen to end by the wait for it `ends_at(pid)` counts to, never when `None`; the
/// calls made to its members, in order; and how many times the job was listed.
fn said_of_members(
    listing: impl Fn(usize) -> Vec<u32>,
    refuses: impl Fn(usize) -> bool,
    ends_at: impl Fn(u32) -> Option<usize>,
) -> (Option<String>, Vec<String>, usize) {
    let calls = RefCell::new(Vec::new());
    let mut terminated = Vec::new();
    let mut number = 0;
    let said = in_passes(|ending| {
        number += 1;
        end_found(&listing(number), &mut terminated, ending, |unended, _| {
            let opened = |&pid: &u32| {
                let process = Fake {
                    pid,
                    refuses: refuses(number),
                    ends_at: ends_at(pid),
                    waits: Cell::new(0),
                    calls: &calls,
                };
                (pid, process)
            };
            Ok(ByStart {
                ended: unended.iter().map(opened).collect(),
                passed_over: 0,
            })
        })
    });
    (said, calls.take(), number)
}

#[test]
fn a_terminated_process_still_going_away_is_not_left() {
    let (said, calls, listings) = said_of_members(|_| vec![7], |_| false, |_| None);

    let mut expected = vec!["terminate 7"];
    expected.extend(["wait 7"; END_PASSES]);
    assert_eq!(said, None, "its terminate was accepted, so it is going, however long that takes");
    assert_eq!(calls, expected, "it is terminated once, and waited for in each ending pass");
    assert_eq!(listings, END_PASSES + 1, "every ending pass, and the counting one");
}

#[test]
fn a_child_a_dying_process_starts_late_is_ended() {
    let (said, calls, listings) = said_of_members(
        |number| if number < 3 { vec![7] } else { vec![7, 8] },
        |_| false,
        |pid| (pid == 8).then_some(1),
    );

    assert_eq!(said, None, "both were terminated");
    assert_eq!(
        calls,
        ["terminate 7", "wait 7", "wait 7", "terminate 8", "wait 8", "wait 7", "wait 7", "wait 7"],
        "the third pass ends the child, and each pass waits for the process still going"
    );
    assert_eq!(listings, END_PASSES + 1);
}

#[test]
fn the_passes_stop_once_a_dying_process_has_ended() {
    let ending_at_the_third_wait = |listing: fn(usize) -> Vec<u32>| said_of_members(listing, |_| false, |_| Some(3));
    let expected = (None, ["terminate 7", "wait 7", "wait 7", "wait 7"].map(str::to_owned).to_vec(), 4);

    let gone = ending_at_the_third_wait(|number| if number <= 3 { vec![7] } else { vec![] });
    let listed_after_its_end = ending_at_the_third_wait(|_| vec![7]);

    assert_eq!(gone, expected, "the listing after its end is the last");
    assert_eq!(
        listed_after_its_end, expected,
        "a process seen to end is not waited for while the list still names it"
    );
}

#[test]
fn a_process_whose_terminate_is_refused_is_still_left() {
    let (lasting, calls, _) = said_of_members(|_| vec![7], |_| true, |_| None);
    let (accepted_by_the_last, ..) = said_of_members(|_| vec![7], |number| number < END_PASSES, |_| None);

    assert!(
        lasting.as_ref().is_some_and(|said| said.starts_with(&format!(
            "1 of its processes still ran after {END_PASSES} passes; first: TerminateProcess(7) failed"
        ))),
        "{lasting:?}"
    );
    assert_eq!(calls, ["terminate 7", "wait 7"].repeat(END_PASSES), "every ending pass tries again");
    assert_eq!(
        accepted_by_the_last, None,
        "one the last ending pass terminated is not counted by the counting pass"
    );
}

#[test]
fn a_child_found_beside_a_dying_process_is_ended_by_the_next_pass() {
    let (said, calls, listings) = said_of_members(|number| if number == 1 { vec![7] } else { vec![7, 8] }, |_| false, |_| None);

    let mut expected = vec!["terminate 7", "wait 7", "terminate 8", "wait 8", "wait 7"];
    expected.extend(["wait 7", "wait 8"].repeat(END_PASSES - 2));
    assert_eq!(said, None, "both were terminated");
    assert_eq!(calls, expected, "the second pass ends the child alone, and waits for both");
    assert_eq!(listings, END_PASSES + 1);
}

/// The member `pid` whose own handle reads its start as second `second` and its parent as `parent`.
fn member(pid: u32, second: i64, parent: u32) -> ((u32, ()), Origin) {
    ((pid, ()), Origin { start: at(second), parent })
}

#[test]
fn a_member_the_listing_lacks_is_passed_over() {
    let tree = ProcessTree::new(vec![listed(2, 0, "fake-tool.exe"), listed(3, 0, "fake-tool.exe")]);
    let starts = vec![member(2, 2, 0), member(3, 3, 0), member(4, 21, 0)];

    let found = by_start(starts, &tree);

    assert_eq!(found.ended, [(2, ()), (3, ())], "a pid the snapshot does not list is left running");
    assert_eq!(found.passed_over, 1);
}

#[test]
fn a_member_whose_start_differs_from_the_listing_is_passed_over() {
    let mut unread = listed(4, 0, "fake-tool.exe");
    unread.created = None;
    let tree = ProcessTree::new(vec![listed(2, 0, "fake-tool.exe"), listed(3, 0, "fake-tool.exe"), unread]);
    let starts = vec![member(2, 2, 0), member(3, 20, 0), member(4, 4, 0)];

    let found = by_start(starts, &tree);

    assert_eq!(
        found.ended,
        [(2, ())],
        "a pid taken in the snapshot's tick by a process with another start is left running, as is one whose listed \
         start is unknown"
    );
    assert_eq!(found.passed_over, 2);
}

#[test]
fn a_member_whose_parent_differs_from_the_listing_is_passed_over() {
    let tree = ProcessTree::new(vec![listed(2, 1, "fake-tool.exe"), listed(3, 1, "fake-tool.exe")]);
    let starts = vec![member(2, 2, 1), member(3, 3, 9)];

    let found = by_start(starts, &tree);

    assert_eq!(
        found.ended,
        [(2, ())],
        "a pid taken by a process with the listed start but another parent is left running"
    );
    assert_eq!(found.passed_over, 1);
}

#[test]
fn a_pass_that_passes_over_a_new_member_is_followed_by_another() {
    let calls = RefCell::new(Vec::new());
    let tree = ProcessTree::new(vec![listed(2, 0, "fake-tool.exe")]);
    let mut listings = [vec![member(4, 21, 0)], vec![]].into_iter();

    let said = in_passes(|ending| {
        calls.borrow_mut().push(ending);
        let found = by_start(listings.next().expect("no more passes than planned"), &tree);
        pass(found.left(), &[])
    });

    assert_eq!(said, None, "the next pass found nothing left");
    assert_eq!(
        calls.into_inner(),
        [true, true],
        "a pass that only passed over a new member is followed by another"
    );
}

#[test]
fn passes_at_the_cap_say_the_first_problem_with_the_count() {
    let said = in_passes(|_| pass(3, &["OpenProcess(7) failed", "OpenProcess(8) failed"]));

    assert_eq!(
        said,
        Some(format!(
            "3 of its processes still ran after {END_PASSES} passes; first: OpenProcess(7) failed"
        ))
    );
}

#[test]
fn passes_go_on_while_each_finds_something_left_to_end() {
    let calls = RefCell::new(Vec::new());
    let mut left = [2, 1, 0].into_iter();

    let said = in_passes(|ending| {
        calls.borrow_mut().push(ending);
        pass(left.next().expect("no more passes than planned"), &[])
    });

    assert_eq!(said, None, "everything went, so nothing is said");
    assert_eq!(calls.into_inner(), [true, true, true]);
}

#[test]
fn passes_stop_at_the_cap_and_say_how_many_processes_are_left() {
    let calls = RefCell::new(Vec::new());

    let said = in_passes(|ending| {
        calls.borrow_mut().push(ending);
        pass(3, &[])
    });

    assert_eq!(said, Some(format!("3 of its processes still ran after {END_PASSES} passes")));
    let mut expected = vec![true; END_PASSES];
    expected.push(false);
    assert_eq!(calls.into_inner(), expected, "five passes end, the last only counts");
}

#[test]
fn a_pass_that_cannot_run_or_end_a_process_is_said_once() {
    let failed = in_passes(|_| Err::<EndPass, _>("the snapshot failed".to_owned()));
    let mut passes = [pass(1, &[]), pass(0, &["OpenProcess(7) failed", "OpenProcess(8) failed"])].into_iter();
    let unopened = in_passes(|_| passes.next().expect("two passes"));

    assert_eq!(failed, Some("the snapshot failed".to_owned()));
    assert_eq!(unopened, Some("OpenProcess(7) failed".to_owned()), "the first problem, once");
}

#[test]
fn a_refused_terminate_that_lasts_to_the_cap_is_said_with_the_count() {
    let refusing = |ending: bool| {
        let refused: &[&str] = if ending { &["TerminateProcess(7) failed"] } else { &[] };
        pass(1, refused)
    };
    let mut left = [1; END_PASSES].into_iter().chain([0]);

    let lasting = in_passes(refusing);
    let gone_by_the_count = in_passes(|ending| {
        refusing(ending).map(|found| EndPass {
            left: left.next().expect("no more passes than planned"),
            ..found
        })
    });

    assert_eq!(
        lasting,
        Some(format!(
            "1 of its processes still ran after {END_PASSES} passes; first: TerminateProcess(7) failed"
        )),
        "the last ending pass's refusal, which only an ending pass can meet, is said with the count"
    );
    assert_eq!(gone_by_the_count, None, "a refused process gone by the counting pass is not said");
}

#[test]
fn a_problem_of_an_earlier_pass_is_not_said_when_the_last_pass_found_none() {
    let mut passes = [pass(1, &["OpenProcess(7) failed"]), pass(0, &[])].into_iter();

    let said = in_passes(|_| passes.next().expect("two passes"));

    assert_eq!(said, None, "the process the first pass could not open had gone by the last");
}

#[test]
#[expect(clippy::expect_used, reason = "a test that cannot make its job or start its member must fail loudly")]
fn a_member_that_has_exited_is_not_opened_to_be_ended() {
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot is set"));
    let launch = gate_win32::Launch {
        application: system.join(r"System32\cmd.exe"),
        command_line: "cmd.exe /d /c exit 0".encode_utf16().collect(),
        directory: system,
        environment: gate_win32::EnvironmentBlock::new(std::env::vars_os()).expect("the block is built"),
        output: gate_win32::LaunchOutput::Piped,
        priority: None,
    };
    // Kill-on-close, so a failing case leaves nothing in it running.
    let job = gate_win32::Job::anonymous_kill_on_close().expect("the job is created");
    let running = launch
        .start_suspended()
        .expect("the member starts")
        .assign_and_resume(&job)
        .expect("the member is put in the job and resumed");
    // A hang guard, not a bound the case asserts on.
    assert_eq!(running.wait(Duration::from_secs(600)).expect("the member is waited for"), Some(0));

    // `running` holds the member's handle, as the gate holds its command's, so it still opens and still shows in the
    // job: the job's list names such a member for a while after its handle is signalled, longer than the run end's
    // passes on a busy machine.
    let opened = opened_member(&job, running.pid());

    assert!(
        matches!(opened, Ok(None)),
        "an exited member is nothing to end: {:?}",
        opened.map(|process| process.is_some())
    );
}
