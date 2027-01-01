//! Tests of the run's lines, bounds and decisions, and of the stop of its command.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::io;
use std::process::Command;

use std::time::Duration;

use gate_args::{RunRequest, Slot};
use gate_watchdog::{Cores, Hint};

use super::builder_wait::drain_waiting_line;
use super::commit_stage::{StageClock, stage_wait, tries_next};
use super::ending::{Ends, Stopper, earlier, interrupted, kill, records_after, stop};
use super::key_holder::{holder_claim, key_wait_left, key_wait_line, past_bound_line};
use super::key_wait::{Figures, holder_ends_soon, slot_wait_left};
use super::no_build_record::brought_everything_back;
use super::program::log_in_state_root;
use super::remote_call::{left_after, routed_env};
use super::report::{Judged, cores_hint_for, cores_line, dropped_line, passed_line, phases};
use super::restore_hints::judging_globs;
use super::{Pass, Timing, run_facts, takes_own_slot};
use crate::console::Console;
use crate::environment::Variables;
use crate::escaped::{Found, Look, Reached, Recorded};
use crate::nesting::{Nesting, Parent};
use crate::outputs::stale::stale_lines;
use crate::remote::drain::{Drain, utc_clock};
use crate::remote::{RemoteOutcome, Split};
use crate::watch::Watched;
use gate_router::{DEFAULT_OUTPUTS, Declared};
use gate_state::v1::{Claim, ClaimKind};
use gate_state::{Estimate, Verdict};
use jiff::Timestamp;
use serde_json::{Map, Value};

#[test]
fn a_hint_tree_reads_a_carried_folder_as_a_glob() {
    let inputs = [
        "secrets/**".to_owned(),
        format!("{}.tmp/a.targets", gate_router::CARRIED_INPUT),
        format!("{}.tmp/mocks/a-src/**", gate_router::CARRIED_INPUT),
    ];
    let tree = super::HintTree::of("X:/dev/r", &inputs, None);
    assert_eq!(tree.carried, [".tmp/a.targets"], "an exact path is carried");
    assert_eq!(
        tree.globs,
        ["secrets/**", ".tmp/mocks/a-src/**"],
        "a carried folder covers its files as the repo's globs do"
    );
}

#[test]
fn a_desktop_or_pinned_run_lost_mid_run_says_it_may_have_run_there() {
    use gate_state::FallbackReason;
    let lost = RemoteOutcome {
        lost_mid_run: true,
        ..RemoteOutcome::default()
    };
    assert_eq!(
        super::not_here_line("builder", FallbackReason::Rebooted, &lost, super::NotHere::Desktop),
        "gate: remote builder rebooted after the command started; it may have run there; a desktop run never runs here"
    );
    assert_eq!(
        super::not_here_line("builder", FallbackReason::Unreachable, &RemoteOutcome::default(), super::NotHere::Desktop),
        "gate: remote builder unreachable; a desktop run never runs here"
    );
    assert_eq!(
        super::not_here_line("builder", FallbackReason::Rebooted, &lost, super::NotHere::Pinned),
        "gate: remote builder rebooted after the command started; it may have run there; --builder given, so not running here"
    );
    assert_eq!(
        super::not_here_line("builder", FallbackReason::Unreachable, &RemoteOutcome::default(), super::NotHere::Pinned),
        "gate: remote builder unreachable; --builder given, so not running here"
    );
    assert_eq!(
        super::not_here_line("mac-1", FallbackReason::Rebooted, &lost, super::NotHere::Os),
        "gate: remote mac-1 rebooted after the command started; it may have run there; --os given, so not running here"
    );
}

#[test]
fn poll_answer_waits_out_a_wedged_builder_as_it_does_an_unreachable_one() {
    use gate_state::FallbackReason;
    let now = Timestamp::now().as_second();
    let refused = |reason| RemoteOutcome {
        status: crate::remote::REFUSED,
        reason: Some(reason),
        ..RemoteOutcome::default()
    };
    let standing = Drain {
        place: Some(1),
        raised: now - 60,
        lapses: now + 3600,
    };
    let lapsed = Drain {
        place: None,
        raised: now - 1860,
        lapses: now - 60,
    };
    for (reason, why) in [(FallbackReason::Wedged, "wedged"), (FallbackReason::Unreachable, "unreachable")] {
        let mut console = Console::new();
        let answer = super::poll_answer(refused(reason), standing, &mut HashSet::new(), &mut console);
        assert!(matches!(answer, super::Answer::Waiting(_)), "{reason:?} while its drain stands");
        assert_eq!(
            console.take_notes(),
            [format!(
                "gate: the builder is {why} while its drain stands (it lapses at {} UTC); still waiting",
                utc_clock(standing.lapses)
            )]
        );

        let mut console = Console::new();
        let ended = super::poll_answer(refused(reason), lapsed, &mut HashSet::new(), &mut console);
        assert!(
            matches!(ended, super::Answer::Ended(outcome) if outcome.fallback() == Some(reason)),
            "{reason:?} falls back past the lapse"
        );
        assert!(console.take_notes().is_empty(), "no note past the lapse");
    }
}

#[test]
fn poll_answer_notes_each_text_once_a_wait() {
    use gate_state::FallbackReason::{Unreachable, Wedged};
    let now = Timestamp::now().as_second();
    let first = Drain {
        place: Some(1),
        raised: now - 60,
        lapses: now + 3600,
    };
    let later = Drain { lapses: now + 7200, ..first };
    let mut console = Console::new();
    let mut noted = HashSet::new();

    for (reason, drain) in [
        (Unreachable, first),
        (Unreachable, first),
        (Unreachable, first),
        (Wedged, first),
        (Unreachable, first),
        (Unreachable, later),
    ] {
        let polled = RemoteOutcome {
            status: crate::remote::REFUSED,
            reason: Some(reason),
            ..RemoteOutcome::default()
        };
        let answer = super::poll_answer(polled, drain, &mut noted, &mut console);
        assert!(matches!(answer, super::Answer::Waiting(_)), "{reason:?} while its drain stands");
    }

    let note = |why: &str, drain: Drain| {
        format!(
            "gate: the builder is {why} while its drain stands (it lapses at {} UTC); still waiting",
            utc_clock(drain.lapses)
        )
    };
    assert_eq!(
        console.take_notes(),
        [note("unreachable", first), note("wedged", first), note("unreachable", later)]
    );
}

#[test]
fn an_os_run_waits_a_pinned_run_s_time_and_readies_its_log_once_accepted() {
    let mut request = crate::wait::scratch::request(Slot::Light);
    request.timeout = gate_args::Ceiling::Given(900);
    request.os = Some("macos");
    assert_eq!(
        crate::wait::remote_budget(&request, false),
        Duration::from_mins(5),
        "5 min for a full pool, not its ceiling"
    );
    assert!(!super::waits_its_ceiling(&request, false, true), "nor for its work folder's key");
    assert!(super::never_lent(&request), "a parent's slot here cannot run it");
    assert!(!super::readies_log_first(&request), "a refused run leaves an earlier log alone");
}

