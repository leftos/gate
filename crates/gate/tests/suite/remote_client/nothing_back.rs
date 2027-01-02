//! The nothing-back record and the runs whose outputs are withheld.

use std::os::windows::fs::OpenOptionsExt;

use gate_router::repo_name;
use serde_json::json;
use std::fs;

use super::client::{BIN, Tuned, client_gate, client_gate_tuned, outputs_from, pending_marker, plant_outputs_from};
use super::outputs_fixtures::{
    BOTH_AND_NEW, CAPPED_LINE, LOW_BUDGET, NO_BUILD_RELEASE_TEST, PAST_THE_CAP, RELEASE, RELEASE_RECORD, WRITE_NEW, build_case, cap_record_text,
    data_glob_case, failure_case, low_budget_run, passing_build, plant_cap_hit, plant_record, planted_state, says_a_line_starting, worktree_text,
    wrapped_build, wrapped_dotnet,
};
use super::repo::{HOST, write};
use super::runs::last_request;
use crate::support::{Case, Go, calls, copy_tool, finish, git, nothing_back, shown, ssh_steps, start, write_remote_json};

/// The steps of a routed build that writes `bin/same.txt` as the PC holds it ([`with_same`]).
const WRITE_SAME: [&str; 3] = ["write", r"bin\same.txt", "same"];

/// A [`build_case`] with `record` planted as its worktree's nothing-back record.
fn planted_case(name: &str, record: &str) -> Case {
    let case = build_case(name);
    plant_record(&case, record);
    case
}

/// A [`planted_case`] whose record is [`RELEASE_RECORD`].
fn record_case(name: &str) -> Case {
    planted_case(name, RELEASE_RECORD)
}

/// [`record_case`] whose PC holds `bin/same.txt` as [`WRITE_SAME`] writes it, so its manifest is not empty.
fn with_same(name: &str) -> Case {
    let case = record_case(name);
    write(&case, r"bin\same.txt", "same");
    case
}

#[test]
fn a_routed_build_that_installs_all_its_outputs_clears_the_nothing_back_record() {
    let case = record_case("client-record-installed");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped_build(&WRITE_NEW, &RELEASE));

    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "{outcome:?}");
    assert_eq!(nothing_back(&case), None, "{outcome:?}");
}

#[test]
fn a_routed_build_that_packs_nothing_clears_the_nothing_back_record() {
    let case = with_same("client-record-packs-nothing");

    let outcome = passing_build(&case, &["ok", "ok"], &wrapped_build(&WRITE_SAME, &RELEASE));

    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "{outcome:?}");
    assert_eq!(nothing_back(&case), None, "{outcome:?}");
}

