//! Installs of one worktree's outputs: two that would overlap, one killed before or during its moves and what the runs
//! after it do, and one whose outputs another run changes meanwhile.

use std::fs;
use std::time::Duration;

use gate_state::v1::{OutputsFrom, Unfinished, outputs_from_path, write_outputs_from};
use gate_state::{KernelObject, StateRoot, key_hash};
use gate_win32::{AcquireError, NamedMutex, OwnedMutexGuard};
use serde_json::{Value, json};

use crate::remote_client::{
    BIN, COMPILING_DOTNET, DROPPED_NO_BUILD_LINE, HOST, NO_BUILD_RELEASE_TEST, PATIENT, PC_SDKS_ANSWERING, SENT_TEST, Tuned, base_key,
    build_not_sent, built_here_record, client_gate_tuned, data_glob_case, dotnet_gate, dotnet_here, held_run, last_request, outputs_case,
    outputs_from, park_reached, pending_marker, plant_outputs_from, sent_build_case, two_projects_case, worktree_text, worktree_waiting,
    wrapped_dotnet, write, write_remote_json,
};
use crate::support::{Case, Go, Outcome, Running, assert_in_order, calls, finish, shown, ssh_steps, start};

/// Two runs whose `--no-build` was dropped, in two work folders of one worktree, each bring two data files back. Both are
/// past their snapshots before either installs, so the one line of a wait for the worktree is the second's install's.
#[test]
fn two_installs_of_one_worktree_never_overlap() {
    let case = data_glob_case("client-installs-apart");
    let (first_go, second_go) = (Go(case.folder().join("ssh").join("go-1")), Go(case.folder().join("ssh").join("go-2")));
    let park = Go(case.folder().join("ssh").join("park"));
    let parked = format!("install-moved:{}", shown(park.path()));
    let first_steps = ssh_steps(&case, "first", &["ok", &format!("hold {}", shown(first_go.path())), "ok"]);
    let second_steps = ssh_steps(&case, "second", &["ok", &format!("hold {}", shown(second_go.path())), "ok"]);
    let first_tuned = Tuned {
        extra: &[&PATIENT[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let second_tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let first_words = ["write", r".tmp\a1.jsonl", "a1", "write", r".tmp\a2.jsonl", "a2"];
    let second_words = ["write", r".tmp\b1.jsonl", "b1", "write", r".tmp\b2.jsonl", "b2"];
    let first_command = wrapped_dotnet(&first_words, &NO_BUILD_RELEASE_TEST);
    let second_command = wrapped_dotnet(&second_words, &NO_BUILD_RELEASE_TEST);

    let first = start(client_gate_tuned(&case, "first.log", &first_steps, &first_tuned, &first_command));
    first.wait_until("the first run's run call", || calls(&first_steps).len() == 2);
    let second = start(client_gate_tuned(&case, "second.log", &second_steps, &second_tuned, &second_command));
    second.wait_until("the second run's run call", || calls(&second_steps).len() == 2);
    fs::write(first_go.path(), "").expect("the go file can be made");
    first.wait_until("the first install's first move", || park_reached(&park).exists());
    fs::write(second_go.path(), "").expect("the go file can be made");
    second.wait_for_stderr(&worktree_waiting(&case));
    fs::write(park.path(), "").expect("the go file can be made");
    let (first, second) = (first.finish(), second.finish());

    assert_eq!((first.code, second.code), (Some(0), Some(0)), "{first:?}\n{second:?}");
    assert_in_order(&second.stderr, &["gate: installing outputs", &worktree_waiting(&case)]);
    let record = gate_state::v1::outputs_installed_path(&case.root(), &base_key(&case));
    let text = fs::read_to_string(&record).expect("the installed record is there");
    let record: Value = serde_json::from_str(&text).expect("the installed record is JSON");
    let paths: Vec<&String> = record["files"].as_object().expect("the record holds files").keys().collect();
    assert_eq!(paths, [".tmp/a1.jsonl", ".tmp/a2.jsonl", ".tmp/b1.jsonl", ".tmp/b2.jsonl"], "{text}");
}

/// A run killed after its install moved one of two files leaves the installed record naming both as being moved, so no
/// moved file is left undescribed; a later run installs whole and leaves no such key.
#[test]
fn a_killed_install_s_moved_files_are_named_in_the_installed_record() {
    let case = data_glob_case("client-install-killed");
    let park = Go(case.folder().join("ssh").join("park"));
    let parked = format!("install-moved:{}", shown(park.path()));
    let words = ["write", r".tmp\a1.jsonl", "a1", "write", r".tmp\a2.jsonl", "a2"];
    let command = wrapped_dotnet(&words, &NO_BUILD_RELEASE_TEST);
    let first_steps = ssh_steps(&case, "first", &["ok"; 4]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let record = gate_state::v1::outputs_installed_path(&case.root(), &base_key(&case));
    let read = || -> Value {
        let text = fs::read_to_string(&record).expect("the installed record is there");
        serde_json::from_str(&text).expect("the installed record is JSON")
    };
    let keys = |value: &Value| -> Vec<String> { value.as_object().map_or_default(|map| map.keys().cloned().collect()) };
    let both = [".tmp/a1.jsonl", ".tmp/a2.jsonl"];

    let first = start(client_gate_tuned(&case, "first.log", &first_steps, &tuned, &command));
    first.wait_until("the install's first move", || park_reached(&park).exists());
    let killed = first.kill();

    let value = read();
    assert_eq!(keys(&value["moving"]), both, "{value}\n{killed:?}");

    let second_steps = ssh_steps(&case, "second", &["ok"; 4]);
    let second_tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let second = finish(client_gate_tuned(&case, "second.log", &second_steps, &second_tuned, &command));

    assert_eq!(second.code, Some(0), "{second:?}");
    let value = read();
    assert_eq!(keys(&value["files"]), both, "{value}\n{second:?}");
    assert!(value.get("moving").is_none(), "{value}");
}

/// How long the test waits for the worktree's records lock, which a run holds for one read and write: a hang guard.
const HANG_GUARD: Duration = Duration::from_secs(60);

/// The records lock of the case's worktree, which a run or a build here holds for its records.
fn records_lock(case: &Case) -> NamedMutex {
    let hash = key_hash(&base_key(case));
    let name = StateRoot::new(&shown(&case.root()), None).object_name(KernelObject::Records { hash });
    NamedMutex::open(&name).expect("the records lock opens")
}

/// The records lock of the case's worktree, held as a run or a build here holds it.
fn hold_records(case: &Case) -> OwnedMutexGuard {
    records_lock(case).acquire_owned(HANG_GUARD).expect("the records lock is free")
}

/// A run whose box packs nothing, in whose call another changes the record of the worktree's outputs and, for `added`,
/// adds that output file: its outcome, and the other's record.
fn packs_nothing_once_the_record_moved(case: &Case, added: Option<&str>) -> (Outcome, OutputsFrom) {
    let go = Go(case.folder().join("ssh").join("go"));
    let (run, _) = held_run(case, "first", &go);
    let moved = OutputsFrom {
        id: "1".repeat(32),
        whole: None,
        mixed: Vec::new(),
    };
    if let Some(added) = added {
        write(case, added, "another's");
    }
    let records = hold_records(case);
    write_outputs_from(&outputs_from_path(&case.root(), &base_key(case)), &moved).expect("the record can be written");
    drop(records);
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "{outcome:?}");
    (outcome, moved)
}

/// Another run or a build here adds an output while a run is in its call, and gives the record a new id: the run, whose box
/// packs nothing, claims no whole set over that record and leaves its marker for the next run.
#[test]
fn a_run_that_packs_nothing_claims_nothing_once_another_added_an_output_during_its_call() {
    let case = outputs_case("client-claim-moved", &BIN);

    let (outcome, moved) = packs_nothing_once_the_record_moved(&case, Some(r"bin\other.txt"));

    assert_eq!(outputs_from(&case), Some(moved), "the other's record stands: {outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
}

/// The record's id alone is no change of an output: a run whose box packs nothing finds every output as its manifest had it
/// and claims the whole set under that id.
#[test]
fn a_run_that_packs_nothing_claims_the_outputs_it_finds_unchanged_once_the_record_moved() {
    let case = outputs_case("client-claim-moved-clean", &BIN);

    let (outcome, moved) = packs_nothing_once_the_record_moved(&case, None);

    let record = outputs_from(&case).expect("the record stands");
    assert_eq!(record.id, moved.id, "{outcome:?}");
    assert_eq!(record.whole.map(|whole| whole.folder), Some(base_key(&case)), "{outcome:?}");
    assert!(!pending_marker(&case).exists(), "the claim clears the marker: {outcome:?}");
}

/// The routed run of `command` in `case`, logging to `{name}.log`, killed once its install is opened, before its first
/// file moves.
fn killed_once_opened(case: &Case, name: &str, command: &[&str]) {
    killed_at(case, name, "install-opened", command);
}

/// The routed run of `command` in `case`, logging to `{name}.log`, killed once its install is at `point`.
fn killed_at(case: &Case, name: &str, point: &str, command: &[&str]) {
    let park = Go(case.folder().join("ssh").join(format!("park-{name}")));
    let parked = format!("{point}:{}", shown(park.path()));
    let steps = ssh_steps(case, name, &["ok"; 4]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &PC_SDKS_ANSWERING, &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let run = start(client_gate_tuned(case, &format!("{name}.log"), &steps, &tuned, command));
    run.wait_until("the parked install", || park_reached(&park).exists());
    run.kill();
}

/// Whether the passing routed run of `command` in `case`, logging to `{name}.log`, asked for every output that differs
/// from the PC's.
fn sends_full(case: &Case, name: &str, command: &[&str]) -> bool {
    // The run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(case, name, &["ok", &fed, "ok", "ok"]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &PC_SDKS_ANSWERING].concat(),
        ..Tuned::default()
    };
    let outcome = finish(client_gate_tuned(case, &format!("{name}.log"), &steps, &tuned, command));
    assert_eq!(outcome.code, Some(0), "{name}: {outcome:?}");
    let request = last_request(&steps);
    request["OutputsFull"].as_bool().expect("the request says whether it is full")
}

/// The work folder of the whole set the case's record names, and what each unfinished install of it built.
fn recorded(case: &Case) -> (Option<String>, Vec<String>) {
    let record = outputs_from(case).expect("the runs left a record");
    let built = record.mixed.into_iter().map(|entry| entry.build).collect();
    (record.whole.map(|whole| whole.folder), built)
}

/// A gate killed as its install is about to move its first file leaves a record that names no whole set and the install as
/// unfinished, with every file still the old one: no file moves while the record vouches for the bins.
#[test]
fn an_install_is_opened_in_the_record_before_its_first_move() {
    let case = outputs_case("client-install-opened", &BIN);
    write(&case, r"bin\a.txt", "old");
    plant_outputs_from(&case, HOST);
    let command = [r".\tool.exe", "write", r"bin\a.txt", "new", "write", r"bin\b.txt", "new"];

    killed_once_opened(&case, "first", &command);

    let record = outputs_from(&case).expect("the run left a record");
    assert_eq!(record.whole, None, "{record:?}");
    let entries: Vec<(&str, &str)> = record.mixed.iter().map(|entry| (entry.host.as_str(), entry.id.as_str())).collect();
    assert_eq!(entries, [(HOST, record.id.as_str())], "{record:?}");
    assert_eq!(worktree_text(&case, r"bin\a.txt"), "old", "no file moved yet");
    assert!(!case.folder().join(r"bin\b.txt").exists(), "no file moved yet");
    assert!(pending_marker(&case).exists(), "the next run asks for every output");
}

/// The same build again makes a killed install good: it asks for every output and claims the whole set, the install's entry
/// and the marker gone, and the run after it asks for what changed alone.
#[test]
fn the_same_build_again_heals_a_killed_install() {
    let case = outputs_case("client-install-healed", &BIN);
    let command = [r".\tool.exe", "write", r"bin\new.txt", "built"];
    killed_once_opened(&case, "first", &command);
    let (whole, unfinished) = recorded(&case);
    assert_eq!((whole, unfinished.len()), (None, 1), "the killed install is named");

    assert!(sends_full(&case, "second", &command), "the build after the kill asks for every output");

    assert_eq!(recorded(&case), (Some(base_key(&case)), Vec::new()));
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built");
    assert!(!pending_marker(&case).exists(), "the claim clears the marker");
    assert!(!sends_full(&case, "third", &command), "nothing is left to ask for");
}

/// A whole pull of another project claims the worktree's outputs and clears the marker, yet the killed install's entry
/// stands, so the next build of its own project still asks for every output.
#[test]
fn a_build_of_another_project_leaves_a_killed_install_unfinished() {
    let case = two_projects_case("client-install-other-project");
    let build = |project: &'static str| [r".\dotnet.cmd", "build", project, "-c", "Release"];
    let (a, b) = (build(r"A\A.csproj"), build(r"B\B.csproj"));
    killed_once_opened(&case, "killed", &a);
    assert_eq!(recorded(&case), (None, vec!["project a".to_owned()]));

    sends_full(&case, "other", &b);

    assert_eq!(recorded(&case), (Some(base_key(&case)), vec!["project a".to_owned()]));
    assert!(!pending_marker(&case).exists(), "the pull of B is whole");
    assert!(
        sends_full(&case, "again", &a),
        "the entry alone makes the build of A ask for every output"
    );
    assert_eq!(recorded(&case), (Some(base_key(&case)), Vec::new()));
}

/// A run in a later work folder installs data while the worktree's own run is in its call: that run's install, complete as
/// it is, claims no whole set over outputs it did not read, and leaves its marker.
#[test]
fn an_install_claims_nothing_once_another_installed_during_its_call() {
    let case = data_glob_case("client-install-claim-raced");
    let go = Go(case.folder().join("ssh").join("go"));
    let base_steps = ssh_steps(&case, "base", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let builds = [r".\tool.exe", "write", r"bin\new.txt", "built"];
    let base = start(client_gate_tuned(&case, "base.log", &base_steps, &tuned, &builds));
    base.wait_until("the base run's run call", || calls(&base_steps).len() == 2);
    let data = wrapped_dotnet(&["write", r".tmp\b1.jsonl", "b1"], &NO_BUILD_RELEASE_TEST);
    let later_steps = ssh_steps(&case, "later", &["ok"; 4]);

    let later = finish(client_gate_tuned(&case, "later.log", &later_steps, &tuned, &data));
    fs::write(go.path(), "").expect("the go file can be made");
    let base = base.finish();

    assert_eq!((base.code, later.code), (Some(0), Some(0)), "{base:?}\n{later:?}");
    assert_eq!(worktree_text(&case, r".tmp\b1.jsonl"), "b1", "{later:?}");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "{base:?}");
    assert_eq!(recorded(&case), (None, Vec::new()), "{base:?}\n{later:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {base:?}");
}

/// A run of `case` logging to `{name}.log` whose dropped `--no-build` gives it a work folder of its own, whose command makes
/// the `writes` and whose run call holds until the case writes `go`: started, and seen at its run call, which is past its
/// snapshot.
fn held_data_run(case: &Case, name: &str, go: &Go, writes: &[&str]) -> Running {
    let steps = ssh_steps(case, name, &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let command = wrapped_dotnet(writes, &NO_BUILD_RELEASE_TEST);
    let run = start(client_gate_tuned(case, &format!("{name}.log"), &steps, &tuned, &command));
    run.wait_until("the held run's run call", || calls(&steps).len() == 2);
    run
}

/// Two runs held at once in `case`, the `earlier` past its snapshot before the `later` starts, both writing `.tmp/x.jsonl`
/// with their own name as its text, and the earlier a file of its own: each with the go file that lets it install.
fn two_runs_of_one_file(case: &Case) -> [(Running, Go); 2] {
    let [earlier_go, later_go] = ["earlier", "later"].map(|name| Go(case.folder().join("ssh").join(format!("go-{name}"))));
    let writes = ["write", r".tmp\x.jsonl", "earlier", "write", r".tmp\own.jsonl", "own"];
    let earlier = held_data_run(case, "earlier", &earlier_go, &writes);
    let later = held_data_run(case, "later", &later_go, &["write", r".tmp\x.jsonl", "later"]);
    [(earlier, earlier_go), (later, later_go)]
}

/// The outcome of `run`, let install by its `go`.
fn installed((run, go): (Running, Go)) -> Outcome {
    fs::write(go.path(), "").expect("the go file can be made");
    run.finish()
}

#[test]
fn a_later_snapshot_s_file_replaces_the_one_an_earlier_run_installed_during_its_call() {
    let case = data_glob_case("client-installs-later-last");
    let [earlier, later] = two_runs_of_one_file(&case);

    let earlier = installed(earlier);
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "earlier", "{earlier:?}");
    let later = installed(later);

    assert_eq!((earlier.code, later.code), (Some(0), Some(0)), "{earlier:?}\n{later:?}");
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "later", "{later:?}");
}

#[test]
fn a_later_snapshot_s_file_stays_when_an_earlier_run_installs_after_it() {
    let case = data_glob_case("client-installs-earlier-last");
    let [earlier, later] = two_runs_of_one_file(&case);

    let later = installed(later);
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "later", "{later:?}");
    let earlier = installed(earlier);

    assert_eq!((earlier.code, later.code), (Some(0), Some(0)), "{earlier:?}\n{later:?}");
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "later", "{earlier:?}");
    assert!(
        earlier.stderr.contains("gate: outputs: kept .tmp/x.jsonl, brought back by a later run\n"),
        "the kept file is said: {earlier:?}"
    );
    assert_eq!(worktree_text(&case, r".tmp\own.jsonl"), "own", "{earlier:?}");
}

/// The installed record names the file, yet its stamp is no install's: the edit is the PC's own.
#[test]
fn a_file_edited_here_since_another_install_put_it_there_refuses_the_install() {
    let case = data_glob_case("client-installs-edited");
    let [earlier, later] = two_runs_of_one_file(&case);

    let later = installed(later);
    write(&case, r".tmp\x.jsonl", "edited here");
    let earlier = installed(earlier);

    assert_eq!((earlier.code, later.code), (Some(0), Some(0)), "{earlier:?}\n{later:?}");
    assert!(earlier.stderr.contains(".tmp/x.jsonl changed during the run"), "{earlier:?}");
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "edited here", "{earlier:?}");
    assert!(!case.folder().join(r".tmp\own.jsonl").exists(), "nothing was brought back: {earlier:?}");
}

