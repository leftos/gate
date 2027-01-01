//! The trial builder, the spare and the light compare when a macOS pick is turned away, with three builders.

use gate_router::balance::BuilderFigures;
use gate_router::{LocalReason, RemoteRun, Route, decide};

use crate::decide::{figures, later_aliases, roomy_figures, routed, windows_only_facts};
use crate::support::{FakeFacts, heavy, light, words};

/// A macOS builder `mac-1`, then Windows builders `win-2` and `win-3`, each running `yaat`'s `dotnet` commands.
const MAC_AND_TWO: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}},
    {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}},
    {"host": "win-3", "os": "windows", "repos": {"yaat": ["dotnet *"]}}]"#;

/// Three Windows builders, each running every `yaat` command.
const THREE_WINDOWS: &str = r#"[{"host": "win-1", "os": "windows", "repos": {"yaat": ["*"]}},
    {"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}},
    {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}}]"#;

/// Two Windows builders, `win-2` then `win-3`, each running every `yaat` command.
const TWO_WINDOWS: &str = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}},
    {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}}]"#;

/// Figures of a builder down to two free slots, its learned `duration` and a work folder held.
fn last_slots(duration: f64) -> BuilderFigures {
    BuilderFigures {
        free_slots: 2,
        ..roomy_figures(Some(duration))
    }
}

/// The facts of `builders` with each of `figures` given to its builder.
fn facts_of(builders: &str, figures: &[(&str, BuilderFigures)]) -> FakeFacts {
    figures
        .iter()
        .fold(windows_only_facts(r#"{"other": ["*"]}"#, builders, false), |facts, (alias, figures)| {
            facts.with_figures(alias, *figures)
        })
}

/// The run of a `dotnet build` whose `\` word the snapshot does not carry, which a macOS builder is turned away from.
fn backslash_run(facts: &FakeFacts) -> RemoteRun {
    routed(decide(&heavy(&words(&["dotnet", "build", r"src\Duel.sln"])), facts))
}

/// Each balanced entry of `run`, the pick first: its alias, whether it is said spared and whether a trial.
fn marks(run: &RemoteRun) -> Vec<(&str, bool, bool)> {
    run.balanced
        .iter()
        .flat_map(|balanced| &balanced.entries)
        .map(|entry| (entry.alias.as_str(), entry.spared, entry.trial))
        .collect()
}

/// Checks the builder, the marks and the later builders of `run`.
fn assert_run(run: &RemoteRun, builder: &str, expected: &[(&str, bool, bool)], later: &[&str]) {
    assert_eq!(run.builder.alias, builder);
    assert_eq!(marks(run), expected);
    assert_eq!(later_aliases(run), later);
}

#[test]
fn a_steered_off_trial_gives_the_next_builder_without_a_duration_its_trial() {
    let facts = facts_of(
        MAC_AND_TWO,
        &[
            ("mac-1", roomy_figures(None)),
            ("win-2", roomy_figures(Some(587.0))),
            ("win-3", roomy_figures(None)),
        ],
    );
    assert_run(
        &backslash_run(&facts),
        "win-3",
        &[("win-3", false, true), ("mac-1", false, false), ("win-2", false, false)],
        &["mac-1", "win-2"],
    );
    assert_eq!(facts.figures_asked.get(), 1, "ranked again from the same figures");
}

#[test]
fn a_steered_off_trial_leaves_the_spare_for_the_builders_left() {
    let facts = facts_of(
        MAC_AND_TWO,
        &[
            ("mac-1", roomy_figures(None)),
            ("win-2", last_slots(587.0)),
            ("win-3", roomy_figures(Some(600.0))),
        ],
    );
    assert_run(
        &backslash_run(&facts),
        "win-3",
        &[("win-3", false, false), ("win-2", true, false), ("mac-1", false, false)],
        &["win-2", "mac-1"],
    );
}

#[test]
fn a_steered_off_spare_builder_gives_way_to_the_next_roomy_one() {
    let facts = facts_of(
        MAC_AND_TWO,
        &[
            ("mac-1", roomy_figures(Some(600.0))),
            ("win-2", last_slots(587.0)),
            ("win-3", roomy_figures(Some(700.0))),
        ],
    );
    assert_run(
        &backslash_run(&facts),
        "win-3",
        &[("win-3", false, false), ("win-2", true, false), ("mac-1", false, false)],
        &["win-2", "mac-1"],
    );
}

