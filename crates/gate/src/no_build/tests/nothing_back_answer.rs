//! What a routed run leaves of the nothing-back record and answers for it, and which of its builds hold a run here, stop a
//! send, or lose their `built` list.

use std::fs;

use gate_router::build_settings;
use gate_state::{StateRoot, v1};

use super::{release_record, scratch};
use crate::no_build::{
    Clearing, NothingBackStep, RoutedCommand, UsedOutputs, add_built, clear_for_routed_build, clearing, nothing_back_step, read_record,
};

const RELEASE: &[&str] = &["dotnet", "test", "-c", "Release"];
const DEBUG: &[&str] = &["dotnet", "test", "-c", "Debug"];
const UNSET: &[&str] = &["dotnet", "test"];

/// The PC's list, which never changes what a run does to the record.
const PC_LIST: UsedOutputs<'static> = UsedOutputs { globs: &[], list: None };

fn owned(words: &[&str]) -> Vec<String> {
    words.iter().map(|&word| word.to_owned()).collect()
}

/// A build of the builder `host` that set `configuration`.
fn build(host: &str, configuration: Option<&str>) -> v1::NothingBackBuild {
    v1::NothingBackBuild {
        host: host.to_owned(),
        configuration: configuration.map(str::to_owned),
        ..v1::NothingBackBuild::default()
    }
}

/// The record of `builds`, the last one first.
fn record(builds: &[v1::NothingBackBuild]) -> v1::NothingBackRecord {
    let (top, others) = builds.split_first().expect("a record holds a build");
    v1::NothingBackRecord::of(top.clone(), others.to_vec())
}

fn text(record: &v1::NothingBackRecord) -> String {
    v1::nothing_back_text(record).expect("the record serializes")
}

/// Takes `step` for the command `words` twice over the file text `standing`: the record's text left, the same each time.
fn taken_twice(name: &str, step: NothingBackStep, words: &[&str], standing: Option<&str>) -> String {
    let folder = scratch(&format!("answer-{}", name.replace(' ', "-")));
    let state = StateRoot::new(&folder.to_string_lossy(), None);
    let path = v1::nothing_back_path(&folder, "app");
    fs::create_dir_all(path.parent().expect("the record has a folder")).expect("the record's folder can be made");
    if let Some(standing) = standing {
        fs::write(&path, standing).expect("the standing record can be written");
    }
    let words = owned(words);
    let command = RoutedCommand {
        state: &state,
        state_dir: &folder,
        base: "app",
        host: "builder",
        words: &words,
    };
    let take = || {
        let answer = command.leave_nothing_back_held(step);
        assert_eq!(answer, (true, Vec::new()), "{name}");
        fs::read_to_string(&path).expect("a record stands")
    };

    let once = take();
    assert_eq!(take(), once, "{name}: the second time");

    fs::remove_dir_all(&folder).expect("the folder can be removed");
    once
}

