# Testing conventions

This file holds the testing rules for gate's suite that hold whatever the language, in this repo's words; the `conventions-sync` skill trades them with the user's other projects. How this suite is built is in [architecture/testing.md](architecture/testing.md), and which tests a file reaches is in [test-map.md](test-map.md).

## What a test checks

### Take an expected value from the requirement, never from what the code returns now
<!-- rule: expected-from-spec -->

The expected value comes from the issue, the spec, a worked example or a hand calculation. A value copied from a run of the code pins whatever bug it has, and makes the later fix look like a regression: of tests agents generated for merged pull requests, 8 to 17% enforced a fault and 2.4 to 4.8% revealed one.

Writing the expected behaviour down first, and the test from that text alone, catches more than reading the code beside it. A test that pins old behaviour on purpose, before a refactor, says so in its name.

Here [design.md](design.md) is the source for the gate's CLI, output lines and formats.

Source: https://arxiv.org/abs/2610.11835, https://arxiv.org/abs/2607.22883; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 1. Seen: 0 here (seeded from research).

### Freeze the failing test while the fix is made
<!-- rule: freeze-failing-test -->

Once the test is red for the reason the issue gives, the fix changes only the code. A test edited in the same breath as the fix can agree with its mistake. When the test itself turns out wrong, that is said, the test is corrected and shown red again, and then the fix goes on.

For a risky change a separate agent writes the test, never a weaker model than the one that writes the fix: weak tests lowered the share of solved tasks from 61.2% to 57.3%, strong ones raised it to 65.3%.

Source: https://arxiv.org/abs/2609.09133; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 2. Seen: 0 here (seeded from research).

### Strengthen the test that covers the behaviour before adding another
<!-- rule: strengthen-before-adding -->

Look for the test that already runs the changed behaviour, and add the missing case or assertion there. A new test stays only when it fails on a break the others miss. Cases of one behaviour are rows of one table; separate behaviours are separate tests, so that the red one names what broke.

Agents reach their scores by writing more tests, not stronger ones: one test of theirs caught 0.3 to 1.6 seeded faults on average, one written by a person 8.4. Every later run pays for each extra test.

Here [test-map.md](test-map.md) names the suite modules that already reach a source area.

Source: https://arxiv.org/abs/2611.21797; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 12. Seen: 0 here (seeded from research).

### Run the real collaborators in the smallest test that can hold them, and prefer a fake to a mock
<!-- rule: fake-before-mock -->

A test stays in one process with the real objects wherever they are fast and repeatable. What must be replaced (a network service, a clock, a device) gets one small working fake that the tests share, not a mock set up call by call in each test, which drifts from the real thing and passes on its own script.

Agents add mocks in 36% of their test commits against 26% for others, so a mock in a new test is the first thing to question. Risk that sits in wiring or configuration needs one larger test that runs the real parts.

Here the shared fakes are the `fake-tool`, `fake-ssh`, `fake-gate` and `fake-desktop-helper` programs under `crates/gate/src/bin/`.

Source: https://arxiv.org/abs/2602.00409, https://abseil.io/resources/swe-book/html/ch13.html; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 11. Seen: 0 here (seeded from research).

### Prove new tests by mutating the changed lines only
<!-- rule: mutate-the-diff -->

Where the stack has a mutation tool, run it on the diff, and treat each surviving mutant as a question: strengthen a test, or answer why the mutant changes nothing that matters. Never run it over a whole repo in a working session, and never make the score a target.

It is the mechanical form of breaking the code to see the test fail. Google mutates only changed lines in review, and 70% of its high-priority bugs had a mutant that would have shown the gap.

Source: https://arxiv.org/abs/2102.11378, https://arxiv.org/abs/2103.07189; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 3. Seen: 0 here (seeded from research).

### Use coverage to find changed code no test runs, never as a target
<!-- rule: coverage-finds-gaps -->

Coverage shows what is not tested at all. It does not show that anything is checked: generated suites have reached 100% coverage with a mutation score of 4%. A threshold gets tests written to run lines.

Source: https://arxiv.org/abs/2506.02954, https://testing.googleblog.com/2020/08/code-coverage-best-practices.html; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 15. Seen: 0 here (seeded from research).

### Snapshot only what programs read, and never accept a snapshot in the run that checks it
<!-- rule: snapshots-for-machines -->

A snapshot fits a file format, generated code, protocol output or a serialized state, kept small enough to read. Text or a screen meant for people is never snapshotted whole.

Updating is its own step, for named tests, after reading the difference: an update flag on a red run turns the bug into the expected value.

Source: https://arxiv.org/abs/2610.29549, https://github.com/VerifyTests/Verify/blob/main/docs/ai-usage.md; `docs/research/2026-12-31-testing-any-language.md` in claude-config, "Where sources disagree". Seen: 0 here (seeded from research).