#[test]
fn a_rerouted_light_run_or_a_commit_stage_is_no_desktop_run() {
    let locked = Some(gate_router::desktop::DesktopMode::Locked);
    assert!(super::desktop_run(locked, false, false), "a routed run asking for the desktop is one");
    assert!(!super::desktop_run(None, false, false), "a run asking for none is not");
    assert!(!super::desktop_run(locked, true, false), "a commit's stage never is");
    assert!(
        !super::desktop_run(locked, false, true),
        "a light run a critical request rerouted goes back to its wait"
    );
}

#[test]
fn only_a_locked_desktop_run_waits_in_the_desktop_queue() {
    use gate_router::desktop::DesktopMode;
    let locked = Some(DesktopMode::Locked);
    assert!(super::locked_desktop_run(locked, false, false), "a locked desktop run queues");
    assert!(
        !super::locked_desktop_run(Some(DesktopMode::Session), false, false),
        "a session run never does"
    );
    assert!(
        !super::locked_desktop_run(Some(DesktopMode::Hidden), false, false),
        "a hidden run never does"
    );
    assert!(!super::locked_desktop_run(None, false, false), "a run asking for no desktop never does");
    assert!(!super::locked_desktop_run(locked, true, false), "a commit's stage never does");
    assert!(!super::locked_desktop_run(locked, false, true), "a rerouted light run never does");
}

#[test]
fn a_desktop_runs_queue_and_key_waits_together_spend_its_remote_budget() {
    let mut request = crate::wait::scratch::request(Slot::Heavy);
    request.timeout = gate_args::Ceiling::Given(900);
    let walk = super::Walk::after_key(Duration::from_secs(300), Duration::from_secs(100), true);
    assert_eq!(walk.waited, Duration::from_secs(400), "the queue wait and the key wait add up");
    assert_eq!(
        super::remote_left(&request, true, false, walk.waited),
        Duration::from_secs(500),
        "the queue, key and slot waits share the ceiling"
    );
    let other = super::Walk::after_key(Duration::from_secs(300), Duration::from_secs(100), false);
    assert_eq!(other.waited, Duration::ZERO, "any other run's remote budget starts whole");
}

#[test]
fn a_lock_run_waits_its_ceiling_for_a_full_builder() {
    let mut request = crate::wait::scratch::request(Slot::Light);
    request.timeout = gate_args::Ceiling::Given(900);
    request.lock = Some("mac-signing".to_owned());
    let ceiling = Duration::from_mins(15);
    assert_eq!(
        crate::wait::remote_budget(&request, false),
        ceiling,
        "a --lock run waits for a full builder up to its ceiling, not 5 min"
    );
    assert_eq!(
        super::remote_left(&request, false, false, Duration::from_secs(100)),
        Duration::from_secs(800)
    );
    assert_eq!(
        super::key_limit(&request, false, false),
        ceiling,
        "and for its work folder's key the same"
    );
    assert!(super::waits_its_ceiling(&request, false, true), "even a light one");
    let walk = super::key_walk(&request, false, Duration::ZERO, Duration::from_secs(100));
    assert_eq!(walk.waited, Duration::from_secs(100), "its key wait spends the same budget");
    request.lock = None;
    assert_eq!(
        crate::wait::remote_budget(&request, false),
        Duration::from_mins(5),
        "a run without one waits 5 min"
    );
    assert!(!super::wait::never_runs_here(&request, false), "and may run here");
}

#[test]
fn a_godot_option_run_waits_its_ceiling_as_a_lock_run_does() {
    let mut request = crate::wait::scratch::request(Slot::Light);
    request.timeout = gate_args::Ceiling::Given(900);
    request.godot = Some("4.8.0".to_owned());
    let ceiling = Duration::from_mins(15);
    assert_eq!(crate::wait::remote_budget(&request, false), ceiling, "for a full builder");
    assert_eq!(super::key_limit(&request, false, false), ceiling, "for its work folder's key");
    assert!(super::waits_its_ceiling(&request, false, true), "even a light one");
    assert!(super::wait::never_runs_here(&request, false), "it never runs here");
    assert!(super::never_lent(&request), "nor on a parent's slot");
}

/// A critical, alone run on a named builder under `timeout`.
fn holding_request(timeout: gate_args::Ceiling) -> RunRequest {
    let mut request = crate::wait::scratch::request(Slot::Critical);
    request.timeout = timeout;
    request.alone = true;
    request.builder = Some("builder-1".to_owned());
    request
}

#[test]
fn a_critical_run_on_a_builder_has_one_budget_of_30_minutes_for_its_key_slot_and_builder() {
    let mut request = holding_request(gate_args::Ceiling::Given(60));
    let budget = Duration::from_mins(30);
    for desktop in [false, true] {
        assert_eq!(crate::wait::remote_budget(&request, desktop), budget, "desktop {desktop}");
        assert_eq!(super::key_limit(&request, desktop, true), budget, "desktop {desktop}");
    }
    let walk = super::key_walk(&request, false, Duration::ZERO, Duration::from_mins(10));
    assert_eq!(super::remote_left(&request, false, false, walk.waited), Duration::from_mins(20));
    assert!(super::waits_its_ceiling(&request, false, false), "it waits a warm-up out");
    request.test_seams.remote_wait_ms = Some(250);
    assert_eq!(
        super::key_limit(&request, false, true),
        Duration::from_millis(250),
        "one budget, one seam"
    );
}

#[test]
fn a_slot_wait_s_time_beside_a_hold_goes_to_the_run_s_sum_behind_holds_and_the_rest_to_its_budget() {
    let request = crate::wait::scratch::request(Slot::Heavy);
    let minutes = Duration::from_mins;
    let mut walk = super::key_walk(&request, false, Duration::ZERO, Duration::ZERO);
    for (took, uncounted) in [(40, 38), (3, 0), (10, 10)] {
        let bounds = super::take::TakeBounds {
            uncounted: minutes(uncounted),
            ..super::take::TakeBounds::default()
        };
        walk.count_take(minutes(took), &bounds);
    }
    assert_eq!((walk.waited, walk.behind), (minutes(5), minutes(48)));
}