/// A routed build and a run whose `--no-build` was dropped leave the same record: their build on top, words that set no
/// configuration naming Debug where they build in place and none elsewhere, then the builds that stood which it does not
/// cover, or an unknown one where they would not fit.
#[test]
fn a_routed_run_s_build_goes_over_the_builds_it_does_not_cover() {
    let (release, debug, unset) = (Some("Release"), Some("Debug"), None);
    let listed = v1::NothingBackRecord {
        built: vec!["one".to_owned()],
        ..record(&[build("mac-1", release), build("mac-2", debug)])
    };
    let net10 = |host| v1::NothingBackBuild {
        framework: Some("net10.0".to_owned()),
        ..build(host, release)
    };
    let win = v1::NothingBackBuild {
        runtime: Some("win-x64".to_owned()),
        ..build("mac-1", release)
    };
    let one = |build: v1::NothingBackBuild| Some(text(&record(&[build])));
    let long = "x".repeat(4000);
    let publish = &["dotnet", "publish"][..];
    let property = &["dotnet", "build", "-p:Configuration=Release"][..];
    let mac = |configuration| Some(text(&record(&[build("mac-1", configuration)])));
    let two = Some(text(&record(&[build("mac-1", release), build("mac-2", debug)])));
    let own = |configuration| build("builder", configuration);
    let net10_words = &["dotnet", "test", "-c", "Release", "-f", "net10.0"][..];
    let rows = [
        ("none", None, RELEASE, vec![own(release)]),
        ("the same", mac(release), RELEASE, vec![own(release)]),
        ("another letter case", mac(Some("RELEASE")), RELEASE, vec![own(release)]),
        ("another", mac(debug), RELEASE, vec![own(release), build("mac-1", debug)]),
        ("one of the others", two, DEBUG, vec![own(debug), build("mac-1", release)]),
        ("none set", mac(unset), RELEASE, vec![own(release), build("mac-1", unset)]),
        ("one that sets none", mac(release), UNSET, vec![own(debug), build("mac-1", release)]),
        ("none set twice", mac(unset), UNSET, vec![own(debug), build("mac-1", unset)]),
        ("no record", Some("junk".to_owned()), RELEASE, vec![own(release), own(unset)]),
        ("no record and none set", Some("junk".to_owned()), UNSET, vec![own(debug), own(unset)]),
        (
            "one framework",
            Some(text(&listed)),
            net10_words,
            vec![net10("builder"), build("mac-1", release), build("mac-2", debug)],
        ),
        ("the same framework", one(net10("mac-1")), net10_words, vec![net10("builder")]),
        ("every framework", one(net10("mac-1")), RELEASE, vec![own(release)]),
        ("another runtime", one(win.clone()), net10_words, vec![net10("builder"), win.clone()]),
        ("every runtime", one(win), RELEASE, vec![own(release)]),
        ("no room", mac(Some(&long)), RELEASE, vec![own(release), own(unset)]),
        ("a publish", mac(debug), publish, vec![own(unset), build("mac-1", debug)]),
        ("a set property", mac(release), property, vec![own(unset), build("mac-1", release)]),
        ("a publish over an unknown one", mac(unset), publish, vec![own(unset)]),
    ];
    let mut wrong = Vec::new();
    for (name, standing, words, left) in rows {
        for (kind, step) in [
            ("build", nothing_back_step(false, false, &owned(words), PC_LIST)),
            ("dropped", nothing_back_step(true, false, &owned(words), PC_LIST)),
        ] {
            let name = format!("{name} {kind}");
            let found = taken_twice(&name, step, words, standing.as_deref());
            if found != text(&record(&left)) {
                wrong.push((name, found));
            }
        }
    }
    assert_eq!(wrong, Vec::new(), "the rows whose record is not as said");
}

/// A build under a list of the worktree's own file that names no `bin` folder did not bring its bins back, however whole what
/// it lists came back; the PC's list is never judged so, and no list makes a command that built nothing write the record.
#[test]
fn a_build_that_brought_all_back_clears_the_record_unless_its_repo_s_list_leaves_the_bins() {
    let (bins, data) = (&["tools/X/bin/**", "out/**"][..], &["out/**"][..]);
    let (build, kept) = (RELEASE, &["dotnet", "test", "--no-build"][..]);
    let (own, pc) = (Some("aa"), None);
    for (name, words, (globs, list), steps) in [
        (
            "its own list of bins",
            build,
            (bins, own),
            [NothingBackStep::Clear, NothingBackStep::Write],
        ),
        ("its own list of data", build, (data, own), [NothingBackStep::Write; 2]),
        ("its own empty list", build, (&[], own), [NothingBackStep::Write; 2]),
        (
            "the PC's list of bins",
            build,
            (bins, pc),
            [NothingBackStep::Clear, NothingBackStep::Write],
        ),
        (
            "the PC's list of data",
            build,
            (data, pc),
            [NothingBackStep::Clear, NothingBackStep::Write],
        ),
        ("a kept --no-build", kept, (data, own), [NothingBackStep::Leave; 2]),
        ("no dotnet command", &["tool", "pack"], (data, own), [NothingBackStep::Leave; 2]),
    ] {
        let (words, globs) = (owned(words), owned(globs));
        let outputs = UsedOutputs { globs: &globs, list };
        let found = [true, false].map(|brought_back| nothing_back_step(false, brought_back, &words, outputs));
        assert_eq!(found, steps, "{name}: brought back, then not");
        for brought_back in [true, false] {
            let dropped = nothing_back_step(true, brought_back, &words, outputs);
            assert_eq!(dropped, NothingBackStep::Write, "{name}: its --no-build dropped");
        }
    }
}

