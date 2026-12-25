//! The cases of a run's outputs: what is packed for the PC, and what is packed once its client has gone.

use std::fs;
use std::io::{BufRead, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::console::Forwarding;
use crate::console::{LineSink, Output, RecordingSink, Stream};
use crate::git::CLOSED_STATUS;
use crate::heartbeat::{self, Periods};
use crate::lines::{CommandEnd, FAILED_STATUS};
use crate::run::brought_back::{Packing, brought_back, cut_ended};
use crate::run::readying::{Sources, prepared};
use crate::run::{DrainSeams, Ready, Watches, run_reading};

use super::{
    Case, HANG_GUARD, KEY, MarkingSink, NO_FILES, NONCE, archive_name, decoded, dumps_case, failure_json, fed, free_watches, git, identity,
    members_of, outputs_case, outputs_said, own_path, quiet_periods, record_of, run_fed, tmp_cleared, tmpdir_seen,
};

#[test]
fn a_run_with_globs_packs_a_new_file_and_names_its_archive() {
    let (case, commit) = outputs_case("outputs-packed");
    let json = case.outputs_json(&commit, "mkdir -p bin && echo new > bin/new.txt", &json!(["bin/**"]));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 0, "{said:?}");
    let line = format!("gate-remote-outputs: 1 {}", archive_name());
    assert_eq!(outputs_said(&said), [line.as_str()], "{said:?}");
    let size = format!(
        "gate-remote-outputs-size: {}",
        fs::metadata(case.archive()).expect("the archive is there").len()
    );
    let before = said
        .iter()
        .position(|(_, said)| *said == line)
        .and_then(|at| at.checked_sub(1))
        .and_then(|before| said.get(before));
    assert!(
        before.is_some_and(|(_, before)| *before == size),
        "the archive's size line, just before the outputs line: {said:?}"
    );
    assert_eq!(members_of(&case.archive()), ["bin/new.txt"]);
}

#[test]
fn a_run_without_globs_reads_only_the_request_line() {
    let case = Case::new("outputs-unread");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let mut input = fed(NO_FILES);
    let (status, said) = run_fed(&case.commanded(&commit, &["true"]), &mut input, &free_watches());
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(input.position(), 0, "nothing past the request line is read");
    assert!(outputs_said(&said).is_empty(), "{said:?}");
}

/// An input that, at its first read, waits within a hang guard for `marker`, which the first heartbeat makes, and
/// notes whether it came and whether the work folder `work` was there yet; then reads `bytes`.
struct Watched {
    marker: PathBuf,
    work: PathBuf,
    seen: Option<(bool, bool)>,
    bytes: Cursor<Vec<u8>>,
}

impl Watched {
    fn look(&mut self) {
        if self.seen.is_some() {
            return;
        }
        let guard = Instant::now() + HANG_GUARD;
        while !self.marker.exists() && Instant::now() < guard {
            thread::sleep(Duration::from_millis(10));
        }
        self.seen = Some((self.marker.exists(), self.work.exists()));
    }
}

impl Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.look();
        self.bytes.read(buf)
    }
}

impl BufRead for Watched {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        self.look();
        self.bytes.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.bytes.consume(amount);
    }
}

#[test]
fn the_outputs_manifest_is_read_after_the_first_beat_and_before_the_layout() {
    let case = Case::new("outputs-beat");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let marker = case.base.with_file_name("beaten");
    let payload = decoded(&case.outputs_json(&commit, "true", &json!(["bin/**"])));
    let output = Arc::new(Output::new(MarkingSink {
        lines: Mutex::new(Vec::new()),
        marker: marker.clone(),
    }));
    let periods = Periods {
        heartbeat: Duration::from_millis(1),
        ..Periods::default()
    };
    let mut input = Watched {
        marker,
        work: PathBuf::from(case.work()),
        seen: None,
        bytes: fed(NO_FILES),
    };
    let sources = Sources {
        login: own_path,
        start: heartbeat::start,
        input: &mut input,
        drain: DrainSeams::default(),
        lock_wait: None,
    };
    let ready = prepared(&payload, &output, periods, sources);
    let lines = || output.sink().said();
    assert!(ready.is_ok(), "the run is ready: {:?}", lines());
    let mut ready = ready.expect("the run is ready");
    tmp_cleared(&mut ready);
    let Ready { pump, .. } = ready;
    if let Some(pump) = pump {
        heartbeat::stop(pump);
    }
    assert_eq!(input.seen, Some((true, false)), "read after a beat, before the layout");
    assert_eq!(input.bytes.position(), NO_FILES.len() as u64, "the manifest line is read whole");
}