#[test]
fn a_critical_run_s_learned_ceiling_is_held_to_what_the_box_gives_it() {
    let most = RunRequest::MOST_CRITICAL_SECONDS;
    assert_eq!(Duration::from_secs(most), gate_wire::slots::CRITICAL_LIMIT);
    let estimate = Estimate {
        p50: 500.0,
        p90: 500.0,
        p99: 500.0,
        adjusted_p90: Some(500.0),
        adjusted_p99: Some(500.0),
        mean: 500.0,
        runs: 9,
        key: "remote:builder-1:crit: | bench".to_owned(),
        family: false,
        cold_gap: None,
    };
    let resolved = |request: &RunRequest| {
        let (figures, resolved) = Figures::of_take(request, Some(&estimate));
        assert_eq!(figures.ceiling, resolved.seconds);
        (resolved.seconds, resolved.raised)
    };
    assert_eq!(resolved(&holding_request(gate_args::Ceiling::Auto(60))), (600, Some((500.0, 60))));
    assert_eq!(resolved(&holding_request(gate_args::Ceiling::Auto(600))), (600, None));
    let mut here = holding_request(gate_args::Ceiling::Auto(60));
    here.builder = None;
    assert_eq!(resolved(&here).0, 1500, "a critical run here keeps its learned ceiling");
}

#[test]
fn a_desktop_runs_key_bound_is_what_its_queue_wait_left_of_its_ceiling() {
    let mut request = crate::wait::scratch::request(Slot::Heavy);
    request.timeout = gate_args::Ceiling::Given(900);
    assert_eq!(
        super::key_bound(&request, true, true, Duration::from_secs(300)),
        Duration::from_secs(600),
        "the queue and key waits share the ceiling"
    );
    assert_eq!(
        super::key_bound(&request, true, true, Duration::from_secs(1000)),
        Duration::ZERO,
        "a queue wait past the ceiling leaves none"
    );
    assert_eq!(
        super::key_bound(&request, false, true, Duration::from_secs(300)),
        super::key_limit(&request, false, true),
        "any other run keeps its whole limit"
    );
}

#[test]
fn a_patient_run_waits_out_a_warm_up_holding_its_key_and_any_other_run_goes_busy() {
    assert!(!super::warm_up_sends_busy(true, || true), "a patient run waits the warm-up out");
    assert!(super::warm_up_sends_busy(false, || true), "any other run goes busy at once");
    assert!(!super::warm_up_sends_busy(false, || false), "no warm-up holds the key");
}

#[test]
fn a_desktop_runs_key_wait_spends_its_remote_budget() {
    let mut request = crate::wait::scratch::request(Slot::Heavy);
    request.timeout = gate_args::Ceiling::Given(900);
    let walk = super::Walk::after_key(Duration::ZERO, Duration::from_secs(100), true);
    assert_eq!(
        super::remote_left(&request, true, false, walk.waited),
        Duration::from_secs(800),
        "the key wait and the slot waits share the ceiling"
    );
    assert_eq!(
        super::remote_left(&request, true, true, walk.waited),
        Duration::ZERO,
        "a rerouted run never waits"
    );
}

#[test]
fn a_non_desktop_runs_key_wait_leaves_its_remote_budget_whole() {
    let request = crate::wait::scratch::request(Slot::Heavy);
    let walk = super::Walk::after_key(Duration::ZERO, Duration::from_secs(100), false);
    assert_eq!(
        super::remote_left(&request, false, false, walk.waited),
        Duration::from_mins(5),
        "any other run gets its whole 5 min after the key wait"
    );
}

#[test]
fn a_desktop_runs_key_limit_is_its_ceiling_and_a_patient_runs_is_at_least_the_key_wait() {
    let mut request = crate::wait::scratch::request(Slot::Heavy);
    request.timeout = gate_args::Ceiling::Given(900);
    assert_eq!(
        super::key_limit(&request, false, true),
        Duration::from_mins(15),
        "a patient run waits up to its ceiling"
    );
    assert_eq!(
        super::key_limit(&request, true, true),
        Duration::from_mins(15),
        "a desktop run waits its ceiling"
    );
    assert_eq!(
        super::key_limit(&request, false, false),
        super::KEY_WAIT,
        "any other run waits the key wait"
    );
    request.test_seams.key_wait_ms = Some(250);
    assert_eq!(
        super::key_limit(&request, false, true),
        Duration::from_millis(250),
        "the seam wins for a patient run"
    );
    assert_eq!(
        super::key_limit(&request, false, false),
        Duration::from_millis(250),
        "the seam wins for any other run"
    );
}

#[test]
fn a_heavy_run_with_a_short_ceiling_keeps_the_key_wait() {
    let mut request = crate::wait::scratch::request(Slot::Heavy);
    request.timeout = gate_args::Ceiling::Given(60);
    assert_eq!(
        super::key_limit(&request, false, true),
        super::KEY_WAIT,
        "a ceiling under the key wait keeps the key wait"
    );
}

#[test]
fn a_heavy_run_waits_its_ceiling() {
    let request = crate::wait::scratch::request(Slot::Heavy);
    assert!(super::waits_its_ceiling(&request, false, false), "a heavy run waits its ceiling");
}

#[test]
fn a_light_run_keeps_the_short_wait() {
    let request = crate::wait::scratch::request(Slot::Light);
    assert!(!super::waits_its_ceiling(&request, false, false), "a light run keeps the short wait");
}

#[test]
fn a_commit_stage_tries_the_next_builder_only_while_half_its_ceiling_would_stay() {
    let seconds = Duration::from_secs;
    // The ceiling, the stage's time so far, the refused attempt's time, and whether another builder is tried.
    let cases = [
        (600, 0, 0, true, "refused at once"),
        (600, 2, 2, true, "refused early"),
        (600, 4, 2, true, "refused early a second time"),
        (600, 100, 100, true, "a next attempt as long leaves more than half"),
        (600, 150, 150, true, "it leaves exactly half"),
        (600, 151, 150, false, "it leaves less than half"),
        (600, 400, 400, false, "less than half is left already"),
        (600, 299, 2, false, "an early refusal after a long wait"),
        (1, 0, 0, true, "a ceiling of a second"),
        (1, 1, 1, false, "a ceiling of a second, spent"),
        (600, 600, 0, false, "nothing is left"),
        (600, 900, 900, false, "more than the ceiling is spent"),
    ];
    for (total, elapsed, took, tried, case) in cases {
        assert_eq!(tries_next(seconds(total), seconds(elapsed), seconds(took)), tried, "{case}");
    }
}