/// A [`data_glob_case`] whose bin glob reaches the worktree's own `bin` folder alone: the stand-in builder's work folders lie
/// in the case's worktree, where `**/bin/**` reaches the bins it builds.
fn own_bin_case(name: &str) -> Case {
    let case = data_glob_case(name);
    let repo = gate_router::repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let outputs = ["bin/**", ".tmp/*.jsonl"];
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*", "*dotnet*"] }, "outputs": { &repo: outputs } });
    write_remote_json(&case, &routing.to_string());
    case
}

/// Writes `case`'s record of the outputs as another leaves it, under the id of `digit` repeated, which it returns.
fn moved_by_another(case: &Case, digit: &str) -> OutputsFrom {
    let moved = OutputsFrom {
        id: digit.repeat(32),
        whole: None,
        mixed: Vec::new(),
    };
    let _records = hold_records(case);
    write_outputs_from(&outputs_from_path(&case.root(), &base_key(case)), &moved).expect("the record can be written");
    moved
}

/// The run of `command` in `case`, in whose call another gave the record a new id, its install parked at `point`, and the
/// file that lets it go on.
fn raced_install_at(case: &Case, point: &str, command: &[&str]) -> (Running, Go) {
    let (go, park) = (Go(case.folder().join("ssh").join("go")), Go(case.folder().join("ssh").join("park")));
    let parked = format!("{point}:{}", shown(park.path()));
    let steps = ssh_steps(case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let run = start(client_gate_tuned(case, "out.log", &steps, &tuned, command));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    moved_by_another(case, "1");
    fs::write(go.path(), "").expect("the go file can be made");
    run.wait_until("the parked install", || park_reached(&park).exists());
    (run, park)
}

/// A build here overwrites a file the install has already moved, before the second walk: the file is the run's by its path
/// and not by its content, so the run claims nothing.
#[test]
fn an_install_claims_nothing_once_a_build_here_overwrote_a_file_it_moved() {
    let case = own_bin_case("client-install-own-overwritten");
    let command = [r".\tool.exe", "write", r"bin\a.txt", "theirs", "write", r"bin\b.txt", "theirs"];

    let parked = raced_install_at(&case, "install-moved", &command);
    assert_eq!(worktree_text(&case, r"bin\a.txt"), "theirs", "the first file is moved");
    write(&case, r"bin\a.txt", "built here");
    let outcome = installed(parked);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\a.txt"), "built here", "{outcome:?}");
    assert_eq!(recorded(&case).0, None, "{outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
}

/// The second walk was clean under the install's own id, and a build here ends between it and the claim: its record stands.
#[test]
fn an_install_s_clean_walk_claims_nothing_over_a_record_written_after_it() {
    let case = own_bin_case("client-install-claim-walked");

    let parked = raced_install_at(&case, "install-claiming", &[r".\tool.exe", "write", r"bin\new.txt", "built"]);
    let moved = moved_by_another(&case, "2");
    let outcome = installed(parked);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outputs_from(&case), Some(moved), "the other's record stands: {outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
}

/// Another run installs, during a run's call, a file the run brings back with the same bytes: nothing else differs, so the
/// run's install claims the whole set and clears the marker.
#[test]
fn an_install_claims_the_whole_set_once_another_left_the_same_bytes_during_its_call() {
    let case = own_bin_case("client-install-claim-same");
    let go = Go(case.folder().join("ssh").join("go"));
    let base_steps = ssh_steps(&case, "base", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let tuned = Tuned {
        extra: &PATIENT,
        ..Tuned::default()
    };
    let same = ["write", r".tmp\x.jsonl", "same"];
    let builds = [&[r".\tool.exe", "write", r"bin\new.txt", "built"][..], &same].concat();
    let base = start(client_gate_tuned(&case, "base.log", &base_steps, &tuned, &builds));
    base.wait_until("the base run's run call", || calls(&base_steps).len() == 2);
    let later_steps = ssh_steps(&case, "later", &["ok"; 4]);
    let data = wrapped_dotnet(&same, &NO_BUILD_RELEASE_TEST);

    let later = finish(client_gate_tuned(&case, "later.log", &later_steps, &tuned, &data));
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "same", "{later:?}");
    fs::write(go.path(), "").expect("the go file can be made");
    let base = base.finish();

    assert_eq!((base.code, later.code), (Some(0), Some(0)), "{base:?}\n{later:?}");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "{base:?}");
    assert_eq!(recorded(&case), (Some(base_key(&case)), Vec::new()), "{base:?}\n{later:?}");
    assert!(!pending_marker(&case).exists(), "the claim clears the marker: {base:?}");
}

/// Another's record, written just before the install takes the records lock to settle its own, stands: the install claims
/// nothing over it.
#[test]
fn an_install_s_claim_never_overwrites_a_record_written_just_before_it() {
    let case = outputs_case("client-install-claim-hold", &BIN);
    let park = Go(case.folder().join("ssh").join("park"));
    let parked = format!("install-claiming:{}", shown(park.path()));
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };
    let moved = OutputsFrom {
        id: "1".repeat(32),
        whole: None,
        mixed: Vec::new(),
    };

    let command = [r".\tool.exe", "write", r"bin\new.txt", "built"];
    let run = start(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));
    run.wait_until("the install about to claim", || park_reached(&park).exists());
    let records = hold_records(&case);
    fs::write(park.path(), "").expect("the go file can be made");
    write_outputs_from(&outputs_from_path(&case.root(), &base_key(&case)), &moved).expect("the record can be written");
    drop(records);
    let outcome = run.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(outputs_from(&case), Some(moved), "the other's record stands: {outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
}