### Keep everyday property runs small, and keep each shrunk failure as a plain test
<!-- rule: small-properties-keep-case -->

A property runs tens of cases in the working loop and thousands in a separate long run: 76% of the faults that property tests found in one study fell within the first 20 inputs. A failure is shrunk and added as an ordinary test with its value written out, since a stored seed stops reproducing it once the generator changes.

Where no right answer is known (rendering, geometry, search, a simulation), check a relation between two runs instead: a moved scene, a reordered input, a doubled load.

Source: https://doi.org/10.1145/3764068; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 13. Seen: 0 here (seeded from research).

## Speed

### Build expensive setup once as a read-only template, and give each test its own copy
<!-- rule: shared-template-own-copy -->

A migrated database, a loaded map, a git repository or a generated project is built once per run and copied, or opened read-only, by each test. Isolation stays, so the tests still run in parallel. Migrating a database once and copying it took one suite from 2,076 to 962 seconds.

State that tests only read needs no copy: it is built once for the process and hands out values that nothing changes. Two test classes that each played the same 80 game worlds took 25.6 s, and 11.7 once they shared them. State that a test changes is kept as the bytes of its save, and each test loads its own; one test holds the loaded state against the built one, since a save leaves out listeners and caches.

The template reaches as far as the state the tests start from, not only to the first expensive object: a suite that copied its git repository but cut a worktree from it in every test lost about 30% of its processor time once the template held the worktree too.

A template may hold absolute paths, which the copy rewrites and then checks for any it missed. A path inside something the copy cannot rewrite, such as a git commit, is made relative before it is committed.

Measure setup against test time first: a cheap setup is better rebuilt per test.

Here the suite copies a prepared `.git` folder (`crates/gate/tests/suite/git_repo.rs`) in place of `git init`: on a quiet machine a copy takes 13 ms and an init 53 ms, both at the median.

Source: https://bksoftwaredevelopment.com/blog/fast-database-tests-migrate-a-template-once; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 8. Seen: 0 here (seeded from research).

### Run a test no further than the first moment that shows what it proves
<!-- rule: stop-at-first-proof -->

A test of a simulation or a long flow often runs on to a date that was handy when it was written. One test ran 257 simulated days past the first day on which its light was on; looking on that first day took it from 40.6 to 1.7 s, with every assertion kept.

Check that the earlier moment meets the same conditions, such as the weekday and who is at work, and break the code to see the shorter test turn red. A test whose point is the long run keeps its length: a difference that only a later month shows, or a state that lasts a few ticks.

Source: measured on a shared Windows build machine, one run before and after. Seen: 0 here (seeded from another project).

### Profile the tests' own stand-ins, not only the code under test
<!-- rule: profile-test-stand-ins -->

A stand-in written for clarity (a naive nearest point, a fake server, a brute-force oracle) may be called tens of thousands of times by the code it serves, and then it is the suite's cost, not the product. Profile one slow test by function before blaming the product. In one geometry suite a 20-line nearest-point helper took most of the time; computing per mesh what it had computed per call took about 40% off.

Check the faster stand-in against the old one on random inputs before swapping it, since the tests trust it.

Here the stand-ins are the `fake-*` programs under `crates/gate/src/bin/`.

Source: measured in a suite pass. Seen: 0 here (seeded from another project).

### Compare alternating pairs, by process count and processor time, when the machine is shared
<!-- rule: cpu-time-on-shared-machines -->

Wall time on a machine that other runs use compares the load, not the change: one unchanged test file took 72 s and 142 s within ten minutes. Alternate the old and the new version, and compare within each pair: the number of processes started, and the processor time of the run and its children (`resource.getrusage` on macOS and Linux).

The process count did not move at all between equal runs. Processor time did, from 56 to 118 s on a Mac builder, so a single before and a single after prove nothing there either, while the ratio within each of three pairs pointed the same way.

A wall time is quoted only beside the load it was taken under.

Here a gate run's log says its CPU time and its process count.

Source: measured in a suite pass. Seen: 0 here (seeded from another project).

### Choose tests by what the change reaches, and know what that misses
<!-- rule: know-what-selection-misses -->

A selection by build graph, imports or recorded coverage does not see a changed dependency version, a build setting, a data file or fixture a test reads, a folder a test lists, or a program a test starts. A change to one of those runs the whole suite. A test that failed last time always runs again.

A table kept by hand that says which tests a file reaches is checked against the calls in the built test assemblies, in both directions. In one repository a change of the text reader ran none of the tests that print through it, and for 18 of the 25 files of one folder the table sent a whole project whose tests cannot call them.

The calls show no constant, enum value, reflection or file read at run time: two of those 18 files turned out to be read that way and kept their rows.

