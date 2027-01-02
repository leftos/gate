//! The command patterns and the `requireSiblings` answer a repo's own `.gate/routing.toml` declares: how they read, and what the
//! decision makes of them under `remote.json`'s consent.

use std::path::PathBuf;

use gate_router::desktop::read_desktop;
use gate_router::routing_file::{read_lists, shadowing_patterns};
use gate_router::{
    BuilderOs, Config, Edit, EditVerb, Inputs, LaterCandidate, LocalReason, PinRefusal, RemoteRun, Route, config_at, decide, edit_remote_json,
    later_run, later_stage_run, pattern_and_list_for, target,
};

use crate::support::{FakeFacts, ROOT, heavy, place_at, sibling_root, words};

fn problem(text: &str) -> String {
    read_lists(text.as_bytes()).expect_err("the declaration has a problem")
}

#[test]
fn a_patterns_table_or_an_answer_the_file_may_not_declare_is_a_problem_naming_it() {
    for (text, expected) in [
        ("patterns = ['x']", "patterns is not a table (TOML array)"),
        ("patterns = true", "patterns is not a table (TOML boolean)"),
        ("[patterns]\nlinux = []", "patterns.linux is not a key (windows, macos)"),
        ("[patterns]\nWindows = []", "patterns.Windows is not a key (windows, macos)"),
        ("[patterns]\nwindows = 'x'", "patterns.windows is not an array (TOML string)"),
        ("[patterns]\nwindows = ['x', '']", "patterns.windows[1] is empty"),
        ("[patterns]\nmacos = [3]", "patterns.macos[0] is not a string (TOML integer)"),
        (
            "[patterns]\nmacos = ['x', '[a']",
            r#"patterns.macos[1] is not a valid wildcard pattern: "[a""#,
        ),
        ("requireSiblings = 'true'", "requireSiblings is not a boolean (TOML string)"),
        ("requireSiblings = ['b']", "requireSiblings is not a boolean (TOML array)"),
    ] {
        assert_eq!(problem(text), expected, "{text}");
    }
}

#[test]
fn each_system_s_patterns_are_capped_apart() {
    let list = |count: usize| (0..count).map(|index| format!("'f{index}'")).collect::<Vec<_>>().join(", ");
    read_lists(format!("[patterns]\nwindows = [{0}]\nmacos = [{0}]\n", list(64)).as_bytes()).expect("64 of each read");
    for system in ["windows", "macos"] {
        let past = problem(&format!("[patterns]\n{system} = [{}]\n", list(65)));
        assert_eq!(past, format!("declares more than 64 patterns.{system}"));
    }
}

#[test]
fn an_edit_consents_to_both_kinds() {
    let text = r#"{"host": "builder-1", "repos": {"other": ["x"]}}"#;
    let patterns = words(&["patterns", "requireSiblings"]);
    let edited = edit_remote_json(text, &edit(EditVerb::Add, "repoRouting", "yaat", &patterns)).expect("the edit is made");
    assert_eq!(
        edited.lines,
        ["remote: repoRouting.yaat: + patterns", "remote: repoRouting.yaat: + requireSiblings"]
    );
}

fn edit<'a>(verb: EditVerb, section: &'a str, repo: &'a str, patterns: &'a [String]) -> Edit<'a> {
    Edit {
        verb,
        section,
        builder: None,
        repo,
        patterns,
    }
}

