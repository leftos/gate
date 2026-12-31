//! Tests of the nothing-back record's clear.

use std::fs;

use gate_router::{BuildSettings, work_folder_key};
use gate_state::v1;

use gate_state::StateRoot;

use super::no_build_record::{clear_builds, clear_still_same};
use crate::console::Console;
use crate::no_build::{last_build_ran_here, record_built_here};

/// A record a build of another configuration rewrote after the clear was decided is kept; one that still stands
/// for the clearing build's settings is removed.
#[test]
fn a_nothing_back_record_rewritten_since_the_clear_was_decided_is_kept() {
    let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-recheck-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the folder can be made");
    let path = folder.join("k.nothing-back");
    let record = v1::NothingBackRecord {
        host: "builder".to_owned(),
        configuration: Some("Debug".to_owned()),
        framework: None,
        runtime: None,
        built: Vec::new(),
        others: Vec::new(),
    };
    v1::write_nothing_back(&path, &record).expect("the record can be written");
    let words = |configuration: &str| ["dotnet", "build", "-c", configuration].map(str::to_owned);

    clear_still_same(&path, &words("Release"), &mut Console::new());
    let kept = path.exists();
    clear_still_same(&path, &words("Debug"), &mut Console::new());

    assert!(kept, "a record of another configuration is kept");
    assert!(!path.exists(), "a record of the same settings is removed");
    fs::remove_dir_all(&folder).expect("the folder can be removed");
}

/// The clear both nothing-back sites make under the records lock: decided against a Release record, it keeps the
/// Debug record another run wrote since.
#[test]
fn a_nothing_back_clear_decided_before_a_rewrite_keeps_the_rewritten_record() {
    let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-clear-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the folder can be made");
    let state = StateRoot::new(&folder.to_string_lossy(), None);
    let path = folder.join("k.nothing-back");
    let record = v1::NothingBackRecord {
        host: "builder".to_owned(),
        configuration: Some("Debug".to_owned()),
        framework: None,
        runtime: None,
        built: Vec::new(),
        others: Vec::new(),
    };
    v1::write_nothing_back(&path, &record).expect("the record can be written");
    let release = ["dotnet", "build", "-c", "Release"].map(str::to_owned);

    clear_builds(&state, (&path, "k"), &release, &mut Console::new());

    assert!(path.exists(), "the record rewritten since the clear was decided is kept");
    fs::remove_dir_all(&folder).expect("the folder can be removed");
}