#[test]
fn a_commit_stage_s_wait_ends_at_its_own_bound_or_at_half_the_ceiling() {
    let seconds = Duration::from_secs;
    // The ceiling, the stage's time so far, the wait's own bound, and how long it may last.
    let cases = [
        (600, 0, Some(60), 60, "the slot wait's own bound is the smaller"),
        (600, 0, Some(90), 90, "so is the key wait's"),
        (600, 0, None, 300, "a wait with no bound ends at half the ceiling"),
        (600, 250, Some(60), 50, "less is left above the hooks' half"),
        (600, 250, Some(90), 50, "for the key wait too"),
        (600, 250, None, 50, "and for a wait with no bound"),
        (100, 0, Some(60), 50, "half a short ceiling is less than the bound"),
        (600, 300, Some(60), 0, "the hooks' half begins"),
        (600, 900, None, 0, "more than the ceiling is spent"),
        (0, 0, Some(60), 0, "no ceiling is left"),
    ];
    for (total, elapsed, own, wait, case) in cases {
        assert_eq!(stage_wait(seconds(total), seconds(elapsed), own.map(seconds)), seconds(wait), "{case}");
    }
}

#[test]
fn a_commit_s_hooks_here_have_at_least_a_second_after_its_stage() {
    let left = |ceiling, spent| left_after(Figures { ceiling, usual: None }, Duration::from_secs(spent)).ceiling;
    assert_eq!(left(600, 100), 500, "what the stage left");
    assert_eq!(left(1, 0), 1, "a ceiling of a second");
    assert_eq!(left(1, 1), 1, "nothing left is a second");
    assert_eq!(left(600, 900), 1, "and so is an overrun");
}

#[test]
fn a_commit_stage_waits_60_s_for_a_full_builder() {
    let mut request = crate::wait::scratch::request(Slot::Heavy);
    assert_eq!(crate::wait::stage_budget(&request), Duration::from_secs(60), "not a routed run's 5 min");
    request.test_seams.remote_wait_ms = Some(250);
    assert_eq!(crate::wait::stage_budget(&request), Duration::from_millis(250), "the seam wins");
}

#[test]
fn a_gate_in_a_commit_s_hooks_waits_60_s_for_a_full_builder_with_no_stage_clock() {
    let seconds = Duration::from_secs;
    let mut request = crate::wait::scratch::request(Slot::Heavy);
    let left = |request: &gate_args::RunRequest, staged, stage| slot_wait_left(request, (false, false), (staged, stage), seconds(10));
    assert_eq!(
        left(&request, true, None),
        seconds(50),
        "a gate in a commit's hooks has 60 s, no clock cutting it"
    );
    assert_eq!(left(&request, false, None), seconds(290), "a plain run has 300 s");
    let mut stage = StageClock::start(Figures { ceiling: 600, usual: None });
    stage.claim(seconds(280));
    assert!(left(&request, true, Some(stage)) <= seconds(20), "a commit's stage is cut by its clock");
    request.timeout = gate_args::Ceiling::Given(900);
    request.lock = Some("mac-signing".to_owned());
    assert_eq!(left(&request, true, None), seconds(890), "one that never runs here keeps its ceiling");
}

#[test]
fn a_commit_stage_keeps_the_short_wait() {
    let request = crate::wait::scratch::request(Slot::Heavy);
    assert!(!super::waits_its_ceiling(&request, false, true), "a commit's stage keeps the short wait");
}

#[test]
fn a_desktop_run_waits_its_ceiling_whatever_its_slot() {
    let light = crate::wait::scratch::request(Slot::Light);
    let heavy = crate::wait::scratch::request(Slot::Heavy);
    assert!(super::waits_its_ceiling(&light, true, false), "a desktop light run waits its ceiling");
    assert!(super::waits_its_ceiling(&heavy, true, true), "a desktop commit stage waits its ceiling");
}

#[test]
fn every_plan_unsets_an_inherited_checked_head_and_tree_and_only_a_set_one_reaches_the_command() {
    let inherited = Variables::from_process()
        .with("gate_stage_head", "inherited")
        .with("GATE_STAGE_TREE", "inherited")
        .with("KEPT", "1");

    let plain = super::Adjusted::NONE.applied(inherited);
    let given = super::Adjusted {
        withheld: &["KEPT"],
        set: &[("GATE_STAGE_HEAD", "h"), ("GATE_STAGE_TREE", "t")],
        quiet: false,
    }
    .applied(Variables::from_process().with("GATE_STAGE_HEAD", "inherited").with("KEPT", "1"));

    assert_eq!(
        (plain.get("GATE_STAGE_HEAD"), plain.get("GATE_STAGE_TREE")),
        (None, None),
        "inherited ones are unset"
    );
    assert_eq!(plain.get("KEPT").and_then(|value| value.to_str()), Some("1"), "others pass through");
    assert_eq!(
        given.get("GATE_STAGE_HEAD").and_then(|value| value.to_str()),
        Some("h"),
        "a set one replaces it"
    );
    assert_eq!(given.get("GATE_STAGE_TREE").and_then(|value| value.to_str()), Some("t"));
    assert!(!given.is_set("KEPT"), "a withheld one is unset");
}

/// The waits after a routed run's call ([`super::after_waits`]), driven by a client of the unit tests' own.
#[cfg(feature = "test-seams")]
mod waits;

#[test]
fn stale_folders_are_not_judged_by_a_glob_naming_tmp() {
    let outputs: Vec<String> = [".tmp/x.json", "bin/**", "**/.TMP/dumps/*.dmp", "src/.tmp/a.txt", "out/*.tmp"]
        .iter()
        .map(|glob| (*glob).to_owned())
        .collect();
    let mut expected = vec!["bin/**".to_owned(), "out/*.tmp".to_owned()];
    expected.extend(DEFAULT_OUTPUTS.iter().map(|glob| (*glob).to_owned()));
    assert_eq!(
        judging_globs(&outputs, Declared::No),
        expected,
        "every glob naming a .tmp folder is left out; the rest, and the defaults, judge"
    );
    assert_eq!(
        judging_globs(&[], Declared::No),
        expected[2..],
        "the defaults judge a repo with no outputs"
    );
}

/// The run of a command `onlyReports` lists carries the globs that name a `TestResults` folder alone, and never counts as
/// having brought everything back, though its reports came back.
#[test]
fn a_run_declared_for_its_reports_leaves_no_test_results_folder_stale() {
    let outputs = ["**/TestResults/**".to_owned()];
    let files = [
        "src/App/bin/Debug/x.dll",
        "tests/A/TestResults/r.trx",
        "tests/A/bin/Debug/TestResults/r.trx",
    ];
    let lines = |declared| {
        stale_lines("X:/dev/app", &[], &judging_globs(&outputs, declared), &[], |_, globs| {
            Ok(files.iter().filter(|file| globs.matches(file)).map(|file| (*file).to_owned()).collect())
        })
    };

    assert_eq!(
        lines(Declared::OnlyReports),
        ["gate: routed build left stale: src/App/bin"],
        "the build folders alone are judged"
    );
    assert!(
        lines(Declared::No).concat().contains("TestResults"),
        "a repo's own report glob still judges"
    );
}