/// The install reads the record and writes its claim in one hold of the records lock: once it has read the record, nobody
/// else can take the lock until the claim is written.
#[test]
fn an_install_holds_the_records_lock_from_its_read_of_the_record_to_its_claim() {
    let case = outputs_case("client-install-claim-read", &BIN);
    let park = Go(case.folder().join("ssh").join("park"));
    let parked = format!("install-claim-read:{}", shown(park.path()));
    let steps = ssh_steps(&case, "ssh", &["ok"; 4]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &["--test-remote-park", &parked]].concat(),
        ..Tuned::default()
    };

    let command = [r".\tool.exe", "write", r"bin\new.txt", "built"];
    let run = start(client_gate_tuned(&case, "out.log", &steps, &tuned, &command));
    run.wait_until("the install that read the record", || park_reached(&park).exists());
    let taken = records_lock(&case).acquire_owned(Duration::ZERO).map(drop);
    fs::write(park.path(), "").expect("the go file can be made");
    let outcome = run.finish();

    assert!(
        matches!(taken, Err(AcquireError::Timeout)),
        "the install holds the records lock: {taken:?}"
    );
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(recorded(&case), (Some(base_key(&case)), Vec::new()), "{outcome:?}");
}

/// A run whose send of the PC's build landed brings its data back and leaves the whole set as it was, so the next build
/// asks for what changed alone.
#[test]
fn a_landed_send_s_install_leaves_the_next_build_not_full() {
    let case = sent_build_case("client-install-landed-send", None);
    let repo = gate_router::repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({
        "host": HOST,
        "slots": 2,
        "repos": { &repo: ["*tool*", "*dotnet*"] },
        "outputs": { &repo: ["**/bin/**", ".tmp/*.jsonl"] },
        "sendBuild": [&repo],
    });
    write_remote_json(&case, &routing.to_string());
    plant_outputs_from(&case, HOST);
    let steps = ssh_steps(&case, "sent", &["ok"; 6]);
    let tuned = Tuned {
        extra: &[&PATIENT[..], &PC_SDKS_ANSWERING].concat(),
        ..Tuned::default()
    };
    let mut test = vec![r".\dotnet.exe", "test", "write", r".tmp\x.jsonl", "data"];
    test.extend(["argv", "App.csproj", "-c", "Release", "--no-build"]);

    let sent = finish(client_gate_tuned(&case, "sent.log", &steps, &tuned, &test));

    assert_eq!(sent.code, Some(0), "{sent:?}");
    assert!(!sent.stderr.contains(DROPPED_NO_BUILD_LINE), "the send landed: {sent:?}");
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "data", "{sent:?}");
    assert_eq!(recorded(&case), (Some(base_key(&case)), Vec::new()), "{sent:?}");
    assert!(!sends_full(&case, "next", &[r".\tool.exe", "out", "ran there"]));
}

