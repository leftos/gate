# Rust conventions

This file holds the Rust rules for gate, in this repo's words; the `conventions-sync` skill trades them with the user's other projects.

## Tests

### Turn debug assertions and overflow checks on in the `test-release` profile
<!-- rule: test-profile-keeps-checks -->

A profile that inherits `release` has `debug-assertions = false` and `overflow-checks = false`, so every `debug_assert!` is compiled out of the tests and integer overflow wraps without a word. Set both to `true` in `[profile.test-release]`. Tests that measure speed use the real release profile.

No source gives the cost at run time, so a repo switches both on at its next suite pass and times the suite before and after.

This repo's `Cargo.toml` has both on.

Source: https://doc.rust-lang.org/cargo/reference/profiles.html; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 1. Seen: 0 here (seeded from research).

### Give nextest a `terminate-after`, since by default it never ends a slow test
<!-- rule: nextest-hang-guard -->

Set `slow-timeout = { period = "60s", terminate-after = 5 }` in `.config/nextest.toml`, with overrides for the few tests known to be long. On Windows a terminated test is killed outright, so its destructors do not run: temporary files are swept outside the test.

Here `.config/nextest.toml` sets `terminate-after = 15` on the same period, with no overrides.

Source: https://nexte.st/docs/features/slow-tests/; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 3. Seen: 0 here (seeded from research).

### Put every process a test starts in a job object that is killed on drop
<!-- rule: spawned-process-in-job -->

Dropping a `Child` leaves the process running, and tokio's `kill_on_drop` ends only the direct child. On Windows use process-wrap's `JobObject` with `KillOnDrop`; on macOS a process group. nextest kills the tree only of a test it terminates, so a test that passes can leave its children behind, holding files and ports.

Here the suite's `Running` (`crates/gate/tests/suite/support.rs`) ends a program still running at its drop with `gate stop-tree`, and `gate_win32::Job::anonymous_kill_on_close` makes a job that is killed on drop.

Source: https://doc.rust-lang.org/std/process/struct.Child.html, https://github.com/watchexec/process-wrap; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 4. Seen: 0 here (seeded from research).

### Serialize tests on a shared resource with a nextest test group, never an in-process lock
<!-- rule: test-group-not-mutex -->

nextest runs each test in its own process, so a static mutex guards nothing. Better, remove the sharing: bind port 0, use a folder per test. A group holds within one run only; a resource that several sessions share needs a named system mutex or a unique name.

Here each `Case` has its own folder and state root, and `.config/nextest.toml` defines no test group.

Source: https://nexte.st/docs/configuration/test-groups/; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 5. Seen: 0 here (seeded from research).

### Use tokio's paused clock only on 1.53.3, 1.51.6 or later, and keep real I/O out of those tests
<!-- rule: paused-clock-needs-tokio-fix -->

From 1.50.0 until those fixes, the paused clock could jump ahead when I/O woke a task, so timers fired early. Even when fixed, the clock moves on whenever the runtime has nothing to do, so a timeout around a child process or socket can fire at once. Prefer `sleep` under `start_paused = true` to `advance`.

Source: https://github.com/tokio-rs/tokio/blob/master/tokio/CHANGELOG.md, https://docs.rs/tokio/latest/tokio/time/fn.pause.html; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 9. Seen: 0 here (seeded from research).

### Keep retries at 0, and prove a flake fixed with `--stress-count`
<!-- rule: flaky-result-fails -->

nextest counts a test that passes on a retry as passed. Where a retry is wanted to learn more, set `flaky-result = "fail"` (0.9.131). `--stress-count N` repeats a test in sequence; use 0.9.148 or later, since before it only the last repeat set the exit code.

Here `.config/nextest.toml` sets no retries.

Source: https://nexte.st/docs/features/retries/; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 10. Seen: 0 here (seeded from research).

### Run cargo-mutants on the diff with nextest
<!-- rule: mutants-in-diff -->

Write the diff with `git diff main --output=.tmp/change.diff`, then run `cargo mutants --in-diff .tmp/change.diff --test-tool=nextest`, with jobs at 2 or 3 and a nextest profile that stops at the first failure. Never use `--in-place` in a checkout others use. Code for another platform is reported as missed.

Source: https://mutants.rs/in-diff.html, https://mutants.rs/parallelism.html; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 12. Seen: 0 here (seeded from research).

### Find the program under test at run time
<!-- rule: find-test-binary-at-run-time -->

Read `CARGO_BIN_EXE_<name>` with `std::env::var`, which `cargo test` sets from Rust 1.94 and nextest from 0.9.130, and never look for a binary under `target/**/deps`. The test then also runs from a nextest archive on another machine.

Here the programs under test are named by consts such as `GATE` and `FAKE_TOOL` in `crates/gate/tests/suite/support.rs`.

Source: https://nexte.st/docs/ci-features/archiving/; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 11. Seen: 0 here (seeded from research).

### Build your own crates unoptimised for tests whose time goes into child processes
<!-- rule: own-crates-unoptimised-for-tests -->

In `[profile.test-release]` set `opt-level = 0` and keep dependencies fast with `[profile.test-release.package."*"] opt-level = 3`. Where tests spend their time in the programs they start, the workspace's own code is not what they wait for, and the rebuild after an edit is what every proving run pays.

Measured on one Windows build machine, two rounds each, after touching one file: 91 and 97 s at opt-level 3, 67 and 51 at 1, 34 and 38 at 0, while a sample of the tests took 133 s at 3, 106 at 1 and 119 at 0, which is no difference beyond the noise. A suite that computes in its own process measures first, since there the optimised build pays for itself.

Here `Cargo.toml` sets both.

Source: https://doc.rust-lang.org/cargo/reference/profiles.html; measured in a suite pass. Seen: 1 here.