/// A record that cannot be read or written answers no and says both, here for a folder at its name.
#[test]
fn a_record_that_cannot_be_written_answers_no() {
    let folder = scratch("answer-unwritten");
    let state = StateRoot::new(&folder.to_string_lossy(), None);
    let path = v1::nothing_back_path(&folder, "app");
    fs::create_dir_all(&path).expect("a folder can be made at the record's name");
    let words = owned(RELEASE);
    let command = RoutedCommand {
        state: &state,
        state_dir: &folder,
        base: "app",
        host: "builder",
        words: &words,
    };

    let (answer, said) = command.leave_nothing_back_held(NothingBackStep::Write);

    assert!(!answer && path.is_dir(), "{said:?}");
    let starts = ["gate: cannot read ", "gate: cannot write "];
    assert!(
        said.len() == 2 && said.iter().zip(starts).all(|(line, start)| line.starts_with(start)),
        "{said:?}"
    );
    fs::remove_dir_all(&folder).expect("the folder can be removed");
}

/// The name of a case, the record that stands, the options of the run, the project it names, and the builder of the build
/// that holds it.
type HeldRow<'r> = (
    &'static str,
    &'r v1::NothingBackRecord,
    &'static [&'static str],
    Option<&'static str>,
    Option<&'static str>,
);

/// The first build that may be of the run's configuration holds it and names its builder; a project built here frees a run
/// of the last build's settings alone.
#[test]
fn a_run_here_is_held_by_the_first_build_that_may_be_of_its_configuration() {
    let folder = scratch("answer-holding");
    let path = folder.join("app.nothing-back");
    let listed = |builds: &[v1::NothingBackBuild]| v1::NothingBackRecord {
        built: vec!["one".to_owned()],
        ..record(builds)
    };
    let two = listed(&[build("mac-1", Some("Debug")), build("mac-2", Some("Release"))]);
    let open = listed(&[build("mac-1", Some("Debug")), build("mac-2", None)]);
    let misspelt = listed(&[build("mac-1", Some("Relase")), build("mac-2", Some("Release"))]);
    let unknown = listed(&[build("mac-1", None)]);
    let mut wrong = Vec::new();
    let rows: [HeldRow; 14] = [
        ("the last build", &two, &["-c", "debug"], None, Some("mac-1")),
        ("one of the others", &two, &["-c", "Release"], None, Some("mac-2")),
        ("neither", &two, &["-c", "Checked"], None, None),
        ("a run that sets none", &two, &[], None, Some("mac-1")),
        ("a run that sets none under no Debug build", &misspelt, &[], None, None),
        ("an unknown other", &open, &["-c", "Checked"], None, Some("mac-2")),
        ("a project built here", &two, &["-c", "Debug"], Some("one"), None),
        ("a project built here, none set", &two, &[], Some("one"), None),
        ("a project not built here", &two, &["-c", "Debug"], Some("two"), Some("mac-1")),
        (
            "a listed project of another framework",
            &two,
            &["-c", "Debug", "-f", "net10.0"],
            Some("one"),
            Some("mac-1"),
        ),
        (
            "a listed project under one of the others",
            &two,
            &["-c", "Release"],
            Some("one"),
            Some("mac-2"),
        ),
        ("a listed project an other holds", &open, &["-c", "Debug"], Some("one"), Some("mac-2")),
        ("a run of a set property", &misspelt, &["-p:Configuration=Release"], None, Some("mac-1")),
        (
            "a listed project of a set property",
            &unknown,
            &["-p:Configuration=Release"],
            Some("one"),
            Some("mac-1"),
        ),
    ];
    for (name, standing, options, project, holder) in rows {
        v1::write_nothing_back(&path, standing).expect("the record can be written");
        let read = read_record(&path).expect("the record reads").expect("the record is there");
        let held = read
            .holding(&owned(&[UNSET, options, &["--no-build"]].concat()), project)
            .and_then(|build| build.host);
        if held.as_deref() != holder {
            wrong.push((name, held));
        }
    }
    fs::remove_dir_all(&folder).expect("the folder can be removed");
    assert_eq!(wrong, Vec::new(), "the runs not held as said");
}

