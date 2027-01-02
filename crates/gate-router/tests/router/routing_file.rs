//! The repo's own routing declaration, `.gate/routing.toml`: the glob lists it declares and the problems it can have, and
//! what the decision makes of it under `remote.json`'s consent.

use gate_router::routing_file::{DeclaredFile, DeclaredLists, Kinds, ListKind, read_lists, reads_whole, shadowing_file};
use gate_router::{
    BuilderOs, CARGO_OUTPUTS, CARRIED_INPUT, Config, DECLARED_NO_OUTPUTS_LINE, Declared, Facts, Inputs, LocalReason, PinRefusal, RemoteRun, Route,
    decide, later_run,
};

use crate::support::{FakeFacts, ROOT, heavy, sibling_root, words};

fn lists(bytes: &[u8]) -> DeclaredLists {
    read_lists(bytes).expect("the declaration reads")
}

fn declared(bytes: &[u8]) -> Option<Vec<String>> {
    lists(bytes).inputs
}

fn problem(bytes: &[u8]) -> String {
    read_lists(bytes).expect_err("the declaration has a problem")
}

/// A declaration of the one glob `entry` under the key `kind`, written so TOML reads it as it is.
fn one_of(kind: ListKind, entry: &str) -> Vec<u8> {
    format!("{} = ['{entry}']\n", kind.name()).into_bytes()
}

/// A declaration of the one input glob `entry`.
fn one(entry: &str) -> Vec<u8> {
    one_of(ListKind::Inputs, entry)
}

/// The two kinds a run brings back.
const BROUGHT_BACK: [ListKind; 2] = [ListKind::Outputs, ListKind::FailureOutputs];

/// The kinds that are lists of file globs.
const GLOB_KINDS: [ListKind; 3] = [ListKind::Inputs, ListKind::Outputs, ListKind::FailureOutputs];

/// Lists of the one `kind` of [`GLOB_KINDS`], holding `globs`.
fn only(kind: ListKind, globs: &[&str]) -> DeclaredLists {
    let given = |of: ListKind| (kind == of).then(|| words(globs));
    DeclaredLists {
        inputs: given(ListKind::Inputs),
        outputs: given(ListKind::Outputs),
        failure_outputs: given(ListKind::FailureOutputs),
        ..DeclaredLists::default()
    }
}

#[test]
fn each_key_of_a_routing_file_is_read_as_its_own_list() {
    for kind in GLOB_KINDS {
        let name = kind.name();
        assert_eq!(lists(&one_of(kind, "a/**")), only(kind, &["a/**"]), "{name}");
        assert_eq!(lists(format!("{name} = []\n").as_bytes()), only(kind, &[]), "{name}: an empty list");
    }
    assert_eq!(lists(b""), DeclaredLists::default());
    let all = lists(b"failureOutputs = ['f/*.dmp']\noutputs = ['o/**', 'p/**']\ninputs = []\n");
    let expected = DeclaredLists {
        inputs: Some(Vec::new()),
        outputs: Some(words(&["o/**", "p/**"])),
        failure_outputs: Some(words(&["f/*.dmp"])),
        ..DeclaredLists::default()
    };
    assert_eq!(all, expected);
}

#[test]
fn a_routing_file_may_declare_every_shape_of_output_glob_in_use() {
    for entry in [
        "**/bin/**",
        "**/.godot/mono/temp/bin/**",
        "spikes/godot-*/.godot/*.cfg",
        ".tmp/*.jsonl",
        ".tmp/*-stills/**",
        "src/Intrigue.Client/.godot/imported/**",
        "spikes/unreal/Plugins/**/Binaries/Win64/*.dll",
        "out/unreal/pkg/**",
        ".tmp/out/**",
    ] {
        for kind in BROUGHT_BACK {
            assert_eq!(lists(&one_of(kind, entry)), only(kind, &[entry]), "{entry}");
        }
    }
}

