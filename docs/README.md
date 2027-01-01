# Docs

- Getting started: [getting-started.md](getting-started.md), for people: the prerequisites, the install, the first gated command, wiring a repo, preparing and routing to builders, and the common refusal lines.
- Calling gate from an agent: [agents.md](agents.md), for agents and scripts: the call, the slot, `--local` and `--reason`, worktrees, sequences, reading the verdict and the hints, and a block to paste into a repo's CLAUDE.md or AGENTS.md.
- Design: [design.md](design.md), the source for the gate's CLI, output lines, formats, slots, crate layout and test harness, with the owner's rulings folded in.
- Architecture: [ARCHITECTURE.md](ARCHITECTURE.md), the index: the areas, and the Task Index rows, integration footguns and test locations that cross them.

  Each area has its own doc: [state](architecture/state.md), [slots](architecture/slots.md), [local-run](architecture/local-run.md), [processes](architecture/processes.md), [desktop](architecture/desktop.md), [windows-box](architecture/windows-box.md), [unix-box](architecture/unix-box.md), [wire](architecture/wire.md), [routing](architecture/routing.md).

  And [remote-client](architecture/remote-client.md), [sync-back](architecture/sync-back.md), [inputs](architecture/inputs.md), [outputs](architecture/outputs.md), [no-build](architecture/no-build.md), [toolchain](architecture/toolchain.md), [builders](architecture/builders.md), [testing](architecture/testing.md).
- Test map: [test-map.md](test-map.md), which tests each source area reaches, as cargo-nextest filtersets.
- Testing conventions: [TESTING_CONVENTIONS.md](TESTING_CONVENTIONS.md), the testing rules that hold in any language, shared with the user's other projects.
- Rust conventions: [RUST_CONVENTIONS.md](RUST_CONVENTIONS.md), the Rust test rules, shared the same way.
- Glossary: [GLOSSARY.md](GLOSSARY.md), every term the docs use in a project sense.
- Routing a repo: [routing-a-repo.md](routing-a-repo.md), how a caller repo's heavy gates come to route: builder setup, `remote.json`, the routing trial, and what stays local.
- Designs for queued features: [design/gate-durations.md](design/gate-durations.md) (learned durations, GATE-7), [design/gate-remote-slot.md](design/gate-remote-slot.md) (remote follow-ups, GATE-10), [design/gate-box-critical.md](design/gate-box-critical.md) (a critical run's hold of a builder, GATE-21).
- Hardening left for the desktop run: [plans/desktop-session.md](plans/desktop-session.md), the invariants and decisions its open issues cite. The desktop run itself is in [design.md](design.md).
- A second builder on macOS (GATE-591): [research/2026-10-20-macos-builder-routing-map.md](research/2026-10-20-macos-builder-routing-map.md) (what in gate and the caller repos is portable, what routing two builders needs), [research/2026-10-20-macos-builder-toolchains.md](research/2026-10-20-macos-builder-toolchains.md) (the machine, toolchains and headless ssh setup).
- What still runs on this PC: the `local-run-census` skill (`.claude/skills/local-run-census/SKILL.md`) counts the journal's local heavy runs per repo and command family and sorts each as ready to route, blocked on work or truly local; its first run is [research/2026-10-27-local-run-census.md](research/2026-10-27-local-run-census.md), the latest [research/2026-12-29-local-run-census.md](research/2026-12-29-local-run-census.md).
- Plan: Linear team GATE; `docs/plans/MAIN.md` is its generated snapshot.
- How much the builders can take: [research/2026-11-10-builder-headroom.md](research/2026-11-10-builder-headroom.md) measures the Windows builder's CPU against its active routed runs (throughput flat from about seven, so ten slots is past the knee), shows queued desktop runs holding remote slots in the worst `full` burst, and finds the Mac mostly idle.
- The PowerShell gate this replaces: claude-config's `tools/gate/README.md` (in that repo's history), and its behaviour, Win32 surface, cross-process names and consumers as the port needs them: [research/2026-10-09-powershell-gate-inventory.md](research/2026-10-09-powershell-gate-inventory.md).
