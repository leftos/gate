# gate — architecture

gate is a Cargo workspace whose `gate` binary (`gate.exe`) queues heavy commands onto a fixed number of CPU slots, watches them and kills runaway process trees. Its layers, bottom up: the shared state crates (`gate-state`, `proc-table`), the pure rule crates (`gate-watchdog`, `gate-args`, `gate-router`, `gate-wire`, `gate-inputs`), the Win32 layer (`gate-win32`), the binary that composes them and, beside it, the Unix box (`gate-box-unix`).

The rule that shapes it: every file and kernel object another process sees is defined once, in `gate-state`, and the pure crates hold no Windows types, so they build and test on Linux. The design is [design.md](design.md); terms used in a project sense are in the [glossary](GLOSSARY.md).

`gate-win32` exists with the named mutexes and events (GATE-33), and the `gate` binary has the slot loop (GATE-34, GATE-30), `gate stop-tree` (GATE-57) and the box side's `boot` and `preflight` verbs (GATE-59), its `run` and `stop` verbs (GATE-60) its `outputs` verb (GATE-44 part B) and its `inflight` verb (GATE-175) and its `inputs` verb (GATE-22), its `lfs` verb (GATE-469), its `register-desktop` verb, its `prune` verb (GATE-571), its `drain` verb and its `hold` verb. The PC side has `gate prune --builders`, the sweep of its worktree records (`prune_cmd.rs`, `prune_cmd/removal.rs`, `worktree_record.rs`), which `gate push` runs after its builders and a routed run starts detached (`gate_win32::start_detached`).

## Areas

Find the area of the change, then read its doc: it holds the area's tasks, layer detail, footguns and tests.

| Area | Owns | Folders | Doc |
|---|---|---|---|
| State files and the journal | The shared formats other processes read: the state root, the journal, the learned durations, the cutover and the process table | `crates/gate-state/`, `crates/proc-table/` | [`architecture/state.md`](architecture/state.md) |
| Slots, waiting and nesting | Taking, waiting for and releasing a slot, the critical drain, nested gates and commit runs | `crates/gate/src/` | [`architecture/slots.md`](architecture/slots.md) |
| The run here | A run on this PC: its command line and environment, the run's lifecycle, its log, lines and verdict | `crates/gate-args/`, `crates/gate/src/run/` | [`architecture/local-run.md`](architecture/local-run.md) |
| Processes and the watchdog | Creating, watching and ending processes: the Win32 layer, the watchdog rules and the kill | `crates/gate-win32/`, `crates/gate-watchdog/` | [`architecture/processes.md`](architecture/processes.md) |
| The builder desktop | Runs on a builder's desktop: the helper, the hand-off, the hold and the desktop route | `crates/gate-desktop/`, `crates/gate/src/boxside/desktop/` | [`architecture/desktop.md`](architecture/desktop.md) |
| The Windows box | The gate box of a Windows builder: its verbs, work folders, slots, drain and run | `crates/gate/src/boxside/` | [`architecture/windows-box.md`](architecture/windows-box.md) |
| The Unix box | The gate box of a macOS builder, the bin gate-box | `crates/gate-box-unix/` | [`architecture/unix-box.md`](architecture/unix-box.md) |
| The shared wire and inputs rules | The crates both boxes and the PC share: gate-wire and gate-inputs | `crates/gate-wire/`, `crates/gate-inputs/` | [`architecture/wire.md`](architecture/wire.md) |
| Routing decisions | Whether a run routes, to which builder, and what it runs there | `crates/gate-router/`, `crates/gate/src/` | [`architecture/routing.md`](architecture/routing.md) |
| The routed run on the PC | The PC's side of a routed run: the client, its calls, waits, retries and fallbacks | `crates/gate/src/remote/`, `crates/gate/src/run/` | [`architecture/remote-client.md`](architecture/remote-client.md) |
| Sync-back | The snapshot a routed run sends, the history it gives and what comes back into the worktree | `crates/gate/src/remote/` | [`architecture/sync-back.md`](architecture/sync-back.md) |
| Inputs and sibling pairs | What a routed run carries beyond the snapshot: ignored inputs, sibling worktrees and pairs | `crates/gate/src/remote/` | [`architecture/inputs.md`](architecture/inputs.md) |
| Outputs and transfers | What a routed run brings back and how files travel: outputs, Git LFS and the data channel | `crates/gate/src/outputs/`, `crates/gate/src/remote/` | [`architecture/outputs.md`](architecture/outputs.md) |
| Routed builds and --no-build | Dropping --no-build, sending the PC's build, restoring a routed build's target and its stale folders | `crates/gate/src/`, `crates/gate/src/run/` | [`architecture/no-build.md`](architecture/no-build.md) |
| Builder toolchains | The tools a routed run needs on a builder: pinned installs, user tools and the parity rules | `crates/gate/src/remote/` | [`architecture/toolchain.md`](architecture/toolchain.md) |
| Builder setup and PC commands | Preparing and keeping builders: push, check, drain, prune, warm-up, the install and the launcher | `tools/`, `crates/gate/src/`, `crates/ssh-shell/` | [`architecture/builders.md`](architecture/builders.md) |
| Tests | Writing, scheduling and fixing the tests | `crates/gate/tests/` | [`architecture/testing.md`](architecture/testing.md) |