#[test]
fn a_failed_command_with_no_test_results_glob_packs_nothing_and_says_no_outputs_line() {
    let (case, commit) = outputs_case("outputs-failed");
    let json = case.outputs_json(&commit, "mkdir -p bin && echo new > bin/new.txt; exit 3", &json!(["bin/**"]));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 3, "{said:?}");
    assert!(outputs_said(&said).is_empty(), "{said:?}");
    assert!(!said.iter().any(|(_, line)| line.starts_with("gate: remote outputs")), "{said:?}");
    assert!(!case.archive().exists(), "nothing is packed");
}

/// A case whose snapshot holds `a.txt` and ignores `bin/` and `TestResults/`, so neither a file a command writes in
/// `bin` nor a report it leaves in `TestResults` is in a back commit; the case and its snapshot.
fn reports_case(name: &str) -> (Case, String) {
    let case = Case::new(name);
    let commit = case.snapshot(&[("a.txt", "a\n"), (".gitignore", "bin/\nTestResults/\n")]);
    (case, commit)
}

/// A command that writes `bin/new.txt` and the report `TestResults/r.trx`, then fails with 3.
const FAILS_WITH_A_REPORT: &str = "mkdir -p bin TestResults && echo new > bin/new.txt && echo trx > TestResults/r.trx; exit 3";

/// The output globs of a run that writes [`FAILS_WITH_A_REPORT`]'s files: one of its build, one of its reports.
const BIN_AND_REPORTS: [&str; 2] = ["bin/**", "**/TestResults/**"];

#[test]
fn a_failed_command_packs_its_test_reports_alone() {
    let (case, commit) = reports_case("outputs-failed-reports");
    let json = case.outputs_json(&commit, FAILS_WITH_A_REPORT, &json!(BIN_AND_REPORTS));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 3, "the command's own status: {said:?}");
    let line = format!("gate-remote-outputs: 1 {}", archive_name());
    assert_eq!(outputs_said(&said), [line.as_str()], "{said:?}");
    assert_eq!(members_of(&case.archive()), ["TestResults/r.trx"], "only the report comes back");
}

/// A command that writes `bin/new.txt`, the report `TestResults/r.trx` and the dump `dumps/a.dmp`, then fails with
/// 3.
const FAILS_WITH_A_DUMP: &str =
    "mkdir -p bin TestResults dumps && echo new > bin/new.txt && echo trx > TestResults/r.trx && echo dmp > dumps/a.dmp; exit 3";

#[test]
fn a_failed_command_with_a_failure_output_glob_packs_its_file() {
    let (case, commit) = dumps_case("outputs-failed-dump");
    let json = failure_json(&case, &commit, FAILS_WITH_A_DUMP, (&["bin/**"], &["dumps/*.dmp"]));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 3, "the command's own status: {said:?}");
    let line = format!("gate-remote-outputs: 1 {}", archive_name());
    assert_eq!(outputs_said(&said), [line.as_str()], "{said:?}");
    assert_eq!(members_of(&case.archive()), ["dumps/a.dmp"], "the dump comes back, the build does not");
}

#[test]
fn a_failed_command_with_both_kinds_of_glob_packs_both() {
    let (case, commit) = dumps_case("outputs-failed-both");
    let json = failure_json(&case, &commit, FAILS_WITH_A_DUMP, (&BIN_AND_REPORTS, &["dumps/*.dmp"]));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 3, "the command's own status: {said:?}");
    let line = format!("gate-remote-outputs: 2 {}", archive_name());
    assert_eq!(outputs_said(&said), [line.as_str()], "{said:?}");
    assert_eq!(members_of(&case.archive()), ["TestResults/r.trx", "dumps/a.dmp"]);
}

#[test]
fn a_passing_command_does_not_pack_a_file_only_a_failure_output_glob_matches() {
    let (case, commit) = dumps_case("outputs-passed-dump");
    let command = "mkdir -p dumps && echo dmp > dumps/a.dmp";
    let json = failure_json(&case, &commit, command, (&[], &["dumps/*.dmp"]));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(outputs_said(&said), [crate::outputs::NOTHING_PACKED], "{said:?}");
    assert!(!case.archive().exists(), "nothing is packed");
}