/// Test reports under a `bin` folder are no build, so an install of them killed before its first move names nothing as
/// unfinished, though its opening dropped the whole set that stood before it.
#[test]
fn a_killed_install_of_test_reports_names_no_unfinished_build() {
    let case = outputs_case("client-install-reports", &["**/bin/**", "**/TestResults/**"]);
    plant_outputs_from(&case, HOST);

    killed_once_opened(&case, "first", &[r".\tool.exe", "write", r"bin\Release\TestResults\a.trx", "report"]);

    assert_eq!(recorded(&case), (None, Vec::new()));
}

#[test]
fn a_build_here_makes_no_record_of_the_outputs() {
    let case = two_projects_case("client-build-here-no-record");

    dotnet_here(&case, "local", &["build", r"A\A.csproj", "-c", "Release"]);

    assert!(!outputs_from_path(&case.root(), &base_key(&case)).exists());
}

/// The routed build of project A in a [`two_projects_case`].
const BUILD_A: [&str; 5] = [r".\dotnet.cmd", "build", r"A\A.csproj", "-c", "Release"];

/// The `--no-build` test of project A, as [`dotnet_here`] takes its words.
const TEST_A: [&str; 5] = ["test", r"A\A.csproj", "-c", "Release", "--no-build"];

/// Asserts that the `--no-build` test of A here drops its word for the unfinished install, and builds: it records A as
/// built here, and gives the record of the outputs a new id, with no whole set and the unfinished installs `left` alone.
fn assert_builds_first(case: &Case, left: &[Unfinished]) {
    let before = outputs_from(case).expect("the killed run left a record");
    let tested = dotnet_here(case, "tested", &TEST_A);

    let said = format!("gate: dropped --no-build: an outputs install from {HOST} did not finish; building on a heavy slot");
    assert!(tested.stderr.lines().any(|line| line == said), "{tested:?}");
    assert!(built_here_record(case).exists(), "the words built: {tested:?}");
    let record = outputs_from(case).expect("the build here keeps the record");
    assert_ne!(record.id, before.id, "{tested:?}");
    assert_eq!((record.whole, record.mixed.as_slice()), (None, left), "{tested:?}");
}

