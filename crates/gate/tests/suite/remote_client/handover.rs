//! A builder that cannot take the run: the next builder, the installed-gate handover, the push wait and the builder root.

use std::ffi::OsString;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use std::fs;
use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

use super::client::{CLIENT_IGNORED, Tuned, builder_ref, client_case, client_gate, client_gate_tuned, fallbacks, finish_with_pid, key_of, own};
use super::repo::{HOST, git_out, write};
use super::runs::{assert_handed_on, local_hooks_ran, logged_lines, map_folders, next_builder_case, open_to_another_account, stage_case, stage_gate};
use crate::support::{
    Case, FAKE_GATE, Outcome, allow_breakaway, assert_in_order, build_version, calls, events, finish, log_texts, shown, ssh_steps, start,
};

#[test]
fn a_box_of_another_version_is_not_routed() {
    let case = client_case("client-version");
    let steps = ssh_steps(&case, "ssh", &["version 0.0.0-other"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: not routed: builder runs gate 0.0.0-other, this PC {}", build_version(&case));
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: remote builder version; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    let events = events(&case);
    assert_eq!(fallbacks(&events), ["version"]);
    assert_eq!(builder_ref(&case, &format!("refs/gate/{}", key_of(&events))), "", "nothing was pushed");
}

/// A `builders` entry of another gate version is tried first, refuses, and the run goes on to `host` and runs there.
#[test]
fn a_builder_of_another_version_hands_the_run_to_the_next_builder() {
    let case = next_builder_case("client-next-builder-version");
    let steps = ssh_steps(&case, "ssh", &["on builder-a", "version 0.0.0-other", "on builder", "ok", "ok"]);
    let folders = map_folders(&case);
    let tuned = Tuned {
        folders: Some(&folders),
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_handed_on(&case, pid, &outcome, &steps, "version");
}

/// The build the handover cases' builder says it runs, which no build of the suite's gate is.
const OTHER_BUILD: &str = "0.0.0-other";

/// Puts fake-gate where the case's gate looks for the installed one, `<LOCALAPPDATA>\gate\bin\gate.exe`, answering
/// `--version` with `version` and ending a run with `exit` when given; the folder it records its run in.
fn install_fake_gate(case: &Case, version: &str, exit: Option<&str>) -> PathBuf {
    let bin = case.local_app_data().join("gate").join("bin");
    fs::create_dir_all(&bin).expect("the installed gate's folder can be made");
    fs::copy(FAKE_GATE, bin.join("gate.exe")).expect("fake-gate can be copied in as the installed gate");
    fs::write(bin.join("version.txt"), version).expect("the stand-in's version can be written");
    if let Some(exit) = exit {
        fs::write(bin.join("exit.txt"), exit).expect("the stand-in's status can be written");
    }
    bin
}

/// The gate of a routed run whose builder says it runs [`OTHER_BUILD`], started in the case folder's `start` folder
/// with `--cd ..` and the relative log `out.log`, `extra` after them; with that `start` folder and its words.
fn stale_gate(case: &Case, extra: &[&str]) -> (Command, PathBuf, Vec<OsString>) {
    let step = format!("version {OTHER_BUILD}");
    let steps = ssh_steps(case, "ssh", &[step.as_str()]);
    let start = case.folder().join("start");
    fs::create_dir_all(&start).expect("the start folder can be made");
    let mut before = vec!["--cd", ".."];
    before.extend(extra);
    let tuned = Tuned {
        extra: &before,
        ..Tuned::default()
    };
    let mut gate = client_gate_tuned(case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran here"]);
    gate.current_dir(&start);
    let words = gate.get_args().map(std::ffi::OsStr::to_owned).collect();
    (gate, start, words)
}

/// Asserts the stale gate `pid` handed its run to the installed gate recorded in `bin`, which ended 7: the status is the
/// installed gate's, which got the gate's `words` verbatim, the `start` folder and this gate's build as its marker; the
/// handover line is said and no verdict of the stale gate's, whose journal holds its version fallback and its release.
fn assert_handed_over(case: &Case, pid: u32, outcome: &Outcome, (bin, start, words): (&Path, &Path, &[OsString])) {
    let own_build = build_version(case);
    assert_eq!(outcome.code, Some(7), "the installed gate's own status: {outcome:?}");
    assert!(outcome.stdout.contains("fake-gate ran"), "{outcome:?}");
    let argv = fs::read_to_string(bin.join("argv.txt")).expect("the installed gate ran");
    let given = words.iter().fold(String::new(), |mut given, word| {
        given.push_str(&word.to_string_lossy());
        given.push('\n');
        given
    });
    assert_eq!(argv, given, "the installed gate got the gate's words verbatim");
    let cwd = fs::read_to_string(bin.join("cwd.txt")).expect("the installed gate wrote its folder");
    assert_eq!(Path::new(&cwd), start, "it ran in the folder the gate was started in, before --cd");
    let marker = fs::read_to_string(bin.join("marker.txt")).expect("the installed gate wrote its marker");
    assert_eq!(marker, own_build, "the marker names the stale gate's build");
    let line = format!("gate: this gate is {own_build}, the installed one is {OTHER_BUILD}; handing the run to it");
    assert!(outcome.stderr.lines().any(|said| said == line), "{outcome:?}");
    assert!(
        !outcome.stderr.contains("gate: passed") && !outcome.stderr.contains("gate: FAILED"),
        "the stale gate says no verdict: {outcome:?}"
    );
    let own = own(case, pid);
    assert_eq!(fallbacks(&own), ["version"], "{own:#?}");
    assert_eq!(own.iter().filter(|said| said["event"] == "release").count(), 1, "{own:#?}");
}

/// Asserts the run whose builder said it runs [`OTHER_BUILD`] fell back `version` and ran here as it does with no
/// installed gate to hand it to, and that no installed gate ran.
fn assert_kept_here(case: &Case, outcome: &Outcome, bin: Option<&Path>) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let line = format!("gate: not routed: builder runs gate {OTHER_BUILD}, this PC {}", build_version(case));
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert_ran_here_not_handed(case, outcome, bin);
}

/// Asserts a run that fell back `version` ran here, saying nothing of a handover, and the installed gate in `bin`, if
/// any, never ran.
fn assert_ran_here_not_handed(case: &Case, outcome: &Outcome, bin: Option<&Path>) {
    assert!(outcome.stderr.contains("gate: remote builder version; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert!(!outcome.stderr.contains("handing the run"), "{outcome:?}");
    assert_eq!(fallbacks(&events(case)), ["version"]);
    if let Some(bin) = bin {
        assert!(!bin.join("argv.txt").exists(), "the installed gate never ran a run");
    }
}

#[test]
fn a_stale_gate_hands_a_refused_run_to_the_installed_gate() {
    let case = client_case("client-handover");
    let bin = install_fake_gate(&case, OTHER_BUILD, Some("7"));
    let (gate, start, words) = stale_gate(&case, &[]);

    let (pid, outcome) = finish_with_pid(gate);

    assert_handed_over(&case, pid, &outcome, (&bin, &start, &words));
}

/// A run handed over on its trial counts no trial of its own: the installed gate's run counts the one it makes.
#[test]
fn a_stale_gate_that_hands_a_trial_over_counts_none() {
    allow_breakaway();
    let case = crate::routing::trial_case("client-handover-trial", None);
    write(&case, ".gitignore", CLIENT_IGNORED);
    fs::create_dir_all(case.folder().join("ssh")).expect("the stand-in's folder can be made");
    // The learned runs are those of the command the stale gate runs.
    crate::store_files::edit_store(&case, |keys| {
        *keys = std::mem::take(keys)
            .into_iter()
            .map(|(key, history)| (key.replace("ran there", "ran here"), history))
            .collect();
    });
    let bin = install_fake_gate(&case, OTHER_BUILD, Some("7"));
    let (gate, start, words) = stale_gate(&case, &[]);

    let (pid, outcome) = finish_with_pid(gate);

    assert_handed_over(&case, pid, &outcome, (&bin, &start, &words));
    let said = format!("gate: balanced to {HOST}: about 2 min, 4 free, trial (");
    assert!(outcome.stderr.contains(&said), "the run was a trial: {outcome:?}");
    let release = crate::routing::release_of(&case, pid);
    let entries = release["balanced"].as_array().expect("the release keeps the scored builders");
    assert_eq!(entries.len(), 2, "{release}");
    assert!(entries.iter().all(|entry| entry.get("trial").is_none()), "{release}");
    assert_eq!(crate::routing::counted_on(&case, HOST), [], "no missed trial is counted");
}

#[test]
fn a_pinned_stale_gate_hands_its_run_over_too() {
    let case = client_case("client-handover-pinned");
    let bin = install_fake_gate(&case, OTHER_BUILD, Some("7"));
    let (gate, start, words) = stale_gate(&case, &["--builder", HOST]);

    let (pid, outcome) = finish_with_pid(gate);

    assert_handed_over(&case, pid, &outcome, (&bin, &start, &words));
    let argv = fs::read_to_string(bin.join("argv.txt")).expect("the installed gate ran");
    assert!(argv.lines().any(|word| word == "--builder"), "{argv}");
}

#[test]
fn an_installed_gate_of_this_gate_s_own_version_takes_no_handover() {
    let case = client_case("client-handover-own");
    let bin = install_fake_gate(&case, &build_version(&case), Some("7"));
    let (gate, _, _) = stale_gate(&case, &[]);

    let outcome = finish(gate);

    assert_kept_here(&case, &outcome, Some(&bin));
}

#[test]
fn an_installed_gate_unlike_the_builder_takes_no_handover() {
    let case = client_case("client-handover-unlike");
    let bin = install_fake_gate(&case, "0.0.0-third", Some("7"));
    let (gate, _, _) = stale_gate(&case, &[]);

    let outcome = finish(gate);

    assert_kept_here(&case, &outcome, Some(&bin));
}

#[test]
fn a_handed_over_gate_never_hands_over_again() {
    let case = client_case("client-handover-again");
    let bin = install_fake_gate(&case, OTHER_BUILD, Some("7"));
    let (mut gate, _, _) = stale_gate(&case, &[]);
    gate.env("GATE_HANDED_OVER", "x");

    let outcome = finish(gate);

    assert_kept_here(&case, &outcome, Some(&bin));
}

#[test]
fn no_installed_gate_keeps_today_s_fallback() {
    let case = client_case("client-handover-none");
    let (gate, _, _) = stale_gate(&case, &[]);

    let outcome = finish(gate);

    assert_kept_here(&case, &outcome, None);
}

/// The drain poll of the push-wait cases, short so a wait of a few polls ends soon.
const PUSH_POLL: [&str; 2] = ["--test-drain-poll-ms", "50"];
/// The steps of a push-wait case whose builder keeps its other build, for every call however many the wait makes.
const OTHER_BUILD_POLLS: [&str; 1] = ["repeat version 0.0.0-other"];

/// Writes the case's push-pending marker beside its installed gate, `<LOCALAPPDATA>\gate\bin\push-pending`, naming
/// `version` as the install writes it; its path.
fn write_push_pending(case: &Case, version: &str) -> PathBuf {
    let bin = case.local_app_data().join("gate").join("bin");
    fs::create_dir_all(&bin).expect("the installed gate's folder can be made");
    let marker = bin.join("push-pending");
    fs::write(&marker, format!("{version}\n")).expect("the marker can be written");
    marker
}

/// The line a routed run of the case's gate says as it starts to wait for the pending push.
fn push_waiting_line(case: &Case) -> String {
    format!(
        "gate: waiting for the pending gate push to bring the builder {HOST} to gate {}",
        build_version(case)
    )
}

/// The gate of a push-wait case's routed run through `steps`, polling every [`PUSH_POLL`], its command saying `said`.
fn push_wait_gate(case: &Case, steps: &Path, said: &str) -> Command {
    let tuned = Tuned {
        extra: &PUSH_POLL,
        ..Tuned::default()
    };
    client_gate_tuned(case, "out.log", steps, &tuned, &[r".\tool.exe", "out", said])
}

/// Asserts the run that ended `outcome` waited for the push once and then ran on the builder, its calls through `steps`
/// `preflights` preflights and one run, with no fallback.
fn assert_waited_for_the_push_then_ran(case: &Case, outcome: &Outcome, steps: &Path, preflights: usize) {
    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stdout.contains("ran there"), "{outcome:?}");
    let waiting = push_waiting_line(case);
    assert_eq!(
        outcome.stderr.lines().filter(|line| *line == waiting).count(),
        1,
        "the waiting line is said once: {outcome:?}"
    );
    let mut expected = vec!["preflight"; preflights];
    expected.push("run");
    assert_eq!(calls(steps), expected, "{outcome:?}");
    assert_eq!(fallbacks(&events(case)), Vec::<&str>::new(), "{outcome:?}");
}

#[test]
fn a_run_waits_for_a_pending_push_and_routes_once_the_builder_has_its_build() {
    let case = client_case("client-push-wait");
    write_push_pending(&case, &build_version(&case));
    // The call and the first poll meet the builder's other build; the second poll finds this PC's, the call after it
    // runs there.
    let steps = ssh_steps(&case, "ssh", &["version 0.0.0-other", "version 0.0.0-other", "ok", "ok", "ok"]);

    let outcome = finish(push_wait_gate(&case, &steps, "ran there"));

    assert_waited_for_the_push_then_ran(&case, &outcome, &steps, 4);
}

#[test]
fn a_run_stops_waiting_once_gate_push_clears_the_marker_and_falls_back_version() {
    let case = client_case("client-push-wait-cleared");
    let marker = write_push_pending(&case, &build_version(&case));
    let steps = ssh_steps(&case, "ssh", &OTHER_BUILD_POLLS);
    let running = start(push_wait_gate(&case, &steps, "ran here"));

    // The refused call, three whole polls and the start of a fourth.
    running.wait_until("the call and three polls of the wait", || calls(&steps).len() >= 5);
    assert_eq!(logged_lines(&case, "out.log", &push_waiting_line(&case)), 1, "logged as it is said");
    let refusals = logged_lines(&case, "out.log", "gate: not routed: builder runs gate");
    assert!((1..=2).contains(&refusals), "the call's and one of the polls', not {refusals}");
    fs::remove_file(&marker).expect("the marker can be removed, as gate push clears it");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    let stopped = format!("gate: stopped waiting for the builder {HOST}: the push is no longer pending");
    let waiting = push_waiting_line(&case);
    assert_in_order(
        &outcome.stderr,
        &[waiting.as_str(), stopped.as_str(), "gate: remote builder version; running here"],
    );
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(fallbacks(&events(&case)), ["version"]);
    assert!(calls(&steps).iter().all(|verb| verb == "preflight"), "nothing ran there");
}

#[test]
fn a_first_call_with_no_gate_box_waits_for_the_push_too() {
    let case = client_case("client-push-wait-no-box-first");
    write_push_pending(&case, &build_version(&case));
    // The call meets the builder between the push's move of its old gate.exe aside and its move of the new one in: a
    // version refusal that names no build.
    let steps = ssh_steps(&case, "ssh", &["exit 9009", "ok", "ok", "ok"]);

    let outcome = finish(push_wait_gate(&case, &steps, "ran there"));

    assert_waited_for_the_push_then_ran(&case, &outcome, &steps, 3);
}

#[test]
fn a_malformed_push_pending_marker_is_said_to_the_log_alone_and_takes_no_wait() {
    let case = client_case("client-push-wait-malformed");
    let marker = write_push_pending(&case, "two\nlines");
    let steps = ssh_steps(&case, "ssh", &["version 0.0.0-other"]);

    let outcome = finish(push_wait_gate(&case, &steps, "ran here"));

    assert_kept_here(&case, &outcome, None);
    assert!(!outcome.stderr.contains("push-pending marker"), "said to the log alone: {outcome:?}");
    let line = format!("gate: the push-pending marker {} is malformed", marker.display());
    let log = log_texts(&case.folder().join("out.log"));
    assert_eq!(log.lines().filter(|said| said.ends_with(&line)).count(), 1, "said to the log once: {log}");
    assert_eq!(calls(&steps), ["preflight"]);
}

#[test]
fn a_poll_with_no_gate_box_keeps_the_push_wait() {
    let case = client_case("client-push-wait-no-box");
    write_push_pending(&case, &build_version(&case));
    // The poll meets the builder between the push's move of its old gate.exe aside and its move of the new one in.
    let steps = ssh_steps(&case, "ssh", &["version 0.0.0-other", "exit 9009", "ok", "ok", "ok"]);

    let outcome = finish(push_wait_gate(&case, &steps, "ran there"));

    assert_waited_for_the_push_then_ran(&case, &outcome, &steps, 4);
}

#[test]
fn a_stale_or_future_push_pending_marker_takes_no_wait() {
    for (name, at) in [
        ("stale", SystemTime::now() - Duration::from_mins(11)),
        ("future", SystemTime::now() + Duration::from_hours(24)),
    ] {
        let case = client_case(&format!("client-push-wait-{name}"));
        let marker = write_push_pending(&case, &build_version(&case));
        fs::File::options()
            .write(true)
            .open(&marker)
            .and_then(|file| file.set_modified(at))
            .expect("the marker's last write can be set");
        let steps = ssh_steps(&case, "ssh", &["version 0.0.0-other"]);

        let outcome = finish(push_wait_gate(&case, &steps, "ran here"));

        assert_kept_here(&case, &outcome, None);
        assert!(!outcome.stderr.contains("pending gate push"), "{name}: {outcome:?}");
        assert_eq!(calls(&steps), ["preflight"], "{name}");
    }
}

#[test]
fn a_stale_gate_still_hands_over_with_a_push_pending_marker() {
    let case = client_case("client-push-wait-stale-gate");
    let bin = install_fake_gate(&case, OTHER_BUILD, Some("7"));
    write_push_pending(&case, OTHER_BUILD);
    let (gate, start, words) = stale_gate(&case, &[]);

    let (pid, outcome) = finish_with_pid(gate);

    assert_handed_over(&case, pid, &outcome, (&bin, &start, &words));
    assert!(!outcome.stderr.contains("pending gate push"), "{outcome:?}");
}

#[test]
fn a_run_waiting_for_a_push_holds_a_drain_marker() {
    let case = client_case("client-push-wait-marker");
    let marker = write_push_pending(&case, &build_version(&case));
    let steps = ssh_steps(&case, "ssh", &OTHER_BUILD_POLLS);
    let running = start(push_wait_gate(&case, &steps, "ran here"));
    let pid = running.id();
    let folder = gate_state::v1::drain_marker_dir(&case.root(), None);
    let own = |folder: &Path| {
        fs::read_dir(folder).map_or(0, |entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(&format!("{pid}-")))
                .count()
        })
    };

    running.wait_until("the run's drain marker", || own(&folder) == 1);
    fs::remove_file(&marker).expect("the marker can be removed, as gate push clears it");
    let outcome = running.finish();

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(outcome.stderr.contains(&push_waiting_line(&case)), "{outcome:?}");
    assert_eq!(own(&folder), 0, "the drain marker is gone once the wait ends: {outcome:?}");
}

#[test]
fn a_commit_stage_takes_no_push_wait() {
    let case = stage_case("client-stage-push-wait", &["write", "a.txt", "fixed"]);
    write_push_pending(&case, &build_version(&case));
    let steps = ssh_steps(&case, "ssh", &["version 0.0.0-other"]);
    let base = git_out(&case, &[], &["rev-parse", "HEAD"]);

    let outcome = finish(stage_gate(&case, &steps));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(!outcome.stderr.contains("pending gate push"), "{outcome:?}");
    assert!(local_hooks_ran(&case), "the commit ran its hooks here: {outcome:?}");
    assert_eq!(git_out(&case, &[], &["rev-parse", "HEAD~1"]), base, "the commit was made: {outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
}

/// A builder with no gate box is refused for `version` by what the box said, not by this PC's compare of its build:
/// no handover, whatever the installed gate runs.
#[test]
fn a_box_s_own_version_refusal_takes_no_handover() {
    let case = client_case("client-handover-box");
    let bin = install_fake_gate(&case, OTHER_BUILD, Some("7"));
    let steps = ssh_steps(&case, "ssh", &["exit 9009"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert!(
        outcome
            .stderr
            .contains("gate: not routed: builder has no gate box that takes this run (preflight status 9009)"),
        "{outcome:?}"
    );
    assert_ran_here_not_handed(&case, &outcome, Some(&bin));
}

/// A `builders` entry whose connection drops is tried first, is unreachable, and the run goes on to `host` and runs
/// there.
#[test]
fn an_unreachable_builder_hands_the_run_to_the_next_builder() {
    let case = next_builder_case("client-next-builder-unreachable");
    let steps = ssh_steps(&case, "ssh", &["on builder-a", "drop", "on builder", "ok", "ok"]);
    let folders = map_folders(&case);
    let tuned = Tuned {
        folders: Some(&folders),
        ..Tuned::default()
    };

    let (pid, outcome) = finish_with_pid(client_gate_tuned(&case, "out.log", &steps, &tuned, &[r".\tool.exe", "out", "ran there"]));

    assert_eq!(outcome.code, Some(0), "{outcome:?}");
    assert_handed_on(&case, pid, &outcome, &steps, "unreachable");
}

/// The real box, judging its own image under `GATE_TEST_BOX_TRUST=check`, refuses the `target\` gate this user owns;
/// the run falls back to local and says why.
#[test]
fn a_builder_whose_gate_is_not_admin_installed_falls_back_to_local() {
    let case = client_case("client-untrusted-box");
    let steps = ssh_steps(&case, "ssh", &["ok"]);
    let mut gate = client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here", "exit", "3"]);
    gate.env("GATE_TEST_BOX_TRUST", "check");

    let outcome = finish(gate);

    assert_eq!(outcome.code, Some(3), "the local command's status: {outcome:?}");
    let refusal = "gate: not routed: builder's gate is not installed where only administrators can change it (";
    let said = outcome.stderr.lines().find(|line| line.starts_with(refusal));
    assert!(said.is_some_and(|line| line.ends_with("); run gate check --builder")), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: remote builder install; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["install"]);
}

/// The real box refuses a work root another account may write in; the run falls back to local, saying the box's why
/// once, with the installer step that locks the root down.
#[test]
fn a_builder_whose_work_root_is_open_falls_back_root() {
    let case = client_case("client-open-root");
    let root = case.folder().join("builder");
    fs::create_dir_all(&root).expect("the builder root can be made");
    open_to_another_account(&root);
    let steps = ssh_steps(&case, "ssh", &["ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here", "exit", "3"]));

    assert_eq!(outcome.code, Some(3), "the local command's status: {outcome:?}");
    let line = format!(
        "gate: not routed: builder's work root is not locked down: {} lets S-1-0-0 add files to it; run the installer's \
         \"Gate work root\" step (install-toolchains.ps1 -Only \"Gate work root\")",
        shown(&root)
    );
    assert_eq!(outcome.stderr.lines().filter(|said| *said == line).count(), 1, "{outcome:?}");
    assert!(outcome.stderr.contains("gate: remote builder root; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["root"]);
    assert!(!root.join("work").exists(), "no work folder is made: {outcome:?}");
}

/// A locked work root another process holds open with delete access is busy, not unsafe: the run falls back to local
/// for the same reason, saying the box's busy line, which names no installer step.
#[test]
fn a_builder_whose_work_root_is_busy_falls_back_root() {
    let case = client_case("client-busy-root");
    let root = case.folder().join("builder");
    fs::create_dir_all(&root).expect("the builder root can be made");
    let user = gate_win32::current_user_sid().expect("this user's SID can be read");
    let grant = format!("*{user}:(OI)(CI)F");
    let locked = Command::new("icacls")
        .arg(&root)
        .args([
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
            &grant,
            "/q",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("icacls starts");
    assert!(locked.status.success(), "the root is locked as the installer locks it: {locked:?}");
    let other = fs::File::options()
        .access_mode(DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&root)
        .expect("the root can be opened with delete access");
    let steps = ssh_steps(&case, "ssh", &["ok"]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here", "exit", "3"]));

    drop(other);
    assert_eq!(outcome.code, Some(3), "the local command's status: {outcome:?}");
    let line = format!(
        "gate: not routed: builder's work root is busy: {} is open in another process; retry when it is closed",
        shown(&root)
    );
    assert_eq!(outcome.stderr.lines().filter(|said| *said == line).count(), 1, "{outcome:?}");
    assert!(outcome.stderr.contains("gate: remote builder root; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight"]);
    assert_eq!(fallbacks(&events(&case)), ["root"]);
}

/// A box that passed the preflight and refuses its install at the run call, before the command started, falls back to
/// local as at the preflight.
#[test]
fn a_box_that_refuses_its_install_at_the_run_call_falls_back_to_local() {
    let case = client_case("client-untrusted-run");
    let why = r"C:\gate\gate-desktop-helper.exe is owned by S-1-5-21-1, not SYSTEM, Administrators or TrustedInstaller";
    let refused = format!("say-exit 1 gate: the builder's gate install is not trusted: {why}");
    let steps = ssh_steps(&case, "ssh", &["ok", &refused]);

    let outcome = finish(client_gate(&case, "out.log", &steps, &[r".\tool.exe", "out", "ran here", "exit", "3"]));

    assert_eq!(outcome.code, Some(3), "the local command's status: {outcome:?}");
    let line = format!("gate: not routed: builder's gate is not installed where only administrators can change it ({why}); run gate check --builder");
    assert!(outcome.stderr.contains(&line), "{outcome:?}");
    assert!(outcome.stderr.contains("gate: remote builder install; running here"), "{outcome:?}");
    assert!(outcome.stdout.contains("ran here"), "{outcome:?}");
    assert_eq!(calls(&steps), ["preflight", "run"]);
    assert_eq!(fallbacks(&events(&case)), ["install"]);
}