#[test]
fn a_failed_command_with_a_cross_build_packs_its_test_reports_without_it() {
    let (case, commit) = reports_case("outputs-failed-cross");
    let marker = case.base.with_file_name("cross-ran");
    let cross = format!(": > '{}'", marker.display());
    let json = case.json(
        &commit,
        &json!({
            "Command": ["/bin/sh", "-c", FAILS_WITH_A_REPORT],
            "Identity": identity(),
            "Outputs": BIN_AND_REPORTS,
            "CrossBuild": { "Rid": "win-x64", "Words": ["/bin/sh", "-c", cross] },
        }),
    );
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 3, "the command's own status: {said:?}");
    assert!(!marker.exists(), "no cross build ran");
    assert!(!said.iter().any(|(_, line)| line.starts_with("gate: the cross build")), "{said:?}");
    let line = format!("gate-remote-outputs: 1 {}", archive_name());
    assert_eq!(outputs_said(&said), [line.as_str()], "{said:?}");
    assert_eq!(members_of(&case.archive()), ["TestResults/r.trx"], "only the report comes back");
}

#[test]
fn a_failed_command_whose_test_results_glob_matches_nothing_says_nothing_packed() {
    let (case, commit) = reports_case("outputs-failed-unmatched");
    let script = "mkdir -p bin && echo new > bin/new.txt; exit 3";
    let json = case.outputs_json(&commit, script, &json!(BIN_AND_REPORTS));
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 3, "the command's own status: {said:?}");
    assert_eq!(outputs_said(&said), ["gate-remote-outputs: 0"], "{said:?}");
    assert!(!case.archive().exists(), "nothing is packed");
}

#[test]
fn a_failed_command_whose_reports_are_not_brought_back_keeps_its_status() {
    let (case, commit) = reports_case("outputs-failed-malformed");
    let json = case.outputs_json(&commit, FAILS_WITH_A_REPORT, &json!(BIN_AND_REPORTS));
    let (status, said) = run_fed(&json, &mut fed("not a manifest\n"), &free_watches());
    assert_eq!(status, 3, "the command's own status, not 1: {said:?}");
    assert!(
        said.iter()
            .any(|(stream, line)| *stream == Stream::Err && line.starts_with("gate: remote outputs not brought back: ")),
        "{said:?}"
    );
    assert!(!case.archive().exists(), "nothing is packed");
}

#[test]
fn a_back_commit_s_path_is_not_packed() {
    let (case, commit) = outputs_case("outputs-back");
    let script = "mkdir -p out bin && echo c > out/committed.txt && echo k > bin/kept.txt";
    let (status, said) = run_fed(
        &case.outputs_json(&commit, script, &json!(["out/**", "bin/**"])),
        &mut fed(NO_FILES),
        &free_watches(),
    );
    assert_eq!(status, 0, "{said:?}");
    let back = case.back_commit().expect("the back ref is pushed");
    assert_eq!(
        git(&[&format!("--git-dir={}", case.bare()), "show", &format!("{back}:out/committed.txt")]),
        "c"
    );
    assert_eq!(members_of(&case.archive()), ["bin/kept.txt"], "the back commit's path stays out");
}

#[test]
fn a_malformed_manifest_is_said_after_the_command_and_ends_the_run_1() {
    let (case, commit) = outputs_case("outputs-malformed");
    let json = case.outputs_json(&commit, "echo ran; mkdir -p bin && echo new > bin/new.txt", &json!(["bin/**"]));
    let (status, said) = run_fed(&json, &mut fed("not a manifest\n"), &free_watches());
    assert_eq!(status, 1, "{said:?}");
    let ran = said.iter().position(|(stream, line)| *stream == Stream::Out && line == "ran");
    let failed = said
        .iter()
        .position(|(stream, line)| *stream == Stream::Err && line.starts_with("gate: remote outputs not brought back: "));
    assert!(ran.is_some() && failed.is_some() && ran < failed, "said after the command: {said:?}");
    assert!(!case.archive().exists(), "nothing is packed");
}

#[test]
fn the_budget_seam_trims_an_archive_alone_over_it_and_says_so() {
    let (case, commit) = outputs_case("outputs-budget");
    let json = case.outputs_json(&commit, "mkdir -p bin && echo new > bin/new.txt", &json!(["bin/**"]));
    let watches = Watches { budget: 1, ..free_watches() };
    let (status, said) = run_fed(&json, &mut fed(NO_FILES), &watches);
    assert_eq!(status, 1, "{said:?}");
    let line = format!("gate-remote-outputs: 1 {}", archive_name());
    assert_eq!(outputs_said(&said), [line.as_str()], "{said:?}");
    let over = "gate: remote outputs not brought back: the archive is 0.0 GiB, more than the box keeps (50 GiB)";
    assert_eq!(said.last().map(|(_, line)| line.as_str()), Some(over), "{said:?}");
    assert!(!case.archive().exists(), "the archive alone over the budget is removed");
}