#[test]
fn a_no_build_run_here_builds_first_after_a_killed_install() {
    let case = two_projects_case("client-install-veto-local");
    killed_once_opened(&case, "killed", &BUILD_A);

    assert_builds_first(&case, &[]);
}

#[test]
fn a_no_build_run_here_builds_first_after_an_install_killed_between_its_moves() {
    let case = two_projects_case("client-install-veto-moved");
    let one_bin = COMPILING_DOTNET.strip_suffix("exit /b 0\r\n").expect("the stand-in ends with its exit");
    let two_bins = format!("{one_bin}type \"%~dp2%~n2.cs\"> \"%~dp2bin\\Release\\%~n2.pdb\"\r\nexit /b 0\r\n");
    write(&case, "dotnet.cmd", &two_bins);
    killed_at(&case, "killed", "install-moved", &BUILD_A);

    assert_builds_first(&case, &[]);
}

/// What a script built is not known, so the build of one project here leaves its entry.
#[test]
fn a_no_build_run_here_builds_first_after_a_script_s_killed_install() {
    let case = two_projects_case("client-install-veto-script");
    killed_once_opened(&case, "killed", &[r".\tool.exe", "write", r"bin\new.txt", "built"]);
    let script = outputs_from(&case).expect("the killed run left a record").mixed;
    assert_eq!(script.len(), 1, "{script:?}");

    assert_builds_first(&case, &script);
}

