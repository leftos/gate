//! The nothing-back record over routed builds of more than one configuration.

use crate::routing::{
    KEPT_HERE, NOTHING_BACK_LINE, RELEASE_RECORD, built_here, command_lines, dotnet_cmd, project_case, routed_case, routed_words, stub,
};
use crate::support::{copy_tool, finish, nothing_back, run_words, shown};

#[test]
fn a_routed_build_of_another_configuration_leaves_a_record_of_both() {
    let case = routed_case("routing-nothing-back-two-configurations");
    copy_tool(&case, "dotnet.exe");
    dotnet_cmd(&case);

    let debug_steps = shown(&stub(&case, &["status 0"]));
    let debug = finish(case.gate(&routed_words("debug.log", &debug_steps, &[], &[r".\dotnet.exe", "build", "-c", "Debug"])));
    let first = nothing_back(&case);
    let release_steps = shown(&stub(&case, &["status 0"]));
    let release = finish(case.gate(&routed_words(
        "release.log",
        &release_steps,
        &[],
        &[r".\dotnet.exe", "build", "-c", "Release"],
    )));
    let second = nothing_back(&case);
    let dropped = finish(case.gate(&run_words(
        "dropped.log",
        &KEPT_HERE,
        &[r".\dotnet.cmd", "test", "-c", "Debug", "--no-build"],
    )));

    assert_eq!(debug.code, Some(0), "{debug:?}");
    assert_eq!(first.as_deref(), Some(r#"{"v":1,"host":"builder","configuration":"Debug"}"#), "{debug:?}");
    assert_eq!(release.code, Some(0), "{release:?}");
    assert_eq!(
        second.as_deref(),
        Some(r#"{"v":1,"host":"builder","configuration":"Release","others":[{"host":"builder","configuration":"Debug"}]}"#),
        "the last build is on top: {release:?}"
    );
    assert!(dropped.stderr.contains(NOTHING_BACK_LINE), "{dropped:?}");
    assert_eq!(command_lines(&dropped.stdout), ["test -c Debug"], "{dropped:?}");
}

/// A routed Debug build over a Release one that never came back: a plain build here rebuilds Debug alone, so a Release
/// `--no-build` run here still builds first.
#[test]
fn a_plain_build_here_leaves_another_configuration_s_nothing_back_record() {
    let case = project_case("routing-nothing-back-plain-build");
    let steps = shown(&stub(&case, &["status 0"]));

    let debug = finish(case.gate(&routed_words("debug.log", &steps, &[], &[r".\dotnet.exe", "build", "-c", "Debug"])));
    let after_debug = nothing_back(&case);
    let plain = finish(case.gate(&run_words("plain.log", &KEPT_HERE, &[r".\dotnet.cmd", "build"])));
    let after_plain = nothing_back(&case);
    let release = finish(case.gate(&run_words(
        "release.log",
        &KEPT_HERE,
        &[r".\dotnet.cmd", "test", "-c", "Release", "--no-build"],
    )));

    let both = r#"{"v":1,"host":"builder","configuration":"Debug","others":[{"host":"builder","configuration":"Release"}]}"#;
    assert_eq!((debug.code, plain.code, release.code), (Some(0), Some(0), Some(0)), "{debug:?} {plain:?}");
    assert!(release.stderr.contains(NOTHING_BACK_LINE), "bin\\Release is still old: {release:?}");
    assert_eq!(command_lines(&release.stdout), ["test -c Release"], "{release:?}");
    assert_eq!(after_debug.as_deref(), Some(both), "{debug:?}");
    assert_eq!(after_plain.as_deref(), Some(RELEASE_RECORD), "Debug alone was built: {plain:?}");
}

/// A plain build here of a project leaves the Release record and says nothing of a run that sets its configuration by
/// property, so that run builds first.
#[test]
fn a_run_that_sets_its_configuration_by_property_is_held_by_the_record() {
    let case = project_case("routing-nothing-back-property");

    let plain = finish(case.gate(&run_words("plain.log", &KEPT_HERE, &[r".\dotnet.cmd", "build", r"One\One.csproj"])));
    let (after_plain, recorded_here) = (nothing_back(&case), built_here(&case));
    let property = finish(case.gate(&run_words(
        "property.log",
        &KEPT_HERE,
        &[r".\dotnet.cmd", "test", r"One\One.csproj", "--no-build", "-p:Configuration=Release"],
    )));

    assert_eq!((plain.code, property.code), (Some(0), Some(0)), "{plain:?} {property:?}");
    assert_eq!(after_plain.as_deref(), Some(RELEASE_RECORD), "Debug alone was built: {plain:?}");
    assert!(
        recorded_here.is_some_and(|text| text.contains(r#""one""#)),
        "the build here is recorded: {plain:?}"
    );
    assert!(property.stderr.contains(NOTHING_BACK_LINE), "bin\\Release is still old: {property:?}");
    let ran = command_lines(&property.stdout);
    assert!(ran.len() == 1 && !ran[0].contains("--no-build"), "{property:?}");
}
