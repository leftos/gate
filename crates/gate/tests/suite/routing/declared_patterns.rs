//! Runs, commits' stages and refusals of a repo whose own `.gate/routing.toml` declares the patterns that route it.

use serde_json::json;

use crate::remote_client::STAGE_COMMIT;
use crate::routing::{
    HOST, LONG_NO_PATTERN, assert_local, consent_to_kinds, has_remote_tag, names, repo, routed_case, routing_file, run_marking, run_recording,
    stage_case, unmatched_case,
};
use crate::support::{Case, events, log_texts, write_remote_json};

/// A file whose one Windows pattern is `.\tool.exe out ran*`.
const OUT_ONLY: &str = "[patterns]\nwindows = ['.\\tool.exe out ran*']\n";

/// A file with a problem, and the line of a command it keeps here.
const BAD: &str = "[patterns]\nlinux = []\n";
const BAD_LINE: &str = "gate: not routed: .gate/routing.toml: patterns.linux is not a key (windows, macos)\n";

/// How often `line` stands in the log of the case's last run.
fn logged(case: &Case, line: &str) -> usize {
    let log = log_texts(&case.folder().join("out.log"));
    log.lines().filter(|said| *said == line).count()
}

#[test]
fn a_repo_s_own_pattern_routes_its_run_with_no_repos_entry() {
    let case = routed_case("routing-own-pattern");
    write_remote_json(&case, &json!({ "host": HOST, "repos": {} }).to_string());
    consent_to_kinds(&case, &["patterns"]);
    routing_file(&case, OUT_ONLY);

    let (outcome, called) = run_recording(&case, &[], &[r".\tool.exe", "out", "ran"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(called, "the run is sent: {outcome:?}");
    let events = events(&case);
    assert_eq!(names(&events), ["queue", "take", "release"], "{events:#?}");
    assert!(events.iter().all(has_remote_tag), "{events:#?}");
    assert_eq!(logged(&case, "gate: patterns from .gate/routing.toml"), 1, "said once, in the log");
}

#[test]
fn a_command_the_repo_s_own_file_does_not_list_runs_here_though_remote_json_lists_it() {
    let case = routed_case("routing-own-pattern-unmatched");
    consent_to_kinds(&case, &["patterns"]);
    routing_file(&case, OUT_ONLY);

    let (outcome, called) = run_recording(&case, &[], &[r".\tool.exe", "out", "here"]);

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!called, "nothing is sent: {outcome:?}");
    assert!(!outcome.stderr.contains("routing.toml"), "{outcome:?}");
    assert_local(&events(&case), Some("no pattern"));
    assert_eq!(
        logged(&case, "gate: patterns from .gate/routing.toml"),
        0,
        "a command kept here notes nothing"
    );
}

#[test]
fn a_bad_file_keeps_a_long_unmatched_command_here_and_a_good_one_says_where_its_pattern_goes() {
    let case = unmatched_case("routing-own-pattern-long");
    consent_to_kinds(&case, &["patterns"]);
    routing_file(&case, BAD);

    let (outcome, own, ran) = run_marking(&case, ("heavy", "121"), &[], ("bad", |_| {}));

    assert_eq!((outcome.code, ran), (Some(0), true), "the command ran here: {outcome:?}");
    assert!(outcome.stderr.contains(BAD_LINE), "{outcome:?}");
    assert_local(&own, Some("routing declaration"));

    routing_file(&case, OUT_ONLY);
    let (outcome, own, ran) = run_marking(&case, ("heavy", "121"), &[], ("good", |_| {}));

    assert_eq!((outcome.code, ran), (Some(2), false), "{outcome:?}");
    let how = "and add its pattern to patterns in .gate/routing.toml; or, if only this PC can run it, pass --local";
    assert!(outcome.stderr.contains(how), "{outcome:?}");
    assert_eq!(own[0]["notRouted"], LONG_NO_PATTERN, "{:#}", own[0]);
}

#[test]
fn a_long_run_s_refusal_names_the_repo_s_own_file_only_once_it_lists_windows_patterns() {
    let case = unmatched_case("routing-own-pattern-long-list");
    consent_to_kinds(&case, &["patterns"]);
    let remote = format!("and add its pattern with: gate remote add repos {} \"<pattern>\"; or, if", repo(&case));
    let own = "and add its pattern to patterns in .gate/routing.toml; or, if";
    let refused = |marker: &str| {
        let (outcome, _, ran) = run_marking(&case, ("heavy", "121"), &[], (marker, |_| {}));
        assert_eq!((outcome.code, ran), (Some(2), false), "{marker}: {outcome:?}");
        outcome.stderr
    };

    let said = refused("no-file");
    assert!(said.contains(&remote), "no file, so remote.json's list routes: {said}");
    routing_file(&case, "[patterns]\nmacos = ['x']\n");
    let said = refused("macos-only");
    assert!(said.contains(&remote), "no Windows list in the file: {said}");
    routing_file(&case, OUT_ONLY);
    let said = refused("windows");
    assert!(said.contains(own), "{said}");
}

#[test]
fn a_commit_s_stage_routes_by_its_repo_s_own_file_and_a_bad_one_runs_the_hooks_here() {
    let case = stage_case("routing-own-pattern-stage");
    let routing = json!({ "host": HOST, "repos": {}, "commits": [repo(&case)] });
    write_remote_json(&case, &routing.to_string());
    consent_to_kinds(&case, &["patterns"]);
    routing_file(&case, BAD);

    let (outcome, called) = run_recording(&case, &[], &STAGE_COMMIT);

    assert!(!called, "a bad file sends no stage: {outcome:?}");
    let noted = "gate: the commit's hooks run here: .gate/routing.toml: patterns.linux is not a key (windows, macos)";
    assert_eq!(logged(&case, noted), 1, "{outcome:?}");

    routing_file(&case, OUT_ONLY);
    let (outcome, called) = run_recording(&case, &[], &STAGE_COMMIT);

    assert!(called, "the stage called the builder: {outcome:?}");
}