/// The kill comes before the first move and leaves every file as it was, the PC's build among them, so the record of the
/// unfinished install alone stops the send.
#[test]
fn a_killed_install_stops_the_send_of_the_pc_s_build() {
    let case = sent_build_case("client-install-veto-send", None);
    let build = [
        r".\dotnet.exe",
        "test",
        "write",
        r"bin\new.txt",
        "built",
        "argv",
        "App.csproj",
        "-c",
        "Release",
    ];
    killed_once_opened(&case, "killed", &build);
    let steps = ssh_steps(&case, "second", &["ok"; 4]);

    let outcome = finish(dotnet_gate(&case, "second.log", &steps, &SENT_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"], "nothing sent: {outcome:?}");
    let why = format!("an outputs install from {HOST} did not finish");
    assert!(build_not_sent(&case, "second.log", &why), "{outcome:?}");
    assert_eq!(
        outcome.stderr.lines().filter(|line| *line == DROPPED_NO_BUILD_LINE).count(),
        1,
        "{outcome:?}"
    );
    assert!(
        !outcome.stdout.lines().any(|line| line == "--no-build"),
        "the builder dropped it: {outcome:?}"
    );
}

#[test]
fn a_killed_install_of_another_configuration_leaves_no_build_its_word() {
    let case = two_projects_case("client-install-veto-debug");
    killed_once_opened(&case, "killed", &BUILD_A);

    let tested = dotnet_here(&case, "tested", &["test", r"A\A.csproj", "-c", "Debug", "--no-build"]);

    assert!(!tested.stderr.contains("dropped --no-build"), "{tested:?}");
}

#[test]
fn a_build_here_after_a_killed_install_leaves_no_build_its_word() {
    let case = two_projects_case("client-install-veto-built-since");
    killed_once_opened(&case, "killed", &BUILD_A);
    dotnet_here(&case, "built", &["build", r"A\A.csproj", "-c", "Release"]);
    assert_eq!(recorded(&case), (None, Vec::new()), "the build here clears it");

    let tested = dotnet_here(&case, "tested", &TEST_A);

    assert!(!tested.stderr.contains("dropped --no-build"), "{tested:?}");
}