#[test]
fn a_drain_with_no_barrier_says_its_waiting_line_without_the_times() {
    let none = Drain {
        place: Some(3),
        raised: 0,
        lapses: 0,
    };
    assert_eq!(drain_waiting_line(none), "gate: waiting behind the builder drain; place 3 in line");
    assert_eq!(
        drain_waiting_line(Drain { place: None, ..none }),
        "gate: waiting behind the builder drain"
    );
    assert_eq!(
        drain_waiting_line(Drain {
            raised: 100,
            lapses: 1900,
            ..none
        }),
        "gate: waiting behind the builder drain (raised 00:01 UTC, lapses 00:31 UTC); place 3 in line"
    );
}

/// `count` caller pairs of distinct names.
fn caller_pairs(count: usize) -> Vec<(String, String)> {
    (0..count).map(|index| (format!("V{index}"), "x".to_owned())).collect()
}

#[test]
fn the_source_revision_pair_is_added_while_the_variables_stay_under_the_box_s_cap() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let under = caller_pairs(gate_args::MOST_ENV_NAMES - 1);
    let env = routed_env(&under, Some(sha));
    assert_eq!(env.len(), gate_args::MOST_ENV_NAMES, "the pair fills the last name");
    assert_eq!(env.last(), Some(&("SourceRevisionId".to_owned(), sha.to_owned())));

    let full = caller_pairs(gate_args::MOST_ENV_NAMES);
    assert_eq!(routed_env(&full, Some(sha)), full, "a full list goes unpinned");

    let big = vec![("BIG".to_owned(), "x".repeat(gate_args::MOST_ENV_BYTES - "BIG".len()))];
    assert_eq!(routed_env(&big, Some(sha)), big, "a list at the byte cap goes unpinned");
}

/// A remote claim of the work folder of `key`, started at `started`, whose usual run time is `p50` when one.
fn claim_of(key: &str, started: Timestamp, p50: Option<f64>) -> Claim {
    let expected: Option<Map<String, Value>> = p50.map(|p50| [("p50".to_owned(), Value::from(p50))].into_iter().collect());
    Claim {
        kind: ClaimKind::Remote,
        index: 0,
        pid: 1,
        process_start: started,
        started,
        cwd: String::new(),
        command: String::new(),
        log: String::new(),
        timeout_seconds: 900.0,
        remote: Some(true),
        host: Some("builder".to_owned()),
        key: Some(key.to_owned()),
        reason: None,
        expected,
    }
}

#[test]
fn the_key_wait_names_the_latest_claim_of_the_work_folder() {
    let base = Timestamp::from_second(1_792_000_000).expect("a timestamp");
    let later = Timestamp::from_second(base.as_second() + 5).expect("a timestamp");
    let claims = [
        claim_of("k", base, Some(600.0)),
        claim_of("k", later, Some(600.0)),
        claim_of("other", base, Some(600.0)),
    ];

    let found = holder_claim(&claims, "k").expect("a claim names the key");

    assert_eq!(found.started, later, "the latest claim of the key, not the first the folder lists");
    assert!(holder_claim(&claims, "none").is_none(), "no claim names the key");
}

#[test]
fn the_key_wait_time_left_is_the_holders_usual_time_by_the_figure_rule() {
    let base = Timestamp::from_second(1_792_000_000).expect("a timestamp");
    let at = |seconds: i64| Timestamp::from_second(base.as_second() + seconds).expect("a timestamp");
    let claim = |p50: Option<f64>| claim_of("k", base, p50);

    assert!(key_wait_left(&claim(None), at(0)).is_none(), "a claim with no usual run time names none");
    assert!(
        key_wait_left(&claim(Some(10.0)), at(20)).is_none(),
        "at or past the usual, the line leaves the time left out"
    );
    assert_eq!(
        key_wait_left(&claim(Some(10.4)), at(10)),
        Some("1 s".to_owned()),
        "0.4 s left is never 0 s"
    );
    assert_eq!(
        key_wait_left(&claim(Some(100.5)), at(11)),
        Some("2 min".to_owned()),
        "89.5 s left is whole minutes"
    );
    assert_eq!(key_wait_left(&claim(Some(610.0)), at(10)), Some("10 min".to_owned()), "600 s left");
}

#[test]
fn a_holder_ends_soon_only_inside_its_grace_and_the_ceiling() {
    let long = Duration::from_secs(600);

    assert!(!holder_ends_soon(None, long), "a holder with no usual is never waited for");
    assert!(holder_ends_soon(Some(10.0), long), "10 s left is inside the ceiling");
    assert!(holder_ends_soon(Some(0.0), long), "a holder at its usual end is inside its grace");
    assert!(holder_ends_soon(Some(-29.0), long), "29 s past its usual is inside the 30 s grace");
    assert!(!holder_ends_soon(Some(-30.0), long), "30 s past its usual is the grace's end");
    assert!(!holder_ends_soon(Some(-31.0), long), "31 s past its usual is past the grace");
    assert!(holder_ends_soon(Some(570.0), long), "570 s left plus the grace is the ceiling");
    assert!(!holder_ends_soon(Some(571.0), long), "571 s left plus the grace passes the ceiling");
    assert!(
        !holder_ends_soon(Some(50.0), Duration::from_secs(60)),
        "50 s left plus the grace passes a 60 s ceiling"
    );
}

#[test]
fn the_past_bound_line_says_the_time_left_only_while_some_is() {
    let past = "gate: waiting past the work folder wait on builder: the run holding it is past its usual time";

    assert_eq!(
        past_bound_line(Some("builder"), Some(10.0)),
        "gate: waiting past the work folder wait on builder: the run holding it usually ends in about 10 s",
        "10 s left is said by the figure rule"
    );
    assert_eq!(past_bound_line(Some("builder"), Some(0.0)), past, "none left at the usual's end");
    assert_eq!(past_bound_line(Some("builder"), Some(-5.0)), past, "past the usual");
    assert_eq!(past_bound_line(Some("builder"), None), past, "no usual read");
}

#[test]
fn the_key_wait_line_says_the_time_left_only_when_there_is_one() {
    let line = "gate: waiting for this worktree's work folder on builder, which another of its runs holds";

    assert_eq!(key_wait_line(Some("builder"), None), line);
    assert_eq!(
        key_wait_line(None, None),
        "gate: waiting for this worktree's work folder, which another of its runs holds",
        "a holder no claim names has no builder to name"
    );
    assert_eq!(
        key_wait_line(Some("builder"), Some("10 min".to_owned())),
        format!("{line} (about 10 min left)")
    );
}