The map from source to tests is also worth handing to an agent as a file: knowing which tests cover its change cut the existing tests it broke from 6.08% to 1.82%, in one small study.

Here that table is [test-map.md](test-map.md), whose reach is read from the code and not measured by coverage.

Source: https://stripe.dev/blog/selective-test-execution-at-stripe-fast-ci-for-a-50m-line-ruby-monorepo, https://tuist.dev/blog/2026/12/17/test-selection, https://arxiv.org/abs/2603.17973; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rules 4 and 5. Seen: 0 here (seeded from research).

### Cap the workers of every layer together, since each defaults to the whole machine
<!-- rule: cap-workers-across-layers -->

The runner's processes, its threads and a property library's threads each default to about the number of cores, and they multiply. Set them so that their product fits the share of the machine the run has. No runner knows of the other sessions, so the gate queues whole suites and each suite stays inside its slot.

Of the flaky tests in one study of 52 projects, 46.5% failed more or less often depending on the processor time and memory they got. A test that only fails when starved can still show a real race, so it is reproduced before it is put down to load.

Here the suite runs through gate in a `heavy` slot.

Source: https://arxiv.org/abs/2310.12132; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 6; `docs/research/2026-12-31-testing-dotnet.md` in claude-config, rule 2. Seen: 0 here (seeded from research).

### Start the real program, not a launcher in front of it
<!-- rule: real-program-not-launcher -->

On Windows a tool on PATH is often a small launcher that starts the real program and waits for it, so each call costs two processes. Git for Windows puts one in its `cmd` and `bin` folders; the real `git.exe` is in `ucrt64\bin`, `mingw64\bin` or `clangarm64\bin`.

Counting a full run's processes by parent showed it: 51,163 of 167,774 processes were launchers, and with the real program's folder first on PATH the run started 124,788. Wall time did not move beyond the noise of a shared machine, so the gain is load, not seconds.

One test still goes through the launcher, as users do, and a launcher whose real program is not found fails the tests rather than falling back to it in silence: a first version looked in two folders, found nothing and stayed green.

Here `real_git_folder` and `git_program` in `crates/gate/tests/suite/git_repo.rs` find the real git, and `guard_path` in `crates/gate/tests/suite/support.rs` puts its folder on a case's PATH; `a_routed_run_goes_through_the_git_launcher_on_path` in `remote_client/git_launcher.rs` is the case whose gate finds the launcher.

Source: measured in a suite pass. Seen: 1 here.

## Flakiness and hangs

### Group flaky failures by cause, and use a repeat to measure, never to pass
<!-- rule: flakes-by-cause -->

Flaky tests come in clusters: 75% of them shared their cause with others, 13.5 to a cluster on average. Compare the failures before fixing one, since the cause (a shared database, a polluted setting, a service outside) usually clears several. A cheap check for pollution: note counts and a hash of the settings before each test, and fail the test that leaves them changed.

A run that passes on its second try stays recorded as a failure and gets its issue.

Source: https://arxiv.org/abs/2504.16777, https://doi.org/10.1145/3786583.3786891; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 7. Seen: 0 here (seeded from research).

### Set the runner's own hang guard, and check what it does by default
<!-- rule: hang-guard-per-run -->

Runners differ: some never end a hung test, others wait half an hour. Set a limit of minutes, far above the slowest test, that names the test and ends its whole process tree. It only ever means "hung", never "slow". Opt-in tests that run a real tool count as well when the limit is chosen. The stack's rulebook has the setting.

Here `.config/nextest.toml` sets `slow-timeout` to 15 periods of 60 s, and `HANG_GUARD` in `crates/gate/tests/suite/support.rs` bounds the suite's own waits.

Source: https://nexte.st/docs/features/slow-tests/, https://learn.microsoft.com/en-us/dotnet/core/testing/microsoft-testing-platform-crash-hang-dumps; `docs/research/2026-12-31-testing-rust.md` in claude-config, rule 3; `docs/research/2026-12-31-testing-dotnet.md` in claude-config, rule 8. Seen: 0 here (seeded from research).

### Pass in the clock and the seed, and test a stateful core in a seeded simulation
<!-- rule: seams-for-chance -->

Code that uses time, randomness, disk, network or scheduling takes them from outside, so a test waits for nothing and a failure replays from its seed. For a scheduler, a sync engine, a queue or a game simulation, a seeded run of the whole core with injected faults finds orderings no hand-written test lists. It does not cover the compiled program or its real drivers, which keep a few tests of their own.

Here the seams are the hidden `--test-*` flags, built with the `test-seams` feature.

Source: https://tigerbeetle.com/blog/2026-08-20-protocol-aware-dst/; `docs/research/2026-12-31-testing-any-language.md` in claude-config, rule 14. Seen: 0 here (seeded from research).