#[test]
fn a_back_commit_listing_more_than_a_mebibyte_of_paths_still_brings_the_outputs_back() {
    let (case, commit) = outputs_case("outputs-many-paths");
    // 6000 names of 200 and more bytes: diff-tree lists over 1 MiB of paths.
    let script = "mkdir -p bin d && echo new > bin/new.txt && long=$(printf '%0200d' 0) && i=0 && \
                  while [ $i -lt 6000 ]; do : > \"d/${long}_$i\"; i=$((i+1)); done";
    let (status, said) = run_fed(
        &case.outputs_json(&commit, script, &json!(["bin/**"])),
        &mut fed(NO_FILES),
        &free_watches(),
    );
    assert_eq!(status, 0, "{:?}", said.iter().rev().take(5).collect::<Vec<_>>());
    let line = format!("gate-remote-outputs: 1 {}", archive_name());
    assert_eq!(outputs_said(&said), [line.as_str()]);
    assert_eq!(members_of(&case.archive()), ["bin/new.txt"]);
}

/// A sink that keeps every line until one starts with `from`: that write, and every one after it, finds the client
/// gone.
struct GoneFrom {
    from: String,
    lines: Mutex<Vec<(Stream, String)>>,
    gone: AtomicBool,
}

impl GoneFrom {
    fn new(from: &str) -> GoneFrom {
        GoneFrom {
            from: from.to_owned(),
            lines: Mutex::new(Vec::new()),
            gone: AtomicBool::new(false),
        }
    }
}

impl LineSink for GoneFrom {
    fn write_line(&self, stream: Stream, line: &str) -> std::io::Result<()> {
        if gate_wire::stamp::unstamped(line).text.starts_with(self.from.as_str()) {
            self.gone.store(true, Ordering::SeqCst);
        }
        if self.gone.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.lines.lock().unwrap_or_else(PoisonError::into_inner).push((stream, line.to_owned()));
        Ok(())
    }
}

/// Runs the whole run of `json` as [`run_fed`] does, its lines said to a client that is gone from the first line
/// starting with `from`; the status.
fn run_gone_from(json: &Value, from: &str, watches: &Watches) -> u8 {
    let payload = decoded(json);
    let output = Arc::new(Output::new(GoneFrom::new(from)));
    run_reading(&payload, &output, watches, own_path, &mut fed(NO_FILES))
}

/// The keys of a run running `script` in `sh` with the case's identity, asking for the outputs `bin/**` and the
/// failure outputs `.tmp/dumps/**`, which a failed run's set takes.
fn dump_keys(script: &str) -> Value {
    json!({
        "Command": ["/bin/sh", "-c", script],
        "Identity": identity(),
        "Outputs": ["bin/**"],
        "FailureOutputs": [".tmp/dumps/**"],
    })
}

#[test]
fn a_client_gone_before_the_pack_or_the_trim_packs_the_failed_set_and_trims_and_ends_closed() {
    let (case, commit) = outputs_case("outputs-gone");
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let script = "mkdir -p bin .tmp/dumps && echo new > bin/new.txt && echo dmp > .tmp/dumps/new.dmp && echo d > ../lib/d.txt";
    let old = case.old_archive_staged(64 * 1024);
    // Room for the new archive alone: the trim after the cut's pack removes the old one.
    let watches = Watches {
        budget: 48 * 1024,
        ..free_watches()
    };
    let status = run_gone_from(&case.pair_json(&commit, &lib, &dump_keys(script)), "gate: remote back commits:", &watches);
    assert_eq!(status, CLOSED_STATUS, "gone at the back commits line, before the pack");
    assert_eq!(
        members_of(&case.archive()),
        [".tmp/dumps/new.dmp"],
        "a passing command whose client went packs only the failed run's set"
    );
    assert!(
        !old.exists(),
        "the cut run's pack is followed by the trim, which removes the older archive"
    );

    let (case, commit) = outputs_case("outputs-gone-line");
    let script = "mkdir -p bin .tmp/dumps && echo new > bin/new.txt && echo dmp > .tmp/dumps/new.dmp";
    let status = run_gone_from(&case.json(&commit, &dump_keys(script)), "gate-remote-outputs:", &free_watches());
    assert_eq!(status, CLOSED_STATUS, "gone at the outputs line");
    assert_eq!(
        members_of(&case.archive()),
        [".tmp/dumps/new.dmp"],
        "the full pack the PC never heard of is replaced by the failed run's set"
    );
}