#[test]
fn an_output_glob_the_routing_file_may_not_declare_is_a_problem_naming_it() {
    let wild = "holds a wildcard in every name";
    for (entry, why) in [
        ("**", wild),
        ("*", wild),
        ("**/*.json", wild),
        ("?", wild),
        ("**/", wild),
        ("**//*", wild),
        ("/out/**", "starts with /"),
        ("X:/out/**", "starts with a drive letter"),
        (r"out\**", r"holds a \, where names are separated by /"),
        ("../out/**", "holds a . or .. name"),
        ("./out/**", "holds a . or .. name"),
        (".gate/**", "holds a .gate or .claude name"),
        ("x/.claude/**", "holds a .gate or .claude name"),
        ("x/.GATE/**", "holds a .gate or .claude name"),
        ("out/[ab]/**", "is not a valid output glob: '[' and ']' are not allowed"),
        ("out/[a", "is not a valid wildcard pattern"),
    ] {
        for kind in BROUGHT_BACK {
            let name = kind.name();
            let bytes = format!("{name} = ['ok', '{entry}']\n");
            assert_eq!(problem(bytes.as_bytes()), format!("{name}[1] {why}: {entry:?}"), "{entry}");
        }
    }
    for kind in BROUGHT_BACK {
        assert_eq!(problem(&one_of(kind, "")), format!("{}[0] is empty", kind.name()));
    }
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
    for kind in GLOB_KINDS {
        let name = kind.name();
        let full = lists(format!("{name} = [{}]\n", list(64)).as_bytes());
        let [inputs, outputs, failure_outputs] = [full.inputs, full.outputs, full.failure_outputs];
        let read = inputs.or(outputs).or(failure_outputs);
        assert_eq!(read.map(|globs| globs.len()), Some(64), "{name}");
        let past = problem(format!("{name} = [{}]\n", list(65)).as_bytes());
        assert_eq!(past, format!("declares more than 64 {name}"));
    }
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
    assert_eq!(
        problem(b"inputs = []\npattern = []\n"),
        "pattern is not a key (inputs, outputs, failureOutputs, noOutputs, carriedFolders, sendBuild, patterns, requireSiblings)"
    );
    assert_eq!(problem(b"outputs = 'data/**'\n"), "outputs is not an array (TOML string)");
    assert_eq!(problem(b"inputs = 'data/**'\n"), "inputs is not an array (TOML string)");
    assert_eq!(problem(b"inputs = ['']\n"), "inputs[0] is empty");
    assert_eq!(problem(b"inputs = [3]\n"), "inputs[0] is not a string (TOML integer)");
    assert!(problem(b"inputs = [\n").starts_with("line "), "no TOML");
    assert!(problem(b"inputs = ['\xff']\n").starts_with("not valid UTF-8 ("), "no UTF-8");
}