#[test]
fn only_a_passing_routed_run_that_brought_its_outputs_back_clears_the_record() {
    let outcome = |status, brought_back| RemoteOutcome {
        status,
        brought_back,
        ..RemoteOutcome::default()
    };

    assert!(
        brought_everything_back(&outcome(0, Some(true))),
        "a passing run that brought everything back"
    );
    assert!(
        !brought_everything_back(&outcome(1, Some(true))),
        "a run whose status was forced to fail after a complete install"
    );
    assert!(!brought_everything_back(&outcome(0, Some(false))), "outputs not brought back");
    assert!(!brought_everything_back(&outcome(0, None)), "a client that cannot tell");
}

/// Ends that note the pids of the processes outside the job each terminate is given, whose look finds nothing more
/// than it is given, and whose command has exited 0.
struct Noted<'a>(&'a RefCell<Vec<Vec<u32>>>);

impl Ends for Noted<'_> {
    fn look(&self, earlier: Found) -> Found {
        earlier
    }

    fn terminate(&self, _status: u32, _wait: Duration, earlier: Found) -> io::Result<Reached> {
        self.0.borrow_mut().push(earlier.pids());
        Ok(Reached {
            ended: Vec::new(),
            problems: Vec::new(),
        })
    }

    fn wait(&self, _timeout: Duration) -> io::Result<Option<u32>> {
        Ok(Some(0))
    }
}

#[test]
fn a_stall_ceiling_or_backstop_kill_passes_the_records_to_terminate() {
    let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

    kill(&Noted(&terminated), Some(&recorded), 3, &mut Console::new());

    assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
}

#[test]
fn a_ctrl_c_passes_the_records_to_terminate() {
    let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

    let exited = interrupted(&Noted(&terminated), Some(&recorded), &mut Console::new());

    assert_eq!(exited, 0, "the command's own status");
    assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
}

#[test]
fn a_gate_failure_passes_the_records_to_terminate() {
    let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

    stop(&Noted(&terminated), Some(&recorded), &mut Console::new());

    assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
}

#[test]
fn the_stopper_on_a_panic_passes_the_records_to_terminate() {
    let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));

    drop(Stopper {
        ends: Noted(&terminated),
        recorded: &recorded,
        armed: true,
    });

    assert_eq!(terminated.into_inner(), vec![vec![2, 3]]);
}

#[test]
fn a_gate_failure_after_the_command_s_own_exit_passes_no_records() {
    let (recorded, terminated) = (recorded(), RefCell::new(Vec::new()));
    let killed = Watched::Killed {
        line: String::new(),
        hint: None,
        processes: 1,
        diagnostics: Vec::new(),
        capture: None,
    };

    stop(
        &Noted(&terminated),
        records_after(&Watched::Exited(0), Some(&recorded)),
        &mut Console::new(),
    );

    assert_eq!(
        terminated.into_inner(),
        vec![Vec::<u32>::new()],
        "a normal exit leaves what it leaves running"
    );
    assert!(records_after(&killed, Some(&recorded)).is_some(), "a kill keeps them");
    assert!(records_after(&Watched::Interrupted, Some(&recorded)).is_some(), "a Ctrl+C keeps them");
}

#[test]
fn only_an_end_of_the_run_that_passes_the_records_looks_under_the_job_s_ended_members() {
    let recorded = recorded();
    let killed = Watched::Killed {
        line: String::new(),
        hint: None,
        processes: 1,
        diagnostics: Vec::new(),
        capture: None,
    };

    let after_exit = earlier(records_after(&Watched::Exited(0), Some(&recorded)));
    let after_kill = earlier(records_after(&killed, Some(&recorded)));
    let after_interrupt = earlier(records_after(&Watched::Interrupted, Some(&recorded)));

    assert!(!after_exit.reaches_departed(), "a gate failure after the command's own exit leaves them");
    assert!(after_kill.reaches_departed(), "a kill reaches them");
    assert!(after_interrupt.reaches_departed(), "a Ctrl+C reaches them");
}

/// What a watch recorded of member 1's process 2 outside the job, which started 3.
fn recorded() -> RefCell<Recorded> {
    let process = |pid: u32, parent_pid: u32, second: i64| proc_table::ProcessInfo {
        pid,
        parent_pid,
        name: "pwsh.exe".to_owned(),
        command_line: None,
        created: jiff::Timestamp::from_second(1_790_000_000 + second).ok(),
    };
    let tree = proc_table::ProcessTree::new(vec![process(1, 0, 0), process(2, 1, 1), process(3, 2, 2)]);
    let look = Look {
        before: vec![1],
        after: vec![1],
        since: jiff::Timestamp::UNIX_EPOCH,
        tree: &tree,
        departed: Vec::new(),
    };
    let recorded = RefCell::new(Recorded::default());
    recorded.borrow_mut().record(look);
    recorded
}

#[test]
fn a_kill_a_gate_failure_and_a_panic_reach_what_the_watch_recorded_parents_first() {
    let recorded = recorded();

    assert_eq!(earlier(Some(&recorded)).pids(), vec![2, 3]);
    assert_eq!(earlier(None).pids(), Vec::<u32>::new(), "no record is nothing");
    let writing = recorded.borrow_mut();
    assert_eq!(
        earlier(Some(&recorded)).pids(),
        Vec::<u32>::new(),
        "a record a sample is still writing is nothing, never a panic"
    );
    drop(writing);
}

#[test]
fn only_a_run_neither_covered_nor_lent_takes_its_own_slot() {
    let parent = Parent {
        held: Slot::Light,
        pid: 4242,
        start_ms: 1,
        marker: "light:4242:1".to_owned(),
        unjudged: None,
        stand_in: false,
        commit: false,
    };
    let rows: [(&str, Nesting, bool, bool); 7] = [
        ("covered by its parent's slot", Nesting::Covered(parent.clone()), false, false),
        ("inside a box run, which takes no slot", Nesting::InBox, false, false),
        ("lent its light parent's slot", Nesting::Under(parent.clone()), true, false),
        ("under a parent whose slot does not cover it", Nesting::Under(parent), false, true),
        ("under no parent, here after a fallback or from the start", Nesting::Own, false, true),
        ("with an ignored marker", Nesting::Malformed("x".to_owned()), false, true),
        (
            "under a marker it does not run inside the command of",
            Nesting::Unbound {
                marker: "light:4242:1".to_owned(),
                pid: 4242,
            },
            false,
            true,
        ),
    ];
    for (name, nesting, lent, want) in rows {
        assert_eq!(takes_own_slot(&nesting, lent), want, "{name}");
    }
}

#[test]
fn a_dropped_no_build_inside_a_box_run_builds_on_no_slot() {
    let reason = r"app/App.csproj has no obj\project.assets.json here";
    let parent = Parent {
        held: Slot::Light,
        pid: 4242,
        start_ms: 1,
        marker: "light:4242:1".to_owned(),
        unjudged: None,
        stand_in: false,
        commit: false,
    };
    assert_eq!(
        dropped_line(reason, None, true, Slot::Heavy),
        format!("gate: dropped --no-build: {reason}; building on no slot")
    );
    assert_eq!(
        dropped_line(reason, None, false, Slot::Heavy),
        format!("gate: dropped --no-build: {reason}; building on a heavy slot")
    );
    assert_eq!(
        dropped_line(reason, Some(&parent), false, Slot::Heavy),
        format!("gate: dropped --no-build: {reason}; building on the parent gate's light slot")
    );
}