/// A light `dotnet build` of three Windows builders, `win-1` learned at 10 s, `win-2` at 300 s and `win-3` without a
/// duration, its local p50 `p50`.
fn light_three(p50: f64) -> Route {
    let facts = FakeFacts {
        local_p50: Some(p50),
        ..facts_of(
            THREE_WINDOWS,
            &[
                ("win-1", roomy_figures(Some(10.0))),
                ("win-2", roomy_figures(Some(300.0))),
                ("win-3", roomy_figures(None)),
            ],
        )
    };
    decide(&light(&words(&["dotnet", "build"])), &facts)
}

#[test]
fn a_light_trial_with_two_learned_builders_compares_with_the_best_of_them() {
    let run = routed(light_three(90.0));
    assert_run(
        &run,
        "win-3",
        &[("win-3", false, true), ("win-1", false, false), ("win-2", false, false)],
        &["win-1", "win-2"],
    );
    assert_eq!(
        light_three(7.0),
        Route::Local {
            reason: Some(LocalReason::FasterHere {
                here_tenths: 70,
                builder: "win-1".to_owned(),
                there_tenths: 100,
            })
        },
        "7 s is under 0.8 of the best learned builder's 10 s"
    );
}

/// The facts of three Windows builders, `win-1` and `win-2` given `learned`, `win-3` free without a duration, for a
/// command whose local p50 is `p50`.
fn beside_two(learned: BuilderFigures, p50: f64) -> FakeFacts {
    FakeFacts {
        local_p50: Some(p50),
        ..facts_of(THREE_WINDOWS, &[("win-1", learned), ("win-2", learned), ("win-3", roomy_figures(None))])
    }
}

#[test]
fn a_light_trial_compares_with_its_own_score_when_every_learned_builder_is_busy() {
    let facts = FakeFacts {
        line_wait: 500.0,
        ..beside_two(figures(0, Some(10.0)), 9.0)
    };
    let route = decide(&light(&words(&["dotnet", "build"])), &facts);
    assert!(
        facts.line_wait_asked.borrow().is_empty(),
        "the trial builder has room, so no wait is asked: {:?}",
        facts.line_wait_asked.borrow()
    );
    assert_run(
        &routed(route),
        "win-3",
        &[("win-3", false, true), ("win-1", false, false), ("win-2", false, false)],
        &["win-1", "win-2"],
    );
}

#[test]
fn a_light_trial_compares_with_its_own_score_when_every_learned_builder_is_cold() {
    let cold = BuilderFigures {
        holds_folder: false,
        ..roomy_figures(Some(100.0))
    };
    let run = routed(decide(&light(&words(&["dotnet", "build"])), &beside_two(cold, 90.0)));
    assert_run(
        &run,
        "win-3",
        &[("win-3", false, true), ("win-1", false, false), ("win-2", false, false)],
        &["win-1", "win-2"],
    );
}

/// A macOS builder `mac-1` first for `yaat`'s `dotnet` commands, then a Windows builder `win-2`.
const FIRST_MAC: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}, "first": {"yaat": ["dotnet *"]}},
    {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}}]"#;

#[test]
fn a_steered_off_free_first_mac_still_blocks_the_trial() {
    let facts = facts_of(FIRST_MAC, &[("mac-1", roomy_figures(Some(60.0))), ("win-2", roomy_figures(None))]);
    assert_run(
        &backslash_run(&facts),
        "win-2",
        &[("win-2", false, false), ("mac-1", false, false)],
        &["mac-1"],
    );
}

#[test]
fn a_light_trial_with_one_learned_builder_compares_with_the_trial_score() {
    let cold = BuilderFigures {
        holds_folder: false,
        ..roomy_figures(Some(100.0))
    };
    let facts = FakeFacts {
        local_p50: Some(90.0),
        ..facts_of(TWO_WINDOWS, &[("win-2", cold), ("win-3", roomy_figures(None))])
    };
    let run = routed(decide(&light(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "90 s is not under 0.8 of the trial's 100 s");
}