impl Case {
    /// An older run's archive of `size` bytes staged in the output folder, made 0700; its path.
    fn old_archive_staged(&self, size: usize) -> PathBuf {
        let folder = format!("{}/outputs", self.root());
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
            .create(&folder)
            .expect("the output folder is made");
        let old = PathBuf::from(format!("{folder}/{KEY}-fedcba9876543210fedcba9876543210.tar.zst"));
        fs::write(&old, vec![7_u8; size]).expect("the older archive is written");
        old
    }
}

#[test]
fn a_run_whose_client_goes_after_its_command_ends_255_whatever_its_back_commit_gave() {
    // A push that fails: its sync-back line finds the client gone.
    let case = Case::new("gone-back-step");
    let commit = case.snapshot(&[("a.txt", "a\n")]);
    let in_the_way = format!("{}/refs/gate-back/{KEY}", case.bare());
    let script = format!("echo x > x.txt; mkdir -p '{in_the_way}'; echo x > '{in_the_way}/in-the-way'");
    let json = case.commanded(&commit, &["/bin/sh", "-c", &script]);
    let status = run_gone_from(&json, "gate: remote sync-back failed:", &free_watches());
    assert_eq!(status, CLOSED_STATUS, "a back step that failed as the client went");

    // No outputs asked: gone at the back commits line of a pair run.
    let (case, commit) = outputs_case("gone-no-outputs");
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let extra = json!({ "Command": ["/bin/sh", "-c", "echo d > ../lib/d.txt"], "Identity": identity() });
    let status = run_gone_from(&case.pair_json(&commit, &lib, &extra), "gate: remote back commits:", &free_watches());
    assert_eq!(status, CLOSED_STATUS, "a run with no outputs whose client went after its back commit");
}

#[test]
fn a_failed_pair_run_whose_client_goes_at_its_back_commits_packs_its_dump_unskipped() {
    // Only `bin/` ignored: the back commit holds the dump, and a skip of its paths would leave it out.
    let (case, commit) = outputs_case("outputs-failed-pair-gone");
    let lib = case.lib_snapshot(&[("b.txt", "b\n")]);
    let script = "mkdir -p .tmp/dumps && echo dmp > .tmp/dumps/new.dmp && echo d > ../lib/d.txt; exit 1";
    let status = run_gone_from(
        &case.pair_json(&commit, &lib, &dump_keys(script)),
        "gate: remote back commits:",
        &free_watches(),
    );
    assert_eq!(status, CLOSED_STATUS, "a failed run whose client went ends closed");
    assert_eq!(
        members_of(&case.archive()),
        [".tmp/dumps/new.dmp"],
        "the dump comes back though the back commit holds it: nothing is left out after a cut"
    );
}

#[test]
fn a_failed_command_whose_client_goes_before_its_pack_packs_the_failed_set() {
    let case = Case::new("outputs-failed-gone");
    // `.tmp` ignored too: the command leaves the tree as it was, so there is no back commit to read.
    let commit = case.snapshot(&[("a.txt", "a\n"), (".gitignore", "bin/\n.tmp/\n")]);
    let script = "mkdir -p .tmp/dumps && echo dmp > .tmp/dumps/new.dmp; exit 1";
    let status = run_gone_from(
        &case.json(&commit, &dump_keys(script)),
        &gate_wire::back_none_line(NONCE),
        &free_watches(),
    );
    assert_eq!(status, CLOSED_STATUS, "a failed command whose client went ends closed");
    assert_eq!(members_of(&case.archive()), [".tmp/dumps/new.dmp"], "its failed run's set is packed");
}

#[test]
fn a_full_pack_that_fails_as_its_client_goes_packs_the_failed_set() {
    let (case, commit) = outputs_case("outputs-full-fails-gone");
    // A file the pack cannot read fails the full set; the failed run's set holds only the dump.
    let script = "mkdir -p bin .tmp/dumps && echo s > bin/secret.txt && chmod 000 bin/secret.txt && echo dmp > .tmp/dumps/new.dmp";
    let status = run_gone_from(
        &case.json(&commit, &dump_keys(script)),
        "gate: remote outputs not brought back:",
        &free_watches(),
    );
    assert_eq!(status, CLOSED_STATUS, "a cut run ends closed, not on the full pack's failure");
    assert_eq!(members_of(&case.archive()), [".tmp/dumps/new.dmp"], "the failed run's set in its place");
}