const HOT: Cores = Cores {
    avg: 3.0,
    peak: 4.0,
    free: 12.0,
};
const COLD: Cores = Cores {
    avg: 0.5,
    peak: 1.0,
    free: 12.0,
};

/// A passed run here on its own `slot` slot for `wall_s` seconds, `paused_s` of them paused, with `cores`.
fn judged(slot: Slot, wall_s: u64, paused_s: u64, cores: Cores) -> Judged {
    Judged {
        passed: true,
        own_slot: true,
        slot,
        commit: false,
        timing: Some(Timing {
            wall: Duration::from_secs(wall_s),
            adjusted: Some(1.0),
            paused: Duration::from_secs(paused_s),
            cores: Some(cores),
            nested_took_slot: false,
        }),
    }
}

#[test]
fn the_cores_line_is_said_only_for_a_misfit_of_a_judged_run() {
    let hot = judged(Slot::Light, 12, 0, HOT);
    let nested = Judged {
        timing: hot.timing.map(|timing| Timing {
            nested_took_slot: true,
            ..timing
        }),
        ..hot
    };
    let commit = |judged: Judged| Judged { commit: true, ..judged };
    let rows: [(&str, Judged, Option<&str>); 15] = [
        ("failed", Judged { passed: false, ..hot }, None),
        ("routed", Judged { timing: None, ..hot }, None),
        ("not on its own slot", Judged { own_slot: false, ..hot }, None),
        ("critical", judged(Slot::Critical, 12, 0, HOT), None),
        ("under 10 s unpaused", judged(Slot::Light, 12, 3, HOT), None),
        ("a gate under it took a slot", nested, None),
        ("hot", hot, Some("on a light slot")),
        ("cold", judged(Slot::Heavy, 10, 0, COLD), Some("on a heavy slot")),
        ("fitted", judged(Slot::Heavy, 12, 0, HOT), None),
        ("no slot, busy", judged(Slot::None, 12, 0, HOT), Some("on no slot")),
        ("no slot, quiet", judged(Slot::None, 12, 0, COLD), None),
        ("a hot commit", commit(hot), Some("the commit's hooks used 3.0 cores")),
        (
            "a cold commit",
            commit(judged(Slot::Heavy, 10, 0, COLD)),
            Some("hooks that keep under 1.5 busy fit on --slot light"),
        ),
        ("a fitted commit", commit(judged(Slot::Heavy, 12, 0, HOT)), None),
        ("a commit under 10 s unpaused", commit(judged(Slot::Light, 12, 3, HOT)), None),
    ];
    for (name, judged, want) in rows {
        let line = cores_hint_for(judged);
        match want {
            Some(part) => assert!(line.as_deref().is_some_and(|line| line.contains(part)), "{name}: {line:?}"),
            None => assert_eq!(line, None, "{name}"),
        }
    }
}

#[test]
fn the_cores_line_says_each_misfit_with_its_rounding() {
    let hot = Cores {
        avg: 7.44,
        peak: 14.6,
        free: 9.26,
    };
    assert_eq!(
        cores_line(hot, Hint::Hot, false),
        "gate: used 7.4 cores on average (peak 15, 9.3 free) on a light slot; work that keeps more than 2 busy belongs on heavy"
    );
    assert_eq!(
        cores_line(hot, Hint::Hot, true),
        concat!(
            "gate: the commit's hooks used 7.4 cores on average (peak 15, 9.3 free) on a light slot; ",
            "hooks that keep more than 2 busy belong on --slot heavy"
        )
    );
    let cold = Cores {
        avg: 0.04,
        peak: 0.5,
        free: 12.0,
    };
    assert_eq!(
        cores_line(cold, Hint::Cold, false),
        "gate: used 0.0 cores on average (peak 0, 12.0 free) on a heavy slot; work that keeps under 1.5 busy fits on light"
    );
    assert_eq!(
        cores_line(cold, Hint::Cold, true),
        concat!(
            "gate: the commit's hooks used 0.0 cores on average (peak 0, 12.0 free) on a heavy slot; ",
            "hooks that keep under 1.5 busy fit on --slot light"
        )
    );
    let busy = Cores {
        avg: 1.54,
        peak: 2.5,
        free: 3.0,
    };
    assert_eq!(
        cores_line(busy, Hint::Busy, false),
        "gate: used 1.5 cores on average (peak 2) on no slot; work that keeps 1.5 or more busy belongs on light or heavy"
    );
}

/// A `Pass::Here` of a run of `wall_s` wall seconds and `adjusted` load-adjusted seconds, `None` once the sampler
/// has failed.
fn here(wall_s: f64, adjusted: Option<f64>) -> Pass<'static> {
    Pass::Here(Timing {
        wall: Duration::from_secs_f64(wall_s),
        adjusted,
        paused: Duration::ZERO,
        cores: None,
        nested_took_slot: false,
    })
}

#[test]
fn a_release_s_wall_seconds_leave_the_paused_time_out() {
    let wall_seconds = |wall_s: u64, paused_s: u64| {
        let timing = Timing {
            wall: Duration::from_secs(wall_s),
            adjusted: None,
            paused: Duration::from_secs(paused_s),
            cores: None,
            nested_took_slot: false,
        };
        run_facts(timing, Verdict::Passed).wall_seconds
    };
    assert!((wall_seconds(20, 0) - 20.0).abs() < 1e-9, "nothing paused");
    assert!((wall_seconds(20, 12) - 8.0).abs() < 1e-9, "12 s of 20 s paused");
    assert!(wall_seconds(12, 20).abs() < 1e-9, "more paused than ran is no time, not a wrap");
}