#[test]
fn removing_the_last_outputs_glob_keeps_an_empty_list_for_a_repo_consented_its_patterns() {
    let globs = words(&["out/**"]);
    let removed = |consent: &str| {
        let text = format!(r#"{{"host": "builder-1", "repos": {{}}, "outputs": {{"yaat": ["out/**"]}}, "repoRouting": {consent}}}"#);
        let edited = edit_remote_json(&text, &edit(EditVerb::Remove, "outputs", "yaat", &globs)).expect("the edit is made");
        edited.lines.len()
    };
    assert_eq!(removed(r#"{"Yaat": ["inputs", "patterns"]}"#), 1, "the list is kept, empty");
    for consent in [
        r#"{"yaat": ["inputs"]}"#,
        r#"{"yaat": ["patterns", "bogus"]}"#,
        r#"{"other": ["patterns"]}"#,
        "3",
    ] {
        assert_eq!(removed(consent), 2, "{consent}: the key goes");
    }
}

/// The Windows list of `remote.json` for `yaat`, and the macOS builder `mac-1` with its own.
const PC: &str = r#""repos": {"yaat": ["cargo build*"]},
    "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["cargo clippy*"]}}]"#;

/// No list of `remote.json` that names a repo.
const UNLISTED: &str = r#""repos": {}"#;

/// A file declaring Windows patterns alone.
const WINDOWS: &str = "[patterns]\nwindows = ['cargo test*']\n";

/// A file with a problem, and the line of a run it keeps here.
const BAD: &str = "[patterns]\nwindows = ['']\n";
const BAD_LINE: &str = "gate: not routed: .gate/routing.toml: patterns.windows[0] is empty";

/// A gate at the root whose routing file holds `pc` and lets `yaat`'s file declare `kinds`, its file holding `text`.
fn gate(kinds: &str, pc: &str, text: Option<&str>) -> FakeFacts {
    let config = format!(r#"{{"host": "builder-1", {pc}, "siblings": {{"yaat": ["b"]}}, "repoRouting": {{"yaat": [{kinds}]}}}}"#);
    FakeFacts {
        config: Ok(Some(Config::parse(&config).expect("the fixture is usable"))),
        routing_files: text.into_iter().map(|text| (ROOT.to_owned(), read_lists(text.as_bytes()))).collect(),
        ..FakeFacts::at_root()
    }
}

/// [`gate`] consented the patterns.
fn consented(pc: &str, text: Option<&str>) -> FakeFacts {
    gate(r#""patterns""#, pc, text)
}

/// The builder and the pattern a route sends its run by; `None` when it sends none.
fn sent(route: Route) -> Option<RemoteRun> {
    match route {
        Route::Routed(run) | Route::Stage(run) => Some(*run),
        Route::Local { .. } | Route::Refused(_) => None,
    }
}

/// Where `command` goes under `facts`: the builder and the pattern, `None` when it stays here without a word.
fn goes(command: &[&str], facts: &FakeFacts) -> Option<(String, String)> {
    let route = decide(&heavy(&words(command)), facts);
    if route == (Route::Local { reason: None }) {
        return None;
    }
    let run = sent(route).expect("the run routes or stays here silently");
    Some((run.builder.alias, run.pattern))
}

fn to(builder: &str, pattern: &str) -> (String, String) {
    (builder.to_owned(), pattern.to_owned())
}

/// The line of `inputs` kept here or refused.
fn said(inputs: &Inputs<'_>, facts: &FakeFacts) -> String {
    match decide(inputs, facts) {
        Route::Local { reason } => reason.as_ref().map(LocalReason::line).expect("the run says why"),
        Route::Refused(refusal) => refusal.line(),
        Route::Routed(_) | Route::Stage(_) => String::new(),
    }
}

#[test]
fn without_the_consent_the_file_is_not_read_and_the_pc_s_lists_route() {
    let facts = gate("", PC, Some(WINDOWS));
    assert_eq!(goes(&["cargo", "build"], &facts), Some(to("builder-1", "cargo build*")));
    assert_eq!(goes(&["cargo", "test"], &facts), None);
    assert!(facts.routing_read.borrow().is_empty());
}

#[test]
fn a_consented_repo_with_no_declared_patterns_routes_by_the_pc_s_lists() {
    for text in [None, Some(""), Some("[patterns]\n"), Some("inputs = []\n")] {
        let facts = consented(PC, text);
        assert_eq!(goes(&["cargo", "build"], &facts), Some(to("builder-1", "cargo build*")), "{text:?}");
        assert_eq!(*facts.routing_read.borrow(), [ROOT], "{text:?}: read once");
        assert_eq!(
            goes(&["cargo", "clippy"], &consented(PC, text)),
            Some(to("mac-1", "cargo clippy*")),
            "{text:?}"
        );
    }
}

#[test]
fn a_consented_repo_in_no_list_is_opened_and_its_commands_run_here_silently() {
    let facts = consented(UNLISTED, None);
    assert_eq!(goes(&["cargo", "build"], &facts), None);
    assert_eq!(facts.siblings_read.get(), 1, "the worktree is opened");
    assert_eq!(*facts.matched_against.borrow(), Some(("cargo build".to_owned(), false)));
}

#[test]
fn a_declared_windows_list_replaces_the_pc_s_and_leaves_the_macos_one() {
    for (command, expected) in [
        ("test", Some(to("builder-1", "cargo test*"))),
        ("build", None),
        ("clippy", Some(to("mac-1", "cargo clippy*"))),
    ] {
        let facts = consented(PC, Some(WINDOWS));
        assert_eq!(goes(&["cargo", command], &facts), expected, "{command}");
        assert_eq!(*facts.routing_read.borrow(), [ROOT], "{command}: read once");
    }
}

#[test]
fn a_routed_entry_that_names_no_repo_takes_the_patterns_the_repo_s_own_file_declares() {
    let file = "[patterns]\nmacos = ['cargo clippy*']\n";
    let command = ["cargo", "clippy", "--workspace"];
    for repos in [r#", "repos": {}"#, ""] {
        let pc = format!(r#"{UNLISTED}, "builders": [{{"host": "mac-1", "os": "macos", "root": "/m"{repos}}}]"#);
        assert_eq!(
            goes(&command, &consented(&pc, Some(file))),
            Some(to("mac-1", "cargo clippy*")),
            "{repos:?}"
        );
        assert_eq!(goes(&command, &consented(&pc, None)), None, "{repos:?}");
    }
}

#[test]
fn a_repo_only_its_file_lists_routes() {
    assert_eq!(
        goes(&["cargo", "test"], &consented(UNLISTED, Some(WINDOWS))),
        Some(to("builder-1", "cargo test*"))
    );
}

#[test]
fn an_empty_declared_list_routes_nothing_to_that_system() {
    let empty = Some("[patterns]\nwindows = []\n");
    assert_eq!(goes(&["cargo", "build"], &consented(PC, empty)), None);
    assert_eq!(goes(&["cargo", "clippy"], &consented(PC, empty)), Some(to("mac-1", "cargo clippy*")));
}

#[test]
fn a_declared_macos_list_lists_a_mac_the_pc_gives_no_list() {
    let pc = r#""repos": {"yaat": ["cargo build*"]}, "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"other": ["x"]}}]"#;
    let facts = consented(pc, Some("[patterns]\nmacos = ['cargo test*']\n"));
    assert_eq!(goes(&["cargo", "test"], &facts), Some(to("mac-1", "cargo test*")));
}

#[test]
fn a_declared_list_goes_to_every_routed_builder_of_its_system() {
    let pc = r#""repos": {}, "builders": [
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["cargo build*"]}},
        {"host": "win-3", "os": "windows", "repos": {"other": ["x"]}},
        {"host": "win-4", "os": "windows", "routed": false, "repos": {"other": ["x"]}}]"#;
    let run = sent(decide(&heavy(&words(&["cargo", "test"])), &consented(pc, Some(WINDOWS)))).expect("the run routes");
    let mut aliases = vec![run.builder.alias];
    aliases.extend(run.later.into_iter().map(|later| later.alias));
    assert_eq!(aliases, ["win-2", "win-3", "builder-1"]);
}

#[test]
fn a_bad_file_keeps_every_command_here_saying_so_before_the_match() {
    for kinds in [r#""patterns""#, r#""requireSiblings""#, r#""inputs", "patterns""#] {
        for command in [["cargo", "build"], ["cargo", "nothing"]] {
            let facts = gate(kinds, PC, Some(BAD));
            assert_eq!(said(&heavy(&words(&command)), &facts), BAD_LINE, "{kinds} {command:?}");
            assert_eq!(*facts.matched_against.borrow(), None, "no pattern was asked, so no run is unmatched");
            assert_eq!(*facts.routing_read.borrow(), [ROOT], "read once");
        }
    }
    assert_eq!(said(&heavy(&words(&["cargo", "build"])), &consented(UNLISTED, Some(BAD))), BAD_LINE);
    let older = gate(r#""inputs""#, PC, Some(BAD));
    assert_eq!(goes(&["cargo", "nothing"], &older), None, "an older consent reads it after the match");
}

#[test]
fn a_bad_file_refuses_a_run_told_where_to_go_and_keeps_a_builder_only_one_with_its_reason() {
    let command = words(&["cargo", "test"]);
    let base = heavy(&command);
    for inputs in [
        Inputs {
            pin: Some("builder-1"),
            ..base
        },
        Inputs {
            os: Some(BuilderOs::Windows),
            ..base
        },
        Inputs {
            desktop_hidden: true,
            ..base
        },
    ] {
        let facts = consented(PC, Some(BAD));
        assert!(matches!(decide(&inputs, &facts), Route::Refused(_)), "{inputs:?}");
        assert!(
            said(&inputs, &facts).ends_with(".gate/routing.toml: patterns.windows[0] is empty"),
            "{inputs:?}"
        );
    }
    let only = Inputs { builder_only: true, ..base };
    assert!(matches!(
        decide(&only, &consented(PC, Some(BAD))),
        Route::Local {
            reason: Some(LocalReason::RepoRoutingDeclaration { .. })
        }
    ));
}

#[test]
fn a_bad_file_refuses_a_desktop_run() {
    let desktop = |allowed: &str| FakeFacts {
        desktop: read_desktop(b"patterns = ['cargo test*']"),
        ..consented(&format!(r#"{PC}, "desktop": {{"yaat": [{allowed}]}}"#), Some(BAD))
    };
    let allowed = r#""cargo test*""#;
    let route = decide(&heavy(&words(&["cargo", "test"])), &desktop(allowed));
    assert!(matches!(route, Route::Refused(PinRefusal::DesktopNotHere { .. })), "{route:?}");
    assert_eq!(
        said(&heavy(&words(&["cargo", "build"])), &desktop(allowed)),
        BAD_LINE,
        "no desktop command"
    );
    assert_eq!(said(&heavy(&words(&["cargo", "test"])), &desktop("")), BAD_LINE, "a desktop not allowed");
}

#[test]
fn patterns_declared_under_another_consent_leave_the_pc_s_list() {
    let facts = gate(r#""inputs""#, PC, Some(WINDOWS));
    assert_eq!(goes(&["cargo", "build"], &facts), Some(to("builder-1", "cargo build*")));
    assert_eq!(*facts.routing_read.borrow(), [ROOT], "read once, after the match");
}

#[test]
fn a_run_pinned_to_any_windows_builder_matches_the_file_s_list() {
    let pc = r#""repos": {}, "hosts": ["win-7"],
        "builders": [{"host": "win-4", "os": "windows", "routed": false, "repos": {"yaat": ["cargo build*"]}}]"#;
    let command = words(&["cargo", "test"]);
    let build = words(&["cargo", "build"]);
    for host in ["win-4", "win-7", "builder-1"] {
        let pinned = Inputs {
            pin: Some(host),
            ..heavy(&command)
        };
        let run = sent(decide(&pinned, &consented(pc, Some(WINDOWS)))).expect("the pinned run routes");
        assert_eq!((run.builder.alias.as_str(), run.pattern.as_str()), (host, "cargo test*"));
        let unlisted = Inputs {
            pin: Some(host),
            ..heavy(&build)
        };
        assert!(matches!(
            decide(&unlisted, &consented(pc, Some(WINDOWS))),
            Route::Refused(PinRefusal::NotRouted { .. })
        ));
    }
}

#[test]
fn a_run_given_an_os_matches_the_file_s_list_of_that_os() {
    let command = words(&["cargo", "test"]);
    let on = |os: BuilderOs| {
        decide(
            &Inputs {
                os: Some(os),
                ..heavy(&command)
            },
            &consented(PC, Some(WINDOWS)),
        )
    };
    assert_eq!(sent(on(BuilderOs::Windows)).map(|run| run.pattern), Some("cargo test*".to_owned()));
    assert!(matches!(on(BuilderOs::Macos), Route::Refused(PinRefusal::OsNoCandidate { .. })));
}

/// [`gate`] consented the answer on siblings, declaring the absent sibling `b`, with `requireSiblings` `required` on the PC.
fn without_sibling(required: &str, text: &str) -> FakeFacts {
    FakeFacts {
        siblings: Ok(words(&["b"])),
        ..gate(r#""requireSiblings""#, &format!(r#"{PC}, "requireSiblings": {required}"#), Some(text))
    }
}

#[test]
fn a_declared_requirement_keeps_a_run_without_its_sibling_here() {
    let route = decide(&heavy(&words(&["cargo", "build"])), &without_sibling("[]", "requireSiblings = true"));
    let absent = LocalReason::SiblingAbsent {
        names: words(&["b"]),
        problem: None,
    };
    assert_eq!(route, Route::Local { reason: Some(absent) });
}

#[test]
fn a_declared_false_lets_a_run_go_without_its_sibling_whatever_the_pc_says() {
    for required in [r#"["yaat"]"#, "3"] {
        let facts = without_sibling(required, "requireSiblings = false");
        let run = sent(decide(&heavy(&words(&["cargo", "build"])), &facts)).expect("the run routes");
        assert_eq!(run.absent_siblings, ["b"], "{required}");
        let silent = without_sibling(required, "");
        assert!(
            sent(decide(&heavy(&words(&["cargo", "build"])), &silent)).is_none(),
            "{required}: no answer declared"
        );
    }
}

/// [`consented`] facts of a commit whose stage may route.
fn stage(pc: &str, text: &str) -> FakeFacts {
    FakeFacts {
        commit_stage: true,
        ..consented(pc, Some(text))
    }
}

#[test]
fn a_commit_s_stage_routes_to_the_windows_builders_the_file_lists() {
    let commit = words(&["git", "commit"]);
    let facts = stage(UNLISTED, WINDOWS);
    let route = decide(&heavy(&commit), &facts);
    assert!(matches!(&route, Route::Stage(run) if run.builder.alias == "builder-1"), "{route:?}");
    assert_eq!(*facts.routing_read.borrow(), [ROOT], "read once");
    for (text, why) in [(BAD, "a bad file"), ("[patterns]\nmacos = ['*']\n", "no Windows list")] {
        let facts = stage(UNLISTED, text);
        assert_eq!(decide(&heavy(&commit), &facts), Route::Local { reason: None }, "{why}");
        assert_eq!(*facts.routing_read.borrow(), [ROOT], "{why}: read once");
    }
}

/// A worktree of the repo `tools`, whose file holds `text`, beside the gate's own, and where a command naming its script goes.
fn named_elsewhere(kinds: &str, text: &str) -> Route {
    let other = r"X:\dev\tools.wt\tools-1";
    let config = format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["x"]}}, "repoRouting": {{"tools": [{kinds}]}}}}"#);
    let facts = FakeFacts {
        config: Ok(Some(Config::parse(&config).expect("usable"))),
        trees: vec![PathBuf::from(other)],
        checkouts: vec![(PathBuf::from(other), "tools".to_owned())],
        routing_files: vec![("X:/dev/tools.wt/tools-1".to_owned(), read_lists(text.as_bytes()))],
        ..FakeFacts::at_root()
    };
    let script = format!(r"{other}\rt.ps1");
    decide(&heavy(&words(&["pwsh", "-File", &script, "test"])), &facts)
}

#[test]
fn another_worktree_is_matched_by_its_own_file_and_a_bad_one_there_says_nothing() {
    let matching = "[patterns]\nwindows = ['pwsh -File rt.ps1 test']\n";
    let tree = PathBuf::from(r"X:\dev\tools.wt\tools-1");
    let silent = Route::Local { reason: None };
    assert_eq!(
        named_elsewhere(r#""patterns""#, matching),
        Route::Local {
            reason: Some(LocalReason::OtherWorktree { tree })
        }
    );
    assert_eq!(named_elsewhere(r#""patterns""#, WINDOWS), silent, "no match there");
    assert_eq!(named_elsewhere(r#""patterns""#, BAD), silent, "a bad file there");
    assert_eq!(named_elsewhere(r#""inputs""#, matching), silent, "a repo nothing lists");
}

#[test]
fn a_later_candidate_reads_the_file_as_it_stands_at_the_fallback() {
    let pc = r#""repos": {}, "builders": [{"host": "win-2", "os": "windows", "repos": {"other": ["x"]}}]"#;
    let command = words(&["cargo", "test"]);
    let later = LaterCandidate { alias: "win-2".to_owned() };
    let tried = |kinds: &str, text: &str| later_run(&heavy(&command), &gate(kinds, pc, Some(text)), &later).map(|run| run.pattern);
    let skipped = |why: &str| Err(Some(why.to_owned()));
    let patterns = r#""patterns""#;
    assert_eq!(tried(patterns, "[patterns]\nwindows = ['cargo *']\n"), Ok("cargo *".to_owned()));
    assert_eq!(
        tried(patterns, "[patterns]\nwindows = []\n"),
        skipped("none of its patterns matches the command now")
    );
    assert_eq!(
        tried(patterns, ""),
        skipped("neither remote.json nor .gate/routing.toml lists it for yaat now")
    );
    assert_eq!(tried(patterns, BAD), skipped(".gate/routing.toml: patterns.windows[0] is empty"));
}

#[test]
fn a_stage_s_later_candidate_reads_the_file_as_it_stands_at_the_fallback() {
    let commit = words(&["git", "commit"]);
    let later = LaterCandidate {
        alias: "builder-1".to_owned(),
    };
    let tried = |text: &str| later_stage_run(&heavy(&commit), &stage(UNLISTED, text), &later).map(|run| run.builder.alias);
    assert_eq!(tried(WINDOWS), Ok("builder-1".to_owned()));
    assert_eq!(
        tried(""),
        Err(Some("neither remote.json nor .gate/routing.toml lists it for yaat now".to_owned()))
    );
    assert_eq!(tried(BAD), Err(Some(".gate/routing.toml: patterns.windows[0] is empty".to_owned())));
}

#[test]
fn a_consented_repo_has_a_warm_up_target_whatever_lists_it() {
    let found = |facts: &FakeFacts| {
        let config = facts.config.clone().expect("usable").expect("there is one");
        target(&config, place_at(""), facts).map(|target| target.builder.alias)
    };
    for text in [None, Some(WINDOWS), Some("[patterns]\nmacos = []\n")] {
        let facts = consented(UNLISTED, text);
        assert_eq!(found(&facts), Ok("builder-1".to_owned()), "{text:?}");
        assert_eq!(*facts.routing_read.borrow(), [ROOT], "{text:?}: read once");
    }
    assert!(matches!(
        found(&consented(UNLISTED, Some(BAD))),
        Err(Some(LocalReason::RepoRoutingDeclaration { .. }))
    ));
    assert_eq!(found(&gate(r#""inputs""#, UNLISTED, Some(WINDOWS))), Err(None));
}

#[test]
fn a_carried_sibling_s_file_gives_its_inputs_and_no_pattern() {
    let root = sibling_root("b");
    let config = format!(r#"{{"host": "builder-1", {PC}, "siblings": {{"yaat": ["b"]}}, "repoRouting": {{"b": ["patterns"]}}}}"#);
    let facts = FakeFacts {
        config: Ok(Some(Config::parse(&config).expect("usable"))),
        siblings: Ok(words(&["b"])),
        present: vec![root.clone()],
        routing_files: vec![(root, read_lists(BAD.as_bytes()))],
        ..FakeFacts::at_root()
    };
    assert_eq!(goes(&["cargo", "build"], &facts), Some(to("builder-1", "cargo build*")));
    assert!(facts.routing_read.borrow().is_empty());
}

#[test]
fn a_file_is_noted_once_where_a_target_takes_its_settings_and_never_for_a_command_kept_here() {
    let noted = |facts: &FakeFacts, command: &[&str]| {
        let _ = decide(&heavy(&words(command)), facts);
        facts.routing_taken.borrow().clone()
    };
    assert_eq!(noted(&consented(PC, Some(WINDOWS)), &["cargo", "test"]), [ROOT], "a routed run");
    assert_eq!(noted(&stage(UNLISTED, WINDOWS), &["git", "commit"]), [ROOT], "a commit's stage");
    let none = Vec::<String>::new();
    assert_eq!(noted(&consented(PC, Some(WINDOWS)), &["cargo", "build"]), none, "an unmatched run");
    assert_eq!(noted(&consented(PC, Some(BAD)), &["cargo", "test"]), none, "a bad file");
    assert_eq!(noted(&stage(UNLISTED, BAD), &["git", "commit"]), none, "a commit with a bad file");
}

#[test]
fn an_unmatched_command_is_judged_declared_local_without_the_file() {
    let facts = consented(PC, Some(WINDOWS));
    let command = words(&["cargo", "build"]);
    assert!(!heavy(&command).declared_local(&place_at(""), &facts));
    assert!(facts.routing_read.borrow().is_empty());
}

#[test]
fn a_match_names_the_list_that_holds_its_pattern() {
    let listed = |text: &str, command: &str| {
        let facts = consented(PC, Some(text));
        let config = facts.config.clone().expect("usable").expect("there is one");
        let view = config_at(&config, &place_at(""), &facts).expect("the file reads");
        pattern_and_list_for(&view, "yaat", command)
    };
    let of = |pattern: &str, list: &str| Some((pattern.to_owned(), list.to_owned()));
    assert_eq!(listed(WINDOWS, "cargo test"), of("cargo test*", "patterns.windows of .gate/routing.toml"));
    assert_eq!(listed(WINDOWS, "cargo clippy"), of("cargo clippy*", "builders[0].repos.yaat"));
    assert_eq!(
        listed("[patterns]\nmacos = ['x']\n", "x"),
        of("x", "patterns.macos of .gate/routing.toml")
    );
    assert_eq!(listed("", "cargo build"), of("cargo build*", "repos.yaat"));
}

#[test]
fn the_file_s_patterns_shadow_the_lists_of_the_system_they_are_declared_for() {
    let shadow = |os: BuilderOs, repo: &str, facts: &FakeFacts| {
        let config = facts.config.clone().expect("usable").expect("there is one");
        shadowing_patterns(os, repo, &config, &place_at(""), facts)
    };
    let declared = consented(PC, Some(WINDOWS));
    assert_eq!(shadow(BuilderOs::Windows, "YAAT", &declared).as_deref(), Some(".gate/routing.toml"));
    assert_eq!(shadow(BuilderOs::Macos, "yaat", &declared), None, "no list for that system");
    assert_eq!(shadow(BuilderOs::Windows, "other", &declared), None, "another repo");
    let inputs = gate(r#""inputs""#, PC, Some(WINDOWS));
    assert_eq!(shadow(BuilderOs::Windows, "yaat", &inputs), None, "no consent");
}

/// Another worktree of `yaat`, as a command spells it and as its root is read.
const OTHER: &str = r"X:\dev\yaat.wt\other";
const OTHER_ROOT: &str = "X:/dev/yaat.wt/other";

/// Matches only the relative form of the path, so only a command rewritten against the tree that holds it.
const NINJA: &str = "[patterns]\nwindows = ['ninja -f build.ninja*']\n";

/// [`consented`] beside the worktree [`OTHER`], each of the two holding the routing file given for it.
fn two_trees(own: Option<&str>, other: Option<&str>) -> FakeFacts {
    let mut facts = consented(PC, own);
    facts
        .routing_files
        .extend(other.map(|text| (OTHER_ROOT.to_owned(), read_lists(text.as_bytes()))));
    facts.trees = vec![PathBuf::from(OTHER)];
    facts.checkouts = vec![(PathBuf::from(OTHER), "yaat".to_owned())];
    facts
}

/// Whether `command` stays here naming `--cd` into [`OTHER`]; it stays here without a word otherwise.
fn told_to_cd(command: &[&str], facts: &FakeFacts) -> bool {
    let route = decide(&heavy(&words(command)), facts);
    let there = LocalReason::OtherWorktree { tree: PathBuf::from(OTHER) };
    let told = route == Route::Local { reason: Some(there) };
    assert!(told || route == Route::Local { reason: None }, "{command:?}: {route:?}");
    told
}

#[test]
fn another_worktree_with_no_file_is_not_judged_by_this_tree_s_file() {
    let ninja = format!(r"{OTHER}\build.ninja");
    let manifest = format!(r"{OTHER}\Cargo.toml");
    assert!(
        !told_to_cd(&["ninja", "-f", &ninja], &two_trees(Some(NINJA), None)),
        "this tree's pattern"
    );
    assert!(
        told_to_cd(&["cargo", "build", &manifest], &two_trees(Some(NINJA), None)),
        "remote.json's pattern"
    );
}

#[test]
fn another_worktree_with_a_file_of_its_own_is_judged_by_it() {
    const MAKE: &str = "[patterns]\nwindows = ['make -f build.mk*']\n";
    let ninja = format!(r"{OTHER}\build.ninja");
    let make = format!(r"{OTHER}\build.mk");
    assert!(told_to_cd(&["make", "-f", &make], &two_trees(Some(NINJA), Some(MAKE))));
    assert!(!told_to_cd(&["ninja", "-f", &ninja], &two_trees(Some(NINJA), Some(MAKE))));
}