/// A passing build of a solution clears a build of its configuration, or an unknown one when it sets nothing, only when
/// it builds in place.
#[test]
fn only_a_build_in_place_clears_a_build_of_the_record() {
    let folder = scratch("answer-clearing");
    let path = folder.join("app.nothing-back");
    let (release, unknown) = (build("builder", Some("Release")), build("builder", None));
    let mut wrong = Vec::new();
    for (standing, words, cleared) in [
        (&release, "build App.sln -c Release", true),
        (&release, "test App.sln -c Release", true),
        (&release, "build App.sln -c Release -t:Restore", false),
        (&release, "build App.sln -c Release -o out", false),
        (&release, "build App.sln -c Release -p:Configuration=Release", false),
        (&release, "publish App.sln -c Release", false),
        (&release, "pack App.sln -c Release", false),
        (&unknown, "publish App.sln", false),
        (&unknown, "build App.sln", true),
    ] {
        v1::write_nothing_back(&path, &record(std::slice::from_ref(standing))).expect("the record can be written");
        let words: Vec<String> = std::iter::once("dotnet").chain(words.split(' ')).map(str::to_owned).collect();
        let as_said = match clearing(&path, &words).expect("the record reads") {
            Clearing::Nothing => cleared,
            Clearing::Same => !cleared,
            Clearing::Less(_) => false,
        };
        if !as_said {
            wrong.push(words.join(" "));
        }
    }
    fs::remove_dir_all(&folder).expect("the folder can be removed");
    assert_eq!(wrong, Vec::<String>::new(), "the builds that did not clear or keep the entry as said");
}

/// Any build of the record that may be of the run's configuration stops the send of the PC's build.
#[test]
fn a_send_is_stopped_by_any_build_that_may_be_of_its_configuration() {
    let folder = scratch("answer-send");
    let path = folder.join("app.nothing-back");
    let mut wrong = Vec::new();
    for (name, top, other, stops) in [
        ("the last build", Some("RELEASE"), Some("Debug"), true),
        ("one of the others", Some("Debug"), Some("Release"), true),
        ("an other that set none", Some("Debug"), None, true),
        ("neither", Some("Checked"), Some("Debug"), false),
    ] {
        v1::write_nothing_back(&path, &record(&[build("mac-1", top), build("mac-1", other)])).expect("the record can be written");
        let read = read_record(&path).expect("the record reads").expect("the record is there");
        if read.stands_for("release") != stops {
            wrong.push(name);
        }
    }
    fs::remove_dir_all(&folder).expect("the folder can be removed");
    assert_eq!(wrong, Vec::<&str>::new(), "the sends not stopped as said");
}

/// A project joins the `built` list under the last build's settings alone, and a routed build empties the list; neither
/// touches the other builds.
#[test]
fn the_built_list_changes_without_the_other_builds() {
    let folder = scratch("answer-built");
    let path = v1::nothing_back_path(&folder, "app");
    let standing = v1::NothingBackRecord {
        others: vec![build("mac-1", Some("Debug"))],
        ..release_record("builder")
    };
    v1::write_nothing_back(&path, &standing).expect("the record can be written");
    let left = || v1::nothing_back_record(&fs::read(&path).expect("a record stands")).expect("the record reads");

    assert_eq!(add_built(&path, "one", &build_settings(&owned(DEBUG))), Ok(()));
    assert_eq!(left(), standing, "an earlier build's settings add nothing");
    assert_eq!(add_built(&path, "one", &build_settings(&owned(RELEASE))), Ok(()));
    let listed = v1::NothingBackRecord {
        built: vec!["one".to_owned()],
        ..standing.clone()
    };
    assert_eq!(left(), listed);
    assert_eq!(clear_for_routed_build(&folder, "app"), Ok(()));
    assert_eq!(left(), standing, "the emptied list");
    v1::write_nothing_back(&path, &record(&[build("builder", Some("Debug"))])).expect("the record can be written");
    assert_eq!(add_built(&path, "one", &build_settings(&owned(UNSET))), Ok(()));
    assert_eq!(left().built, ["one"], "words that set no configuration build Debug");
    fs::remove_dir_all(&folder).expect("the folder can be removed");
}