/// The name of a case, the record that stands, the options of the builds that pass in turn, and the record they leave.
type ClearRow = (
    &'static str,
    v1::NothingBackRecord,
    &'static [&'static [&'static str]],
    Option<v1::NothingBackRecord>,
);

/// A build of `host` with the settings that are not empty.
fn build(host: &str, [configuration, framework, runtime]: [&str; 3]) -> v1::NothingBackBuild {
    let set = |text: &str| Some(text.to_owned()).filter(|text| !text.is_empty());
    v1::NothingBackBuild {
        host: host.to_owned(),
        configuration: set(configuration),
        framework: set(framework),
        runtime: set(runtime),
    }
}

/// A passing build of the whole worktree clears the builds it covers, wherever they stand in the record, one that sets no
/// configuration those of Debug, and one that sets nothing an unknown one too: the projects built here stay listed only
/// while the last build does, and the file goes with the last of them.
#[test]
fn a_clear_takes_the_builds_it_covers_and_leaves_the_others() {
    let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-less-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the folder can be made");
    let path = folder.join("k.nothing-back");
    let of = |mut builds: Vec<v1::NothingBackBuild>| v1::NothingBackRecord::of(builds.remove(0), builds);
    let listed = |builds: Vec<v1::NothingBackBuild>| v1::NothingBackRecord {
        built: vec!["one".to_owned()],
        ..of(builds)
    };
    let (debug, release) = (build("mac-1", ["Debug", "", ""]), build("mac-2", ["Release", "", ""]));
    let net10 = build("mac-1", ["Release", "net10.0", ""]);
    let win = build("mac-1", ["Release", "", "win-x64"]);
    let unknown = build("mac-3", ["", "", ""]);
    let both = listed(vec![debug.clone(), release.clone()]);
    let rows: [ClearRow; 15] = [
        (
            "one of the others",
            both.clone(),
            &[&["-c", "release"]],
            Some(listed(vec![debug.clone()])),
        ),
        ("the last build", both.clone(), &[&["-c", "Debug"]], Some(of(vec![release.clone()]))),
        ("no configuration", both.clone(), &[&[]], Some(of(vec![release.clone()]))),
        ("one framework", both.clone(), &[&["-c", "Release", "-f", "net10.0"]], Some(both.clone())),
        ("a set property", both.clone(), &[&["-p:Configuration=Debug"]], Some(both.clone())),
        ("both in turn", both.clone(), &[&["-c", "Release"], &["-c", "Debug"]], None),
        ("both the other way", both, &[&["-c", "Debug"], &["-c", "Release"]], None),
        (
            "the framework alone",
            of(vec![net10.clone(), release.clone()]),
            &[&["-c", "Release", "-f", "net10.0"]],
            Some(of(vec![release])),
        ),
        ("every framework", of(vec![net10]), &[&["-c", "Release"]], None),
        ("every runtime", of(vec![win]), &[&["-c", "Release"]], None),
        ("an unknown build", of(vec![unknown.clone()]), &[&[]], None),
        (
            "an unknown build under Release",
            of(vec![unknown.clone()]),
            &[&["-c", "Release"]],
            Some(of(vec![unknown.clone()])),
        ),
        (
            "an unknown build under Debug",
            of(vec![unknown.clone()]),
            &[&["-c", "Debug"]],
            Some(of(vec![unknown.clone()])),
        ),
        (
            "an unknown build of a framework",
            of(vec![unknown.clone()]),
            &[&["-f", "net10.0"]],
            Some(of(vec![unknown.clone()])),
        ),
        ("an unknown build beside Debug", of(vec![debug, unknown]), &[&[]], None),
    ];
    let words = |options: &[&str]| -> Vec<String> { ["dotnet", "build"].iter().chain(options).map(|&word| word.to_owned()).collect() };
    let mut wrong = Vec::new();
    for (name, standing, builds, expected) in rows {
        v1::write_nothing_back(&path, &standing).expect("the record can be written");
        for options in builds {
            clear_still_same(&path, &words(options), &mut Console::new());
        }
        let left = fs::read(&path)
            .ok()
            .map(|bytes| v1::nothing_back_record(&bytes).expect("the record reads"));
        if left != expected {
            wrong.push((name, left));
        }
    }
    fs::remove_dir_all(&folder).expect("the folder can be removed");
    assert_eq!(wrong, Vec::new(), "the records not left as said");
}

/// A run counts as built here only when its configuration is known: a set property or a publish without `-c` never
/// matches the entry of a build that set nothing, and a publish with its own `-c` matches an entry of that configuration.
#[test]
fn a_run_of_no_known_configuration_never_counts_as_built_here() {
    let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-ran-here-{}", std::process::id()));
    let (state, root) = (folder.join("state"), folder.join("app").to_string_lossy().into_owned());
    fs::create_dir_all(&state).expect("the folder can be made");
    let path = v1::built_here_path(&state, &work_folder_key(&root));
    let project = format!(r"{root}\One\One.csproj");
    let mut wrong = Vec::new();
    for (entry, verb, options, ran_here) in [
        (None, "test", &["--no-build"][..], true),
        (None, "test", &["--no-build", "-p:Configuration=Release"], false),
        (None, "publish", &["--no-build"], false),
        (Some("Release"), "publish", &["--no-build", "-c", "Release"], true),
    ] {
        let settings = BuildSettings {
            configuration: entry.map(str::to_owned),
            ..BuildSettings::default()
        };
        assert_eq!(record_built_here(&path, &["one".to_owned()], &settings), Ok(None));
        let words: Vec<String> = ["dotnet", verb, &project].iter().chain(options).map(|&word| word.to_owned()).collect();
        let found = last_build_ran_here(&state, &root, &words);
        if found.as_deref() != ran_here.then_some("one") {
            wrong.push((entry, verb, options, found));
        }
    }
    fs::remove_dir_all(&folder).expect("the folder can be removed");
    assert_eq!(wrong, Vec::new(), "the runs not judged as said");
}

/// A build another run wrote on top since the clear was decided stays, and the one the clear was decided for goes.
#[test]
fn a_clear_judges_a_record_rewritten_since_anew() {
    let folder = crate::test_support::temp_dir().join(format!("gate-nothing-back-anew-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the folder can be made");
    let state = StateRoot::new(&folder.to_string_lossy(), None);
    let path = folder.join("k.nothing-back");
    let [debug, release] = ["Debug", "Release"].map(|configuration| build("builder", [configuration, "", ""]));
    let rewritten = v1::NothingBackRecord::of(debug.clone(), vec![release]);
    v1::write_nothing_back(&path, &rewritten).expect("the record can be written");
    let words = ["dotnet", "build", "-c", "Release"].map(str::to_owned);

    clear_builds(&state, (&path, "k"), &words, &mut Console::new());

    let left = v1::nothing_back_record(&fs::read(&path).expect("a record stands")).expect("the record reads");
    assert_eq!(left, v1::NothingBackRecord::of(debug, Vec::new()));
    fs::remove_dir_all(&folder).expect("the folder can be removed");
}
