//! The routing decision: each rule in its order, the cases where the rewrite and the bare first word differ from the
//! PowerShell gate, the subst-drive table, and which facts are asked when. Raising `--stall` for a remote run is the
//! remote client's, not the router's.

use std::path::PathBuf;

use gate_router::balance::{Balanced, BalancedEntry, BuilderFigures, PassFigures, Standing, Standings};
use gate_router::desktop::{DesktopDeclaration, DesktopMode};
use gate_router::routing_file::DeclaredRules;
use gate_router::windows::WindowsChange;
use gate_router::{
    BuildSettings, BuildTarget, Builder, BuilderOs, CARRIED_INPUT, Config, ConfigProblem, CrossBlocked, CrossTarget, DECLARED_NO_OUTPUTS_LINE,
    DECLARED_ONLY_REPORTS_LINE, DROPPED_NO_BUILD_LINE, Declared, DotnetTarget, ElsewhereRead, Facts, FolderSends, GitignoredInput, Inputs,
    InstalledLayout, LocalReason, NO_OUTPUTS_LINE, Nested, PROJECT_EXTENSIONS, Pattern, PinRefusal, Place, RemoteRun, Route, SiblingFolder, Slot,
    Target, UsedTool, UserToolKind, build_settings, builder_words, decide, dotnet_builds, dotnet_target, is_cargo, is_dotnet, is_prek_naming_files,
    is_usable_host, kept_here, later_run, named_tree_paths, pattern_for, pre_restore_words, sdk_build_target, target, without_no_build,
    without_no_restore, work_folder_key,
};

use crate::support::{FakeFacts, HEAD, ROOT, carried, fake_id, heavy, light, place_at, sibling_root, words};

const SILENT: Route = Route::Local { reason: None };

/// What `command`, each path in it named absolutely, told a gate at the root of a worktree of `yaat` about its match.
fn told_of(command: &[&str]) -> (Route, Option<(String, bool)>) {
    let facts = FakeFacts::at_root();
    let command = words(command);
    let route = decide(&heavy(&command), &facts);
    (route, facts.matched_against.into_inner())
}

#[test]
fn matched_against_is_told_the_rewritten_words_a_pattern_matched() {
    let (route, told) = told_of(&["dotnet", "build", "X:/dev/yaat.wt/a/src/A.csproj"]);
    routed(route);
    assert_eq!(told, Some(("dotnet build src/A.csproj".to_owned(), true)));
}

#[test]
fn matched_against_is_told_the_rewritten_words_no_pattern_matched() {
    let (route, told) = told_of(&["other", "X:/dev/yaat.wt/a/src/A.csproj", "--verbose"]);
    assert_eq!(route, SILENT, "no pattern says nothing");
    assert_eq!(told, Some(("other src/A.csproj --verbose".to_owned(), false)));
}

#[test]
fn matched_against_is_told_nothing_of_a_run_that_asks_no_pattern() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::at_root();
    let inputs = Inputs {
        local: true,
        ..heavy(&command)
    };
    assert!(matches!(decide(&inputs, &facts), Route::Local { .. }));
    assert_eq!(*facts.matched_against.borrow(), None, "--local");

    let git = words(&["git", "status"]);
    let facts = FakeFacts::at_root();
    assert_eq!(decide(&heavy(&git), &facts), SILENT);
    assert_eq!(*facts.matched_against.borrow(), None, "git stays here before the patterns");
}

#[test]
fn matched_against_and_pattern_for_read_one_pattern_list_alike() {
    let config = crate::support::config();
    let (route, told) = told_of(&["cargo", "test", "--workspace"]);
    assert_eq!(routed(route).pattern, "cargo test*");
    assert_eq!(told, Some(("cargo test --workspace".to_owned(), true)));
    assert_eq!(pattern_for(&config, "yaat", "cargo test --workspace").as_deref(), Some("cargo test*"));
    assert_eq!(
        pattern_for(&config, "YAAT", "CARGO test").as_deref(),
        Some("cargo test*"),
        "any letter case"
    );
    assert_eq!(pattern_for(&config, "yaat", "other src/A.csproj"), None);
    assert_eq!(pattern_for(&config, "unlisted", "cargo test"), None);
}

#[test]
fn matched_against_pattern_for_answers_the_first_pattern_of_the_first_list() {
    let config = Config::parse(
        r#"{"host": "builder-1", "slots": 2, "repos": {"yaat": ["cargo*"]},
            "builders": [
                {"host": "off", "os": "windows", "routed": false, "repos": {"yaat": ["cargo test --off*"]}},
                {"host": "on", "os": "windows", "repos": {"yaat": ["cargo test*", "cargo*"]}}
            ]}"#,
    )
    .expect("the fixture is usable");
    assert_eq!(pattern_for(&config, "yaat", "cargo test --off").as_deref(), Some("cargo test*"));
    assert_eq!(pattern_for(&config, "yaat", "cargo build").as_deref(), Some("cargo*"));
}

pub(crate) fn routed(route: Route) -> RemoteRun {
    assert!(matches!(route, Route::Routed(_)), "the command runs here: {:?}", local_line(&route));
    match route {
        Route::Routed(run) => *run,
        Route::Local { .. } | Route::Refused(_) | Route::Stage(_) => unreachable!("asserted to route"),
    }
}

fn local_line(route: &Route) -> Option<String> {
    match route {
        Route::Local { reason } => reason.as_ref().map(LocalReason::line),
        Route::Refused(refusal) => Some(refusal.line()),
        Route::Routed(_) => Some("routed".to_owned()),
        Route::Stage(_) => Some("staged".to_owned()),
    }
}

fn place(prefix: &str, checkout: &str) -> Place {
    Place {
        checkout: checkout.to_owned(),
        ..place_at(prefix)
    }
}

/// The top-level `host` of a routing file as the builder a run goes to: Windows, the default root, no id.
fn host_builder(alias: &str, slots: u32) -> Builder {
    Builder {
        alias: alias.to_owned(),
        os: BuilderOs::Windows,
        root: None,
        slots,
        id: None,
        data: None,
    }
}

fn routing_all() -> Config {
    Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"]}}"#).expect("usable")
}

/// The source-revision word a routed build carries: the fixture worktree's [`HEAD`].
fn stamp() -> String {
    format!("-p:SourceRevisionId={HEAD}")
}

/// A command's words as the builder gets them: `list` with the source-revision word after the last one.
fn stamped(list: &[&str]) -> Vec<String> {
    let mut words = words(list);
    words.push(stamp());
    words
}

/// How many times the decision asked for the worktree's HEAD: once for every routed run, none for one that runs here.
fn head_asks(facts: &FakeFacts) -> usize {
    facts.asked().iter().filter(|question| question.as_str() == "head_sha").count()
}

#[test]
fn the_control_command_routes_from_the_root() {
    let command = words(&["dotnet", "test", "X:/dev/yaat.wt/a/tests/T.csproj"]);
    let facts = FakeFacts::at_root();
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(
        run,
        RemoteRun {
            builder: host_builder("builder-1", 2),
            root: ROOT.to_owned(),
            root_id: fake_id(ROOT),
            leaf: "a".to_owned(),
            siblings: Vec::new(),
            absent_siblings: Vec::new(),
            carried_folders_problem: None,
            user_tools: Vec::new(),
            user_tools_problem: None,
            repo: "yaat".to_owned(),
            key: work_folder_key(ROOT),
            subfolder: String::new(),
            pattern: "dotnet *".to_owned(),
            words: stamped(&["dotnet", "test", "tests/T.csproj"]),
            fallback: command.clone(),
            program_named: false,
            outputs: words(&["**/bin/**", "**/.godot/mono/temp/bin/**"]),
            outputs_list: None,
            failure_outputs: Vec::new(),
            inputs: Vec::new(),
            inputs_file: None,
            dropped_no_build: false,
            send: None,
            outputs_withheld: false,
            declared: Declared::No,
            desktop: None,
            source_revision: Some(HEAD.to_owned()),
            later: Vec::new(),
            balanced: None,
            cross_build: None,
            cross_build_blocked: None,
            bins_withheld: false,
            pre_restore: None,
            standings: Standings::default(),
        }
    );
    assert_eq!(run.lines(), Vec::<&str>::new());
    assert_eq!(facts.asked(), ["config", "place", "file_in_folder dotnet", "head_sha"]);
    assert_eq!(facts.desktop_read.get(), 1, "a routed command reads the desktop file once");
}

#[test]
fn a_light_gate_routes_like_a_heavy_one_and_critical_or_none_ask_nothing() {
    let command = words(&["dotnet", "test"]);
    let heavy_facts = FakeFacts::at_root();
    let light_facts = FakeFacts::at_root();
    let light_run = routed(decide(&light(&command), &light_facts));
    assert_eq!(light_run, routed(decide(&heavy(&command), &heavy_facts)));
    assert_eq!(light_facts.asked(), heavy_facts.asked(), "a light gate asks what a heavy one asks");
    assert_eq!(light_facts.local_p50_asked.get(), 1, "and its local p50 once");
    assert_eq!(heavy_facts.local_p50_asked.get(), 0, "a heavy gate never asks it");
    for slot in [Slot::Critical, Slot::None] {
        let facts = FakeFacts::at_root();
        let inputs = Inputs { slot, ..heavy(&command) };
        assert_eq!(decide(&inputs, &facts), SILENT, "{slot:?}");
        assert!(facts.asked().is_empty(), "{slot:?} asked {:?}", facts.asked());
        assert_eq!(facts.local_p50_asked.get(), 0, "{slot:?}");
    }
}

#[test]
fn a_light_gate_with_no_local_history_routes() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        .with_figures("win-2", figures(1, Some(100.0)))
        .with_figures("win-3", figures(1, Some(50.0)));
    let run = routed(decide(&light(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "scored as a heavy run is");
    let entry = |alias: &str, tenths| BalancedEntry {
        alias: alias.to_owned(),
        tenths,
        free: 1,
        cold: false,
        spared: false,
        trial: false,
    };
    assert_eq!(
        run.balanced,
        Some(Balanced {
            entries: vec![entry("win-3", 500), entry("win-2", 1000)],
            has_duration: true,
        }),
        "two scored builders are balanced, the chosen one first"
    );
    assert_eq!(facts.local_p50_asked.get(), 1);
    assert_eq!(facts.figures_asked.get(), 1);
}

#[test]
fn a_light_gate_with_a_local_p50_and_no_builder_duration_routes() {
    let facts = FakeFacts {
        local_p50: Some(1.0),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
    }
    .with_figures("win-2", figures(1, None))
    .with_figures("win-3", figures(1, None));
    let run = routed(decide(&light(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-2", "without a duration nothing is proven, so the run routes");
    assert_eq!(facts.local_p50_asked.get(), 1);
    assert_eq!(facts.figures_asked.get(), 1);
}

#[test]
fn a_light_git_hook_run_follows_the_hooks_rule_as_a_heavy_one_does() {
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        git_hook: true,
        ..light(&command)
    };
    let no_hooks = FakeFacts::at_root();
    assert_eq!(decide(&inputs, &no_hooks), SILENT);
    assert_eq!(no_hooks.asked(), ["config"]);

    let consented = hooks_facts(Some(r#"["Yaat"]"#));
    let run = routed(decide(&inputs, &consented));
    assert_eq!(run.repo, "yaat");
    assert_eq!(consented.asked(), ["config", "place", "file_in_folder dotnet", "head_sha"]);

    let unnamed = hooks_facts(Some(r#"["other"]"#));
    assert_eq!(decide(&inputs, &unnamed), SILENT);
    assert_eq!(unnamed.asked(), ["config", "place"], "the repo is read, nothing more");
    for facts in [&no_hooks, &unnamed] {
        assert_eq!(facts.local_p50_asked.get(), 0, "a hook run kept here asks no local p50");
    }
}

#[test]
fn a_light_git_or_prek_command_stays_local() {
    for command in [&["git", "status"][..], &["prek", "run"]] {
        let command = words(command);
        let facts = FakeFacts::with_config(routing_all());
        assert_eq!(decide(&light(&command), &facts), SILENT, "{command:?}");
        assert_eq!(facts.asked(), ["config"], "{command:?}");
        assert_eq!(facts.local_p50_asked.get(), 0, "{command:?}");
    }
}

#[test]
fn a_light_command_matching_a_declared_local_pattern_runs_here_asking_no_local_p50() {
    let facts = FakeFacts {
        local_p50: Some(1.0),
        ..local_facts(&["dotnet test*"])
    }
    .with_figures("builder-1", figures(1, Some(100.0)));
    assert_eq!(
        local_line(&decide(&light(&words(&["dotnet", "test", "x"])), &facts)).as_deref(),
        Some("gate: not routed: .gate/local.toml keeps it here (dotnet test*)")
    );
    assert_eq!(facts.local_read.get(), 1);
    assert_eq!(facts.local_p50_asked.get(), 0, "the local file keeps it before any p50 is asked");
    assert_eq!(facts.figures_asked.get(), 0);
}

#[test]
fn a_light_gate_proven_faster_here_stays_here_and_says_why() {
    let facts = FakeFacts {
        local_p50: Some(9.0),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
    }
    .with_figures("win-2", figures(1, Some(14.0)))
    .with_figures("win-3", figures(1, Some(20.0)));
    let command = words(&["dotnet", "build"]);
    let route = decide(&light(&command), &facts);
    assert_eq!(
        route,
        Route::Local {
            reason: Some(LocalReason::FasterHere {
                here_tenths: 90,
                builder: "win-2".to_owned(),
                there_tenths: 140,
            })
        }
    );
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: faster here: about 9 s here, win-2 about 14 s")
    );
    assert_eq!(facts.figures_asked.get(), 1);
    assert_eq!(
        routed(decide(&heavy(&command), &facts)).builder.alias,
        "win-2",
        "a heavy gate has no proof-of-speed exception"
    );
}

#[test]
fn a_light_gate_with_one_capable_builder_still_compares() {
    let command = words(&["dotnet", "build"]);
    let kept = FakeFacts {
        local_p50: Some(9.0),
        ..FakeFacts::with_config(routing_all())
    }
    .with_figures("builder-1", figures(1, Some(14.0)));
    let route = decide(&light(&command), &kept);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: faster here: about 9 s here, builder-1 about 14 s")
    );
    assert_eq!(kept.figures_asked.get(), 1, "one builder's figures are asked for the compare");

    let slower_here = FakeFacts {
        local_p50: Some(12.0),
        ..FakeFacts::with_config(routing_all())
    }
    .with_figures("builder-1", figures(1, Some(14.0)));
    let run = routed(decide(&light(&command), &slower_here));
    assert_eq!(run.builder.alias, "builder-1", "12 s is not under 80% of 14 s");
    assert_eq!(run.balanced, None, "one builder alone is never balanced");
    assert_eq!(slower_here.figures_asked.get(), 1);
}

#[test]
fn a_light_gate_with_a_builder_that_has_room_counts_no_wait() {
    let facts_of = |p50: f64| {
        FakeFacts {
            local_p50: Some(p50),
            line_wait: 100.0,
            ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        }
        .with_figures("win-2", figures(0, Some(5.0)))
        .with_figures("win-3", figures(1, Some(10.0)))
    };
    let command = words(&["dotnet", "build"]);
    let routes = facts_of(8.0);
    assert_eq!(
        routed(decide(&light(&command), &routes)).builder.alias,
        "win-3",
        "8 s is 80% of 10 s alone"
    );
    let stays = facts_of(7.9);
    assert_eq!(decide(&light(&command), &stays), stays_faster_here(79, "win-3", 100));
    for facts in [routes, stays] {
        assert!(facts.line_wait_asked.borrow().is_empty(), "no wait is asked");
    }
}

#[test]
fn a_light_gate_with_every_builder_full_counts_the_one_wait_of_the_line() {
    let facts_of = |p50: f64| {
        FakeFacts {
            local_p50: Some(p50),
            line_wait: 5.0,
            ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        }
        .with_figures("win-2", figures(0, Some(20.0)))
        .with_figures("win-3", figures(0, Some(10.0)))
    };
    let command = words(&["dotnet", "build"]);
    let stays = facts_of(11.9);
    assert_eq!(
        decide(&light(&command), &stays),
        stays_faster_here(119, "win-3", 150),
        "11.9 s is under 80% of 10 s and the 5 s wait"
    );
    let routes = facts_of(12.0);
    assert_eq!(
        routed(decide(&light(&command), &routes)).builder.alias,
        "win-3",
        "12 s is 80% of the 15 s"
    );
    for facts in [stays, routes] {
        assert_eq!(
            *facts.line_wait_asked.borrow(),
            [(words(&["win-2", "win-3"]), Some(10.0))],
            "asked once of both, for the duration on the compared builder"
        );
    }
}

#[test]
fn a_light_gate_steered_off_a_free_mac_asks_the_wait_of_the_builders_left() {
    let facts = FakeFacts {
        local_p50: Some(95.0),
        line_wait: 30.0,
        ..mac_best_win_3_next("dotnet test*", true)
    };
    assert_eq!(
        decide(&light(&words(&["dotnet", "test", "tests/X"])), &facts),
        stays_faster_here(950, "win-3", 1200),
        "the Mac's free slot is none this run may take, so the 90 s and the 30 s wait are compared"
    );
    assert_eq!(*facts.line_wait_asked.borrow(), [(words(&["win-2", "win-3"]), Some(90.0))]);
}

#[test]
fn a_light_gate_with_full_builders_and_no_duration_asks_no_wait() {
    let facts = FakeFacts {
        local_p50: Some(1.0),
        line_wait: 100.0,
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
    }
    .with_figures("win-2", figures(0, None))
    .with_figures("win-3", figures(0, None));
    assert_eq!(
        routed(decide(&light(&words(&["dotnet", "build"])), &facts)).builder.alias,
        "win-2",
        "nothing to compare"
    );
    assert!(facts.line_wait_asked.borrow().is_empty(), "no wait is asked");
}

/// The route of a light gate proven faster here than on `builder`, each figure in tenths of a second.
fn stays_faster_here(here_tenths: u64, builder: &str, there_tenths: u64) -> Route {
    Route::Local {
        reason: Some(LocalReason::FasterHere {
            here_tenths,
            builder: builder.to_owned(),
            there_tenths,
        }),
    }
}

#[test]
fn a_light_gate_under_a_covering_parent_is_judged_as_its_uncovered_decision_would_route() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts {
        local_p50: Some(9.0),
        ..FakeFacts::at_root()
    };
    let inputs = Inputs {
        parent: Nested::Covering,
        ..light(&command)
    };
    assert_eq!(
        decide(&inputs, &facts),
        Route::Local {
            reason: Some(LocalReason::RoutableUnderParent {
                pattern: "dotnet *".to_owned()
            })
        }
    );
    assert_eq!(
        facts.desktop_read.get(),
        1,
        "the uncovered decision reads it, as an uncovered gate's does"
    );
    assert_eq!(
        facts.local_p50_asked.get(),
        1,
        "the uncovered decision asks the local p50, as an uncovered light gate's does"
    );
}

#[test]
fn a_light_pin_routes() {
    let facts = FakeFacts {
        local_p50: Some(1.0),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
    }
    .with_figures("win-2", figures(1, Some(100.0)));
    let command = words(&["dotnet", "build"]);
    let inputs = Inputs {
        slot: Slot::Light,
        ..pinned_to(&command, "win-2")
    };
    assert_eq!(routed(decide(&inputs, &facts)).builder.alias, "win-2", "a pin is not compared");
    assert_eq!(facts.local_p50_asked.get(), 0);
    assert_eq!(facts.figures_asked.get(), 0);
}

#[test]
fn a_pin_on_no_slot_is_refused() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS));
    let inputs = Inputs {
        slot: Slot::None,
        ..pinned_to(&command, "win-2")
    };
    assert_eq!(
        refused(decide(&inputs, &facts)),
        PinRefusal::CannotRoute {
            host: "win-2".to_owned(),
            why: "only a heavy or light run routes, and this one is --slot none".to_owned(),
        }
    );
}

/// `inputs` on the critical slot.
fn critical(inputs: Inputs<'_>) -> Inputs<'_> {
    Inputs {
        slot: Slot::Critical,
        ..inputs
    }
}

/// `dotnet *` routed for `yaat` on every builder of `builders`, with `critical` as the routing file's table.
fn critical_config(table: &str, builders: &str) -> Config {
    with_builders(&format!(r#"{{"yaat": ["dotnet *"]}}, "critical": {table}"#), builders)
}

/// The refusal of a critical run the routing file's `critical` table does not list, `problem` said after it.
fn critical_not_listed(problem: &str) -> String {
    format!(
        "gate: not routed: remote.json's critical table has no pattern of yaat for this command{problem}; a critical run given --builder or \
         --os never runs here"
    )
}

#[test]
fn a_critical_run_the_critical_table_lists_goes_to_its_builder_or_os() {
    let command = words(&["dotnet", "build"]);
    let config = critical_config(r#"{"YAAT": ["cargo *", "dotnet build*"]}"#, TWO_WINDOWS);
    let facts = FakeFacts::with_config(config);
    let run = routed(decide(&critical(pinned_to(&command, "win-2")), &facts));
    assert_eq!((run.builder.alias.as_str(), run.pattern.as_str()), ("win-2", "*"));
    assert!(run.later.is_empty(), "a pin has no next builder");
    let run = routed(decide(&critical(on_os(&command, BuilderOs::Windows)), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(later_aliases(&run), ["win-3", "builder-1"]);
    let later = later_run(&critical(on_os(&command, BuilderOs::Windows)), &facts, &run.later[0]).expect("the next builder can be tried");
    assert_eq!(later.builder.alias, "win-3");
}

#[test]
fn a_critical_run_the_critical_table_does_not_list_is_refused() {
    let command = words(&["dotnet", "build"]);
    for (table, problem) in [
        ("{}", ""),
        (r#"{"other": ["*"]}"#, ""),
        (r#"{"yaat": ["dotnet test*"]}"#, ""),
        (r#"["*"]"#, " (critical must be a JSON object)"),
    ] {
        let facts = FakeFacts::with_config(critical_config(table, TWO_WINDOWS));
        for inputs in [pinned_to(&command, "win-2"), on_os(&command, BuilderOs::Windows)] {
            assert_eq!(refused(decide(&critical(inputs), &facts)).line(), critical_not_listed(problem), "{table}");
            routed(decide(&inputs, &facts));
        }
    }
}

#[test]
fn a_critical_run_the_critical_table_lists_still_needs_an_ordinary_pattern() {
    let command = words(&["cargo", "bench"]);
    let config = critical_config(r#"{"yaat": ["*"]}"#, MAC_BUILD);
    let facts = FakeFacts::with_config(config);
    assert_eq!(
        refused(decide(&critical(pinned_to(&command, "mac-1")), &facts)).line(),
        "gate: --builder mac-1: this command is not one the repo routes (none of its patterns matches the command)"
    );
    assert_eq!(refused(decide(&critical(on_os(&command, BuilderOs::Macos)), &facts)).line(), no_mac());
}

#[test]
fn a_critical_run_asking_for_no_builder_stays_here_and_reads_no_routing_file() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(critical_config(r#"{"yaat": ["*"]}"#, TWO_WINDOWS));
    assert_eq!(decide(&critical(heavy(&command)), &facts), Route::Local { reason: None });
}

#[test]
fn a_later_builder_of_a_critical_run_no_longer_listed_is_skipped() {
    let command = words(&["dotnet", "build"]);
    let listed = FakeFacts::with_config(critical_config(r#"{"yaat": ["*"]}"#, TWO_WINDOWS));
    let inputs = critical(on_os(&command, BuilderOs::Windows));
    let run = routed(decide(&inputs, &listed));
    let now = FakeFacts::with_config(critical_config("{}", TWO_WINDOWS));
    let line = critical_not_listed("");
    assert_eq!(
        later_run(&inputs, &now, &run.later[0]).expect_err("it is skipped").as_deref(),
        line.strip_prefix("gate: ")
    );
}

#[test]
fn a_critical_run_takes_a_hidden_desktop_only() {
    let command = words(&["tool", "x"]);
    let consents = Some(r#"{"yaat": ["tool *"]}, "critical": {"yaat": ["tool *"]}"#);
    let locked = session_facts(consents, None, declaration(&["tool *"], &[]));
    let session = session_facts(consents, Some(r#"{"yaat": ["tool *"]}"#), declaration(&[], &["tool *"]));
    for facts in [&locked, &session] {
        for inputs in [pinned_to(&command, "builder-1"), on_os(&command, BuilderOs::Windows)] {
            assert_eq!(
                refused(decide(&critical(inputs), facts)).line(),
                "gate: not routed: this command matches a desktop pattern of .gate/desktop.toml; a critical run takes a hidden desktop only, \
                 so give --desktop hidden"
            );
            assert_eq!(routed(decide(&hidden_run(critical(inputs)), facts)).desktop, Some(DesktopMode::Hidden));
        }
    }
}

#[test]
fn local_on_a_heavy_gate_says_not_routed_and_asks_nothing_not_even_the_routing_file() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts::at_root();
    let route = decide(
        &Inputs {
            local: true,
            ..heavy(&command)
        },
        &facts,
    );
    assert_eq!(
        route,
        Route::Local {
            reason: Some(LocalReason::LocalFlag)
        }
    );
    assert_eq!(local_line(&route).as_deref(), Some("gate: not routed: --local"));
    assert_eq!(facts.asked(), Vec::<String>::new());
    let light = Inputs {
        slot: Slot::Light,
        local: true,
        ..heavy(&command)
    };
    assert_eq!(
        decide(&light, &facts),
        Route::Local {
            reason: Some(LocalReason::LocalFlag)
        },
        "a light --local says why as a heavy one does"
    );
    assert_eq!(facts.asked(), Vec::<String>::new());
}

#[test]
fn local_with_no_routing_file_still_says_not_routed() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        config: Ok(None),
        ..FakeFacts::at_root()
    };
    let route = decide(
        &Inputs {
            local: true,
            ..heavy(&command)
        },
        &facts,
    );
    assert_eq!(local_line(&route).as_deref(), Some("gate: not routed: --local"));
    assert_eq!(facts.asked(), Vec::<String>::new());
}

#[test]
fn no_routing_file_runs_here_silently_asking_no_git_fact() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        config: Ok(None),
        ..FakeFacts::at_root()
    };
    assert_eq!(decide(&heavy(&command), &facts), SILENT);
    assert_eq!(facts.asked(), ["config"]);
}

#[test]
fn an_unusable_routing_file_on_a_heavy_gate_says_ignored_and_runs_here() {
    let reason = Config::parse("{").expect_err("broken");
    let path = PathBuf::from(r"C:\gate\remote.json");
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        config: Err(ConfigProblem {
            path: path.clone(),
            reason: reason.clone(),
        }),
        ..FakeFacts::at_root()
    };
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        route,
        Route::Local {
            reason: Some(LocalReason::Ignored {
                path,
                reason: reason.clone()
            })
        }
    );
    assert_eq!(
        local_line(&route),
        Some(format!(r"gate: ignored C:\gate\remote.json: {reason}; running locally"))
    );
    assert_eq!(facts.asked(), ["config"]);
}

#[test]
fn an_unusable_routing_file_is_said_even_inside_a_git_hook() {
    let command = words(&["git", "commit"]);
    let facts = FakeFacts {
        config: Err(ConfigProblem {
            path: PathBuf::from("remote.json"),
            reason: "host is missing".to_owned(),
        }),
        ..FakeFacts::at_root()
    };
    let inputs = Inputs {
        git_hook: true,
        ..heavy(&command)
    };
    assert_eq!(
        local_line(&decide(&inputs, &facts)).as_deref(),
        Some("gate: ignored remote.json: host is missing; running locally")
    );
}

#[test]
fn a_git_hook_stays_local() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts::at_root();
    let inputs = Inputs {
        git_hook: true,
        ..heavy(&command)
    };
    assert_eq!(decide(&inputs, &facts), SILENT);
    assert_eq!(facts.asked(), ["config"]);
}

/// A gate at the root of `yaat` under a routing file routing `dotnet *` whose `hooks` value is `hooks` (no key at all
/// for `None`).
fn hooks_facts(hooks: Option<&str>) -> FakeFacts {
    let key = hooks.map_or_else(String::new, |value| format!(r#", "hooks": {value}"#));
    let config = Config::parse(&format!(r#"{{"host": "builder-1", "slots": 2, "repos": {{"yaat": ["dotnet *"]}}{key}}}"#)).expect("usable");
    FakeFacts::with_config(config)
}

#[test]
fn a_hook_run_in_a_consented_repo_routes() {
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        git_hook: true,
        ..heavy(&command)
    };
    let facts = hooks_facts(Some(r#"["Yaat"]"#));
    let run = routed(decide(&inputs, &facts));

    assert_eq!(run.repo, "yaat");
    assert_eq!(run.pattern, "dotnet *", "the repo's usual pattern match");
    assert_eq!(facts.asked(), ["config", "place", "file_in_folder dotnet", "head_sha"]);
}

#[test]
fn a_hook_run_in_a_repo_hooks_does_not_name_stays_local_silently() {
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        git_hook: true,
        ..heavy(&command)
    };
    let facts = hooks_facts(Some(r#"["other"]"#));
    let route = decide(&inputs, &facts);

    assert_eq!(route, SILENT);
    assert_eq!(local_line(&route), None, "no line");
    assert_eq!(facts.asked(), ["config", "place"], "the repo is read, nothing more");
    assert_eq!(facts.siblings_read.get(), 0, "no siblings file is read for a repo hooks does not name");
}

#[test]
fn a_hook_run_whose_place_cannot_be_read_stays_local_silently() {
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        git_hook: true,
        ..heavy(&command)
    };
    let facts = FakeFacts {
        place: Err("git rev-parse --show-toplevel failed".to_owned()),
        ..hooks_facts(Some(r#"["yaat"]"#))
    };

    assert_eq!(decide(&inputs, &facts), SILENT);
    assert_eq!(facts.asked(), ["config", "place"], "no git fact is asked after the failed place");
}

#[test]
fn a_hook_run_asks_git_nothing_more_when_hooks_names_no_repo() {
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        git_hook: true,
        ..heavy(&command)
    };
    for hooks in [None, Some("[]"), Some(r#""yaat""#), Some(r#"[""]"#)] {
        let facts = hooks_facts(hooks);
        assert_eq!(decide(&inputs, &facts), SILENT, "{hooks:?}");
        assert_eq!(facts.asked(), ["config"], "{hooks:?}");
        assert_eq!(facts.siblings_read.get(), 0, "{hooks:?}");
    }
}

#[test]
fn a_consented_hook_run_whose_first_word_is_git_or_prek_stays_local() {
    for command in [&["git", "commit"][..], &["prek", "run"]] {
        let words = words(command);
        let inputs = Inputs {
            git_hook: true,
            ..heavy(&words)
        };
        let facts = hooks_facts(Some(r#"["yaat"]"#));
        assert_eq!(decide(&inputs, &facts), SILENT, "{command:?}");
        assert_eq!(facts.asked(), ["config"], "{command:?}");
    }
}

#[test]
fn no_non_empty_word_or_a_git_or_prek_command_stays_local() {
    let commands: [&[&str]; 9] = [
        &[],
        &["", ""],
        &["git", "status"],
        &["GIT.EXE", "status"],
        &[r"C:\Program Files\Git\cmd\git.exe", "status"],
        &["", "git", "status"],
        &["prek", "run"],
        &["/usr/bin/prek.cmd", "run"],
        &["git.", "status"],
    ];
    for command in commands {
        let command = words(command);
        let facts = FakeFacts::with_config(routing_all());
        assert_eq!(decide(&heavy(&command), &facts), SILENT, "{command:?}");
        assert_eq!(facts.asked(), ["config"], "{command:?}");
    }
    // A path sent as a program's name is read the same way: a `git` or `prek` the rewrite would send stays here, before
    // any pattern is asked.
    for command in [[r"C:\x\git.exe.exe", "status"], [r"C:\x\prek.exe.exe", "run"]] {
        let command = words(&command);
        let facts = FakeFacts::with_config(routing_all());
        assert_eq!(decide(&heavy(&command), &facts), SILENT, "{command:?}");
        assert_eq!(facts.asked(), ["config", "place", "subst_target C"], "{command:?}");
    }
    let command = words(&["gitk", "x"]);
    assert!(matches!(
        decide(&heavy(&command), &FakeFacts::with_config(routing_all())),
        Route::Routed(_)
    ));
}

#[test]
fn a_prek_run_naming_its_files_routes_on_its_repo_s_pattern() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["prek run *"]}}"#).expect("usable");
    let commands: [&[&str]; 4] = [
        &["prek", "run", "--files", "src/a.cs", "src/b.cs"],
        &["prek", "run", "--all-files"],
        &["prek", "run", "-a"],
        &["PREK", "run", "--files=src/a.cs"],
    ];
    for command in commands {
        let command = words(command);
        let facts = FakeFacts::with_config(config.clone());
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.pattern, "prek run *", "{command:?}");
        assert_eq!(run.words, command, "{command:?}");
    }
    // A `.EXE` first word names `prek` too, so it no longer stays here silently: no pattern matches its text as written.
    let named = words(&["PREK.EXE", "run", "--files=src/a.cs"]);
    let facts = FakeFacts::with_config(config);
    let route = decide(&heavy(&named), &facts);
    assert_eq!(route, SILENT, "no pattern matches its text as written");
    assert_eq!(
        facts.matched_against.into_inner(),
        Some(("PREK.EXE run --files=src/a.cs".to_owned(), false)),
        "the patterns are asked about it, so it no longer stays here by name"
    );
}

#[test]
fn only_a_prek_run_naming_its_files_is_one() {
    let cases: [(&[&str], bool); 13] = [
        (&["prek", "run", "--files", "src/a.cs"], true),
        (&["prek", "run", "--all-files"], true),
        (&["prek", "run", "-a"], true),
        (&["PREK.EXE", "run", "--files=src/a.cs"], true),
        (&[r".\prek.cmd", "run", "--all-files"], true),
        (&["", "prek", "run", "-a"], true),
        (&["prek", "run"], false),
        (&["prek", "run", "--hook-stage", "pre-commit"], false),
        (&["prek", "--files", "x", "run"], false),
        (&["prek", "autoupdate", "--all-files"], false),
        (&["git", "run", "--all-files"], false),
        (&["dotnet", "run", "--all-files"], false),
        (&[], false),
    ];
    for (command, expected) in cases {
        assert_eq!(is_prek_naming_files(&words(command)), expected, "{command:?}");
    }
}

#[test]
fn a_prek_command_that_names_no_files_stays_local_whatever_the_patterns() {
    let commands: [&[&str]; 6] = [
        &["prek", "run"],
        &["prek", "run", "--hook-stage", "pre-commit"],
        &["prek", "install"],
        &["prek", "--files", "x", "run"],
        &["prek", "autoupdate", "--all-files"],
        &["prek", "run", "--from-ref", "a", "--to-ref", "b"],
    ];
    for command in commands {
        let command = words(command);
        let facts = FakeFacts::with_config(routing_all());
        assert_eq!(decide(&heavy(&command), &facts), SILENT, "{command:?}");
        assert_eq!(facts.asked(), ["config"], "{command:?}");
    }
}

#[test]
fn a_prek_run_naming_its_files_in_a_git_hook_stays_local() {
    let command = words(&["prek", "run", "--files", "src/a.cs"]);
    let inputs = Inputs {
        git_hook: true,
        ..heavy(&command)
    };
    let facts = hooks_facts(Some(r#"["yaat"]"#));
    let route = decide(&inputs, &facts);
    assert_eq!(route, SILENT);
    assert_eq!(local_line(&route), None, "no line");
    assert_eq!(facts.asked(), ["config"]);
}

#[test]
fn a_covering_parent_keeps_it_here_silently_even_with_local_and_reads_no_routing_file() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts::at_root();
    let inputs = Inputs {
        parent: Nested::Covering,
        local: true,
        ..heavy(&command)
    };
    assert_eq!(decide(&inputs, &facts), SILENT);
    assert_eq!(facts.asked(), Vec::<String>::new());
}

#[test]
fn a_local_parent_keeps_a_routable_run_here_with_its_reason() {
    let command = words(&["dotnet", "build", "X:/dev/yaat.wt/a/src/A.csproj"]);
    routed(decide(&heavy(&command), &FakeFacts::at_root()));
    let facts = FakeFacts::at_root();
    for inputs in [heavy(&command), light(&command)] {
        let route = decide(
            &Inputs {
                local_parent: Some("freeze Godot"),
                ..inputs
            },
            &facts,
        );
        assert_eq!(
            route,
            Route::Local {
                reason: Some(LocalReason::LocalParent {
                    reason: "freeze Godot".to_owned()
                })
            }
        );
        assert_eq!(local_line(&route).as_deref(), Some("gate: not routed: --local parent: freeze Godot"));
    }
    assert_eq!(facts.asked(), Vec::<String>::new(), "kept here before the routing file is read");
    let local = Inputs {
        local: true,
        local_parent: Some("freeze Godot"),
        ..heavy(&command)
    };
    assert_eq!(
        decide(&local, &facts),
        Route::Local {
            reason: Some(LocalReason::LocalFlag)
        },
        "a gate given --local itself says its own flag"
    );
}

#[test]
fn a_covering_parent_stays_silent_even_with_a_local_parent() {
    let command = words(&["dotnet", "build", "X:/dev/yaat.wt/a/src/A.csproj"]);
    assert!(matches!(
        decide(&covered(&command), &FakeFacts::at_root()),
        Route::Local {
            reason: Some(LocalReason::RoutableUnderParent { .. })
        }
    ));
    for parent in [Nested::Covering, Nested::Lent, Nested::BoxRun] {
        let inputs = Inputs {
            parent,
            local_parent: Some("freeze Godot"),
            ..light(&command)
        };
        assert_eq!(decide(&inputs, &FakeFacts::at_root()), SILENT, "{parent:?}");
    }
}

/// A light gate a parent's slot covers, running `command`.
fn covered(command: &[String]) -> Inputs<'_> {
    Inputs {
        parent: Nested::Covering,
        ..light(command)
    }
}

/// The route of a covered gate that says its desktop `pattern` runs here because its parent gate does.
fn under_parent(pattern: &str) -> Route {
    Route::Local {
        reason: Some(LocalReason::DesktopUnderParent { pattern: pattern.to_owned() }),
    }
}

#[test]
fn a_covered_gate_matching_a_consented_desktop_pattern_says_it_runs_here_under_parent() {
    let facts = desktop_facts(Some(r#"{"YAAT": ["dotnet test*"]}"#), &["dotnet test*"]);
    let command = words(&["dotnet", "test"]);
    let route = decide(&covered(&command), &facts);
    assert_eq!(route, under_parent("dotnet test*"));
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: a desktop command runs on this PC because its parent gate runs here (desktop pattern 'dotnet test*')")
    );
    assert_eq!(facts.desktop_read.get(), 1);
    let heavy_covered = Inputs {
        slot: Slot::Heavy,
        ..covered(&command)
    };
    assert_eq!(decide(&heavy_covered, &facts), under_parent("dotnet test*"), "a heavy gate says it too");
}

#[test]
fn a_covered_gate_matches_desktop_patterns_against_its_rewritten_words() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test tests*"]}"#), &["dotnet test tests*"]);
    let command = words(&[r"C:\Program Files\dotnet\dotnet.exe", "test", "X:/dev/yaat.wt/a/tests/T.csproj"]);
    assert_eq!(
        decide(&covered(&command), &facts),
        under_parent("dotnet test tests*"),
        "the pattern matches `dotnet test tests/T.csproj`, the words as the rewrite sends them"
    );
}

#[test]
fn a_covered_gate_matching_a_consented_session_pattern_says_it_runs_here_under_parent() {
    let facts = session_facts(None, Some(r#"{"yaat": ["tool *"]}"#), declaration(&[], &["tool *"]));
    assert_eq!(decide(&covered(&words(&["tool", "x"])), &facts), under_parent("tool *"));
}

#[test]
fn a_covered_gate_matching_an_unconsented_desktop_pattern_stays_silent() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet build*"]}"#), &["dotnet test*"]);
    assert_eq!(decide(&covered(&words(&["dotnet", "test"])), &facts), SILENT);
    assert_eq!(
        facts.desktop_read.get(),
        2,
        "the desktop check reads it, then the uncovered decision, which the unallowed pattern keeps here"
    );
    let unreadable = FakeFacts {
        desktop: Err("bad toml".to_owned()),
        ..desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &[])
    };
    assert_eq!(
        decide(&covered(&words(&["dotnet", "test"])), &unreadable),
        SILENT,
        "a covered gate never says a desktop file problem"
    );
    let unusable = FakeFacts {
        config: Err(ConfigProblem {
            path: PathBuf::from("remote.json"),
            reason: "not JSON".to_owned(),
        }),
        ..FakeFacts::at_root()
    };
    assert_eq!(
        decide(&covered(&words(&["dotnet", "test"])), &unusable),
        SILENT,
        "nor an unusable routing file"
    );
    assert_eq!(
        unusable.asked(),
        ["config", "config"],
        "the desktop check reads it, then the uncovered decision"
    );
}

#[test]
fn a_covered_gate_in_a_consented_repo_the_routing_file_does_not_route_says_nothing() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"other": ["dotnet *"]}, "desktop": {"yaat": ["dotnet test*"]}}"#).expect("usable");
    let facts = FakeFacts {
        desktop: Ok(declaration(&["dotnet test*"], &[])),
        ..FakeFacts::with_config(config)
    };
    assert_eq!(decide(&covered(&words(&["dotnet", "test"])), &facts), SILENT);
    assert_eq!(facts.desktop_read.get(), 0);
}

#[test]
fn a_covered_git_command_matching_a_consented_desktop_pattern_says_nothing() {
    let facts = desktop_facts(Some(r#"{"yaat": ["git*"]}"#), &["git*"]);
    for command in [words(&["git", "status"]), words(&[r"C:\Program Files\Git\cmd\git.exe", "status"])] {
        assert_eq!(decide(&covered(&command), &facts), SILENT, "{command:?}");
    }
    assert_eq!(
        facts.desktop_read.get(),
        0,
        "a command that stays on this PC never reads the desktop file"
    );
}

#[test]
fn a_covered_gate_in_a_repo_with_no_desktop_consent_matching_a_declared_desktop_pattern_says_nothing() {
    for (case, desktop) in [("no key", None), ("another repo", Some(r#"{"other": ["dotnet test*"]}"#))] {
        let facts = desktop_facts(desktop, &["dotnet test*"]);
        assert_eq!(decide(&covered(&words(&["dotnet", "test"])), &facts), SILENT, "{case}");
        assert_eq!(
            facts.desktop_read.get(),
            1,
            "{case}: only the uncovered decision reads it, and the unallowed pattern keeps the run here"
        );
    }
    let unplaced = FakeFacts {
        place: Ok(None),
        ..desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"])
    };
    assert_eq!(decide(&covered(&words(&["dotnet", "test"])), &unplaced), SILENT, "no worktree");
    assert_eq!(unplaced.desktop_read.get(), 0);
}

/// The route of a covered gate that says its command matches the routing `pattern` but runs here because its parent
/// gate does.
fn routable_under_parent(pattern: &str) -> Route {
    Route::Local {
        reason: Some(LocalReason::RoutableUnderParent { pattern: pattern.to_owned() }),
    }
}

#[test]
fn a_covered_gate_matching_a_routing_pattern_says_it_would_route_without_its_parent() {
    let facts = desktop_facts(None, &[]);
    let command = words(&["dotnet", "test"]);
    let route = decide(&covered(&command), &facts);
    assert_eq!(route, routable_under_parent("dotnet *"));
    assert_eq!(
        local_line(&route).as_deref(),
        Some(
            "gate: this command matches routing pattern 'dotnet *' but runs on this PC because its parent gate runs here; \
             run the outer command without a gate around it to route this one"
        )
    );
    assert_eq!(
        facts.desktop_read.get(),
        1,
        "the uncovered decision reads it, as an uncovered gate's does"
    );
    assert_eq!(facts.local_read.get(), 1);
    let heavy_covered = Inputs {
        slot: Slot::Heavy,
        ..covered(&command)
    };
    assert_eq!(
        decide(&heavy_covered, &facts),
        routable_under_parent("dotnet *"),
        "a heavy gate says it too"
    );
}

#[test]
fn a_covered_gate_its_local_file_keeps_here_says_nothing() {
    let facts = FakeFacts {
        local: Ok(patterns(&["dotnet test*"])),
        ..desktop_facts(None, &[])
    };
    assert_eq!(decide(&covered(&words(&["dotnet", "test"])), &facts), SILENT);
    assert_eq!(facts.local_read.get(), 1);
    let unreadable = FakeFacts {
        local: Err("bad".to_owned()),
        ..desktop_facts(None, &[])
    };
    assert_eq!(
        decide(&covered(&words(&["dotnet", "test"])), &unreadable),
        SILENT,
        "a covered gate never says a local file problem"
    );
}

#[test]
fn a_covered_gate_whose_command_no_routing_pattern_of_a_routed_repo_matches_says_nothing() {
    let facts = desktop_facts(None, &[]);
    assert_eq!(decide(&covered(&words(&["node", "x"])), &facts), SILENT, "no pattern matches");
    let unrouted = FakeFacts::with_config(Config::parse(r#"{"host": "builder-1", "repos": {"other": ["dotnet *"]}}"#).expect("usable"));
    assert_eq!(
        decide(&covered(&words(&["dotnet", "test"])), &unrouted),
        SILENT,
        "the routing file does not route the repo"
    );
    assert_eq!(unrouted.local_read.get(), 0);
    let git = desktop_facts(None, &[]);
    assert_eq!(decide(&covered(&words(&["git", "status"])), &git), SILENT, "git stays here");
    assert_eq!(git.asked(), Vec::<String>::new(), "a command that stays on this PC asks nothing");
}

#[test]
fn a_covered_gate_in_a_git_hook_whose_repo_hooks_does_not_name_says_nothing() {
    let facts = desktop_facts(None, &[]);
    let command = words(&["dotnet", "test"]);
    let hooked = Inputs {
        git_hook: true,
        ..covered(&command)
    };
    assert_eq!(decide(&hooked, &facts), SILENT);
}

#[test]
fn a_covered_light_gate_its_uncovered_decision_finds_faster_here_says_nothing() {
    let facts = FakeFacts {
        local_p50: Some(9.0),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
    }
    .with_figures("win-2", figures(1, Some(14.0)))
    .with_figures("win-3", figures(1, Some(20.0)));
    let command = words(&["dotnet", "build"]);
    assert!(
        matches!(
            decide(&light(&command), &facts),
            Route::Local {
                reason: Some(LocalReason::FasterHere { .. })
            }
        ),
        "uncovered, it is proven faster here"
    );
    assert_eq!(decide(&covered(&command), &facts), SILENT);
}

#[test]
fn a_covered_gate_whose_given_words_its_local_file_keeps_here_says_nothing() {
    let facts = FakeFacts {
        local: Ok(patterns(&["dotnet test --no-build*"])),
        ..desktop_facts(None, &[])
    };
    let given = words(&["dotnet", "test", "--no-build"]);
    let command = words(&["dotnet", "test"]);
    let dropped = Inputs {
        given: Some(&given),
        ..covered(&command)
    };
    assert_eq!(decide(&dropped, &facts), SILENT);
    assert_eq!(facts.local_read.get(), 1);
}

#[test]
fn a_covered_gate_whose_word_names_a_path_outside_the_worktree_says_nothing() {
    let facts = desktop_facts(None, &[]);
    assert_eq!(decide(&covered(&words(&["dotnet", "test", r"..\b\x"])), &facts), SILENT);
}

/// A light gate a light parent lends its slot while a critical request drains, running `command`.
fn lent(command: &[String]) -> Inputs<'_> {
    Inputs {
        parent: Nested::Lent,
        ..light(command)
    }
}

#[test]
fn a_lent_gate_matching_a_routing_pattern_says_nothing_and_reads_only_the_routing_file() {
    let facts = desktop_facts(None, &[]);
    assert_eq!(decide(&lent(&words(&["dotnet", "test"])), &facts), SILENT);
    assert_eq!(
        facts.asked(),
        ["config"],
        "the desktop check finds no repo allowed a desktop pattern and asks nothing more"
    );
    assert_eq!((facts.desktop_read.get(), facts.local_read.get()), (0, 0));
}

#[test]
fn a_lent_gate_matching_a_consented_desktop_pattern_says_it_runs_here_under_parent() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    assert_eq!(decide(&lent(&words(&["dotnet", "test"])), &facts), under_parent("dotnet test*"));
    assert_eq!(facts.local_read.get(), 0, "a lent gate asks no uncovered decision");
}

#[test]
fn a_covered_gate_in_a_box_run_or_with_local_reads_no_routing_file() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    let command = words(&["dotnet", "test"]);
    let in_box = Inputs {
        parent: Nested::BoxRun,
        ..covered(&command)
    };
    let local = Inputs {
        local: true,
        ..covered(&command)
    };
    for (case, inputs) in [("in a box run", in_box), ("with --local", local)] {
        assert_eq!(decide(&inputs, &facts), SILENT, "{case}");
    }
    assert_eq!(facts.asked(), Vec::<String>::new());
    assert_eq!(facts.desktop_read.get(), 0);
}

#[test]
fn a_folder_in_no_git_worktree_runs_here_silently() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        place: Ok(None),
        ..FakeFacts::at_root()
    };
    assert_eq!(decide(&heavy(&command), &facts), SILENT);
    assert_eq!(facts.asked(), ["config", "place"]);
}

#[test]
fn the_repo_is_the_checkout_folder_name_cut_and_matched_in_any_case() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        place: Ok(Some(place("", ".YAAT"))),
        ..FakeFacts::at_root()
    };
    assert_eq!(routed(decide(&heavy(&command), &facts)).repo, "YAAT");
    let unlisted = FakeFacts {
        place: Ok(Some(place("", "other"))),
        ..FakeFacts::at_root()
    };
    assert_eq!(decide(&heavy(&command), &unlisted), SILENT);
    assert_eq!(unlisted.asked(), ["config", "place"]);
}

#[test]
fn rewritten_words_joined_by_spaces_match_and_the_first_pattern_wins() {
    let command = words(&["X:/dev/yaat.wt/a/tool", "--x"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at_root()));
    assert_eq!(run.pattern, "tool *");
    assert_eq!(run.words, ["tool", "--x"]);
    let unmatched = words(&["cargo", "build"]);
    assert_eq!(decide(&heavy(&unmatched), &FakeFacts::at_root()), SILENT);
}

#[test]
fn an_empty_pattern_list_never_matches() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        place: Ok(Some(place("", "empty"))),
        ..FakeFacts::at_root()
    };
    assert_eq!(decide(&heavy(&command), &facts), SILENT);
}

#[test]
fn a_word_outside_the_worktree_says_so() {
    let command = words(&["dotnet", "test", r"..\other\x.csproj"]);
    let route = decide(&heavy(&command), &FakeFacts::at_root());
    assert_eq!(
        local_line(&route).as_deref(),
        Some(r"gate: not routed: ..\other\x.csproj is outside the worktree")
    );
}

#[test]
fn a_word_outside_the_worktree_wins_over_a_folder_holding_nothing() {
    let command = words(&["dotnet", "test", r"..\..\..\other\x.csproj"]);
    let facts = FakeFacts {
        sends: Ok(FolderSends::Nothing),
        ..FakeFacts::at("src/empty/")
    };
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some(r"gate: not routed: ..\..\..\other\x.csproj is outside the worktree")
    );
    assert_eq!(facts.asked(), ["config", "place"]);
}

/// A gate at the root of [`ROOT`] whose folders `trees` hold a `.git`, each a worktree of `yaat`, which the routing
/// file lists.
fn with_trees(trees: &[&str]) -> FakeFacts {
    FakeFacts {
        trees: trees.iter().map(PathBuf::from).collect(),
        checkouts: trees.iter().map(|tree| (PathBuf::from(tree), "yaat".to_owned())).collect(),
        ..FakeFacts::at_root()
    }
}

#[test]
fn a_matched_command_in_another_worktree_says_to_cd_into_it() {
    let other = r"X:\dev\yaat.wt\yaat-780";
    let line = format!("gate: not routed: the command works in {other}; run it with --cd {other}");
    let command = words(&["dotnet", "test", r"X:\dev\yaat.wt\yaat-780\src\x.csproj"]);
    let facts = with_trees(&[r"X:\dev", other]);
    assert_eq!(local_line(&decide(&heavy(&command), &facts)), Some(line.clone()), "the nearest tree");
    assert_eq!(*facts.trees_asked.borrow(), [PathBuf::from(r"X:\dev\yaat.wt\yaat-780\src\x.csproj")]);

    let climb = words(&["dotnet", "test", "../yaat-780/src/x.csproj"]);
    assert_eq!(
        local_line(&decide(&heavy(&climb), &with_trees(&[other]))),
        Some(line),
        "a climb out of the root, read from the gate's folder"
    );

    let spaced = words(&["dotnet", "test", r"X:\dev\my repo.wt\b\x.csproj"]);
    assert_eq!(
        local_line(&decide(&heavy(&spaced), &with_trees(&[r"X:\dev\my repo.wt\b"]))).as_deref(),
        Some(r#"gate: not routed: the command works in "X:\dev\my repo.wt\b"; run it with --cd "X:\dev\my repo.wt\b""#),
        "a tree with a space is quoted"
    );
    // A word holding most of these is a script's text, which names no path; a subst drive standing for the tree does.
    let command = words(&["dotnet", "test", r"S:\src\x.csproj"]);
    for tree in [
        r"X:\dev\a;b",
        r"X:\dev\a&b",
        r"X:\dev\a'b",
        r"X:\dev\a(b)",
        r"X:\dev\a,b",
        r"X:\dev\a=b",
        r"X:\dev\a$b",
        r"X:\dev\a`b",
    ] {
        let facts = FakeFacts {
            devices: vec![('S', format!(r"\??\{tree}"))],
            ..with_trees(&[tree])
        };
        assert_eq!(
            local_line(&decide(&heavy(&command), &facts)),
            Some(format!(r#"gate: not routed: the command works in "{tree}"; run it with --cd "{tree}""#)),
            "a tree with a character a shell reads apart is quoted"
        );
    }
}

#[test]
fn an_outside_word_in_no_worktree_keeps_the_outside_line() {
    let command = words(&["dotnet", "test", r"X:\dev\other\x.csproj"]);
    let facts = with_trees(&[]);
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)).as_deref(),
        Some(r"gate: not routed: X:\dev\other\x.csproj is outside the worktree")
    );
    assert_eq!(*facts.trees_asked.borrow(), [PathBuf::from(r"X:\dev\other\x.csproj")]);

    let share = words(&["dotnet", "test", r"\\host\share\x.csproj"]);
    let anywhere = with_trees(&[r"\\host\share", r"X:\"]);
    assert_eq!(
        local_line(&decide(&heavy(&share), &anywhere)).as_deref(),
        Some(r"gate: not routed: \\host\share\x.csproj is outside the worktree"),
        "a share path names no path to look up"
    );
    assert!(anywhere.trees_asked.borrow().is_empty(), "{:?}", anywhere.trees_asked);
}

#[test]
fn an_outside_path_in_a_declared_sibling_is_not_told_to_cd() {
    // A path climbing out of a subst drive standing for a root stays where Windows stops it, at the drive's root: the
    // rewrite judges it outside, and the tree it lies in is the run's own or a sibling's.
    let command = words(&["dotnet", "test", r"S:\..\x\y.csproj"]);
    for (stands_for, tree) in [
        (r"\??\X:\dev\yaat.wt\b", r"X:\dev\yaat.wt\b"),
        (r"\??\X:\dev\yaat.wt\a", r"X:\dev\yaat.wt\a"),
    ] {
        let facts = FakeFacts {
            devices: vec![('S', stands_for.to_owned())],
            trees: vec![PathBuf::from(tree)],
            checkouts: vec![(PathBuf::from(tree), "yaat".to_owned())],
            ..FakeFacts::with_siblings("", &["b"], &["b"])
        };
        assert_eq!(
            local_line(&decide(&heavy(&command), &facts)).as_deref(),
            Some(r"gate: not routed: S:\..\x\y.csproj is outside the worktree"),
            "{tree}"
        );
        assert_eq!(*facts.trees_asked.borrow(), [PathBuf::from(tree).join(r"x\y.csproj")], "{tree}");
    }
}

#[test]
fn a_command_in_another_worktree_of_an_unlisted_repo_keeps_the_outside_line() {
    let command = words(&["dotnet", "test", r"X:\dev\tools\x.csproj"]);
    let line = Some(r"gate: not routed: X:\dev\tools\x.csproj is outside the worktree");
    let listed = with_trees(&[r"X:\dev\tools"]);
    assert_eq!(
        local_line(&decide(&heavy(&command), &listed)).as_deref(),
        Some(r"gate: not routed: the command works in X:\dev\tools; run it with --cd X:\dev\tools"),
        "a tree of a listed repo"
    );
    for (checkouts, why) in [
        (vec![(PathBuf::from(r"X:\dev\tools"), "tools".to_owned())], "unlisted"),
        (Vec::new(), "unreadable"),
    ] {
        let facts = FakeFacts {
            checkouts,
            ..with_trees(&[r"X:\dev\tools"])
        };
        assert_eq!(local_line(&decide(&heavy(&command), &facts)).as_deref(), line, "{why}");
    }
}

/// The routing file of the cases whose command names another worktree's file: repo `rt` with one pattern, which only
/// the script's rewritten relative form matches.
const RT_ROUTING: &str = r#"{"host": "builder-1", "repos": {"rt": ["pwsh -NoProfile -File rt.ps1 test"]}}"#;

/// A gate at the root of the main checkout of `rt`, whose routing file is [`RT_ROUTING`], knowing the worktree `tree`
/// as one of `checkout`'s.
fn with_rt_tree(tree: &str, checkout: &str) -> FakeFacts {
    FakeFacts {
        config: Ok(Some(Config::parse(RT_ROUTING).expect("usable"))),
        place: Ok(Some(place("", "rt"))),
        trees: vec![PathBuf::from(tree)],
        checkouts: vec![(PathBuf::from(tree), checkout.to_owned())],
        ..FakeFacts::at_root()
    }
}

#[test]
fn a_command_naming_a_file_in_another_worktree_that_matches_there_stays_here_naming_cd() {
    let other = r"X:\dev\yaat.wt\rt-780";
    let script = format!(r"{other}\rt.ps1");
    let command = words(&["pwsh", "-NoProfile", "-File", &script, "test"]);
    let facts = with_rt_tree(other, "rt");
    let line = format!("gate: not routed: the command works in {other}; run it with --cd {other}");

    assert_eq!(local_line(&decide(&heavy(&command), &facts)), Some(line));
    assert_eq!(*facts.trees_asked.borrow(), [PathBuf::from(&script)], "the word's path, asked once");
}

#[test]
fn a_command_naming_a_file_in_another_worktree_that_matches_nothing_there_stays_silent() {
    let other = r"X:\dev\yaat.wt\rt-780";
    let script = format!(r"{other}\rt.ps1");
    let command = words(&["pwsh", "-NoProfile", "-File", &script, "build"]);
    let facts = with_rt_tree(other, "rt");

    assert_eq!(decide(&heavy(&command), &facts), SILENT);
    assert_eq!(*facts.trees_asked.borrow(), [PathBuf::from(&script)], "the word's path, asked once");
}

#[test]
fn a_command_naming_a_file_in_another_repo_s_tree_stays_silent() {
    // The words rewritten against that tree match the pattern; only the repo the routing file lists keeps the command
    // silent.
    let other = r"X:\dev\yaat.wt\tools-1";
    let script = format!(r"{other}\rt.ps1");
    let command = words(&["pwsh", "-NoProfile", "-File", &script, "test"]);
    let facts = with_rt_tree(other, "tools");

    assert_eq!(decide(&heavy(&command), &facts), SILENT);
}

/// [`with_rt_tree`] with the routing file `routing` in place of [`RT_ROUTING`].
fn with_rt_tree_routed(tree: &str, checkout: &str, routing: &str) -> FakeFacts {
    FakeFacts {
        config: Ok(Some(Config::parse(routing).expect("usable"))),
        ..with_rt_tree(tree, checkout)
    }
}

#[test]
fn a_command_naming_a_file_in_another_worktree_is_matched_by_that_tree_s_repo() {
    let other = r"X:\dev\tools.wt\tools-1";
    let script = format!(r"{other}\rt.ps1");
    let routing = r#"{"host": "builder-1", "repos": {"rt": ["pwsh -NoProfile -File rt.ps1 build"],
        "tools": ["pwsh -NoProfile -File rt.ps1 test"]}}"#;
    let test = words(&["pwsh", "-NoProfile", "-File", &script, "test"]);
    let build = words(&["pwsh", "-NoProfile", "-File", &script, "build"]);
    let line = format!("gate: not routed: the command works in {other}; run it with --cd {other}");

    assert_eq!(
        local_line(&decide(&heavy(&test), &with_rt_tree_routed(other, "tools", routing))),
        Some(line),
        "the tree's repo's pattern"
    );
    assert_eq!(
        decide(&heavy(&build), &with_rt_tree_routed(other, "tools", routing)),
        SILENT,
        "the run's own repo's pattern is not that tree's"
    );
}

#[test]
fn a_command_naming_files_in_another_worktree_and_in_its_own_stays_silent() {
    // Run from that tree, the word in the run's own tree would be outside it: no --cd routes the command.
    let other = r"X:\dev\yaat.wt\rt-780";
    let script = format!(r"{other}\rt.ps1");
    let routing = r#"{"host": "builder-1", "repos": {"rt": ["pwsh -NoProfile -File rt.ps1 test *"]}}"#;
    let command = words(&["pwsh", "-NoProfile", "-File", &script, "test", r"X:\dev\yaat.wt\a\x.txt"]);

    assert_eq!(decide(&heavy(&command), &with_rt_tree_routed(other, "rt", routing)), SILENT);
}

#[test]
fn a_relative_word_climbing_into_another_worktree_stays_silent() {
    // Rerun from that tree as written, the word climbs out of it too: no --cd routes the command.
    let other = r"X:\dev\yaat.wt\rt-780";
    let command = words(&["pwsh", "-NoProfile", "-File", r"..\rt-780\rt.ps1", "test"]);
    let facts = with_rt_tree(other, "rt");

    assert_eq!(decide(&heavy(&command), &facts), SILENT);
    assert_eq!(*facts.trees_asked.borrow(), [PathBuf::from(r"X:\dev\yaat.wt\rt-780\rt.ps1")]);
}

#[test]
fn a_command_another_worktree_s_local_file_keeps_here_stays_silent() {
    let other = r"X:\dev\yaat.wt\rt-780";
    let script = format!(r"{other}\rt.ps1");
    let command = words(&["pwsh", "-NoProfile", "-File", &script, "test"]);
    let facts = FakeFacts {
        local: Ok(patterns(&["pwsh -NoProfile -File rt.ps1 *"])),
        ..with_rt_tree(other, "rt")
    };

    assert_eq!(decide(&heavy(&command), &facts), SILENT);
    assert_eq!(facts.local_read.get(), 1, "the tree's .gate/local.toml, read as a run there reads it");
}

#[test]
fn a_command_naming_the_own_root_by_another_spelling_is_not_matched_there() {
    // A junction to the root: another spelling, the root's folder id.
    let junction = r"X:\links\yaat-a";
    let script = format!(r"{junction}\rt.ps1");
    let command = words(&["pwsh", "-NoProfile", "-File", &script, "test"]);
    let facts = FakeFacts {
        ids: vec![(junction.to_owned(), Ok(fake_id(ROOT)))],
        ..with_rt_tree(junction, "rt")
    };
    assert_eq!(decide(&heavy(&command), &facts), SILENT, "a junction to the root");
    assert_eq!(
        local_line(&decide(&heavy(&command), &with_rt_tree(junction, "rt"))),
        Some(format!("gate: not routed: the command works in {junction}; run it with --cd {junction}")),
        "the same folder with an id of its own is another tree"
    );

    // When an id cannot be read the spellings are compared, and another tree's is no own root's.
    let other = r"X:\dev\yaat.wt\rt-780";
    let command = words(&["pwsh", "-NoProfile", "-File", r"X:\dev\yaat.wt\rt-780\rt.ps1", "test"]);
    let line = Some(format!("gate: not routed: the command works in {other}; run it with --cd {other}"));
    let tree_unreadable = FakeFacts {
        ids: vec![(other.to_owned(), Err("access denied".to_owned()))],
        ..with_rt_tree(other, "rt")
    };
    let root_unreadable = FakeFacts {
        root_id: Err("access denied".to_owned()),
        ..with_rt_tree(other, "rt")
    };
    assert_eq!(local_line(&decide(&heavy(&command), &tree_unreadable)), line, "the tree's id");
    assert_eq!(local_line(&decide(&heavy(&command), &root_unreadable)), line, "the root's id");
}

#[test]
fn another_spelling_of_the_own_root_is_not_told_to_cd() {
    // A junction to the root: another spelling, the root's folder id.
    let command = words(&["dotnet", "test", r"X:\links\yaat-a\src\x.csproj"]);
    let junction = FakeFacts {
        ids: vec![(r"X:\links\yaat-a".to_owned(), Ok(fake_id(ROOT)))],
        ..with_trees(&[r"X:\links\yaat-a"])
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &junction)).as_deref(),
        Some(r"gate: not routed: X:\links\yaat-a\src\x.csproj is outside the worktree")
    );

    // A tree whose id cannot be read is compared by its spelling: another letter case and a trailing separator.
    let climb = words(&["dotnet", "test", r"S:\..\x\y.csproj"]);
    let spelled = r"x:\DEV\yaat.wt\A\";
    let facts = FakeFacts {
        devices: vec![('S', r"\??\x:\DEV\yaat.wt\A".to_owned())],
        ids: vec![(spelled.to_owned(), Err("access denied".to_owned()))],
        ..with_trees(&[spelled])
    };
    assert_eq!(
        local_line(&decide(&heavy(&climb), &facts)).as_deref(),
        Some(r"gate: not routed: S:\..\x\y.csproj is outside the worktree")
    );
    assert_eq!(*facts.trees_asked.borrow(), [PathBuf::from(r"x:\DEV\yaat.wt\A\x\y.csproj")]);
    let elsewhere = FakeFacts {
        devices: vec![('S', r"\??\x:\DEV\yaat.wt\B".to_owned())],
        ids: vec![(r"x:\DEV\yaat.wt\B".to_owned(), Err("access denied".to_owned()))],
        ..with_trees(&[r"x:\DEV\yaat.wt\B"])
    };
    assert_eq!(
        local_line(&decide(&heavy(&climb), &elsewhere)).as_deref(),
        Some(r"gate: not routed: the command works in x:\DEV\yaat.wt\B; run it with --cd x:\DEV\yaat.wt\B"),
        "a spelling of no own root"
    );
}

#[test]
fn a_folder_holding_nothing_the_snapshot_sends_says_so() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        sends: Ok(FolderSends::Nothing),
        ..FakeFacts::at("src/empty/")
    };
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: src/empty holds nothing the snapshot sends")
    );
    assert_eq!(facts.asked(), ["config", "place", "folder_sends src/empty/"]);
}

#[test]
fn the_root_is_never_asked_whether_it_holds_files() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        sends: Ok(FolderSends::Nothing),
        ..FakeFacts::at_root()
    };
    assert!(matches!(decide(&heavy(&command), &facts), Route::Routed(_)));
    assert!(!facts.asked().iter().any(|question| question.starts_with("folder_sends")));
}

#[test]
fn a_subfolder_routes_with_its_name() {
    let command = words(&["dotnet", "test"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at("src/c/")));
    assert_eq!(run.subfolder, "src/c");
}

#[test]
fn a_fact_that_fails_says_not_routed_on_one_line() {
    let command = words(&["dotnet", "test"]);
    let place_fails = FakeFacts {
        place: Err("git could not be started:\r\n  access\n\n  denied".to_owned()),
        ..FakeFacts::at_root()
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &place_fails)).as_deref(),
        Some("gate: not routed: git could not be started: access denied")
    );
    let listing_fails = FakeFacts {
        sends: Err("git ls-files of sub/ failed (status 128)".to_owned()),
        ..FakeFacts::at("sub/")
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &listing_fails)).as_deref(),
        Some("gate: not routed: git ls-files of sub/ failed (status 128)")
    );
}

#[test]
fn a_gitignored_folder_says_the_snapshot_does_not_send_it() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        sends: Ok(FolderSends::Ignored),
        ..FakeFacts::at("src/ignored/")
    };
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        route,
        Route::Local {
            reason: Some(LocalReason::NothingSent {
                subfolder: "src/ignored".to_owned(),
                ignored: true,
            }),
        }
    );
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: src/ignored is gitignored, so the snapshot does not send it")
    );
}

#[test]
fn no_build_is_dropped_from_a_dotnet_command_for_the_builder_and_the_fallback() {
    let command = words(&["DotNet.EXE", "test", "--no-build", "--no-build=x", "--NO-BUILD", "--x"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at_root()));
    assert_eq!(run.pattern, "* --x");
    assert_eq!(
        run.words,
        ["DotNet.EXE", "test", "--no-build=x", "--NO-BUILD", "--x", stamp().as_str()],
        "there is no --, so the sha stands after the last word"
    );
    assert_eq!(run.fallback, ["DotNet.EXE", "test", "--no-build=x", "--NO-BUILD", "--x"]);
    assert!(run.dropped_no_build);
    assert_eq!(run.lines()[0], DROPPED_NO_BUILD_LINE);
    assert_eq!(
        DROPPED_NO_BUILD_LINE,
        "gate: dropped --no-build: the last build may have run on the other machine"
    );
}

/// The facts of a gate at the root whose routing file routes `yaat`'s dotnet commands and, when `send` holds it, lets it
/// send the PC's build (`sendBuild`).
fn send_facts(send: &str) -> FakeFacts {
    let text = format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["dotnet *"]}}, "sendBuild": {send}}}"#);
    FakeFacts::with_config(Config::parse(&text).expect("usable"))
}

#[test]
fn a_no_build_test_of_a_repo_send_build_does_not_list_has_no_send_plan() {
    let command = words(&["dotnet", "test", "App.csproj", "-c", "Release", "--no-build"]);
    for send in ["[]", r#"["other"]"#, r#""yaat""#, "[3]"] {
        let facts = send_facts(send);
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.send, None, "{send}");
        assert!(run.dropped_no_build, "{send}");
        assert!(run.lines().iter().any(|line| line == DROPPED_NO_BUILD_LINE), "today's line: {send}");
        assert!(
            !facts.asked().iter().any(|asked| asked == "moves_build_output"),
            "no build file read: {send}"
        );
    }
}

#[test]
fn a_no_build_test_of_one_project_carries_both_word_sets_and_a_send_plan() {
    let command = words(&["dotnet", "test", "App.csproj", "-c", "Release", "--no-build"]);
    let run = routed(decide(&heavy(&command), &send_facts(r#"["Yaat"]"#)));
    assert_eq!(
        run.words,
        ["dotnet", "test", "App.csproj", "-c", "Release", stamp().as_str()],
        "dropped and stamped"
    );
    let send = run.send.as_ref().expect("the run has a send plan");
    assert_eq!(send.words, command, "kept and never stamped");
    assert_eq!(send.bin, "bin/Release");
    assert!(run.dropped_no_build);
    assert!(
        !run.lines().iter().any(|line| line == DROPPED_NO_BUILD_LINE),
        "the client says the dropped line only when the send does not land: {:?}",
        run.lines()
    );
}

#[test]
fn no_build_stays_on_any_other_command() {
    let command = words(&["cargo", "test", "--no-build"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at_root()));
    assert_eq!(run.words, command);
    assert_eq!(run.fallback, command);
    assert!(!run.dropped_no_build);
    assert!(!run.outputs_withheld);
    assert_eq!(run.lines(), Vec::<&str>::new());
}

#[test]
fn a_dotnet_no_build_command_brings_no_bins_back() {
    let command = words(&["dotnet", "test", "--no-build"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at_root()));
    assert_eq!(
        run.words,
        ["dotnet", "test", stamp().as_str()],
        "the builder's words build, pinned to the HEAD"
    );
    assert_eq!(
        run.fallback,
        ["dotnet", "test"],
        "the fallback builds without --no-build and without the word"
    );
    assert_eq!(run.outputs, Vec::<String>::new());
    assert!(run.outputs_withheld);
    assert_eq!(run.lines(), [DROPPED_NO_BUILD_LINE, NO_OUTPUTS_LINE]);
    assert_eq!(NO_OUTPUTS_LINE, "gate: outputs: bins not brought back for a --no-build command");
}

/// The facts of [`send_facts`] whose built-here record says the last build of the project `one` ran here.
fn built_here_facts(send: &str) -> FakeFacts {
    FakeFacts {
        built_here: Some("one".to_owned()),
        ..send_facts(send)
    }
}

/// The route of `command` under `facts`, which must run here because its last build ran here, with the line it says.
fn assert_kept_here_by_the_record(command: &[String], facts: &FakeFacts) {
    let route = decide(&heavy(command), facts);
    assert_eq!(
        route,
        Route::Local {
            reason: Some(LocalReason::BuiltHere { project: "one".to_owned() })
        },
        "{command:?}: {:?}",
        local_line(&route)
    );
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: the last build of one ran here; --no-build kept")
    );
}

#[test]
fn an_unlisted_repo_s_no_build_test_whose_last_build_ran_here_sends_the_pc_s_build_and_keeps_the_word() {
    let command = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]);
    let facts = built_here_facts("[]");

    let run = routed(decide(&heavy(&command), &facts));

    let send = run.send.as_ref().expect("the run has a send plan");
    assert_eq!(send.words, command, "--no-build kept");
    assert_eq!(send.bin, "One/bin/Release");
    assert!(send.built_here, "planned from the built-here record");
    assert!(run.dropped_no_build, "the fallback words drop it");
    assert!(!run.lines().iter().any(|line| line == DROPPED_NO_BUILD_LINE), "{:?}", run.lines());
    assert_eq!(facts.built_here_asked.get(), 1);
}

/// A routed `command` at `at` of a repo `sendBuild` lists, whose listed rule sends nothing, reads the built-here record
/// once; with no entry it has no send plan and drops its `--no-build` with today's line.
fn assert_listed_reads_the_record_and_drops_without_an_entry(command: &[&str], at: &str) {
    let facts = FakeFacts {
        project_files: words(&["App.csproj"]),
        config: send_facts(r#"["yaat"]"#).config,
        ..FakeFacts::at(at)
    };

    let run = routed(decide(&heavy(&words(command)), &facts));

    assert_eq!(run.send, None, "{command:?}");
    assert!(run.dropped_no_build, "{command:?}");
    assert!(
        run.lines().iter().any(|line| line == DROPPED_NO_BUILD_LINE),
        "{command:?}: {:?}",
        run.lines()
    );
    assert_eq!(
        facts.built_here_asked.get(),
        1,
        "a listed repo whose rule sends nothing asks: {command:?}"
    );
}

#[test]
fn a_listed_repo_s_no_build_run_without_a_built_here_entry_reads_the_record_and_drops() {
    assert_listed_reads_the_record_and_drops_without_an_entry(&["dotnet", "run", "--project", "App.csproj", "-c", "Release", "--no-build"], "");
}

#[test]
fn a_listed_repo_s_no_build_test_setting_no_configuration_without_a_built_here_entry_reads_the_record_and_drops() {
    assert_listed_reads_the_record_and_drops_without_an_entry(&["dotnet", "test", "App.csproj", "--no-build"], "");
}

#[test]
fn a_listed_repo_s_no_build_run_of_its_folder_s_project_without_a_built_here_entry_reads_the_record_and_drops() {
    assert_listed_reads_the_record_and_drops_without_an_entry(&["dotnet", "run", "-c", "Release", "--no-build"], "src/App/");
}

/// A listed repo built here steers off a macOS pick, as an unlisted one does, to the Windows builder, whose listed
/// rule sends the PC's build.
#[test]
fn a_listed_repo_s_no_build_test_built_here_picked_by_a_macos_builder_goes_to_the_windows_builder_with_a_send() {
    let command = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]);
    let text = format!(r#"{{"host": "builder-1", "repos": {{"other": ["*"]}}, "builders": {MAC_THEN_WINDOWS_TEST}, "sendBuild": ["yaat"]}}"#);
    let facts = FakeFacts {
        built_here: Some("one".to_owned()),
        ..FakeFacts::with_config(Config::parse(&text).expect("usable"))
    };

    let run = routed(decide(&heavy(&command), &facts));

    assert_eq!(run.builder.alias, "win-2", "the Mac's pick is steered off");
    assert!(run.send.is_some(), "the Windows builder plans the send: {:?}", run.lines());
    assert_eq!(facts.built_here_asked.get(), 1);
}

#[test]
fn a_pinned_macos_no_build_test_whose_last_build_ran_here_routes_to_the_mac_and_drops_the_word() {
    let command = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]);
    let facts = FakeFacts {
        built_here: Some("one".to_owned()),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST))
    };
    let inputs = Inputs {
        pin: Some("mac-1"),
        ..heavy(&command)
    };

    let run = routed(decide(&inputs, &facts));

    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.send, None);
    assert!(!run.words.iter().any(|word| word == "--no-build"), "{:?}", run.words);
    assert_eq!(facts.built_here_asked.get(), 0, "a pin never asks the record");
}

#[test]
fn a_no_build_test_whose_last_build_ran_here_still_sends_the_pc_s_build_where_send_build_lists_the_repo() {
    let command = words(&["dotnet", "test", "App.csproj", "-c", "Release", "--no-build"]);
    let facts = built_here_facts(r#"["yaat"]"#);

    let run = routed(decide(&heavy(&command), &facts));

    let send = run.send.as_ref().expect("the listed repo sends");
    assert!(!send.built_here, "planned from sendBuild");
    assert_eq!(facts.built_here_asked.get(), 0, "a listed repo never asks");
}

#[test]
fn a_pinned_no_build_test_whose_last_build_ran_here_routes_and_drops_the_word() {
    let command = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]);
    let facts = built_here_facts("[]");
    let inputs = Inputs {
        pin: Some("builder-1"),
        ..heavy(&command)
    };

    let run = routed(decide(&inputs, &facts));

    assert_eq!(run.send, None);
    assert!(run.dropped_no_build);
    assert!(!run.words.iter().any(|word| word == "--no-build"), "{:?}", run.words);
    assert_eq!(facts.built_here_asked.get(), 0, "a pin never asks the record");
}

#[test]
fn a_build_whose_last_build_ran_here_routes_as_it_did() {
    for command in [&["dotnet", "build", "One/One.csproj"][..], &["dotnet", "test", "One/One.csproj"]] {
        let facts = built_here_facts("[]");

        let run = routed(decide(&heavy(&words(command)), &facts));

        assert_eq!(run.send, None, "{command:?}");
        assert_eq!(facts.built_here_asked.get(), 0, "{command:?}");
    }
}

#[test]
fn a_no_build_run_of_a_project_whose_last_build_ran_here_sends_and_keeps_the_program_s_words() {
    let command = words(&["dotnet", "run", "--project", "p/P.csproj", "-c", "Release", "--no-build", "--", "x"]);
    let facts = built_here_facts("[]");

    let run = routed(decide(&heavy(&command), &facts));

    let send = run.send.as_ref().expect("the run has a send plan");
    assert_eq!(send.words, command, "--no-build and the words after -- kept");
    assert_eq!(send.bin, "p/bin/Release");
    assert!(!run.words.iter().any(|word| word == "--no-build"), "{:?}", run.words);
}

#[test]
fn a_no_build_run_naming_no_project_sends_the_one_project_of_its_folder_else_runs_here() {
    let command = words(&["dotnet", "run", "--no-build"]);
    let at_app = |files: &[&str]| FakeFacts {
        built_here: Some("one".to_owned()),
        project_files: words(files),
        config: send_facts("[]").config,
        ..FakeFacts::at("src/App/")
    };

    let run = routed(decide(&heavy(&command), &at_app(&["App.csproj"])));
    let send = run.send.as_ref().expect("the folder's one project is sent");
    assert_eq!(send.bin, "src/App/bin/Debug", "no -c builds Debug");
    assert_eq!(send.words, command);

    for files in [&[][..], &["App.csproj", "Other.fsproj"]] {
        assert_kept_here_by_the_record(&command, &at_app(files));
    }
    assert_kept_here_by_the_record(&words(&["dotnet", "run", "app.cs", "--no-build"]), &at_app(&["App.csproj"]));
}

#[test]
fn a_no_build_test_setting_no_configuration_sends_debug_unless_a_build_file_names_one() {
    let command = words(&["dotnet", "test", "One/One.csproj", "--no-build"]);
    let run = routed(decide(&heavy(&command), &built_here_facts("[]")));
    assert_eq!(run.send.as_ref().map(|send| send.bin.as_str()), Some("One/bin/Debug"));

    let named = FakeFacts {
        sets_configuration: true,
        ..built_here_facts("[]")
    };
    assert_kept_here_by_the_record(&command, &named);

    let set = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]);
    let named = FakeFacts {
        sets_configuration: true,
        ..built_here_facts("[]")
    };
    let run = routed(decide(&heavy(&set), &named));
    assert_eq!(
        run.send.as_ref().map(|send| send.bin.as_str()),
        Some("One/bin/Release"),
        "a configuration the words set is not looked for"
    );
}

#[test]
fn a_macos_pick_of_a_no_build_test_whose_last_build_ran_here_goes_on_to_a_windows_builder_with_the_send() {
    let command = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]);
    let facts = FakeFacts {
        built_here: Some("one".to_owned()),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST))
    };

    let run = routed(decide(&heavy(&command), &facts));

    assert_eq!(run.builder.alias, "win-2");
    let send = run.send.as_ref().expect("the Windows builder gets the send");
    assert_eq!(send.bin, "One/bin/Release");
    assert!(send.built_here);
    assert_eq!(facts.built_here_asked.get(), 1, "the record is read once");

    let unbuilt = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST));
    let run = routed(decide(&heavy(&command), &unbuilt));
    assert_eq!(run.builder.alias, "mac-1", "a run not built here stays on the Mac");
    assert_eq!(run.send, None);
}

#[test]
fn a_no_build_test_whose_last_build_ran_here_and_only_a_macos_builder_runs_stays_here() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}}]"#;
    let facts = FakeFacts {
        built_here: Some("one".to_owned()),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, mac))
    };
    assert_kept_here_by_the_record(&words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]), &facts);
}

#[test]
fn a_no_build_test_whose_last_build_ran_here_and_whose_words_cannot_be_sent_stays_here() {
    for command in [
        &["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build", "-o", "out"][..],
        &["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build", "-p:Platform=x64"],
        &["dotnet", "test", "One/One.csproj", "-c", "a/b", "--no-build"],
    ] {
        assert_kept_here_by_the_record(&words(command), &built_here_facts("[]"));
    }
}

/// The target and the words a worktree's [`target`] and [`builder_words`] give for `command`, each checked against the
/// [`RemoteRun`] the same worktree's decision builds.
fn assert_builder_words_match(command: &[String], facts: &FakeFacts) -> (Target, Vec<String>) {
    let run = routed(decide(&heavy(command), facts));
    let place = facts.place().expect("the place reads").expect("there is a worktree");
    let builder_target = target(&crate::support::config(), place, facts).expect("the worktree routes");
    let built = builder_words(&builder_target, command, facts);
    assert_eq!(built.words, run.words, "{command:?}");
    assert_eq!(built.outside, None, "{command:?}");
    assert_eq!(builder_target.builder, run.builder, "{command:?}");
    assert_eq!(builder_target.key, run.key, "{command:?}");
    assert_eq!(builder_target.repo, run.repo, "{command:?}");
    assert_eq!(builder_target.leaf, run.leaf, "{command:?}");
    assert_eq!(builder_target.root_id, run.root_id, "{command:?}");
    assert_eq!(builder_target.place.root, run.root, "{command:?}");
    assert_eq!(builder_target.siblings, run.siblings, "{command:?}");
    assert_eq!(builder_target.inputs, run.inputs, "{command:?}");
    (builder_target, built.words)
}

/// The file `file` under the sibling root `name`, as the fixtures spell that root ([`sibling_root`]).
fn sibling_path(name: &str, file: &str) -> String {
    format!("{}/{}", sibling_root(name), file)
}

#[test]
fn builder_words_match_the_routed_run_for_the_same_worktree() {
    let command = words(&["dotnet", "test", "--no-build"]);
    let (_, built) = assert_builder_words_match(&command, &FakeFacts::at_root());
    assert!(built.contains(&stamp()), "the worktree's sha is pinned: {built:?}");
    assert!(!built.iter().any(|word| word == "--no-build"), "the drop is the routed run's: {built:?}");

    let command = words(&["tool", "--x"]);
    let facts = FakeFacts {
        files: words(&["tool"]),
        ..FakeFacts::at_root()
    };
    let (_, built) = assert_builder_words_match(&command, &facts);
    assert_eq!(
        built.first().map(String::as_str),
        Some("./tool"),
        "the gate's own file is marked: {built:?}"
    );

    let command = words(&["dotnet", "build", &sibling_path("b", "One.csproj"), &sibling_path("c", "Two.csproj")]);
    let facts = FakeFacts::with_siblings("sub/", &["b", "c"], &["b", "c"]);
    let (builder_target, built) = assert_builder_words_match(&command, &facts);
    assert_eq!(
        builder_target.siblings,
        [carried("b"), carried("c")],
        "both siblings are carried, in declared order"
    );
    assert!(built.contains(&stamp()), "the worktree's sha is pinned: {built:?}");
    assert_eq!(
        &built[2..4],
        ["../../b/One.csproj", "../../c/Two.csproj"],
        "each sibling's path is sent with its declared name, in the routed run's order: {built:?}"
    );
}

/// Asserts whether `given` is a dotnet command, and the words it leaves once each `--no-build` of the dotnet command's
/// own is dropped.
fn assert_dotnet(given: &[&str], dotnet: bool, dropped: &[&str]) {
    let given = words(given);
    assert_eq!(is_dotnet(&given), dotnet, "{given:?}");
    assert_eq!(without_no_build(given.clone()), dropped, "{given:?}");
}

#[test]
fn a_dot_sourced_pwsh_script_handed_dotnet_after_its_separator_is_a_dotnet_command() {
    assert_dotnet(
        &["pwsh", ".", "tools/hidden-desktop.ps1", "--", "dotnet", "test", "--no-build", "."],
        true,
        &["pwsh", ".", "tools/hidden-desktop.ps1", "--", "dotnet", "test", "."],
    );
}

#[test]
fn a_pwsh_file_script_handed_dotnet_build_is_a_dotnet_command() {
    let given = ["pwsh", "-NoProfile", "-File", "tools/x.ps1", "--", "dotnet", "build"];
    assert_dotnet(&given, true, &given);
}

#[test]
fn the_pwsh_and_dotnet_words_are_file_stems_compared_ignoring_case() {
    assert_dotnet(
        &["pwsh.exe", "-File", "x.ps1", "--", "DOTNET.exe", "test", "--no-build"],
        true,
        &["pwsh.exe", "-File", "x.ps1", "--", "DOTNET.exe", "test"],
    );
}

#[test]
fn powershell_wraps_a_dotnet_command_as_pwsh_does() {
    assert_dotnet(
        &["powershell.exe", "-File", "x.ps1", "--", "dotnet", "test", "--no-build"],
        true,
        &["powershell.exe", "-File", "x.ps1", "--", "dotnet", "test"],
    );
}

#[test]
fn dotnet_itself_is_a_dotnet_command() {
    assert_dotnet(&["dotnet", "test", "--no-build"], true, &["dotnet", "test"]);
}

#[test]
fn a_pwsh_script_handed_dotnet_without_a_separator_is_no_dotnet_command() {
    let given = ["pwsh", "-File", "x.ps1", "dotnet", "test", "--no-build"];
    assert_dotnet(&given, false, &given);
}

#[test]
fn a_pwsh_script_whose_separator_is_not_followed_by_dotnet_is_no_dotnet_command() {
    let given = ["pwsh", "-File", "x.ps1", "--", "echo", "dotnet"];
    assert_dotnet(&given, false, &given);
}

#[test]
fn a_script_run_by_anything_but_pwsh_is_no_dotnet_command() {
    let given = ["cmd", "/c", "x.cmd", "--", "dotnet", "test", "--no-build"];
    assert_dotnet(&given, false, &given);
}

#[test]
fn a_no_build_after_the_wrapped_dotnet_commands_own_separator_is_kept() {
    let given = ["pwsh", "-File", "x.ps1", "--", "dotnet", "test", "--", "--no-build"];
    assert_dotnet(&given, true, &given);
}

#[test]
fn only_the_words_after_the_wrapping_separator_lose_their_no_build() {
    assert_dotnet(
        &["pwsh", "-File", "x.ps1", "--no-build", "--", "dotnet", "test", "--no-build"],
        true,
        &["pwsh", "-File", "x.ps1", "--no-build", "--", "dotnet", "test"],
    );
}

#[test]
fn a_no_build_after_dotnets_own_separator_is_left_for_the_program_it_runs() {
    let given = ["dotnet", "test", "--", "--no-build"];
    assert_dotnet(&given, true, &given);
}

#[test]
fn only_the_sdk_verbs_that_take_no_build_lose_it() {
    let kept: [&[&str]; 4] = [
        &["dotnet", "app.dll", "--no-build"],
        &["dotnet", "exec", "x.dll", "--no-build"],
        &["dotnet", "tool", "run", "t", "--no-build"],
        &["pwsh", "-File", "x.ps1", "--", "dotnet", "exec", "x.dll", "--no-build"],
    ];
    for given in kept {
        assert_dotnet(given, true, given);
    }
    for verb in ["test", "run", "Test", "RUN"] {
        assert_dotnet(&["dotnet", verb, "--no-build"], true, &["dotnet", verb]);
    }
    for verb in ["build", "publish", "pack", "msbuild", "Pack"] {
        let given = ["dotnet", verb, "--no-build"];
        assert_dotnet(&given, true, &given);
    }
}

#[test]
fn a_dotnet_command_with_a_response_file_is_opaque() {
    for given in [
        &["dotnet", "test", "@x.rsp", "--no-build"][..],
        &["pwsh", "-File", "x.ps1", "--", "dotnet", "test", "--no-build", "@args.rsp"],
    ] {
        assert_eq!(without_no_build(words(given)), given, "no drop: {given:?}");
    }
    assert!(!dotnet_builds(&words(&["dotnet", "build", "@x.rsp"])), "no record and no clear");
    assert_eq!(dotnet_target(&words(&["dotnet", "build", "All.sln", "@x.rsp"])), None);
    assert_eq!(sdk_build_target(&words(&["dotnet", "build", "@x.rsp"])), None);
    assert!(
        dotnet_builds(&words(&["dotnet", "test", "--", "@x.rsp"])),
        "a word for the program it runs is not dotnet's"
    );
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "@x.rsp", "--no-build"])), &FakeFacts::at_root()));
    assert_eq!(run.words, ["dotnet", "test", "@x.rsp", "--no-build"], "no drop and no stamp");
    assert!(!run.dropped_no_build);
}

#[test]
fn a_routed_dotnet_command_drops_its_no_restore_so_the_builder_restores() {
    for verb in ["build", "test", "run", "publish", "pack", "format", "Format"] {
        assert_eq!(
            without_no_restore(words(&["dotnet", verb, "All.sln", "--no-restore"])),
            ["dotnet", verb, "All.sln"],
            "{verb}"
        );
    }
    let kept: [&[&str]; 6] = [
        &["dotnet", "tool", "run", "t", "--no-restore"],
        &["dotnet", "app.dll", "--no-restore"],
        &["dotnet", "msbuild", "--no-restore"],
        &["dotnet", "test", "@x.rsp", "--no-restore"],
        &["dotnet", "run", "--", "--no-restore"],
        &["pwsh", "-File", "x.ps1", "--no-restore", "--", "dotnet", "format"],
    ];
    for given in kept {
        assert_eq!(without_no_restore(words(given)), given, "kept: {given:?}");
    }
    assert_eq!(
        without_no_restore(words(&["pwsh", "-File", "x.ps1", "--", "dotnet", "format", "analyzers", "--no-restore"])),
        ["pwsh", "-File", "x.ps1", "--", "dotnet", "format", "analyzers"],
        "a wrapped dotnet command's own word goes"
    );
}

#[test]
fn a_routed_run_drops_no_restore_beside_no_build_and_says_only_the_no_build_line() {
    let run = routed(decide(
        &heavy(&words(&["dotnet", "test", "--no-build", "--no-restore"])),
        &FakeFacts::at_root(),
    ));
    assert!(
        !run.words.iter().any(|word| word == "--no-restore" || word == "--no-build"),
        "{:?}",
        run.words
    );
    assert!(run.dropped_no_build);
    let run = routed(decide(
        &heavy(&words(&["dotnet", "test", "-c", "Release", "--no-restore"])),
        &FakeFacts::at_root(),
    ));
    assert!(!run.words.iter().any(|word| word == "--no-restore"), "{:?}", run.words);
    assert!(!run.dropped_no_build, "--no-restore alone is no --no-build drop");
    assert!(!run.lines().iter().any(|line| line.contains("--no-restore")), "{:?}", run.lines());
    assert_eq!(
        run.fallback,
        ["dotnet", "test", "-c", "Release", "--no-restore"],
        "the PC's words keep it"
    );
}

/// The routed run of `given` from the worktree root.
fn routed_at_root(given: &[&str]) -> RemoteRun {
    routed(decide(&heavy(&words(given)), &FakeFacts::at_root()))
}

/// Whether `run`'s builder words keep `--no-restore`.
fn keeps_no_restore(run: &RemoteRun) -> bool {
    run.words.iter().any(|word| word == "--no-restore")
}

#[test]
fn a_routed_build_that_sets_its_framework_keeps_no_restore_and_pre_restores_first() {
    let run = routed_at_root(&["dotnet", "build", "p.csproj", "-c", "Debug", "-p:TargetFramework=net8.0", "--no-restore"]);
    assert!(keeps_no_restore(&run), "{:?}", run.words);
    assert_eq!(
        run.pre_restore,
        Some(words(&["restore", "p.csproj", "-p:Configuration=Debug", "-p:TargetFramework=net8.0"])),
        "the restore's words in the command's order"
    );
}

#[test]
fn a_pre_restore_reads_every_property_spelling_and_carries_it_as_written() {
    let spellings: [&[&str]; 6] = [
        &["/p:TargetFramework=net8.0"],
        &["-property:TargetFramework=net8.0"],
        &["--property:TargetFramework=net8.0"],
        &["-p", "TargetFramework=net8.0"],
        &["-p:A=1;TargetFramework=net8.0"],
        &["-P:targetframework=net8.0"],
    ];
    for spelled in spellings {
        let given = [&["dotnet", "build", "p.csproj"][..], spelled, &["--no-restore"]].concat();
        let expected = words(&[&["restore", "p.csproj"][..], spelled].concat());
        assert_eq!(pre_restore_words(&words(&given)), Some(expected.clone()), "{spelled:?}");
        let run = routed_at_root(&given);
        assert!(keeps_no_restore(&run), "{spelled:?}: {:?}", run.words);
        assert_eq!(run.pre_restore, Some(expected), "{spelled:?}");
    }
}

#[test]
fn a_pre_restore_carries_runtime_source_and_current_runtime_but_not_framework_verbosity_or_program_words() {
    let given = [
        "dotnet",
        "run",
        "--project",
        "p.csproj",
        "-p:TargetFramework=net8.0",
        "-r",
        "linux-x64",
        "--source",
        "s",
        "--use-current-runtime",
        "-f",
        "net8.0",
        "-v",
        "q",
        "--configuration:Release",
        "--no-restore",
        "--",
        "-p:X=1",
        "--source",
        "t",
    ];
    assert_eq!(
        pre_restore_words(&words(&given)),
        Some(words(&[
            "restore",
            "p.csproj",
            "-p:TargetFramework=net8.0",
            "-r",
            "linux-x64",
            "--source",
            "s",
            "--use-current-runtime",
            "-p:Configuration=Release",
        ]))
    );
}

#[test]
fn a_pre_restore_carries_each_spelling_of_configuration_runtime_and_source_but_not_s() {
    let cases: [(&[&str], &[&str]); 8] = [
        (&["-c=Release"], &["-p:Configuration=Release"]),
        (&["-c:Release"], &["-p:Configuration=Release"]),
        (&["--configuration", "Release"], &["-p:Configuration=Release"]),
        (&["-r:linux-x64"], &["-r:linux-x64"]),
        (&["--runtime=linux-x64"], &["--runtime=linux-x64"]),
        (&["--source=s"], &["--source=s"]),
        (&["--ucr"], &["--ucr"]),
        (&["-s", "s"], &[]),
    ];
    for (spelled, carried) in cases {
        let given = [
            &["dotnet", "build", "p.csproj", "-p:TargetFramework=net8.0"][..],
            spelled,
            &["--no-restore"],
        ]
        .concat();
        let expected = words(&[&["restore", "p.csproj", "-p:TargetFramework=net8.0"][..], carried].concat());
        assert_eq!(pre_restore_words(&words(&given)), Some(expected), "{spelled:?}");
    }
}

#[test]
fn a_pre_restore_carries_no_bare_word_such_as_an_option_s_value() {
    let given = [
        "dotnet",
        "build",
        "p.csproj",
        "-p:TargetFramework=net8.0",
        "-o",
        r"P:\out",
        "--no-restore",
    ];
    assert_eq!(
        pre_restore_words(&words(&given)),
        Some(words(&["restore", "p.csproj", "-p:TargetFramework=net8.0"]))
    );
}

#[test]
fn a_pre_restore_with_an_empty_carried_word_is_none_and_keeps_the_no_restore_drop() {
    let given = ["dotnet", "build", "p.csproj", "-p:TargetFramework=net8.0", "-r", "", "--no-restore"];
    assert_eq!(pre_restore_words(&words(&given)), None);
    let run = routed_at_root(&given);
    assert_eq!(run.pre_restore, None);
    assert!(!keeps_no_restore(&run), "{:?}", run.words);
}

#[test]
fn a_run_naming_its_project_folder_pre_restores_that_folder_and_keeps_no_restore() {
    let run = routed_at_root(&["dotnet", "run", "--project", "src/App", "-p:TargetFramework=net8.0", "--no-restore"]);
    assert!(keeps_no_restore(&run), "{:?}", run.words);
    assert_eq!(run.pre_restore, Some(words(&["restore", "src/App", "-p:TargetFramework=net8.0"])));
}

#[test]
fn a_pre_restore_never_restores_with_the_stamped_revision_or_path_map() {
    let given = words(&["dotnet", "build", "p.csproj", "-p:TargetFramework=net8.0", "--no-restore"]);
    let run = routed(decide(&heavy(&given), &mapped(FakeFacts::at_root())));
    assert!(run.words.iter().any(|word| word.contains("SourceRevisionId")), "stamped: {:?}", run.words);
    assert!(run.words.contains(&path_map()), "stamped: {:?}", run.words);
    let pre_restore = run.pre_restore.expect("a pre-restore");
    assert!(
        !pre_restore
            .iter()
            .any(|word| word.contains("SourceRevisionId") || word.contains("PathMap")),
        "{pre_restore:?}"
    );
}

#[test]
fn a_routed_command_with_no_pre_restore_keeps_today_s_no_restore_drop() {
    let dropped: [&[&str]; 9] = [
        &["dotnet", "build", "p.csproj", "--no-restore"],
        &["dotnet", "build", "p.csproj", "-f", "net8.0", "--no-restore"],
        &["dotnet", "build", "p.csproj", "-p:TargetFrameworks=net8.0", "--no-restore"],
        &["dotnet", "build", "src", "-p:TargetFramework=net8.0", "--no-restore"],
        &["dotnet", "build", "-p:TargetFramework=net8.0", "--no-restore"],
        &[
            "pwsh",
            "-File",
            "x.ps1",
            "--",
            "dotnet",
            "build",
            "p.csproj",
            "-p:TargetFramework=net8.0",
            "--no-restore",
        ],
        &["dotnet", "build", "p.csproj", "@x.rsp", "-p:TargetFramework=net8.0", "--no-restore"],
        &["dotnet", "msbuild", "p.csproj", "-p:TargetFramework=net8.0", "--no-restore"],
        &["dotnet", "build", "p.csproj", "-p:TargetFramework=net8.0"],
    ];
    for given in dropped {
        assert_eq!(pre_restore_words(&words(given)), None, "{given:?}");
        // A command the fixture's patterns do not route has no builder words to look at.
        let Route::Routed(run) = decide(&heavy(&words(given)), &FakeFacts::at_root()) else {
            assert!(!given[0].starts_with("dotnet"), "{given:?} routes");
            continue;
        };
        assert_eq!(run.pre_restore, None, "{given:?}");
        let today = without_no_restore(words(given)).iter().any(|word| word == "--no-restore");
        assert_eq!(keeps_no_restore(&run), today, "{given:?}: {:?}", run.words);
    }
}

#[test]
fn a_routed_test_with_a_framework_drops_no_build_with_its_line_and_keeps_no_restore_with_a_pre_restore() {
    let run = routed_at_root(&["dotnet", "test", "p.csproj", "--no-build", "--no-restore", "-p:TargetFramework=net8.0"]);
    assert!(run.dropped_no_build);
    assert_eq!(run.lines()[0], DROPPED_NO_BUILD_LINE);
    assert!(!run.words.iter().any(|word| word == "--no-build"), "{:?}", run.words);
    assert!(keeps_no_restore(&run), "{:?}", run.words);
    assert_eq!(run.pre_restore, Some(words(&["restore", "p.csproj", "-p:TargetFramework=net8.0"])));
}

#[test]
fn a_dotnet_build_reads_its_configuration_framework_and_runtime_in_every_spelling() {
    let settings = |given: &[&str]| build_settings(&words(given));
    let set = |configuration: Option<&str>, framework: Option<&str>, runtime: Option<&str>| BuildSettings {
        configuration: configuration.map(str::to_owned),
        framework: framework.map(str::to_owned),
        runtime: runtime.map(str::to_owned),
    };
    assert_eq!(settings(&["dotnet", "build"]), BuildSettings::default());
    for given in [
        &["dotnet", "build", "-c", "Release", "-f", "net10.0", "-r", "win-x64"][..],
        &["dotnet", "build", "-c:Release", "-f:net10.0", "-r:win-x64"],
        &["dotnet", "build", "-c=Release", "-f=net10.0", "-r=win-x64"],
        &[
            "dotnet",
            "build",
            "--configuration",
            "Release",
            "--framework",
            "net10.0",
            "--runtime",
            "win-x64",
        ],
        &["dotnet", "build", "--configuration=Release", "--framework=net10.0", "--runtime=win-x64"],
        &["dotnet", "build", "--configuration:Release", "--framework:net10.0", "--runtime:win-x64"],
    ] {
        assert_eq!(settings(given), set(Some("Release"), Some("net10.0"), Some("win-x64")), "{given:?}");
    }
    assert_eq!(
        settings(&["dotnet", "test", "-c", "Debug", "-c", "Release"]),
        set(Some("Release"), None, None),
        "the last wins"
    );
    assert_eq!(
        settings(&["dotnet", "test", "--", "-c", "Release"]),
        BuildSettings::default(),
        "the program's words"
    );
    assert_eq!(
        settings(&["pwsh", "-File", "x.ps1", "-c", "X", "--", "dotnet", "build", "-r", "linux-x64"]),
        set(None, None, Some("linux-x64"))
    );
    assert!(
        set(Some("Release"), None, None).same_as(&set(Some("release"), None, None)),
        "letter case aside"
    );
    assert!(
        !set(Some("Release"), None, None).same_as(&BuildSettings::default()),
        "absent is not present"
    );
    assert!(BuildSettings::default().same_as(&BuildSettings::default()), "absent equals absent");
    assert!(!set(None, Some("net9.0"), None).same_as(&set(None, Some("net10.0"), None)));
}

#[test]
fn the_cross_build_s_own_value_options_leave_the_shared_target_reading_alone() {
    for (given, named) in [
        (&["dotnet", "run", "-p", "App"][..], "App"),
        (&["dotnet", "test", "--blame-hang-timeout", "10m"], "10m"),
    ] {
        assert_eq!(sdk_build_target(&words(given)), Some(BuildTarget::Other), "{given:?}");
        assert_eq!(gate_router::positional_target(&words(given)).as_deref(), Some(named), "{given:?}");
    }
}

#[test]
fn a_dotnet_build_names_a_solution_nothing_or_something_else() {
    let target = |given: &[&str]| sdk_build_target(&words(given));
    assert_eq!(target(&["dotnet", "build"]), Some(BuildTarget::Unnamed));
    assert_eq!(
        target(&["dotnet", "test", "-c", "Release", "-v", "q", "--no-restore"]),
        Some(BuildTarget::Unnamed)
    );
    assert_eq!(target(&["dotnet", "build", "All.sln"]), Some(BuildTarget::Solution));
    assert_eq!(target(&["dotnet", "build", "-c", "Release", "All.SLNX"]), Some(BuildTarget::Solution));
    for given in [
        &["dotnet", "build", "One.csproj"][..],
        &["dotnet", "run", "--project", "One"],
        &["dotnet", "build", "src/App"],
        &["dotnet", "run", "app.cs"],
        &["dotnet", "build", "-unknown", "value"],
    ] {
        assert_eq!(target(given), Some(BuildTarget::Other), "{given:?}");
    }
    assert_eq!(target(&["dotnet", "msbuild", "-t:Restore"]), None, "msbuild");
    assert_eq!(target(&["dotnet", "test", "--no-build"]), None, "no build");
    assert_eq!(target(&["dotnet", "format"]), None, "a verb that does not build");
    assert_eq!(PROJECT_EXTENSIONS, [".csproj", ".fsproj", ".vbproj"]);
}

#[test]
fn a_dotnet_command_names_the_project_or_solution_it_builds() {
    let target = |given: &[&str]| dotnet_target(&words(given));
    let project = |name: &str| Some(DotnetTarget::Project(name.to_owned()));
    let solution = |name: &str| Some(DotnetTarget::Solution(name.to_owned()));
    assert_eq!(target(&["dotnet", "build", "One.csproj"]), project("One.csproj"));
    assert_eq!(
        target(&["dotnet", "test", "-c", "Release", r"src\Two.FSPROJ"]),
        project(r"src\Two.FSPROJ")
    );
    assert_eq!(target(&["dotnet", "build", "lib/Three.vbproj"]), project("lib/Three.vbproj"));
    assert_eq!(target(&["dotnet", "run", "--project", "One"]), project("One"));
    assert_eq!(target(&["dotnet", "run", "--project=One"]), project("One"));
    assert_eq!(target(&["dotnet", "run", "--project:One"]), project("One"));
    assert_eq!(target(&["dotnet", "run", "--project"]), project(""));
    assert_eq!(target(&["dotnet", "build", "All.sln"]), solution("All.sln"));
    assert_eq!(target(&["dotnet", "build", "All.slnx"]), solution("All.slnx"));
    assert_eq!(target(&["dotnet", "test", "All.SLNF"]), solution("All.SLNF"));
    assert_eq!(
        target(&["pwsh", "-File", "x.ps1", "One.csproj", "--", "dotnet", "build", "All.sln"]),
        solution("All.sln")
    );
    assert_eq!(target(&["dotnet", "build"]), None, "no project");
    assert_eq!(target(&["dotnet", "build", "src/App"]), None, "a folder names none");
    assert_eq!(
        target(&["dotnet", "build", "-p:Main=One.csproj", "/p:X=a.sln"]),
        None,
        "a switch names none"
    );
    assert_eq!(target(&["dotnet", "test", "--", "One.csproj"]), None, "a word for the program it runs");
    assert_eq!(target(&["dotnet", "build", ".csproj"]), None, "an extension alone");
    assert_eq!(target(&["cargo", "build", "One.csproj"]), None, "no dotnet command");
}

#[test]
fn a_usable_host_is_one_a_routing_file_may_hold() {
    assert!(is_usable_host("builder"));
    assert!(is_usable_host("me@builder-1.lan"));
    for host in ["", "b", "-x", "bad host", "a@b@c", "x;y"] {
        assert!(!is_usable_host(host), "{host:?}");
    }
}

#[test]
fn a_dotnet_build_is_a_dotnet_command_whose_verb_builds_without_no_build() {
    let builds = |given: &[&str]| dotnet_builds(&words(given));
    assert!(builds(&["dotnet", "build"]));
    assert!(builds(&[
        "pwsh",
        "-File",
        "x.ps1",
        "--no-build",
        "--",
        "dotnet",
        "Test",
        "--",
        "--no-build"
    ]));
    assert!(!builds(&["dotnet", "test", "--no-build"]), "--no-build");
    assert!(
        !builds(&["pwsh", "-File", "x.ps1", "--", "dotnet", "test", "--no-build"]),
        "a wrapped --no-build"
    );
    assert!(!builds(&["dotnet", "format"]), "a verb that does not build");
    assert!(!builds(&["pwsh", "-File", "x.ps1", "dotnet", "build"]), "no dotnet command");
}

#[test]
fn a_wrapped_dotnet_command_routes_as_a_dotnet_command() {
    let command = words(&["pwsh", "-File", "x.ps1", "--no-build", "--", "dotnet", "test", "--no-build", "--", "--x"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at_root()));
    assert_eq!(
        run.words,
        [
            "pwsh",
            "-File",
            "x.ps1",
            "--no-build",
            "--",
            "dotnet",
            "test",
            stamp().as_str(),
            "--",
            "--x"
        ],
        "the sha stands before the dotnet command's own --"
    );
    assert_eq!(
        run.fallback,
        ["pwsh", "-File", "x.ps1", "--no-build", "--", "dotnet", "test", "--", "--x"]
    );
    assert_eq!(run.outputs, Vec::<String>::new());
    assert_eq!(run.lines(), [DROPPED_NO_BUILD_LINE, NO_OUTPUTS_LINE]);
}

#[test]
fn a_repo_with_its_own_outputs_gets_them() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "outputs": {"Yaat": ["target/**"]}}"#).expect("usable");
    let command = words(&["cargo", "build"]);
    assert_eq!(routed(decide(&heavy(&command), &FakeFacts::with_config(config))).outputs, ["target/**"]);
}

#[test]
fn a_repo_s_failure_outputs_reach_the_run_beside_its_outputs_and_a_no_build_command_keeps_them() {
    let config = Config::parse(
        r#"{"host": "builder-1", "repos": {"yaat": ["*"], "other": ["*"]},
            "outputs": {"yaat": ["target/**"]}, "failureOutputs": {"Yaat": ["dumps/*.dmp"]}}"#,
    )
    .expect("usable");
    let facts = FakeFacts::with_config(config);
    let run = routed(decide(&heavy(&words(&["cargo", "build"])), &facts));
    assert_eq!(run.outputs, ["target/**"]);
    assert_eq!(run.failure_outputs, ["dumps/*.dmp"]);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "--no-build"])), &facts));
    assert!(run.outputs_withheld);
    assert_eq!(run.failure_outputs, ["dumps/*.dmp"], "the drop withholds outputs, not failure outputs");

    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "failureOutputs": {"other": ["x"]}}"#).expect("usable");
    let run = routed(decide(&heavy(&words(&["cargo", "build"])), &FakeFacts::with_config(config)));
    assert_eq!(run.failure_outputs, Vec::<String>::new());
}

#[test]
fn a_builder_entry_s_own_failure_outputs_reach_a_run_on_it_and_not_the_top_level_list() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet build*"]},
                   "failureOutputs": {"yaat": ["crash/*.dmp"]}}]"#;
    let config = Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "failureOutputs": {{"yaat": ["top/*.dmp"]}}, "builders": {mac}}}"#
    ))
    .expect("usable");
    let facts = FakeFacts::with_config(config);
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.failure_outputs, ["crash/*.dmp"]);
    let run = routed(decide(&heavy(&words(&["cargo", "build"])), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(run.failure_outputs, ["top/*.dmp"]);
}

#[test]
fn a_repo_s_inputs_reach_the_run_and_a_repo_without_an_entry_has_none() {
    let config =
        Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"], "other": ["*"]}, "inputs": {"Yaat": [".tmp/helper/**", "keys.json"]}}"#)
            .expect("usable");
    let command = words(&["cargo", "build"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.inputs, [".tmp/helper/**", "keys.json"]);

    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "inputs": {"other": ["keys.json"]}}"#).expect("usable");
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.inputs, Vec::<String>::new());
}

#[test]
fn a_dotnet_no_build_command_keeps_its_inputs_while_its_outputs_are_withheld() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "inputs": {"yaat": [".tmp/helper/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "test", "--no-build"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert!(run.outputs_withheld);
    assert_eq!(run.outputs, Vec::<String>::new());
    assert_eq!(run.inputs, [".tmp/helper/**"], "the drop withholds outputs, not inputs");
}

/// Checks that `run` carries no output or failure output glob because `noOutputs` lists its command.
fn assert_declared(run: &RemoteRun) {
    assert_eq!(run.declared, Declared::Nothing, "{run:?}");
    assert_eq!(run.outputs, Vec::<String>::new());
    assert_eq!(run.failure_outputs, Vec::<String>::new());
    assert!(!run.outputs_withheld, "nothing is left to withhold");
    assert_eq!(run.cross_build, None);
}

/// A gate at the root whose routing file sends every command of `yaat` to `builder-1`, lists `cargo clippy*` and
/// `dotnet test*` in `noOutputs` and holds the `tables` too.
fn no_outputs_facts(tables: &str) -> FakeFacts {
    let config =
        format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "noOutputs": {{"Yaat": ["cargo clippy*", "dotnet test*"]}}{tables}}}"#);
    FakeFacts::with_config(Config::parse(&config).expect("usable"))
}

#[test]
fn a_command_no_outputs_lists_brings_back_neither_outputs_nor_failure_outputs() {
    let clippy = words(&["cargo", "clippy", "--workspace"]);
    for tables in [
        "",
        r#", "outputs": {"yaat": ["out/**"]}"#,
        r#", "outputs": {"yaat": []}, "failureOutputs": {"yaat": ["dumps/*.dmp"]}"#,
        r#", "outputs": {"yaat": ["out/**"]}, "failureOutputs": {"yaat": ["dumps/*.dmp"]}"#,
    ] {
        let run = routed(decide(&heavy(&clippy), &no_outputs_facts(tables)));
        assert_declared(&run);
        assert_eq!(run.lines(), [DECLARED_NO_OUTPUTS_LINE], "{tables}");
        assert_eq!(run.for_lane(2).declared, Declared::Nothing, "a later work folder's run stays declared");
    }
    assert_eq!(
        DECLARED_NO_OUTPUTS_LINE,
        "gate: remote.json declares that this command brings nothing back (noOutputs)"
    );
}

#[test]
fn a_command_no_outputs_does_not_list_keeps_its_globs_and_says_nothing() {
    let facts = no_outputs_facts(r#", "outputs": {"yaat": ["out/**"]}, "failureOutputs": {"yaat": ["dumps/*.dmp"]}"#);
    let run = routed(decide(&heavy(&words(&["cargo", "build"])), &facts));

    assert_eq!(run.declared, Declared::No);
    assert_eq!(
        (run.outputs.as_slice(), run.failure_outputs.as_slice()),
        (&words(&["out/**"])[..], &words(&["dumps/*.dmp"])[..])
    );
    assert_eq!(run.lines(), Vec::<String>::new());
}

#[test]
fn a_listed_command_of_a_repo_with_no_globs_is_as_it_was() {
    let run = routed(decide(
        &heavy(&words(&["cargo", "clippy"])),
        &no_outputs_facts(r#", "outputs": {"yaat": []}"#),
    ));

    assert_eq!(run.declared, Declared::No, "it had nothing to bring back");
    assert_eq!(run.lines(), Vec::<String>::new());
}

#[test]
fn a_no_outputs_value_that_cannot_be_used_lists_no_command() {
    let config = r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "outputs": {"yaat": ["out/**"]}, "noOutputs": {"yaat": ["*", ""]}}"#;
    let facts = FakeFacts::with_config(Config::parse(config).expect("usable"));
    let run = routed(decide(&heavy(&words(&["cargo", "clippy"])), &facts));

    assert_eq!(run.declared, Declared::No);
    assert_eq!(run.outputs, ["out/**"]);
}

#[test]
fn a_listed_no_build_command_says_the_declared_line_in_place_of_the_withheld_one() {
    let facts = no_outputs_facts(r#", "outputs": {"yaat": ["**/bin/**"]}, "inputs": {"yaat": [".tmp/helper/**"]}"#);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "--no-build"])), &facts));

    assert_declared(&run);
    assert!(run.dropped_no_build);
    assert_eq!(run.inputs, [".tmp/helper/**"], "its inputs are sent");
    assert_eq!(run.lines(), [DROPPED_NO_BUILD_LINE, DECLARED_NO_OUTPUTS_LINE]);
}

#[test]
fn a_listed_command_with_siblings_carries_them_and_says_the_declared_line_first() {
    let config = r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "siblings": {"yaat": ["b"]}, "noOutputs": {"yaat": ["cargo clippy*"]}}"#;
    let facts = FakeFacts {
        config: Ok(Some(Config::parse(config).expect("usable"))),
        ..FakeFacts::with_siblings("", &["b"], &["b"])
    };
    let run = routed(decide(&heavy(&words(&["cargo", "clippy"])), &facts));

    assert_declared(&run);
    assert_eq!(run.siblings.len(), 1);
    assert_eq!(
        run.lines(),
        [
            DECLARED_NO_OUTPUTS_LINE.to_owned(),
            format!("gate: routed with siblings: b ({})", sibling_root("b"))
        ]
    );
}

/// The pattern names the project with `\`, as the words a `repos` pattern is matched on do, on the Mac too, whose own
/// words hold `/`.
#[test]
fn a_command_no_outputs_lists_is_declared_on_every_builder_and_plans_no_cross_build() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["**/bin/**"]},
                   "crossBuild": {"yaat": "win-x64"}}]"#;
    let config =
        format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "noOutputs": {{"yaat": ["dotnet build src\\App\\*"]}}, "builders": {mac}}}"#);
    let facts = cross_facts(Config::parse(&config).expect("usable"));
    let command = words(&["dotnet", "build", r"X:\dev\yaat.wt\a\src\App\App.csproj"]);

    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_declared(&run);
    assert_eq!(run.cross_build_blocked, None);
    assert_eq!(run.lines(), [DECLARED_NO_OUTPUTS_LINE]);

    let host = later_of(&run, 0, &command, &facts).expect("host can be tried");
    assert_eq!(host.builder.alias, "builder-1");
    assert_declared(&host);
    assert_eq!(host.lines(), [DECLARED_NO_OUTPUTS_LINE]);
}

/// A gate at the root whose routing file sends every command of `yaat` to `builder-1`, lists `cargo test*` and
/// `dotnet test*` in `onlyReports` and holds the `tables` too.
fn only_reports_facts(tables: &str) -> FakeFacts {
    let config =
        format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "onlyReports": {{"Yaat": ["cargo test*", "dotnet test*"]}}{tables}}}"#);
    FakeFacts::with_config(Config::parse(&config).expect("usable"))
}

#[test]
fn a_command_only_reports_lists_keeps_its_report_globs_and_its_failure_outputs() {
    let facts = only_reports_facts(
        r#", "outputs": {"yaat": ["**/bin/**", "tests/*/bin/*/*/TestResults/*.trx", "out/TestResults"]},
           "failureOutputs": {"yaat": [".tmp/dumps/**"]}"#,
    );
    let run = routed(decide(&heavy(&words(&["cargo", "test"])), &facts));

    assert_eq!(run.outputs, ["tests/*/bin/*/*/TestResults/*.trx"]);
    assert_eq!(run.failure_outputs, [".tmp/dumps/**"]);
    assert_eq!(run.declared, Declared::OnlyReports);
    assert!(run.outputs_withheld, "its other outputs stay on the builder");
    assert_eq!(run.lines(), [DECLARED_ONLY_REPORTS_LINE]);
    assert_eq!(
        DECLARED_ONLY_REPORTS_LINE,
        concat!(
            "gate: remote.json declares that this command brings back only its test reports and, on a failure, ",
            "its failure outputs (onlyReports)"
        )
    );
}

#[test]
fn no_outputs_wins_over_only_reports() {
    let tables = r#", "outputs": {"yaat": ["**/bin/**", "**/TestResults/**"]}, "failureOutputs": {"yaat": ["dumps/*.dmp"]}"#;
    let command = words(&["dotnet", "test", "tests/A.Tests"]);
    let both = format!(r#", "onlyReports": {{"yaat": ["dotnet test*"]}}{tables}"#);
    let run = routed(decide(&heavy(&command), &no_outputs_facts(&both)));

    assert_declared(&run);
    assert_eq!(run, routed(decide(&heavy(&command), &no_outputs_facts(tables))));
}

#[test]
fn a_command_only_reports_lists_with_no_output_globs_is_not_declared() {
    let tables = r#", "outputs": {"yaat": []}, "failureOutputs": {"yaat": ["dumps/*.dmp"]}"#;
    let run = routed(decide(&heavy(&words(&["cargo", "test"])), &only_reports_facts(tables)));

    assert_eq!(run.outputs, Vec::<String>::new());
    assert_eq!(run.failure_outputs, ["dumps/*.dmp"]);
    assert_eq!(run.declared, Declared::No);
    assert!(!run.outputs_withheld);
    assert_eq!(run.lines(), Vec::<String>::new());
}

/// It drops no glob, yet earlier runs' reports stay on the builder, as for any listed command.
#[test]
fn a_command_only_reports_lists_with_report_globs_alone_is_declared_and_keeps_them() {
    let tables = r#", "outputs": {"yaat": ["tests/TestResults/**"]}, "failureOutputs": {"yaat": ["dumps/*.dmp"]}"#;
    let run = routed(decide(&heavy(&words(&["cargo", "test"])), &only_reports_facts(tables)));

    assert_eq!(run.outputs, ["tests/TestResults/**"]);
    assert_eq!(run.failure_outputs, ["dumps/*.dmp"]);
    assert_eq!(run.declared, Declared::OnlyReports);
    assert!(run.outputs_withheld);
    assert_eq!(run.lines(), [DECLARED_ONLY_REPORTS_LINE]);
}

#[test]
fn a_listed_no_build_test_says_the_declaration_in_place_of_the_bins_line() {
    let facts = only_reports_facts(r#", "outputs": {"yaat": ["**/bin/**", "**/TestResults/**"]}"#);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "--no-build"])), &facts));

    assert_eq!(run.lines(), [DROPPED_NO_BUILD_LINE, DECLARED_ONLY_REPORTS_LINE]);
}

#[test]
fn an_unusable_only_reports_value_lists_no_command() {
    let config = r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "outputs": {"yaat": ["out/**"]}, "onlyReports": {"yaat": ["*", ""]}}"#;
    let facts = FakeFacts::with_config(Config::parse(config).expect("usable"));
    let run = routed(decide(&heavy(&words(&["cargo", "test"])), &facts));

    assert_eq!(run.declared, Declared::No);
    assert_eq!(run.outputs, ["out/**"]);
}

#[test]
fn a_listed_test_on_an_opted_in_mac_plans_no_cross_build() {
    let config = r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "onlyReports": {"yaat": ["dotnet test*"]},
                     "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]},
                                   "outputs": {"yaat": ["**/bin/**", "**/TestResults/**"]}, "crossBuild": {"yaat": "win-x64"}}]}"#;
    let command = words(&["dotnet", "test", "tests/A.Tests"]);
    let run = routed(decide(&heavy(&command), &cross_facts(Config::parse(config).expect("usable"))));

    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.cross_build, None);
    assert_eq!(run.cross_build_blocked, None);
    assert_eq!(run.outputs, ["**/TestResults/**"]);
}

#[test]
fn a_repo_s_own_outputs_replace_the_cargo_default() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["cargo *"]}, "outputs": {"yaat": ["target/**"]}}"#).expect("usable");
    let command = words(&["cargo", "build"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["target/**"], "the repo's own list, not the cargo default");
}

#[test]
fn a_dotnet_build_of_one_project_brings_back_its_bin_beside_the_repo_s_own_outputs() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src/App/App.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"]);
}

#[test]
fn a_dotnet_build_of_a_project_option_folder_brings_back_that_folder_s_bin() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "--project", "src\\App"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"]);
}

#[test]
fn a_dotnet_build_in_a_subfolder_brings_back_the_bin_under_it() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let facts = FakeFacts {
        config: Ok(Some(config)),
        ..FakeFacts::at("src/c/")
    };
    let command = words(&["dotnet", "build", "App.csproj"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/c/bin/**"]);
}

#[test]
fn a_dotnet_build_whose_glob_is_already_listed_adds_no_copy() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["src/App/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src/App/App.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["src/App/bin/**"]);
}

#[test]
fn no_bin_is_derived_for_a_solution_or_an_output_folder() {
    for command in [
        words(&["dotnet", "build", "App.sln"]),
        words(&["dotnet", "build", "src/App/App.csproj", "-o", "out"]),
        words(&["dotnet", "build"]),
    ] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**"], "{command:?}");
    }
}

#[test]
fn no_bin_or_switch_file_is_derived_for_an_empty_outputs_list() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": []}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src/App/App.csproj", r"-flp:LogFile=x.log"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, Vec::<String>::new());
}

#[test]
fn no_switch_file_is_derived_for_a_repo_with_no_outputs_list() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src/App/App.csproj", r"-flp:LogFile=x.log"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["**/bin/**", "**/.godot/mono/temp/bin/**"]);
}

#[test]
fn no_bin_is_derived_on_a_macos_builder() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet build*"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}]"#;
    let config = with_builders(r#"{"yaat": ["*"]}"#, mac);
    let command = words(&["dotnet", "build", "src/App/App.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn the_bin_is_derived_for_a_build_of_a_folder() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src/Yaat.Client"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/Yaat.Client/bin/**"]);
}

#[test]
fn the_bin_is_derived_for_a_test_of_a_project_folder() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "test", "tests/A.Tests", "-c", "Release"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "tests/A.Tests/bin/**"]);
}

#[test]
fn the_bin_is_derived_for_a_test_of_a_project_file() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "test", "src/App/App.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"]);
}

#[test]
fn no_bin_is_derived_for_a_test_on_a_macos_builder() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}]"#;
    let config = with_builders(r#"{"yaat": ["*"]}"#, mac);
    let command = words(&["dotnet", "test", "tests/A.Tests", "-c", "Release"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn no_bin_is_derived_for_a_test_of_a_solution() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "test", "App.sln"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn the_bin_is_derived_under_the_subfolder_for_a_build_with_no_target() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let facts = FakeFacts {
        config: Ok(Some(config)),
        ..FakeFacts::at("src/c/")
    };
    let command = words(&["dotnet", "build"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/c/bin/**"]);
}

#[test]
fn the_bin_is_derived_for_a_build_of_a_project_file_at_the_root() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", ".\\App.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "bin/**"]);
}

#[test]
fn the_bin_is_derived_for_a_build_of_a_project_file_written_with_extra_segments() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src//App/./App.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"]);
}

#[test]
fn the_bin_is_derived_for_a_platform_property() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src/App/App.csproj", "-p:Platform=x64"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"]);
}

#[test]
fn no_bin_is_derived_for_an_output_path_property() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "src/App/App.csproj", "-p:OutputPath=x"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn the_bin_is_derived_for_a_project_option_in_every_spelling() {
    for command in [
        words(&["dotnet", "build", "--project=src/App"]),
        words(&["dotnet", "build", "--project:src/App"]),
    ] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"], "{command:?}");
    }
}

#[test]
fn the_bin_is_derived_for_a_build_spelled_in_any_case() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["DOTNET", "BUILD", "src/App/App.CSPROJ"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"]);
}

#[test]
fn no_bin_is_derived_for_an_empty_project_option() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "--project", ""]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn the_file_logger_log_is_brought_back_after_the_repo_s_own_outputs() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&[
        "dotnet",
        "build",
        "src/App/App.csproj",
        "-fl",
        r"/flp:LogFile=.godot\godot-mcp\build.diagnostics.log;Verbosity=quiet",
    ]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(
        run.outputs,
        ["tools/X/bin/**", "src/App/bin/**", ".godot/godot-mcp/build.diagnostics.log"]
    );
}

#[test]
fn the_file_logger_parameter_is_read_in_every_spelling_and_case() {
    for (switch, file) in [
        (r"-flp:LogFile=out\a.log", "out/a.log"),
        (r"-FLP1:verbosity=diag;logfile=out\b.log", "out/b.log"),
        (r"-flp9:LogFile=out/c.log;Verbosity=quiet", "out/c.log"),
        (r"/fileLoggerParameters:LogFile=out\d.log", "out/d.log"),
        (r#"-flp:LogFile="out\e.log""#, "out/e.log"),
        (r"--flp:LogFile=out\f.log", "out/f.log"),
    ] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let command = words(&["dotnet", "build", "src/App/App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**", file], "{switch}");
    }
}

#[test]
fn a_result_output_file_switch_brings_its_file_back_for_an_msbuild_verb() {
    for (switch, file) in [
        (
            r"/getResultOutputFile:.godot\godot-mcp\compile-items-1a2b.json",
            ".godot/godot-mcp/compile-items-1a2b.json",
        ),
        (
            r"-getResultOutputFile=.godot\godot-mcp\compile-items-2c3d.json",
            ".godot/godot-mcp/compile-items-2c3d.json",
        ),
    ] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let command = words(&["dotnet", "msbuild", "src/App/App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", file], "{switch}");
    }
}

#[test]
fn a_binary_logger_brings_back_the_binlog_its_switch_names() {
    for (switch, file) in [
        (r"-bl:logs\a.binlog", "logs/a.binlog"),
        (r"-bl:logs\b.binlog;ProjectImports=None", "logs/b.binlog"),
        (r"-bl:LogFile=logs\c.binlog", "logs/c.binlog"),
        ("/binaryLogger:logs/d.binlog", "logs/d.binlog"),
        (r"--bl:x.binlog", "x.binlog"),
        (r"-bl:a.binlog;LogFile=b.binlog", "b.binlog"),
    ] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let command = words(&["dotnet", "build", "src/App/App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**", file], "{switch}");
    }
}

#[test]
fn a_switch_file_is_brought_back_under_the_subfolder() {
    for (switch, file) in [
        (r"/getResultOutputFile:.godot\x.json", "src/c/.godot/x.json"),
        (r"-flp:LogFile=..\x.log", "src/x.log"),
    ] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let facts = FakeFacts {
            config: Ok(Some(config)),
            ..FakeFacts::at("src/c/")
        };
        let command = words(&["dotnet", "build", "App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.outputs, ["tools/X/bin/**", "src/c/bin/**", file], "{switch}");
    }
}

#[test]
fn no_switch_file_is_derived_for_a_glob_and_the_run_still_routes() {
    for switch in [r"-flp:LogFile=[x].log", r"-flp:LogFile=*.log", r"-flp:LogFile=?x.log", "-flp:LogFile="] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let command = words(&["dotnet", "build", "src/App/App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"], "{switch}");
    }
}

#[test]
fn a_switch_file_already_listed_adds_no_copy() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**", ".godot/x.log"]}}"#)
        .expect("usable");
    let command = words(&["dotnet", "build", "src/App/App.csproj", r"-flp:LogFile=.godot\x.log"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", ".godot/x.log", "src/App/bin/**"]);
}

#[test]
fn no_switch_file_is_derived_for_a_command_naming_a_response_file() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "build", "@build.rsp", r"-flp:LogFile=x.log"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn a_run_whose_no_build_is_dropped_brings_back_its_switch_file() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "test", "src/App/App.csproj", "--no-build", r"-bl:logs\b.binlog"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert!(run.outputs_withheld);
    assert_eq!(run.outputs, ["logs/b.binlog"], "the bin glob is withheld, the switch file is not a bin");
}

#[test]
fn a_dropped_no_build_run_keeps_its_data_globs_and_withholds_its_bin_globs() {
    let config = Config::parse(
        r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]},
            "outputs": {"yaat": ["**/bin/**", ".tmp/*.jsonl", "tests/*/bin/*/*/TestResults/*.trx"]}}"#,
    )
    .expect("usable");
    let command = words(&["dotnet", "run", "--no-build", "--project", "src/A"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert!(run.dropped_no_build);
    assert_eq!(run.outputs, [".tmp/*.jsonl", "tests/*/bin/*/*/TestResults/*.trx"]);
    assert!(run.outputs_withheld);
    assert!(run.lines().iter().any(|line| line == NO_OUTPUTS_LINE), "{:?}", run.lines());
}

#[test]
fn no_switch_file_is_derived_on_a_macos_builder() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet build*"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}]"#;
    let config = with_builders(r#"{"yaat": ["*"]}"#, mac);
    let command = words(&["dotnet", "build", "src/App/App.csproj", r"/flp:LogFile=x.log"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn the_switch_file_is_derived_for_a_solution_or_an_output_folder() {
    for command in [
        words(&["dotnet", "build", "App.sln", r"/flp:LogFile=x.log"]),
        words(&["dotnet", "build", "src/App/App.csproj", "-o", "out", r"/flp:LogFile=x.log"]),
    ] {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", "x.log"], "{command:?}");
    }
}

#[test]
fn no_switch_file_is_derived_for_a_word_after_the_separator() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "test", "App.csproj", "--", "RunConfiguration.X=1", "-bl:x.binlog"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**", "bin/**"]);

    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "run", "--project", "src/App", "--", "-flp:LogFile=x.log"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["tools/X/bin/**"]);
}

#[test]
fn a_switch_file_written_as_an_absolute_path_comes_back_repo_relative() {
    let file_logger = format!(r"/flp:LogFile={ROOT}/.godot/godot-mcp/b.log;Verbosity=quiet");
    let result_file = format!(r"/getResultOutputFile:{ROOT}\.godot\x.json");
    let files = [(file_logger.as_str(), ".godot/godot-mcp/b.log"), (result_file.as_str(), ".godot/x.json")];
    for (switch, file) in files {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let command = words(&["dotnet", "build", "App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", "bin/**", file], "{switch}");
    }
    for (switch, file) in files {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let facts = FakeFacts {
            config: Ok(Some(config)),
            ..FakeFacts::at("src/c/")
        };
        let command = words(&["dotnet", "build", "App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.outputs, ["tools/X/bin/**", "src/c/bin/**", file], "{switch}");
    }
}

#[test]
fn no_switch_file_is_derived_for_a_bare_or_unknown_switch() {
    let switches = [
        "-fl",
        "-bl",
        "/flp:Verbosity=quiet",
        "-flp10:LogFile=x.log",
        "-blah:x",
        "/getItem:Compile",
        "-bl:ProjectImports=None",
        "-flp=LogFile=x.log",
        "-bl=x.binlog",
    ];
    for switch in switches {
        let config =
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["tools/X/bin/**"]}}"#).expect("usable");
        let command = words(&["dotnet", "build", "src/App/App.csproj", switch]);
        let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
        assert_eq!(run.outputs, ["tools/X/bin/**", "src/App/bin/**"], "{switch}");
    }
}

#[test]
fn a_cargo_command_of_a_repo_without_outputs_brings_back_the_profile_folders() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["cargo *"]}}"#).expect("usable");
    let command = words(&["cargo", "build"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["target/*/*.exe", "target/*/*.dll", "target/*/*.pdb"]);
}

#[test]
fn a_cargo_command_spelled_in_another_case_or_with_an_extension_gets_the_cargo_default() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"]}}"#).expect("usable");
    let command = words(&["Cargo.exe", "test"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.outputs, ["target/*/*.exe", "target/*/*.dll", "target/*/*.pdb"]);
}

#[test]
fn a_cargo_command_is_any_spelling_of_cargo_and_a_wrapped_one_is_not() {
    for cargo in [
        vec!["cargo", "build"],
        vec!["Cargo.exe", "test"],
        vec![r"C:\bin\cargo", "check"],
        vec!["CARGO", "fmt"],
    ] {
        let given = words(&cargo);
        assert!(is_cargo(&given), "{given:?} is a cargo command");
    }
    assert!(
        !is_cargo(&words(&["pwsh", "-File", "x.ps1", "--", "cargo", "build"])),
        "a cargo command a script is handed after its -- is not read as one"
    );
    assert!(!is_cargo(&words(&["dotnet", "build"])), "another command is not a cargo command");
}

#[test]
fn a_path_with_spaces_routes_rewritten() {
    let command = words(&["dotnet", "test", r"X:\dev\yaat.wt\a\my tests\T.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at("src/")));
    assert_eq!(run.words, ["dotnet", "test", r"..\my tests\T.csproj", stamp().as_str()]);
}

#[test]
fn a_glob_argument_is_left_alone() {
    let command = words(&["dotnet", "format", "--include", "src/**/*.cs"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at_root()));
    assert_eq!(run.words, command);
}

#[test]
fn flags_that_are_not_paths_are_untouched() {
    let command = words(&["cargo", "test", "--no-build", "-p:x=1", "/nologo", "--filter=a/b", "-j", "4"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::at("src/")));
    assert_eq!(run.words, command);
}

#[test]
fn a_bare_first_word_naming_no_file_stays_bare() {
    let command = words(&["build.cmd", "all"]);
    let facts = FakeFacts::at_root();
    assert_eq!(routed(decide(&heavy(&command), &facts)).words, ["build.cmd", "all"]);
    assert_eq!(facts.asked(), ["config", "place", "file_in_folder build.cmd", "head_sha"]);
}

#[test]
fn a_bare_first_word_naming_a_file_of_the_folder_becomes_dot_slash() {
    let command = words(&["build.cmd", "all"]);
    let facts = FakeFacts {
        files: words(&["build.cmd"]),
        ..FakeFacts::at_root()
    };
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.words, ["./build.cmd", "all"]);
    assert_eq!(run.pattern, "build.cmd*");
    assert_eq!(run.fallback, command);
}

#[test]
fn a_first_word_with_a_separator_is_never_asked_about() {
    let command = words(&["./tool", "x"]);
    let facts = FakeFacts {
        files: words(&["./tool"]),
        ..FakeFacts::at_root()
    };
    assert_eq!(routed(decide(&heavy(&command), &facts)).words, ["./tool", "x"]);
    assert_eq!(facts.asked(), ["config", "place", "head_sha"]);
}

#[test]
fn subst_a_drive_standing_for_a_prefix_of_the_root_is_inside() {
    let command = words(&["dotnet", "test", r"D:\yaat.wt\a\tests\T", r"e:\elsewhere\x", r"x:\dev\yaat.wt\a\y"]);
    let facts = FakeFacts {
        devices: vec![('D', r"\??\X:\dev".to_owned()), ('E', r"\??\Volume{1234}".to_owned())],
        ..FakeFacts::at_root()
    };
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some(r"gate: not routed: e:\elsewhere\x is outside the worktree")
    );
    assert_eq!(facts.asked(), ["config", "place", "subst_target D", "subst_target E"]);
}

#[test]
fn subst_a_device_that_is_no_subst_drive_adds_no_spelling() {
    let command = words(&["dotnet", "test", r"D:\yaat.wt\a\tests\T"]);
    for target in [r"\Device\HarddiskVolume3", r"\??\X:\de", ""] {
        let facts = FakeFacts {
            devices: vec![('D', target.to_owned())],
            ..FakeFacts::at_root()
        };
        let route = decide(&heavy(&command), &facts);
        assert_eq!(
            local_line(&route).as_deref(),
            Some(r"gate: not routed: D:\yaat.wt\a\tests\T is outside the worktree"),
            "{target}"
        );
    }
    let subst = FakeFacts {
        devices: vec![('D', r"\??\X:\dev".to_owned())],
        ..FakeFacts::at_root()
    };
    assert_eq!(
        routed(decide(&heavy(&command), &subst)).words,
        ["dotnet", "test", r"tests\T", stamp().as_str()]
    );
}

#[test]
fn subst_each_letter_is_asked_once_and_the_roots_own_never() {
    let command = words(&["dotnet", "test", "X:/dev/yaat.wt/a/x", "d:/a", "D:/b", "-p:o=q:/c"]);
    let facts = FakeFacts::at_root();
    let _route = decide(&heavy(&command), &facts);
    assert_eq!(facts.asked(), ["config", "place", "subst_target D", "subst_target Q"]);
}

/// A gate at the root with S: standing for `T:\a` and T: for `t_target`, when given.
fn on_chain(t_target: Option<&str>) -> FakeFacts {
    let mut devices = vec![('S', r"\??\T:\a".to_owned())];
    devices.extend(t_target.map(|target| ('T', target.to_owned())));
    FakeFacts {
        devices,
        ..FakeFacts::at_root()
    }
}

#[test]
fn subst_a_chain_of_drives_standing_for_the_root_is_followed() {
    let facts = on_chain(Some(r"\??\X:\dev\yaat.wt"));
    let command = words(&["dotnet", "test", r"S:\src\x.csproj"]);
    assert_eq!(
        routed(decide(&heavy(&command), &facts)).words,
        stamped(&["dotnet", "test", r"src\x.csproj"])
    );
    assert_eq!(
        facts.asked(),
        ["config", "place", "subst_target S", "subst_target T", "file_in_folder dotnet", "head_sha"]
    );
    let climb = words(&["dotnet", "test", r"S:\..\x"]);
    let climb_facts = on_chain(Some(r"\??\X:\dev\yaat.wt"));
    assert_eq!(
        local_line(&decide(&heavy(&climb), &climb_facts)).as_deref(),
        Some(r"gate: not routed: S:\..\x is outside the worktree")
    );
    assert_eq!(climb_facts.asked(), ["config", "place", "subst_target S", "subst_target T"]);
}

#[test]
fn subst_a_drive_a_chain_passed_through_is_asked_once() {
    let facts = on_chain(Some(r"\??\X:\dev\yaat.wt"));
    let command = words(&["dotnet", "test", r"S:\src\x.csproj", r"T:\a\y"]);
    assert_eq!(
        routed(decide(&heavy(&command), &facts)).words,
        stamped(&["dotnet", "test", r"src\x.csproj", "y"])
    );
    assert_eq!(
        facts.asked(),
        ["config", "place", "subst_target S", "subst_target T", "file_in_folder dotnet", "head_sha"]
    );
}

#[test]
fn subst_a_chain_that_loops_or_reaches_no_subst_drive_adds_no_spelling() {
    let command = words(&["dotnet", "test", r"S:\src\x.csproj"]);
    for target in [Some(r"\??\S:\b"), None, Some(r"\Device\HarddiskVolume3")] {
        let facts = on_chain(target);
        assert_eq!(
            local_line(&decide(&heavy(&command), &facts)).as_deref(),
            Some(r"gate: not routed: S:\src\x.csproj is outside the worktree"),
            "{target:?}"
        );
        assert_eq!(facts.asked(), ["config", "place", "subst_target S", "subst_target T"], "{target:?}");
    }
}

#[test]
fn a_dotnet_build_carries_the_worktree_head_as_its_source_revision() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::at_root();
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.words, ["dotnet", "build", stamp().as_str()]);
    assert_eq!(run.fallback, ["dotnet", "build"], "the fallback carries no word of the builder's");
    assert_eq!(run.lines(), Vec::<&str>::new(), "the word is said by no line");
    assert_eq!(
        facts.asked(),
        ["config", "place", "file_in_folder dotnet", "head_sha"],
        "the HEAD fact is asked for a command that gets the word"
    );
}

#[test]
fn the_source_revision_word_stands_before_the_first_double_dash() {
    let run = routed(decide(
        &heavy(&words(&["dotnet", "test", "proj.csproj", "--", "NUnit.Where=x"])),
        &FakeFacts::at_root(),
    ));
    assert_eq!(run.words, ["dotnet", "test", "proj.csproj", stamp().as_str(), "--", "NUnit.Where=x"]);
    let run = routed(decide(&heavy(&words(&["dotnet", "run", "--", "-p:x"])), &FakeFacts::at_root()));
    assert_eq!(run.words, ["dotnet", "run", stamp().as_str(), "--", "-p:x"]);
}

#[test]
fn every_dotnet_verb_that_builds_is_stamped_in_any_case() {
    let facts = FakeFacts::with_config(routing_all());
    for verb in ["build", "test", "publish", "pack", "run", "msbuild"] {
        let command = words(&["DotNet.EXE", verb]);
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.words, ["DotNet.EXE", verb, stamp().as_str()], "{verb}");
    }
    let run = routed(decide(&heavy(&words(&["dotnet", "PUBLISH"])), &facts));
    assert_eq!(run.words, ["dotnet", "PUBLISH", stamp().as_str()], "the verb's case is ignored");
    let run = routed(decide(&heavy(&words(&["DotNet.EXE", "publish", "-c", "Release"])), &facts));
    assert_eq!(run.words, ["DotNet.EXE", "publish", "-c", "Release", stamp().as_str()]);
    let run = routed(decide(&heavy(&words(&["dotnet", "msbuild", "-t:Pack"])), &facts));
    assert_eq!(run.words, ["dotnet", "msbuild", "-t:Pack", stamp().as_str()]);
}

#[test]
fn a_dotnet_command_that_does_not_build_is_left_alone() {
    let commands: [&[&str]; 10] = [
        &["dotnet", "tool", "restore"],
        &["dotnet", "--version"],
        &["dotnet", "--roll-forward", "x", "build"],
        &["dotnet", "restore"],
        &["dotnet", "clean"],
        &["dotnet", "format", "--include", "src/**/*.cs"],
        &["dotnet", "app.dll"],
        &["dotnet", "new", "console"],
        &["dotnet-ef", "migrations", "add", "x"],
        &["cmd", "/c", "dotnet", "build"],
    ];
    for command in commands {
        let facts = FakeFacts::with_config(routing_all());
        let run = routed(decide(&heavy(&words(command)), &facts));
        assert_eq!(run.words, words(command), "{command:?}");
        assert_eq!(head_asks(&facts), 1, "HEAD is asked once for {command:?}");
    }
    let facts = FakeFacts::with_config(routing_all());
    let run = routed(decide(&heavy(&words(&["cargo", "build"])), &facts));
    assert_eq!(run.words, ["cargo", "build"], "another build tool's command is left alone");
    assert_eq!(head_asks(&facts), 1, "HEAD is asked once for cargo build");
}

#[test]
fn a_routed_command_without_the_word_still_carries_the_worktree_head() {
    let command = words(&["dotnet", "format"]);
    let facts = FakeFacts::with_config(routing_all());
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.words, command, "the words get no stamp");
    assert_eq!(run.source_revision.as_deref(), Some(HEAD), "the run carries the worktree's HEAD");

    let heads: [Result<Option<String>, String>; 2] = [Ok(None), Err("git could not be started".to_owned())];
    for head in heads {
        let facts = FakeFacts {
            head,
            ..FakeFacts::with_config(routing_all())
        };
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.source_revision, None, "{:?}", facts.head);
    }
}

#[test]
fn a_routed_build_asks_head_once_for_its_word_and_its_revision() {
    let facts = FakeFacts::with_config(routing_all());
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.words, stamped(&["dotnet", "build"]));
    assert_eq!(run.source_revision.as_deref(), Some(HEAD));
    assert_eq!(head_asks(&facts), 1, "one read serves the word and the revision");
}

#[test]
fn a_command_that_already_sets_the_source_revision_is_left_alone() {
    let commands: [&[&str]; 7] = [
        &["dotnet", "build", "-p:SourceRevisionId=abc"],
        &["dotnet", "build", "/p:SourceRevisionId=abc"],
        &["dotnet", "build", "--property:sourcerevisionid=abc"],
        &["dotnet", "build", "-property:A=1;SourceRevisionId=abc"],
        &["dotnet", "build", "-p:Configuration=Release,SourceRevisionId=abc"],
        &["dotnet", "build", "-P:SourceRevisionId=1"],
        &["dotnet", "build", "/PROPERTY:sourcerevisionid=1"],
    ];
    for command in commands {
        let facts = FakeFacts::with_config(routing_all());
        let run = routed(decide(&heavy(&words(command)), &facts));
        assert_eq!(run.words, words(command), "{command:?}");
        assert_eq!(head_asks(&facts), 1, "HEAD is asked once for {command:?}");
    }
}

#[test]
fn a_word_that_merely_holds_the_target_name_is_no_source_revision() {
    let commands: [&[&str]; 4] = [
        &["dotnet", "build", "-p:A=1;B=SourceRevisionId"],
        &["dotnet", "build", "-p:SourceRevisionIdX=1"],
        &["dotnet", "build", "-pp:SourceRevisionId=1"],
        &["dotnet", "build", "-p:Tag=SourceRevisionId"],
    ];
    for command in commands {
        let facts = FakeFacts::with_config(routing_all());
        let run = routed(decide(&heavy(&words(command)), &facts));
        let mut expected = words(command);
        expected.push(stamp());
        assert_eq!(run.words, expected, "{command:?}");
        assert_eq!(head_asks(&facts), 1, "HEAD is asked once for {command:?}");
    }
}

#[test]
fn a_source_revision_after_the_double_dash_does_not_count() {
    let run = routed(decide(
        &heavy(&words(&["dotnet", "run", "--", "-p:SourceRevisionId=abc"])),
        &FakeFacts::at_root(),
    ));
    assert_eq!(run.words, ["dotnet", "run", stamp().as_str(), "--", "-p:SourceRevisionId=abc"]);
}

#[test]
fn a_head_that_cannot_be_read_leaves_the_build_alone() {
    let heads: [Result<Option<String>, String>; 2] = [Ok(None), Err("git could not be started".to_owned())];
    for head in heads {
        let command = words(&["dotnet", "build"]);
        let facts = FakeFacts {
            head,
            ..FakeFacts::at_root()
        };
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.words, ["dotnet", "build"], "{:?}", facts.head);
        assert_eq!(run.fallback, ["dotnet", "build"], "{:?}", facts.head);
    }
}

/// The builder's root the path-map fixtures lay the work folder out under.
const BUILDER: &str = r"D:\b";

/// `facts` with the box's trees laid out under [`BUILDER`].
fn mapped(facts: FakeFacts) -> FakeFacts {
    FakeFacts {
        builder_root: Some(BUILDER.to_owned()),
        ..facts
    }
}

/// The fixture worktree's work folder on [`BUILDER`], or its tree `name` when one is given.
fn box_tree(name: Option<&str>) -> String {
    let work = format!(r"{BUILDER}\work\{}", work_folder_key(ROOT));
    name.map_or_else(|| work.clone(), |name| format!(r"{work}\{name}"))
}

/// The path-map word of a run of the fixture worktree alone: its work folder mapped to its root.
fn path_map() -> String {
    format!(r"-p:PathMap={}\=X:\dev\yaat.wt\a", box_tree(None))
}

#[test]
fn a_routed_dotnet_build_maps_its_work_folder_to_the_worktree_root_after_its_source_revision() {
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &mapped(FakeFacts::at_root())));
    assert_eq!(run.words, ["dotnet".to_owned(), "build".to_owned(), stamp(), path_map()]);
    assert_eq!(run.fallback, ["dotnet", "build"], "the fallback carries no word of the builder's");

    let command = words(&["dotnet", "test", "proj.csproj", "--", "NUnit.Where=x"]);
    let run = routed(decide(&heavy(&command), &mapped(FakeFacts::at_root())));
    assert_eq!(
        run.words,
        [
            "dotnet",
            "test",
            "proj.csproj",
            stamp().as_str(),
            path_map().as_str(),
            "--",
            "NUnit.Where=x"
        ],
        "both words stand before the dotnet command's own double dash"
    );
}

#[test]
fn a_pair_run_maps_each_tree_to_its_own_root_joined_by_an_escaped_comma() {
    let facts = mapped(FakeFacts::with_siblings("", &["b", "c"], &["b", "c"]));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    let expected = format!(
        r"-p:PathMap={}\=X:\dev\yaat.wt\a%2C{}\=X:\dev\yaat.wt\b%2C{}\=X:\dev\yaat.wt\c",
        box_tree(Some("a")),
        box_tree(Some("b")),
        box_tree(Some("c"))
    );
    assert_eq!(run.words, ["dotnet".to_owned(), "build".to_owned(), stamp(), expected]);
}

#[test]
fn the_box_side_ends_in_one_separator_and_the_pc_side_in_none() {
    let facts = mapped(FakeFacts {
        given_trees: Some(vec![
            (r"D:\b\work\k".to_owned(), r"X:\dev\one\".to_owned()),
            (r"D:\b\work\k\lib\\".to_owned(), r"X:\dev\lib\\".to_owned()),
        ]),
        ..FakeFacts::at_root()
    });
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    let expected = r"-p:PathMap=D:\b\work\k\=X:\dev\one%2CD:\b\work\k\lib\=X:\dev\lib";
    assert_eq!(run.words, ["dotnet".to_owned(), "build".to_owned(), stamp(), expected.to_owned()]);
}

#[test]
fn a_run_in_a_later_work_folder_maps_that_folder_and_keeps_its_source_revision() {
    let key = work_folder_key(ROOT);
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &mapped(FakeFacts::at_root())));
    let lane = run.for_lane(2);
    assert_eq!(lane.key, format!("{key}-2"));
    let mapped_word = format!(r"-p:PathMap={BUILDER}\work\{key}-2\=X:\dev\yaat.wt\a");
    assert_eq!(lane.words, ["dotnet".to_owned(), "build".to_owned(), stamp(), mapped_word]);
    assert_eq!(run.for_lane(1), run, "the first is the worktree's own work folder");

    let mac_tree = format!("/Users/b/gate-remote/work/{key}/");
    let facts = FakeFacts {
        given_trees: Some(vec![(mac_tree, r"X:\dev\yaat.wt\a\".to_owned())]),
        ..FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD))
    };
    let mac = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    let mac_lane = mac.for_lane(3);
    let (last, before) = mac_lane.words.split_last().expect("the run has words");
    assert_eq!(last, &format!(r"-p:PathMap=/Users/b/gate-remote/work/{key}-3/=X:\dev\yaat.wt\a"));
    assert_eq!(before, &mac.words[..mac.words.len() - 1], "the source revision word is unchanged");
    assert!(before.iter().any(|word| word.starts_with("-p:SourceRevisionId=")), "{before:?}");
}

#[test]
fn a_build_whose_head_cannot_be_read_still_maps_its_work_folder() {
    let heads: [Result<Option<String>, String>; 2] = [Ok(None), Err("git could not be started".to_owned())];
    for head in heads {
        let facts = mapped(FakeFacts {
            head,
            ..FakeFacts::at_root()
        });
        let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
        assert_eq!(run.words, ["dotnet".to_owned(), "build".to_owned(), path_map()], "{:?}", facts.head);
    }
}

#[test]
fn a_build_that_sets_a_path_property_itself_gets_no_path_map_but_keeps_its_source_revision() {
    let commands: [&[&str]; 5] = [
        &["dotnet", "build", "-p:PathMap=a=b"],
        &["dotnet", "build", "/p:ContinuousIntegrationBuild=true"],
        &["dotnet", "build", "-property:A=1;DeterministicSourcePaths=true"],
        &["dotnet", "build", "--property:Configuration=Release,pathmap=x"],
        &["dotnet", "build", "/PROPERTY:continuousintegrationbuild=true"],
    ];
    for command in commands {
        let run = routed(decide(&heavy(&words(command)), &mapped(FakeFacts::with_config(routing_all()))));
        assert_eq!(run.words, stamped(command), "{command:?}");
    }
}

#[test]
fn a_build_that_sets_a_property_in_two_words_opts_out_of_that_word_alone() {
    let path_map_set: [&[&str]; 3] = [
        &["dotnet", "build", "-p", "PathMap=x"],
        &["dotnet", "build", "--property", "PathMap=x"],
        &["dotnet", "build", "-PROPERTY", "ContinuousIntegrationBuild=true"],
    ];
    for command in path_map_set {
        let run = routed(decide(&heavy(&words(command)), &mapped(FakeFacts::with_config(routing_all()))));
        assert_eq!(run.words, stamped(command), "{command:?}");
    }

    let command = ["dotnet", "build", "/p", "SourceRevisionId=y"];
    let run = routed(decide(&heavy(&words(&command)), &mapped(FakeFacts::with_config(routing_all()))));
    let mut expected = words(&command);
    expected.push(path_map());
    assert_eq!(run.words, expected, "the caller's revision stands and the path map still goes in");
}

#[test]
fn a_build_that_sets_a_property_through_any_switch_spelling_opts_out_of_that_word_alone() {
    let path_map_set: [&[&str]; 4] = [
        &["dotnet", "build", "--property=PathMap=x"],
        &["dotnet", "build", "-p=PathMap=x"],
        &["dotnet", "build", "--p:PathMap=x"],
        &["dotnet", "build", "--p", "PathMap=x"],
    ];
    for command in path_map_set {
        let run = routed(decide(&heavy(&words(command)), &mapped(FakeFacts::with_config(routing_all()))));
        assert_eq!(run.words, stamped(command), "{command:?}");
    }

    let command = ["dotnet", "build", "/p=SourceRevisionId=y"];
    let run = routed(decide(&heavy(&words(&command)), &mapped(FakeFacts::with_config(routing_all()))));
    let mut expected = words(&command);
    expected.push(path_map());
    assert_eq!(run.words, expected, "the caller's revision stands and the path map still goes in");
}

#[test]
fn a_setting_name_with_space_or_quotes_around_it_still_opts_out() {
    let commands: [&[&str]; 2] = [&["dotnet", "build", r#"-p:"A=1; PathMap=x""#], &["dotnet", "build", r#"-p:"PathMap=x""#]];
    for command in commands {
        let run = routed(decide(&heavy(&words(command)), &mapped(FakeFacts::with_config(routing_all()))));
        assert_eq!(run.words, stamped(command), "{command:?}");
    }
}

#[test]
fn a_project_after_a_bare_p_sets_no_property() {
    let command = ["dotnet", "run", "-p", "proj.csproj"];
    let run = routed(decide(&heavy(&words(&command)), &mapped(FakeFacts::with_config(routing_all()))));
    let mut expected = stamped(&command);
    expected.push(path_map());
    assert_eq!(run.words, expected, "an older SDK's -p names the project");
}

#[test]
fn a_build_that_sets_its_own_source_revision_still_maps_its_work_folder() {
    let command = ["dotnet", "build", "-p:SourceRevisionId=abc"];
    let run = routed(decide(&heavy(&words(&command)), &mapped(FakeFacts::at_root())));
    let mut expected = words(&command);
    expected.push(path_map());
    assert_eq!(run.words, expected);
}

#[test]
fn a_response_file_or_a_command_that_does_not_build_gets_no_path_map() {
    let commands: [&[&str]; 3] = [&["dotnet", "build", "@x.rsp"], &["dotnet", "--version"], &["dotnet", "restore"]];
    for command in commands {
        let run = routed(decide(&heavy(&words(command)), &mapped(FakeFacts::at_root())));
        assert_eq!(run.words, words(command), "{command:?}");
    }
}

#[test]
fn the_warm_up_words_carry_the_routed_run_path_map() {
    let (_, built) = assert_builder_words_match(&words(&["dotnet", "build"]), &mapped(FakeFacts::at_root()));
    assert!(built.contains(&path_map()), "{built:?}");

    let facts = mapped(FakeFacts::with_siblings("", &["b", "c"], &["b", "c"]));
    let (_, built) = assert_builder_words_match(&words(&["dotnet", "test", "--no-build"]), &facts);
    assert!(built.iter().any(|word| word.contains("%2C")), "{built:?}");

    let facts = mapped(FakeFacts {
        head: Ok(None),
        ..FakeFacts::at_root()
    });
    let (_, built) = assert_builder_words_match(&words(&["dotnet", "build"]), &facts);
    assert_eq!(built, ["dotnet".to_owned(), "build".to_owned(), path_map()]);
}

#[test]
fn a_dotnet_program_named_by_an_in_worktree_path_still_builds_stamped() {
    let command = words(&[r"X:\dev\yaat.wt\a\dotnet.exe", "pack"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(routing_all())));
    assert_eq!(run.words, ["dotnet.exe", "pack", stamp().as_str()]);
}

#[test]
fn a_program_path_outside_the_worktree_in_a_later_word_runs_here_with_no_word() {
    let command = words(&["dotnet", "pack", r"C:\Program Files\dotnet\dotnet.exe"]);
    let facts = FakeFacts::with_config(routing_all());
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some(r"gate: not routed: C:\Program Files\dotnet\dotnet.exe is outside the worktree")
    );
    assert_eq!(head_asks(&facts), 0, "HEAD is not asked for a command that runs here");
}

#[test]
fn a_dotnet_program_named_by_a_path_outside_the_worktree_routes_as_dotnet() {
    let command = words(&[r"C:\Program Files\dotnet\dotnet.exe", "pack"]);
    let facts = FakeFacts::with_config(routing_all());
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.words, ["dotnet", "pack", stamp().as_str()]);
    assert!(run.program_named, "the word was sent as a program's name");
    assert_eq!(run.fallback, command, "the fallback keeps the path the caller gave");
}

#[test]
fn a_program_named_by_a_path_outside_matches_a_pattern_on_its_name() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet build *"]}}"#).expect("usable");
    let command = words(&[r"C:\Program Files\dotnet\dotnet.exe", "build", "X:/dev/yaat.wt/a/src/X.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.pattern, "dotnet build *", "the pattern reads the program's name");
    assert_eq!(run.words, ["dotnet", "build", "src/X.csproj", stamp().as_str()]);
    assert!(run.program_named);
}

#[test]
fn a_program_name_the_rewrite_derived_is_no_file_of_the_gate_s_folder() {
    let derived = FakeFacts {
        files: words(&["dotnet"]),
        ..FakeFacts::with_config(routing_all())
    };
    let command = words(&[r"C:\Program Files\dotnet\dotnet.exe", "build"]);
    let run = routed(decide(&heavy(&command), &derived));
    assert_eq!(
        run.words[0], "dotnet",
        "the caller asked for the program outside, not the file here: {:?}",
        run.words
    );
    assert!(
        !derived.asked().iter().any(|question| question.starts_with("file_in_folder")),
        "no file of the gate's folder is looked for: {:?}",
        derived.asked()
    );

    let bare = FakeFacts {
        files: words(&["dotnet"]),
        ..FakeFacts::with_config(routing_all())
    };
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &bare));
    assert_eq!(
        run.words[0], "./dotnet",
        "a bare word naming a file of the folder is still marked: {:?}",
        run.words
    );
}

#[test]
fn a_word_sent_as_a_program_s_name_is_said_before_the_run_s_other_lines() {
    let command = words(&[r"C:\Program Files\dotnet\dotnet.exe", "build"]);
    let plain = routed(decide(&heavy(&command), &FakeFacts::with_config(routing_all())));
    assert_eq!(plain.lines(), [r"gate: routed C:\Program Files\dotnet\dotnet.exe as dotnet".to_owned()]);

    let no_build = words(&[r"C:\Program Files\dotnet\dotnet.exe", "test", "--no-build"]);
    let run = routed(decide(&heavy(&no_build), &FakeFacts::with_config(routing_all())));
    assert_eq!(
        run.lines(),
        [
            r"gate: routed C:\Program Files\dotnet\dotnet.exe as dotnet".to_owned(),
            DROPPED_NO_BUILD_LINE.to_owned(),
            NO_OUTPUTS_LINE.to_owned(),
        ],
        "the line comes before the run's other lines"
    );

    let tabbed = words(&["F:\\tools\\a\tb\\tool.exe", "arg"]);
    let escaped = routed(decide(&heavy(&tabbed), &FakeFacts::with_config(routing_all())));
    assert_eq!(
        escaped.lines(),
        ["gate: routed F:\\tools\\a\\tb\\tool.exe as tool".to_owned()],
        "both words are escaped as the run's lines escape words"
    );
}

#[test]
fn an_upper_case_dotnet_program_named_by_a_path_outside_routes_stamped() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["dotnet build *"]}}"#).expect("usable");
    let command = words(&[r"C:\Program Files\dotnet\DOTNET.EXE", "build", "X:/dev/yaat.wt/a/src/X.csproj"]);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config)));
    assert_eq!(run.pattern, "dotnet build *", "the pattern reads the name in any letter case");
    assert_eq!(run.words, ["DOTNET", "build", "src/X.csproj", stamp().as_str()]);
    assert!(run.program_named);
}

#[test]
fn a_program_named_by_a_path_outside_after_an_empty_word_is_still_no_file_of_the_folder() {
    let derived = FakeFacts {
        files: words(&["dotnet"]),
        ..FakeFacts::with_config(routing_all())
    };
    let command = words(&["", r"C:\Program Files\dotnet\dotnet.exe", "build"]);
    let run = routed(decide(&heavy(&command), &derived));
    assert_eq!(
        run.words,
        ["", "dotnet", "build", stamp().as_str()],
        "the first non-empty word is the one sent as a program's name"
    );
    assert!(run.program_named);
    assert!(
        !derived.asked().iter().any(|question| question.starts_with("file_in_folder")),
        "no file of the gate's folder is looked for: {:?}",
        derived.asked()
    );
}

#[test]
fn a_subst_drive_into_the_worktree_names_a_file_of_the_folder_not_a_program() {
    let facts = FakeFacts {
        files: words(&["x"]),
        devices: vec![('D', r"\??\X:\dev\yaat.wt\a".to_owned())],
        ..FakeFacts::with_config(routing_all())
    };
    let command = words(&[r"D:\x", "arg"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.words, ["./x", "arg"], "the worktree's own file is marked, never looked up on PATH");
    assert!(!run.program_named, "the word stayed a path of the worktree");
}

#[test]
fn an_absent_sibling_is_dropped_and_the_run_routes_saying_so() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts::with_siblings("", &["yaat-server"], &[]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.siblings, Vec::new(), "the absent sibling is not carried");
    assert_eq!(run.absent_siblings, ["yaat-server"]);
    assert_eq!(run.lines(), ["gate: routed without sibling yaat-server: not beside the worktree"]);
    assert_eq!(
        *facts.presence_asked.borrow(),
        [sibling_root("yaat-server")],
        "presence is asked once, as the worktree is opened"
    );
    assert_eq!(head_asks(&facts), 1, "HEAD is asked once for the routed run");
}

#[test]
fn a_present_and_an_absent_sibling_carry_the_present_one() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts::with_siblings("", &["b", "yaat-server"], &["b"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.siblings, [carried("b")]);
    assert_eq!(run.absent_siblings, ["yaat-server"]);
    assert_eq!(
        run.lines(),
        [
            format!("gate: routed with siblings: b ({})", sibling_root("b")),
            "gate: routed without sibling yaat-server: not beside the worktree".to_owned(),
        ]
    );
    assert_eq!(*facts.presence_asked.borrow(), [sibling_root("b"), sibling_root("yaat-server")]);
}

#[test]
fn two_absent_siblings_are_named_in_one_line() {
    let facts = FakeFacts::with_siblings("", &["yaat-server", "b"], &[]);
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));
    assert_eq!(run.siblings, Vec::new());
    assert_eq!(run.absent_siblings, ["yaat-server", "b"]);
    assert_eq!(
        run.lines(),
        ["gate: routed without siblings yaat-server, b: not beside the worktree"],
        "named in declared order"
    );
}

#[test]
fn a_word_into_an_absent_sibling_is_outside() {
    let facts = FakeFacts::with_siblings("", &["yaat-server"], &[]);
    let route = decide(&heavy(&words(&["dotnet", "test", r"..\yaat-server\x"])), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some(r"gate: not routed: ..\yaat-server\x is outside the worktree")
    );
    assert_eq!(facts.siblings_read.get(), 1, "the declaration is read once");
}

#[test]
fn an_absent_sibling_needs_no_consent() {
    let facts = FakeFacts {
        present: Vec::new(),
        ..consenting(None, &["yaat-server"], "")
    };
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));
    assert_eq!(run.siblings, Vec::new());
    assert_eq!(run.absent_siblings, ["yaat-server"], "routed though remote.json allows no sibling");
}

#[test]
fn a_required_sibling_that_is_absent_keeps_the_run_here() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        present: Vec::new(),
        ..consenting(None, &["yaat-server"], r#", "requireSiblings": ["yaat"]"#)
    };
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: required sibling yaat-server is not beside the worktree")
    );
    assert!(
        matches!(&route, Route::Local { reason: Some(LocalReason::SiblingAbsent { names, .. }) } if names == &["yaat-server"]),
        "the absent required sibling is the reason"
    );
    let both = FakeFacts {
        present: Vec::new(),
        ..consenting(None, &["yaat-server", "b"], r#", "requireSiblings": ["yaat"]"#)
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &both)).as_deref(),
        Some("gate: not routed: required siblings yaat-server, b are not beside the worktree"),
        "named in declared order"
    );
}

#[test]
fn an_absent_sibling_not_required_still_routes_single() {
    let command = words(&["dotnet", "test"]);
    for facts in [
        FakeFacts::with_siblings("", &["yaat-server"], &[]),
        FakeFacts {
            present: Vec::new(),
            ..consenting(None, &["yaat-server"], r#", "requireSiblings": ["other"]"#)
        },
    ] {
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.siblings, Vec::new(), "the absent sibling is not carried");
        assert_eq!(run.absent_siblings, ["yaat-server"]);
    }
}

#[test]
fn a_required_sibling_that_is_present_routes_as_a_pair() {
    let facts = consenting(Some(r#"{"yaat": ["b"]}"#), &["b"], r#", "requireSiblings": ["yaat"]"#);
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));
    assert_eq!(run.siblings, [carried("b")]);
    assert!(run.absent_siblings.is_empty(), "nothing is absent: {:?}", run.absent_siblings);
}

#[test]
fn a_bad_require_siblings_value_keeps_an_absent_sibling_here() {
    let command = words(&["dotnet", "test"]);
    for (value, problem) in [
        (r#"{"yaat": true}"#, "requireSiblings must be an array of repo names"),
        (r#""yaat""#, "requireSiblings must be an array of repo names"),
        ("null", "requireSiblings must be an array of repo names"),
        (r#"["yaat", ""]"#, "requireSiblings[1] is not a non-empty string"),
        (r#"["yaat", 3]"#, "requireSiblings[1] is not a non-empty string"),
    ] {
        let facts = FakeFacts {
            present: Vec::new(),
            ..consenting(None, &["yaat-server"], &format!(r#", "requireSiblings": {value}"#))
        };
        let line = local_line(&decide(&heavy(&command), &facts));
        let expected = format!(
            "gate: not routed: required sibling yaat-server is not beside the worktree (remote.json's requireSiblings cannot \
             be used: {problem})"
        );
        assert_eq!(line.as_deref(), Some(expected.as_str()), "{value}");
    }
}

#[test]
fn a_bad_siblings_file_keeps_the_run_local_saying_so() {
    let command = words(&["dotnet", "test"]);
    for (problem, line) in [
        ("siblings[0] is empty", "gate: not routed: .gate/siblings.toml: siblings[0] is empty"),
        (
            "line 1, column 13: invalid array\nexpected `]`",
            "gate: not routed: .gate/siblings.toml: line 1, column 13: invalid array expected `]`",
        ),
    ] {
        let facts = FakeFacts {
            siblings: Err(problem.to_owned()),
            ..FakeFacts::at_root()
        };
        let route = decide(&heavy(&command), &facts);
        assert_eq!(local_line(&route).as_deref(), Some(line), "{problem:?}");
        assert!(facts.presence_asked.borrow().is_empty(), "no sibling is looked for");
    }
}

#[test]
fn a_leaf_that_cannot_be_laid_out_keeps_a_run_with_siblings_local() {
    let command = words(&["dotnet", "test"]);
    let in_wt = |root: &str, names: &[&str]| FakeFacts {
        place: Ok(Some(Place {
            root: root.to_owned(),
            prefix: String::new(),
            checkout: "yaat".to_owned(),
            folder: root.to_owned(),
        })),
        siblings: Ok(words(names)),
        present: names.iter().map(|name| gate_router::sibling_root(root, name)).collect(),
        ..FakeFacts::at_root()
    };
    for (root, leaf) in [
        ("X:/dev/yaat.wt/my wt", "my wt"),
        ("X:/dev/yaat.wt/ü", "ü"),
        ("X:/", "X:"),
        ("X:/dev/yaat.wt/a.", "a."),
        ("X:/dev/yaat.wt/Nul.x", "Nul.x"),
    ] {
        let route = decide(&heavy(&command), &in_wt(root, &["b"]));
        assert_eq!(
            local_line(&route),
            Some(format!(
                "gate: not routed: the worktree folder name {leaf} cannot be laid out on the builder"
            )),
            "{root}"
        );
    }
    let run = routed(decide(&heavy(&command), &in_wt("X:/dev/yaat.wt/my wt", &[])));
    assert_eq!(run.leaf, "my wt", "a repo with no siblings is unaffected by the leaf rule");
}

#[test]
fn no_siblings_changes_nothing() {
    let command = words(&["dotnet", "test", "../yaat-server/S.csproj"]);
    let facts = FakeFacts::at_root();
    let route = decide(&heavy(&command), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: ../yaat-server/S.csproj is outside the worktree")
    );
    assert_eq!(facts.siblings_read.get(), 1);
    assert!(facts.presence_asked.borrow().is_empty());
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &FakeFacts::at_root()));
    assert_eq!(run.lines(), Vec::<String>::new(), "no line names siblings");
    assert_eq!((run.leaf.as_str(), run.siblings), ("a", Vec::new()));
    let unallowed = FakeFacts::with_config(Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "siblings": 5}"#).expect("usable"));
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "--no-build"])), &unallowed));
    assert_eq!(
        run.lines(),
        [DROPPED_NO_BUILD_LINE, NO_OUTPUTS_LINE],
        "a bad siblings value changes nothing for a repo declaring none"
    );
}

/// A gate at the root declaring `declared`, all beside the root, under a routing file whose `siblings` value is
/// `siblings` (no key at all for `None`) and whose other keys are `extra`, each with its leading comma.
fn consenting(siblings: Option<&str>, declared: &[&str], extra: &str) -> FakeFacts {
    let key = siblings.map_or_else(String::new, |value| format!(r#", "siblings": {value}"#));
    let config = Config::parse(&format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}{key}{extra}}}"#)).expect("usable");
    FakeFacts {
        config: Ok(Some(config)),
        ..FakeFacts::with_siblings("", declared, declared)
    }
}

#[test]
fn only_the_siblings_the_routing_file_allows_are_carried() {
    let command = words(&["dotnet", "test"]);
    for (case, siblings, declared, line) in [
        ("no key", None, &["b"][..], "gate: not routed: sibling b is not allowed in remote.json"),
        (
            "no entry",
            Some(r#"{"other": ["b"]}"#),
            &["b"],
            "gate: not routed: sibling b is not allowed in remote.json",
        ),
        (
            "an empty list",
            Some(r#"{"yaat": []}"#),
            &["b"],
            "gate: not routed: sibling b is not allowed in remote.json",
        ),
        (
            "another name",
            Some(r#"{"yaat": ["c"]}"#),
            &["b"],
            "gate: not routed: sibling b is not allowed in remote.json",
        ),
        (
            "another case",
            Some(r#"{"yaat": ["B"]}"#),
            &["b"],
            "gate: not routed: sibling b is not allowed in remote.json",
        ),
        (
            "several refused",
            Some(r#"{"yaat": ["c"]}"#),
            &["b", "c", "yaat-server"],
            "gate: not routed: siblings b, yaat-server are not allowed in remote.json",
        ),
        (
            "not an object",
            Some(r#"["b"]"#),
            &["b"],
            "gate: not routed: sibling b is not allowed in remote.json: siblings must be a JSON object",
        ),
        (
            "a bad entry",
            Some(r#"{"yaat": ["b", 3]}"#),
            &["b", "c"],
            "gate: not routed: siblings b, c are not allowed in remote.json: siblings.\"yaat\"[1] is not a non-empty string",
        ),
        (
            "refused before the root's own name",
            Some(r#"{"yaat": ["b"]}"#),
            &["b", "A"],
            "gate: not routed: sibling A is not allowed in remote.json",
        ),
    ] {
        let facts = consenting(siblings, declared, "");
        assert_eq!(local_line(&decide(&heavy(&command), &facts)).as_deref(), Some(line), "{case}");
        let roots: Vec<String> = declared.iter().map(|name| sibling_root(name)).collect();
        assert_eq!(
            *facts.presence_asked.borrow(),
            roots,
            "{case}: each declared sibling is looked for once, as the worktree is opened"
        );
        assert_eq!(facts.siblings_read.get(), 1, "{case}");
    }
    let facts = consenting(Some(r#"{"YAAT": ["yaat-server", "b", "c"]}"#), &["b"], "");
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.siblings, [carried("b")], "only the declared sibling is carried");
    assert_eq!(*facts.presence_asked.borrow(), [sibling_root("b")]);
}

#[test]
fn a_declared_name_that_is_no_folder_name_never_reaches_the_folder_check() {
    let command = words(&["dotnet", "test"]);
    for name in [r"x\y", "x/y", "..", "c:"] {
        let allowed = format!(r#"{{"yaat": ["b", "{}"]}}"#, name.replace('\\', r"\\"));
        let facts = consenting(Some(&allowed), &["b", name], "");
        assert_eq!(
            local_line(&decide(&heavy(&command), &facts)),
            Some(format!(
                "gate: not routed: .gate/siblings.toml: siblings[1] is not a folder name the builder can lay out: {name:?}"
            )),
            "{name:?} keeps the run here, saying why, whatever remote.json allows"
        );
        assert_eq!(
            *facts.presence_asked.borrow(),
            [sibling_root("b")],
            "{name:?}: no folder is looked for under that name"
        );
    }
}

#[test]
fn a_siblings_file_problem_is_shown_with_its_marks_escaped() {
    let facts = FakeFacts {
        siblings: Err("line 1:\r\n  bad\u{1b}[31m \u{202e}key".to_owned()),
        ..consenting(Some(r#"{"yaat": ["b"]}"#), &["b"], "")
    };
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test"])), &facts)).as_deref(),
        Some(r"gate: not routed: .gate/siblings.toml: line 1: bad\u{1b}[31m \u{202e}key"),
        "line breaks folded, then every control character and reordering mark escaped"
    );
}

#[test]
fn a_word_into_an_allowed_sibling_that_is_not_declared_is_outside() {
    let facts = consenting(Some(r#"{"yaat": ["yaat-server", "b"]}"#), &["yaat-server"], "");
    let route = decide(&heavy(&words(&["dotnet", "test", r"..\b\x"])), &facts);
    assert_eq!(local_line(&route).as_deref(), Some(r"gate: not routed: ..\b\x is outside the worktree"));
    assert_eq!(facts.siblings_read.get(), 1, "the declaration is read once");
}

#[test]
fn an_unlisted_repo_never_reads_the_siblings_file() {
    let command = words(&["dotnet", "test"]);
    let declaring = || FakeFacts::with_siblings("", &["yaat-server"], &["yaat-server"]);
    let other_repo = FakeFacts {
        place: Ok(Some(place("", "other"))),
        ..declaring()
    };
    assert_eq!(decide(&heavy(&command), &other_repo), SILENT);
    assert_eq!(other_repo.siblings_read.get(), 0);
    for (case, inputs) in [
        (
            "critical",
            Inputs {
                slot: Slot::Critical,
                ..heavy(&command)
            },
        ),
        (
            "local",
            Inputs {
                local: true,
                ..heavy(&command)
            },
        ),
        (
            "hooked",
            Inputs {
                git_hook: true,
                ..heavy(&command)
            },
        ),
    ] {
        let facts = declaring();
        assert!(matches!(decide(&inputs, &facts), Route::Local { .. }), "{case}");
        assert_eq!(facts.siblings_read.get(), 0, "{case}");
    }
    let covered = Inputs {
        parent: Nested::Covering,
        ..heavy(&command)
    };
    let covered_facts = declaring();
    assert!(matches!(decide(&covered, &covered_facts), Route::Local { .. }), "covered");
    assert_eq!(
        covered_facts.siblings_read.get(),
        1,
        "a covered gate's uncovered decision reads it once, as a listed repo's does"
    );
    let listed = declaring();
    assert_eq!(decide(&heavy(&words(&["node", "x"])), &listed), SILENT, "no pattern matches");
    assert_eq!(
        listed.siblings_read.get(),
        1,
        "a listed repo reads it once, before the rewrite and the match"
    );
    let facts = declaring();
    routed(decide(&heavy(&command), &facts));
    assert_eq!(facts.siblings_read.get(), 1, "a matched command reads it once");
}

#[test]
fn an_unmatched_command_says_nothing_of_the_siblings() {
    let broken = || FakeFacts {
        siblings: Err("line 1, column 13: invalid array".to_owned()),
        ..FakeFacts::at_root()
    };
    let unmatched = words(&["node", "x"]);
    let missing = FakeFacts::with_siblings("", &["yaat-server"], &[]);
    assert_eq!(decide(&heavy(&unmatched), &missing), SILENT, "a missing sibling");
    assert_eq!(
        *missing.presence_asked.borrow(),
        [sibling_root("yaat-server")],
        "presence is asked as the worktree is opened, and nothing is said of it"
    );
    let unreadable = broken();
    assert_eq!(decide(&heavy(&unmatched), &unreadable), SILENT, "a broken file");
    assert_eq!(unreadable.siblings_read.get(), 1, "the file is read once all the same");

    let matched = words(&["dotnet", "test"]);
    let missing = FakeFacts::with_siblings("", &["yaat-server"], &[]);
    let run = routed(decide(&heavy(&matched), &missing));
    assert_eq!(run.lines(), ["gate: routed without sibling yaat-server: not beside the worktree"]);
    assert_eq!(
        local_line(&decide(&heavy(&matched), &broken())).as_deref(),
        Some("gate: not routed: .gate/siblings.toml: line 1, column 13: invalid array")
    );
}

#[test]
fn a_sibling_named_like_the_worktree_keeps_the_run_local_saying_so() {
    let facts = FakeFacts::with_siblings("", &["b", "A"], &["b", "A"]);
    let route = decide(&heavy(&words(&["dotnet", "test"])), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: .gate/siblings.toml: siblings[1] is the worktree's own folder: \"A\"")
    );
    assert_eq!(
        *facts.presence_asked.borrow(),
        [sibling_root("b"), sibling_root("A")],
        "each declared sibling is looked for once, as the worktree is opened"
    );
}

#[test]
fn a_leaf_named_sibling_after_an_absent_one_names_its_own_index() {
    let facts = FakeFacts::with_siblings("", &["gone", "A"], &["A"]);
    let route = decide(&heavy(&words(&["dotnet", "test"])), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: .gate/siblings.toml: siblings[1] is the worktree's own folder: \"A\""),
        "the index is the sibling's place in the declared list, the absent one counted"
    );
}

#[test]
fn a_bad_layout_name_after_an_absent_one_names_its_own_index() {
    let facts = FakeFacts::with_siblings("", &["gone", "a/b"], &[]);
    let route = decide(&heavy(&words(&["dotnet", "test"])), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: .gate/siblings.toml: siblings[1] is not a folder name the builder can lay out: \"a/b\""),
        "the index is the sibling's place in the declared list, the absent one counted"
    );
}

#[test]
fn a_relative_climb_past_the_subst_drive_root_the_gate_is_spelled_on_is_outside() {
    // A gate at `prefix`, its folder spelled `folder` on S:, which stands for `target`, declaring yaat-server beside
    // the root.
    let on_s = |prefix: &str, folder: &str, target: &str| FakeFacts {
        place: Ok(Some(Place {
            folder: folder.to_owned(),
            ..place_at(prefix)
        })),
        devices: vec![('S', format!(r"\??\{target}"))],
        ..FakeFacts::with_siblings(prefix, &["yaat-server"], &["yaat-server"])
    };
    let root = r"X:\dev\yaat.wt\a";
    for (prefix, folder, target, word) in [
        ("", r"S:\", root, r"..\yaat-server\src\x.csproj"),
        ("crates/", r"S:\crates", root, r"..\..\yaat-server\x"),
        ("crates/", r"S:\", r"X:\dev\yaat.wt\a\crates", r"..\src\x"),
    ] {
        let facts = on_s(prefix, folder, target);
        let route = decide(&heavy(&words(&["dotnet", "test", word])), &facts);
        assert_eq!(
            local_line(&route),
            Some(format!("gate: not routed: {word} is outside the worktree")),
            "{word:?} from {folder:?}: Windows stops `..` at the drive's root"
        );
        assert!(
            !facts.asked().contains(&"subst_target S".to_owned()),
            "the folder's spelling needs no lookup"
        );
    }
    let inside = routed(decide(
        &heavy(&words(&["dotnet", "test", r"..\src\x"])),
        &on_s("crates/", r"S:\crates", root),
    ));
    assert_eq!(inside.words, stamped(&["dotnet", "test", r"..\src\x"]), "a climb that stays on the drive");
    let real = routed(decide(
        &heavy(&words(&["dotnet", "test", r"..\..\yaat-server\x"])),
        &FakeFacts::with_siblings("crates/", &["yaat-server"], &["yaat-server"]),
    ));
    assert_eq!(
        real.words,
        stamped(&["dotnet", "test", r"..\..\yaat-server\x"]),
        "a folder on the root's real spelling climbs into the sibling"
    );
}

#[test]
fn remote_run_carries_the_leaf_and_each_sibling_root() {
    let command = words(&["dotnet", "test", "X:/dev/yaat.wt/yaat-server/S.csproj", "-p:Other=../../b/x"]);
    let facts = FakeFacts::with_siblings("src/", &["yaat-server", "b"], &["yaat-server", "b"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.leaf, "a");
    assert_eq!(run.siblings, [carried("yaat-server"), carried("b")]);
    assert_eq!(
        run.lines(),
        ["gate: routed with siblings: yaat-server (X:/dev/yaat.wt/yaat-server), b (X:/dev/yaat.wt/b)"]
    );
    assert_eq!(
        run.words,
        stamped(&["dotnet", "test", "../../yaat-server/S.csproj", "-p:Other=../../b/x"])
    );
    assert_eq!(run.fallback, command);
}

/// A gate at the root declaring `b`, `c` and `yaat-server`, all present, with the folder check giving `folders` for
/// some of their roots.
fn checked(folders: Vec<(String, Result<SiblingFolder, String>)>) -> FakeFacts {
    FakeFacts {
        folders,
        ..FakeFacts::with_siblings("", &["b", "c", "yaat-server"], &["b", "c", "yaat-server"])
    }
}

#[test]
fn a_refused_sibling_folder_keeps_the_run_local() {
    let refused = checked(vec![(
        sibling_root("c"),
        Ok(SiblingFolder::Refused("is a link or a junction".to_owned())),
    )]);
    let route = decide(&heavy(&words(&["dotnet", "test"])), &refused);
    assert_eq!(local_line(&route).as_deref(), Some("gate: not routed: sibling c is a link or a junction"));
    assert_eq!(
        *refused.presence_asked.borrow(),
        [sibling_root("b"), sibling_root("c"), sibling_root("yaat-server")],
        "each declared sibling is looked for once, as the worktree is opened"
    );
}

#[test]
fn a_sibling_folder_that_cannot_be_read_keeps_the_run_local_saying_what() {
    let unreadable = checked(vec![(
        sibling_root("c"),
        Err("cannot read the sibling folder X:/dev/yaat.wt/c: access denied\n(os error 5)".to_owned()),
    )]);
    let route = decide(&heavy(&words(&["dotnet", "test"])), &unreadable);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: cannot read the sibling folder X:/dev/yaat.wt/c: access denied (os error 5)"),
        "never routed with the second sibling dropped"
    );
    assert_eq!(
        *unreadable.presence_asked.borrow(),
        [sibling_root("b"), sibling_root("c"), sibling_root("yaat-server")],
        "each declared sibling is looked for once, as the worktree is opened"
    );
    let no_root = FakeFacts {
        root_id: Err("cannot read the worktree folder's id: access denied".to_owned()),
        ..checked(Vec::new())
    };
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test"])), &no_root)).as_deref(),
        Some("gate: not routed: cannot read the worktree folder's id: access denied")
    );
}

#[test]
fn a_single_repo_root_whose_id_cannot_be_read_stays_local() {
    let no_root = FakeFacts {
        root_id: Err("cannot read the worktree folder's id: access denied".to_owned()),
        ..FakeFacts::at_root()
    };
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test"])), &no_root)).as_deref(),
        Some("gate: not routed: cannot read the worktree folder's id: access denied"),
        "a run that declares no sibling still needs its root's id for the sync-back's lock"
    );
}

#[test]
fn a_sibling_folder_that_is_the_root_or_another_sibling_keeps_the_run_local() {
    let command = words(&["dotnet", "test"]);
    let same_as_root = checked(vec![(sibling_root("c"), Ok(SiblingFolder::Present(fake_id(ROOT))))]);
    assert_eq!(
        local_line(&decide(&heavy(&command), &same_as_root)).as_deref(),
        Some("gate: not routed: sibling c is the worktree's own folder")
    );
    let same_as_b = checked(vec![(
        sibling_root("yaat-server"),
        Ok(SiblingFolder::Present(fake_id(&sibling_root("b")))),
    )]);
    assert_eq!(
        local_line(&decide(&heavy(&command), &same_as_b)).as_deref(),
        Some("gate: not routed: sibling yaat-server is the same folder as sibling b")
    );
    let distinct = checked(Vec::new());
    let run = routed(decide(&heavy(&command), &distinct));
    assert_eq!(run.siblings, [carried("b"), carried("c"), carried("yaat-server")]);
}

/// The patterns `texts`, each parsed as `.gate/desktop.toml` declares it.
fn patterns(texts: &[&str]) -> Vec<Pattern> {
    texts.iter().map(|text| Pattern::parse(text).expect("a valid pattern")).collect()
}

/// The desktop declaration whose `patterns` are `locked` and whose `session` patterns are `session`.
fn declaration(locked: &[&str], session: &[&str]) -> DesktopDeclaration {
    hidden_declaration(locked, session, &[])
}

/// The desktop declaration whose `patterns` are `locked`, whose `session` patterns are `session` and whose `hidden`
/// patterns are `hidden`.
fn hidden_declaration(locked: &[&str], session: &[&str], hidden: &[&str]) -> DesktopDeclaration {
    DesktopDeclaration {
        patterns: patterns(locked),
        session: patterns(session),
        hidden: patterns(hidden),
    }
}

#[test]
fn a_hidden_pattern_wins_over_a_locked_or_session_pattern_the_command_also_matches() {
    let facts = session_facts(
        Some(r#"{"yaat": ["tool *"]}"#),
        Some(r#"{"yaat": ["tool x*", "tool s*"]}"#),
        hidden_declaration(&["tool *"], &["tool s*"], &["tool x*"]),
    );
    assert_eq!(
        routed(decide(&heavy(&words(&["tool", "x"])), &facts)).desktop,
        Some(DesktopMode::Hidden),
        "a command matching hidden and another key's pattern is a hidden run"
    );
    assert_eq!(routed(decide(&heavy(&words(&["tool", "y"])), &facts)).desktop, Some(DesktopMode::Locked));
    let session_only = session_facts(
        None,
        Some(r#"{"yaat": ["tool s*"]}"#),
        hidden_declaration(&[], &["tool s*"], &["tool x*"]),
    );
    assert_eq!(
        routed(decide(&heavy(&words(&["tool", "s"])), &session_only)).desktop,
        Some(DesktopMode::Session)
    );
}

#[test]
fn a_hidden_pattern_consented_by_either_desktop_key_gives_a_hidden_run() {
    let declared = || hidden_declaration(&[], &[], &["tool *"]);
    let by_session = session_facts(None, Some(r#"{"yaat": ["tool *"]}"#), declared());
    assert_eq!(
        routed(decide(&heavy(&words(&["tool", "x"])), &by_session)).desktop,
        Some(DesktopMode::Hidden)
    );
    let by_desktop = session_facts(Some(r#"{"yaat": ["tool *"]}"#), None, declared());
    assert_eq!(
        routed(decide(&heavy(&words(&["tool", "x"])), &by_desktop)).desktop,
        Some(DesktopMode::Hidden)
    );
}

#[test]
fn a_hidden_pattern_neither_desktop_key_lists_stays_here_naming_both_keys() {
    let facts = session_facts(
        Some(r#"{"yaat": ["tool x*"]}"#),
        Some(r#"{"yaat": ["TOOL *"]}"#),
        hidden_declaration(&[], &[], &["tool *"]),
    );
    assert_eq!(
        local_line(&decide(&heavy(&words(&["tool", "x"])), &facts)).as_deref(),
        Some("gate: not routed: desktop hidden pattern 'tool *' not allowed in remote.json desktop or desktopSession")
    );
    let unusable = session_facts(Some(r#"["tool *"]"#), None, hidden_declaration(&[], &[], &["tool *"]));
    assert_eq!(
        local_line(&decide(&heavy(&words(&["tool", "x"])), &unusable)).as_deref(),
        Some("gate: not routed: desktop hidden pattern 'tool *' not allowed in remote.json desktop or desktopSession: desktop must be a JSON object"),
        "a key that cannot be used says why"
    );
}

/// `inputs` given `--desktop hidden`.
fn hidden_run(inputs: Inputs<'_>) -> Inputs<'_> {
    Inputs {
        desktop_hidden: true,
        builder_only: false,
        ..inputs
    }
}

/// The refusal line of `--desktop hidden` on a command matching no `.gate/desktop.toml` pattern.
const HIDDEN_UNMATCHED: &str = "gate: --desktop hidden needs a command matching a pattern of .gate/desktop.toml";

#[test]
fn a_hidden_proof_run_of_a_consented_pattern_of_any_mode_routes_hidden() {
    let facts = session_facts(
        Some(r#"{"yaat": ["dotnet test*"]}"#),
        Some(r#"{"yaat": ["tool *"]}"#),
        declaration(&["dotnet test*"], &["tool *"]),
    );
    let locked = words(&["dotnet", "test"]);
    assert_eq!(routed(decide(&hidden_run(heavy(&locked)), &facts)).desktop, Some(DesktopMode::Hidden));
    let session = words(&["tool", "x"]);
    assert_eq!(routed(decide(&hidden_run(light(&session)), &facts)).desktop, Some(DesktopMode::Hidden));
    assert_eq!(
        routed(decide(&heavy(&locked), &facts)).desktop,
        Some(DesktopMode::Locked),
        "without it the mode stays"
    );
}

#[test]
fn a_hidden_run_matching_no_desktop_pattern_runs_here_saying_so() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    let route = decide(&hidden_run(heavy(&words(&["dotnet", "build"]))), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: --desktop hidden routes only a command matching a pattern of .gate/desktop.toml")
    );
}

/// The refusal line of a `--desktop hidden` run the decision would keep here for `why` before a desktop pattern
/// matched.
fn hidden_kept_here(why: &str) -> String {
    format!("gate: --desktop hidden cannot route this run: {why}")
}

/// A routing file consenting `dotnet test*` of `yaat`, which its `.gate/desktop.toml` declares.
fn hidden_consented() -> FakeFacts {
    desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"])
}

#[test]
fn a_hidden_run_under_an_unusable_routing_file_runs_here_saying_it_was_ignored() {
    let reason = Config::parse("{").expect_err("broken");
    let unusable = FakeFacts {
        config: Err(ConfigProblem {
            path: PathBuf::from(r"C:\gate\remote.json"),
            reason: reason.clone(),
        }),
        ..hidden_consented()
    };
    let expected = format!(r"gate: ignored C:\gate\remote.json: {reason}; running locally");
    assert_eq!(
        local_line(&decide(&hidden_run(heavy(&words(&["dotnet", "test"]))), &unusable)).as_deref(),
        Some(expected.as_str())
    );
}

#[test]
fn a_desktop_hidden_gate_under_a_local_parent_runs_here() {
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        local_parent: Some("freeze Godot"),
        ..hidden_run(heavy(&command))
    };
    assert_eq!(
        decide(&inputs, &hidden_consented()),
        Route::Local {
            reason: Some(LocalReason::LocalParent {
                reason: "freeze Godot".to_owned()
            })
        }
    );
}

#[test]
fn a_local_hidden_run_stays_here_as_a_plain_local_run_does_and_asks_nothing() {
    let command = words(&["dotnet", "test"]);
    let facts = hidden_consented();
    let local = |slot, parent| Inputs {
        slot,
        parent,
        local: true,
        ..hidden_run(heavy(&command))
    };
    let flagged = Route::Local {
        reason: Some(LocalReason::LocalFlag),
    };
    for slot in [Slot::Heavy, Slot::Light] {
        assert_eq!(decide(&local(slot, Nested::None), &facts), flagged, "{slot:?} under no parent");
        for parent in [Nested::Covering, Nested::Lent, Nested::BoxRun] {
            assert_eq!(decide(&local(slot, parent), &facts), SILENT, "{slot:?} under {parent:?}");
        }
    }
    for slot in [Slot::Critical, Slot::None] {
        assert_eq!(decide(&local(slot, Nested::None), &facts), SILENT, "{slot:?}");
    }
    assert!(facts.asked().is_empty(), "asked {:?}", facts.asked());
}

#[test]
fn a_local_hidden_run_under_a_local_parent_says_its_own_flag() {
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        local: true,
        local_parent: Some("freeze Godot"),
        ..hidden_run(heavy(&command))
    };
    assert_eq!(
        decide(&inputs, &hidden_consented()),
        Route::Local {
            reason: Some(LocalReason::LocalFlag)
        }
    );
}

#[test]
fn a_local_hidden_run_of_a_git_commit_is_never_a_commit_stage() {
    let command = words(&["git", "commit", "-m", "x"]);
    let facts = FakeFacts {
        commit_stage: true,
        ..FakeFacts::with_config(commits_config(r#"{"yaat": ["dotnet *"]}"#, ""))
    };
    let inputs = Inputs {
        local: true,
        ..hidden_run(heavy(&command))
    };
    assert_eq!(
        decide(&inputs, &facts),
        Route::Local {
            reason: Some(LocalReason::LocalFlag)
        }
    );
}

#[test]
fn a_hidden_run_no_routing_pattern_matches_runs_here_silently() {
    assert_eq!(decide(&hidden_run(heavy(&words(&["npm", "test"]))), &hidden_consented()), SILENT);
}

#[test]
fn a_hidden_run_its_local_file_keeps_runs_here_unpinned_and_is_refused_pinned() {
    let local = FakeFacts {
        local: Ok(patterns(&["dotnet test*"])),
        ..hidden_consented()
    };
    let test = words(&["dotnet", "test"]);
    let line = hidden_kept_here(".gate/local.toml keeps it here (dotnet test*)");
    assert_eq!(
        decide(&hidden_run(heavy(&test)), &local),
        Route::Local {
            reason: Some(LocalReason::DeclaredLocal {
                file: ".gate/local.toml".to_owned(),
                pattern: "dotnet test*".to_owned()
            })
        },
        "an unpinned run stays here, saying its local file keeps it here"
    );
    assert_eq!(
        refused(decide(&hidden_run(pinned_to(&test, "builder-1")), &local)).line(),
        line,
        "a pinned run is still refused, with that reason in its hidden refusal line"
    );
}

#[test]
fn a_hidden_run_of_a_git_command_runs_here_silently() {
    assert_eq!(decide(&hidden_run(heavy(&words(&["git", "status"]))), &hidden_consented()), SILENT);
}

#[test]
fn a_hidden_run_of_a_git_commit_is_never_a_commit_stage() {
    let facts = FakeFacts {
        commit_stage: true,
        ..FakeFacts::with_config(commits_config(r#"{"yaat": ["dotnet *"]}"#, ""))
    };
    assert_eq!(decide(&hidden_run(heavy(&words(&["git", "commit", "-m", "x"]))), &facts), SILENT);
}

#[test]
fn a_hidden_proof_run_sent_on_to_a_later_builder_keeps_its_proof_or_skips_it() {
    let build = words(&["dotnet", "build"]);
    let consented = builder_desktop_facts(r#"{"other": ["*"]}"#, TWO_WINDOWS, &["dotnet build*"], &[]);
    let run = routed(decide(&hidden_run(heavy(&build)), &consented));
    assert_eq!((run.builder.alias.as_str(), run.desktop), ("win-2", Some(DesktopMode::Hidden)));
    assert_eq!(later_aliases(&run), ["win-3"]);
    let later = later_run(&hidden_run(heavy(&build)), &consented, &run.later[0]).expect("the later builder is kept");
    assert_eq!(later.desktop, Some(DesktopMode::Hidden), "the later builder's run is hidden too");
    let undeclared = builder_desktop_facts(r#"{"other": ["*"]}"#, TWO_WINDOWS, &[], &[]);
    assert_eq!(
        later_run(&hidden_run(heavy(&build)), &undeclared, &run.later[0]).map(|run| run.desktop),
        Err(Some(
            "--desktop hidden needs a command matching a pattern of .gate/desktop.toml".to_owned()
        )),
        "a pattern that no longer matches never goes on as a run without the desktop"
    );
    let unconsented = FakeFacts {
        desktop: Ok(declaration(&["dotnet b*"], &[])),
        ..builder_desktop_facts(r#"{"other": ["*"]}"#, TWO_WINDOWS, &[], &[])
    };
    assert_eq!(
        later_run(&hidden_run(heavy(&build)), &unconsented, &run.later[0]).map(|run| run.desktop),
        Err(Some(
            "--desktop hidden needs the desktop pattern 'dotnet b*' allowed in remote.json".to_owned()
        ))
    );
}

#[test]
fn an_unpinned_hidden_run_picks_a_mac_and_goes_on_hidden() {
    let build = words(&["dotnet", "build"]);
    let mac_first = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    let run = routed(decide(&hidden_run(heavy(&build)), &mac_first));
    assert_eq!((run.builder.alias.as_str(), run.desktop), ("mac-1", Some(DesktopMode::Hidden)));
    assert_eq!(run.asked_desktop(), None);
    let later = later_run(&hidden_run(heavy(&build)), &mac_first, &run.later[0]).expect("host can be tried");
    assert_eq!((later.builder.alias.as_str(), later.desktop), ("builder-1", Some(DesktopMode::Hidden)));
    assert_eq!(later.asked_desktop(), Some(DesktopMode::Hidden));

    let windows_first = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}},
        {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}}]"#;
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, windows_first, &["dotnet build*"], &[]);
    let run = routed(decide(&hidden_run(heavy(&build)), &facts));
    assert_eq!((run.builder.alias.as_str(), run.desktop), ("win-2", Some(DesktopMode::Hidden)));
    assert_eq!(run.asked_desktop(), Some(DesktopMode::Hidden));
    assert_eq!(later_aliases(&run), ["mac-1", "builder-1"]);
    let mac = later_run(&hidden_run(heavy(&build)), &facts, &run.later[0]).expect("the Mac can be tried");
    assert_eq!((mac.builder.alias.as_str(), mac.desktop), ("mac-1", Some(DesktopMode::Hidden)));
    assert_eq!(mac.asked_desktop(), None);
}

#[test]
fn a_pinned_hidden_proof_run_routes_hidden_to_its_builder_or_is_refused() {
    let facts = builder_desktop_facts(r#"{"other": ["*"]}"#, TWO_WINDOWS, &["dotnet build*"], &[]);
    let run = routed(decide(&hidden_run(pinned_to(&words(&["dotnet", "build"]), "win-3")), &facts));
    assert_eq!((run.builder.alias.as_str(), run.desktop), ("win-3", Some(DesktopMode::Hidden)));
    assert_eq!(
        refused(decide(&hidden_run(pinned_to(&words(&["dotnet", "test"]), "win-3")), &facts)).line(),
        HIDDEN_UNMATCHED
    );
}

#[test]
fn a_hidden_run_whose_consent_key_cannot_be_used_runs_here_saying_why() {
    let facts = desktop_facts(Some(r#"["dotnet test*"]"#), &["dotnet test*"]);
    assert_eq!(
        local_line(&decide(&hidden_run(heavy(&words(&["dotnet", "test"]))), &facts)).as_deref(),
        Some("gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json: desktop must be a JSON object")
    );
}

#[test]
fn a_hidden_run_of_an_unconsented_pattern_runs_here_saying_so() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet build*"]}"#), &["dotnet test*"]);
    assert_eq!(
        local_line(&decide(&hidden_run(heavy(&words(&["dotnet", "test"]))), &facts)).as_deref(),
        Some("gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json")
    );
    let escaped = desktop_facts(None, &["dotnet test\t*"]);
    assert_eq!(
        local_line(&decide(&hidden_run(heavy(&words(&["dotnet", "test\tx"]))), &escaped)).as_deref(),
        Some(r"gate: not routed: desktop pattern 'dotnet test\t*' not allowed in remote.json")
    );
}

#[test]
fn a_hidden_run_under_a_covering_parent_runs_here_saying_so_and_in_a_box_run_silently() {
    let command = words(&["dotnet", "test"]);
    let covering_facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    let covering = Inputs {
        parent: Nested::Covering,
        ..hidden_run(heavy(&command))
    };
    assert_eq!(
        local_line(&decide(&covering, &covering_facts)).as_deref(),
        Some("gate: a desktop command runs on this PC because its parent gate runs here (desktop pattern 'dotnet test*')")
    );
    let box_facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    let in_box = Inputs {
        parent: Nested::BoxRun,
        ..hidden_run(heavy(&command))
    };
    assert_eq!(decide(&in_box, &box_facts), SILENT);
    assert!(box_facts.asked().is_empty(), "asked {:?}", box_facts.asked());
}

#[test]
fn a_hidden_run_with_a_required_sibling_absent_is_refused_with_its_line() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        present: Vec::new(),
        desktop: Ok(declaration(&["dotnet test*"], &[])),
        ..consenting(
            None,
            &["yaat-server"],
            r#", "requireSiblings": ["yaat"], "desktop": {"yaat": ["dotnet test*"]}"#,
        )
    };
    assert_eq!(
        refused(decide(&hidden_run(heavy(&command)), &facts)).line(),
        hidden_kept_here("required sibling yaat-server is not beside the worktree")
    );
}

#[test]
fn a_hidden_run_of_a_consented_desktop_pattern_with_siblings_not_allowed_is_still_refused() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        desktop: Ok(declaration(&["dotnet test*"], &[])),
        ..consenting(None, &["b"], r#", "desktop": {"yaat": ["dotnet test*"]}"#)
    };
    assert_eq!(
        refused(decide(&hidden_run(heavy(&command)), &facts)).line(),
        "gate: not routed: sibling b is not allowed in remote.json; a desktop run never runs here"
    );
}

#[test]
fn a_hidden_run_a_mac_is_picked_for_is_refused_for_a_reason_that_would_keep_it_here() {
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    let route = decide(&hidden_run(heavy(&words(&["dotnet", "build", "../other/x.csproj"]))), &facts);
    assert_eq!(route, desktop_refused("../other/x.csproj is outside the worktree"));
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: ../other/x.csproj is outside the worktree; a desktop run never runs here")
    );
}

#[test]
fn a_hidden_run_no_routing_pattern_matches_runs_here_even_with_a_consented_desktop_pattern() {
    let facts = FakeFacts {
        config: Ok(Some(
            Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["tool *"]}, "desktop": {"yaat": ["dotnet build*"]}}"#).expect("usable"),
        )),
        desktop: Ok(declaration(&["dotnet build*"], &[])),
        ..FakeFacts::at_root()
    };
    let route = decide(&hidden_run(heavy(&words(&["dotnet", "build"]))), &facts);
    assert_eq!(route, SILENT, "no routing pattern matched: the desktop file is not consulted");
    assert_eq!(facts.desktop_read.get(), 0, "the desktop file is never read");
}

#[test]
fn a_hidden_run_on_a_critical_or_no_slot_stays_here_silently_and_asks_nothing() {
    let command = words(&["dotnet", "test"]);
    for slot in [Slot::Critical, Slot::None] {
        let facts = hidden_consented();
        let inputs = Inputs {
            slot,
            ..hidden_run(heavy(&command))
        };
        assert_eq!(decide(&inputs, &facts), SILENT, "{slot:?}");
        assert!(facts.asked().is_empty(), "{slot:?} asked {:?}", facts.asked());
    }
}

#[test]
fn a_hidden_run_with_a_broken_desktop_file_runs_here_with_the_file_s_reason() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        desktop: Err("line 1, column 3:\r\n  bad\u{1b}[31m".to_owned()),
        ..hidden_consented()
    };
    let route = decide(&hidden_run(heavy(&command)), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some(r"gate: not routed: .gate/desktop.toml: line 1, column 3: bad\u{1b}[31m")
    );
    assert!(
        matches!(
            &route,
            Route::Local {
                reason: Some(LocalReason::DesktopFile { .. })
            }
        ),
        "{route:?}"
    );
}

#[test]
fn a_hidden_run_naming_a_file_in_another_worktree_runs_here_naming_cd() {
    let other = r"X:\dev\yaat.wt\rt-780";
    let script = format!(r"{other}\rt.ps1");
    let command = words(&["pwsh", "-NoProfile", "-File", &script, "test"]);
    let facts = with_rt_tree(other, "rt");
    let route = decide(&hidden_run(heavy(&command)), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some(format!("gate: not routed: the command works in {other}; run it with --cd {other}").as_str())
    );
    assert!(
        matches!(
            &route,
            Route::Local {
                reason: Some(LocalReason::OtherWorktree { .. })
            }
        ),
        "{route:?}"
    );
    assert_eq!(facts.desktop_read.get(), 0, "the desktop file is never read");
}

#[test]
fn a_hidden_run_whose_place_cannot_be_read_runs_here_saying_why() {
    let command = words(&["dotnet", "test"]);
    let facts = FakeFacts {
        place: Err("git could not be started:\r\n  access\n\n  denied".to_owned()),
        ..hidden_consented()
    };
    let route = decide(&hidden_run(heavy(&command)), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: git could not be started: access denied")
    );
    assert!(
        matches!(
            &route,
            Route::Local {
                reason: Some(LocalReason::Failed { .. })
            }
        ),
        "{route:?}"
    );
}

/// A gate at the root whose `.gate/desktop.toml` declares `declared`, under a routing file routing `dotnet *` and
/// `tool *` of `yaat` whose `desktop` value is `desktop` (no key at all for `None`).
fn desktop_facts(desktop: Option<&str>, declared: &[&str]) -> FakeFacts {
    session_facts(desktop, None, declaration(declared, &[]))
}

/// A gate at the root whose `.gate/desktop.toml` declares `declared`, under a routing file routing `dotnet *` and
/// `tool *` of `yaat` whose `desktop` value is `desktop` and whose `desktopSession` value is `session` (no key at all
/// for `None`).
fn session_facts(desktop: Option<&str>, session: Option<&str>, declared: DesktopDeclaration) -> FakeFacts {
    let key = desktop.map_or_else(String::new, |value| format!(r#", "desktop": {value}"#));
    let session_key = session.map_or_else(String::new, |value| format!(r#", "desktopSession": {value}"#));
    let config = Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {{"yaat": ["dotnet *", "tool *"]}}{key}{session_key}}}"#
    ))
    .expect("usable");
    FakeFacts {
        desktop: Ok(declared),
        ..FakeFacts::with_config(config)
    }
}

#[test]
fn a_command_matching_a_consented_desktop_pattern_asks_for_the_desktop() {
    let facts = desktop_facts(Some(r#"{"YAAT": ["dotnet build*", "dotnet test*"]}"#), &["dotnet test*", "dotnet build*"]);
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));
    assert_eq!(
        run.desktop,
        Some(DesktopMode::Locked),
        "the first declared pattern that matches is listed"
    );
    assert_eq!(run.pattern, "dotnet *", "the repos pattern still names the route");
    assert_eq!(facts.desktop_read.get(), 1);
}

#[test]
fn a_routed_command_matching_no_declared_pattern_routes_without_the_desktop() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    let run = routed(decide(&heavy(&words(&["tool", "x"])), &facts));
    assert_eq!(run.desktop, None);
}

#[test]
fn a_session_pattern_consented_by_desktop_session_gives_a_session_run() {
    let facts = session_facts(None, Some(r#"{"Yaat": ["tool *"]}"#), declaration(&["dotnet test*"], &["tool *"]));
    let run = routed(decide(&heavy(&words(&["tool", "x"])), &facts));
    assert_eq!(run.desktop, Some(DesktopMode::Session));
    assert_eq!(facts.desktop_read.get(), 1);
}

#[test]
fn a_session_pattern_consented_only_by_desktop_is_not_allowed() {
    let facts = session_facts(Some(r#"{"yaat": ["tool *"]}"#), None, declaration(&[], &["tool *"]));
    assert_eq!(
        local_line(&decide(&heavy(&words(&["tool", "x"])), &facts)).as_deref(),
        Some("gate: not routed: desktop session pattern 'tool *' not allowed in remote.json desktopSession"),
        "the line names the consent a session pattern lacks"
    );
    let facts = session_facts(Some(r#"{"yaat": ["tool *"]}"#), Some(r#"["tool *"]"#), declaration(&[], &["tool *"]));
    assert_eq!(
        local_line(&decide(&heavy(&words(&["tool", "x"])), &facts)).as_deref(),
        Some("gate: not routed: desktop session pattern 'tool *' not allowed in remote.json desktopSession: desktopSession must be a JSON object"),
        "an unusable desktopSession consents to no session pattern"
    );
}

#[test]
fn a_locked_pattern_consented_only_by_desktop_session_is_not_allowed() {
    let facts = session_facts(None, Some(r#"{"yaat": ["tool *"]}"#), declaration(&["tool *"], &[]));
    assert_eq!(
        local_line(&decide(&heavy(&words(&["tool", "x"])), &facts)).as_deref(),
        Some("gate: not routed: desktop pattern 'tool *' not allowed in remote.json")
    );
}

#[test]
fn a_locked_pattern_wins_over_a_session_pattern_the_command_also_matches() {
    let facts = session_facts(
        Some(r#"{"yaat": ["tool x*"]}"#),
        Some(r#"{"yaat": ["tool *"]}"#),
        declaration(&["tool x*"], &["tool *"]),
    );
    assert_eq!(routed(decide(&heavy(&words(&["tool", "x"])), &facts)).desktop, Some(DesktopMode::Locked));
    assert_eq!(routed(decide(&heavy(&words(&["tool", "y"])), &facts)).desktop, Some(DesktopMode::Session));
}

#[test]
fn a_command_matching_a_session_pattern_is_never_picked_by_a_macos_builder() {
    let command = words(&["dotnet", "build"]);
    let text = format!(
        r#"{{"host": "builder-1", "repos": {{"yaat": ["dotnet *"]}}, "builders": {MAC_BUILD},
            "desktopSession": {{"yaat": ["dotnet build*"]}}}}"#
    );
    let facts = FakeFacts {
        desktop: Ok(declaration(&[], &["dotnet build*"])),
        ..FakeFacts::with_config(Config::parse(&text).expect("usable"))
    };
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the pick goes on to host");
    assert_eq!(run.desktop, Some(DesktopMode::Session));
}

#[test]
fn a_declared_desktop_pattern_remote_json_does_not_list_keeps_its_commands_here() {
    for (case, desktop, line) in [
        (
            "no key",
            None,
            "gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json",
        ),
        (
            "no entry",
            Some(r#"{"other": ["dotnet test*"]}"#),
            "gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json",
        ),
        (
            "another case",
            Some(r#"{"yaat": ["Dotnet test*"]}"#),
            "gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json",
        ),
        (
            "another pattern",
            Some(r#"{"yaat": ["tool *"]}"#),
            "gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json",
        ),
        (
            "not an object",
            Some(r#"["dotnet test*"]"#),
            "gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json: desktop must be a JSON object",
        ),
        (
            "a bad entry",
            Some(r#"{"yaat": ["dotnet test*", 3]}"#),
            "gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json: desktop.\"yaat\"[1] is not a non-empty string",
        ),
    ] {
        let facts = desktop_facts(desktop, &["dotnet test*", "tool *"]);
        assert_eq!(
            local_line(&decide(&heavy(&words(&["dotnet", "test"])), &facts)).as_deref(),
            Some(line),
            "{case}"
        );
    }
    let facts = desktop_facts(Some(r#"{"yaat": ["tool *"]}"#), &["dotnet test*", "tool *"]);
    assert_eq!(
        routed(decide(&heavy(&words(&["tool", "x"])), &facts)).desktop,
        Some(DesktopMode::Locked),
        "an unlisted pattern stops only the commands it matches"
    );
    assert_eq!(routed(decide(&heavy(&words(&["dotnet", "build"])), &facts)).desktop, None);
}

#[test]
fn the_first_declared_pattern_that_matches_decides_even_when_a_later_one_is_allowed() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet *", "dotnet test*"]);
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test"])), &facts)).as_deref(),
        Some("gate: not routed: desktop pattern 'dotnet *' not allowed in remote.json")
    );
}

#[test]
fn a_not_allowed_desktop_pattern_is_said_before_a_word_outside_the_worktree() {
    let command = words(&["dotnet", "test", r"..\other\x.csproj"]);
    let undeclared = desktop_facts(None, &[]);
    assert_eq!(
        local_line(&decide(&heavy(&command), &undeclared)).as_deref(),
        Some(r"gate: not routed: ..\other\x.csproj is outside the worktree"),
        "the command alone names a path outside"
    );
    let declared = desktop_facts(None, &["dotnet test*"]);
    assert_eq!(
        local_line(&decide(&heavy(&command), &declared)).as_deref(),
        Some("gate: not routed: desktop pattern 'dotnet test*' not allowed in remote.json")
    );
}

#[test]
fn a_not_allowed_desktop_pattern_is_shown_escaped() {
    let facts = desktop_facts(None, &["dotnet test\u{1b}*"]);
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test\u{1b}x"])), &facts)).as_deref(),
        Some(r"gate: not routed: desktop pattern 'dotnet test\u{1b}*' not allowed in remote.json")
    );
}

#[test]
fn a_desktop_file_problem_keeps_every_routed_command_here() {
    for command in [&["dotnet", "test"][..], &["tool", "x"]] {
        let facts = FakeFacts {
            desktop: Err("line 1, column 3:\r\n  bad\u{1b}[31m".to_owned()),
            ..desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &[])
        };
        assert_eq!(
            local_line(&decide(&heavy(&words(command)), &facts)).as_deref(),
            Some(r"gate: not routed: .gate/desktop.toml: line 1, column 3: bad\u{1b}[31m"),
            "{command:?}"
        );
    }
}

/// A gate at the root whose `.gate/local.toml` declares `declared`, under the routing file [`desktop_facts`] writes
/// with no `desktop` key.
fn local_facts(declared: &[&str]) -> FakeFacts {
    FakeFacts {
        local: Ok(patterns(declared)),
        ..desktop_facts(None, &[])
    }
}

#[test]
fn a_command_matching_a_declared_local_pattern_runs_here_naming_the_first_that_matches() {
    let facts = local_facts(&["dotnet test*", "DOTNET *"]);
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test", "x"])), &facts)).as_deref(),
        Some("gate: not routed: .gate/local.toml keeps it here (dotnet test*)")
    );
    assert_eq!(
        local_line(&decide(&heavy(&words(&["Dotnet", "Build"])), &facts)).as_deref(),
        Some("gate: not routed: .gate/local.toml keeps it here (DOTNET *)"),
        "matched in any letter case, as the repo's patterns are"
    );
    assert_eq!(facts.local_read.get(), 2);
}

#[test]
fn a_routed_command_matching_no_declared_local_pattern_routes() {
    let facts = local_facts(&["dotnet test*"]);
    let run = routed(decide(&heavy(&words(&["tool", "x"])), &facts));
    assert_eq!(run.pattern, "tool *");
    assert_eq!(facts.local_read.get(), 1);
    let none = local_facts(&[]);
    assert_eq!(
        routed(decide(&heavy(&words(&["dotnet", "test"])), &none)).pattern,
        "dotnet *",
        "an empty list keeps nothing here"
    );
}

#[test]
fn a_declared_local_pattern_is_shown_escaped() {
    let facts = local_facts(&["dotnet test\u{1b}*"]);
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test\u{1b}x"])), &facts)).as_deref(),
        Some(r"gate: not routed: .gate/local.toml keeps it here (dotnet test\u{1b}*)")
    );
}

#[test]
fn a_local_file_problem_keeps_every_routed_command_here() {
    for command in [&["dotnet", "test"][..], &["tool", "x"]] {
        let facts = FakeFacts {
            local: Err("line 1, column 3:\r\n  bad\u{1b}[31m".to_owned()),
            ..local_facts(&[])
        };
        assert_eq!(
            local_line(&decide(&heavy(&words(command)), &facts)).as_deref(),
            Some(r"gate: not routed: .gate/local.toml: line 1, column 3: bad\u{1b}[31m"),
            "{command:?}"
        );
    }
}

#[test]
fn a_declared_local_pattern_wins_over_a_desktop_match_and_sibling_problems() {
    let line = Some("gate: not routed: .gate/local.toml keeps it here (dotnet test*)");
    let desktop = FakeFacts {
        local: Ok(patterns(&["dotnet test*"])),
        ..desktop_facts(None, &["dotnet test*"])
    };
    assert_eq!(local_line(&decide(&heavy(&words(&["dotnet", "test"])), &desktop)).as_deref(), line);
    assert_eq!(desktop.desktop_read.get(), 0, "the desktop file is never read");
    let broken = FakeFacts {
        siblings: Err("bad".to_owned()),
        ..local_facts(&["dotnet test*"])
    };
    assert_eq!(local_line(&decide(&heavy(&words(&["dotnet", "test"])), &broken)).as_deref(), line);
    let missing = FakeFacts {
        siblings: Ok(words(&["b"])),
        ..local_facts(&["dotnet test*"])
    };
    assert_eq!(local_line(&decide(&heavy(&words(&["dotnet", "test"])), &missing)).as_deref(), line);
    assert_eq!(
        *missing.presence_asked.borrow(),
        [sibling_root("b")],
        "the sibling is looked for once, as the worktree is opened"
    );
    let failing = FakeFacts {
        local: Err("bad".to_owned()),
        siblings: Err("worse".to_owned()),
        ..desktop_facts(None, &["dotnet test*"])
    };
    assert_eq!(
        local_line(&decide(&heavy(&words(&["dotnet", "test"])), &failing)).as_deref(),
        Some("gate: not routed: .gate/local.toml: bad")
    );
}

#[test]
fn a_command_the_repos_patterns_do_not_route_reads_no_local_file() {
    for local in [Ok(patterns(&["cargo *"])), Err("bad".to_owned())] {
        let facts = FakeFacts { local, ..local_facts(&[]) };
        assert_eq!(decide(&heavy(&words(&["cargo", "test"])), &facts), SILENT);
        assert_eq!(facts.local_read.get(), 0);
    }
}

#[test]
fn a_command_the_repos_patterns_do_not_route_reads_no_desktop_file() {
    for desktop in [Ok(declaration(&["cargo *"], &[])), Err("bad".to_owned())] {
        let facts = FakeFacts {
            desktop,
            ..desktop_facts(Some(r#"{"yaat": ["cargo *"]}"#), &[])
        };
        assert_eq!(decide(&heavy(&words(&["cargo", "test"])), &facts), SILENT);
        assert_eq!(facts.desktop_read.get(), 0);
    }
}

/// A routing file whose `host`, `builder-1`, lists the repos `host_repos`, with the `builders` entries `builders`.
pub(crate) fn with_builders(host_repos: &str, builders: &str) -> Config {
    Config::parse(&format!(r#"{{"host": "builder-1", "repos": {host_repos}, "builders": {builders}}}"#)).expect("usable")
}

/// The `builders` entry `mac-1`, a macOS builder, as a run goes to it.
fn mac_builder() -> Builder {
    Builder {
        alias: "mac-1".to_owned(),
        os: BuilderOs::Macos,
        root: Some("/Users/me/gate".to_owned()),
        slots: 1,
        id: Some("1f0efc62".to_owned()),
        data: None,
    }
}

/// The `builders` list of the one entry `mac-1`, running `yaat`'s `dotnet build` commands.
const MAC_BUILD: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["dotnet build*"]}}]"#;

#[test]
fn a_command_matching_a_builder_entry_s_pattern_routes_to_that_builder() {
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD);
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &FakeFacts::with_config(config)));
    assert_eq!(run.builder, mac_builder());
    assert_eq!(run.pattern, "dotnet build*");
}

#[test]
fn a_command_matching_only_the_top_level_patterns_routes_to_host_without_an_id() {
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD);
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &FakeFacts::with_config(config)));
    assert_eq!(run.builder, host_builder("builder-1", 1));
    assert_eq!(run.pattern, "dotnet *");
}

#[test]
fn the_first_builder_entry_in_file_order_wins_when_two_match() {
    let config = with_builders(
        r#"{"yaat": ["dotnet *"]}"#,
        r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["dotnet *"]}},
            {"host": "win-2", "os": "windows", "slots": 3, "repos": {"yaat": ["*"]}}]"#,
    );
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &FakeFacts::with_config(config.clone())));
    assert_eq!(run.builder, mac_builder());
    let run = routed(decide(&heavy(&words(&["cargo", "build"])), &FakeFacts::with_config(config)));
    assert_eq!(
        run.builder,
        Builder {
            alias: "win-2".to_owned(),
            os: BuilderOs::Windows,
            root: None,
            slots: 3,
            id: Some("084c286b".to_owned()),
            data: None,
        }
    );
}

#[test]
fn a_repo_named_only_in_a_builder_entry_routes_to_that_builder_alone() {
    let config = with_builders(r#"{"other": ["*"]}"#, MAC_BUILD);
    let facts = FakeFacts::with_config(config.clone());
    assert_eq!(routed(decide(&heavy(&words(&["dotnet", "build"])), &facts)).builder, mac_builder());
    let facts = FakeFacts::with_config(config.clone());
    assert_eq!(decide(&heavy(&words(&["dotnet", "test"])), &facts), SILENT);
    let facts = FakeFacts::with_config(config.clone());
    let place = facts.place().expect("the place reads").expect("there is a worktree");
    assert_eq!(
        target(&config, place, &facts),
        Err(None),
        "a warm-up goes to host, which does not list the repo"
    );
}

#[test]
fn a_warm_up_target_goes_to_host_even_when_a_builder_entry_lists_the_repo() {
    let config = with_builders(r#"{"yaat": ["dotnet test *"]}"#, MAC_BUILD);
    let facts = FakeFacts::with_config(config.clone());
    let place = facts.place().expect("the place reads").expect("there is a worktree");
    let warm = target(&config, place, &facts).expect("the worktree has a target");
    assert_eq!(warm.builder, host_builder("builder-1", 1));
}

/// The builders [`RemoteRun::later`] lists after the first pick, in try order, by alias.
pub(crate) fn later_aliases(run: &RemoteRun) -> Vec<&str> {
    run.later.iter().map(|later| later.alias.as_str()).collect()
}

#[test]
fn a_routed_command_lists_every_other_matching_builder_in_file_order_then_host() {
    let config = with_builders(
        r#"{"yaat": ["dotnet *"]}"#,
        r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["dotnet build*"]}},
            {"host": "win-2", "os": "windows", "slots": 3, "repos": {"yaat": ["cargo *", "dotnet build*"]}}]"#,
    );
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(config);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder, mac_builder());
    assert_eq!(later_aliases(&run), ["win-2", "builder-1"]);
    let patterns: Vec<String> = (0..2)
        .map(|at| later_of(&run, at, &command, &facts).expect("each candidate can be tried").pattern)
        .collect();
    assert_eq!(
        patterns,
        ["dotnet build*", "dotnet *"],
        "each candidate runs under the first pattern of its own list that matches"
    );
}

#[test]
fn a_builder_whose_patterns_do_not_match_is_not_a_later_candidate() {
    let config = with_builders(
        r#"{"yaat": ["dotnet *"]}"#,
        r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["cargo *"]}},
            {"host": "win-3", "os": "windows", "repos": {"yaat": ["dotnet build*"]}},
            {"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["cargo build*"]}}]"#,
    );
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &FakeFacts::with_config(config)));
    assert_eq!(run.builder.alias, "win-3", "the first entry whose patterns match");
    assert_eq!(later_aliases(&run), ["builder-1"], "only host's patterns match too");
}

#[test]
fn a_single_builder_route_has_no_later_candidates() {
    let facts = FakeFacts::with_config(routing_all());
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert!(run.later.is_empty(), "{:?}", later_aliases(&run));
}

/// Figures of a builder with `free_slots` left for the run, its learned `duration` and a work folder held.
pub(crate) fn figures(free_slots: u32, duration: Option<f64>) -> BuilderFigures {
    BuilderFigures {
        free_slots,
        duration,
        exact: duration.is_some(),
        holds_folder: true,
        cold_gap: None,
        runs: 0,
    }
}

/// Two Windows builders, `win-2` then `win-3`, each running every `yaat` command.
const TWO_WINDOWS: &str = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}},
    {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}}]"#;

#[test]
fn a_free_later_builder_is_picked_over_a_full_first_one() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        .with_figures("win-2", figures(0, None))
        .with_figures("win-3", figures(1, None));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "the free builder starts first");
    assert_eq!(later_aliases(&run), ["win-2"]);
}

#[test]
fn a_faster_later_builder_is_picked() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        .with_figures("win-2", figures(1, Some(300.0)))
        .with_figures("win-3", figures(1, Some(100.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "the faster builder finishes first");
}

#[test]
fn a_steered_off_best_builder_falls_to_the_next_best_score_not_the_next_in_file_order() {
    let builders = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet test*"]}},
        {"host": "win-3", "os": "windows", "repos": {"yaat": ["dotnet test*"]}}]"#;
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, builders, true)
        .with_figures("mac-1", figures(1, Some(60.0)))
        .with_figures("win-2", figures(0, Some(180.0)))
        .with_figures("win-3", figures(0, Some(90.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "the Windows-only test leaves the Mac for the next best score");
    assert_eq!(later_aliases(&run), ["mac-1", "win-2"], "the walk goes on in score order");
}

#[test]
fn the_later_candidates_follow_the_score_order() {
    let builders = r#"[{"host": "win-1", "os": "windows", "repos": {"yaat": ["*"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}},
        {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}}]"#;
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, builders))
        .with_figures("win-1", figures(0, Some(60.0)))
        .with_figures("win-2", figures(0, Some(30.0)))
        .with_figures("win-3", figures(1, None));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-3");
    assert_eq!(
        later_aliases(&run),
        ["builder-1", "win-2", "win-1"],
        "host ties with the pick and comes after it in file order; then the full ones, the shorter duration first"
    );
}

/// `mac-1`, a macOS builder running `yaat`'s `dotnet` commands and first for them, under a `host` running them too.
const MAC_FIRST: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}, "first": {"yaat": ["dotnet *"]}}]"#;

/// Figures of a builder holding no work folder, with `free_slots` left for the run and its learned `duration`.
fn cold_figures(free_slots: u32, duration: Option<f64>) -> BuilderFigures {
    BuilderFigures {
        holds_folder: false,
        ..figures(free_slots, duration)
    }
}

#[test]
fn a_free_first_builder_is_picked_over_a_warm_faster_one() {
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_FIRST))
        .with_figures("mac-1", cold_figures(1, Some(300.0)))
        .with_figures("builder-1", figures(1, Some(100.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "mac-1", "first and free beats 100 s warm against 600 s cold");
    assert_eq!(later_aliases(&run), ["builder-1"]);
    let balanced: Vec<&str> = run
        .balanced
        .as_ref()
        .expect("scored")
        .entries
        .iter()
        .map(|entry| entry.alias.as_str())
        .collect();
    assert_eq!(balanced, ["mac-1", "builder-1"], "the balanced value follows the same order");
}

#[test]
fn a_full_first_builder_loses_to_a_free_faster_one() {
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_FIRST))
        .with_figures("mac-1", figures(0, Some(100.0)))
        .with_figures("builder-1", figures(1, Some(100.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "builder-1", "a full first builder ranks after one with room");
    assert_eq!(later_aliases(&run), ["mac-1"]);
}

#[test]
fn a_full_slower_first_builder_loses_to_a_free_one() {
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_FIRST))
        .with_figures("mac-1", figures(0, Some(300.0)))
        .with_figures("builder-1", figures(1, Some(100.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(
        run.builder.alias, "builder-1",
        "a first builder with no free slot ranks after one with room"
    );
    assert_eq!(later_aliases(&run), ["mac-1"]);
}

#[test]
fn a_full_first_builder_with_the_best_score_gives_way_to_one_with_room() {
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_FIRST))
        .with_figures("mac-1", figures(0, Some(30.0)))
        .with_figures("builder-1", figures(1, Some(100.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "builder-1", "100 s with room against 30 s full");
    assert_eq!(later_aliases(&run), ["mac-1"]);
}

#[test]
fn with_no_figures_a_first_host_beats_an_earlier_builders_entry() {
    let config = with_builders(r#"{"yaat": ["dotnet *"]}, "first": {"yaat": ["dotnet build*"]}"#, MAC_BUILD);
    let facts = FakeFacts::with_config(config);
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "builder-1", "first beats file order");
    assert_eq!(later_aliases(&run), ["mac-1"]);
    assert!(run.balanced.is_none(), "nothing was scored");
}

#[test]
fn a_first_pattern_the_command_does_not_match_leaves_the_pick_as_it_was() {
    let config = with_builders(r#"{"yaat": ["dotnet *"]}, "first": {"yaat": ["cargo *"]}"#, MAC_BUILD);
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &FakeFacts::with_config(config)));
    assert_eq!(run.builder.alias, "mac-1", "file order, as without first");
    assert_eq!(later_aliases(&run), ["builder-1"]);
}

#[test]
fn a_first_pattern_on_a_builder_whose_repos_do_not_match_makes_it_no_candidate() {
    let config = with_builders(r#"{"yaat": ["cargo *"]}, "first": {"yaat": ["dotnet *"]}"#, MAC_BUILD);
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &FakeFacts::with_config(config)));
    assert_eq!(run.builder.alias, "mac-1");
    assert!(run.later.is_empty(), "host is no candidate: {:?}", later_aliases(&run));
}

#[test]
fn between_two_free_first_builders_the_score_decides() {
    let builders = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}, "first": {"yaat": ["dotnet *"]}},
        {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}, "first": {"yaat": ["dotnet *"]}}]"#;
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, builders))
        .with_figures("win-2", figures(1, Some(300.0)))
        .with_figures("win-3", figures(1, Some(100.0)))
        .with_figures("builder-1", figures(1, Some(50.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "the faster of the two first builders");
    assert_eq!(later_aliases(&run), ["win-2", "builder-1"], "the other first one, then the rest");
}

#[test]
fn a_single_matching_first_builder_is_the_same_single_pick() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, MAC_FIRST));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert!(run.later.is_empty(), "{:?}", later_aliases(&run));
    assert_eq!(facts.figures_asked.get(), 0, "one builder is not scored");
}

#[test]
fn a_pin_to_the_builder_that_is_not_first_stands() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_FIRST));
    let run = routed(decide(&pinned_to(&command, "builder-1"), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert!(run.later.is_empty(), "{:?}", later_aliases(&run));
}

#[test]
fn a_first_mac_is_still_steered_off_a_windows_only_test() {
    let builders = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}, "first": {"yaat": ["dotnet test*"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet test*"]}}]"#;
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, builders, true)
        .with_figures("mac-1", figures(1, Some(300.0)))
        .with_figures("win-2", figures(1, Some(60.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "tests/X"])), &facts));
    assert_eq!(
        run.builder.alias, "win-2",
        "the steer-off moves the Mac, ranked first only by first, off as before"
    );
    assert_eq!(later_aliases(&run), ["mac-1"]);
}

/// A macOS builder `mac-1`, then Windows builders `win-2` and `win-3`, each running `yaat`'s `dotnet` commands, under a
/// `host` that does not list `yaat`; `mac-1` scores best, `win-3` next and `win-2` last.
fn mac_best_win_3_next(builders_pattern: &str, windows_only: bool) -> FakeFacts {
    let builders = format!(
        r#"[{{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"yaat": ["{builders_pattern}"]}}}},
            {{"host": "win-2", "os": "windows", "repos": {{"yaat": ["{builders_pattern}"]}}}},
            {{"host": "win-3", "os": "windows", "repos": {{"yaat": ["{builders_pattern}"]}}}}]"#
    );
    windows_only_facts(r#"{"other": ["*"]}"#, &builders, windows_only)
        .with_figures("mac-1", figures(1, Some(60.0)))
        .with_figures("win-2", figures(0, Some(180.0)))
        .with_figures("win-3", figures(0, Some(90.0)))
}

#[test]
fn a_backslash_steered_off_best_builder_falls_to_the_next_best_score_not_the_next_in_file_order() {
    let facts = mac_best_win_3_next("dotnet *", false);
    let command = words(&["dotnet", "build", r"src\Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(
        run.builder.alias, "win-3",
        "the word the snapshot does not carry leaves the Mac for the next best score"
    );
    assert_eq!(run.words, stamped(&["dotnet", "build", r"src\Duel.sln"]));
    assert_eq!(later_aliases(&run), ["mac-1", "win-2"]);
    assert_eq!(facts.figures_asked.get(), 1, "the steer-off walks the one order");
}

#[test]
fn a_spared_builder_the_steer_off_picks_is_not_said_spared() {
    let builders = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}}]"#;
    let last_two = BuilderFigures {
        free_slots: 2,
        ..figures(1, Some(587.0))
    };
    let roomy = BuilderFigures {
        free_slots: 6,
        holds_folder: false,
        ..figures(1, Some(375.5))
    };
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, builders, false)
        .with_figures("mac-1", roomy)
        .with_figures("win-2", last_two);
    let run = routed(decide(&heavy(&words(&["dotnet", "build", r"src\Duel.sln"])), &facts));
    assert_eq!(run.builder.alias, "win-2", "the backslash word takes the Mac the spare moved up away");
    assert_eq!(
        run.balanced,
        Some(with_durations(vec![entry("win-2", 5870, 2, false), entry("mac-1", 7510, 6, true)])),
        "the pick is never said spared"
    );
}

/// Figures of a builder with six free slots, its learned `duration` and a work folder held.
pub(crate) fn roomy_figures(duration: Option<f64>) -> BuilderFigures {
    BuilderFigures {
        free_slots: 6,
        ..figures(1, duration)
    }
}

#[test]
fn a_trial_builder_is_picked_and_marked_in_the_balanced_value() {
    let builders = r#"[{"host": "win-1", "os": "windows", "repos": {"yaat": ["*"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}},
        {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}}]"#;
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, builders))
        .with_figures("win-1", roomy_figures(Some(10.0)))
        .with_figures("win-2", roomy_figures(Some(300.0)))
        .with_figures("win-3", roomy_figures(None));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "the builder without a duration goes first");
    assert_eq!(later_aliases(&run), ["win-1", "win-2"], "the others keep their order");
    let trial = BalancedEntry {
        trial: true,
        ..entry("win-3", 1550, 6, false)
    };
    assert_eq!(
        run.balanced,
        Some(with_durations(vec![trial, entry("win-1", 100, 6, false), entry("win-2", 3000, 6, false)])),
        "each keeps its own score, the trial's the median 155 s"
    );
}

#[test]
fn a_trial_builder_the_steer_off_takes_away_is_no_trial() {
    let builders = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}},
        {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}}]"#;
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, builders, false)
        .with_figures("mac-1", roomy_figures(None))
        .with_figures("win-2", roomy_figures(Some(587.0)));
    let plain = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(plain.builder.alias, "mac-1", "without the backslash word the Mac gets its trial");
    let run = routed(decide(&heavy(&words(&["dotnet", "build", r"src\Duel.sln"])), &facts));
    assert_eq!(run.builder.alias, "win-2", "the backslash word takes the trial's Mac away");
    assert_eq!(
        run.balanced,
        Some(with_durations(vec![entry("win-2", 5870, 6, false), entry("mac-1", 5870, 6, false)])),
        "no builder is said a trial"
    );
}

#[test]
fn a_light_gate_proven_faster_here_stays_here_with_a_trial_builder() {
    let facts = FakeFacts {
        local_p50: Some(9.0),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
    }
    .with_figures("win-2", roomy_figures(Some(14.0)))
    .with_figures("win-3", roomy_figures(None));
    let command = words(&["dotnet", "build"]);
    assert_eq!(
        decide(&light(&command), &facts),
        Route::Local {
            reason: Some(LocalReason::FasterHere {
                here_tenths: 90,
                builder: "win-3".to_owned(),
                there_tenths: 140,
            })
        }
    );
    assert_eq!(
        routed(decide(&heavy(&command), &facts)).builder.alias,
        "win-3",
        "a heavy gate goes on trial"
    );
}

#[test]
fn a_routed_run_with_two_capable_builders_asks_their_figures_once() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS));
    routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(facts.figures_asked.get(), 1);

    let facts = mac_best_win_3_next("dotnet test*", true);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "win-3");
    assert_eq!(facts.figures_asked.get(), 1, "the Windows-only steer-off walks the one order");
}

#[test]
fn a_single_capable_builder_is_not_scored() {
    // For a heavy run, or a light one with no local proof; a proven light run compares even one builder.
    let facts = FakeFacts::with_config(routing_all()).with_figures("builder-1", figures(1, Some(14.0)));
    assert_eq!(routed(decide(&heavy(&words(&["dotnet", "build"])), &facts)).builder.alias, "builder-1");
    assert_eq!(facts.figures_asked.get(), 0);
    assert_eq!(routed(decide(&light(&words(&["dotnet", "build"])), &facts)).builder.alias, "builder-1");
    assert_eq!(facts.figures_asked.get(), 0, "a light run without a local p50 is not scored either");
}

#[test]
fn a_command_no_builder_s_pattern_matches_asks_no_figures() {
    let builders = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["cargo *"]}},
        {"host": "win-3", "os": "windows", "repos": {"yaat": ["cargo *"]}}]"#;
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, builders));
    assert_eq!(decide(&heavy(&words(&["dotnet", "build"])), &facts), SILENT);
    assert_eq!(facts.figures_asked.get(), 0);
}

#[test]
fn a_run_the_local_file_keeps_here_asks_no_figures() {
    let facts = FakeFacts {
        local: Ok(patterns(&["dotnet build*"])),
        ..FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
    };
    let route = decide(&heavy(&words(&["dotnet", "build"])), &facts);
    assert!(
        matches!(
            &route,
            Route::Local {
                reason: Some(LocalReason::DeclaredLocal { .. })
            }
        ),
        "{:?}",
        local_line(&route)
    );
    assert_eq!(facts.figures_asked.get(), 0);
}

#[test]
fn a_run_pinned_with_builder_asks_no_figures() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        .with_figures("win-2", figures(0, None))
        .with_figures("win-3", figures(1, None));
    let command = words(&["dotnet", "build"]);
    let run = routed(decide(&pinned_to(&command, "win-2"), &facts));
    assert_eq!(run.builder.alias, "win-2", "the pin is not scored");
    assert_eq!(facts.figures_asked.get(), 0);
}

/// The entry [`RemoteRun::balanced`] holds for the builder `alias`, its score in `tenths` of a second.
fn entry(alias: &str, tenths: u64, free: u32, cold: bool) -> BalancedEntry {
    BalancedEntry {
        alias: alias.to_owned(),
        tenths,
        free,
        cold,
        spared: false,
        trial: false,
    }
}

/// The balanced value of `entries`, each score including a duration.
fn with_durations(entries: Vec<BalancedEntry>) -> Balanced {
    Balanced { entries, has_duration: true }
}

#[test]
fn the_balanced_value_lists_the_pick_then_the_others_in_rank_order() {
    let builders = r#"[{"host": "win-1", "os": "windows", "repos": {"yaat": ["*"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}},
        {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}}]"#;
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, builders))
        .with_figures("win-1", figures(1, Some(300.0)))
        .with_figures("win-2", figures(0, Some(100.0)))
        .with_figures("win-3", cold_figures(2, Some(100.0)));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "builder-1", "host scores the median 100 s of the others");
    assert_eq!(
        run.balanced,
        Some(with_durations(vec![
            entry("builder-1", 1000, 1, false),
            entry("win-3", 2000, 2, true),
            entry("win-1", 3000, 1, false),
            entry("win-2", 1000, 0, false),
        ])),
        "the full one last, its score without a wait"
    );
}

#[test]
fn a_balanced_value_marks_the_builder_spared_for_one_with_room() {
    let last_two = BuilderFigures {
        free_slots: 2,
        ..figures(1, Some(587.0))
    };
    let roomy = BuilderFigures {
        free_slots: 6,
        holds_folder: false,
        ..figures(1, Some(375.5))
    };
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        .with_figures("win-2", last_two)
        .with_figures("win-3", roomy);
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(
        run.builder.alias, "win-3",
        "751 s with room is within 1.5 times 587 s on win-2's last two slots"
    );
    let spared = BalancedEntry {
        spared: true,
        ..entry("win-2", 5870, 2, false)
    };
    assert_eq!(run.balanced, Some(with_durations(vec![entry("win-3", 7510, 6, true), spared])));
}

/// The standing [`RemoteRun::standings`] holds for the builder `alias`, scored from `figures`.
fn standing(alias: &str, first: bool, figures: BuilderFigures) -> Standing {
    Standing {
        alias: alias.to_owned(),
        figures,
        first,
    }
}

#[test]
fn a_run_keeps_the_figures_and_first_flags_of_every_builder_scored_and_the_trial() {
    let builders = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}, "first": {"yaat": ["dotnet *"]}},
        {"host": "win-3", "os": "windows", "repos": {"yaat": ["*"]}}]"#;
    let (full, unknown) = (figures(0, Some(300.0)), roomy_figures(None));
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, builders))
        .with_figures("win-2", full)
        .with_figures("win-3", unknown);
    let command = words(&["dotnet", "build"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(
        run.standings,
        Standings {
            builders: vec![standing("win-2", true, full), standing("win-3", false, unknown)],
            trial: Some("win-3".to_owned()),
        }
    );
    let trial = PassFigures {
        figures: unknown,
        first: false,
        trial: true,
    };
    assert_eq!(run.standings.of("win-3"), trial);
    assert_eq!(run.standings.of("mac-9"), PassFigures::ALIKE, "a builder not scored");
    let later = later_of(&run, 0, &command, &facts).expect("win-2 can be tried");
    assert_eq!(later.standings, Standings::default(), "a later candidate's run read no figures");
}

#[test]
fn a_steered_off_trial_is_no_trial_in_the_standings() {
    let builders = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}},
        {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}}]"#;
    let (mac, win) = (roomy_figures(None), roomy_figures(Some(587.0)));
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, builders, false)
        .with_figures("mac-1", mac)
        .with_figures("win-2", win);
    let run = routed(decide(&heavy(&words(&["dotnet", "build", r"src\Duel.sln"])), &facts));
    assert_eq!(
        run.standings,
        Standings {
            builders: vec![standing("win-2", false, win), standing("mac-1", false, mac)],
            trial: None,
        }
    );
}

#[test]
fn a_run_with_one_builder_or_no_figures_keeps_no_standings() {
    let one = FakeFacts {
        local_p50: Some(100.0),
        ..FakeFacts::with_config(routing_all())
    }
    .with_figures("builder-1", figures(1, Some(14.0)));
    let run = routed(decide(&light(&words(&["dotnet", "build"])), &one));
    assert_eq!(run.standings, Standings::default(), "one builder, its figures read for the local p50");
    let unread = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &unread));
    assert_eq!(run.standings, Standings::default(), "no figures read");
}

#[test]
fn a_balanced_value_without_any_duration_says_so_once() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        .with_figures("win-2", figures(0, None))
        .with_figures("win-3", figures(1, None));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(
        run.balanced,
        Some(Balanced {
            entries: vec![entry("win-3", 0, 1, false), entry("win-2", 0, 0, false)],
            has_duration: false,
        }),
        "each scores 0, the one with room ahead"
    );
}

#[test]
fn facts_that_read_no_figures_give_no_balanced_value() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-2", "file order decides");
    assert_eq!(later_aliases(&run), ["win-3"]);
    assert_eq!(facts.figures_asked.get(), 1);
    assert_eq!(run.balanced, None);
}

#[test]
fn a_single_capable_builder_gives_no_balanced_value() {
    let facts = FakeFacts::with_config(routing_all()).with_figures("builder-1", figures(1, None));
    let run = routed(decide(&heavy(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(run.balanced, None);
}

#[test]
fn a_pinned_run_gives_no_balanced_value() {
    let facts = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, TWO_WINDOWS))
        .with_figures("win-2", figures(0, None))
        .with_figures("win-3", figures(1, None));
    let run = routed(decide(&pinned_to(&words(&["dotnet", "build"]), "win-2"), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(run.balanced, None);
}

#[test]
fn a_filter_skipped_best_score_is_listed_after_the_pick() {
    let facts = mac_best_win_3_next("dotnet test*", true);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "win-3", "the Windows-only test leaves the Mac");
    assert_eq!(
        run.balanced,
        Some(with_durations(vec![
            entry("win-3", 900, 0, false),
            entry("mac-1", 600, 1, false),
            entry("win-2", 1800, 0, false),
        ])),
        "the real pick first, then the others in score order"
    );
}

#[test]
fn building_the_later_candidates_asks_no_fact() {
    let builders = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}},
        {"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["*"]}}]"#;
    let with = FakeFacts::with_config(with_builders(r#"{"yaat": ["*"]}"#, builders));
    let alone = FakeFacts::with_config(routing_all());
    let tool = words(&[r".\tool.exe"]);
    let run = routed(decide(&heavy(&tool), &with));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(later_aliases(&run), ["mac-1", "builder-1"], "both later builders are listed");
    assert_eq!(routed(decide(&heavy(&tool), &alone)).builder.alias, "builder-1");
    assert_eq!(with.asked(), alone.asked(), "the later candidates ask nothing");

    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["*"]}}]"#;
    let listed = |host_repos: &str, builders: Option<&str>| {
        let builders = builders.map_or_else(String::new, |builders| format!(r#", "builders": {builders}"#));
        Config::parse(&format!(
            r#"{{"host": "builder-1", "repos": {host_repos}, "sendBuild": ["yaat"]{builders}}}"#
        ))
        .expect("usable")
    };
    let with = FakeFacts::with_config(listed(r#"{"yaat": ["*"]}"#, Some(mac)));
    let alone = FakeFacts::with_config(listed("{}", Some(mac)));
    let command = words(&["dotnet", "test", "App.csproj", "-c", "Release", "--no-build"]);
    let run = routed(decide(&heavy(&command), &with));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(later_aliases(&run), ["builder-1"], "host may be tried next");
    assert_eq!(routed(decide(&heavy(&command), &alone)).builder.alias, "mac-1");
    assert_eq!(with.asked(), alone.asked(), "listing host asks no fact");
}

/// The run of the later candidate `at` of `run`, built for the command `command` as the first pick was.
fn later_of(run: &RemoteRun, at: usize, command: &[String], facts: &FakeFacts) -> Result<RemoteRun, Option<String>> {
    later_run(&heavy(command), facts, &run.later[at])
}

#[test]
fn a_windows_candidate_after_a_macos_pick_runs_the_path_word_with_backslashes() {
    let command = words(&["dotnet", "build", r"X:\dev\yaat.wt\a\src\Duel.sln"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD));
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder, mac_builder());
    assert_eq!(run.words, stamped(&["dotnet", "build", "src/Duel.sln"]));
    let host = later_of(&run, 0, &command, &facts).expect("host can be tried");
    assert_eq!(host.builder, host_builder("builder-1", 1));
    assert_eq!(host.words, stamped(&["dotnet", "build", r"src\Duel.sln"]));
    assert_eq!(host.outputs, ["**/bin/**", "**/.godot/mono/temp/bin/**"], "host's own outputs");
    assert_eq!(host.key, run.key, "the work folder is the worktree's");
}

#[test]
fn each_later_candidate_runs_under_its_own_pattern() {
    let config = with_builders(
        r#"{"yaat": ["dotnet *"]}"#,
        r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["dotnet build*"]}},
            {"host": "win-2", "os": "windows", "slots": 3, "repos": {"yaat": ["cargo *", "dotnet build*"]}}]"#,
    );
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(config);
    let run = routed(decide(&heavy(&command), &facts));
    let second = later_of(&run, 0, &command, &facts).expect("win-2 can be tried");
    assert_eq!((second.builder.alias.as_str(), second.pattern.as_str()), ("win-2", "dotnet build*"));
    let third = later_of(&run, 1, &command, &facts).expect("host can be tried");
    assert_eq!((third.builder.alias.as_str(), third.pattern.as_str()), ("builder-1", "dotnet *"));
}

#[test]
fn a_later_candidate_is_built_from_the_routing_file_as_it_reads_at_the_fallback() {
    let builders = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}}]"#;
    let command = words(&["dotnet", "build"]);
    let at_route = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, builders));
    let run = routed(decide(&heavy(&command), &at_route));
    assert_eq!(later_aliases(&run), ["win-2", "builder-1"]);

    let edited = r#"{"host": "builder-1", "slots": 4, "repos": {"yaat": ["dotnet build*"]},
        "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}}]}"#;
    let at_fallback = FakeFacts::with_config(Config::parse(edited).expect("usable"));
    assert!(
        matches!(later_of(&run, 0, &command, &at_fallback), Err(Some(_))),
        "win-2 is no longer listed, which is a reason, not a steer-off"
    );
    let host = later_of(&run, 1, &command, &at_fallback).expect("host can be tried");
    assert_eq!(host.builder, host_builder("builder-1", 4), "host as the routing file now reads");
    assert_eq!(host.pattern, "dotnet build*", "the pattern matched again from its fresh entry");
}

#[test]
fn a_later_candidate_the_local_file_now_keeps_here_is_skipped_with_its_reason() {
    let command = words(&["dotnet", "build"]);
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(config.clone())));
    assert_eq!(later_aliases(&run), ["builder-1"]);
    let now = FakeFacts {
        local: Ok(patterns(&["dotnet build*"])),
        ..FakeFacts::with_config(config)
    };
    let skipped = later_of(&run, 0, &command, &now);
    assert!(
        matches!(&skipped, Err(Some(why)) if why.starts_with(".gate/local.toml keeps it here")),
        "{skipped:?}"
    );
}

/// A heavy gate running `command`, pinned to the builder `host` with `--builder`.
fn pinned_to<'a>(command: &'a [String], host: &'a str) -> Inputs<'a> {
    Inputs {
        pin: Some(host),
        ..heavy(command)
    }
}

/// The refusal of a pinned decision, which must not route or run here.
fn refused(route: Route) -> PinRefusal {
    assert!(matches!(route, Route::Refused(_)), "expected a refused pin, got {route:?}");
    match route {
        Route::Refused(refusal) => refusal,
        Route::Local { .. } | Route::Routed(_) | Route::Stage(_) => unreachable!("asserted to be refused"),
    }
}

/// `mac-1` and `win-2`, both routed, under a `host` running `yaat`'s `dotnet` commands.
const MAC_AND_WIN: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["dotnet build*"]}},
    {"host": "win-2", "os": "windows", "slots": 3, "repos": {"yaat": ["cargo *", "dotnet build*"]}}]"#;

#[test]
fn a_pin_routes_to_the_named_builder_alone() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_AND_WIN));
    let run = routed(decide(&pinned_to(&command, "WIN-2"), &facts));
    assert_eq!(
        run.builder.alias, "win-2",
        "matched in any ASCII letter case, named as the file spells it"
    );
    assert!(run.later.is_empty(), "a pin has no next builder: {:?}", later_aliases(&run));
    assert_eq!(run.pattern, "dotnet build*", "the first pattern of the repo's routes that matches");
    let host = routed(decide(&pinned_to(&command, "builder-1"), &facts));
    assert_eq!(
        host.builder,
        host_builder("builder-1", 1),
        "host may be pinned too, ahead of the entries the pick prefers"
    );
    assert_eq!(host.later, []);
}

#[test]
fn a_pin_names_a_not_routed_builder() {
    let config = Config::parse(
        r#"{"host": "builder-1", "hosts": ["win-7"], "repos": {"yaat": ["dotnet *"]},
            "builders": [{"host": "mac-9", "os": "macos", "root": "/Users/t/gate", "routed": false}]}"#,
    )
    .expect("usable");
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(config.clone());
    assert_eq!(
        routed(decide(&heavy(&command), &facts)).builder.alias,
        "builder-1",
        "the pick never chooses a not-routed builder"
    );
    let run = routed(decide(&pinned_to(&command, "mac-9"), &FakeFacts::with_config(config.clone())));
    assert_eq!(
        (run.builder.alias.as_str(), run.builder.os, run.builder.root.as_deref()),
        ("mac-9", BuilderOs::Macos, Some("/Users/t/gate"))
    );
    assert_eq!(run.later, []);
    assert_eq!(run.pattern, "dotnet *");
    let hosts = routed(decide(&pinned_to(&command, "win-7"), &FakeFacts::with_config(config)));
    assert_eq!(
        hosts.builder,
        Builder {
            alias: "win-7".to_owned(),
            os: BuilderOs::Windows,
            root: None,
            slots: 1,
            id: Some("c1aaea5e".to_owned()),
            data: None,
        },
        "a hosts entry is a Windows builder with the default root and an id of its own, so it shares no pool with host"
    );
}

#[test]
fn a_pin_to_an_unlisted_host_is_refused() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_AND_WIN));
    let refusal = refused(decide(&pinned_to(&command, "nobody"), &facts));
    assert_eq!(refusal.line(), "gate: --builder nobody is not a builder remote.json lists");
    assert_eq!(facts.asked(), ["config"], "refused before git is asked");

    let none = FakeFacts {
        config: Ok(None),
        ..FakeFacts::at_root()
    };
    assert_eq!(
        refused(decide(&pinned_to(&command, "mac-1"), &none)).line(),
        "gate: --builder needs a usable remote.json: there is none"
    );
    let unusable = FakeFacts {
        config: Err(ConfigProblem {
            path: PathBuf::from(r"C:\l\gate\remote.json"),
            reason: "slots must be a whole number 1 to 16".to_owned(),
        }),
        ..FakeFacts::at_root()
    };
    assert_eq!(
        refused(decide(&pinned_to(&command, "mac-1"), &unusable)).line(),
        r"gate: --builder needs a usable remote.json: C:\l\gate\remote.json: slots must be a whole number 1 to 16"
    );
}

#[test]
fn a_pin_whose_command_the_repo_does_not_route_is_refused() {
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_AND_WIN));
    let npm = words(&["npm", "test"]);
    assert_eq!(
        refused(decide(&pinned_to(&npm, "win-2"), &facts)).line(),
        "gate: --builder win-2: this command is not one the repo routes (none of its patterns matches the command)"
    );
    let other = FakeFacts::with_config(with_builders(r#"{"other": ["*"]}"#, "[]"));
    assert_eq!(
        refused(decide(&pinned_to(&words(&["dotnet", "build"]), "builder-1"), &other)).line(),
        "gate: --builder builder-1: this command is not one the repo routes (neither builder-1 nor a routed builder lists repo yaat)"
    );
}

#[test]
fn a_pin_under_a_covering_parent_is_refused() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_AND_WIN));
    let covered = Inputs {
        parent: Nested::Covering,
        ..pinned_to(&command, "win-2")
    };
    let refusal = refused(decide(&covered, &facts));
    assert_eq!(refusal, PinRefusal::covered("win-2"));
    assert_eq!(
        refusal.line(),
        "gate: --builder win-2 cannot route this run: a parent gate's slot covers this gate"
    );
    let hidden = Inputs {
        parent: Nested::Covering,
        ..hidden_run(pinned_to(&command, "win-2"))
    };
    assert_eq!(
        refused(decide(&hidden, &facts)).line(),
        "gate: --builder win-2 cannot route this run: a parent gate's slot covers this gate",
        "--desktop hidden changes nothing for a pin under a covering parent"
    );
    assert!(facts.asked().is_empty(), "asked {:?}", facts.asked());
}

#[test]
fn a_pin_under_a_local_parent_is_refused() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_AND_WIN));
    let under_local = Inputs {
        local_parent: Some("freeze Godot"),
        ..pinned_to(&command, "win-2")
    };
    let refusal = refused(decide(&under_local, &facts));
    assert_eq!(
        refusal.line(),
        "gate: --builder win-2 cannot route this run: its parent gate runs --local"
    );
    assert!(facts.asked().is_empty(), "asked {:?}", facts.asked());
    let covered = Inputs {
        parent: Nested::Covering,
        ..under_local
    };
    assert_eq!(
        refused(decide(&covered, &facts)),
        PinRefusal::covered("win-2"),
        "the covered-parent refusal comes first"
    );
}

#[test]
fn a_pin_of_a_backslash_command_to_a_mac_is_refused() {
    let facts = FakeFacts {
        config: Ok(Some(with_builders(r#"{"yaat": ["*"]}"#, TWO_MACS))),
        ..FakeFacts::at("")
    };
    let command = words(&["dotnet", "test", "--filter", r"Name~Foo\.Bar"]);
    assert_eq!(
        refused(decide(&pinned_to(&command, "mac-1"), &facts)).line(),
        r"gate: --builder mac-1 cannot route this run: a word still holds a \, which a macOS builder reads another way"
    );
    let desktop = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    assert_eq!(
        refused(decide(&pinned_to(&words(&["dotnet", "build"]), "mac-1"), &desktop)).line(),
        "gate: --builder mac-1 cannot route this run: it asks for a desktop, which a macOS builder does not have"
    );
}

#[test]
fn a_pin_of_git_is_refused() {
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["*"]}"#, MAC_AND_WIN));
    for command in [words(&["git", "commit"]), words(&[r"C:\Program Files\Git\cmd\prek.exe", "run"])] {
        assert_eq!(
            refused(decide(&pinned_to(&command, "builder-1"), &facts)).line(),
            "gate: --builder builder-1 cannot route this run: git, a prek command that names no files, and an empty command never route",
            "{command:?}"
        );
    }
}

#[test]
fn a_pinned_prek_run_naming_its_files_in_a_git_hook_is_refused() {
    let config = Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "hooks": ["yaat"], "builders": {MAC_AND_WIN}}}"#
    ))
    .expect("usable");
    let facts = FakeFacts::with_config(config);
    let command = words(&["prek", "run", "--all-files"]);
    let hook = Inputs {
        git_hook: true,
        ..pinned_to(&command, "builder-1")
    };
    assert_eq!(
        refused(decide(&hook, &facts)).line(),
        "gate: --builder builder-1 cannot route this run: a prek inside a git hook never routes"
    );
}

/// A heavy gate running `command`, given `--os` for `os`.
fn on_os(command: &[String], os: BuilderOs) -> Inputs<'_> {
    Inputs {
        os: Some(os),
        ..heavy(command)
    }
}

/// The refusal line of a run given `--os macos` that cannot route, for `why`.
fn macos_refused(why: &str) -> String {
    format!("gate: --os macos cannot route this run: {why}")
}

/// Why a run given `--os macos` has no candidate.
const NO_MACOS: &str = "no macOS builder's patterns match it";

/// Where `dotnet build` goes under `config` when given `--os windows`, then `--os macos`: the builder and its later
/// candidates by alias, as [`goes_to`] writes them, else the refusal's line.
fn picks_by_os(config: &Config) -> [String; 2] {
    let command = words(&["dotnet", "build"]);
    [BuilderOs::Windows, BuilderOs::Macos].map(|os| match decide(&on_os(&command, os), &FakeFacts::with_config(config.clone())) {
        Route::Routed(run) => goes_to(&[&[run.builder.alias.as_str()], later_aliases(&run).as_slice()].concat()),
        route => refused(route).line(),
    })
}

/// The builders `aliases`, the pick first, as [`picks_by_os`] gives them.
fn goes_to(aliases: &[&str]) -> String {
    aliases.join(", then ")
}

/// The refusal of `--os macos` with no candidate, as [`picks_by_os`] gives it.
fn no_mac() -> String {
    macos_refused(NO_MACOS)
}

/// The refusal of `--os windows` with no candidate, as [`picks_by_os`] gives it.
fn no_windows() -> String {
    "gate: --os windows cannot route this run: no Windows builder's patterns match it".to_owned()
}

#[test]
fn os_row_a_with_only_the_main_host_windows_goes_there_and_macos_is_refused() {
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, "[]");
    assert_eq!(picks_by_os(&config), [goes_to(&["builder-1"]), no_mac()]);
}

#[test]
fn os_row_b_windows_goes_to_the_best_windows_builder_in_the_usual_order() {
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, TWO_WINDOWS);
    assert_eq!(picks_by_os(&config), [goes_to(&["win-2", "win-3", "builder-1"]), no_mac()]);

    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(config)
        .with_figures("win-2", figures(0, None))
        .with_figures("win-3", figures(1, None))
        .with_figures("builder-1", figures(0, None));
    let run = routed(decide(&on_os(&command, BuilderOs::Windows), &facts));
    assert_eq!(run.builder.alias, "win-3", "the free builder finishes first");
    assert_eq!(later_aliases(&run), ["win-2", "builder-1"], "the full ones follow in file order");
    assert!(run.balanced.is_some(), "scored as the ordinary pick is");

    let first = with_builders(r#"{"yaat": ["dotnet *"]}, "first": {"yaat": ["dotnet build*"]}"#, TWO_WINDOWS);
    assert_eq!(picks_by_os(&first)[0], goes_to(&["builder-1", "win-2", "win-3"]), "a first pattern leads");
}

#[test]
fn os_row_c_with_the_main_list_and_a_mac_each_os_goes_to_its_own() {
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD);
    assert_eq!(picks_by_os(&config), [goes_to(&["builder-1"]), goes_to(&["mac-1"])]);
}

#[test]
fn os_row_d_with_only_the_mac_listing_the_repo_windows_is_refused() {
    let config = with_builders(r#"{"other": ["*"]}"#, MAC_BUILD);
    assert_eq!(picks_by_os(&config), [no_windows(), goes_to(&["mac-1"])]);
}

#[test]
fn os_row_e_a_mac_that_does_not_list_the_repo_never_takes_the_main_list() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"other": ["*"]}}]"#;
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, mac);
    assert_eq!(picks_by_os(&config), [goes_to(&["builder-1"]), no_mac()]);
}

#[test]
fn os_row_f_a_mac_whose_own_patterns_miss_is_refused_though_the_main_list_matches() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["cargo *"]}}]"#;
    let config = with_builders(r#"{"yaat": ["dotnet *"]}"#, mac);
    assert_eq!(picks_by_os(&config), [goes_to(&["builder-1"]), no_mac()]);
}

#[test]
fn os_row_g_a_main_host_whose_patterns_miss_is_no_windows_candidate() {
    let config = with_builders(r#"{"yaat": ["cargo *"]}"#, MAC_BUILD);
    assert_eq!(picks_by_os(&config), [no_windows(), goes_to(&["mac-1"])]);
}

#[test]
fn os_row_i_a_not_routed_mac_and_a_hosts_entry_are_never_candidates() {
    let config = Config::parse(
        r#"{"host": "builder-1", "hosts": ["win-7"], "repos": {"yaat": ["dotnet *"]},
            "builders": [{"host": "mac-9", "os": "macos", "root": "/m", "routed": false, "repos": {"yaat": ["*"]}}]}"#,
    )
    .expect("usable");
    assert_eq!(picks_by_os(&config), [goes_to(&["builder-1"]), no_mac()]);
}

#[test]
fn os_row_j_the_second_mac_is_the_next_candidate_and_host_is_none() {
    let config = with_builders(r#"{"yaat": ["*"]}"#, TWO_MACS);
    assert_eq!(picks_by_os(&config), [goes_to(&["builder-1"]), goes_to(&["mac-1", "mac-2"])]);
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(config);
    let inputs = on_os(&command, BuilderOs::Macos);
    let run = routed(decide(&inputs, &facts));
    let second = later_run(&inputs, &facts, &run.later[0]).expect("mac-2 can be tried");
    assert_eq!(second.builder.alias, "mac-2");
}

#[test]
fn a_later_candidate_of_an_os_run_that_is_now_of_another_os_is_skipped() {
    let command = words(&["dotnet", "build"]);
    let inputs = on_os(&command, BuilderOs::Macos);
    let run = routed(decide(&inputs, &FakeFacts::with_config(with_builders(r#"{"yaat": ["*"]}"#, TWO_MACS))));
    let changed = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["*"]}},
        {"host": "mac-2", "os": "windows", "repos": {"yaat": ["*"]}}]"#;
    let now = FakeFacts::with_config(with_builders(r#"{"yaat": ["*"]}"#, changed));
    assert_eq!(
        later_run(&inputs, &now, &run.later[0]).map(|run| run.builder.alias),
        Err(Some("remote.json no longer lists it as a macOS builder for yaat".to_owned()))
    );
}

#[test]
fn a_later_mac_of_an_os_run_that_can_no_longer_run_it_is_skipped_saying_why() {
    let command = words(&["dotnet", "build", "tests/X"]);
    let inputs = on_os(&command, BuilderOs::Macos);
    let untouched = windows_change_facts(r#"{"other": ["*"]}"#, TWO_MACS, WindowsChange::Untouched);
    let run = routed(decide(&inputs, &untouched));
    let now = windows_change_facts(r#"{"other": ["*"]}"#, TWO_MACS, touched());
    assert_eq!(
        later_run(&inputs, &now, &run.later[0]).map(|run| run.builder.alias),
        Err(Some("the change touches tools/Hook/a.cs (.gate/windows.toml)".to_owned()))
    );
}

#[test]
fn an_os_run_no_mac_can_take_is_refused_saying_why() {
    let macos_line = |command: &[&str], facts: &FakeFacts| refused(decide(&on_os(&words(command), BuilderOs::Macos), facts)).line();
    let backslash = FakeFacts {
        config: Ok(Some(with_builders(r#"{"yaat": ["*"]}"#, TWO_MACS))),
        ..FakeFacts::at("")
    };
    assert_eq!(
        macos_line(&["dotnet", "test", "--filter", r"Name~Foo\.Bar"], &backslash),
        macos_refused(r"a word still holds a \, which a macOS builder reads another way")
    );
    let desktop = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    let no_desktop = macos_refused("it asks for a desktop, which a macOS builder does not have");
    assert_eq!(macos_line(&["dotnet", "build"], &desktop), no_desktop);
    let windows_only = windows_only_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST, true);
    assert_eq!(
        macos_line(&["dotnet", "test", "tests/X"], &windows_only),
        macos_refused("it may test a Windows-only project, which a macOS builder cannot run")
    );
    let change = windows_change_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_DOTNET, touched());
    assert_eq!(
        macos_line(&["dotnet", "build", "tests/X"], &change),
        macos_refused("the change touches tools/Hook/a.cs (.gate/windows.toml)")
    );
}

#[test]
fn an_os_run_the_decision_would_keep_here_is_refused_saying_why() {
    let test = words(&["dotnet", "test"]);
    let refusal = |command: &[String], facts: &FakeFacts| refused(decide(&on_os(command, BuilderOs::Windows), facts)).line();
    let line = |why: &str| format!("gate: --os windows cannot route this run: {why}");
    let local = FakeFacts {
        local: Ok(patterns(&["dotnet test*"])),
        ..FakeFacts::at_root()
    };
    assert_eq!(refusal(&test, &local), line(".gate/local.toml keeps it here (dotnet test*)"));
    let sibling = checked(vec![(
        sibling_root("c"),
        Ok(SiblingFolder::Refused("is a link or a junction".to_owned())),
    )]);
    assert_eq!(refusal(&test, &sibling), line("sibling c is a link or a junction"));
    let desktop = desktop_facts(None, &["dotnet test*"]);
    assert_eq!(
        refusal(&test, &desktop),
        line("desktop pattern 'dotnet test*' not allowed in remote.json")
    );
    let outside = words(&["dotnet", "test", r"..\other\x.csproj"]);
    assert_eq!(
        refusal(&outside, &FakeFacts::at_root()),
        line(r"..\other\x.csproj is outside the worktree")
    );
    let input = words(&["dotnet", "test", r".tmp\probe", "-p:Extra=.tmp/x.props"]);
    assert_eq!(refusal(&input, &probe_of(past_bytes())), line(&past_cap("65 MiB in 2 files")));
    let nowhere = FakeFacts {
        place: Ok(None),
        ..FakeFacts::at_root()
    };
    assert_eq!(refusal(&test, &nowhere), line("the gate's folder is in no git worktree"));
    for git in [words(&["git", "commit"]), words(&["prek", "run"]), Vec::new()] {
        let facts = FakeFacts {
            commit_stage: true,
            ..FakeFacts::with_config(commits_config(r#"{"yaat": ["*"]}"#, ""))
        };
        assert_eq!(
            refusal(&git, &facts),
            line("git, a prek command that names no files, and an empty command never route"),
            "{git:?}, never a commit's stage"
        );
    }
}

#[test]
fn an_os_run_in_a_git_hook_is_refused_as_a_pin_is_or_routes_with_consent() {
    let in_hook = |command: &[String], facts: &FakeFacts| {
        decide(
            &Inputs {
                git_hook: true,
                ..on_os(command, BuilderOs::Windows)
            },
            facts,
        )
    };
    let test = words(&["dotnet", "test"]);
    assert_eq!(
        refused(in_hook(&test, &hooks_facts(Some(r#"["other"]"#)))).line(),
        "gate: --os windows cannot route this run: a gate started in a git hook routes only for a repo remote.json's hooks names"
    );
    assert_eq!(routed(in_hook(&test, &hooks_facts(Some(r#"["yaat"]"#)))).builder.alias, "builder-1");
    assert_eq!(
        refused(in_hook(&words(&["prek", "run", "--all-files"]), &hooks_facts(Some(r#"["yaat"]"#)))).line(),
        "gate: --os windows cannot route this run: a prek inside a git hook never routes"
    );
}

#[test]
fn an_os_run_that_may_not_route_at_all_is_refused_before_anything_is_read() {
    let command = words(&["dotnet", "build"]);
    let base = on_os(&command, BuilderOs::Macos);
    let slot = "only a heavy or light run routes, and this one is --slot";
    let covered = "a parent gate's slot covers this gate";
    let cases = [
        (Inputs { slot: Slot::None, ..base }, format!("{slot} none")),
        (Inputs { local: true, ..base }, "--local keeps it here".to_owned()),
        (
            Inputs {
                local_parent: Some("freeze Godot"),
                ..base
            },
            "its parent gate runs --local".to_owned(),
        ),
        (
            Inputs {
                parent: Nested::Covering,
                ..base
            },
            covered.to_owned(),
        ),
        (
            Inputs {
                parent: Nested::BoxRun,
                ..base
            },
            covered.to_owned(),
        ),
    ];
    for (inputs, why) in cases {
        let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["*"]}"#, TWO_MACS));
        assert_eq!(refused(decide(&inputs, &facts)).line(), macos_refused(&why));
        assert!(facts.asked().is_empty(), "asked {:?}", facts.asked());
    }
    assert_eq!(PinRefusal::os_covered(BuilderOs::Macos).line(), macos_refused(covered));
}

#[test]
fn an_os_run_without_a_usable_routing_file_is_refused() {
    let command = words(&["dotnet", "build"]);
    let none = FakeFacts {
        config: Ok(None),
        ..FakeFacts::at_root()
    };
    assert_eq!(
        refused(decide(&on_os(&command, BuilderOs::Macos), &none)).line(),
        "gate: --os needs a usable remote.json: there is none"
    );
}

#[test]
fn a_light_os_run_is_never_kept_faster_here() {
    let facts = faster_desktop_facts(&["dotnet test*"]);
    let command = words(&["dotnet", "build"]);
    let inputs = Inputs {
        slot: Slot::Light,
        ..on_os(&command, BuilderOs::Windows)
    };
    assert_eq!(routed(decide(&inputs, &facts)).builder.alias, "win-2");
    assert_eq!(facts.local_p50_asked.get(), 0, "it asks no local p50");
}

#[test]
fn an_os_run_of_a_no_build_test_whose_last_build_ran_here_routes_without_the_pc_s_build() {
    let command = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build"]);
    for (os, builder) in [(BuilderOs::Macos, "mac-1"), (BuilderOs::Windows, "win-2")] {
        let facts = FakeFacts {
            built_here: Some("one".to_owned()),
            ..FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_THEN_WINDOWS_TEST))
        };
        let run = routed(decide(&on_os(&command, os), &facts));
        assert_eq!(run.builder.alias, builder);
        assert_eq!(run.send, None, "the PC's build is never sent");
        assert!(!run.words.iter().any(|word| word == "--no-build"), "{:?}", run.words);
        if os == BuilderOs::Windows {
            let host = later_run(&on_os(&command, os), &facts, &run.later[0]).expect("host can be tried");
            assert_eq!((host.builder.alias.as_str(), host.send), ("builder-1", None), "nor to the next builder");
        }
        assert_eq!(facts.built_here_asked.get(), 0, "the record is never asked");
    }
}

#[test]
fn a_hidden_os_run_routes_hidden_to_a_windows_builder_or_is_refused() {
    let facts = builder_desktop_facts(r#"{"other": ["*"]}"#, TWO_WINDOWS, &["dotnet build*"], &[]);
    let run = routed(decide(&hidden_run(on_os(&words(&["dotnet", "build"]), BuilderOs::Windows)), &facts));
    assert_eq!((run.builder.alias.as_str(), run.desktop), ("win-2", Some(DesktopMode::Hidden)));
    assert_eq!(
        refused(decide(&hidden_run(on_os(&words(&["dotnet", "test"]), BuilderOs::Windows)), &facts)).line(),
        HIDDEN_UNMATCHED
    );
}

#[test]
fn a_hidden_run_goes_to_a_mac_that_lists_it_asking_for_no_desktop() {
    let command = words(&["dotnet", "build"]);
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    let by_os = routed(decide(&hidden_run(on_os(&command, BuilderOs::Macos)), &facts));
    assert_eq!((by_os.builder.alias.as_str(), by_os.desktop), ("mac-1", Some(DesktopMode::Hidden)));
    assert_eq!(by_os.asked_desktop(), None);
    let pinned = routed(decide(&hidden_run(pinned_to(&command, "mac-1")), &facts));
    assert_eq!((pinned.builder.alias.as_str(), pinned.desktop), ("mac-1", Some(DesktopMode::Hidden)));
    assert_eq!(pinned.asked_desktop(), None);
}

#[test]
fn an_os_run_is_told_what_its_candidates_patterns_were_asked() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, "[]"));
    refused(decide(&on_os(&command, BuilderOs::Macos), &facts));
    assert_eq!(*facts.matched_against.borrow(), Some(("dotnet build".to_owned(), false)));
}

#[test]
fn without_a_pin_the_choice_is_unchanged() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_AND_WIN));
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder, mac_builder());
    assert_eq!(later_aliases(&run), ["win-2", "builder-1"]);
    assert_eq!(run.pattern, "dotnet build*");
}

/// A not-routed `mac-9` whose own entry runs `yaat`'s `dotnet build` commands, under a `host` whose `repos` is
/// `host_repos`.
fn trial_mac(host_repos: &str) -> Config {
    with_builders(
        host_repos,
        r#"[{"host": "mac-9", "os": "macos", "root": "/Users/t/gate", "routed": false, "repos": {"yaat": ["dotnet build*"]}}]"#,
    )
}

#[test]
fn a_pin_to_a_not_routed_builder_uses_its_own_repos_patterns() {
    let build = words(&["dotnet", "build"]);
    let test = words(&["dotnet", "test"]);
    let alone = trial_mac(r#"{"other": ["*"]}"#);
    let run = routed(decide(&pinned_to(&build, "mac-9"), &FakeFacts::with_config(alone.clone())));
    assert_eq!(
        (run.builder.alias.as_str(), run.pattern.as_str()),
        ("mac-9", "dotnet build*"),
        "a repo only the trial builder's own entry lists"
    );
    assert_eq!(run.later, []);
    assert_eq!(
        refused(decide(&pinned_to(&test, "mac-9"), &FakeFacts::with_config(alone.clone()))).line(),
        "gate: --builder mac-9: this command is not one the repo routes (none of its patterns matches the command)"
    );
    assert!(
        matches!(decide(&heavy(&build), &FakeFacts::with_config(alone)), Route::Local { reason: None }),
        "the pick never sends a run to it"
    );

    let beside_host = trial_mac(r#"{"yaat": ["dotnet *"]}"#);
    assert_eq!(
        routed(decide(&pinned_to(&build, "mac-9"), &FakeFacts::with_config(beside_host.clone()))).pattern,
        "dotnet build*",
        "its own pattern, not host's first match"
    );
    let run = routed(decide(&pinned_to(&test, "mac-9"), &FakeFacts::with_config(beside_host)));
    assert_eq!(
        (run.builder.alias.as_str(), run.pattern.as_str()),
        ("mac-9", "dotnet *"),
        "host's pattern stands in when none of its own matches"
    );
}

#[test]
fn a_pin_to_a_builder_whose_entry_lacks_the_repo_uses_the_first_routed_match() {
    let build = words(&["dotnet", "build"]);
    let config = with_builders(
        r#"{"yaat": ["dotnet *"]}"#,
        r#"[{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["dotnet build*"]}},
            {"host": "win-9", "os": "windows", "routed": false, "repos": {"other": ["*"]}}]"#,
    );
    let run = routed(decide(&pinned_to(&build, "win-9"), &FakeFacts::with_config(config)));
    assert_eq!(
        (run.builder.alias.as_str(), run.pattern.as_str()),
        ("win-9", "dotnet build*"),
        "the first match across the routes, mac-1's"
    );
    assert_eq!(run.later, []);
    let unlisted = with_builders(
        r#"{"other": ["*"]}"#,
        r#"[{"host": "win-9", "os": "windows", "routed": false, "repos": {"other": ["*"]}}]"#,
    );
    assert_eq!(
        refused(decide(&pinned_to(&build, "win-9"), &FakeFacts::with_config(unlisted))).line(),
        "gate: --builder win-9: this command is not one the repo routes (neither win-9 nor a routed builder lists repo yaat)"
    );
}

#[test]
fn a_pin_borrows_another_routed_entry_s_pattern_and_never_a_not_routed_one_s() {
    let npm = words(&["npm", "test"]);
    let routed_lender = with_builders(
        r#"{"other": ["*"]}"#,
        r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["cargo *"]}},
            {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["npm *"]}}]"#,
    );
    let run = routed(decide(&pinned_to(&npm, "win-2"), &FakeFacts::with_config(routed_lender)));
    assert_eq!((run.builder.alias.as_str(), run.pattern.as_str()), ("win-2", "npm *"));
    let trial_lender = with_builders(
        r#"{"other": ["*"]}"#,
        r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["cargo *"]}},
            {"host": "mac-9", "os": "macos", "root": "/m", "routed": false, "repos": {"yaat": ["npm *"]}}]"#,
    );
    assert_eq!(
        refused(decide(&pinned_to(&npm, "win-2"), &FakeFacts::with_config(trial_lender))).line(),
        "gate: --builder win-2: this command is not one the repo routes (none of its patterns matches the command)"
    );
}

#[test]
fn a_pin_that_borrows_a_pattern_keeps_the_pinned_builder_s_outputs() {
    let windows = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["cargo *"]}, "outputs": {"yaat": ["entry/**"]}}]"#;
    let config = Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {{"yaat": ["npm *"]}}, "outputs": {{"yaat": ["top/**"]}}, "builders": {windows}}}"#
    ))
    .expect("usable");
    let run = routed(decide(&pinned_to(&words(&["npm", "test"]), "win-2"), &FakeFacts::with_config(config)));
    assert_eq!((run.builder.alias.as_str(), run.pattern.as_str()), ("win-2", "npm *"));
    assert_eq!(run.outputs, ["entry/**"]);
}

#[test]
fn a_pin_with_an_empty_own_list_uses_the_repo_s_other_routes() {
    let config = with_builders(
        r#"{"yaat": ["dotnet *"]}"#,
        r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": [], "other": ["*"]}}]"#,
    );
    let run = routed(decide(&pinned_to(&words(&["dotnet", "build"]), "win-2"), &FakeFacts::with_config(config)));
    assert_eq!((run.builder.alias.as_str(), run.pattern.as_str()), ("win-2", "dotnet *"));
}

/// Two `builders` entries, `mac-1` and `mac-2`, both macOS, running every `yaat` command, under a `host` that does too.
const TWO_MACS: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["*"]}},
    {"host": "mac-2", "os": "macos", "root": "/n", "repos": {"yaat": ["*"]}}]"#;

#[test]
fn a_second_mac_keeps_the_slash_words_and_is_left_out_after_a_backslash_steer_off() {
    let facts = FakeFacts {
        config: Ok(Some(with_builders(r#"{"yaat": ["*"]}"#, TWO_MACS))),
        snapshot: words(&["src/Duel.sln"]),
        ..FakeFacts::at("")
    };
    let command = words(&["dotnet", "build", r"src\Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(later_aliases(&run), ["mac-2", "builder-1"]);
    let second = later_of(&run, 0, &command, &facts).expect("mac-2 can be tried");
    assert_eq!(second.builder.alias, "mac-2");
    assert_eq!(second.words, run.words, "the slash words are the same on every Mac");

    let command = words(&["dotnet", "test", "--filter", r"Name~Foo\.Bar"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the backslash word steers the pick off both Macs");
    assert_eq!(later_aliases(&run), ["mac-1", "mac-2"]);
    assert_eq!(
        later_of(&run, 0, &command, &facts),
        Err(None),
        "mac-1 is steered off again, saying nothing"
    );
    assert_eq!(later_of(&run, 1, &command, &facts), Err(None), "and so is mac-2");
}

#[test]
fn a_mac_candidate_is_left_out_of_a_desktop_command() {
    let command = words(&["dotnet", "build"]);
    let mac_last = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}},
        {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}}]"#;
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, mac_last, &["dotnet build*"], &[]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(later_aliases(&run), ["mac-1", "builder-1"]);
    assert_eq!(later_of(&run, 0, &command, &facts), Err(None), "a Mac has no desktop, which says nothing");
    let host = later_of(&run, 1, &command, &facts).expect("host can be tried");
    assert_eq!(host.desktop, Some(DesktopMode::Locked));
}

#[test]
fn a_macos_pick_s_path_map_ends_its_box_tree_in_one_slash_while_host_s_keeps_the_backslash() {
    let key = work_folder_key(ROOT);
    let mac_tree = format!("/Users/b/gate-remote/work/{key}/");
    let trees = |tree: &str| FakeFacts {
        given_trees: Some(vec![(tree.to_owned(), r"X:\dev\yaat.wt\a\".to_owned())]),
        ..FakeFacts::with_config(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD))
    };
    let mac = routed(decide(&heavy(&words(&["dotnet", "build"])), &trees(&mac_tree)));
    assert_eq!(mac.builder, mac_builder());
    assert_eq!(
        mac.words.last().map(String::as_str),
        Some(format!(r"-p:PathMap=/Users/b/gate-remote/work/{key}/=X:\dev\yaat.wt\a").as_str())
    );

    let host = routed(decide(&heavy(&words(&["dotnet", "test"])), &trees(&box_tree(None))));
    assert_eq!(host.builder, host_builder("builder-1", 1));
    assert_eq!(host.words.last(), Some(&path_map()), "host's word is unchanged");
}

#[test]
fn a_macos_pick_writes_a_worktree_path_with_slashes_while_host_keeps_the_backslashes() {
    let command = words(&["dotnet", "build", r"X:\dev\yaat.wt\a\src\Duel.sln"]);
    let mac = with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(mac)));
    assert_eq!(run.words, stamped(&["dotnet", "build", "src/Duel.sln"]));
    assert_eq!(run.fallback, command, "the fallback runs here as given");

    let elsewhere = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["cargo *"]}}]"#;
    let host = with_builders(r#"{"yaat": ["dotnet *"]}"#, elsewhere);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(host)));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(run.words, stamped(&["dotnet", "build", r"src\Duel.sln"]));
}

#[test]
fn a_macos_pick_below_the_root_climbs_with_slashes() {
    let command = words(&["dotnet", "build", r"X:\dev\yaat.wt\a\lib\x.csproj", r"X:\dev\yaat.wt\a\src\"]);
    let facts = FakeFacts {
        config: Ok(Some(with_builders(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD))),
        ..FakeFacts::at("src/")
    };
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.words, stamped(&["dotnet", "build", "../lib/x.csproj", "."]));
    assert_eq!(run.subfolder, "src");
}

#[test]
fn a_builder_entry_s_outputs_are_its_own_and_a_macos_entry_without_them_brings_none_back() {
    let command = words(&["dotnet", "build"]);
    let top = r#"{"yaat": ["*"]}, "outputs": {"yaat": ["top/**"]}"#;
    let mac = with_builders(top, MAC_BUILD);
    assert_eq!(
        routed(decide(&heavy(&command), &FakeFacts::with_config(mac))).outputs,
        Vec::<String>::new()
    );

    let own = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["*"]}, "outputs": {"Yaat": ["bin/**"]}}]"#;
    let mac = with_builders(top, own);
    assert_eq!(routed(decide(&heavy(&command), &FakeFacts::with_config(mac))).outputs, ["bin/**"]);

    let windows = with_builders(top, r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}}]"#);
    let run = routed(decide(&heavy(&command), &FakeFacts::with_config(windows.clone())));
    assert_eq!(
        run.outputs,
        ["**/bin/**", "**/.godot/mono/temp/bin/**"],
        "the top-level outputs are host's alone"
    );
    let run = routed(decide(&heavy(&words(&["cargo", "build"])), &FakeFacts::with_config(windows)));
    assert_eq!(run.outputs, ["target/*/*.exe", "target/*/*.dll", "target/*/*.pdb"]);
}

#[test]
fn a_send_build_repo_s_no_build_test_picked_by_a_macos_builder_has_no_send_plan_and_drops_no_build() {
    let file = |mac_patterns: &str| {
        let text = format!(
            r#"{{"host": "builder-1", "repos": {{"yaat": ["dotnet *"]}}, "sendBuild": ["yaat"],
                "builders": [{{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"yaat": {mac_patterns}}}}}]}}"#
        );
        FakeFacts::with_config(Config::parse(&text).expect("usable"))
    };
    let command = words(&["dotnet", "test", "App.csproj", "-c", "Release", "--no-build"]);
    let run = routed(decide(&heavy(&command), &file(r#"["dotnet test*"]"#)));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.send, None, "the Mac builds the project itself");
    assert!(run.dropped_no_build);
    assert_eq!(run.words, ["dotnet", "test", "App.csproj", "-c", "Release", stamp().as_str()]);

    let run = routed(decide(&heavy(&command), &file(r#"["cargo *"]"#)));
    assert_eq!(run.builder.alias, "builder-1");
    assert!(run.send.is_some(), "host still gets the send plan");
}

/// A gate at the root whose `.gate/desktop.toml` declares `declared` and whose `.gate/local.toml` declares `local`,
/// under a routing file whose `host` lists `yaat` as `host_repos` says, allowing the desktop pattern `dotnet build*` and
/// `dotnet build src\Duel.sln`, with the `builders` entries `builders`.
fn builder_desktop_facts(host_repos: &str, builders: &str, declared: &[&str], local: &[&str]) -> FakeFacts {
    let text = format!(
        r#"{{"host": "builder-1", "repos": {host_repos}, "builders": {builders},
            "desktop": {{"yaat": ["dotnet build*", "dotnet build src\\Duel.sln"]}}}}"#
    );
    FakeFacts {
        desktop: Ok(declaration(declared, &[])),
        local: Ok(patterns(local)),
        ..FakeFacts::with_config(Config::parse(&text).expect("usable"))
    }
}

#[test]
fn a_command_matching_a_desktop_pattern_is_never_picked_by_a_macos_builder() {
    let command = words(&["dotnet", "build"]);
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the pick goes on to host");
    assert_eq!(run.desktop, Some(DesktopMode::Locked));
    assert_eq!(facts.desktop_read.get(), 1, "the desktop file is read once");

    let mac_then_windows = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet build*"]}}]"#;
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, mac_then_windows, &["dotnet build*"], &[]);
    assert_eq!(
        routed(decide(&heavy(&command), &facts)).builder.alias,
        "win-2",
        "the next entry that is no macOS one"
    );

    let facts = builder_desktop_facts(r#"{"other": ["*"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    assert_eq!(
        decide(&heavy(&command), &facts),
        desktop_refused(NO_DESKTOP_BUILDER),
        "no other builder runs it"
    );

    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &["dotnet test*"], &[]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1", "a command no desktop pattern matches stays on the Mac");
    assert_eq!(run.desktop, None);
    assert_eq!(facts.desktop_read.get(), 1, "the desktop file is read once");
}

#[test]
fn a_command_of_a_hidden_pattern_without_the_option_is_never_picked_by_a_mac() {
    let command = words(&["dotnet", "build"]);
    let facts = FakeFacts {
        desktop: Ok(hidden_declaration(&[], &[], &["dotnet build*"])),
        ..builder_desktop_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_DOTNET, &[], &[])
    };
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!((run.builder.alias.as_str(), run.desktop), ("win-2", Some(DesktopMode::Hidden)));
    assert_eq!(
        refused(decide(&on_os(&command, BuilderOs::Macos), &facts)).line(),
        macos_refused("it asks for a desktop, which a macOS builder does not have")
    );
}

/// Why a desktop run with no builder left once the macOS ones are steered off is refused.
const NO_DESKTOP_BUILDER: &str = "no builder remote.json lists can run a desktop run (a macOS builder has no desktop)";

/// The refusal of a desktop run the decision would keep here for `why`.
fn desktop_refused(why: &str) -> Route {
    Route::Refused(PinRefusal::DesktopNotHere { why: why.to_owned() })
}

/// `base` under the routing file `{"host": "builder-1", <rest>, "desktop": {"yaat": ["dotnet *"]}}`, its
/// `.gate/desktop.toml` declaring `declared`.
fn desktop_run_facts(rest: &str, declared: &[&str], base: FakeFacts) -> FakeFacts {
    let text = format!(r#"{{"host": "builder-1", {rest}, "desktop": {{"yaat": ["dotnet *"]}}}}"#);
    FakeFacts {
        config: Ok(Some(Config::parse(&text).expect("usable"))),
        desktop: Ok(declaration(declared, &[])),
        ..base
    }
}

/// The facts of [`a_light_gate_proven_faster_here_stays_here_and_says_why`], its `.gate/desktop.toml` declaring
/// `declared` and the routing file consenting `dotnet *`.
fn faster_desktop_facts(declared: &[&str]) -> FakeFacts {
    let base = FakeFacts {
        local_p50: Some(9.0),
        ..FakeFacts::at_root()
    };
    let rest = format!(r#""repos": {{"other": ["*"]}}, "builders": {TWO_WINDOWS}"#);
    desktop_run_facts(&rest, declared, base)
        .with_figures("win-2", figures(1, Some(14.0)))
        .with_figures("win-3", figures(1, Some(20.0)))
}

#[test]
fn a_light_desktop_run_proven_faster_here_still_routes() {
    let facts = faster_desktop_facts(&["dotnet *"]);
    let run = routed(decide(&light(&words(&["dotnet", "build"])), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(run.desktop, Some(DesktopMode::Locked));
    assert_eq!(facts.local_p50_asked.get(), 0, "a desktop run asks no local p50");
}

#[test]
fn a_declared_local_pattern_keeps_a_consented_desktop_command_here() {
    let facts = FakeFacts {
        local: Ok(patterns(&["dotnet test*"])),
        ..desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"])
    };
    let route = decide(&heavy(&words(&["dotnet", "test"])), &facts);
    assert_eq!(
        route,
        Route::Local {
            reason: Some(LocalReason::DeclaredLocal {
                file: ".gate/local.toml".to_owned(),
                pattern: "dotnet test*".to_owned(),
            })
        }
    );
}

#[test]
fn a_lock_run_is_never_kept_faster_here() {
    let facts = faster_desktop_facts(&["dotnet test*"]);
    let command = words(&["dotnet", "build"]);
    let inputs = Inputs {
        builder_only: true,
        ..light(&command)
    };
    let run = routed(decide(&inputs, &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(run.desktop, None, "no desktop pattern matched");
    assert_eq!(facts.local_p50_asked.get(), 0, "a --lock run asks no local p50");
}

#[test]
fn a_light_run_no_desktop_pattern_matches_proven_faster_here_still_stays_here() {
    let facts = faster_desktop_facts(&["dotnet test*"]);
    assert_eq!(
        local_line(&decide(&light(&words(&["dotnet", "build"])), &facts)).as_deref(),
        Some("gate: not routed: faster here: about 9 s here, win-2 about 14 s")
    );
}

#[test]
fn a_desktop_run_whose_only_candidates_are_macos_builders_is_refused() {
    let facts = builder_desktop_facts(r#"{"other": ["*"]}"#, MAC_BUILD, &["dotnet build*"], &[]);
    let route = decide(&heavy(&words(&["dotnet", "build"])), &facts);
    assert_eq!(route, desktop_refused(NO_DESKTOP_BUILDER));
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: no builder remote.json lists can run a desktop run (a macOS builder has no desktop); a desktop run never runs here")
    );
}

#[test]
fn a_desktop_run_with_a_siblings_problem_is_refused() {
    let base = FakeFacts {
        siblings: Err("bad".to_owned()),
        ..FakeFacts::at_root()
    };
    let facts = desktop_run_facts(r#""repos": {"yaat": ["dotnet *"]}"#, &["dotnet *"], base);
    assert_eq!(
        decide(&heavy(&words(&["dotnet", "test"])), &facts),
        desktop_refused(".gate/siblings.toml: bad")
    );
}

#[test]
fn a_desktop_run_naming_a_path_outside_the_worktree_is_refused() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    let route = decide(&heavy(&words(&["dotnet", "test", r"..\other\x.csproj"])), &facts);
    assert_eq!(route, desktop_refused(r"..\other\x.csproj is outside the worktree"));
    assert_eq!(
        local_line(&route).as_deref(),
        Some(r"gate: not routed: ..\other\x.csproj is outside the worktree; a desktop run never runs here")
    );
}

#[test]
fn a_desktop_run_whose_folder_holds_nothing_the_snapshot_sends_is_refused() {
    let base = FakeFacts {
        sends: Ok(FolderSends::Nothing),
        ..FakeFacts::at("src/empty/")
    };
    let facts = desktop_run_facts(r#""repos": {"yaat": ["dotnet *"]}"#, &["dotnet *"], base);
    assert_eq!(
        decide(&heavy(&words(&["dotnet", "test"])), &facts),
        desktop_refused("src/empty holds nothing the snapshot sends")
    );
}

#[test]
fn a_desktop_run_whose_folder_is_gitignored_is_refused() {
    let base = FakeFacts {
        sends: Ok(FolderSends::Ignored),
        ..FakeFacts::at("src/ignored/")
    };
    let facts = desktop_run_facts(r#""repos": {"yaat": ["dotnet *"]}"#, &["dotnet *"], base);
    assert_eq!(
        decide(&heavy(&words(&["dotnet", "test"])), &facts),
        desktop_refused("src/ignored is gitignored, so the snapshot does not send it")
    );
}

#[test]
fn a_desktop_run_naming_a_gitignored_input_it_cannot_carry_is_refused() {
    let facts = desktop_run_facts(r#""repos": {"yaat": ["*"]}"#, &["dotnet *"], probe_of(past_bytes()));
    let command = words(&["dotnet", "test", r".tmp\probe", "-p:Extra=.tmp/x.props"]);
    assert_eq!(decide(&heavy(&command), &facts), desktop_refused(&past_cap("65 MiB in 2 files")));
}

#[test]
fn a_desktop_run_built_here_whose_send_cannot_be_made_is_refused() {
    let base = FakeFacts {
        built_here: Some("one".to_owned()),
        ..FakeFacts::at_root()
    };
    let facts = desktop_run_facts(r#""repos": {"yaat": ["dotnet *"]}, "sendBuild": []"#, &["dotnet *"], base);
    let command = words(&["dotnet", "test", "One/One.csproj", "-c", "Release", "--no-build", "-o", "out"]);
    assert_eq!(
        decide(&heavy(&command), &facts),
        desktop_refused("the last build of one ran here; --no-build kept")
    );
}

#[test]
fn local_on_a_desktop_command_still_keeps_it_here() {
    let facts = desktop_facts(Some(r#"{"yaat": ["dotnet test*"]}"#), &["dotnet test*"]);
    let command = words(&["dotnet", "test"]);
    let inputs = Inputs {
        local: true,
        ..heavy(&command)
    };
    assert_eq!(
        decide(&inputs, &facts),
        Route::Local {
            reason: Some(LocalReason::LocalFlag)
        }
    );
}

#[test]
fn on_a_macos_pick_a_local_pattern_written_with_backslashes_still_matches() {
    let command = words(&["dotnet", "build", r"X:\dev\yaat.wt\a\src\Duel.sln"]);
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &[], &[r"dotnet build src\Duel.sln"]);
    let route = decide(&heavy(&command), &facts);
    assert!(
        matches!(&route, Route::Local { reason: Some(LocalReason::DeclaredLocal { pattern, .. }) } if pattern == r"dotnet build src\Duel.sln"),
        "{:?}",
        local_line(&route)
    );
}

#[test]
fn on_a_macos_pick_a_desktop_pattern_written_with_backslashes_still_matches() {
    let command = words(&["dotnet", "build", r"X:\dev\yaat.wt\a\src\Duel.sln"]);
    let facts = builder_desktop_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_BUILD, &[r"dotnet build src\Duel.sln"], &[]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.desktop, Some(DesktopMode::Locked));
    assert_eq!(run.builder.alias, "builder-1", "the desktop command leaves the Mac");
    assert_eq!(run.words, stamped(&["dotnet", "build", r"src\Duel.sln"]));
}

/// A macOS builder `mac-1`, then a Windows builder `win-2`, each running `yaat`'s `dotnet test` commands.
const MAC_THEN_WINDOWS_TEST: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}},
    {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet test*"]}}]"#;

/// A gate at the root whose `dotnet test` test projects are Windows-only when `windows_only`, under a routing file whose
/// `host` lists `yaat` as `host_repos` says, with the `builders` entries `builders`.
pub(crate) fn windows_only_facts(host_repos: &str, builders: &str, windows_only: bool) -> FakeFacts {
    FakeFacts {
        windows_only,
        ..FakeFacts::with_config(with_builders(host_repos, builders))
    }
}

#[test]
fn a_macos_pick_of_a_windows_only_test_goes_on_to_the_next_builder_that_is_no_macos_one() {
    for verb in ["test", "TEST"] {
        let command = words(&["dotnet", verb, "tests/X"]);
        let facts = windows_only_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST, true);
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.builder.alias, "win-2", "the Windows-only test leaves the Mac");
        assert_eq!(facts.windows_only_asked.get(), 1, "the projects are read once");
    }
}

#[test]
fn a_macos_pick_of_a_windows_only_test_no_other_builder_runs_stays_here() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}}]"#;
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, mac, true);
    assert_eq!(decide(&heavy(&words(&["dotnet", "test", "tests/X"])), &facts), SILENT);
}

#[test]
fn a_macos_pick_of_a_test_not_windows_only_stays_on_the_mac_unless_its_words_cannot_be_read() {
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST, false);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(facts.windows_only_asked.get(), 1);

    let facts = windows_only_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST, false);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "@args.rsp"])), &facts));
    assert_eq!(
        run.builder.alias, "win-2",
        "a response file's words cannot be read, so the test leaves the Mac"
    );
    assert_eq!(facts.windows_only_asked.get(), 0, "nothing is read for it");
}

#[test]
fn a_build_or_a_pick_of_no_macos_builder_never_asks_whether_a_test_is_windows_only() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}}]"#;
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, mac, true);
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "mac-1", "a build is no test");
    assert_eq!(facts.windows_only_asked.get(), 0);

    let windows = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet test*"]}}]"#;
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, windows, true);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(facts.windows_only_asked.get(), 0, "a Windows builder runs it without reading");
}

#[test]
fn a_macos_later_candidate_of_a_windows_only_test_is_skipped_silently() {
    let command = words(&["dotnet", "test", "tests/X"]);
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}}]"#;
    let facts = windows_only_facts(r#"{"yaat": ["dotnet test*"]}"#, mac, true);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the pick leaves the Mac");
    assert_eq!(later_aliases(&run), ["mac-1"]);
    assert!(
        matches!(later_of(&run, 0, &command, &facts), Err(None)),
        "host turned the run away, and the Mac is still no run for it"
    );

    let windows_then_mac = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet test*"]}},
        {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}}]"#;
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, windows_then_mac, true);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert!(matches!(later_of(&run, 0, &command, &facts), Err(None)), "the Mac is never tried for it");
}

#[test]
fn a_pin_to_a_macos_builder_of_a_windows_only_test_is_refused() {
    let facts = windows_only_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST, true);
    assert_eq!(
        refused(decide(&pinned_to(&words(&["dotnet", "test", "tests/X"]), "mac-1"), &facts)).line(),
        "gate: --builder mac-1 cannot route this run: it may test a Windows-only project, which a macOS builder cannot run"
    );
}

#[test]
fn a_borrowed_pattern_is_still_steered_off_a_macos_builder() {
    let mac = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["cargo *"]}}]"#;
    let facts = windows_only_facts(r#"{"yaat": ["dotnet test*"]}"#, mac, true);
    assert_eq!(
        refused(decide(&pinned_to(&words(&["dotnet", "test", "tests/X"]), "mac-1"), &facts)).line(),
        "gate: --builder mac-1 cannot route this run: it may test a Windows-only project, which a macOS builder cannot run"
    );
}

#[test]
fn a_light_gate_compares_with_the_builder_left_after_the_macos_steer_off() {
    let facts = FakeFacts {
        local_p50: Some(9.0),
        ..windows_only_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_TEST, true)
    }
    .with_figures("mac-1", figures(1, Some(10.0)))
    .with_figures("win-2", figures(1, Some(60.0)));
    let route = decide(&light(&words(&["dotnet", "test", "tests/X"])), &facts);
    assert_eq!(
        route,
        Route::Local {
            reason: Some(LocalReason::FasterHere {
                here_tenths: 90,
                builder: "win-2".to_owned(),
                there_tenths: 600,
            })
        },
        "the Mac cannot run the Windows-only test, so its 10 s is no finish to compare with"
    );
    assert_eq!(facts.windows_only_asked.get(), 1, "the steer-off ran before the compare");
}

/// A macOS builder `mac-1`, then a Windows builder `win-2`, each running `yaat`'s `dotnet` commands.
const MAC_THEN_WINDOWS_DOTNET: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}},
    {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}}]"#;

/// A macOS builder `mac-1` alone, running `yaat`'s `dotnet` commands.
const MAC_DOTNET: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet *"]}}]"#;

/// The change touching `tools/Hook/a.cs`, one of `.gate/windows.toml`'s paths.
fn touched() -> WindowsChange {
    WindowsChange::Touched {
        path: "tools/Hook/a.cs".to_owned(),
    }
}

/// A change whose touch of `.gate/windows.toml`'s paths cannot be told.
fn unknown() -> WindowsChange {
    WindowsChange::Unknown {
        why: "no refs/remotes/origin/HEAD or refs/remotes/origin/main".to_owned(),
    }
}

#[test]
fn a_sibling_that_is_a_junction_or_not_allowed_steers_nothing_and_reads_no_change() {
    let command = words(&["dotnet", "build", "tests/X"]);
    let config = |allowed: &str| {
        let text = format!(
            r#"{{"host": "builder-1", "repos": {{"other": ["*"]}}, "builders": {MAC_THEN_WINDOWS_DOTNET}, "siblings": {{"yaat": [{allowed}]}}}}"#
        );
        Config::parse(&text).expect("usable")
    };
    for (allowed, folder, reason) in [
        (
            r#""b""#,
            SiblingFolder::Refused("is a link or a junction".to_owned()),
            "sibling b is a link or a junction",
        ),
        (
            r#""c""#,
            SiblingFolder::Present(fake_id(&sibling_root("b"))),
            "sibling b is not allowed in remote.json",
        ),
    ] {
        let facts = FakeFacts {
            siblings: Ok(words(&["b"])),
            folders: vec![(sibling_root("b"), Ok(folder))],
            windows_change: touched(),
            ..FakeFacts::with_config(config(allowed))
        };
        let line = refused(decide(&pinned_to(&command, "mac-1"), &facts)).line();
        assert_eq!(
            line,
            format!("gate: --builder mac-1 cannot route this run: {reason}"),
            "the sibling's own reason, not a change the gate cannot tell"
        );
        assert_eq!(facts.windows_change_asked.get(), 0, "nothing is read in the sibling: {line}");
    }
}

#[test]
fn a_mac_only_builder_with_a_refused_sibling_and_no_windows_file_says_the_sibling() {
    let config = Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {{"other": ["*"]}}, "builders": {MAC_DOTNET}, "siblings": {{"yaat": ["b"]}}}}"#
    ))
    .expect("usable");
    let facts = FakeFacts {
        siblings: Ok(words(&["b"])),
        folders: vec![(sibling_root("b"), Ok(SiblingFolder::Refused("is a link or a junction".to_owned())))],
        ..FakeFacts::with_config(config)
    };
    let route = decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: sibling b is a link or a junction"),
        "no other builder to steer to, and the sibling's own reason keeps it here"
    );
    assert_eq!(facts.windows_change_asked.get(), 0, "no .gate/windows.toml is read for it");
}

#[test]
fn an_absent_sibling_on_a_macos_pick_is_handed_to_the_change_read_as_absent() {
    let config = Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {{"other": ["*"]}}, "builders": {MAC_THEN_WINDOWS_DOTNET}}}"#
    ))
    .expect("usable");
    let facts = FakeFacts {
        siblings: Ok(words(&["b"])),
        windows_change: WindowsChange::Untouched,
        ..FakeFacts::with_config(config)
    };
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "mac-1", "an untouched change keeps the Mac");
    assert_eq!(run.absent_siblings, ["b"]);
    assert_eq!(
        *facts.windows_change_named.borrow(),
        [(Vec::<String>::new(), vec!["b".to_owned()])],
        "the absent name is handed as absent, never as a sibling git reads"
    );
}

#[test]
fn a_required_absent_sibling_is_said_before_a_macos_steer_off() {
    let config = Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {{"other": ["*"]}}, "builders": {MAC_THEN_WINDOWS_DOTNET},
            "requireSiblings": ["yaat"]}}"#
    ))
    .expect("usable");
    let facts = FakeFacts {
        siblings: Ok(words(&["b"])),
        windows_change: touched(),
        ..FakeFacts::with_config(config)
    };
    let route = decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts);
    assert_eq!(
        local_line(&route).as_deref(),
        Some("gate: not routed: required sibling b is not beside the worktree"),
        "the required absent sibling keeps it here whatever the builders"
    );
    assert_eq!(facts.windows_change_asked.get(), 0, "the change is never read");
}

/// A gate at the root whose change is `change` to `.gate/windows.toml`'s paths, under a routing file whose `host`
/// lists `yaat` as `host_repos` says, with the `builders` entries `builders`.
fn windows_change_facts(host_repos: &str, builders: &str, change: WindowsChange) -> FakeFacts {
    FakeFacts {
        windows_change: change,
        ..FakeFacts::with_config(with_builders(host_repos, builders))
    }
}

#[test]
fn a_macos_pick_of_a_change_touching_the_windows_paths_or_not_known_to_goes_on_to_the_next_builder_that_is_no_macos_one() {
    for change in [touched(), unknown()] {
        for command in [words(&["dotnet", "build", "tests/X"]), words(&["dotnet", "test", "tests/X"])] {
            let facts = windows_change_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_DOTNET, change.clone());
            let run = routed(decide(&heavy(&command), &facts));
            assert_eq!(run.builder.alias, "win-2", "{change:?} {command:?} leaves the Mac");
            assert_eq!(facts.windows_change_asked.get(), 1, "the change is read once");
        }
    }
}

#[test]
fn a_hidden_run_a_mac_cannot_take_is_hidden_on_the_windows_builder() {
    let facts = FakeFacts {
        windows_change: touched(),
        ..builder_desktop_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_DOTNET, &["dotnet build*"], &[])
    };
    let run = routed(decide(&hidden_run(heavy(&words(&["dotnet", "build"]))), &facts));
    assert_eq!((run.builder.alias.as_str(), run.desktop), ("win-2", Some(DesktopMode::Hidden)));
}

/// The gate's facts of [`windows_change_facts`] whose one tested project's reference closure is `clear`.
fn closure_facts(builders: &str, change: WindowsChange, clear: bool) -> FakeFacts {
    FakeFacts {
        tested_closure_clear: clear,
        ..windows_change_facts(r#"{"other": ["*"]}"#, builders, change)
    }
}

/// The measured `dotnet test` of one named test project.
const SIM_TEST: [&str; 5] = ["dotnet", "test", "tests/Yaat.Sim.Tests", "-c", "Release"];

#[test]
fn a_named_single_project_dotnet_test_with_a_clear_closure_stays_on_the_mac() {
    let facts = closure_facts(MAC_THEN_WINDOWS_DOTNET, touched(), true);
    let run = routed(decide(&heavy(&words(&SIM_TEST)), &facts));
    assert_eq!(run.builder.alias, "mac-1", "the clear closure keeps the test on the Mac");
    assert_eq!(facts.windows_change_asked.get(), 0, "no change is read once the closure is clear");
    assert_eq!(facts.tested_closure_asked.get(), 1, "the closure is read once");
}

#[test]
fn a_named_dotnet_test_whose_closure_is_not_clear_goes_past_the_mac() {
    let facts = closure_facts(MAC_THEN_WINDOWS_DOTNET, touched(), false);
    let run = routed(decide(&heavy(&words(&SIM_TEST)), &facts));
    assert_eq!(run.builder.alias, "win-2", "the closure is not clear, so the test leaves the Mac");
    assert_eq!(facts.tested_closure_asked.get(), 1);
    assert_eq!(facts.windows_change_asked.get(), 1, "the change decides");

    let facts = closure_facts(MAC_THEN_WINDOWS_DOTNET, touched(), false);
    assert_eq!(
        refused(decide(&pinned_to(&words(&SIM_TEST), "mac-1"), &facts)).line(),
        "gate: --builder mac-1 cannot route this run: the change touches tools/Hook/a.cs (.gate/windows.toml)",
        "the existing kept-off reason"
    );
}

#[test]
fn a_dotnet_test_with_a_clear_closure_and_an_unknown_change_stays_on_the_mac() {
    let facts = closure_facts(MAC_THEN_WINDOWS_DOTNET, unknown(), true);
    let run = routed(decide(&heavy(&words(&SIM_TEST)), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(facts.tested_closure_asked.get(), 1);
    assert_eq!(facts.windows_change_asked.get(), 0, "no change is read");
}

#[test]
fn a_script_with_a_clear_closure_fact_still_goes_past_the_mac() {
    let builders = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["pwsh *"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["pwsh *"]}}]"#;
    let facts = closure_facts(builders, touched(), true);
    let run = routed(decide(&heavy(&words(&["pwsh", "tools/test-all.ps1"])), &facts));
    assert_eq!(run.builder.alias, "win-2", "a script is no dotnet test");
    assert_eq!(facts.windows_change_asked.get(), 1);
    assert_eq!(facts.tested_closure_asked.get(), 0, "the closure is never asked of a script");
}

#[test]
fn a_wrapped_dotnet_test_with_a_clear_closure_still_goes_past_the_mac() {
    let builders = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["pwsh *"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["pwsh *"]}}]"#;
    let facts = closure_facts(builders, touched(), true);
    let command = words(&["pwsh", "tools/run.ps1", "--", "dotnet", "test", "tests/Yaat.Sim.Tests"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "win-2", "a script's dotnet test keeps today's rule");
    assert_eq!(facts.windows_change_asked.get(), 1);
    assert_eq!(facts.tested_closure_asked.get(), 0, "the closure is never asked of a wrapped dotnet test");
}

#[test]
fn a_windows_only_test_project_is_kept_off_whatever_its_closure() {
    let facts = FakeFacts {
        windows_only: true,
        ..closure_facts(MAC_THEN_WINDOWS_DOTNET, touched(), true)
    };
    let run = routed(decide(&heavy(&words(&SIM_TEST)), &facts));
    assert_eq!(run.builder.alias, "win-2", "the Windows-only test leaves the Mac");
    assert_eq!(facts.tested_closure_asked.get(), 0, "the Windows-only rule comes first");

    let facts = FakeFacts {
        windows_only: true,
        ..closure_facts(MAC_THEN_WINDOWS_DOTNET, touched(), true)
    };
    assert_eq!(
        refused(decide(&pinned_to(&words(&SIM_TEST), "mac-1"), &facts)).line(),
        "gate: --builder mac-1 cannot route this run: it may test a Windows-only project, which a macOS builder cannot run"
    );
}

#[test]
fn a_macos_pick_of_a_change_touching_the_windows_paths_goes_to_host_else_stays_here() {
    let facts = windows_change_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_DOTNET, touched());
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "builder-1", "host runs it when no other builder does");

    let facts = windows_change_facts(r#"{"other": ["*"]}"#, MAC_DOTNET, unknown());
    assert_eq!(decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts), SILENT);
}

#[test]
fn a_macos_pick_of_a_change_untouched_stays_on_the_mac() {
    let facts = windows_change_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_DOTNET, WindowsChange::Untouched);
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(facts.windows_change_asked.get(), 1);
}

#[test]
fn a_pick_of_no_macos_builder_never_asks_what_the_change_touches() {
    let windows = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet *"]}}]"#;
    let facts = windows_change_facts(r#"{"other": ["*"]}"#, windows, touched());
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(facts.windows_change_asked.get(), 0, "a Windows builder runs it without reading");

    let facts = windows_change_facts(r#"{"yaat": ["dotnet *"]}"#, "[]", touched());
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "tests/X"])), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(facts.windows_change_asked.get(), 0, "host runs it without reading");
}

#[test]
fn a_macos_later_candidate_of_a_change_touching_the_windows_paths_is_skipped_silently() {
    let command = words(&["dotnet", "build", "tests/X"]);
    let facts = windows_change_facts(r#"{"yaat": ["dotnet *"]}"#, MAC_DOTNET, touched());
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the pick leaves the Mac");
    assert_eq!(later_aliases(&run), ["mac-1"]);
    assert!(
        matches!(later_of(&run, 0, &command, &facts), Err(None)),
        "host turned the run away, and the Mac is still no run for it"
    );
}

#[test]
fn a_pin_to_a_macos_builder_of_a_change_touching_the_windows_paths_is_refused_and_to_a_windows_one_is_not() {
    let command = words(&["dotnet", "build", "tests/X"]);
    for (change, why) in [
        (touched(), "the change touches tools/Hook/a.cs (.gate/windows.toml)"),
        (
            unknown(),
            "cannot tell whether the change touches .gate/windows.toml's paths: no refs/remotes/origin/HEAD or refs/remotes/origin/main",
        ),
    ] {
        let facts = windows_change_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_DOTNET, change);
        assert_eq!(
            refused(decide(&pinned_to(&command, "mac-1"), &facts)).line(),
            format!("gate: --builder mac-1 cannot route this run: {why}")
        );
    }

    let facts = windows_change_facts(r#"{"other": ["*"]}"#, MAC_THEN_WINDOWS_DOTNET, touched());
    let run = routed(decide(&pinned_to(&command, "win-2"), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(facts.windows_change_asked.get(), 0);
}

/// A gate at `prefix` below the root whose snapshot carries `snapshot`, under a routing file whose `host` lists `yaat`
/// as `host_repos` says and whose one `builders` entry, `mac-1`, runs `yaat`'s commands matching `mac_patterns`.
fn mac_facts(prefix: &str, host_repos: &str, mac_patterns: &str, snapshot: &[&str]) -> FakeFacts {
    let mac = format!(r#"[{{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"yaat": {mac_patterns}}}}}]"#);
    FakeFacts {
        config: Ok(Some(with_builders(host_repos, &mac))),
        snapshot: words(snapshot),
        ..FakeFacts::at(prefix)
    }
}

/// The snapshot questions `facts` was asked, in order.
fn snapshot_asks(facts: &FakeFacts) -> Vec<String> {
    facts
        .asked()
        .into_iter()
        .filter(|question| question.starts_with("snapshot_carries"))
        .collect()
}

#[test]
fn a_godot_console_command_spelled_by_its_windows_path_picks_a_macos_builder_as_godot_console() {
    let command = words(&[
        r"F:\Godot\Godot_console.exe",
        "--headless",
        "--path",
        "src/X",
        "--build-solutions",
        "--quit",
    ]);
    let facts = mac_facts("", r#"{"yaat": ["*Godot_console*"]}"#, r#"["*Godot_console*"]"#, &[]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(
        run.words[..6],
        words(&["Godot_console", "--headless", "--path", "src/X", "--build-solutions", "--quit"]),
        "{:?}",
        run.words
    );
    assert!(run.words.iter().all(|word| !word.contains('\\')), "no backslash is left: {:?}", run.words);
    assert_eq!(run.fallback, command, "the fallback runs here as given");
}

#[test]
fn a_macos_pick_writes_a_relative_backslash_path_the_snapshot_carries_with_slashes() {
    let command = words(&["dotnet", "build", r"src\Duel.sln"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["src/Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.words, stamped(&["dotnet", "build", "src/Duel.sln"]));
    assert_eq!(run.fallback, command, "the fallback runs here as given");
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries src/Duel.sln"], "asked once");
}

#[test]
fn a_relative_backslash_path_below_the_root_is_judged_from_the_gate_s_folder() {
    let command = words(&["dotnet", "test", r"tests\Foo.Tests"]);
    let facts = mac_facts(
        "src/",
        r#"{"yaat": ["dotnet *"]}"#,
        r#"["dotnet *"]"#,
        &["src/tests/Foo.Tests/Foo.Tests.csproj"],
    );
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(&run.words[..3], ["dotnet", "test", "tests/Foo.Tests"]);
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries src/tests/Foo.Tests"]);
}

#[test]
fn a_switch_s_value_after_its_equals_sign_is_written_with_slashes() {
    let command = words(&["dotnet", "build", r"--project=tests\Foo.Tests\Foo.Tests.csproj", r"-p:Thing=src\a.props"]);
    let snapshot = ["tests/Foo.Tests/Foo.Tests.csproj", "src/a.props"];
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &snapshot);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(
        run.words,
        stamped(&["dotnet", "build", "--project=tests/Foo.Tests/Foo.Tests.csproj", "-p:Thing=src/a.props"])
    );
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries tests/Foo.Tests/Foo.Tests.csproj src/a.props"]);
}

#[test]
fn a_backslash_glob_is_judged_by_the_folder_before_its_first_wildcard() {
    let command = words(&["dotnet", "build", r"tests\*\*.csproj"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["tests/a/a.csproj"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.words, stamped(&["dotnet", "build", "tests/*/*.csproj"]));
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries tests"]);
}

#[test]
fn a_backslash_word_naming_nothing_the_snapshot_carries_steers_the_command_off_the_mac() {
    let command = words(&["dotnet", "test", "--filter", r"Name~Foo\.Bar"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["src/Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the pick goes on to host");
    assert!(run.words.starts_with(&command), "host runs the words as written: {:?}", run.words);
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries Name~Foo/.Bar"]);

    let facts = mac_facts("", r#"{"other": ["*"]}"#, r#"["dotnet *"]"#, &[]);
    assert_eq!(decide(&heavy(&command), &facts), SILENT, "no other builder runs it");
}

#[test]
fn an_output_path_the_snapshot_does_not_carry_steers_the_command_off_the_mac() {
    let command = words(&["dotnet", "build", "-o", r"bin\out"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["src/Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(run.words, stamped(&["dotnet", "build", "-o", r"bin\out"]));
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries bin/out"]);
}

#[test]
fn a_host_pick_keeps_a_relative_backslash_path_and_asks_no_snapshot() {
    let command = words(&["dotnet", "build", r"src\Duel.sln"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["cargo *"]"#, &["src/Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(run.words, stamped(&["dotnet", "build", r"src\Duel.sln"]));
    assert_eq!(snapshot_asks(&facts), Vec::<String>::new());
}

#[test]
fn script_text_holding_a_backslash_steers_the_command_off_the_mac_and_asks_no_snapshot() {
    let command = words(&["pwsh", "-Command", r"dotnet build src\Duel.sln"]);
    let facts = mac_facts("", r#"{"yaat": ["pwsh *"]}"#, r#"["pwsh *"]"#, &["src/Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the Mac's pwsh would pass the backslash on as written");
    assert!(run.words.starts_with(&command), "{:?}", run.words);
    assert_eq!(snapshot_asks(&facts), Vec::<String>::new());
}

#[test]
fn a_script_file_s_own_dash_c_is_no_script_text_and_its_paths_are_written_with_slashes() {
    let command = words(&[
        "pwsh",
        "-NoProfile",
        "-File",
        r"tools\run.ps1",
        "--",
        "dotnet",
        "test",
        "-c",
        "Release",
        "--project",
        r"tests\Foo.Tests\Foo.Tests.csproj",
    ]);
    let snapshot = ["tools/run.ps1", "tests/Foo.Tests/Foo.Tests.csproj"];
    let facts = mac_facts("", r#"{"yaat": ["pwsh *"]}"#, r#"["pwsh *"]"#, &snapshot);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.words[3], "tools/run.ps1");
    assert_eq!(run.words[10], "tests/Foo.Tests/Foo.Tests.csproj");
    assert!(run.words.iter().all(|word| !word.contains('\\')), "{:?}", run.words);
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries tools/run.ps1 tests/Foo.Tests/Foo.Tests.csproj"]);
}

#[test]
fn a_list_word_holding_a_backslash_steers_the_command_off_the_mac() {
    let command = words(&["dotnet", "test", "--logger", r"trx;LogFileName=TestResults\run.trx"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["TestResults/run.trx"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert!(run.words.starts_with(&command), "host runs the words as written: {:?}", run.words);
    assert_eq!(snapshot_asks(&facts), Vec::<String>::new());
}

#[test]
fn an_msbuild_slash_switch_s_value_is_written_with_slashes() {
    let command = words(&["dotnet", "build", r"src\Duel.sln", r"/p:Props=src\a.props"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["src/Duel.sln", "src/a.props"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    assert_eq!(run.words, stamped(&["dotnet", "build", "src/Duel.sln", "/p:Props=src/a.props"]));
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries src/Duel.sln src/a.props"]);
}

#[test]
fn a_value_starting_with_a_slash_is_never_asked_of_the_snapshot() {
    let command = words(&["dotnet", "build", r"src\Duel.sln", r"/x\y"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["src/Duel.sln"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(snapshot_asks(&facts), ["snapshot_carries src/Duel.sln"]);
}

#[test]
fn a_unix_shell_s_script_text_starts_after_its_own_dash_c_alone() {
    let shells = r#"{"yaat": ["sh *", "bash *"]}"#;
    let mac = r#"["sh *", "bash *"]"#;

    let command = words(&["sh", r"tools\run.sh", "-c", r"out\x"]);
    let facts = mac_facts("", shells, mac, &["tools/run.sh", "out/x/a.txt"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1", "the script's own -c is no script text");
    assert_eq!(run.words, words(&["sh", "tools/run.sh", "-c", "out/x"]));

    let command = words(&["bash", "-C", r"tools\run.sh"]);
    let facts = mac_facts("", shells, mac, &["tools/run.sh"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1", "-C is no -c");
    assert_eq!(run.words, words(&["bash", "-C", "tools/run.sh"]));

    let command = words(&["bash", "-o", "pipefail", "-c", r"cat src\a.txt"]);
    let facts = mac_facts("", shells, mac, &["src/a.txt"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1", "the script's backslash steers");
    assert_eq!(
        snapshot_asks(&facts),
        Vec::<String>::new(),
        "the value of -o is skipped, so the script is never asked"
    );
}

#[test]
fn a_response_file_word_with_a_backslash_is_no_candidate_and_steers_off_the_mac() {
    let command = words(&["dotnet", "build", r"@src\args.rsp"]);
    let facts = mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &["src/args.rsp"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(snapshot_asks(&facts), Vec::<String>::new());
}

#[test]
fn the_gate_s_own_path_map_word_never_steers_a_macos_build() {
    let command = words(&["dotnet", "build"]);
    let facts = mapped(mac_facts("", r#"{"yaat": ["dotnet *"]}"#, r#"["dotnet *"]"#, &[]));
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1");
    let last = run.words.last().map_or("", String::as_str);
    assert!(
        last.starts_with("-p:PathMap=") && last.contains('\\'),
        "the word holds a backslash: {last}"
    );
    assert_eq!(snapshot_asks(&facts), Vec::<String>::new());
}

#[test]
fn a_file_without_builders_gives_the_target_it_always_gave() {
    let facts = FakeFacts::at_root();
    let place = facts.place().expect("the place reads").expect("there is a worktree");
    assert_eq!(
        target(&crate::support::config(), place, &facts),
        Ok(Target {
            builder: host_builder("builder-1", 2),
            place: place_at(""),
            repo: "yaat".to_owned(),
            leaf: "a".to_owned(),
            root_id: fake_id(ROOT),
            siblings: Vec::new(),
            absent_siblings: Vec::new(),
            key: work_folder_key(ROOT),
            inputs: Vec::new(),
            inputs_file: None,
            declared_outputs: None,
            declared_failure_outputs: None,
            declared_rules: DeclaredRules::default(),
        })
    );
}

/// A gate at `prefix` below the root, under a routing file routing every command of `yaat`, whose facts report the
/// paths `ignored` as gitignored project inputs, each carried by one file of its own name holding one byte.
fn ignoring(prefix: &str, ignored: &[&str]) -> FakeFacts {
    FakeFacts {
        config: Ok(Some(routing_all())),
        gitignored: ignored
            .iter()
            .map(|path| GitignoredInput {
                path: (*path).to_owned(),
                files: Ok(vec![((*path).to_owned(), 1)]),
                elsewhere: Vec::new(),
            })
            .collect(),
        ..FakeFacts::at(prefix)
    }
}

/// Each of `paths` as a routed run's input globs carry it: after [`CARRIED_INPUT`].
fn marked(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| format!("{CARRIED_INPUT}{path}")).collect()
}

#[test]
fn a_word_naming_a_gitignored_project_input_is_carried_in_the_run_s_inputs() {
    let cases: [(&[&str], &str, &str); 11] = [
        (
            &[
                "dotnet",
                "build",
                "-p:Configuration=Release;CustomAfterMicrosoftCommonTargets=.tmp/probe/probe.targets",
            ],
            "",
            ".tmp/probe/probe.targets",
        ),
        (
            &["dotnet", "build", "-p:CustomAfterMicrosoftCommonTargets=.tmp/a.targets;.tmp/b.targets"],
            "",
            ".tmp/b.targets",
        ),
        (&["dotnet", "test", ".tmp/probe/Probe.csproj"], "", ".tmp/probe/Probe.csproj"),
        (&["dotnet", "test", r".tmp\probe"], "", ".tmp/probe"),
        (
            &[
                "dotnet",
                "test",
                "tests/A.Tests",
                "-p:CustomAfterMicrosoftCommonTargets=.tmp/probe/probe.targets",
            ],
            "",
            ".tmp/probe/probe.targets",
        ),
        (&["dotnet", "build", r"/p:Extra=.tmp\x.props"], "", ".tmp/x.props"),
        (&["dotnet", "build", r"-p:.tmp\x.props"], "", ".tmp/x.props"),
        (&["dotnet", "test", "--settings", ".tmp/x.runsettings"], "", ".tmp/x.runsettings"),
        (&["dotnet", "build", "@.tmp/args.rsp"], "", ".tmp/args.rsp"),
        (&["dotnet", "test", r"X:\dev\yaat.wt\a\.tmp\probe\P.csproj"], "", ".tmp/probe/P.csproj"),
        (&["dotnet", "test", "./.tmp/P.CSPROJ"], "src/", "src/.tmp/P.CSPROJ"),
    ];
    for (command, prefix, ignored) in cases {
        let command = words(command);
        let facts = ignoring(prefix, &[ignored]);
        let run = routed(decide(&heavy(&command), &facts));
        assert_eq!(run.inputs, marked(&[ignored]), "{command:?}");
        let asked = facts.gitignored_asked.borrow();
        assert_eq!(asked.len(), 1, "asked once: {asked:?}");
        assert!(asked[0].split(' ').any(|path| path == ignored), "{asked:?}");
    }
}

/// The `named` paths the facts are asked for the dotnet `command`'s gitignored inputs, once.
fn named_for(command: &[&str], ignored: &[&str]) -> Vec<String> {
    let facts = ignoring("", ignored);
    routed(decide(&heavy(&words(command)), &facts));
    let asked = facts.named_asked.borrow().clone();
    assert_eq!(asked.len(), 1, "asked once: {asked:?}");
    asked
}

#[test]
fn a_property_value_is_named() {
    assert_eq!(
        named_for(&["dotnet", "build", "-p:ProbeSource=.tmp/a.cs"], &[".tmp/a.cs"]),
        [".tmp/a.cs".to_owned()]
    );
}

#[test]
fn a_logger_word_names_nothing() {
    assert_eq!(
        named_for(
            &["dotnet", "test", "src/App.csproj", "--logger", "trx;LogFileName=.tmp/r.trx"],
            &[".tmp/r.trx"]
        ),
        [String::new()]
    );
}

#[test]
fn a_binary_log_switch_names_nothing() {
    assert_eq!(
        named_for(&["dotnet", "build", "src/App.csproj", "/bl:.tmp/b.binlog"], &[".tmp/b.binlog"]),
        [String::new()]
    );
}

#[test]
fn an_output_property_names_nothing() {
    assert_eq!(named_for(&["dotnet", "build", "-p:OutDir=.tmp/o.txt"], &[".tmp/o.txt"]), [String::new()]);
}

#[test]
fn a_two_word_property_value_is_named() {
    assert_eq!(
        named_for(&["dotnet", "build", "-p", "ProbeSource=.tmp/a.cs"], &[".tmp/a.cs"]),
        [".tmp/a.cs".to_owned()]
    );
}

#[test]
fn a_value_word_after_a_colon_switch_is_named() {
    assert_eq!(
        named_for(&["dotnet", "build", "-p:", "ProbeSource=.tmp/a.cs"], &[".tmp/a.cs"]),
        [".tmp/a.cs".to_owned()]
    );
}

/// The routed words of the dotnet `command` from the gate's folder `prefix`, the facts reporting `.tmp/a.targets` and
/// `.tmp/copy/X.csproj` and `.tmp/x.runsettings` carried.
fn carrying_words(prefix: &str, command: &[&str]) -> Vec<String> {
    let facts = ignoring(prefix, &[".tmp/a.targets", ".tmp/copy/X.csproj", ".tmp/x.runsettings"]);
    routed(decide(&heavy(&words(command)), &facts)).words
}

/// That the routed `command` holds the word `expected`.
fn holds_word(command: &[&str], expected: &str) {
    let sent = carrying_words("", command);
    assert!(sent.iter().any(|word| word == expected), "{sent:?}");
}

#[test]
fn a_property_naming_a_carried_file_is_marked() {
    holds_word(
        &["dotnet", "build", "-p:CustomAfterMicrosoftCommonTargets=.tmp/a.targets"],
        "-p:CustomAfterMicrosoftCommonTargets={gate-folder}/.tmp/a.targets",
    );
}

#[test]
fn a_property_list_marks_only_the_carried_piece() {
    holds_word(
        &["dotnet", "build", "-p:Configuration=Release;Custom=.tmp/a.targets"],
        "-p:Configuration=Release;Custom={gate-folder}/.tmp/a.targets",
    );
}

#[test]
fn a_long_property_switch_is_marked_in_any_case() {
    holds_word(
        &["dotnet", "build", "/PROPERTY:Custom=.tmp/a.targets"],
        "/PROPERTY:Custom={gate-folder}/.tmp/a.targets",
    );
}

#[test]
fn a_property_naming_no_carried_file_is_left_alone() {
    holds_word(&["dotnet", "build", "-p:Configuration=Release"], "-p:Configuration=Release");
}

#[test]
fn a_two_word_property_naming_a_carried_file_is_marked() {
    holds_word(&["dotnet", "build", "-p", "Custom=.tmp/a.targets"], "Custom={gate-folder}/.tmp/a.targets");
}

#[test]
fn a_colon_switch_before_its_value_word_marks_a_carried_file() {
    holds_word(
        &["dotnet", "build", "-p:", "Custom=.tmp/a.targets"],
        "Custom={gate-folder}/.tmp/a.targets",
    );
}

#[test]
fn a_long_colon_switch_before_its_value_word_is_marked_in_any_case() {
    holds_word(
        &["dotnet", "run", "--project", "src/App", "/PROPERTY:", "Custom=.tmp/a.targets"],
        "Custom={gate-folder}/.tmp/a.targets",
    );
}

#[test]
fn a_colon_switch_as_the_last_word_marks_nothing() {
    holds_word(&["dotnet", "build", "-p:"], "-p:");
}

#[test]
fn a_two_word_property_naming_no_carried_file_is_left_alone() {
    holds_word(&["dotnet", "build", "-p", "Configuration=Release"], "Configuration=Release");
}

#[test]
fn a_settings_word_is_not_marked() {
    holds_word(&["dotnet", "test", "--settings", ".tmp/x.runsettings"], ".tmp/x.runsettings");
}

#[test]
fn a_positional_carried_project_is_not_marked() {
    holds_word(&["dotnet", "build", ".tmp/copy/X.csproj"], ".tmp/copy/X.csproj");
}

#[test]
fn a_property_from_a_subfolder_is_marked_by_its_carried_path() {
    let sent = carrying_words("src/", &["dotnet", "build", "-p:Custom=../.tmp/a.targets"]);
    assert!(sent.iter().any(|word| word == "-p:Custom={gate-folder}/../.tmp/a.targets"), "{sent:?}");
}

#[test]
fn a_word_the_facts_do_not_call_gitignored_routes_as_before() {
    let cases: [(&[&str], &str); 5] = [
        (&["dotnet", "build", "-p:LogFile=.tmp/build.log"], ".tmp/build.log"),
        (&["dotnet", "test", ".tmp/probe/Probe.csproj"], ".tmp/probe/Probe.csproj"),
        (&["dotnet", "test", "src/A.csproj"], "src/A.csproj"),
        (&["dotnet", "test", "-c", "Release"], "Release"),
        (&["dotnet", "test", r"src\A\..\..\B.csproj"], "B.csproj"),
    ];
    for (command, judged) in cases {
        let command = words(command);
        let facts = ignoring("", &[]);
        routed(decide(&heavy(&command), &facts));
        let asked = facts.gitignored_asked.borrow();
        assert_eq!(asked.len(), 1, "asked once: {asked:?}");
        assert!(asked[0].split(' ').any(|path| path == judged), "the facts judge {judged}: {asked:?}");
    }
}

#[test]
fn a_gitignored_input_s_question_carries_the_repo_s_input_globs() {
    let config = Config::parse(r#"{"host": "builder-1", "repos": {"yaat": ["*"]}, "inputs": {"yaat": [".tmp/**"]}}"#).expect("usable");
    let command = words(&["dotnet", "test", ".tmp/x.csproj"]);
    let facts = FakeFacts {
        config: Ok(Some(config)),
        ..FakeFacts::at_root()
    };
    routed(decide(&heavy(&command), &facts));
    assert_eq!(*facts.gitignored_asked.borrow(), [".tmp/x.csproj | .tmp/**"]);
}

#[test]
fn script_text_and_lone_switches_are_never_asked_about() {
    let command = words(&["pwsh", "-Command", "dotnet test .tmp/p.csproj"]);
    let facts = ignoring("", &[".tmp/p.csproj", "dotnet test .tmp/p.csproj"]);
    routed(decide(&heavy(&command), &facts));
    assert!(
        facts.gitignored_asked.borrow().is_empty(),
        "the script's text is not read: {:?}",
        facts.gitignored_asked
    );

    let command = words(&["dotnet", "test", "-c", "Release"]);
    let facts = ignoring("", &[]);
    routed(decide(&heavy(&command), &facts));
    assert_eq!(*facts.gitignored_asked.borrow(), ["Release | "], "a switch alone names no path");
}

#[test]
fn a_dotnet_output_option_s_value_is_never_a_candidate() {
    for command in [
        &["dotnet", "test", "App.Tests.csproj", "--results-directory", ".tmp"][..],
        &["dotnet", "test", "tests/A.Tests", "-o", ".tmp"],
        &["dotnet", "test", "--OUTPUT=.tmp"],
        &["dotnet", "build", "-bl:.tmp/x.props"],
        &["dotnet", "build", "-flp:LogFile=.tmp"],
        &["dotnet", "test", "--diag", ".tmp/x.props"],
    ] {
        let command = words(command);
        let facts = ignoring("", &[".tmp", ".tmp/x.props"]);
        routed(decide(&heavy(&command), &facts));
        let asked = facts.gitignored_asked.borrow();
        assert!(
            asked.iter().all(|question| !question.contains(".tmp")),
            "{command:?}: an output's value is not asked about: {asked:?}"
        );
    }
}

#[test]
fn no_word_after_a_separator_is_a_candidate() {
    for command in [
        &["dotnet", "run", "--project", "tools/gen", "--", ".tmp/All.sln"][..],
        &["cargo", "test", "--", ".tmp/All.sln"],
    ] {
        let command = words(command);
        let facts = ignoring("", &[".tmp/All.sln"]);
        routed(decide(&heavy(&command), &facts));
        let asked = facts.gitignored_asked.borrow();
        assert!(asked.iter().all(|question| !question.contains(".tmp")), "{command:?}: {asked:?}");
    }
}

#[test]
fn a_folder_is_a_candidate_only_after_a_dotnet_command_s_verb() {
    for command in [
        &["dotnet", "build"][..],
        &[r"C:\Program Files\dotnet\DOTNET.EXE", "build"],
        &["cargo", "build"],
        &["cargo", "build", "--target-dir", "build"],
        &["tool", "build", "x"],
    ] {
        let command = words(command);
        let facts = ignoring("", &["build", "dotnet", "x"]);
        let route = decide(&heavy(&command), &facts);
        assert!(
            !matches!(
                route,
                Route::Local {
                    reason: Some(LocalReason::GitignoredPastCap { .. } | LocalReason::GitignoredUnsent { .. })
                }
            ),
            "{command:?}: {route:?}"
        );
        let asked = facts.gitignored_asked.borrow();
        assert!(
            asked
                .iter()
                .all(|question| !question.split(' ').any(|path| path == "build" || path == "x")),
            "{command:?}: {asked:?}"
        );
    }
    let command = words(&["cargo", "build", "--manifest-path", ".tmp/p.props"]);
    let facts = ignoring("", &[".tmp/p.props"]);
    assert_eq!(
        routed(decide(&heavy(&command), &facts)).inputs,
        marked(&[".tmp/p.props"]),
        "a file candidate is taken from any command"
    );
}

/// A gate at the root under a routing file routing every command of `yaat` to `builder-1` with the input globs
/// `inputs`, whose facts report each `(path, files)` of `ignored` as a gitignored project input carried by `files`.
fn carrying(inputs: &[&str], ignored: &[(&str, &[&str])]) -> FakeFacts {
    let globs = inputs.iter().map(|glob| format!("{glob:?}")).collect::<Vec<_>>().join(", ");
    let text = format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "inputs": {{"yaat": [{globs}]}}}}"#);
    FakeFacts {
        config: Ok(Some(Config::parse(&text).expect("usable"))),
        gitignored: ignored
            .iter()
            .map(|(path, files)| GitignoredInput {
                path: (*path).to_owned(),
                files: Ok(files.iter().map(|file| ((*file).to_owned(), 1)).collect()),
                elsewhere: Vec::new(),
            })
            .collect(),
        ..FakeFacts::at_root()
    }
}

/// The files of the probe project `.tmp/probe`.
const PROBE: [&str; 2] = [".tmp/probe/Probe.csproj", ".tmp/probe/Program.cs"];

#[test]
fn a_gitignored_project_a_command_names_is_carried_in_the_run_s_inputs() {
    for (command, path) in [
        (&["dotnet", "test", ".tmp/probe/Probe.csproj"][..], ".tmp/probe/Probe.csproj"),
        (&["dotnet", "test", r".tmp\probe"], ".tmp/probe"),
    ] {
        let command = words(command);
        let facts = carrying(&["keys.json"], &[(path, &PROBE)]);
        let run = routed(decide(&heavy(&command), &facts));
        let mut expected = vec!["keys.json".to_owned()];
        expected.extend(marked(&PROBE));
        assert_eq!(run.inputs, expected, "{command:?}");
    }
}

#[test]
fn a_gitignored_input_an_inputs_glob_covers_is_not_carried_twice() {
    let command = words(&["dotnet", "build", ".tmp/probe/Probe.csproj", "-p:Extra=.tmp/probe/p.props"]);
    let facts = carrying(
        &[".tmp/probe/Program.cs"],
        &[
            (".tmp/probe/Probe.csproj", &PROBE),
            (".tmp/probe/p.props", &[".tmp/probe/p.props", PROBE[1]]),
        ],
    );
    let run = routed(decide(&heavy(&command), &facts));
    let mut expected = vec![PROBE[1].to_owned()];
    expected.extend(marked(&[PROBE[0], ".tmp/probe/p.props"]));
    assert_eq!(run.inputs, expected, "each path once");
}

/// The bytes of a mebibyte.
const MIB: u64 = 1024 * 1024;

/// A gate at the root under a routing file routing every command of `yaat`, whose facts report `.tmp/probe` as a
/// gitignored project input carried by `files`, each a path and its size.
fn probe_of(files: Vec<(String, u64)>) -> FakeFacts {
    FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/probe".to_owned(),
            files: Ok(files),
            elsewhere: Vec::new(),
        }],
        ..ignoring("", &[])
    }
}

/// `count` files of `size` bytes each in `.tmp/probe`.
fn probe_files(count: usize, size: u64) -> Vec<(String, u64)> {
    (0..count).map(|index| (format!(".tmp/probe/{index}.cs"), size)).collect()
}

/// The files of a probe past the byte cap: 64 MiB and one byte, in two files.
fn past_bytes() -> Vec<(String, u64)> {
    vec![(".tmp/probe/Probe.csproj".to_owned(), 64 * MIB), (".tmp/probe/big.dmp".to_owned(), 1)]
}

/// The reason a run whose probe's files hold `held` is kept here for.
fn past_cap(held: &str) -> String {
    format!(
        r"{} is gitignored and a command's inputs carry at most 64 MiB in 2000 files; its files hold {held}",
        r".tmp\probe"
    )
}

#[test]
fn a_gitignored_input_past_the_size_cap_keeps_the_command_here_saying_so() {
    for (files, held) in [(past_bytes(), "65 MiB in 2 files"), (probe_files(2001, 1), "1 MiB in 2001 files")] {
        let command = words(&["dotnet", "test", r".tmp\probe", "-p:Extra=.tmp/x.props"]);
        let facts = probe_of(files);
        assert_eq!(
            local_line(&decide(&heavy(&command), &facts)),
            Some(format!("gate: not routed: {}", past_cap(held))),
            "{held}"
        );
        assert_eq!(head_asks(&facts), 0, "a command kept here asks no HEAD");
    }
}

#[test]
fn a_gitignored_input_at_the_cap_is_carried() {
    let at_bytes = vec![(".tmp/probe/Probe.csproj".to_owned(), 64 * MIB - 1), (".tmp/probe/big.dmp".to_owned(), 1)];
    for files in [at_bytes, probe_files(2000, 1)] {
        let count = files.len();
        let command = words(&["dotnet", "test", r".tmp\probe"]);
        let run = routed(decide(&heavy(&command), &probe_of(files)));
        assert_eq!(run.inputs.len(), count, "every file is carried");
    }
}

#[test]
fn a_candidate_that_cannot_be_sent_keeps_the_command_here_saying_why() {
    let command = words(&["dotnet", "test", ".tmp/a.props", r".tmp\probe"]);
    let facts = FakeFacts {
        gitignored: vec![
            GitignoredInput {
                path: ".tmp/a.props".to_owned(),
                files: Ok(vec![(".tmp/a.props".to_owned(), 1)]),
                elsewhere: Vec::new(),
            },
            GitignoredInput {
                path: ".tmp/probe".to_owned(),
                files: Err("it is inside a nested repository".to_owned()),
                elsewhere: Vec::new(),
            },
        ],
        ..ignoring("", &[])
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)).as_deref(),
        Some(r"gate: not routed: .tmp\probe is gitignored and its files cannot be sent: it is inside a nested repository")
    );
    assert_eq!(head_asks(&facts), 0, "a command kept here asks no HEAD");
}

/// A gate at the root of a worktree with the sibling `b`, whose facts report `.tmp/probe` as a gitignored project
/// input carried by its project file, and each of `sibling`, `/`-separated from `b`'s root, as a gitignored input of
/// `b`'s tree carried by one file of its own name.
fn pair_probe_with(sibling: &[&str]) -> FakeFacts {
    FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/probe".to_owned(),
            files: Ok(vec![(".tmp/probe/Probe.csproj".to_owned(), 1)]),
            elsewhere: Vec::new(),
        }],
        sibling_gitignored: sibling
            .iter()
            .map(|path| {
                let input = GitignoredInput {
                    path: (*path).to_owned(),
                    files: Ok(vec![((*path).to_owned(), 1)]),
                    elsewhere: Vec::new(),
                };
                (sibling_root("b"), input)
            })
            .collect(),
        ..FakeFacts::with_siblings("", &["b"], &["b"])
    }
}

/// [`pair_probe_with`] with no gitignored input in `b`'s tree.
fn pair_probe() -> FakeFacts {
    pair_probe_with(&[])
}

/// The input globs of each sibling `run` carries, in order.
fn sibling_inputs(run: &RemoteRun) -> Vec<Vec<String>> {
    run.siblings.iter().map(|sibling| sibling.inputs.clone()).collect()
}

#[test]
fn a_sibling_pair_carries_a_gitignored_input_of_its_main_tree_in_the_run_s_inputs() {
    let command = words(&["dotnet", "test", r".tmp\probe"]);
    let run = routed(decide(&heavy(&command), &pair_probe()));
    assert_eq!(run.inputs, marked(&[".tmp/probe/Probe.csproj"]));
    assert_eq!(sibling_inputs(&run), [Vec::<String>::new()], "the sibling carries nothing");
}

#[test]
fn a_sibling_pair_carries_a_gitignored_input_of_its_sibling_in_that_sibling_s_inputs() {
    let word = r"-p:CustomBeforeMicrosoftCommonTargets=..\b\.tmp\probe\probe.targets";
    let command = words(&["dotnet", "build", word]);
    let facts = pair_probe_with(&[".tmp/probe/probe.targets"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert!(run.inputs.is_empty(), "{:?}", run.inputs);
    assert_eq!(sibling_inputs(&run), [marked(&[".tmp/probe/probe.targets"])]);
    let sent = r"-p:CustomBeforeMicrosoftCommonTargets={gate-folder}/..\b\.tmp\probe\probe.targets";
    assert!(run.words.iter().any(|routed| routed == sent), "{:?}", run.words);
    let asked = facts.gitignored_asked.borrow();
    assert!(
        asked.contains(&format!("{}: .tmp/probe/probe.targets | ", sibling_root("b"))),
        "the sibling's own tree is asked: {asked:?}"
    );
}

#[test]
fn a_sibling_path_written_with_slashes_is_asked_of_the_sibling() {
    let command = words(&["dotnet", "build", "../b/.tmp/p.targets"]);
    let facts = pair_probe_with(&[".tmp/p.targets"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(sibling_inputs(&run), [marked(&[".tmp/p.targets"])]);
}

#[test]
fn a_tracked_sibling_file_a_pair_s_command_names_is_not_carried() {
    let command = words(&["dotnet", "build", r"..\b\src\B.targets"]);
    let facts = pair_probe();
    let run = routed(decide(&heavy(&command), &facts));
    assert!(run.inputs.is_empty(), "{:?}", run.inputs);
    assert_eq!(sibling_inputs(&run), [Vec::<String>::new()]);
    let asked = facts.gitignored_asked.borrow();
    assert!(asked.contains(&format!("{}: src/B.targets | ", sibling_root("b"))), "{asked:?}");
}

#[test]
fn a_path_outside_both_trees_is_asked_of_neither() {
    for path in [r"..\..\x.targets", r"..\other\x.targets", r"..\b\..\..\x.targets"] {
        let command = words(&["dotnet", "build", path]);
        let facts = pair_probe();
        let route = decide(&heavy(&command), &facts);
        assert!(!matches!(route, Route::Routed(_)), "{path}: {route:?}");
        let asked = facts.gitignored_asked.borrow();
        assert!(asked.iter().all(|question| !question.contains("x.targets")), "{path}: {asked:?}");
    }
}

#[test]
fn a_pair_s_carried_files_count_against_the_caps_across_both_trees() {
    let command = words(&["dotnet", "test", r".tmp\probe", r"-p:Extra=..\b\.tmp\s.props"]);
    let sibling: Vec<(String, u64)> = (0..600).map(|index| (format!(".tmp/s/{index}.cs"), 1)).collect();
    let facts = FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/probe".to_owned(),
            files: Ok(probe_files(1500, 1)),
            elsewhere: Vec::new(),
        }],
        sibling_gitignored: vec![(
            sibling_root("b"),
            GitignoredInput {
                path: ".tmp/s.props".to_owned(),
                files: Ok(sibling),
                elsewhere: Vec::new(),
            },
        )],
        ..FakeFacts::with_siblings("", &["b"], &["b"])
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)),
        Some(format!(
            "gate: not routed: {} (the pair's trees together)",
            past_cap("1 MiB in 2100 files")
        ))
    );
    assert_eq!(head_asks(&facts), 0, "a command kept here asks no HEAD");
}

/// A read of `path` in the tree `tree` that the tree does not send, as [`GitignoredInput::elsewhere`] gives it.
fn unsent_in(tree: Option<usize>, path: &str) -> ElsewhereRead {
    ElsewhereRead {
        tree,
        path: path.to_owned(),
        untold: None,
    }
}

#[test]
fn a_cross_tree_read_git_cannot_tell_of_says_so_and_why() {
    let command = words(&["dotnet", "test", r".tmp\probe"]);
    let mut facts = reading_the_sibling();
    facts.gitignored[0].elsewhere[0].untold = Some("git failed".to_owned());
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)),
        Some(
            "gate: not routed: .tmp\\probe is gitignored and its files cannot be sent: the build reads ../b/.tmp/gen.props \
             outside its folder, and git cannot tell whether it is sent: git failed"
                .to_owned()
        )
    );
}

#[test]
fn a_cross_tree_folder_read_is_not_carried_by_one_file_of_it() {
    let command = words(&["dotnet", "build", r".tmp\probe", r"..\b\.tmp\gen\a.cs"]);
    let facts = FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/probe".to_owned(),
            files: Ok(vec![(".tmp/probe/Probe.csproj".to_owned(), 1)]),
            elsewhere: vec![unsent_in(Some(0), ".tmp/gen")],
        }],
        sibling_gitignored: vec![(
            sibling_root("b"),
            GitignoredInput {
                path: ".tmp/gen/a.cs".to_owned(),
                files: Ok(vec![(".tmp/gen/a.cs".to_owned(), 1)]),
                elsewhere: Vec::new(),
            },
        )],
        ..FakeFacts::with_siblings("", &["b"], &["b"])
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)),
        Some(
            "gate: not routed: .tmp\\probe is gitignored and its files cannot be sent: the build reads ../b/.tmp/gen outside \
             its folder, which is not sent"
                .to_owned()
        )
    );
}

#[test]
fn a_pair_whose_one_tree_is_past_the_caps_alone_says_the_single_tree_line() {
    let command = words(&["dotnet", "test", r".tmp\probe"]);
    let facts = FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/probe".to_owned(),
            files: Ok(probe_files(2100, 1)),
            elsewhere: Vec::new(),
        }],
        ..FakeFacts::with_siblings("", &["b"], &["b"])
    };
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)),
        Some(format!("gate: not routed: {}", past_cap("1 MiB in 2100 files")))
    );
}

/// A pair case's facts: the main tree's `.tmp/probe` carries `.tmp/probe/Probe.csproj` and its build reads the
/// sibling b's `.tmp/gen.props`, which b neither sends nor reports not ignored; b's `.tmp/s.props` carries itself.
fn reading_the_sibling() -> FakeFacts {
    FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/probe".to_owned(),
            files: Ok(vec![(".tmp/probe/Probe.csproj".to_owned(), 1)]),
            elsewhere: vec![unsent_in(Some(0), ".tmp/gen.props")],
        }],
        sibling_gitignored: vec![(
            sibling_root("b"),
            GitignoredInput {
                path: ".tmp/gen.props".to_owned(),
                files: Ok(vec![(".tmp/gen.props".to_owned(), 1)]),
                elsewhere: Vec::new(),
            },
        )],
        ..FakeFacts::with_siblings("", &["b"], &["b"])
    }
}

#[test]
fn a_cross_tree_read_the_run_carries_in_that_tree_routes() {
    let command = words(&["dotnet", "test", r".tmp\probe", r"-p:Extra=..\b\.tmp\gen.props"]);
    let facts = reading_the_sibling();
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.inputs, marked(&[".tmp/probe/Probe.csproj"]));
    assert_eq!(sibling_inputs(&run), [marked(&[".tmp/gen.props"])]);
}

#[test]
fn a_cross_tree_read_the_run_does_not_carry_keeps_the_command_here_saying_so() {
    let command = words(&["dotnet", "test", r".tmp\probe"]);
    let facts = reading_the_sibling();
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)),
        Some(
            "gate: not routed: .tmp\\probe is gitignored and its files cannot be sent: the build reads ../b/.tmp/gen.props \
             outside its folder, which is not sent"
                .to_owned()
        )
    );
}

#[test]
fn a_worktree_whose_siblings_are_all_absent_carries_as_a_single_repo() {
    let command = words(&["dotnet", "test", r".tmp\probe"]);
    let facts = FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/probe".to_owned(),
            files: Ok(vec![(".tmp/probe/Probe.csproj".to_owned(), 1)]),
            elsewhere: Vec::new(),
        }],
        ..FakeFacts::with_siblings("", &["b"], &[])
    };
    let run = routed(decide(&heavy(&command), &facts));
    assert!(run.siblings.is_empty(), "{:?}", run.siblings);
    assert_eq!(run.inputs, marked(&[".tmp/probe/Probe.csproj"]));
}

#[test]
fn a_pinned_run_carries_a_gitignored_input() {
    let command = words(&["dotnet", "test", ".tmp/probe/Probe.csproj"]);
    let facts = carrying(&[], &[(".tmp/probe/Probe.csproj", &PROBE)]);
    let run = routed(decide(&pinned_to(&command, "builder-1"), &facts));
    assert_eq!(run.inputs, marked(&PROBE));
}

#[test]
fn a_pinned_run_past_the_size_cap_cannot_route_saying_why() {
    let command = words(&["dotnet", "test", r".tmp\probe"]);
    let facts = probe_of(past_bytes());
    assert_eq!(
        local_line(&decide(&pinned_to(&command, "builder-1"), &facts)),
        Some(format!(
            "gate: --builder builder-1 cannot route this run: {}",
            past_cap("65 MiB in 2 files")
        ))
    );
}

#[test]
fn a_pinned_pair_run_carries_a_gitignored_input() {
    let command = words(&["dotnet", "test", r".tmp\probe"]);
    let run = routed(decide(&pinned_to(&command, "builder-1"), &pair_probe()));
    assert_eq!(run.inputs, marked(&[".tmp/probe/Probe.csproj"]));
}

/// A macOS builder `mac-1`, then a Windows builder `win-2`, both running `yaat`'s `dotnet test` commands.
const MAC_THEN_WINDOWS_PAIR: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}},
    {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet test*"]}}]"#;

/// A Windows builder `win-2`, then a macOS builder `mac-1`, both running `yaat`'s `dotnet test` commands.
const WINDOWS_THEN_MAC_PAIR: &str = r#"[{"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet test*"]}},
    {"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}}]"#;

/// A macOS builder `mac-1`, then a Windows builder `win-2`, both running `yaat`'s `dotnet build` commands.
const MAC_THEN_WINDOWS_BUILD: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet build*"]}},
    {"host": "win-2", "os": "windows", "repos": {"yaat": ["dotnet build*"]}}]"#;

/// The one builder `mac-1`, a macOS one running `yaat`'s `dotnet test` commands.
const MAC_ONLY_TEST: &str = r#"[{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["dotnet test*"]}}]"#;

/// A routing file whose `host`, `builder-1`, lists the repos `host_repos` and allows the sibling `b`, with the
/// `builders` entries `builders` and the other keys `extra`, each with its leading comma.
fn pair_config(host_repos: &str, builders: &str, extra: &str) -> Config {
    Config::parse(&format!(
        r#"{{"host": "builder-1", "repos": {host_repos}, "siblings": {{"yaat": ["b"]}}{extra}, "builders": {builders}}}"#
    ))
    .expect("usable")
}

/// The `host` listing of [`pair_config`] whose host runs `yaat`'s dotnet commands too.
const PAIR_HOST: &str = r#"{"yaat": ["dotnet *"]}"#;

/// The sibling pair's facts of [`pair_probe`] under [`pair_config`], its host listing [`PAIR_HOST`].
fn pair_facts(builders: &str, extra: &str) -> FakeFacts {
    pair_facts_listing(PAIR_HOST, builders, extra)
}

/// [`pair_facts`] whose host lists the repos `host_repos`.
fn pair_facts_listing(host_repos: &str, builders: &str, extra: &str) -> FakeFacts {
    FakeFacts {
        config: Ok(Some(pair_config(host_repos, builders, extra))),
        ..pair_probe()
    }
}

#[test]
fn a_pair_run_that_carries_a_gitignored_input_stays_on_the_mac() {
    let command = words(&["dotnet", "test", ".tmp/probe"]);
    let facts = pair_facts(MAC_THEN_WINDOWS_PAIR, "");
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1", "the Mac takes a pair's carried input");
    assert_eq!(run.inputs, marked(&[".tmp/probe/Probe.csproj"]), "the input is still carried");
    assert_eq!(
        later_aliases(&run),
        ["win-2", "builder-1"],
        "the Windows builders are still later candidates"
    );
}

#[test]
fn a_pair_run_with_declared_inputs_stays_on_the_mac() {
    let facts = pair_facts(MAC_THEN_WINDOWS_PAIR, r#", "inputs": {"yaat": [".tmp/probe/**"]}"#);
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));
    assert_eq!(run.builder.alias, "mac-1", "the Mac takes a pair's declared input");
    assert_eq!(run.inputs, [".tmp/probe/**"]);
    assert_eq!(later_aliases(&run), ["win-2", "builder-1"]);
}

#[test]
fn a_pair_run_with_no_inputs_still_goes_to_the_mac() {
    let facts = pair_facts(MAC_THEN_WINDOWS_PAIR, "");
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));
    assert_eq!(run.builder.alias, "mac-1", "a pair carrying nothing still goes to the Mac");
    assert!(run.inputs.is_empty(), "{:?}", run.inputs);
}

#[test]
fn a_single_repo_run_with_inputs_still_goes_to_the_mac() {
    let facts = FakeFacts {
        config: Ok(Some(pair_config(
            PAIR_HOST,
            MAC_THEN_WINDOWS_PAIR,
            r#", "inputs": {"yaat": [".tmp/probe/**"]}"#,
        ))),
        ..FakeFacts::at_root()
    };
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));
    assert_eq!(run.builder.alias, "mac-1", "no siblings, so the Mac still takes its inputs");
}

#[test]
fn a_pair_run_pinned_to_the_mac_that_carries_inputs_is_kept() {
    let command = words(&["dotnet", "test", ".tmp/probe"]);
    let facts = pair_facts(MAC_THEN_WINDOWS_PAIR, "");
    let run = routed(decide(&pinned_to(&command, "mac-1"), &facts));
    assert_eq!(run.builder.alias, "mac-1", "the pin keeps the Mac");
    assert_eq!(run.inputs, marked(&[".tmp/probe/Probe.csproj"]), "the input is still carried");
}

#[test]
fn a_later_mac_candidate_takes_a_pair_run_that_carries_inputs() {
    let command = words(&["dotnet", "test", ".tmp/probe"]);
    let facts = pair_facts(WINDOWS_THEN_MAC_PAIR, "");
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "win-2");
    assert_eq!(later_aliases(&run), ["mac-1", "builder-1"]);
    let later = later_of(&run, 0, &command, &facts).expect("the Mac takes a pair's inputs as a later candidate");
    assert_eq!(later.builder.alias, "mac-1");
    assert_eq!(later.inputs, marked(&[".tmp/probe/Probe.csproj"]), "the input is still carried");
}

#[test]
fn a_pair_run_that_carries_inputs_with_only_a_mac_builder_goes_to_the_mac() {
    let command = words(&["dotnet", "test", ".tmp/probe"]);
    let facts = pair_facts_listing(r#"{"other": ["*"]}"#, MAC_ONLY_TEST, "");
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1", "the one builder takes the pair's inputs");
    assert!(run.later.is_empty(), "{:?}", later_aliases(&run));
}

#[test]
fn a_pair_run_where_only_a_sibling_carries_inputs_stays_on_the_mac() {
    let word = "-p:CustomBeforeMicrosoftCommonTargets=../b/.tmp/probe/probe.targets";
    let command = words(&["dotnet", "build", word]);
    let facts = FakeFacts {
        config: Ok(Some(pair_config(PAIR_HOST, MAC_THEN_WINDOWS_BUILD, ""))),
        ..pair_probe_with(&[".tmp/probe/probe.targets"])
    };
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder.alias, "mac-1", "the Mac takes a sibling's carried input");
    assert!(run.inputs.is_empty(), "{:?}", run.inputs);
    assert_eq!(sibling_inputs(&run), [marked(&[".tmp/probe/probe.targets"])]);
}

#[test]
fn a_word_outside_the_worktree_wins_over_a_gitignored_input() {
    let command = words(&["dotnet", "test", ".tmp/p.csproj", r"..\other\x.csproj"]);
    let facts = ignoring("", &[".tmp/p.csproj"]);
    assert_eq!(
        local_line(&decide(&heavy(&command), &facts)).as_deref(),
        Some(r"gate: not routed: ..\other\x.csproj is outside the worktree")
    );
    assert!(facts.gitignored_asked.borrow().is_empty(), "{:?}", facts.gitignored_asked);
}

/// The routing file whose macOS entry `mac-1` runs `yaat`'s dotnet commands, brings back `bin/**` and cross-builds the
/// repos `cross` names; `host` lists the repo too.
fn cross_routing(cross: &str) -> Config {
    let mac = format!(
        r#"[{{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"yaat": ["dotnet *"]}}, "outputs": {{"yaat": ["**/bin/**"]}},
             "crossBuild": {cross}}}]"#
    );
    with_builders(r#"{"yaat": ["*"]}"#, &mac)
}

/// The facts of a worktree at the root whose routing file is `config` and whose builder trees give a path-map word.
fn cross_facts(config: Config) -> FakeFacts {
    FakeFacts {
        given_trees: Some(vec![("/m/work/k".to_owned(), ROOT.to_owned())]),
        ..FakeFacts::with_config(config)
    }
}

/// The two words the stamp adds to a routed build's words, as `run` carries them: the source revision, then the path map.
fn stamp_words(run: &RemoteRun) -> Vec<String> {
    let stamped: Vec<String> = run
        .words
        .iter()
        .filter(|word| word.starts_with("-p:SourceRevisionId=") || word.starts_with("-p:PathMap="))
        .cloned()
        .collect();
    assert_eq!(stamped.len(), 2, "the stamp's two words: {:?}", run.words);
    assert_eq!(stamped[0], stamp());
    stamped
}

#[test]
fn a_dotnet_build_to_an_opted_in_mac_gets_a_cross_build_of_its_target_configuration_and_properties() {
    let command = words(&[
        "dotnet",
        "build",
        "src/App/App.csproj",
        "-c",
        "Release",
        "-p:Foo=1",
        "--property",
        "Bar=2",
        "/p:Baz=3",
    ]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));

    let cross = run.cross_build.clone().expect("a cross build");
    assert_eq!(cross.rid, "win-x64");
    let mut expected = words(&[
        "dotnet",
        "build",
        "src/App/App.csproj",
        "-c",
        "Release",
        "-r",
        "win-x64",
        "-p:AppHostRuntimeIdentifier=win-x64",
        "-p:Foo=1",
        "--property",
        "Bar=2",
        "/p:Baz=3",
    ]);
    expected.extend(stamp_words(&run));
    assert_eq!(cross.words, expected);
    assert_eq!(run.cross_build_blocked, None);
    assert_eq!(run.lines(), Vec::<String>::new());
}

#[test]
fn a_run_in_a_later_work_folder_maps_that_folder_in_its_cross_build_too() {
    let command = words(&["dotnet", "build", "src/App/App.csproj", "-c", "Release"]);
    // The Mac's tree laid out in the fixture worktree's own work folder, as the builder's profile lays it out.
    let facts = FakeFacts {
        given_trees: Some(vec![(format!("/m/work/{}/", work_folder_key(ROOT)), r"X:\dev\yaat.wt\a\".to_owned())]),
        ..cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))
    };
    let run = routed(decide(&heavy(&command), &facts));
    let lane = run.for_lane(2);

    let path_map = |words: &[String]| {
        words
            .iter()
            .find(|word| word.starts_with("-p:PathMap="))
            .cloned()
            .expect("a path-map word")
    };
    let cross = lane.cross_build.as_ref().expect("a cross build");
    assert_ne!(path_map(&lane.words), path_map(&run.words), "the lane maps its own folder");
    assert!(path_map(&lane.words).contains(&format!("{}-2", run.key)), "{:?}", lane.words);
    assert_eq!(path_map(&cross.words), path_map(&lane.words), "the cross build maps the same folder");
}

#[test]
fn a_cross_build_step_marks_a_carried_property() {
    let facts = FakeFacts {
        gitignored: vec![GitignoredInput {
            path: ".tmp/a.targets".to_owned(),
            files: Ok(vec![(".tmp/a.targets".to_owned(), 1)]),
            elsewhere: Vec::new(),
        }],
        ..cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))
    };
    let command = words(&["dotnet", "build", "src/App/App.csproj", "-p:Custom=.tmp/a.targets"]);

    let run = routed(decide(&heavy(&command), &facts));

    let cross = run.cross_build.expect("a cross build");
    let marked = "-p:Custom={gate-folder}/.tmp/a.targets";
    assert!(cross.words.iter().any(|word| word == marked), "{:?}", cross.words);
}

#[test]
fn a_dotnet_test_to_an_opted_in_mac_gets_a_cross_build_and_debug_when_no_configuration_is_named() {
    let command = words(&["dotnet", "test", "tests/A.Tests"]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));

    let cross = run.cross_build.clone().expect("a cross build");
    let mut expected = words(&[
        "dotnet",
        "build",
        "tests/A.Tests",
        "-c",
        "Debug",
        "-r",
        "win-x64",
        "-p:AppHostRuntimeIdentifier=win-x64",
    ]);
    expected.extend(stamp_words(&run));
    assert_eq!(cross.words, expected, "build, never test");
}

#[test]
fn a_dotnet_build_naming_no_target_gets_a_cross_build_without_one() {
    let command = words(&["dotnet", "build"]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));

    let cross = run.cross_build.clone().expect("a cross build");
    let mut expected = words(&["dotnet", "build", "-c", "Debug", "-r", "win-x64", "-p:AppHostRuntimeIdentifier=win-x64"]);
    expected.extend(stamp_words(&run));
    assert_eq!(cross.words, expected);
}

#[test]
fn a_cross_build_names_its_app_host_s_runtime_so_its_restore_fetches_the_app_host() {
    assert_eq!(
        cross_words(&["dotnet", "test", "--project", "tests/A.Tests/A.Tests.csproj", "-c", "Release"]),
        words(&[
            "dotnet",
            "build",
            "tests/A.Tests/A.Tests.csproj",
            "-c",
            "Release",
            "-r",
            "win-x64",
            "-p:AppHostRuntimeIdentifier=win-x64",
        ])
    );
    assert_eq!(
        cross_words(&[
            "dotnet",
            "test",
            "--project",
            "tests/A.Tests/A.Tests.csproj",
            "-c",
            "Release",
            "-p:AppHostRuntimeIdentifier=win-arm64",
        ]),
        words(&[
            "dotnet",
            "build",
            "tests/A.Tests/A.Tests.csproj",
            "-c",
            "Release",
            "-r",
            "win-x64",
            "-p:AppHostRuntimeIdentifier=win-x64",
            "-p:AppHostRuntimeIdentifier=win-arm64",
        ])
    );
}

/// The output globs of [`reports_routing`]: a bin set, the test reports under the bins, crash dumps and a folder of no
/// bin.
const MIXED_OUTPUTS: [&str; 4] = ["src/Yaat.Client/bin/Debug/**", "tests/*/bin/*/*/TestResults/*.trx", "**/*.dmp", "out/**"];
/// [`MIXED_OUTPUTS`] with the bin set left out.
const NO_BIN_OUTPUTS: [&str; 3] = ["tests/*/bin/*/*/TestResults/*.trx", "**/*.dmp", "out/**"];

/// The globs as a JSON list.
fn json_list(globs: &[&str]) -> String {
    let quoted: Vec<String> = globs.iter().map(|glob| format!("\"{glob}\"")).collect();
    format!("[{}]", quoted.join(", "))
}

/// [`cross_routing`] whose macOS entry brings back `outputs` and, on a failure, `failure_outputs`.
fn mac_routing(cross: &str, outputs: &[&str], failure_outputs: &[&str]) -> Config {
    let (outputs, failure_outputs) = (json_list(outputs), json_list(failure_outputs));
    let mac = format!(
        r#"[{{"host": "mac-1", "os": "macos", "root": "/m", "repos": {{"yaat": ["dotnet *"]}}, "outputs": {{"yaat": {outputs}}},
             "failureOutputs": {{"yaat": {failure_outputs}}}, "crossBuild": {cross}}}]"#
    );
    with_builders(r#"{"yaat": ["*"]}"#, &mac)
}

/// [`mac_routing`] bringing back [`MIXED_OUTPUTS`] and no failure outputs.
fn reports_routing(cross: &str) -> Config {
    mac_routing(cross, &MIXED_OUTPUTS, &[])
}

#[test]
fn a_mac_run_of_an_opted_in_repo_without_a_cross_build_sends_no_bin_glob_and_says_nothing() {
    for command in [
        words(&["dotnet", "run", "--project", "tests/X"]),
        words(&["dotnet", "build", "src/App/App.csproj", "-r", "osx-arm64"]),
        words(&["dotnet", "test", "X.slnx"]),
    ] {
        let run = routed(decide(&heavy(&command), &cross_facts(reports_routing(r#"{"yaat": "win-x64"}"#))));
        assert_eq!(run.cross_build, None, "{command:?}");
        assert_eq!(run.outputs, words(&NO_BIN_OUTPUTS), "{command:?}");
        assert!(run.bins_withheld, "{command:?}");
        assert!(!run.lines().iter().any(|line| line.contains("output")), "{command:?}: {:?}", run.lines());
    }
}

#[test]
fn a_mac_run_of_an_opted_in_repo_without_a_cross_build_withholds_its_bins_whatever_its_globs_name() {
    for globs in [&["**/*.dll"][..], &["src/**"]] {
        let config = mac_routing(r#"{"yaat": "win-x64"}"#, globs, &[]);
        let run = routed(decide(&heavy(&words(&["dotnet", "test", "X.slnx"])), &cross_facts(config)));
        assert!(run.bins_withheld, "{globs:?}: no glob names bin, yet the Mac's bins come back");
        assert_eq!(run.outputs, words(globs), "{globs:?}: the drop is only a best effort");
    }
}

#[test]
fn a_mac_run_whose_bins_are_withheld_drops_its_bin_failure_outputs_too() {
    let config = mac_routing(r#"{"yaat": "win-x64"}"#, &MIXED_OUTPUTS, &["**/bin/**/*.dll", "**/*.dmp"]);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "X.slnx"])), &cross_facts(config)));
    assert!(run.bins_withheld);
    assert_eq!(run.failure_outputs, words(&["**/*.dmp"]));

    let crossed = mac_routing(r#"{"yaat": "win-x64"}"#, &MIXED_OUTPUTS, &["**/bin/**/*.dll", "**/*.dmp"]);
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "src/App/App.csproj"])), &cross_facts(crossed)));
    assert_eq!(run.failure_outputs, words(&["**/bin/**/*.dll", "**/*.dmp"]), "a crossed run keeps them");
}

#[test]
fn a_dropped_no_build_run_of_an_opted_in_repo_withholds_its_bins_and_drops_its_bin_failure_outputs() {
    let config = mac_routing(r#"{"yaat": "win-x64"}"#, &["**/bin/**"], &["**/bin/**", "**/*.trx"]);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "--no-build"])), &cross_facts(config)));

    assert!(run.outputs_withheld, "its outputs are withheld already");
    assert!(run.bins_withheld, "opted in needs no outputs");
    assert_eq!(run.failure_outputs, words(&["**/*.trx"]));
}

#[test]
fn a_dropped_no_build_mac_run_with_a_data_glob_plans_no_cross_build() {
    let config = mac_routing(r#"{"yaat": "win-x64"}"#, &["**/bin/**", ".tmp/*.jsonl"], &[]);
    let command = words(&["dotnet", "test", "--no-build"]);
    let run = routed(decide(&heavy(&command), &cross_facts(config)));

    assert!(run.dropped_no_build, "{:?}", run.words);
    assert!(run.outputs_withheld);
    assert_eq!(run.outputs, words(&[".tmp/*.jsonl"]), "the data glob survives");
    assert!(run.cross_build.is_none(), "a withheld run plans no cross build: {:?}", run.cross_build);
    assert!(run.bins_withheld);
}

#[test]
fn a_mac_run_that_carries_its_cross_build_or_of_a_repo_not_opted_in_keeps_every_glob() {
    let command = words(&["dotnet", "build", "src/App/App.csproj"]);
    for (cross, crosses) in [(r#"{"yaat": "win-x64"}"#, true), (r#"{"other": "win-x64"}"#, false)] {
        let run = routed(decide(&heavy(&command), &cross_facts(reports_routing(cross))));
        assert_eq!(run.cross_build.is_some(), crosses, "{cross}");
        assert_eq!(run.outputs, words(&MIXED_OUTPUTS), "{cross}");
        assert!(!run.bins_withheld, "{cross}");
    }
    let other = routed(decide(
        &heavy(&words(&["dotnet", "run", "--project", "tests/X"])),
        &cross_facts(reports_routing(r#"{"other": "win-x64"}"#)),
    ));
    assert_eq!(other.outputs, words(&MIXED_OUTPUTS), "a repo not opted in");
    assert!(!other.bins_withheld);
}

#[test]
fn a_mac_run_whose_only_glob_is_a_bin_one_sends_no_outputs() {
    let command = words(&["dotnet", "run", "--project", "tests/X"]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));
    assert_eq!(run.outputs, Vec::<String>::new());
    assert!(run.bins_withheld);
    assert!(!run.outputs_withheld, "no --no-build was dropped");
}

/// [`cross_facts`] of [`cross_routing`] opting `yaat` in for `win-x64`, whose disk says the target is `cross_target`.
fn cross_facts_saying(cross_target: CrossTarget) -> FakeFacts {
    FakeFacts {
        cross_target,
        ..cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))
    }
}

/// The targets the decision asked the disk about ([`FakeFacts::cross_targets_asked`]), in order.
fn targets_asked(facts: &FakeFacts) -> Vec<Option<String>> {
    facts.cross_targets_asked.borrow().clone()
}

/// What the disk says of a folder that holds two projects.
fn two_projects() -> CrossTarget {
    CrossTarget::NotOneProject("src/Two holds more than one project file".to_owned())
}

#[test]
fn a_bare_dotnet_test_in_a_folder_the_disk_calls_a_solution_gets_no_cross_build_and_says_so() {
    let facts = cross_facts_saying(CrossTarget::Solution);
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));

    assert_eq!(run.cross_build, None);
    assert_eq!(run.cross_build_blocked, Some(CrossBlocked::Solution(None)));
    assert_eq!(
        run.lines(),
        ["gate: no cross build: the command's folder is a solution, which cannot be built for one runtime"]
    );
    assert_eq!(targets_asked(&facts), [None], "asked once, of the gate's folder");
}

#[test]
fn a_dotnet_test_naming_a_solution_gets_no_cross_build_without_a_disk_question() {
    let facts = cross_facts_saying(CrossTarget::OneProject);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "X.slnx"])), &facts));

    assert_eq!(run.cross_build, None);
    assert_eq!(run.cross_build_blocked, Some(CrossBlocked::Solution(Some("X.slnx".to_owned()))));
    assert_eq!(
        run.lines(),
        ["gate: no cross build: X.slnx is a solution, which cannot be built for one runtime"]
    );
    assert_eq!(targets_asked(&facts), Vec::<Option<String>>::new(), "the extension says it");
}

#[test]
fn a_dotnet_test_of_a_folder_the_disk_calls_one_project_carries_the_cross_build() {
    let facts = cross_facts_saying(CrossTarget::OneProject);
    let run = routed(decide(&heavy(&words(&["dotnet", "test", "tests/A.Tests"])), &facts));

    assert!(run.cross_build.is_some(), "{run:?}");
    assert_eq!(run.cross_build_blocked, None);
    assert_eq!(
        targets_asked(&facts),
        [Some("tests/A.Tests".to_owned())],
        "asked once, of the target the cross build names"
    );
}

#[test]
fn a_dotnet_build_naming_a_project_file_asks_the_disk_nothing() {
    let facts = cross_facts_saying(two_projects());
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "src/App/App.csproj"])), &facts));

    assert!(run.cross_build.is_some(), "{run:?}");
    assert_eq!(targets_asked(&facts), Vec::<Option<String>>::new(), "the extension says it");
}

#[test]
fn a_dotnet_build_of_a_folder_the_disk_calls_not_one_project_gets_no_cross_build_and_says_why_on_one_line() {
    let facts = cross_facts_saying(two_projects());
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "src/Two"])), &facts));

    assert_eq!(run.cross_build, None);
    assert_eq!(
        run.cross_build_blocked,
        Some(CrossBlocked::NotOneProject {
            target: Some("src/Two".to_owned()),
            why: "src/Two holds more than one project file".to_owned(),
        })
    );
    assert_eq!(
        run.lines(),
        ["gate: no cross build: src/Two does not name one project (src/Two holds more than one project file)"]
    );
    assert_eq!(targets_asked(&facts), [Some("src/Two".to_owned())]);

    let bare = routed(decide(&heavy(&words(&["dotnet", "build"])), &cross_facts_saying(two_projects())));
    assert_eq!(
        bare.lines(),
        ["gate: no cross build: the command's folder does not name one project (src/Two holds more than one project file)"]
    );
}

#[test]
fn a_dotnet_build_naming_an_empty_project_gets_no_cross_build_and_says_so() {
    let facts = cross_facts_saying(CrossTarget::OneProject);
    let run = routed(decide(&heavy(&words(&["dotnet", "build", "--project", ""])), &facts));

    assert_eq!(run.cross_build, None);
    assert_eq!(run.cross_build_blocked, Some(CrossBlocked::EmptyProject));
    assert_eq!(run.lines(), ["gate: no cross build: the command names an empty project"]);
    assert_eq!(
        targets_asked(&facts),
        Vec::<Option<String>>::new(),
        "never the gate's folder in its place"
    );
}

#[test]
fn a_repo_not_opted_in_asks_the_disk_nothing_of_its_target() {
    let facts = FakeFacts {
        cross_target: CrossTarget::Solution,
        ..cross_facts(cross_routing(r#"{"other": "win-x64"}"#))
    };
    let run = routed(decide(&heavy(&words(&["dotnet", "test"])), &facts));

    assert_eq!(run.cross_build_blocked, None);
    assert_eq!(targets_asked(&facts), Vec::<Option<String>>::new());
}

#[test]
fn no_cross_build_for_a_dropped_no_build_another_command_or_a_build_that_sets_its_runtime_or_output_by_property() {
    for command in [
        words(&["dotnet", "test", "--no-build", "tests/A.Tests"]),
        words(&["dotnet", "publish", "src/App/App.csproj"]),
        words(&["dotnet", "build", "src/App/App.csproj", "-p:RuntimeIdentifier=osx-arm64"]),
        words(&["dotnet", "build", "src/App/App.csproj", "-p:OutputPath=out"]),
        words(&["pwsh", "-File", "b.ps1", "--", "dotnet", "build"]),
    ] {
        let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));
        assert_eq!(run.cross_build, None, "{command:?}");
        assert_eq!(run.cross_build_blocked, None, "{command:?}: no line");
    }
}

#[test]
fn each_blocking_word_keeps_a_build_from_its_cross_build_and_says_so() {
    for word in [
        "-a",
        "--arch",
        "--os",
        "--ucr",
        "--use-current-runtime",
        "-r",
        "--runtime",
        "-o",
        "--output",
        "--artifacts-path",
    ] {
        let command = words(&["dotnet", "build", "src/App/App.csproj", word, "x64"]);
        let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));
        assert_eq!(run.cross_build, None, "{word}");
        assert_eq!(run.cross_build_blocked, Some(CrossBlocked::Word(word.to_owned())), "{word}");
        assert_eq!(run.lines(), [format!("gate: no cross build for this command: it names {word}")], "{word}");
    }
}

#[test]
fn no_cross_build_on_a_windows_builder_or_for_a_repo_not_opted_in() {
    let windows = with_builders(
        r#"{"yaat": ["*"]}"#,
        concat!(
            r#"[{"host": "win-1", "os": "windows", "repos": {"yaat": ["dotnet *"]}, "outputs": {"yaat": ["**/bin/**"]}, "#,
            r#""crossBuild": {"yaat": "win-x64"}}]"#
        ),
    );
    let command = words(&["dotnet", "build", "src/App/App.csproj", "-o", "out"]);
    for config in [windows, cross_routing(r#"{"other": "win-x64"}"#), cross_routing(r#"{"yaat": "win x64"}"#)] {
        let run = routed(decide(&heavy(&command), &cross_facts(config)));
        assert_eq!(run.cross_build, None);
        assert_eq!(run.cross_build_blocked, None, "a blocking word says nothing without the opt-in");
    }
}

#[test]
fn a_value_of_a_known_option_is_never_the_cross_build_s_target() {
    let command = words(&["dotnet", "test", "--blame-hang-timeout", "10m", "tests/A.Tests"]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));

    let cross = run.cross_build.clone().expect("a cross build");
    let mut expected = words(&[
        "dotnet",
        "build",
        "tests/A.Tests",
        "-c",
        "Debug",
        "-r",
        "win-x64",
        "-p:AppHostRuntimeIdentifier=win-x64",
    ]);
    expected.extend(stamp_words(&run));
    assert_eq!(cross.words, expected, "10m is the timeout's value");
}

#[test]
fn a_property_list_after_a_bare_property_switch_is_no_target() {
    let command = words(&["dotnet", "build", "--property", "Bar=2"]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));

    let cross = run.cross_build.clone().expect("a cross build");
    let mut expected = words(&[
        "dotnet",
        "build",
        "-c",
        "Debug",
        "-r",
        "win-x64",
        "-p:AppHostRuntimeIdentifier=win-x64",
        "--property",
        "Bar=2",
    ]);
    expected.extend(stamp_words(&run));
    assert_eq!(cross.words, expected);
}

/// The cross build's words of the routed `command` to the opted-in mac, the stamp's two words left out.
fn cross_words(command: &[&str]) -> Vec<String> {
    let run = routed(decide(&heavy(&words(command)), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));
    let stamped = stamp_words(&run);
    let cross = run.cross_build.expect("a cross build");
    let kept = cross.words.len() - stamped.len();
    assert_eq!(cross.words[kept..], stamped[..], "the stamp's words end the cross build's");
    cross.words[..kept].to_vec()
}

#[test]
fn a_true_or_false_after_an_optional_boolean_switch_is_its_value_and_any_other_word_is_not() {
    for (command, target) in [
        (&["dotnet", "build", "--self-contained", "false", "App.csproj"][..], "App.csproj"),
        (&["dotnet", "build", "--self-contained", "App.csproj"], "App.csproj"),
        (&["dotnet", "build", "--self-contained", "FALSE", "src/App"], "src/App"),
        (&["dotnet", "build", "--sc", "true", "src/App"], "src/App"),
        (&["dotnet", "build", "--interactive", "false", "src/App"], "src/App"),
        (&["dotnet", "build", "--sc", "src/App"], "src/App"),
    ] {
        assert_eq!(
            cross_words(command),
            words(&[
                "dotnet",
                "build",
                target,
                "-c",
                "Debug",
                "-r",
                "win-x64",
                "-p:AppHostRuntimeIdentifier=win-x64"
            ]),
            "{command:?}"
        );
    }
}

#[test]
fn a_test_s_short_s_names_its_settings_and_is_never_carried_while_its_long_source_is() {
    assert_eq!(
        cross_words(&["dotnet", "test", "-s", "ci.runsettings", "tests/A.Tests"]),
        words(&[
            "dotnet",
            "build",
            "tests/A.Tests",
            "-c",
            "Debug",
            "-r",
            "win-x64",
            "-p:AppHostRuntimeIdentifier=win-x64"
        ])
    );
    assert_eq!(
        cross_words(&["dotnet", "test", "-s:ci.runsettings", "--source", "feed", "tests/A.Tests"]),
        words(&[
            "dotnet",
            "build",
            "tests/A.Tests",
            "-c",
            "Debug",
            "-r",
            "win-x64",
            "-p:AppHostRuntimeIdentifier=win-x64",
            "--source",
            "feed"
        ])
    );
}

#[test]
fn the_words_after_the_dotnet_command_s_own_separator_are_neither_options_targets_nor_carried() {
    assert_eq!(
        cross_words(&["dotnet", "test", "tests/A.Tests", "--", "RunConfiguration.X=1"]),
        words(&[
            "dotnet",
            "build",
            "tests/A.Tests",
            "-c",
            "Debug",
            "-r",
            "win-x64",
            "-p:AppHostRuntimeIdentifier=win-x64"
        ])
    );
    assert_eq!(
        cross_words(&["dotnet", "test", "--", "--made-up-switch", "-p:Foo=1"]),
        words(&["dotnet", "build", "-c", "Debug", "-r", "win-x64", "-p:AppHostRuntimeIdentifier=win-x64"])
    );
}

#[test]
fn an_option_the_gate_does_not_know_keeps_a_build_from_its_cross_build_and_says_so() {
    let command = words(&["dotnet", "build", "--made-up-switch", "App.csproj"]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));

    assert_eq!(run.cross_build, None);
    assert_eq!(run.cross_build_blocked, Some(CrossBlocked::Word("--made-up-switch".to_owned())));
    assert_eq!(run.lines(), ["gate: no cross build for this command: it names --made-up-switch"]);
}

#[test]
fn a_cross_build_carries_the_framework_and_source_in_each_spelling() {
    let command = words(&[
        "dotnet",
        "build",
        "src/App/App.csproj",
        "-f",
        "net8.0",
        "--source=https://a.test/v3/index.json",
        "--framework:net9.0",
        "-s",
        "feed",
        "--framework",
        "net10.0",
        "-s:other",
        "-f=net11.0",
        "--source",
        "third",
    ]);
    let run = routed(decide(&heavy(&command), &cross_facts(cross_routing(r#"{"yaat": "win-x64"}"#))));

    let cross = run.cross_build.clone().expect("a cross build");
    let mut expected = words(&[
        "dotnet",
        "build",
        "src/App/App.csproj",
        "-c",
        "Debug",
        "-r",
        "win-x64",
        "-p:AppHostRuntimeIdentifier=win-x64",
        "-f",
        "net8.0",
        "--source=https://a.test/v3/index.json",
        "--framework:net9.0",
        "-s",
        "feed",
        "--framework",
        "net10.0",
        "-s:other",
        "-f=net11.0",
        "--source",
        "third",
    ]);
    expected.extend(stamp_words(&run));
    assert_eq!(cross.words, expected);
}

#[test]
fn the_current_runtime_switch_in_either_spelling_builds_out_of_place() {
    let build = |extra: &[&str]| {
        let mut given = vec!["dotnet", "build", "src/App/App.csproj"];
        given.extend(extra);
        gate_router::builds_in_place(&words(&given))
    };
    assert!(build(&[]), "the plain build builds in place");
    assert!(!build(&["--ucr"]));
    assert!(!build(&["--use-current-runtime"]));
}

/// `yaat` routed on `host` and named by `commits`, with the routing file's `rest` after them.
fn commits_config(host_repos: &str, rest: &str) -> Config {
    Config::parse(&format!(r#"{{"host": "builder-1", "repos": {host_repos}, "commits": ["yaat"]{rest}}}"#)).expect("usable")
}

/// The commit stage `route` decided on, which must be one.
fn staged(route: Route) -> RemoteRun {
    assert!(matches!(route, Route::Stage(_)), "the commit has no stage: {:?}", local_line(&route));
    match route {
        Route::Stage(run) => *run,
        Route::Local { .. } | Route::Refused(_) | Route::Routed(_) => unreachable!("asserted to stage"),
    }
}

#[test]
fn a_commit_stage_routes_before_stays_local() {
    let command = words(&["git", "commit", "-m", "x"]);
    let facts = FakeFacts {
        commit_stage: true,
        ..FakeFacts::with_config(commits_config(r#"{"yaat": ["dotnet *"]}"#, ""))
    };

    let run = staged(decide(&heavy(&command), &facts));

    assert_eq!(run.words, ["prek", "run", "--hook-stage", "pre-commit"], "no file list");
    assert_eq!(run.builder.alias, "builder-1");
    assert_eq!(run.subfolder, "", "the hooks run at the worktree's root");
    assert!(
        run.outputs.is_empty() && run.failure_outputs.is_empty() && run.inputs.is_empty(),
        "{run:?}"
    );
    assert!(run.send.is_none() && run.desktop.is_none(), "{run:?}");
}

#[test]
fn an_ineligible_commit_stays_local() {
    let command = words(&["git", "commit", "-m", "x"]);
    let facts = FakeFacts::with_config(commits_config(r#"{"yaat": ["dotnet *"]}"#, ""));

    assert_eq!(decide(&heavy(&command), &facts), SILENT);
}

#[test]
fn a_commit_stage_never_picks_a_macos_builder() {
    let command = words(&["git", "commit", "-m", "x"]);
    let mac_then_windows = r#", "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["*"]}},
        {"host": "win-2", "os": "windows", "repos": {"yaat": ["*"]}}]"#;
    let both = FakeFacts {
        commit_stage: true,
        ..FakeFacts::with_config(commits_config(r#"{"other": ["*"]}"#, mac_then_windows))
    };
    let mac_only = r#", "builders": [{"host": "mac-1", "os": "macos", "root": "/m", "repos": {"yaat": ["*"]}}]"#;
    let only_mac = FakeFacts {
        commit_stage: true,
        ..FakeFacts::with_config(commits_config(r#"{"other": ["*"]}"#, mac_only))
    };

    let run = staged(decide(&heavy(&command), &both));

    assert_eq!(run.builder.alias, "win-2", "the Mac listed first is passed over");
    assert!(run.later.is_empty(), "no Mac is a later candidate: {:?}", run.later);
    assert_eq!(
        decide(&heavy(&command), &only_mac),
        SILENT,
        "with only a Mac, the commit runs as it would with no stage"
    );
}

/// The paths [`named_tree_paths`] gives `words` below the gate's folder `prefix` with no sibling, each in the worktree.
fn worktree_paths(words: &[String], prefix: &str) -> Vec<String> {
    named_tree_paths(words, prefix, &[])
        .into_iter()
        .map(|(tree, path)| {
            assert_eq!(tree, None, "{path} is in the worktree");
            path
        })
        .collect()
}

#[test]
fn named_tree_paths_takes_every_value_after_the_program_word_past_a_separator() {
    let named = worktree_paths(
        &words(&["dotnet", "run", "--project", "src/A", "--", "--in", ".tmp/a.jsonl", "--out=.tmp/r.txt"]),
        "",
    );

    assert_eq!(named, ["run", "src/A", ".tmp/a.jsonl", ".tmp/r.txt"]);
}

#[test]
fn named_tree_paths_skips_a_dotnet_output_option_value() {
    let command = words(&[
        "dotnet",
        "test",
        "--results-directory",
        ".tmp/tr",
        "-bl:.tmp/b.binlog",
        "--",
        "--out",
        ".tmp/x",
    ]);

    assert_eq!(worktree_paths(&command, ""), ["test", ".tmp/x"]);
}

#[test]
fn named_tree_paths_never_returns_the_program_word() {
    assert_eq!(worktree_paths(&words(&[".tmp/tool.exe", "x", ".tmp/a.jsonl"]), ""), ["x", ".tmp/a.jsonl"]);
}

#[test]
fn named_tree_paths_never_returns_script_text() {
    assert_eq!(
        worktree_paths(&words(&["pwsh", "-c", "Get-Content .tmp/a.jsonl"]), ""),
        Vec::<String>::new()
    );
}

#[test]
fn named_tree_paths_leaves_out_paths_outside_the_worktree() {
    assert_eq!(
        worktree_paths(&words(&["tool.exe", r"C:\elsewhere\a", "../outside"]), ""),
        Vec::<String>::new()
    );
}

#[test]
fn named_tree_paths_says_a_duplicate_once() {
    assert_eq!(
        worktree_paths(&words(&["tool.exe", ".tmp/a.jsonl", "./.tmp/a.jsonl", r".tmp\a.jsonl"]), ""),
        [".tmp/a.jsonl"]
    );
}

#[test]
fn named_tree_paths_joins_a_path_below_the_gate_folder() {
    assert_eq!(worktree_paths(&words(&["tool.exe", "a.txt", "../b.txt"]), "sub/"), ["sub/a.txt", "b.txt"]);
}

/// The world-of-intrigue mock shot: a page in a gitignored mock folder, and an output beside it.
const MOCK_SHOT: [&str; 8] = [
    "pwsh",
    "-NoProfile",
    "-File",
    "tools/mock-shoot.ps1",
    "-Page",
    ".tmp/mocks/a-src/index.html",
    "-Out",
    ".tmp/mock-out/a.png",
];

/// A gate at the root, under a routing file routing every command of `yaat` whose `carriedFolders` is `table`, or that
/// has none.
fn carrying_folders(table: Option<&str>) -> FakeFacts {
    let text = match table {
        Some(table) => format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "carriedFolders": {table}}}"#),
        None => r#"{"host": "builder-1", "repos": {"yaat": ["*"]}}"#.to_owned(),
    };
    FakeFacts {
        config: Ok(Some(Config::parse(&text).expect("usable"))),
        ..FakeFacts::at("")
    }
}

#[test]
fn a_word_naming_a_file_in_a_carried_folder_carries_the_folder_in_the_run_s_inputs() {
    let facts = carrying_folders(Some(r#"{"YAAT": [".tmp/mocks/*-src"]}"#));
    let run = routed(decide(&heavy(&words(&MOCK_SHOT)), &facts));
    assert_eq!(
        run.inputs,
        marked(&[".tmp/mocks/a-src/**"]),
        "the folder alone, nothing for .tmp/mock-out"
    );
}

#[test]
fn each_spelling_of_a_carried_folder_s_path_carries_it_once() {
    let facts = carrying_folders(Some(r#"{"yaat": [".tmp/mocks/*-src"]}"#));
    let command = words(&[
        "pwsh",
        "-File",
        "tools/mock-shoot.ps1",
        r"-Page:.tmp\mocks\a-src\index.html",
        "./.tmp/mocks/a-src/models/m.glb",
        ".tmp/mocks/b-src/",
        ".tmp/mocks/a-src",
    ]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.inputs, marked(&[".tmp/mocks/a-src/**", ".tmp/mocks/b-src/**"]));
}

#[test]
fn a_repo_with_no_carried_folders_carries_no_folder() {
    for table in [None, Some(r#"{"other": [".tmp/mocks/*-src"]}"#), Some(r#"{"yaat": []}"#)] {
        let run = routed(decide(&heavy(&words(&MOCK_SHOT)), &carrying_folders(table)));
        assert_eq!(run.inputs, Vec::<String>::new(), "{table:?}");
    }
}

#[test]
fn an_unusable_carried_folders_table_carries_no_folder_and_still_routes() {
    let rules = "names separated by /, * and ? within a name, no . or .. name and no **";
    for (table, problem) in [
        (
            r#"{"yaat": [".tmp/mocks/*-src", "../x"]}"#,
            format!(r#"carriedFolders."yaat"[1] is not a folder glob below the worktree root: {rules}"#),
        ),
        (r#"[".tmp/mocks/*-src"]"#, "carriedFolders must be a JSON object".to_owned()),
    ] {
        let run = routed(decide(&heavy(&words(&MOCK_SHOT)), &carrying_folders(Some(table))));
        assert_eq!(run.inputs, Vec::<String>::new(), "{table}");
        let line = format!("gate: remote.json carriedFolders cannot be used: {problem}; no folder carried");
        assert_eq!(
            run.lines().iter().filter(|said| **said == line).count(),
            1,
            "said once: {:?}",
            run.lines()
        );
    }
    let run = routed(decide(
        &heavy(&words(&MOCK_SHOT)),
        &carrying_folders(Some(r#"{"yaat": [".tmp/mocks/*-src"]}"#)),
    ));
    assert!(!run.lines().iter().any(|said| said.contains("carriedFolders")), "{:?}", run.lines());
}

/// World-of-intrigue's mock-shoot command, as a test of `userTools` runs it.
const MOCK_SHOOT_TOOL: [&str; 6] = ["pwsh", "-NoProfile", "-File", "tools/mock-shoot.ps1", "-Page", "x"];

/// A gate at the root, under a routing file routing every command of `yaat` whose `userTools` is `table`, or that has
/// none.
fn using_user_tools(table: Option<&str>) -> FakeFacts {
    let text = match table {
        Some(table) => format!(r#"{{"host": "builder-1", "repos": {{"yaat": ["*"]}}, "userTools": {table}}}"#),
        None => r#"{"host": "builder-1", "repos": {"yaat": ["*"]}}"#.to_owned(),
    };
    FakeFacts::with_config(Config::parse(&text).expect("usable"))
}

/// The paths of the user tools `run` carries, in its order.
fn tool_paths(run: &RemoteRun) -> Vec<&str> {
    run.user_tools.iter().map(|tool| tool.path.as_str()).collect()
}

#[test]
fn a_routed_command_a_user_tool_pattern_matches_carries_its_path() {
    let facts = using_user_tools(Some(
        r#"{"YAAT": [{"path": "~/.claude/tools/mock-three", "commands": ["pwsh -NoProfile -File tools?mock-shoot.ps1 *"]}]}"#,
    ));
    let run = routed(decide(&heavy(&words(&MOCK_SHOOT_TOOL)), &facts));
    assert_eq!(tool_paths(&run), ["~/.claude/tools/mock-three"]);
    assert_eq!(run.user_tools_problem, None);
    assert!(!run.lines().iter().any(|said| said.contains("userTools")), "{:?}", run.lines());
}

#[test]
fn a_routed_command_an_installed_user_tool_pattern_matches_carries_its_path_and_kind() {
    let facts = using_user_tools(Some(
        r#"{"yaat": [{"path": "~/AppData/Local/godot-mcp", "installed": "godot-mcp",
                      "commands": ["pwsh -NoProfile -File tools?mock-shoot.ps1 *"]}]}"#,
    ));
    let run = routed(decide(&heavy(&words(&MOCK_SHOOT_TOOL)), &facts));
    assert_eq!(
        run.user_tools,
        [UsedTool {
            path: "~/AppData/Local/godot-mcp".to_owned(),
            kind: UserToolKind::Installed(InstalledLayout::GodotMcp),
        }]
    );
    assert_eq!(run.user_tools_problem, None);
}

#[test]
fn a_macos_pick_matches_user_tools_on_the_words_the_routing_pattern_matched() {
    let text = r#"{"host": "builder-1", "repos": {"yaat": ["cargo *"]},
        "builders": [{"host": "mac-1", "os": "macos", "root": "/Users/me/gate", "repos": {"yaat": ["pwsh *"]}}],
        "userTools": {"yaat": [{"path": "~/.claude/tools/mock-three", "commands": ["pwsh -NoProfile -File tools\\mock-shoot.ps1 *"]}]}}"#;
    let facts = FakeFacts {
        config: Ok(Some(Config::parse(text).expect("usable"))),
        snapshot: words(&["tools/mock-shoot.ps1"]),
        ..FakeFacts::at("")
    };
    let command = words(&["pwsh", "-NoProfile", "-File", r"tools\mock-shoot.ps1", "-Page", "x"]);
    let run = routed(decide(&heavy(&command), &facts));
    assert_eq!(run.builder, mac_builder());
    assert_eq!(
        tool_paths(&run),
        ["~/.claude/tools/mock-three"],
        "the text before the macOS rewrite: {:?}",
        run.words
    );
}

#[test]
fn a_routed_command_no_user_tool_pattern_matches_carries_no_user_tool() {
    let tool = r#"[{"path": "~/.claude/tools/mock-three", "commands": ["pwsh -NoProfile -File tools?mock-shoot.ps1 *"]}]"#;
    let other = words(&["pwsh", "-NoProfile", "-File", "tools/other.ps1", "x"]);
    let routed_one = routed(decide(&heavy(&other), &using_user_tools(Some(&format!(r#"{{"yaat": {tool}}}"#)))));
    assert_eq!(tool_paths(&routed_one), Vec::<&str>::new(), "a command no pattern matches");
    for table in [None, Some(format!(r#"{{"other": {tool}}}"#)), Some(r#"{"yaat": []}"#.to_owned())] {
        let run = routed(decide(&heavy(&words(&MOCK_SHOOT_TOOL)), &using_user_tools(table.as_deref())));
        assert_eq!(tool_paths(&run), Vec::<&str>::new(), "{table:?}");
        assert_eq!(run.user_tools_problem, None, "{table:?}");
    }
}

#[test]
fn two_entries_naming_one_path_carry_it_once() {
    let facts = using_user_tools(Some(
        r#"{"yaat": [{"path": "~/b", "commands": ["pwsh *"]}, {"path": "~/a", "commands": ["node *", "pwsh *"]},
                     {"path": "~/b", "commands": ["* -Page *"]}, {"path": "~/c", "commands": ["node *"]}]}"#,
    ));
    let run = routed(decide(&heavy(&words(&MOCK_SHOOT_TOOL)), &facts));
    assert_eq!(tool_paths(&run), ["~/b", "~/a"], "each path once, in file order");
}

#[test]
fn an_unusable_user_tools_table_checks_no_user_tool_and_still_routes() {
    for (table, problem) in [
        (
            r#"{"yaat": [{"path": "~/a", "commands": ["pwsh *"]}, {"path": "a", "commands": ["pwsh *"]}]}"#,
            r#"userTools."yaat"[1].path is not a home-relative folder (~/...): "a""#,
        ),
        (r#"[{"path": "~/a", "commands": ["pwsh *"]}]"#, "userTools must be a JSON object"),
    ] {
        let run = routed(decide(&heavy(&words(&MOCK_SHOOT_TOOL)), &using_user_tools(Some(table))));
        assert_eq!(tool_paths(&run), Vec::<&str>::new(), "{table}");
        assert_eq!(run.user_tools_problem.as_deref(), Some(problem), "{table}");
        let line = format!("gate: remote.json userTools cannot be used: {problem}; no user tool checked");
        assert_eq!(
            run.lines().iter().filter(|said| **said == line).count(),
            1,
            "said once: {:?}",
            run.lines()
        );
    }
}

/// [`carrying_folders`] of `.tmp/mocks/*-src`, whose facts report the gitignored project input `path` carried by
/// `files` files of one byte each.
fn carrying_folders_ignoring(path: &str, files: usize) -> FakeFacts {
    FakeFacts {
        gitignored: vec![GitignoredInput {
            path: path.to_owned(),
            files: Ok((0..files).map(|index| (format!("{path}.{index}"), 1)).collect()),
            elsewhere: Vec::new(),
        }],
        ..carrying_folders(Some(r#"{"yaat": [".tmp/mocks/*-src"]}"#))
    }
}

#[test]
fn a_project_input_inside_a_carried_folder_is_carried_by_the_folder_alone_past_the_caps() {
    let path = ".tmp/mocks/a-src/A.csproj";
    let facts = carrying_folders_ignoring(path, 2001);
    let run = routed(decide(&heavy(&words(&["dotnet", "build", path])), &facts));
    assert_eq!(
        run.inputs,
        marked(&[".tmp/mocks/a-src/**"]),
        "no exact entry, and no cap counts its files"
    );
    assert_eq!(*facts.gitignored_asked.borrow(), Vec::<String>::new(), "it is no candidate");
}

#[test]
fn a_project_input_outside_any_carried_folder_keeps_its_exact_entry_and_caps() {
    let path = ".tmp/probe/P.csproj";
    let run = routed(decide(&heavy(&words(&["dotnet", "build", path])), &carrying_folders_ignoring(path, 1)));
    assert_eq!(run.inputs, marked(&[".tmp/probe/P.csproj.0"]));
    let route = decide(&heavy(&words(&["dotnet", "build", path])), &carrying_folders_ignoring(path, 2001));
    assert!(
        matches!(
            &route,
            Route::Local {
                reason: Some(LocalReason::GitignoredPastCap { .. })
            }
        ),
        "{:?}",
        local_line(&route)
    );
}

/// What [`kept_here`] answers for `text`, asked of `repo` by a gate at the root of a worktree of `yaat` whose local file
/// declares `cargo test*`.
fn kept_for(repo: &str, text: &str) -> Option<LocalReason> {
    let facts = FakeFacts {
        local: Ok(patterns(&["cargo test*"])),
        ..FakeFacts::at_root()
    };
    kept_here(repo, &place_at(""), text, &facts)
}

/// The answer of a local file that keeps a command matching `cargo test*` here.
fn kept_by_cargo_test() -> LocalReason {
    LocalReason::DeclaredLocal {
        file: ".gate/local.toml".to_owned(),
        pattern: "cargo test*".to_owned(),
    }
}

#[test]
fn a_text_the_local_file_s_pattern_matches_is_kept_here() {
    assert_eq!(kept_for("yaat", "cargo test --workspace"), Some(kept_by_cargo_test()));
}

#[test]
fn a_text_the_local_file_does_not_match_is_not_kept_here() {
    assert_eq!(kept_for("yaat", "cargo build --workspace"), None);
}

#[test]
fn a_repo_named_in_another_letter_case_is_the_worktree_s_own() {
    assert_eq!(kept_for("YaAt", "cargo test --workspace"), Some(kept_by_cargo_test()));
}

#[test]
fn another_repo_is_not_kept_here_by_this_worktree_s_local_file() {
    assert_eq!(kept_for("other", "cargo test --workspace"), None);
}