#[test]
fn a_ceiling_kill_whose_client_goes_before_the_pack_packs_nothing() {
    let (case, commit) = outputs_case("outputs-killed-gone");
    let mut keys = dump_keys("mkdir -p .tmp/dumps && echo dmp > .tmp/dumps/new.dmp && sleep 30");
    keys["Timeout"] = json!(1);
    let status = run_gone_from(&case.json(&commit, &keys), "gate-remote-killed:", &free_watches());
    assert_eq!(status, 124, "the kill's own status");
    assert!(!case.archive().exists(), "a ceiling kill whose client went after its tag packs nothing");
}

#[test]
fn a_command_whose_client_goes_after_it_started_packs_the_failed_set() {
    let (case, commit) = outputs_case("outputs-cut");
    let script = "mkdir -p bin .tmp/dumps && echo new > bin/new.txt && echo dmp > .tmp/dumps/new.dmp && echo cut-here; exit 1";
    let status = run_gone_from(&case.json(&commit, &dump_keys(script)), "cut-here", &free_watches());
    assert_eq!(status, CLOSED_STATUS, "a cut run ends as a closed connection");
    assert_eq!(members_of(&case.archive()), [".tmp/dumps/new.dmp"], "the failed run's set alone");
}

#[test]
fn a_passing_run_whose_cross_build_fails_as_its_client_goes_packs_the_failed_set() {
    let (case, commit) = outputs_case("outputs-cross-fails-gone");
    let script = "mkdir -p bin .tmp/dumps && echo new > bin/new.txt && echo dmp > .tmp/dumps/new.dmp";
    let mut keys = dump_keys(script);
    keys["CrossBuild"] = json!({ "Rid": "win-x64", "Words": ["/bin/sh", "-c", "exit 3"] });
    let status = run_gone_from(&case.json(&commit, &keys), "gate: the cross build for win-x64 failed", &free_watches());
    assert_eq!(status, CLOSED_STATUS, "a cut run ends closed, not on the passing command's 0");
    assert!(case.archive().exists(), "the failed run's set is packed after the cross build's failure");
    assert_eq!(members_of(&case.archive()), [".tmp/dumps/new.dmp"], "the failed run's set alone");
}

#[test]
fn a_runner_failure_whose_client_goes_after_its_check_packs_nothing_and_ends_closed() {
    let (case, commit) = outputs_case("outputs-runner-failed-gone");
    // A folder at the command's own group record's name, which the runner then cannot remove: the box cannot see
    // the command to its end. Tried until it holds, as the runner stamps the record once after the start.
    let record = record_of(&case);
    let script = format!("mkdir -p .tmp/dumps && echo dmp > .tmp/dumps/new.dmp && until mkdir '{record}' 2>/dev/null; do rm -f '{record}'; done");
    let status = run_gone_from(
        &case.json(&commit, &dump_keys(&script)),
        "gate: the gate failed while running the command:",
        &free_watches(),
    );
    assert_eq!(status, CLOSED_STATUS, "a runner failure whose client went ends closed, not on its own 1");
    assert!(!case.archive().exists(), "a runner failure packs nothing: the work lock may be lost");
}

#[test]
fn a_client_gone_before_the_command_starts_packs_nothing() {
    let (case, commit) = outputs_case("outputs-gone-unstarted");
    let script = "mkdir -p .tmp/dumps && echo dmp > .tmp/dumps/new.dmp; exit 1";
    let status = run_gone_from(&case.json(&commit, &dump_keys(script)), "gate-remote-started:", &free_watches());
    assert_eq!(status, CLOSED_STATUS, "a client gone before the start ends closed");
    assert!(!case.archive().exists(), "a command that never started packs nothing");
}

