//! The repo's own routing declaration, `.gate/routing.toml`: the input globs it names and the problems it can have, and
//! what the decision makes of it under `remote.json`'s consent.

use gate_router::routing_file::{inputs_line, read_inputs, reads_whole, shadowing_file};
use gate_router::{BuilderOs, Config, Facts, Inputs, LocalReason, PinRefusal, RemoteRun, Route, decide, later_run};

use crate::support::{FakeFacts, ROOT, heavy, sibling_root, words};

fn declared(bytes: &[u8]) -> Option<Vec<String>> {
    read_inputs(bytes).expect("the declaration reads")
}

fn problem(bytes: &[u8]) -> String {
    read_inputs(bytes).expect_err("the declaration has a problem")
}

/// A declaration of the one glob `entry`, written so TOML reads it as it is.
fn one(entry: &str) -> Vec<u8> {
    format!("inputs = ['{entry}']\n").into_bytes()
}

#[test]
fn a_routing_file_lists_its_input_globs() {
    for entry in ["game/Content/Imported/**", "data/**", "src/*/secrets.json", "vendor-build/**"] {
        assert_eq!(declared(&one(entry)), Some(words(&[entry])), "{entry}");
    }
    assert_eq!(declared(b"\xef\xbb\xbfinputs = ['a/**', 'b']\n"), Some(words(&["a/**", "b"])));
}

#[test]
fn a_routing_file_without_the_key_is_told_from_an_empty_list() {
    assert_eq!(declared(b""), None);
    assert_eq!(declared(b"# nothing\n"), None);
    assert_eq!(declared(b"inputs = []\n"), Some(Vec::new()));
}

#[test]
fn a_routing_file_past_64_entries_is_a_problem() {
    let list = |count: usize| (0..count).map(|index| format!("'f{index}'")).collect::<Vec<_>>().join(", ");
    let full = declared(format!("inputs = [{}]\n", list(64)).as_bytes());
    assert_eq!(full.map(|globs| globs.len()), Some(64));
    assert_eq!(problem(format!("inputs = [{}]\n", list(65)).as_bytes()), "declares more than 64 inputs");
}

#[test]
fn a_glob_the_routing_file_may_not_declare_is_a_problem_naming_it() {
    let bracket = "is not a valid input glob: '[' and ']' are not allowed";
    let backslash = r"holds a \, where names are separated by /";
    let dots = "holds a . or .. name";
    let guarded = "holds a .gate or .claude name";
    let wild = "holds a wildcard in its first name";
    for (entry, why) in [
        ("data/[ab]", bracket),
        ("data/[a", "is not a valid wildcard pattern"),
        ("data/a]", bracket),
        (r"data\keys.json", backslash),
        ("/data/**", "starts with /"),
        ("C:/data/**", "starts with a drive letter"),
        ("c:data", "starts with a drive letter"),
        ("./data/**", dots),
        ("data/../other", dots),
        ("..", dots),
        (".gate/local.toml", guarded),
        ("data/.GATE/x", guarded),
        (".claude/**", guarded),
        ("data/.Claude", guarded),
        ("**", wild),
        ("*/keys.json", wild),
        ("dat?/keys.json", wild),
    ] {
        let mut bytes = b"inputs = ['ok', ".to_vec();
        bytes.extend(format!("'{entry}']\n").into_bytes());
        assert_eq!(problem(&bytes), format!("inputs[1] {why}: {entry:?}"), "{entry}");
    }
}

#[test]
fn a_routing_file_that_does_not_read_is_a_problem() {
    assert_eq!(problem(b"inputs = []\noutputs = []\n"), "outputs is not a key (inputs)");
    assert_eq!(problem(b"inputs = 'data/**'\n"), "inputs is not an array (TOML string)");
    assert_eq!(problem(b"inputs = ['']\n"), "inputs[0] is empty");
    assert_eq!(problem(b"inputs = [3]\n"), "inputs[0] is not a string (TOML integer)");
    assert!(problem(b"inputs = [\n").starts_with("line "), "no TOML");
    assert!(problem(b"inputs = ['\xff']\n").starts_with("not valid UTF-8 ("), "no UTF-8");
}