/// The PC holds no output, so the box packing nothing does not say the PC is up to date.
#[test]
fn a_routed_build_whose_pc_had_no_outputs_and_packs_nothing_leaves_the_nothing_back_record() {
    let case = record_case("client-record-no-outputs");

    let outcome = passing_build(&case, &["ok", "ok"], &wrapped_build(&["out", "ran there"], &RELEASE));

    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

/// The box packs nothing the PC lacks but skips `bin/m~10.txt`, a name this PC cannot take.
#[test]
fn a_routed_build_that_skips_a_name_leaves_the_nothing_back_record() {
    let case = with_same("client-record-names-skip");
    let steps = ["write", r"bin\same.txt", "same", "write", r"bin\m~10.txt", "x"];

    let outcome = passing_build(&case, &["ok", "ok"], &wrapped_build(&steps, &RELEASE));

    let skipped = "gate: remote outputs: skipped 1 file(s) with names this PC cannot take: bin/m~10.txt";
    assert!(outcome.stderr.contains(skipped), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 0"), "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

/// The PC's `bin/both.txt` is held open from the run call to the run's end, so the install skips it.
#[test]
fn a_routed_build_with_an_output_in_use_leaves_the_nothing_back_record() {
    let case = record_case("client-record-in-use");
    write(&case, r"bin\both.txt", "pc");
    let go = Go(case.folder().join("ssh").join("go"));
    let steps = ssh_steps(&case, "ssh", &["ok", &format!("hold {}", shown(go.path())), "ok"]);
    let command = wrapped_build(&BOTH_AND_NEW[1..], &RELEASE);
    let run = start(client_gate(&case, "out.log", &steps, &command));
    run.wait_until("the run call", || calls(&steps).len() == 2);
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(case.folder().join("bin").join("both.txt"))
        .expect("the file can be held");
    fs::write(go.path(), "").expect("the go file can be made");

    let outcome = run.finish();
    drop(held);

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    let skipped = "gate: remote outputs not fully brought back: bin/both.txt is in use or read-only";
    assert!(outcome.stderr.contains(skipped), "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

#[test]
fn a_routed_build_past_the_fetch_cap_leaves_the_nothing_back_record() {
    let case = record_case("client-record-fetch-cap");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", PAST_THE_CAP]);
    let tuned = Tuned {
        extra: &LOW_BUDGET,
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "out.log", &steps, &tuned, &wrapped_build(&WRITE_NEW, &RELEASE)));

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    assert!(outcome.stderr.contains(CAPPED_LINE), "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

/// A Debug build that brought everything back says nothing of the Release build the record stands for.
#[test]
fn a_routed_debug_build_that_brings_everything_back_leaves_a_release_record() {
    let case = record_case("client-record-debug");

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped_build(&WRITE_NEW, &["-c", "Debug"]));

    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

/// A build of one project says nothing of the others the record may stand for. The record names a framework the build
/// does not set, so a record the run rewrote would differ from it.
#[test]
fn a_routed_build_of_one_project_that_brings_everything_back_leaves_the_record() {
    let planted = r#"{"v":1,"host":"builder","configuration":"Release","framework":"net8.0"}"#;
    let case = planted_case("client-record-one-project", planted);
    let settings = ["app.csproj", "-c", "Release"];

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped_build(&WRITE_NEW, &settings));

    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(planted), "{outcome:?}");
}

/// The box installs `bin/new.txt` but skips `bin/m~10.txt`, a name this PC cannot take: the install is complete, but
/// the PC still lacks an output the build made.
#[test]
fn a_routed_build_whose_archive_installs_but_a_name_was_skipped_leaves_the_record() {
    let case = record_case("client-record-archive-names-skip");
    let steps = ["write", r"bin\new.txt", "built", "write", r"bin\m~10.txt", "x"];

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped_build(&steps, &RELEASE));

    let skipped = "gate: remote outputs: skipped 1 file(s) with names this PC cannot take: bin/m~10.txt";
    assert!(outcome.stderr.contains(skipped), "{outcome:?}");
    assert!(outcome.stderr.contains("gate-remote-outputs: 1 "), "{outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\new.txt"), "built", "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

/// The builder builds `bin/new.txt` for a dotnet test whose `--no-build` it dropped, and brings no outputs back.
#[test]
fn a_routed_no_build_test_whose_outputs_are_withheld_writes_the_pending_marker_and_the_record() {
    let case = build_case("client-record-withheld");
    let command = wrapped_dotnet(&WRITE_NEW, &NO_BUILD_RELEASE_TEST);

    let outcome = passing_build(&case, &["ok", "ok"], &command);

    assert!(outcome.stderr.contains("gate: dropped --no-build"), "{outcome:?}");
    assert!(!outcome.stderr.contains("gate-remote-outputs:"), "no outputs are asked for: {outcome:?}");
    assert!(!case.folder().join("bin").join("new.txt").exists(), "nothing comes back: {outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

/// The builder builds for a dotnet test whose `--no-build` it dropped, and the command writes `.tmp/x.jsonl`: the data
/// glob's file comes back, while the bins stay withheld, so the run is no whole pull: the marker and the nothing-back
/// record stand, and no builder is recorded as the last complete outputs pull.
#[test]
fn a_routed_no_build_run_brings_its_data_glob_back_and_keeps_the_withheld_marker() {
    let case = data_glob_case("client-withheld-data-glob");
    let write_both = ["write", r".tmp\x.jsonl", "data", "write", r"src\A\bin\Release\a.dll", "built"];

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped_dotnet(&write_both, &NO_BUILD_RELEASE_TEST));

    assert!(outcome.stderr.contains("gate: dropped --no-build"), "{outcome:?}");
    assert_eq!(
        worktree_text(&case, r".tmp\x.jsonl"),
        "data",
        "the data glob's file comes back: {outcome:?}"
    );
    assert!(
        !case.folder().join(r"src\A\bin\Release\a.dll").exists(),
        "the builder's bins stay withheld: {outcome:?}"
    );
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
    let record = outputs_from(&case).expect("the run left a record");
    assert_eq!(record.whole, None, "a withheld run records no complete outputs pull: {outcome:?}");
}

/// The steps of a withheld run's command that writes `.tmp/x.jsonl`, under the data glob of [`data_glob_case`].
const WRITE_DATA: [&str; 3] = ["write", r".tmp\x.jsonl", "data"];

/// A withheld run leaves the worktree's outputs cap record as it is: two fetches past the cap in a row keep each run's
/// pass and count no hit, since every withheld run asks for everything again.
#[test]
fn a_withheld_run_past_the_fetch_cap_twice_keeps_its_pass_and_the_count() {
    let case = data_glob_case("client-withheld-cap-twice");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", PAST_THE_CAP, "ok", "ok", PAST_THE_CAP]);
    plant_cap_hit(&case, 1);
    let command = wrapped_dotnet(&WRITE_DATA, &NO_BUILD_RELEASE_TEST);

    let first = low_budget_run(&case, &steps, "first.log", &command);
    let after_first = cap_record_text(&case);
    let second = low_budget_run(&case, &steps, "second.log", &command);

    for run in [&first, &second] {
        assert_eq!(run.code, Some(0), "the pass stands: {run:?}");
        assert!(run.stderr.contains(CAPPED_LINE), "{run:?}");
        assert!(!run.stderr.contains("passed the cap again"), "{run:?}");
    }
    assert_eq!(after_first.as_deref(), Some(r#"{"v":1,"hits":1}"#), "{first:?}");
    assert_eq!(cap_record_text(&case).as_deref(), Some(r#"{"v":1,"hits":1}"#), "{second:?}");
}

/// A withheld run whose fetch ends whole brings its data back but leaves the outputs cap record in place.
#[test]
fn a_withheld_run_whose_fetch_ends_whole_leaves_the_count() {
    let case = data_glob_case("client-withheld-cap-whole");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let planted = plant_cap_hit(&case, 1);

    let outcome = low_budget_run(&case, &steps, "out.log", &wrapped_dotnet(&WRITE_DATA, &NO_BUILD_RELEASE_TEST));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_eq!(worktree_text(&case, r".tmp\x.jsonl"), "data", "the data came back: {outcome:?}");
    assert_eq!(
        fs::read_to_string(&planted).ok().as_deref(),
        Some(r#"{"v":1,"hits":1}"#),
        "the count is left as it was: {outcome:?}"
    );
}

/// A dotnet test whose `--no-build` the builder dropped, in a repo with output and failure output globs: the run still
/// carries its failure output globs, and its passing end leaves the withheld run's marker as one without them does.
#[test]
fn a_passing_no_build_run_with_failure_outputs_keeps_its_withheld_marker() {
    let case = withheld_failure_case("client-failure-outputs-withheld");
    let capped = planted_state(&case, "outputs-capped", r#"{"v":1,"hits":1}"#);
    // The run call keeps its request: it waits on the case folder, which is there already.
    let fed = format!("fed-hold {}", shown(&case.folder()));
    let steps = ssh_steps(&case, "ssh", &["ok", &fed, "ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &wrapped_dotnet(&WRITE_NEW, &NO_BUILD_RELEASE_TEST)));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: dropped --no-build"), "{outcome:?}");
    assert_eq!(
        last_request(&steps)["FailureOutputs"],
        json!(["dumps/*.dmp"]),
        "the run call carries its failure output globs: {outcome:?}"
    );
    assert!(!case.folder().join("bin").join("new.txt").exists(), "nothing comes back: {outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output: {outcome:?}");
    assert_eq!(
        fs::read_to_string(&capped).ok().as_deref(),
        Some(r#"{"v":1,"hits":1}"#),
        "the outputs cap record is left as it was: {outcome:?}"
    );
}

/// The hash cache holds the outputs' hashes; a withheld run's manifest lists only the files under its failure output
/// globs, so saving its cache would replace every output's.
#[test]
fn a_withheld_run_with_failure_outputs_leaves_the_hash_cache_as_it_was() {
    let case = withheld_failure_case("client-failure-outputs-withheld-cache");
    write(&case, r"dumps\old.dmp", "an earlier dump");
    let planted = "a cache an earlier run saved\n";
    let hashes = planted_state(&case, "outputs-hashes", planted);

    let outcome = passing_build(&case, &["ok", "ok", "ok"], &wrapped_dotnet(&WRITE_NEW, &NO_BUILD_RELEASE_TEST));

    assert!(outcome.stderr.contains("gate: dropped --no-build"), "{outcome:?}");
    assert_eq!(
        fs::read_to_string(&hashes).ok().as_deref(),
        Some(planted),
        "the cache is left as it was: {outcome:?}"
    );
}

/// A [`failure_case`] with the output globs [`BIN`] and the failure output glob `dumps/*.dmp`, holding fake-tool as
/// `pwsh.exe` too, and its `.gitignore` committed so a routed build has a `HEAD` to pin.
fn withheld_failure_case(name: &str) -> Case {
    let case = failure_case(name, &BIN, &["dumps/*.dmp"]);
    copy_tool(&case, "pwsh.exe");
    git(&case, &["add", ".gitignore"]);
    git(&case, &["commit", "--quiet", "-m", "start"]);
    case
}

/// The builder builds for a dotnet test whose `--no-build` it dropped, then the command writes a crash dump and fails:
/// the withheld run still brings back the files under its failure output globs.
#[test]
fn a_failing_withheld_no_build_run_brings_its_failure_outputs_back() {
    let case = withheld_failure_case("client-failure-outputs-withheld-failing");
    let steps = ssh_steps(&case, "ssh", &["ok", "ok", "ok"]);
    let dump_then_fail = ["write", r"dumps\a.dmp", "dump", "exit", "3"];

    let outcome = finish(client_gate(
        &case,
        "out.log",
        &steps,
        &wrapped_dotnet(&dump_then_fail, &NO_BUILD_RELEASE_TEST),
    ));

    assert_eq!(outcome.code, Some(3), "the command's own status: {outcome:?}");
    assert!(outcome.stderr.contains("gate: dropped --no-build"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run", "outputs"], "{outcome:?}");
    assert_eq!(worktree_text(&case, r"dumps\a.dmp"), "dump", "the dump is installed: {outcome:?}");
    assert!(says_a_line_starting(&outcome, "gate: the failed run's outputs: 1 file(s)"), "{outcome:?}");
    assert!(pending_marker(&case).exists(), "the withheld run's marker stays: {outcome:?}");
}

/// The builder built Release for the withheld run while a record stood for a Debug build: the record holds both.
#[test]
fn a_routed_no_build_test_keeps_the_record_s_build_of_another_configuration() {
    let debug = r#"{"v":1,"host":"builder","configuration":"Debug"}"#;
    let case = planted_case("client-record-withheld-stands", debug);

    let outcome = passing_build(&case, &["ok", "ok"], &wrapped_dotnet(&WRITE_NEW, &NO_BUILD_RELEASE_TEST));

    assert!(outcome.stderr.contains("gate: dropped --no-build"), "{outcome:?}");
    let both = r#"{"v":1,"host":"builder","configuration":"Release","others":[{"host":"builder","configuration":"Debug"}]}"#;
    assert_eq!(nothing_back(&case).as_deref(), Some(both), "{outcome:?}");
}

/// A repo with no output globs: the builder still builds once `--no-build` is dropped, so the record is written, but
/// nothing is withheld and no pending marker is needed.
#[test]
fn a_routed_no_build_test_in_a_repo_without_output_globs_writes_the_record() {
    let case = build_case("client-record-no-globs");
    let repo = repo_name(&case.folder().file_name().expect("the case folder has a name").to_string_lossy());
    let routing = json!({ "host": HOST, "slots": 2, "repos": { &repo: ["*tool*", "*dotnet*"] }, "outputs": { &repo: [] } });
    write_remote_json(&case, &routing.to_string());

    let outcome = passing_build(&case, &["ok", "ok"], &wrapped_dotnet(&WRITE_NEW, &NO_BUILD_RELEASE_TEST));

    assert!(outcome.stderr.contains("gate: dropped --no-build"), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: outputs: bins not brought back"),
        "nothing is withheld: {outcome:?}"
    );
    assert!(!pending_marker(&case).exists(), "{outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}

/// The withheld run rebuilds `bin/app.txt` in the builder's work folder only, leaving the PC's stale. The next
/// `-c Release` build has nothing to rebuild, so only a full manifest finds the PC's copy differs: without one the box
/// compares only the files the command changed, packs nothing for a PC that holds outputs, and the record would be
/// cleared over the stale file. The fetch passes the cap, so nothing comes back and the record stands.
#[test]
fn a_routed_build_after_a_withheld_run_sends_a_full_manifest_and_keeps_the_record_if_nothing_comes_back() {
    let case = build_case("client-record-withheld-then-build");
    write(&case, r"bin\app.txt", "stale");
    let withheld_steps = ["write", r"bin\app.txt", "rebuilt"];
    let first = ssh_steps(&case, "first", &["ok", "ok"]);
    let withheld = finish(client_gate(
        &case,
        "first.log",
        &first,
        &wrapped_dotnet(&withheld_steps, &NO_BUILD_RELEASE_TEST),
    ));
    assert_eq!(withheld.code, Some(0), "{withheld:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{withheld:?}");
    // The record names the builder the next run goes to, so the marker alone makes it full: a worktree with no record
    // sends full on its first run whether a marker is there or not.
    plant_outputs_from(&case, HOST);
    let second = ssh_steps(&case, "second", &["ok", "ok", PAST_THE_CAP]);
    let tuned = Tuned {
        extra: &LOW_BUDGET,
        ..Tuned::default()
    };

    let outcome = finish(client_gate_tuned(&case, "second.log", &second, &tuned, &wrapped_build(&[], &RELEASE)));

    assert_eq!(outcome.code, Some(0), "the pass stands: {outcome:?}");
    assert!(
        outcome.stderr.contains("gate-remote-outputs: 1 "),
        "the box packs the output the PC holds stale: {outcome:?}"
    );
    assert!(outcome.stderr.contains(CAPPED_LINE), "{outcome:?}");
    assert_eq!(worktree_text(&case, r"bin\app.txt"), "stale", "nothing comes back: {outcome:?}");
    assert!(pending_marker(&case).exists(), "the next run asks for every output again: {outcome:?}");
    assert_eq!(nothing_back(&case).as_deref(), Some(RELEASE_RECORD), "{outcome:?}");
}