#[test]
fn a_client_gone_after_the_run_s_own_ruling_has_the_full_pack_replaced_and_ends_closed() {
    let (case, commit) = outputs_case("outputs-gone-late");
    let seen = case.base.with_file_name("seen");
    // The temp folder replaced: the line its removal says, after the command's own ruling, finds the client gone.
    let script = format!(
        "printf %s \"$TMPDIR\" > '{}'; rm -rf \"$TMPDIR\"; mkdir \"$TMPDIR\"; \
         mkdir -p bin .tmp/dumps && echo new > bin/new.txt && echo dmp > .tmp/dumps/new.dmp",
        seen.display()
    );
    let status = run_gone_from(&case.json(&commit, &dump_keys(&script)), "gate: remote did not remove", &free_watches());
    let tmpdir = tmpdir_seen(&seen);
    fs::remove_dir_all(tmpdir.trim_end_matches('/')).expect("the case removes the folder left");
    assert_eq!(status, CLOSED_STATUS, "a client gone after the command's own ruling ends closed");
    assert_eq!(
        members_of(&case.archive()),
        [".tmp/dumps/new.dmp"],
        "the full pack, held to the run's end, is replaced by the failed run's set"
    );
}

/// A sink that takes every line, and whose reader has hung up from the first line starting with `from` on: no
/// write fails, so only a probe ([`Output::client_gone_probe`]) sees the client gone.
struct HangsUpFrom {
    from: &'static str,
    hung: AtomicBool,
}