#[test]
fn the_line_of_a_file_that_gave_the_list_names_it_escaped() {
    assert_eq!(inputs_line(".gate/routing.toml"), "gate: inputs from .gate/routing.toml");
    assert_eq!(inputs_line("X:/a\u{1b}/routing.toml"), r"gate: inputs from X:/a\u{1b}/routing.toml");
}

/// A routing file sending every command of `yaat` to `builder-1`, allowing it the sibling `b`, listing an input of each
/// repo, with the keys `extra`, each with its leading comma.
fn config(extra: &str) -> Config {
    let text = format!(
        r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "siblings": {{"yaat": ["b"]}},
            "inputs": {{"yaat": ["pc.json"], "b": ["pc-b.json"]}}{extra}}}"#
    );
    Config::parse(&text).expect("the fixture is usable")
}

/// The consent of `yaat`, in another letter case.
const YAAT: &str = r#", "repoRouting": {"Yaat": ["inputs"]}"#;
/// The consent of the sibling `b` alone.
const B: &str = r#", "repoRouting": {"b": ["inputs"]}"#;
/// The consent of both.
const BOTH: &str = r#", "repoRouting": {"yaat": ["inputs"], "b": ["inputs"]}"#;

/// What a declaration gives: its globs, `None` for a file with no list, or its problem.
type Read<'a> = Result<Option<&'a [&'a str]>, &'a str>;

/// A gate at the root whose routing file holds `extra`, each `(root, read)` of `files` a tree's own declaration.
fn facts(extra: &str, files: &[(&str, Read<'_>)]) -> FakeFacts {
    let read = |read: Read<'_>| read.map(|globs| globs.map(words)).map_err(str::to_owned);
    FakeFacts {
        config: Ok(Some(config(extra))),
        routing_files: files.iter().map(|(root, file)| ((*root).to_owned(), read(*file))).collect(),
        ..FakeFacts::at_root()
    }
}

/// [`facts`] of a worktree beside its declared sibling `b`.
fn pair_facts(extra: &str, files: &[(&str, Read<'_>)]) -> FakeFacts {
    FakeFacts {
        siblings: Ok(words(&["b"])),
        present: vec![sibling_root("b")],
        ..facts(extra, files)
    }
}

/// The run `route` sends to a builder, a commit's stage among them; `None` when it sends none.
fn sent(route: Route) -> Option<RemoteRun> {
    match route {
        Route::Routed(run) | Route::Stage(run) => Some(*run),
        Route::Local { .. } | Route::Refused(_) => None,
    }
}

/// The run of `cargo build` under `facts`, which must route.
fn run(facts: &FakeFacts) -> RemoteRun {
    sent(decide(&heavy(&words(&["cargo", "build"])), facts)).expect("the command routes")
}

/// The line of `cargo build` under `facts`, which must stay here saying why.
fn kept(facts: &FakeFacts) -> String {
    let route = decide(&heavy(&words(&["cargo", "build"])), facts);
    let reason = match route {
        Route::Local { reason } => reason,
        Route::Refused(_) | Route::Routed(_) | Route::Stage(_) => None,
    };
    reason.as_ref().map(LocalReason::line).expect("the command stays here saying why")
}

/// The run and its one sibling's input globs.
fn pair_inputs(facts: &FakeFacts) -> (Vec<String>, Vec<String>) {
    let run = run(facts);
    let sibling = run.siblings.into_iter().next().expect("the sibling is carried");
    (run.inputs, sibling.inputs)
}

#[test]
fn a_repo_without_the_consent_never_has_its_routing_file_read() {
    let bad: [(&str, Read<'_>); 1] = [(ROOT, Err("bad"))];
    for extra in [
        "",
        B,
        r#", "repoRouting": {"yaat": []}"#,
        r#", "repoRouting": {"yaat": ["outputs"]}"#,
        r#", "repoRouting": 3"#,
    ] {
        let facts = facts(extra, &bad);
        assert_eq!(run(&facts).inputs, ["pc.json"], "{extra}");
        assert!(facts.routing_read.borrow().is_empty(), "{extra}");
    }
}

#[test]
fn a_consented_routing_file_s_list_replaces_the_pc_s() {
    for (case, file, expected) in [
        ("no file", None, &["pc.json"][..]),
        ("no inputs key", Some(None), &["pc.json"]),
        ("a list", Some(Some(&["data/**", "keys.json"][..])), &["data/**", "keys.json"]),
        ("an empty list", Some(Some(&[][..])), &[]),
    ] {
        let files: Vec<(&str, Read<'_>)> = file.into_iter().map(|globs| (ROOT, Ok(globs))).collect();
        let facts = facts(YAAT, &files);
        assert_eq!(run(&facts).inputs, expected, "{case}");
        assert_eq!(*facts.routing_read.borrow(), [ROOT], "{case}: read once");
    }
}

#[test]
fn a_run_names_the_file_each_tree_s_list_came_from() {
    let sibling = sibling_root("b");
    let own: (&str, Read<'_>) = (ROOT, Ok(Some(&["own/**"])));
    let beside: (&str, Read<'_>) = (&sibling, Ok(Some(&[])));
    let beside_file = format!("{sibling}/.gate/routing.toml");
    for (case, extra, files, expected) in [
        ("no consent", "", vec![], (None, None)),
        ("consent and no file", BOTH, vec![], (None, None)),
        ("no inputs key", BOTH, vec![(ROOT, Ok(None))], (None, None)),
        ("the worktree declares", BOTH, vec![own], (Some(".gate/routing.toml"), None)),
        (
            "the sibling declares an empty list",
            BOTH,
            vec![beside],
            (None, Some(beside_file.as_str())),
        ),
    ] {
        let run = run(&pair_facts(extra, &files));
        let named = (run.inputs_file.as_deref(), run.siblings[0].inputs_file.as_deref());
        assert_eq!(named, expected, "{case}");
    }
}

#[test]
fn a_routing_declaration_shadows_the_pc_s_list_only_where_it_governs() {
    let list: Read<'_> = Ok(Some(&["own/**"]));
    let own = Some(".gate/routing.toml");
    for (case, repo, extra, file, expected) in [
        ("its own repo", "yaat", YAAT, Some(list), own),
        ("another letter case", "YAAT", YAAT, Some(list), own),
        ("an empty list", "yaat", YAAT, Some(Ok(Some(&[][..]))), own),
        ("another repo", "b", BOTH, Some(list), None),
        ("no consent", "yaat", B, Some(list), None),
        ("no file", "yaat", YAAT, None, None),
        ("no inputs key", "yaat", YAAT, Some(Ok(None)), None),
        ("a problem", "yaat", YAAT, Some(Err("bad")), None),
    ] {
        let files: Vec<(&str, Read<'_>)> = file.into_iter().map(|read| (ROOT, read)).collect();
        let facts = facts(extra, &files);
        let place = facts.place().expect("the place reads").expect("there is a worktree");
        assert_eq!(shadowing_file(repo, &config(extra), &place, &facts).as_deref(), expected, "{case}");
    }
}

#[test]
fn a_file_with_a_bad_entry_still_reads_whole_and_one_that_is_no_toml_does_not() {
    for whole in [&b""[..], b"inputs = ['a/**']\n", b"inputs = ['/a']\n", b"outputs = []\n"] {
        assert!(reads_whole(whole), "{whole:?}");
    }
    for broken in [&b"inputs = [\n"[..], b"inputs = ['\xff']\n"] {
        assert!(!reads_whole(broken), "{broken:?}");
    }
}

#[test]
fn a_bad_routing_file_keeps_the_run_here_saying_so() {
    let facts = facts(YAAT, &[(ROOT, Err("line 1, column 3:\r\n  bad\u{1b}[31m"))]);
    assert_eq!(kept(&facts), r"gate: not routed: .gate/routing.toml: line 1, column 3: bad\u{1b}[31m");
}

#[test]
fn a_run_told_where_to_go_is_refused_for_a_bad_routing_file() {
    let command = words(&["cargo", "build"]);
    let pinned = Inputs {
        pin: Some("builder-1"),
        ..heavy(&command)
    };
    let on_windows = Inputs {
        os: Some(BuilderOs::Windows),
        ..heavy(&command)
    };
    for (option, inputs) in [("--builder", pinned), ("--os", on_windows)] {
        let line = match decide(&inputs, &facts(YAAT, &[(ROOT, Err("bad"))])) {
            Route::Refused(refusal) => Some(refusal.line()),
            Route::Local { .. } | Route::Routed(_) | Route::Stage(_) => None,
        };
        let line = line.expect("the run is refused");
        assert!(line.ends_with(".gate/routing.toml: bad"), "{option}: {line}");
        let good = decide(&inputs, &facts(YAAT, &[(ROOT, Ok(Some(&["data/**"])))]));
        assert_eq!(sent(good).map(|run| run.inputs), Some(words(&["data/**"])), "{option}");
    }
}

/// The gate refuses a run given `--lock` for the reason the decision keeps it here.
#[test]
fn a_builder_only_run_is_kept_for_a_bad_routing_file_and_refused_with_it() {
    let command = words(&["cargo", "build"]);
    let inputs = Inputs {
        builder_only: true,
        ..heavy(&command)
    };
    let reason = LocalReason::RepoRoutingDeclaration {
        file: ".gate/routing.toml".to_owned(),
        problem: "bad".to_owned(),
    };
    let route = decide(&inputs, &facts(YAAT, &[(ROOT, Err("bad"))]));
    assert_eq!(
        route,
        Route::Local {
            reason: Some(reason.clone())
        }
    );
    assert_eq!(
        PinRefusal::builder_only_kept_here("--lock", "x", Some(&reason)).line(),
        "gate: --lock x cannot route this run: .gate/routing.toml: bad"
    );
}

#[test]
fn each_tree_of_a_pair_takes_its_list_from_its_own_file_under_its_own_consent() {
    let sibling = sibling_root("b");
    let own: (&str, Read<'_>) = (ROOT, Ok(Some(&["own/**"])));
    let beside: (&str, Read<'_>) = (&sibling, Ok(Some(&["beside/**"])));
    for (case, extra, files, expected) in [
        ("only the sibling declares", BOTH, vec![beside], ("pc.json", "beside/**")),
        ("both declare", BOTH, vec![own, beside], ("own/**", "beside/**")),
        ("only the sibling is consented", B, vec![own, beside], ("pc.json", "beside/**")),
        ("only the worktree is consented", YAAT, vec![own, beside], ("own/**", "pc-b.json")),
    ] {
        let expected = (words(&[expected.0]), words(&[expected.1]));
        assert_eq!(pair_inputs(&pair_facts(extra, &files)), expected, "{case}");
    }
}

#[test]
fn a_sibling_s_bad_routing_file_keeps_the_run_here_naming_its_full_path() {
    let sibling = sibling_root("b");
    let facts = pair_facts(B, &[(&sibling, Err("bad"))]);
    assert_eq!(kept(&facts), format!("gate: not routed: {sibling}/.gate/routing.toml: bad"));
}

#[test]
fn a_commit_stage_reads_its_siblings_routing_files_and_never_its_own() {
    let command = words(&["git", "commit", "-m", "x"]);
    let sibling = sibling_root("b");
    let own_bad = FakeFacts {
        commit_stage: true,
        ..pair_facts(BOTH, &[(ROOT, Err("bad")), (&sibling, Ok(Some(&["beside/**"])))])
    };
    let run = sent(decide(&heavy(&command), &own_bad)).expect("the commit's stage routes");
    assert_eq!(run.inputs, Vec::<String>::new());
    assert_eq!(run.siblings[0].inputs, ["beside/**"]);
    assert_eq!(*own_bad.routing_read.borrow(), [sibling.as_str()]);

    let sibling_bad = FakeFacts {
        commit_stage: true,
        ..pair_facts(BOTH, &[(&sibling, Err("bad"))])
    };
    assert_eq!(
        decide(&heavy(&command), &sibling_bad),
        Route::Local { reason: None },
        "the hooks run here"
    );
}

#[test]
fn a_later_candidate_reads_the_routing_file_as_it_stands_at_the_fallback() {
    let extra = format!(r#"{YAAT}, "builders": [{{"host": "win-2", "os": "windows", "repos": {{"yaat": ["*"]}}}}]"#);
    let command = words(&["cargo", "build"]);
    let first = run(&facts(&extra, &[(ROOT, Ok(Some(&["old/**"])))]));
    assert_eq!(first.inputs, ["old/**"]);

    let later = |file: Read<'_>| later_run(&heavy(&command), &facts(&extra, &[(ROOT, file)]), &first.later[0]);

    assert_eq!(later(Ok(Some(&["new/**"]))).map(|run| run.inputs), Ok(words(&["new/**"])));
    let skipped = later(Err("bad")).map(|run| run.inputs);
    assert_eq!(skipped, Err(Some(".gate/routing.toml: bad".to_owned())));
}
