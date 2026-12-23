# Local-run census, 2026-12-22

A run of the `local-run-census` skill (`.claude/skills/local-run-census/`) over the default seven days. It covers every heavy command family the gate journal shows running on this PC, sorted into the three states of [routing-a-repo.md](../routing-a-repo.md#which-repos-and-which-commands): ready to route, blocked on work, or truly local.

## Window

The heavy families hold 25,014 local seconds (about 7 hours) in 79 families with local runs. The report's closing lines:

- Window: 2026-12-16T05:46:09+00:00 to 2026-12-23T05:46:09+00:00 (UTC).
- Files read: 113 archives, events.1.jsonl, events.jsonl; unreadable: none.
- Skipped lines: 0; duplicate lines left out: 2842.
- Runs with neither a queue nor a release line in the window: 4; heavy runs lent or covered, with no release of their own, left out: 0.
- The archive keeps only release lines: a release carries notRouted, reason, fellBack and parentPid, and one journalled before the gate wrote them keeps none; the live queue lines cover only the runs queued from 2026-12-21T17:36:09+00:00.
- nested gates linked by parentPid: 0; by containment: 0.
- commit runs whose hooks ran on a builder: 90 (5550.6 s on the builder).
- commits with covered hook gates, share not split: 0.

## Heavy families

| Repo | Family | Local | Routed | Unfinished | Covered | Local s total | Local median s | Routed median s | Local verdicts | notRouted | Fallbacks | State |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| towercab-3d | `uv run python .tmp/cut_only.py` | 1 | 0 | 0 | 0 | 4189.5 | 4189.5 | - | passed 1 | - | - | - |
| yaat-server | `dotnet run` | 12 | 6 | 0 | 0 | 2390.8 | 42.5 | 27.0 | passed 11, failed 1 | --local 5 | - | - |
| private repo B | `dotnet test` | 509 | 0 | 0 | 0 | 2196.1 | 2.5 | - | passed 451, failed 44, timed-out 12, stalled 2 | --local 2 | - | - |
| towercab-3d | `uv run python scripts/shipping/data-generation/build-building-types.py` | 2 | 0 | 0 | 0 | 1990.5 | 995.3 | - | failed 1, passed 1 | - | - | - |
| yaat | `uv run tools/odp/refresh_odps.py` | 14 | 0 | 0 | 0 | 1468.1 | 103.9 | - | passed 14 | --local 9 | - | - |
| private repo A | `dotnet test` | 130 | 100 | 0 | 0 | 1447.1 | 7.3 | 22.8 | failed 83, passed 47 | outside path 5 | parity 1 | - |
| private repo B | native tool scripts | 4 | 0 | 0 | 0 | 1110.8 | 8.3 | - | passed 3, failed 1 | --local 4 | - | - |
| private repo B | native tool scripts | 3 | 0 | 0 | 0 | 742.1 | 8.3 | - | passed 3 | --local 3 | - | - |
| world-of-intrigue | `git commit` | 10 | 0 | 0 | 0 | 730.1 | 68.5 | - | failed 7, passed 3 | - | - | - |
| rustling-tulip | `cargo nextest` | 2 | 295 | 0 | 0 | 662.0 | 331.0 | 174.0 | failed 2 | --local 1 | - | - |
| yaat | `dotnet run` | 2 | 107 | 0 | 0 | 646.8 | 323.4 | 51.6 | failed 1, passed 1 | --local 1 | - | - |
| godot-xaml | `pwsh godot/export.ps1` | 8 | 2 | 0 | 0 | 621.9 | 73.0 | 45.3 | passed 6, failed 2 | --local 8 | - | - |
| private repo A | `dotnet run` | 19 | 15 | 0 | 0 | 598.2 | 26.4 | 12.5 | passed 19 | - | - | - |
| yaat | `dotnet publish` | 2 | 0 | 0 | 0 | 485.0 | 242.5 | - | passed 2 | --local 2 | - | - |
| yaat | `dotnet test` | 10 | 1696 | 0 | 0 | 460.4 | 40.1 | 40.1 | failed 7, passed 2, unknown 1 | --local 9 | version 1 | - |
| towercab-3d | `pwsh ./build-signed.ps1` | 2 | 0 | 0 | 0 | 422.1 | 211.0 | - | passed 2 | --local 2 | - | - |
| (no repo) | `dotnet test` | 12 | 0 | 0 | 0 | 325.2 | 34.8 | - | passed 7, failed 5 | - | - | - |
| world-of-intrigue | `godot_console` | 9 | 0 | 0 | 0 | 315.2 | 35.9 | - | passed 9 | - | - | - |
| rustling-tulip | `git push` | 4 | 0 | 0 | 0 | 281.0 | 57.5 | - | passed 4 | - | - | - |
| yaat | `git commit` | 3 | 71 | 0 | 0 | 244.2 | 0.7 | 66.9 | passed 3 | - | - | - |
| private repo A | `dotnet build` | 30 | 20 | 0 | 0 | 231.6 | 4.3 | 7.6 | passed 28, failed 2 | outside path 2, --local 1 | - | - |
| towercab-3d | `node scripts/shipping/build/vnas.js` | 3 | 1 | 0 | 0 | 211.3 | 63.8 | 69.8 | passed 2, failed 1 | --local 3 | - | - |
| private repo A | `its test binary cost2` | 1 | 0 | 0 | 0 | 193.2 | 193.2 | - | passed 1 | - | - | - |
| godot-xaml | `pwsh .tmp/rig47/run.ps1` | 6 | 0 | 0 | 0 | 187.1 | 34.9 | - | passed 5, failed 1 | --local 6 | - | - |
| yaat | `wsl Ubuntu` | 4 | 0 | 0 | 0 | 179.6 | 29.8 | - | failed 3, passed 1 | - | - | - |
| godot-xaml | `pwsh .tmp/rig48/run.ps1` | 5 | 0 | 0 | 0 | 175.6 | 39.5 | - | passed 5 | --local 5 | - | - |
| yaat-server | `dotnet build` | 5 | 70 | 0 | 0 | 171.8 | 37.2 | 54.6 | passed 5 | --local 5 | - | - |
| towercab-3d | `pnpm run` | 2 | 56 | 0 | 0 | 170.8 | 85.4 | 8.9 | passed 2 | --local 2 | - | - |
| private repo B | `dotnet build` | 54 | 0 | 0 | 0 | 169.3 | 2.9 | - | passed 46, failed 8 | --local 33 | - | - |
| .claude | `uv run pytest` | 15 | 0 | 0 | 0 | 153.5 | 9.3 | - | passed 10, failed 5 | - | parity 15 | - |
| private repo B | `git commit` | 10 | 0 | 0 | 0 | 128.7 | 11.9 | - | passed 10 | - | - | - |
| godot-xaml | `pwsh godot/test-checks.ps1` | 2 | 3 | 0 | 0 | 124.6 | 62.3 | 96.1 | failed 1, passed 1 | - | - | - |
| yaat | `uv run tools/odp/build_textual_odps.py` | 13 | 0 | 0 | 0 | 120.4 | 1.0 | - | passed 11, failed 2 | - | - | - |
| private repo A | `dotnet format` | 11 | 1 | 0 | 0 | 118.9 | 9.0 | 9.1 | passed 11 | - | - | - |
| gate | `cargo build` | 1 | 0 | 0 | 0 | 111.5 | 111.5 | - | passed 1 | --local 1 | - | - |
| yaat-server | `dotnet test` | 3 | 146 | 0 | 0 | 108.2 | 21.9 | 19.1 | failed 2, passed 1 | --local 3 | - | - |
| private repo A | `its test binary oracle` | 1 | 0 | 0 | 0 | 102.2 | 102.2 | - | passed 1 | - | - | - |
| godot-mcp | `dotnet build` | 4 | 108 | 0 | 0 | 96.6 | 27.4 | 12.4 | passed 4 | --local 4 | - | - |
| private repo B | `dotnet run` | 10 | 0 | 0 | 0 | 78.7 | 4.0 | - | passed 10 | --local 10 | - | - |
| yaat | `uv run pytest` | 32 | 0 | 0 | 0 | 64.5 | 1.0 | - | failed 17, passed 15 | - | - | - |
| (no repo) | `dotnet run` | 2 | 0 | 0 | 0 | 53.5 | 26.8 | - | passed 2 | - | - | - |
| godot-xaml | `dotnet test` | 5 | 126 | 0 | 0 | 52.2 | 7.4 | 24.2 | failed 3, passed 2 | --local 5 | - | - |
| world-of-intrigue | `dotnet test` | 2 | 36 | 0 | 0 | 49.3 | 24.6 | 34.8 | failed 1, passed 1 | --local 2 | - | - |
| private repo B | native tool scripts | 3 | 0 | 0 | 0 | 46.0 | 15.3 | - | passed 3 | --local 3 | - | - |
| godot-xaml | `pwsh tools/publish-server.ps1` | 1 | 0 | 0 | 0 | 45.6 | 45.6 | - | passed 1 | - | - | - |
| private repo A | `its test binary cost` | 1 | 0 | 0 | 0 | 45.1 | 45.1 | - | passed 1 | - | - | - |
| godot-xaml | `dotnet build` | 6 | 112 | 0 | 0 | 44.2 | 4.0 | 10.4 | passed 5, failed 1 | --local 6 | - | - |
| private repo B | native tool scripts | 2 | 0 | 0 | 0 | 40.6 | 20.3 | - | passed 2 | --local 2 | - | - |
| (no repo) | `dotnet build` | 12 | 0 | 0 | 0 | 40.5 | 3.0 | - | passed 12 | - | - | - |
| godot-xaml | `pwsh .tmp/boot-probe.ps1` | 1 | 0 | 0 | 0 | 35.8 | 35.8 | - | passed 1 | --local 1 | - | - |
| godot-xaml | `pwsh .tmp/probe285/core.ps1` | 2 | 0 | 0 | 0 | 33.6 | 16.8 | - | passed 2 | --local 2 | - | - |
| (no repo) | `dotnet` | 12 | 0 | 0 | 0 | 32.5 | 2.6 | - | passed 6, failed 6 | - | - | - |
| yaat | `dotnet build` | 2 | 584 | 0 | 0 | 27.5 | 13.8 | 59.2 | failed 1, passed 1 | --local 2 | - | - |
| private repo B | `git push` | 2 | 0 | 0 | 0 | 26.6 | 13.3 | - | passed 2 | - | - | - |
| towercab-3d | `pnpm exec` | 1 | 0 | 0 | 0 | 26.5 | 26.5 | - | passed 1 | - | - | - |
| godot-xaml | `pwsh godot/checks.ps1` | 1 | 0 | 0 | 0 | 26.1 | 26.1 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python -m unittest` | 15 | 0 | 0 | 0 | 20.9 | 0.7 | - | failed 11, passed 4 | - | - | - |
| godot-mcp | `dotnet csharpier` | 11 | 26 | 0 | 0 | 18.4 | 1.6 | 5.9 | passed 11 | - | - | - |
| private repo B | `bash .tmp/push-main.sh` | 2 | 0 | 0 | 0 | 16.6 | 8.3 | - | failed 1, passed 1 | --local 2 | - | - |
| claude-config | `uv run pytest` | 1 | 0 | 0 | 0 | 13.8 | 13.8 | - | passed 1 | - | parity 1 | - |
| godot-xaml | `uv run python .../freeze.py` | 2 | 0 | 0 | 0 | 12.8 | 6.4 | - | passed 2 | --local 2 | - | - |
| godot-xaml | `pwsh tools/pack-release.ps1` | 1 | 0 | 0 | 0 | 11.9 | 11.9 | - | passed 1 | - | - | - |
| gate | `dotnet build` | 1 | 1 | 0 | 0 | 10.9 | 10.9 | 6.3 | passed 1 | - | tools 1 | - |
| private repo A | `its test binary fuzz` | 1 | 0 | 0 | 0 | 10.6 | 10.6 | - | passed 1 | - | - | - |
| private repo B | native tool scripts | 4 | 0 | 0 | 0 | 10.6 | 2.7 | - | failed 2, passed 2 | --local 4 | - | - |
| yaat-server | `dotnet csharpier` | 11 | 0 | 0 | 0 | 7.6 | 0.7 | - | passed 11 | - | - | - |
| godot-xaml | `godot_v4.8-stable_mono_win64_console` | 1 | 0 | 0 | 0 | 6.8 | 6.8 | - | passed 1 | --local 1 | - | - |
| yaat | `pwsh -Command` | 3 | 0 | 0 | 0 | 6.1 | 0.8 | - | failed 3 | --local 3 | - | - |
| yaat-server | `git commit` | 0 | 19 | 0 | 0 | 5.5 | 0.3 | 42.1 | - | - | - | - |
| private repo A | `its test binary turned` | 1 | 0 | 0 | 0 | 4.6 | 4.6 | - | passed 1 | - | - | - |
| gate | `git commit` | 6 | 0 | 0 | 0 | 3.4 | 0.6 | - | passed 6 | - | - | - |
| towercab-3d | `git commit` | 1 | 0 | 0 | 0 | 1.6 | 1.6 | - | passed 1 | - | - | - |
| private repo A | `its test binary old` | 1 | 0 | 0 | 0 | 1.5 | 1.5 | - | passed 1 | - | - | - |
| yaat | `dotnet restore` | 1 | 0 | 0 | 0 | 1.5 | 1.5 | - | passed 1 | --local 1 | - | - |
| private repo A | `its test binary sound` | 1 | 0 | 0 | 0 | 1.2 | 1.2 | - | passed 1 | - | - | - |
| towercab-3d | `pnpm biome` | 1 | 0 | 0 | 0 | 1.0 | 1.0 | - | passed 1 | - | - | - |
| world-of-intrigue | `dotnet msbuild` | 1 | 0 | 0 | 0 | 0.6 | 0.6 | - | passed 1 | - | - | - |
| private repo A | `its test binary safe` | 1 | 0 | 0 | 0 | 0.4 | 0.4 | - | passed 1 | - | - | - |
| private repo A | `its test binary extra` | 1 | 0 | 0 | 0 | 0.3 | 0.3 | - | passed 1 | - | - | - |
| towercab-3d | `uvx ruff` | 1 | 0 | 0 | 0 | 0.1 | 0.1 | - | passed 1 | - | - | - |
| (gone) | `cargo nextest` | 0 | 1 | 0 | 0 | 0 | - | 227.3 | - | - | - | - |
| (gone) | `dotnet build` | 0 | 2 | 0 | 0 | 0 | - | 34.3 | - | - | - | - |
| (gone) | `dotnet test` | 0 | 40 | 0 | 0 | 0 | - | 30.7 | - | - | - | - |
| private repo A | `dotnet csharpier` | 0 | 1 | 0 | 0 | 0 | - | 5.7 | - | - | - | - |
| gate | `cargo clippy` | 0 | 10 | 0 | 0 | 0 | - | 13.7 | - | - | - | - |
| gate | `cargo nextest` | 0 | 18 | 0 | 0 | 0 | - | 40.8 | - | - | - | - |
| gate | `dotnet csharpier` | 0 | 1 | 0 | 0 | 0 | - | 3.6 | - | - | - | - |
| gate | `dotnet format` | 0 | 1 | 0 | 0 | 0 | - | 9.5 | - | - | - | - |
| gate | `dotnet run` | 0 | 2 | 0 | 0 | 0 | - | 32.4 | - | - | - | - |
| gate | `dotnet test` | 0 | 3 | 0 | 0 | 0 | - | 41.4 | - | - | - | - |
| gate | `pwsh godot/editor-checks.ps1` | 0 | 2 | 0 | 0 | 0 | - | 78.1 | - | - | - | - |
| godot-mcp | `dotnet format` | 0 | 8 | 0 | 0 | 0 | - | 26.8 | - | - | - | - |
| godot-mcp | `dotnet test` | 0 | 38 | 0 | 0 | 0 | - | 16.8 | - | - | - | - |
| godot-mcp | `pwsh run.ps1` | 0 | 72 | 2 | 0 | 0 | - | 55.8 | - | - | - | - |
| godot-mcp | `uv run pytest` | 0 | 6 | 0 | 0 | 0 | - | 50.6 | - | - | - | - |
| godot-xaml | `pwsh godot/editor-checks.ps1` | 0 | 1 | 0 | 0 | 0 | - | 65.5 | - | - | - | - |
| godot-xaml | `pwsh godot/test-compare-project.ps1` | 0 | 1 | 0 | 0 | 0 | - | 62.4 | - | - | - | - |
| rustling-tulip | `cargo build` | 0 | 12 | 0 | 0 | 0 | - | 159.5 | - | - | - | - |
| rustling-tulip | `cargo check` | 0 | 21 | 0 | 0 | 0 | - | 5.2 | - | - | - | - |
| rustling-tulip | `cargo clippy` | 0 | 143 | 0 | 0 | 0 | - | 49.6 | - | - | - | - |
| rustling-tulip | `cargo run` | 0 | 30 | 0 | 0 | 0 | - | 15.3 | - | - | - | - |
| rustling-tulip | `cargo test` | 0 | 1 | 0 | 0 | 0 | - | 155.1 | - | - | - | - |
| rustling-tulip | `pwsh .../rt.ps1` | 0 | 26 | 0 | 0 | 0 | - | 355.7 | - | - | - | - |
| rustling-tulip | `pwsh tools/installer/pack-macos.ps1` | 0 | 4 | 0 | 0 | 0 | - | 322.6 | - | - | - | - |
| rustling-tulip | `pwsh tools/ios/sim-run.ps1` | 0 | 12 | 0 | 0 | 0 | - | 73.1 | - | - | - | - |
| rustling-tulip | `pwsh tools/ios/testflight.ps1` | 0 | 4 | 0 | 0 | 0 | - | 317.9 | - | - | - | - |
| towercab-3d | `cargo clippy` | 0 | 7 | 0 | 0 | 0 | - | 22.4 | - | - | - | - |
| towercab-3d | `cargo test` | 0 | 10 | 0 | 0 | 0 | - | 45.6 | - | - | - | - |
| towercab-3d | `pnpm vitest` | 0 | 105 | 0 | 0 | 0 | - | 8.8 | - | - | - | - |
| world-of-intrigue | `dotnet build` | 0 | 175 | 0 | 0 | 0 | - | 12.4 | - | - | - | - |
| world-of-intrigue | `dotnet csharpier` | 0 | 31 | 0 | 0 | 0 | - | 7.2 | - | - | - | - |
| world-of-intrigue | `dotnet format` | 0 | 50 | 0 | 0 | 0 | - | 32.6 | - | - | - | - |
| world-of-intrigue | `dotnet run` | 0 | 5 | 0 | 0 | 0 | - | 16.7 | - | - | - | - |
| world-of-intrigue | `pwsh tools/render/render.ps1` | 0 | 2 | 0 | 0 | 0 | - | 35.1 | - | - | - | - |
| yaat | `dotnet csharpier` | 0 | 5 | 0 | 0 | 0 | - | 8.0 | - | - | - | - |
| yaat | `dotnet format` | 0 | 173 | 0 | 0 | 0 | - | 51.2 | - | - | - | - |
| yaat | `pwsh tools/release-local/pack-macos.ps1` | 0 | 3 | 0 | 0 | 0 | - | 747.9 | - | - | - | - |
| yaat | `pwsh tools/release-local/pack-win-linux.ps1` | 0 | 3 | 0 | 0 | 0 | - | 180.4 | - | - | - | - |
| yaat | `pwsh tools/server-image/build.ps1` | 0 | 3 | 0 | 0 | 0 | - | 410.9 | - | - | - | - |
| yaat | `pwsh tools/test-all.ps1` | 0 | 331 | 0 | 0 | 0 | - | 379.7 | - | - | - | - |
| yaat-server | `dotnet format` | 0 | 56 | 0 | 0 | 0 | - | 37.7 | - | - | - | - |

## `--local` runs

| Repo | Family | Reason | Runs |
|---|---|---|---|
| private repo B | several | left out: a private repo | 72 |
| private repo A | several | left out: a private repo | 81 |
| towercab-3d | `pnpm vitest` | review scratch under gitignored .tmp/review is not on the builder; its routed run failed in round 1 (t1-base.log) | 33 |
| towercab-3d | `bash .../run.sh` | reads the local recording | 25 |
| towercab-3d | `pnpm vitest` | review mutants under gitignored .tmp/review are not on the builder; the routed run failed in round 1 | 25 |
| towercab-3d | `pnpm vitest` | review scratch under gitignored .tmp/review is not on the builder; the routed run failed on it (t1-base.log) | 18 |
| towercab-3d | `pnpm vitest` | review mutants under gitignored .tmp/review are not on the builder; the routed run failed on it | 15 |
| godot-xaml | `godot_v4.8-stable_mono_win64_console` | Godot 4.8 stable is on this PC only | 14 |
| godot-xaml | `pwsh godot/checks.ps1` | Godot 4.8 is on this PC only | 9 |
| towercab-3d | `bash .../mut.sh` | reads the local recording | 7 |
| godot-xaml | `dotnet build` | Godot 4.8 stable is on this PC only | 6 |
| godot-xaml | `pwsh .tmp/rig47/run.ps1` | scratch project under .tmp is on this PC only | 6 |
| godot-xaml | `dotnet test` | Godot 4.8 stable is on this PC only | 5 |
| godot-xaml | `godot_console` | Godot 4.8 stable is on this PC only | 5 |
| godot-xaml | `pwsh .tmp/rig48/run.ps1` | Godot 4.8 stable is on this PC only | 5 |
| towercab-3d | `bash .tmp/review/run.sh` | reads the local recording | 5 |
| yaat | `uv run tools/odp/refresh_odps.py` | reads the main checkout ODP cache under .tmp, which a routed run cannot see | 5 |
| godot-mcp | `dotnet build` | parent: GMCP-678 measures Godot 4.8, and the builder runs only the pinned 4.7.2; hidden desktop, one light filtered class | 4 |
| godot-mcp | `pwsh run.ps1` | GMCP-678 measures Godot 4.8, and the builder runs only the pinned 4.7.2; hidden desktop, one light filtered class | 4 |
| godot-xaml | `pwsh godot/checks.ps1` | Godot 4.8 stable is on this PC only | 4 |
| towercab-3d | `pnpm vitest` | review scratch under gitignored .tmp/review is not on the builder; the routed run failed on it | 4 |
| yaat | `dotnet test` | throwaway glyph probe writes PNGs to the scratchpad | 4 |
| yaat-server | `dotnet run` | baseline input is gitignored scenario JSON | 4 |
| godot-xaml | `pwsh .tmp/probe285/probe.ps1` | scratch project under gitignored .tmp | 3 |
| godot-xaml | `pwsh godot/export.ps1` | Godot 4.8 stable is on this PC only | 3 |
| godot-xaml | `pwsh godot/export.ps1` | the leftover file is only in this checkout | 3 |
| towercab-3d | `bash .../mutall.sh` | reads the local recording | 3 |
| yaat | `pwsh -Command` | census regeneration writes a tracked file | 3 |
| godot-xaml | `pwsh .tmp/probe285/core.ps1` | scratch project under gitignored .tmp | 2 |
| godot-xaml | `pwsh tools/class-docs/generate.ps1` | Godot 4.8 is on this PC only | 2 |
| godot-xaml | `pwsh tools/scene-fixtures/generate.ps1` | Godot 4.8 fixtures need the local 4.8 engine | 2 |
| godot-xaml | `uv run python .../freeze.py` | GXAML-309 reproduces a crash seen only on this PC | 2 |
| towercab-3d | `bash .../runsyn.sh` | reads the local recording | 2 |
| towercab-3d | `bash .tmp/review/runsyn.sh` | reads the local recording | 2 |
| towercab-3d | `bash .tmp/review/runtr.sh` | reads the local recording | 2 |
| towercab-3d | `node .tmp/review2/mut/run.mjs` | scratch mutation config is gitignored | 2 |
| towercab-3d | `node scripts/shipping/build/vnas.js` | needs the private vNAS crate, which the builder cannot fetch | 2 |
| towercab-3d | `pnpm vitest` | reads a gitignored recording and scratch test | 2 |
| towercab-3d | `pnpm vitest` | review probes are gitignored scratch copies under .tmp; the routed run failed with the config file missing on the builder | 2 |
| towercab-3d | `pwsh ./build-signed.ps1` | fetches the private crate from GitHub | 2 |
| world-of-intrigue | `dotnet test` | probe project under ignored .tmp does not ship to the builder | 2 |
| yaat | `dotnet build` | aviation re-review scratch kinematic census outside repo | 2 |
| yaat | `dotnet test` | YAAT-3943 debugger: scratch test project lives in untracked .tmp, a routed run would not carry it | 2 |
| yaat | `dotnet test` | probe compiled from ignored .tmp | 2 |
| yaat | `uv run tools/odp/refresh_odps.py` | reads the d-TPP cache on this PC | 2 |
| yaat | `uv run tools/odp/refresh_odps.py` | the d-TPP cache lives on this PC | 2 |
| yaat-server | `dotnet build` | binary for the rig | 2 |
| gate | `cargo build` | the installer builds the gate on this PC | 1 |
| godot-xaml | `godot_v4.8-stable_mono_win64_console` | Godot 4.8 is on this PC only | 1 |
| godot-xaml | `pwsh .tmp/boot-probe.ps1` | Godot 4.8 export templates are on this PC only | 1 |
| godot-xaml | `pwsh .tmp/stable/godot/checks.ps1` | Godot 4.8 stable is on this PC only | 1 |
| godot-xaml | `pwsh .tmp/stable/godot/compare.ps1` | Godot 4.8 stable is on this PC only | 1 |
| godot-xaml | `pwsh godot/checks.ps1` | GXAML-309 reproduces a crash seen only on this PC | 1 |
| godot-xaml | `pwsh godot/compare.ps1` | Godot 4.8 compare | 1 |
| godot-xaml | `pwsh godot/compare.ps1` | Godot 4.8 stable is on this PC only | 1 |
| godot-xaml | `pwsh godot/export.ps1` | Godot 4.7.2 export templates are on this PC only | 1 |
| godot-xaml | `pwsh godot/export.ps1` | Godot 4.8 export templates are on this PC only | 1 |
| godot-xaml | `pwsh tools/case-tables/generate.ps1` | Godot 4.8 is on this PC only | 1 |
| godot-xaml | `pwsh tools/case-tables/generate.ps1` | Godot 4.8 stable is on this PC only | 1 |
| godot-xaml | `pwsh tools/class-docs/generate.ps1` | Godot 4.8 stable is on this PC only | 1 |
| godot-xaml | `pwsh tools/metadata-dump/dump.ps1` | Godot 4.8 is on this PC only | 1 |
| godot-xaml | `pwsh tools/metadata-dump/dump.ps1` | Godot 4.8 stable is on this PC only | 1 |
| godot-xaml | `pwsh tools/scene-fixtures/generate.ps1` | Godot 4.8 stable is on this PC only | 1 |
| rustling-tulip | `cargo nextest` | throwaway copy outside git, red tests for RT-1986 | 1 |
| towercab-3d | `node` | reads the local recording | 1 |
| towercab-3d | `node .tmp/review2/mut/dbg.mjs` | scratch mutation config is gitignored | 1 |
| towercab-3d | `node node_modules/vitest/vitest.mjs` | reads the local recording | 1 |
| towercab-3d | `node scripts/shipping/build/vnas.js` | the live app runs on this PC from this target folder | 1 |
| towercab-3d | `pnpm biome` | reads the local recording | 1 |
| towercab-3d | `pnpm run` | dist/ is needed in this worktree on this PC for the live vNAS app launch | 1 |
| towercab-3d | `pnpm run` | fetches the private crate from GitHub | 1 |
| towercab-3d | `pnpm run` | reads the local recording | 1 |
| towercab-3d | `pnpm vitest` | reads the local recording | 1 |
| towercab-3d | `pnpm vitest` | review mutants are gitignored scratch copies under .tmp; the routed run failed with the config file missing on the builder | 1 |
| towercab-3d | `python .../score.py` | reads a gitignored recording | 1 |
| towercab-3d | `python .../score2.py` | reads a gitignored recording | 1 |
| towercab-3d | `python .../score3.py` | reads a gitignored recording | 1 |
| towercab-3d | `python .../score4.py` | reads a gitignored recording | 1 |
| towercab-3d | `python .../speedsim.py` | reads a gitignored recording | 1 |
| yaat | `dotnet` | aviation re-review scratch kinematic census outside repo | 1 |
| yaat | `dotnet publish` | YAAT-3943 debugger: WASM bundle must be served on this PC for the Playwright touch drive | 1 |
| yaat | `dotnet publish` | YAAT-3943 touch review: the browser rig needs the WASM AOT bundle on this machine, copied into the sibling yaat-server wwwroot | 1 |
| yaat | `dotnet restore` | local restore state required for local --no-build census regeneration | 1 |
| yaat | `dotnet run` | 4086 probe writes its flip file under the test bin, which a routed run does not bring back | 1 |
| yaat | `dotnet test` | the precompute golden test writes its actual entry under .tmp, which a routed run does not bring back | 1 |
| yaat-server | `dotnet build` | YAAT-3943 debugger: server must run on this PC to host the WASM bundle for the touch drive | 1 |
| yaat-server | `dotnet build` | YAAT-3943 touch review: the server must run on this machine to host the WASM bundle for the browser rig | 1 |
| yaat-server | `dotnet build` | rebuild without the probe so bin matches the tree | 1 |
| yaat-server | `dotnet run` | GuideCapture writes PNGs into the sibling yaat checkout | 1 |
| yaat-server | `dotnet test` | YAAT-3985 cross-platform pin check on Windows x64 | 1 |
| yaat-server | `dotnet test` | YAAT-3985 diagnostic run for non-finite canonical value | 1 |
| yaat-server | `dotnet test` | YAAT-3985 read full canonical pin on Windows x64 | 1 |

## Sort

Runs and seconds are the local heavy runs of each row; a family whose runs have different causes has a row for each. By state: ready to route 9,124 s, blocked on work 12,754 s, truly local 3,135 s.

"What routing adds" is a repo's median, over its routed heavy runs that passed in the window, of the run's wall time less the time its command took on the builder.

| Repo | Family | Runs | Local s | State | Evidence |
|---|---|---|---|---|---|
| towercab-3d | `uv run python .tmp/cut_only.py`, `uv run python scripts/shipping/data-generation/build-building-types.py` | 3 | 6,180 | blocked on work | Both read map extracts and an obstacle file from a data folder of this PC, outside the worktree (170 GB in the whole folder). GATE-1277 covers it. |
| private repo A | `dotnet test`, `dotnet run`, `dotnet format`, `dotnet build` | 182 | 2,308 | ready to route | Route already: the repo got its `remote.json` entry on 2026-12-23 at about 04:17 UTC, and all but one of the local runs with no reason came before it. The one `parity` fallback is of a run that did not end here. |
| private repo B | `dotnet test` | 507 | 2,179 | ready to route | No `remote.json` entry for the repo at all. The test projects need nothing of this PC, apart from two runs of the whole solution (sorted below). The median is 2.5 s, under what routing adds in most repos (2.4 s to 4.1 s), so the trial decides which test runs repay it. |
| yaat-server | `dotnet run` (`tools/Yaat.GuideCapture`) | 6 | 2,174 | blocked on work | The routed pattern takes only runs with `--out .tmp*`; a run without it draws text from this PC's CRC install, so a builder writes different pictures. GATE-991 covers it. |
| private repo B | native tool scripts | 7 | 1,853 | blocked on work | All 7 runs need the CUDA 13.4 and Visual Studio 18 toolchain, which the builders' installers do not add. |
| yaat | `uv run tools/odp/refresh_odps.py` | 14 | 1,468 | blocked on work | Reads a gitignored download cache (71 MB) under the main checkout's `.tmp`, by an absolute path in the 9 `--local` runs; no pattern, and nothing sends the cache. |
| world-of-intrigue | `git commit` | 10 | 730 | truly local | No gate is nested in these commits. |
| rustling-tulip | `cargo nextest` | 2 | 662 | ready to route | Routes already (295 routed): both runs were one-off throwaway copies of the repo. |
| yaat | `dotnet run` (`tests/Yaat.Sim.Tests`) | 1 | 594 | ready to route | Routes already (107 routed): the probe's file lands under the test project's `bin`, which `**/bin/**` brings back. |
| yaat | `dotnet publish` (`tools/Yaat.VStrips.Web`) | 2 | 485 | ready to route | No pattern names `dotnet publish`. The published bundle lands under `bin`, which the repo's `outputs` bring back. |
| yaat | `dotnet test` | 10 | 460 | ready to route | Routes already (1,696 routed): a gitignored project or `.targets` file a command names is now sent with the run, and `.tmp` JSON and PNG files come back. The one fallback was `version`. Four glyph-probe runs wrote outside the worktree and need an output under `.tmp`. |
| (no repo) | `dotnet test`, `dotnet run`, `dotnet build`, `dotnet` | 38 | 452 | ready to route | One-off copies of private repo A in a scratch folder that is no git worktree; in a worktree the same commands route. |
| private repo A | `dotnet test`, `dotnet build` (`outside path`), `its test binary` `cost2`, `oracle`, `cost`, `fuzz`, `turned`, `old`, `sound`, `safe`, `extra` | 16 | 434 | ready to route | One-off review copies in a scratch folder outside the worktree. Kept under the worktree's `.tmp` and started with `dotnet`, they match the repo's patterns. |
| towercab-3d | `pwsh ./build-signed.ps1` | 2 | 422 | truly local | A signed release build: it reads the signing key kept on this PC, and the script itself is untracked. |
| godot-xaml | `pwsh .tmp/rig47/run.ps1`, `pwsh .tmp/rig48/run.ps1`, `pwsh .tmp/probe285/core.ps1` | 13 | 396 | blocked on work | One-off scripts and projects under the gitignored `.tmp`, which nothing sends; the engine part of the reason is gone. Nothing in the repo runs them again. |
| godot-xaml | `pwsh godot/export.ps1` ("Godot 4.8 is on this PC only") | 3 | 338 | ready to route | Routes already with `--godot 4.8.0`: the builders hold that version, and the script reads the engine from `GODOT_PATH`. |
| world-of-intrigue | `godot_console`, `dotnet msbuild` | 10 | 316 | truly local | The client's build and import write the ignored `.godot` state the next local run reads (`.gate/local.toml` declares both client forms), and the `msbuild` call is a tool's 0.6 s project query against a 3.9 s median that routing adds. |
| rustling-tulip | `git push` | 4 | 281 | truly local | A `git` command. |
| godot-xaml | `pwsh godot/export.ps1` ("the leftover file is only in this checkout"), `pwsh godot/checks.ps1`, `uv run python .../freeze.py` | 6 | 264 | truly local | One-offs that chase a leftover file of this checkout and a crash seen only on this PC (GXAML-309). |
| yaat | `git commit` | 74 | 244 | truly local | 71 of the 74 commits ran their hooks on a builder; what stays is the commit itself. The seconds are the 74 commits' own. |
| yaat-server | `dotnet run` (`tools/Yaat.SoakRunner`) | 6 | 217 | ready to route | No pattern names the tool. Four of the six runs name a gitignored scenario of the sibling yaat (6.6 MB in that folder), which needs an `inputs` glob in yaat; reports under `.tmp` already come back when they are JSON. |
| yaat | `uv run tools/odp/build_textual_odps.py`, `uv run pytest` | 45 | 185 | truly local | Medians of 1.0 s each, against a 4.1 s median that routing adds to this repo's routed runs. |
| yaat | `wsl Ubuntu` | 4 | 180 | truly local | Names this PC's own WSL distro and mount. |
| private repo B | `git commit`, `git push`, `bash .tmp/push-main.sh` | 14 | 172 | truly local | `git` commands with no gate nested in them (the script wraps a push). |
| yaat-server | `dotnet build` | 5 | 172 | ready to route | Routes already (70 routed): `**/bin/**` comes back, so the reasons (a binary for a rig, a server hosted here) do not hold. |
| .claude, claude-config | `uv run pytest` | 16 | 167 | blocked on work | All 16 fell back `parity`, asking for a .NET 11 SDK: the repo holds a C# project and pins no SDK, so the gate asks for this PC's newest major, even for a Python command. `.claude` is claude-config under a worktree folder name the census does not map. |
| towercab-3d | `pnpm run` (`check`) | 1 | 166 | blocked on work | The `--local` reason is that the run fetches the private crate from GitHub; routed runs of this family use the sibling checkout instead. |
| towercab-3d | `node scripts/shipping/build/vnas.js` (`cargo build`) | 1 | 147 | blocked on work | The live app starts from this worktree's `target`, and the repo's `outputs` do not bring that binary back. |
| godot-xaml | `pwsh godot/test-checks.ps1` | 2 | 125 | ready to route | Routes already: the pattern is in place and 3 runs routed; the 2 local ones matched no pattern at the time. |
| gate | `cargo build` | 1 | 111 | truly local | The installer builds the gate that runs on this PC. |
| yaat-server | `dotnet test` | 3 | 108 | ready to route | Routes already (146 routed): the three runs wanted Windows x64, which the Windows builder is; `--builder` pins it. |
| godot-xaml | `dotnet test`, `dotnet build`, `godot_v4.8-stable_mono_win64_console` | 12 | 103 | ready to route | The only reason is Godot 4.8, which the builders now hold. One-off projects under `.tmp`; a gitignored project a command names is sent with the run. |
| private repo B | `dotnet build`, `dotnet test` (the solution and one probe project) | 24 | 98 | truly local | One project references assemblies of a program installed only on this PC. |
| private repo B | native tool scripts | 9 | 97 | blocked on work | All 9 runs need a GPU. GATE-839 has a builder with a GPU in scope, for another repo. |
| godot-mcp | `dotnet build` | 4 | 97 | ready to route | Kept here by a `--local` parent whose reason was Godot 4.8; the parent `run.ps1 itest` form has a pattern and can run with `--godot 4.8.0`. |
| godot-xaml | `pwsh godot/export.ps1` (`-Templated`), `pwsh .tmp/boot-probe.ps1` | 3 | 94 | blocked on work | The builders' installers put no Godot export templates on them, for 4.7.2 or 4.8; the pattern also takes no arguments. |
| private repo B | `dotnet build` (single projects, the bench tool) | 32 | 88 | ready to route | No `remote.json` entry. The bench tool's binary is wanted here, and a routed build brings its project's `bin` back. |
| private repo B | `dotnet run` (the bench tool) | 10 | 79 | truly local | Times work on this PC's own GPU, or reads files those runs left here. |
| towercab-3d | `node scripts/shipping/build/vnas.js` (`cargo clippy`) | 2 | 64 | ready to route | Routes already: the pattern is there and one run of the family routed, with the private crate sent as the declared sibling. The reason given ("the builder cannot fetch" it) does not hold for a paired worktree. |
| godot-xaml | `pwsh tools/publish-server.ps1`, `pwsh tools/pack-release.ps1` | 2 | 57 | ready to route | No pattern names either. Both write under `.tmp`, so `outputs` needs `.tmp/publish/**` and `.tmp/release/**`. |
| yaat | `dotnet run` (a test project of the sibling yaat-server) | 1 | 52 | ready to route | Routes from the sibling: the patterns name `tests/*` of the repo the run starts in, so start it with `--cd` in yaat-server. |
| world-of-intrigue | `dotnet test` | 2 | 49 | ready to route | Routes already (36 routed): a gitignored project a command names is sent with the run. |
| yaat | `dotnet build` | 2 | 28 | ready to route | Routes already (584 routed); a one-off project outside the repo, which routes from the worktree's `.tmp`. |
| towercab-3d | `pnpm exec` (`vitest run`) | 1 | 27 | ready to route | The patterns name `pnpm vitest run` only; add the `pnpm exec vitest run` spelling. |
| towercab-3d | `uv run python -m unittest`, `pnpm biome`, `uvx ruff` | 17 | 22 | truly local | Medians of 0.7 s, 1.0 s and 0.1 s, against a 3.3 s median that routing adds to this repo's routed runs. |
| godot-mcp | `dotnet csharpier` | 11 | 18 | truly local | The commit hook's check, nested in a light `git commit`: median 1.6 s here against 5.9 s for the same family routed. |
| private repo A | `dotnet build` (the client, Debug) | 1 | 12 | ready to route | The local Godot loads the Debug output under `.godot/mono/temp/bin`: the repo has no `outputs` entry to bring it back. |
| gate | `dotnet build` | 1 | 11 | blocked on work | A trial of private repo A that fell back `tools` when two tool restores collided on a builder. GATE-1278 covers it. |
| yaat | `pwsh -Command`, `dotnet restore` (regenerating the routing census) | 4 | 8 | ready to route | A tracked file a routed run writes comes back, so the reason does not hold; run the bare `dotnet test` with `--env` in place of the shell wrapper. |
| yaat-server | `dotnet csharpier` | 11 | 8 | truly local | Median 0.7 s, against a 3.6 s median that routing adds to this repo's routed runs. |
| gate, towercab-3d | `git commit` | 7 | 5 | truly local | No gate is nested in these commits. |
| towercab-3d | `pnpm run` (`vite:build`) | 1 | 5 | ready to route | Routes already: `dist/**` is in the repo's `outputs`, so the `--local` reason (this worktree needs `dist/`) does not hold. |

### The reason "Godot 4.8 is on this PC only"

148 `--local` runs, light ones included, give this PC's Godot 4.8 as their reason: private repo A 74, godot-xaml 66, godot-mcp 8. That reason is gone. Commit a5d4849f installs Godot 4.8.0 beside 4.7.2 on the builders, whose probe lists both, and commit 5868ff2c lets one run name its version with `--godot 4.8.0`.

What each repo still needs before those runs route:

- **godot-mcp**: nothing in the routing file. Its `run.ps1 itest` forms have patterns, so the caller adds `--godot 4.8.0`.
- **godot-xaml**: `godot/export.ps1` has a pattern. `godot/checks.ps1` and `godot/compare.ps1` have none, and a `--godot` run that no pattern matches is refused. The generator scripts under `tools/` take an engine path or a Godot source tree of this PC as an argument.
- **private repo A**: nothing. The repo pins Godot 4.8 itself, and its `.gate/local.toml` keeps the client's Godot runs here because they write the ignored `.godot` state the next local run reads. The callers can drop `--local`.

Three more runs name export templates, which the builders' installers do not add for either version.

## Bookings

Two private repos appear as A and B.

- **Routes added to `remote.json`:** godot-xaml's `checks.ps1`, `compare.ps1` and scene-fixture generator, with the generator's output folder; towercab-3d's `pnpm exec vitest *`; yaat's `dotnet publish *`; private repo A's simulation project.
- **Issues added:** GATE-1285 (private repo B's tests and builds), GATE-1286 (yaat's `refresh_odps.py`), GATE-1287 (towercab-3d's vNAS builds), GATE-1288 (Godot export templates), GATE-1289 (yaat-server's SoakRunner and godot-xaml's packaging scripts), GATE-1290 (no .NET SDK need for a command that is not dotnet).
- **Figures added to open issues:** GATE-1277 (towercab-3d's building-type builds), GATE-991 (GuideCapture), GATE-839 (the GPU builder), GATE-981 (repo names in the census).
- **Already in work:** GATE-1278 (the tool restore collision).
- **No change needed:** private repo A's client build, whose output the default `outputs` already bring back.
