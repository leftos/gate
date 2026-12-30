//! What a routed dotnet command's pre-restore carries beside its framework: the target platform, and the marks for the
//! files the run carries.

use gate_router::{GitignoredInput, decide, pre_restore_words};

use crate::decide::routed;
use crate::support::{FakeFacts, heavy, words};

/// The verbs whose own `--arch`, `-a` and `--os` the pre-restore carries, each with the words naming its project.
const VERBS: [&[&str]; 4] = [
    &["build", "p.csproj"],
    &["test", "p.csproj"],
    &["run", "--project", "p.csproj"],
    &["publish", "p.csproj"],
];

/// The command `dotnet <verb> -p:TargetFramework=net8.0 <options> --no-restore`.
fn command(verb: &[&str], options: &[&str]) -> Vec<String> {
    words(&[&["dotnet"][..], verb, &["-p:TargetFramework=net8.0"], options, &["--no-restore"]].concat())
}

/// The restore of `p.csproj` with its framework, then `carried`.
fn restore(carried: &[&str]) -> Vec<String> {
    words(&[&["restore", "p.csproj", "-p:TargetFramework=net8.0"][..], carried].concat())
}

#[test]
fn a_pre_restore_carries_arch_and_os_in_each_spelling() {
    let cases: [(&[&str], &[&str]); 12] = [
        (&["--arch", "x64"], &["--arch", "x64"]),
        (&["--arch=x64"], &["--arch=x64"]),
        (&["--arch:x64"], &["--arch:x64"]),
        (&["-a", "x64"], &["--arch", "x64"]),
        (&["-a=x64"], &["--arch", "x64"]),
        (&["-a:x64"], &["--arch", "x64"]),
        (&["--os", "linux"], &["--os", "linux"]),
        (&["--os=linux"], &["--os=linux"]),
        (&["--os:linux"], &["--os:linux"]),
        (&["--os", "linux", "-a", "arm64"], &["--os", "linux", "--arch", "arm64"]),
        (&["-r", "win-x64", "--arch", "x64"], &["-r", "win-x64", "--arch", "x64"]),
        (&["-r", "win-x64", "--os", "linux"], &["-r", "win-x64", "--os", "linux"]),
    ];
    for verb in VERBS {
        for (spelled, carried) in cases {
            let given = command(verb, spelled);
            assert_eq!(pre_restore_words(&given), Some(restore(carried)), "{given:?}");
        }
    }
}

#[test]
fn a_pre_restore_with_an_empty_arch_or_os_is_none() {
    let cases: [&[&str]; 7] = [
        &["--arch", ""],
        &["--arch="],
        &["--arch:"],
        &["-a", ""],
        &["-a="],
        &["--os", ""],
        &["--os="],
    ];
    for verb in VERBS {
        for spelled in cases {
            let given = command(verb, spelled);
            assert_eq!(pre_restore_words(&given), None, "{given:?}");
        }
    }
}

#[test]
fn a_pre_restore_carries_no_arch_or_os_of_the_program_s_words_or_of_a_longer_option() {
    let given = command(&["run", "--project", "p.csproj"], &["--architecture", "x64"]);
    assert_eq!(pre_restore_words(&given), Some(restore(&[])), "{given:?}");

    let given = words(&[
        "dotnet",
        "run",
        "--project",
        "p.csproj",
        "-p:TargetFramework=net8.0",
        "--no-restore",
        "--",
        "--arch",
        "x64",
        "-a",
        "x64",
        "--os",
        "linux",
    ]);
    assert_eq!(pre_restore_words(&given), Some(restore(&[])), "{given:?}");
}

#[test]
fn a_format_s_pre_restore_carries_no_arch_or_os() {
    let given = command(&["format", "p.csproj"], &["--arch", "x64", "-a", "x64", "--os=linux"]);
    assert_eq!(pre_restore_words(&given), Some(restore(&[])), "{given:?}");
}

#[test]
fn a_pre_restore_marks_a_carried_property() {
    let facts = FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/a.targets".to_owned(),
            files: Ok(vec![(".tmp/a.targets".to_owned(), 1)]),
            elsewhere: Vec::new(),
        }],
        ..FakeFacts::at_root()
    };
    let marked = "Custom={gate-folder}/.tmp/a.targets";
    let cases: [(&[&str], &[&str]); 2] = [
        (&["-p:Custom=.tmp/a.targets"], &["-p:Custom={gate-folder}/.tmp/a.targets"]),
        (&["-p", "Custom=.tmp/a.targets"], &["-p", marked]),
    ];
    for (spelled, carried) in cases {
        let given = command(&["build", "src/App/App.csproj"], &[]);
        let given = [&given[..3], &words(spelled), &given[3..]].concat();

        let run = routed(decide(&heavy(&given), &facts));

        let expected = [&["restore", "src/App/App.csproj"][..], carried, &["-p:TargetFramework=net8.0"]].concat();
        assert_eq!(run.pre_restore, Some(words(&expected)), "{spelled:?}");
    }
}