#[test]
fn the_line_of_a_file_that_gave_the_list_names_it_escaped() {
    let inputs = Kinds {
        inputs: true,
        ..Kinds::default()
    };
    let lines = |file: &str| {
        let lists = only(ListKind::Inputs, &[]);
        DeclaredFile {
            file: file.to_owned(),
            lists,
            source: Vec::new(),
        }
        .lines(inputs, true)
    };
    assert_eq!(lines(".gate/routing.toml"), ["gate: inputs from .gate/routing.toml"]);
    assert_eq!(lines("X:/a\u{1b}/routing.toml"), [r"gate: inputs from X:/a\u{1b}/routing.toml"]);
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

/// What a declaration gives: its input globs, `None` for a file with no list, or its problem.
type Read<'a> = Result<Option<&'a [&'a str]>, &'a str>;

/// A gate at the root whose routing file holds `extra`, each `(root, read)` of `files` a tree's own declaration.
fn facts(extra: &str, files: &[(&str, Read<'_>)]) -> FakeFacts {
    let lists = |globs: Option<&[&str]>| DeclaredLists {
        inputs: globs.map(words),
        ..DeclaredLists::default()
    };
    let read = |read: Read<'_>| read.map(lists).map_err(str::to_owned);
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
        r#", "repoRouting": {"yaat": ["pattern"]}"#,
        r#", "repoRouting": {"yaat": ["inputs", "outputs", "pattern"]}"#,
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
        let shadow = shadowing_file(ListKind::Inputs, repo, &config(extra), &place, &facts);
        assert_eq!(shadow.as_deref(), expected, "{case}");
    }
}

#[test]
fn a_file_with_a_bad_entry_still_reads_whole_and_one_that_is_no_toml_does_not() {
    for whole in [&b""[..], b"inputs = ['a/**']\n", b"inputs = ['/a']\n", b"patterns = []\n"] {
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
fn a_commit_stage_carries_each_tree_s_consented_list_and_a_bad_own_file_gives_the_pc_s() {
    let command = words(&["git", "commit", "-m", "x"]);
    let sibling = sibling_root("b");
    let beside: (&str, Read<'_>) = (&sibling, Ok(Some(&["beside/**"])));
    for (case, own, expected, file) in [
        ("the own file declares", Ok(Some(&["own/**"][..])), "own/**", Some(".gate/routing.toml")),
        ("the own file is bad", Err("bad"), "pc.json", None),
    ] {
        let stage = FakeFacts {
            commit_stage: true,
            ..pair_facts(BOTH, &[(ROOT, own), beside])
        };
        let run = sent(decide(&heavy(&command), &stage)).expect("the commit's stage routes");
        assert_eq!((run.inputs, run.inputs_file.as_deref()), (words(&[expected]), file), "{case}");
        assert_eq!(run.siblings[0].inputs, ["beside/**"], "{case}");
        assert_eq!(*stage.routing_read.borrow(), [sibling.as_str(), ROOT], "{case}");
    }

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

/// The PC's own lists of `yaat` for what a run brings back.
const PC_LISTS: &str = r#", "outputs": {"yaat": ["pc/**"]}, "failureOutputs": {"yaat": ["pc/*.dmp"]}"#;

/// The `repoRouting` key consenting `yaat` to `kinds`, a JSON array, with its leading comma.
fn consent(kinds: &str) -> String {
    format!(r#", "repoRouting": {{"yaat": {kinds}}}"#)
}

/// A gate at the root whose routing file holds `extra`, the worktree's own declaration giving `file` when there is one.
fn listing(extra: &str, file: Option<&DeclaredLists>) -> FakeFacts {
    FakeFacts {
        routing_files: file.into_iter().map(|lists| (ROOT.to_owned(), Ok(lists.clone()))).collect(),
        ..facts(extra, &[])
    }
}

/// A file declaring one glob of its own in every list of files.
fn every_kind() -> DeclaredLists {
    DeclaredLists {
        inputs: Some(words(&["own.json"])),
        outputs: Some(words(&["own/**"])),
        failure_outputs: Some(words(&["own/*.dmp"])),
        ..DeclaredLists::default()
    }
}

/// The input, output and failure output globs of `run`.
fn carried(run: RemoteRun) -> [Vec<String>; 3] {
    [run.inputs, run.outputs, run.failure_outputs]
}

/// One glob of each kind: inputs, outputs, failure outputs.
fn globs(inputs: &str, outputs: &str, failure_outputs: &str) -> [Vec<String>; 3] {
    [words(&[inputs]), words(&[outputs]), words(&[failure_outputs])]
}

#[test]
fn without_a_file_or_without_the_consent_every_list_is_the_pc_s() {
    let every = consent(r#"["inputs", "outputs", "failureOutputs"]"#);
    let pc = globs("pc.json", "pc/**", "pc/*.dmp");
    let no_file = listing(&format!("{PC_LISTS}{every}"), None);
    assert_eq!(carried(run(&no_file)), pc, "no file");
    for extra in [String::new(), consent("[]"), consent(r#"["outputs", "pattern"]"#)] {
        let facts = listing(&format!("{PC_LISTS}{extra}"), Some(&every_kind()));
        assert_eq!(carried(run(&facts)), pc, "{extra}");
        assert!(facts.routing_read.borrow().is_empty(), "{extra}: never read");
    }
}

#[test]
fn a_consent_to_some_kinds_lets_the_file_set_those_alone() {
    for (kinds, expected) in [
        (r#"["inputs"]"#, globs("own.json", "pc/**", "pc/*.dmp")),
        (r#"["outputs"]"#, globs("pc.json", "own/**", "pc/*.dmp")),
        (r#"["failureOutputs"]"#, globs("pc.json", "pc/**", "own/*.dmp")),
        (r#"["outputs", "failureOutputs"]"#, globs("pc.json", "own/**", "own/*.dmp")),
        (r#"["failureOutputs", "inputs", "outputs"]"#, globs("own.json", "own/**", "own/*.dmp")),
    ] {
        let facts = listing(&format!("{PC_LISTS}{}", consent(kinds)), Some(&every_kind()));
        assert_eq!(carried(run(&facts)), expected, "{kinds}");
        assert_eq!(*facts.routing_read.borrow(), [ROOT], "{kinds}: read once");
    }
}

#[test]
fn each_key_the_file_lacks_keeps_the_pc_s_list_and_an_empty_one_brings_nothing_back() {
    let extra = format!("{PC_LISTS}{}", consent(r#"["inputs", "outputs", "failureOutputs"]"#));
    for (kind, expected) in [
        (ListKind::Outputs, [words(&["pc.json"]), Vec::new(), words(&["pc/*.dmp"])]),
        (ListKind::FailureOutputs, [words(&["pc.json"]), words(&["pc/**"]), Vec::new()]),
    ] {
        let run = run(&listing(&extra, Some(&only(kind, &[]))));
        assert_eq!(carried(run), expected, "{}", kind.name());
    }
    assert_eq!(
        carried(run(&listing(&extra, Some(&DeclaredLists::default())))),
        globs("pc.json", "pc/**", "pc/*.dmp"),
        "no key at all"
    );
}

#[test]
fn a_file_without_an_outputs_key_leaves_a_repo_with_no_list_the_defaults() {
    let extra = consent(r#"["outputs", "failureOutputs"]"#);
    let run = run(&listing(&extra, Some(&DeclaredLists::default())));
    assert_eq!(run.outputs, CARGO_OUTPUTS);
    assert_eq!(run.failure_outputs, Vec::<String>::new());
}

#[test]
fn a_declared_outputs_list_gets_the_globs_the_command_derives_and_an_empty_one_none() {
    let command = words(&["dotnet", "build", "src/App/App.csproj", "-flp:LogFile=x.log"]);
    let consented = consent(r#"["outputs"]"#);
    let outputs = |facts: &FakeFacts| sent(decide(&heavy(&command), facts)).expect("the command routes").outputs;
    for (declared, derives) in [(&["tools/X/bin/**"][..], true), (&[][..], false)] {
        let pc = facts(&format!(r#", "outputs": {{"yaat": {declared:?}}}"#), &[]);
        let own = outputs(&listing(&consented, Some(&only(ListKind::Outputs, declared))));
        assert_eq!(own, outputs(&pc), "{declared:?}: as the same list of remote.json");
        assert_eq!(own.len() > declared.len(), derives, "{own:?}");
    }
}

#[test]
fn a_builder_with_an_entry_of_its_own_keeps_its_lists_and_every_other_takes_the_file_s() {
    let extra = format!(
        r#"{PC_LISTS}{}, "hosts": ["win-7"], "builders": [
            {{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"yaat": ["*"]}},
              "outputs": {{"yaat": ["mac/**"]}}, "failureOutputs": {{"yaat": ["mac/*.dmp"]}}}},
            {{"host": "mac-2", "os": "macos", "root": "/n", "repos": {{"yaat": ["*"]}}}},
            {{"host": "mac-9", "os": "macos", "root": "/o", "routed": false}}]"#,
        consent(r#"["inputs", "outputs", "failureOutputs"]"#)
    );
    let command = words(&["cargo", "build"]);
    let none = || [words(&["own.json"]), Vec::new(), Vec::new()];
    for (builder, expected) in [
        ("builder-1", globs("own.json", "own/**", "own/*.dmp")),
        ("win-7", globs("own.json", "own/**", "own/*.dmp")),
        ("mac-1", globs("own.json", "mac/**", "mac/*.dmp")),
        ("mac-2", none()),
        ("mac-9", none()),
    ] {
        let pinned = Inputs {
            pin: Some(builder),
            ..heavy(&command)
        };
        let run = sent(decide(&pinned, &listing(&extra, Some(&every_kind())))).expect("the pinned run routes");
        assert_eq!(run.builder.alias, builder);
        assert_eq!(carried(run), expected, "{builder}");
    }
}

/// The SHA-256 of `a/**`, a line end and `out/**`, and of nothing, each computed with `sha256sum`, not with the code under
/// test.
const A_AND_OUT: &str = "95a9e5400db01def2940008205e6dd2e26a8343d577e5bcabe525db4eb2751b6";
const NOTHING: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[test]
fn a_run_under_the_file_s_outputs_carries_their_digest_whatever_their_order_and_repeats() {
    let extra = format!("{PC_LISTS}{}", consent(r#"["outputs", "failureOutputs"]"#));
    for (declared, digest) in [
        (&["a/**", "out/**"][..], A_AND_OUT),
        (&["out/**", "a/**", "out/**"], A_AND_OUT),
        (&[], NOTHING),
    ] {
        for failure_outputs in [None, Some(words(&["own/*.dmp"]))] {
            let lists = DeclaredLists {
                failure_outputs,
                ..only(ListKind::Outputs, declared)
            };
            let run = run(&listing(&extra, Some(&lists)));
            assert_eq!(run.outputs_list.as_deref(), Some(digest), "{lists:?}");
        }
    }
}

#[test]
fn the_digest_of_the_file_s_outputs_leaves_out_the_globs_the_command_derives() {
    let command = words(&["dotnet", "build", "src/App/App.csproj", "-flp:LogFile=x.log"]);
    let facts = listing(&consent(r#"["outputs"]"#), Some(&only(ListKind::Outputs, &["a/**", "out/**"])));

    let run = sent(decide(&heavy(&command), &facts)).expect("the command routes");

    assert!(run.outputs.len() > 2, "{:?}", run.outputs);
    assert_eq!(run.outputs_list.as_deref(), Some(A_AND_OUT));
}

#[test]
fn a_run_under_any_other_list_carries_no_digest() {
    let builders = r#", "builders": [
        {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["*"]}, "outputs": {"yaat": ["own/**"]}},
        {"host": "mac-2", "os": "macos", "root": "/n", "repos": {"yaat": ["*"]}}]"#;
    let every = every_kind();
    let outputs = consent(r#"["outputs"]"#);
    let keyless = only(ListKind::FailureOutputs, &["own/*.dmp"]);
    let command = words(&["cargo", "build"]);
    for (name, builder, extra, file) in [
        ("an entry with a list of its own", "mac-1", format!("{outputs}{builders}"), Some(&every)),
        ("an entry with no list", "mac-2", format!("{outputs}{builders}"), Some(&every)),
        (
            "outputs not consented",
            "builder-1",
            format!("{PC_LISTS}{}", consent(r#"["inputs"]"#)),
            Some(&every),
        ),
        ("no file", "builder-1", format!("{PC_LISTS}{outputs}"), None),
        ("a file without the key", "builder-1", outputs.clone(), Some(&keyless)),
    ] {
        let pinned = Inputs {
            pin: Some(builder),
            ..heavy(&command)
        };
        let run = sent(decide(&pinned, &listing(&extra, file))).expect("the pinned run routes");
        assert_eq!((run.builder.alias.as_str(), run.outputs_list), (builder, None), "{name}");
    }
}

#[test]
fn a_later_candidate_takes_the_outputs_the_file_declares_at_the_fallback() {
    let extra = format!(
        r#"{PC_LISTS}{}, "builders": [{{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"yaat": ["*"]}}}}]"#,
        consent(r#"["outputs"]"#)
    );
    let command = words(&["cargo", "build"]);
    let first = run(&listing(&extra, Some(&only(ListKind::Outputs, &["old/**"]))));
    assert_eq!(first.builder.alias, "mac-1");

    let now = listing(&extra, Some(&only(ListKind::Outputs, &["new/**"])));
    let host = later_run(&heavy(&command), &now, &first.later[0]).expect("host can be tried");
    assert_eq!((host.builder.alias.as_str(), host.outputs), ("builder-1", words(&["new/**"])));

    let bad = later_run(&heavy(&command), &facts(&extra, &[(ROOT, Err("bad"))]), &first.later[0]);
    assert_eq!(bad.map(|run| run.outputs), Err(Some(".gate/routing.toml: bad".to_owned())));
}

#[test]
fn a_sibling_s_file_gives_its_inputs_alone_and_is_not_read_for_any_other_kind() {
    let sibling = sibling_root("b");
    let with = |kinds: &str| {
        let extra = format!(r#"{PC_LISTS}, "repoRouting": {{"b": {kinds}}}"#);
        FakeFacts {
            routing_files: vec![(sibling.clone(), Ok(every_kind()))],
            ..pair_facts(&extra, &[])
        }
    };
    for (kinds, inputs, read) in [
        (r#"["inputs", "outputs", "failureOutputs"]"#, "own.json", vec![sibling.clone()]),
        (r#"["outputs", "failureOutputs"]"#, "pc-b.json", Vec::new()),
    ] {
        let facts = with(kinds);
        let run = run(&facts);
        assert_eq!(run.siblings[0].inputs, [inputs], "{kinds}");
        assert_eq!(carried(run), globs("pc.json", "pc/**", "pc/*.dmp"), "{kinds}: the run's own lists");
        assert_eq!(*facts.routing_read.borrow(), read, "{kinds}");
    }
}

#[test]
fn a_bad_file_keeps_the_run_here_or_refuses_it_whichever_kind_is_consented() {
    let command = words(&["cargo", "build"]);
    for kinds in [r#"["inputs"]"#, r#"["outputs"]"#, r#"["failureOutputs"]"#] {
        let facts = facts(&consent(kinds), &[(ROOT, Err("outputs[0] is empty"))]);
        assert_eq!(kept(&facts), "gate: not routed: .gate/routing.toml: outputs[0] is empty", "{kinds}");
        let pinned = Inputs {
            pin: Some("builder-1"),
            ..heavy(&command)
        };
        let on_windows = Inputs {
            os: Some(BuilderOs::Windows),
            ..heavy(&command)
        };
        for inputs in [pinned, on_windows] {
            assert!(matches!(decide(&inputs, &facts), Route::Refused(_)), "{kinds}");
        }
    }
}

/// Each key a file may set beside its lists of files, with a value of it and its empty or `false` one.
const RULES: [(&str, &str, &str); 3] = [
    ("noOutputs", "['cargo clippy*', 'x [ab]']", "[]"),
    ("carriedFolders", "['.tmp/scenarios', '.tmp/mocks/*-src', 'src/App/Coast']", "[]"),
    ("sendBuild", "true", "false"),
];

#[test]
fn each_rule_a_routing_file_sets_reads_alone_and_empty_and_shadows_the_pc_s_under_its_own_consent() {
    for (name, value, empty) in RULES {
        let kind = ListKind::named(name).expect("the key is a kind");
        for value in [value, empty] {
            let text = format!("{name} = {value}\n");
            for (consented, expected) in [(name, Some(".gate/routing.toml")), ("outputs", None)] {
                let extra = consent(&format!(r#"["{consented}"]"#));
                let facts = ruled(&extra, &text);
                let place = facts.place().expect("the place reads").expect("there is a worktree");
                let shadow = |kind| shadowing_file(kind, "yaat", &config(&extra), &place, &facts);
                assert_eq!(shadow(kind).as_deref(), expected, "{text}: {consented}");
                assert_eq!(shadow(ListKind::Outputs), None, "{text}: no other key");
            }
        }
    }
}

/// A gate at the root whose routing file holds `extra`, the worktree's own declaration holding `text`.
fn ruled(extra: &str, text: &str) -> FakeFacts {
    FakeFacts {
        routing_files: vec![(ROOT.to_owned(), read_lists(text.as_bytes()))],
        ..facts(extra, &[])
    }
}

#[test]
fn a_rule_the_routing_file_may_not_set_is_a_problem_naming_its_key() {
    let folder = "is not a folder glob below the worktree root: names separated by /, * and ? within a name, no . or .. name and no **";
    for (text, expected) in [
        ("noOutputs = 'x'", "noOutputs is not an array (TOML string)".to_owned()),
        ("noOutputs = ['x', '']", "noOutputs[1] is empty".to_owned()),
        ("noOutputs = [3]", "noOutputs[0] is not a string (TOML integer)".to_owned()),
        (
            "noOutputs = ['x', '[a']",
            r#"noOutputs[1] is not a valid wildcard pattern: "[a""#.to_owned(),
        ),
        ("carriedFolders = true", "carriedFolders is not an array (TOML boolean)".to_owned()),
        ("carriedFolders = ['']", "carriedFolders[0] is empty".to_owned()),
        ("carriedFolders = ['a', 'a/**']", format!(r#"carriedFolders[1] {folder}: "a/**""#)),
        ("carriedFolders = ['../a']", format!(r#"carriedFolders[0] {folder}: "../a""#)),
        ("carriedFolders = ['/a']", format!(r#"carriedFolders[0] {folder}: "/a""#)),
        ("carriedFolders = ['**/data']", format!(r#"carriedFolders[0] {folder}: "**/data""#)),
        (
            "carriedFolders = ['.claude']",
            r#"carriedFolders[0] holds a .gate or .claude name: ".claude""#.to_owned(),
        ),
        (
            "carriedFolders = ['a', 'b/.GATE/x']",
            r#"carriedFolders[1] holds a .gate or .claude name: "b/.GATE/x""#.to_owned(),
        ),
        (
            "carriedFolders = ['.gate/x']",
            r#"carriedFolders[0] holds a .gate or .claude name: ".gate/x""#.to_owned(),
        ),
        (
            "carriedFolders = ['*']",
            r#"carriedFolders[0] holds a wildcard in its first name: "*""#.to_owned(),
        ),
        ("sendBuild = 'true'", "sendBuild is not a boolean (TOML string)".to_owned()),
        ("sendBuild = []", "sendBuild is not a boolean (TOML array)".to_owned()),
    ] {
        assert_eq!(problem(text.as_bytes()), expected, "{text}");
    }
    let list = |count: usize| (0..count).map(|index| format!("'f{index}'")).collect::<Vec<_>>().join(", ");
    for name in ["noOutputs", "carriedFolders"] {
        lists(format!("{name} = [{}]\n", list(64)).as_bytes());
        let past = problem(format!("{name} = [{}]\n", list(65)).as_bytes());
        assert_eq!(past, format!("declares more than 64 {name}"));
    }
}

#[test]
fn each_rule_a_file_sets_has_one_line_by_its_consent_and_none_in_a_tree_that_runs_no_command() {
    for (name, value, empty) in RULES {
        for value in [value, empty] {
            let declared = DeclaredFile {
                file: ".gate/routing.toml".to_owned(),
                lists: lists(format!("{name} = {value}\n").as_bytes()),
                source: Vec::new(),
            };
            let kinds = |extra: &str| config(extra).repo_kinds("yaat").expect("the consent is usable");
            let own = kinds(&consent(&format!(r#"["{name}"]"#)));
            assert_eq!(declared.lines(own, true), [format!("gate: {name} from .gate/routing.toml")]);
            assert_eq!(declared.lines(own, false), Vec::<String>::new(), "{name}");
            assert_eq!(
                declared.lines(kinds(YAAT), true),
                [format!(
                    "gate: .gate/routing.toml declares {name}, which remote.json's repoRouting does not let it set; remote.json's list is used"
                )]
            );
        }
    }
}

/// The run of `command` under [`ruled`] facts, which must route, its own declaration read once at most.
fn ruled_run(command: &[&str], extra: &str, text: &str) -> RemoteRun {
    let facts = ruled(extra, text);
    let run = sent(decide(&heavy(&words(command)), &facts)).expect("the command routes");
    assert!(facts.routing_read.borrow().len() <= 1, "{text}: read once");
    run
}

/// The line of a command the repo's own file says brings nothing back.
const OWN_NO_OUTPUTS: &str = "gate: the repo's own routing.toml declares that this command brings nothing back (noOutputs)";

#[test]
fn the_file_s_no_outputs_replaces_the_pc_s_on_every_builder_once_consented() {
    let extra = |kinds: &str| {
        format!(
            r#"{PC_LISTS}, "noOutputs": {{"yaat": ["cargo test*"]}}{}, "builders": [{{"host": "mac-1", "os": "macos", "root": "/m",
                "repos": {{"yaat": ["*"]}}, "outputs": {{"yaat": ["pc/**"]}}, "failureOutputs": {{"yaat": ["pc/*.dmp"]}}}}]"#,
            consent(kinds)
        )
    };
    let listed = "noOutputs = ['cargo clippy*']";
    let (pc, own) = (Some(DECLARED_NO_OUTPUTS_LINE), Some(OWN_NO_OUTPUTS));
    // Each case: the consent, the file, then the line of a clippy run and of a test run, none for one that brings its files back.
    for (kinds, text, clippy, test) in [
        (r#"["noOutputs"]"#, listed, own, None),
        (r#"["noOutputs"]"#, "noOutputs = []", None, None),
        (r#"["noOutputs"]"#, "", None, pc),
        (r#"["outputs"]"#, listed, None, pc),
        ("[]", listed, None, pc),
    ] {
        for (verb, line) in [("clippy", clippy), ("test", test)] {
            for builder in ["builder-1", "mac-1"] {
                let command = words(&["cargo", verb]);
                let pinned = Inputs {
                    pin: Some(builder),
                    ..heavy(&command)
                };
                let run = sent(decide(&pinned, &ruled(&extra(kinds), text))).expect("the pinned run routes");
                let case = format!("{kinds} {text}: {verb} on {builder}");
                assert_eq!(run.lines(), Vec::from_iter(line), "{case}");
                assert_eq!(run.outputs.is_empty() && run.failure_outputs.is_empty(), line.is_some(), "{case}");
                assert_eq!(run.declared == Declared::No, line.is_none(), "{case}");
            }
        }
    }
}

#[test]
fn the_file_s_carried_folders_replace_the_pc_s_once_consented() {
    let command = ["tool", ".tmp/pc/a/x.html", ".tmp/own/b/y.html"];
    let listed = "carriedFolders = ['.tmp/own/*']";
    let carried = |folder: &str| vec!["pc.json".to_owned(), format!("{CARRIED_INPUT}{folder}/**")];
    let (pc, own, none) = (carried(".tmp/pc/a"), carried(".tmp/own/b"), vec!["pc.json".to_owned()]);
    for (kinds, text, expected) in [
        (r#"["carriedFolders"]"#, listed, &own),
        (r#"["carriedFolders"]"#, "carriedFolders = []", &none),
        (r#"["carriedFolders"]"#, "", &pc),
        (r#"["inputs"]"#, listed, &pc),
        ("[]", listed, &pc),
    ] {
        let extra = format!(r#", "carriedFolders": {{"yaat": [".tmp/pc/*"]}}{}"#, consent(kinds));
        assert_eq!(&ruled_run(&command, &extra, text).inputs, expected, "{kinds} {text}");
    }
}

#[test]
fn a_bad_carried_folders_of_the_pc_is_said_only_where_the_file_declares_none() {
    let extra = format!(r#", "carriedFolders": 3{}"#, consent(r#"["carriedFolders"]"#));
    let command = ["tool", ".tmp/own/b/y.html"];
    let own = ruled_run(&command, &extra, "carriedFolders = ['.tmp/own/*']");
    assert_eq!(own.lines(), Vec::<String>::new());
    assert_eq!(own.inputs, ["pc.json".to_owned(), format!("{CARRIED_INPUT}.tmp/own/b/**")]);
    assert_eq!(
        ruled_run(&command, &extra, "").lines(),
        ["gate: remote.json carriedFolders cannot be used: carriedFolders must be a JSON object; no folder carried"]
    );
}

#[test]
fn the_file_s_send_build_replaces_the_pc_s_answer_once_consented() {
    let command = ["dotnet", "test", "App.csproj", "-c", "Release", "--no-build"];
    for (listed, kinds, text, sends) in [
        ("[]", r#"["sendBuild"]"#, "sendBuild = true", true),
        (r#"["yaat"]"#, r#"["sendBuild"]"#, "sendBuild = false", false),
        ("3", r#"["sendBuild"]"#, "sendBuild = true", true),
        ("[]", r#"["sendBuild"]"#, "", false),
        (r#"["yaat"]"#, r#"["sendBuild"]"#, "", true),
        ("[]", r#"["inputs"]"#, "sendBuild = true", false),
        (r#"["yaat"]"#, "[]", "sendBuild = false", true),
    ] {
        let extra = format!(r#", "sendBuild": {listed}{}"#, consent(kinds));
        let run = ruled_run(&command, &extra, text);
        assert_eq!(
            run.send.map(|send| send.bin),
            sends.then(|| "bin/Release".to_owned()),
            "{listed} {kinds} {text}"
        );
    }
}

#[test]
fn a_later_candidate_takes_the_rules_the_file_sets_at_the_fallback_and_a_bad_one_stops_it() {
    let extra = format!(
        r#"{}, "builders": [{{"host": "win-2", "os": "windows", "repos": {{"yaat": ["*"]}}}}]"#,
        consent(r#"["noOutputs"]"#)
    );
    let command = words(&["cargo", "build"]);
    let first = ruled_run(&["cargo", "build"], &extra, "noOutputs = ['cargo test*']");
    assert_eq!(first.lines(), Vec::<String>::new());
    let later = |text: &str| later_run(&heavy(&command), &ruled(&extra, text), &first.later[0]).map(|run| run.lines());
    assert_eq!(later("noOutputs = ['cargo build*']"), Ok(words(&[OWN_NO_OUTPUTS])));
    let bad = ".gate/routing.toml: noOutputs[0] is empty".to_owned();
    assert_eq!(later("noOutputs = ['']"), Err(Some(bad)));
}

#[test]
fn a_bad_rule_keeps_the_run_here_and_refuses_a_pinned_one_whichever_kind_is_consented() {
    let command = words(&["cargo", "build"]);
    for (consented, _, _) in RULES {
        let facts = ruled(&consent(&format!(r#"["{consented}"]"#)), "sendBuild = 3");
        let line = "gate: not routed: .gate/routing.toml: sendBuild is not a boolean (TOML integer)";
        assert_eq!(kept(&facts), line, "{consented}");
        let pinned = Inputs {
            pin: Some("builder-1"),
            ..heavy(&command)
        };
        assert!(matches!(decide(&pinned, &facts), Route::Refused(_)), "{consented}");
    }
}

#[test]
fn a_commit_s_stage_and_a_sibling_read_no_file_for_a_rule() {
    let sibling = sibling_root("b");
    let rules = r#"["noOutputs", "carriedFolders", "sendBuild"]"#;
    let extra = format!(r#", "repoRouting": {{"yaat": {rules}, "b": {rules}}}"#);
    let bad = |commit_stage: bool| FakeFacts {
        commit_stage,
        ..pair_facts(&extra, &[(&sibling, Err("bad"))])
    };
    let run = run(&bad(false));
    assert_eq!(run.siblings[0].inputs, ["pc-b.json"]);

    let stage = bad(true);
    let run = sent(decide(&heavy(&words(&["git", "commit", "-m", "x"])), &stage)).expect("the commit's stage routes");
    assert_eq!(run.inputs, ["pc.json"]);
    assert_eq!(*stage.routing_read.borrow(), Vec::<String>::new());
}