## Task Index

"I need to change X, which files?" One row per kind of change, files in the order to read them.

| Task | Files, in order | Deep doc |
|---|---|---|
| Change an output line callers parse | [design.md, Output lines](design.md#output-lines) → `crates/gate/src/` → the parsers in [the inventory, section 3](research/2026-10-09-powershell-gate-inventory.md#3-files-and-names-other-processes-see) ("Output lines and exit codes other tools parse") | [design.md](design.md#output-lines) |
| Port a behaviour of the PowerShell gate | [the inventory](research/2026-10-09-powershell-gate-inventory.md), its item in section 1 → the design.md section that cites that item → the crate the Areas table gives it | [design.md](design.md) |
| Find every caller of the gate | [the inventory, section 4](research/2026-10-09-powershell-gate-inventory.md#4-consumers-outside-toolsgate) (its search patterns and per-repo table) | none |

## Layers

- **`gate`** (`crates/gate/`, Windows only): the binary.

  Owns the subcommands, the wait loop, the run, the journal writes, the remote pool and client call of a routed run, and `gate box`. The client of a routed run is the Rust client over ssh, chosen in `remote/mod.rs`.

  References every other crate but `gate-box-unix`. Nothing depends on it.

## Integration Footguns

- **Change what counts as a WSL command** → `is_wsl_command` (`crates/gate-watchdog`) is used by `watch.rs` for the local W6 rule and by `boxside/run/flow.rs` (`One::wsl`) for the box heartbeat's VM rule; a change to it changes both.
- **Change the cmd.exe word rules** → the gate and `gate box` share them in `gate-args`; a fix in one place is a fix in both, and its test covers both callers.
- **Compare a path against git's worktree root** → git names the worktree by its real path from any spelling (a `subst` drive, a junction), so the path goes through `run::resolved` first. The four `is_within` callers are `run/program.rs`, `no_build.rs`, `remote/client/said.rs` and `remote/git.rs`.
- **Change the slot marker or a kernel object name** → nested gates (`crates/gate/src/nesting.rs::parse` reads the marker, and `nesting/binding.rs` opens the parent's job by the same name to check the marker binds to it), `gate stop-tree` and ops-tower's mutex probe all read names; the root hash rule in [design.md, State root](design.md#state-root) applies to every name.
- **Build the gate or the desktop helper** → the gate's version text comes from `gate-wire` (`build_version`, the package version from `[workspace.package]` plus `GATE_BUILD_ID`; `gate`, `gate-desktop` and `gate-box-unix` all print it), and the helper's `Hello` carries it, for the box to compare with its own.

  Build the helper with the same `GATE_BUILD_ID` as `gate.exe` (`tools/install.ps1` builds both in one `cargo build --release -p gate -p gate-desktop` with one `GATE_BUILD_ID` and installs the helper beside `gate.exe`, replacing the pair together); a helper built without it is `+dev` and matches only another `+dev` build.

## Test locations

- Unit tests inside each pure crate (`gate-watchdog`, `gate-args`, `gate-router`, and `gate-state`'s pure parts): run on Windows and on Linux. Quoting round-trips and path rewrites are property tests.
- Run everything through the gate with `cargo nextest run --workspace --all-features --cargo-profile test-release`; the pure crates alone on Linux with `cargo nextest run` (or `cargo test`) on those packages. Which tests a change reaches, as nextest filtersets: [test-map.md](test-map.md).

## Deep docs

- [design.md](design.md): the gate's design: CLI, exit codes, output lines, slots, state root, formats, watchdog, launching, routing, install, cutover, crates, the suite harness.
- [research/2026-10-09-powershell-gate-inventory.md](research/2026-10-09-powershell-gate-inventory.md): the PowerShell gate's behaviour, Win32 surface, cross-process names, consumers and defects, item by item.