impl LineSink for HangsUpFrom {
    fn write_line(&self, _stream: Stream, line: &str) -> std::io::Result<()> {
        if gate_wire::stamp::unstamped(line).text.starts_with(self.from) {
            self.hung.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    fn hung_up(&self) -> bool {
        self.hung.load(Ordering::SeqCst)
    }
}

#[test]
fn a_client_that_hangs_up_with_no_write_after_its_pack_is_ruled_gone_at_the_run_s_end() {
    let (case, commit) = outputs_case("outputs-hung-up-late");
    let script = "mkdir -p bin .tmp/dumps && echo new > bin/new.txt && echo dmp > .tmp/dumps/new.dmp";
    let payload = decoded(&case.json(&commit, &dump_keys(script)));
    let output = Arc::new(Output::new(HangsUpFrom {
        from: "gate-remote-outputs:",
        hung: AtomicBool::new(false),
    }));
    let status = run_reading(&payload, &output, &free_watches(), own_path, &mut fed(NO_FILES));
    assert_eq!(status, CLOSED_STATUS, "a client hung up after the outputs line ends the run closed");
    assert_eq!(
        members_of(&case.archive()),
        [".tmp/dumps/new.dmp"],
        "the full pack is replaced by the failed run's set"
    );
}

#[test]
fn a_full_pack_whose_client_stays_is_kept_and_unlocked_once_the_run_ends() {
    use std::os::fd::AsRawFd;

    let (case, commit) = outputs_case("outputs-kept-unlocked");
    let script = "mkdir -p bin .tmp/dumps && echo new > bin/new.txt && echo dmp > .tmp/dumps/new.dmp";
    let (status, said) = run_fed(&case.json(&commit, &dump_keys(script)), &mut fed(NO_FILES), &free_watches());
    assert_eq!(status, 0, "{said:?}");
    assert_eq!(members_of(&case.archive()), ["bin/new.txt"], "the full pack stays");
    let archive = fs::File::open(case.archive()).expect("the archive opens");
    // SAFETY: the descriptor is `archive`'s, open for the whole call; `flock` touches no memory.
    let locked = unsafe { libc::flock(archive.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(locked, 0, "the run's end lets the pack's shared lock go");
}

#[test]
fn a_pack_the_trim_removed_over_the_budget_is_not_kept_and_a_cut_packs_the_failed_set() {
    let (case, commit) = outputs_case("outputs-trimmed-cut");
    let payload = decoded(&case.json(&commit, &dump_keys("true")));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let mut input = fed(NO_FILES);
    let sources = Sources {
        login: own_path,
        start: heartbeat::start,
        input: &mut input,
        drain: DrainSeams::default(),
        lock_wait: None,
    };
    let mut ready = prepared(&payload, &output, quiet_periods(), sources).expect("the run is ready");
    tmp_cleared(&mut ready);
    // Written after the listing, as a command would: noise the archive cannot shrink below the budget, and a dump.
    let work = Path::new(ready.request.tree());
    let mut seed: u32 = 1;
    let noise: Vec<u8> = (0..64 * 1024)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            seed.to_le_bytes()[2]
        })
        .collect();
    fs::create_dir_all(work.join("bin")).expect("bin is made");
    fs::write(work.join("bin/big.bin"), noise).expect("the noise is written");
    fs::create_dir_all(work.join(".tmp/dumps")).expect("the dump folder is made");
    fs::write(work.join(".tmp/dumps/new.dmp"), "dmp\n").expect("the dump is written");
    let watches = Watches {
        budget: 16 * 1024,
        ..free_watches()
    };
    let asked = ready.request.outputs.as_ref().expect("outputs are asked");
    let read = ready.outputs.as_ref().expect("the outputs were read");
    let status = brought_back(&ready, (asked, read), None, &output, &watches, Packing::Passed);
    assert_eq!(status, FAILED_STATUS, "{:?}", output.sink().said());
    assert!(!case.archive().exists(), "the trim removed the full pack over the budget");
    assert!(ready.packs.kept.borrow().is_none(), "a pack the trim removed is not kept");

    output.mark_gone();
    let status = cut_ended(&ready, &output, &watches, CommandEnd::Exited(0), status);
    assert_eq!(status, CLOSED_STATUS, "a cut run ends closed");
    assert_eq!(members_of(&case.archive()), [".tmp/dumps/new.dmp"], "the failed run's set is packed");
    let Ready { pump, .. } = ready;
    if let Some(pump) = pump {
        heartbeat::stop(pump);
    }
}

#[cfg(feature = "test-seams")]
#[test]
fn a_pack_whose_trim_fails_with_its_archive_still_there_is_kept_and_a_cut_replaces_it() {
    use std::os::unix::fs::PermissionsExt;

    let (case, commit) = outputs_case("outputs-trim-fails-cut");
    let payload = decoded(&case.json(&commit, &dump_keys("true")));
    let output = Arc::new(Output::new(RecordingSink::default()));
    let mut input = fed(NO_FILES);
    let sources = Sources {
        login: own_path,
        start: heartbeat::start,
        input: &mut input,
        drain: DrainSeams::default(),
        lock_wait: None,
    };
    let mut ready = prepared(&payload, &output, quiet_periods(), sources).expect("the run is ready");
    tmp_cleared(&mut ready);
    let work = Path::new(ready.request.tree());
    fs::create_dir_all(work.join("bin")).expect("bin is made");
    fs::write(work.join("bin/new.txt"), "new\n").expect("the output is written");
    fs::create_dir_all(work.join(".tmp/dumps")).expect("the dump folder is made");
    fs::write(work.join(".tmp/dumps/new.dmp"), "dmp\n").expect("the dump is written");
    let release = case.base.with_file_name("trim-release");
    let watches = Watches {
        park_trim: Some(release.clone()),
        ..free_watches()
    };
    // While the run is parked between its pack and its trim, a group bit on the output folder: the trim cannot
    // adopt it, and the archive stays. Then the run is let go.
    let folder = case.archive().parent().expect("the archive is in the output folder").to_owned();
    let opened = folder.clone();
    let opener = thread::spawn(move || {
        let mut parked = release.as_os_str().to_owned();
        parked.push(".parked");
        // A hang guard only: a run that never parks is hung, and this case fails as such.
        let began = Instant::now();
        while !Path::new(&parked).exists() {
            assert!(began.elapsed() < Duration::from_secs(600), "hung: the run never parked before its trim");
            thread::sleep(Duration::from_millis(20));
        }
        fs::set_permissions(&opened, fs::Permissions::from_mode(0o750)).expect("the folder's mode is set");
        fs::File::create(&release).expect("the run is let go");
    });
    let asked = ready.request.outputs.as_ref().expect("outputs are asked");
    let read = ready.outputs.as_ref().expect("the outputs were read");
    let status = brought_back(&ready, (asked, read), None, &output, &watches, Packing::Passed);
    opener.join().expect("the run parked and was let go");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).expect("the folder is made private again");
    assert_eq!(status, FAILED_STATUS, "the trim failed: {:?}", output.sink().said());
    assert_eq!(members_of(&case.archive()), ["bin/new.txt"], "the full pack is still there");
    assert!(ready.packs.kept.borrow().is_some(), "a pack whose archive is still there is kept");

    output.mark_gone();
    let status = cut_ended(&ready, &output, &watches, CommandEnd::Exited(0), status);
    assert_eq!(status, CLOSED_STATUS, "a cut run ends closed");
    assert_eq!(
        members_of(&case.archive()),
        [".tmp/dumps/new.dmp"],
        "the kept pack is discarded and the failed run's set packed in its place"
    );
    let Ready { pump, .. } = ready;
    if let Some(pump) = pump {
        heartbeat::stop(pump);
    }
}