#[test]
fn a_passed_line_says_a_run_here_ran_past_a_ceiling_its_clock_reached() {
    let rows: [(&str, Pass<'_>, &str); 5] = [
        (
            "so far past the ceiling the kill could not have missed it",
            here(41.0, Some(41.0)),
            "gate: passed in 41 s (load-adjusted 41 s, past its ceiling of 1 s). Full output: out.log",
        ),
        (
            "at the ceiling, which the kill reaches at once",
            here(41.0, Some(1.0)),
            "gate: passed in 41 s (load-adjusted 1 s, past its ceiling of 1 s). Full output: out.log",
        ),
        (
            "under the ceiling",
            here(41.0, Some(0.4)),
            "gate: passed in 41 s (load-adjusted 0 s, ceiling 1 s). Full output: out.log",
        ),
        (
            "the sampler failed with the wall time past the ceiling",
            here(41.0, None),
            "gate: passed in 41 s (load-adjusted unknown: the sampler failed, past its ceiling of 1 s). Full output: out.log",
        ),
        (
            "the sampler failed with the wall time under the ceiling",
            here(0.4, None),
            "gate: passed in 0 s (load-adjusted unknown: the sampler failed, ceiling 1 s). Full output: out.log",
        ),
    ];
    for (name, pass, want) in rows {
        assert_eq!(passed_line(pass, 1, "out.log"), want, "{name}");
    }
}

/// The base split of [`a_passed_line_on_a_builder_splits_the_command_s_time_from_each_transfer_it_made`]'s rows: a 76.4
/// s command and a 224 s push, the latter timed in `second`.
fn pushed_split(second: Duration) -> Split {
    Split {
        command: Duration::from_millis(76_400),
        push: 224 * second,
        ..Split::default()
    }
}

#[test]
fn a_passed_line_on_a_builder_splits_the_command_s_time_from_each_transfer_it_made() {
    let second = Duration::from_secs(1);
    let pushed = pushed_split(second);
    let rows = [
        (
            "the push alone",
            pushed,
            Some(70.4),
            "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s). Full output: out.log",
        ),
        (
            "the outputs fetched",
            Split {
                outputs: Some(Duration::from_millis(1_600)),
                ..pushed
            },
            Some(70.4),
            "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, outputs 2 s). Full output: out.log",
        ),
        (
            "the inputs and the LFS content sent, in the order they ran",
            Split {
                inputs: Some(2 * second),
                lfs: Some(Duration::from_millis(4_400)),
                ..pushed
            },
            Some(70.4),
            "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, inputs 2 s, lfs 4 s). \
             Full output: out.log",
        ),
        (
            "the inputs and the PC's build sent, in the order they ran",
            Split {
                inputs: Some(2 * second),
                sent_build: Some(5 * second),
                ..pushed
            },
            Some(70.4),
            "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, inputs 2 s, sent build 5 s). \
             Full output: out.log",
        ),
        (
            "the sync-back and the outputs fetched, in the order they ran",
            Split {
                sync_back: Some(3 * second),
                outputs: Some(Duration::ZERO),
                ..pushed
            },
            Some(70.4),
            "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, sync-back 3 s, outputs 0 s). \
             Full output: out.log",
        ),
        (
            "the box's clock at the ceiling",
            pushed,
            Some(300.0),
            "gate: passed in 301 s on builder (load-adjusted 300 s, past its ceiling of 300 s; command 76 s, push 224 s). Full output: out.log",
        ),
        (
            "no figure from the box, the command's wall time under the ceiling",
            pushed,
            None,
            "gate: passed in 301 s on builder (load-adjusted unknown: the sampler failed, ceiling 300 s; command 76 s, push 224 s). \
             Full output: out.log",
        ),
        (
            "no figure from the box, the command's wall time past the ceiling",
            Split {
                command: 300 * second,
                ..pushed
            },
            None,
            "gate: passed in 301 s on builder (load-adjusted unknown: the sampler failed, past its ceiling of 300 s; command 300 s, push \
             224 s). Full output: out.log",
        ),
        (
            "the snapshot, the preflight, the outputs and the install, the preflight under a second",
            Split {
                snapshot: Some(9 * second),
                preflight: Some(Duration::from_millis(999)),
                outputs: Some(second),
                install: Some(4 * second),
                ..pushed
            },
            Some(70.4),
            "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, snapshot 9 s, outputs 1 s, \
             install 4 s). Full output: out.log",
        ),
        (
            "the back check at one second",
            Split {
                back_check: Some(second),
                ..pushed
            },
            Some(70.4),
            "gate: passed in 301 s on builder (load-adjusted 70 s, ceiling 300 s; command 76 s, push 224 s, back check 1 s). \
             Full output: out.log",
        ),
    ];
    check_builder_passed_rows(&rows);
}

/// Asserts each of `rows`, a name, a split, the box's adjusted figure and the passed line it wants, is the passed line
/// of a 301 s run on `builder` with `second` its unit and a 300 s ceiling.
fn check_builder_passed_rows(rows: &[(&str, Split, Option<f64>, &str)]) {
    let second = Duration::from_secs(1);
    for &(name, split, adjusted, want) in rows {
        assert_eq!(
            passed_line(Pass::On("builder", 301 * second, split, adjusted), 300, "out.log"),
            want,
            "{name}"
        );
    }
}

#[test]
fn a_routed_release_journals_every_part_of_its_time_it_reached() {
    let second = Duration::from_secs(1);
    let split = Split {
        command: Duration::from_millis(76_400),
        push: 224 * second,
        snapshot: Some(9 * second),
        preflight: Some(Duration::from_millis(999)),
        outputs: Some(second),
        install: Some(4 * second),
        ..Split::default()
    };

    assert_eq!(
        phases(&split),
        vec![
            ("command", 76.4),
            ("push", 224.0),
            ("snapshot", 9.0),
            ("preflight", 0.999),
            ("outputs", 1.0),
            ("install", 4.0),
        ],
        "every part the run reached, by journal name, in order, whatever it took"
    );
    let snapshot_only = Split {
        snapshot: Some(9 * second),
        preflight: Some(Duration::from_millis(999)),
        ..Split::default()
    };
    assert_eq!(
        phases(&snapshot_only),
        Vec::new(),
        "a client that reached neither the push nor the run call has no phases"
    );
}

#[test]
fn a_log_reached_through_a_junction_into_the_state_root_is_inside_it() {
    let folder = crate::test_support::temp_dir().join(format!("gate-run-junction-{}", std::process::id()));
    if folder.exists() {
        fs::remove_dir_all(&folder).expect("a folder left by an earlier run can be removed");
    }
    let state = folder.join("state");
    fs::create_dir_all(&state).expect("the state folder can be made");
    let link = folder.join("link");
    let made = Command::new("cmd")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&link)
        .arg(&state)
        .output()
        .expect("cmd.exe runs");
    assert!(made.status.success(), "a junction needs no privilege: {made:?}");

    assert!(log_in_state_root(&link.join("x.log"), &state), "through the junction");
    assert!(log_in_state_root(&link.join("new").join("x.log"), &state), "into a folder not made yet");
    assert!(log_in_state_root(&folder.join("STATE").join("x.log"), &state), "in another case");
    assert!(
        !log_in_state_root(&folder.join("stateful.log"), &state),
        "a name that only starts the same"
    );
    assert!(!log_in_state_root(&folder.join("x.log"), &state), "beside the state folder");
    fs::remove_dir_all(&folder).expect("the test folder can be removed");
}
