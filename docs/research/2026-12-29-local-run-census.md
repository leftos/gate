# Local-run census, 2026-12-29

A run of the `local-run-census` skill (`.claude/skills/local-run-census/`) from the end of the [last census](2026-12-22-local-run-census.md)'s window. It covers every heavy command family the gate journal shows running on this PC, sorted into the three states of [routing-a-repo.md](../routing-a-repo.md#which-repos-and-which-commands): ready to route, blocked on work, or truly local.

The local-run watch had already decided most commands one by one, so the sort takes its recorded verdict for each command shape, checks it against today's routing file, and judges the rest here.

## Window

The heavy families hold 146,280 local seconds (about 41 hours) in 349 families with local runs. Leaving commits out, builders took 2,600,607 of the window's heavy seconds and this PC 140,524, so 95% of the time routed. The report's closing lines:

- Window: 2026-12-23T05:46:09+00:00 to 2026-12-29T18:20:48+00:00 (UTC).
- Files read: 143 archives, events.1.jsonl, events.jsonl; unreadable: none.
- Skipped lines: 0; duplicate lines left out: 1761.
- Runs with neither a queue nor a release line in the window: 0; heavy runs lent or covered, with no release of their own, left out: 0.
- The archive keeps only release lines: a release carries notRouted, reason, fellBack and parentPid, and one journalled before the gate wrote them keeps none; the live queue lines cover only the runs queued from 2026-12-29T10:24:14+00:00.
- nested gates linked by parentPid: 0; by containment: 31.
- commit runs whose hooks ran on a builder: 517 (37864.6 s on the builder).
- commits with covered hook gates, share not split: 0.

Fallbacks by day (UTC), every kind of run, with the seconds of those that ended here:

| Day | `full` | `unreachable` | `parity` | `busy` | Other | Ended here, s |
|---|---|---|---|---|---|---|
| 2026-12-23 | 0 | 87 | 0 | 0 | `version` 1 | 2,501 |
| 2026-12-24 | 3 | 2 | 19 | 1 | `version` 1 | 3,517 |
| 2026-12-25 | 2 | 0 | 0 | 3 | `version` 8, `client` 1 | 639 |
| 2026-12-26 | 20 | 0 | 0 | 9 | `version` 14, `tools` 6, `inputs` 1, `push` 1 | 1,429 |
| 2026-12-27 | 28 | 1 | 0 | 7 | `version` 1, `push` 1 | 4,953 |
| 2026-12-28 | 6 | 0 | 1 | 18 | `critical` 186, `inputs` 3, `version` 2, `tools` 1 | 2,636 |
| 2026-12-29 | 1 | 0 | 2 | 2 | `critical` 21, `push` 1 | 393 |

- `full` nearly ended once a routed run waited 5 minutes for a slot, not 60 s (GATE-1359, Let a routed run wait 5 minutes for a builder slot before it runs here).
- `unreachable` was the Windows builder's outage of 2026-12-23 (GATE-1293, Find why the Windows builder's work volume wedges).
- `critical` means another run held the builder alone; no run that met it ended here.
- `parity` has no recorded cause: the journal keeps the word alone.

## Heavy families

| Repo | Family | Local | Routed | Unfinished | Covered | Local s total | Local median s | Routed median s | Local verdicts | notRouted | Fallbacks | State |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| world-of-intrigue | `godot_v4.8-stable_mono_win64_console` | 83 | 0 | 0 | 0 | 11110.0 | 91.3 | - | passed 83 | declared local 1 | - | - |
| towercab-3d | `node` | 57 | 260 | 0 | 0 | 10264.8 | 149.6 | 120.7 | passed 49, failed 8 | --local 55 | full 2 | - |
| towercab-3d | `node .tmp/measure/measure.mjs` | 8 | 0 | 0 | 0 | 5147.6 | 582.6 | - | failed 4, passed 4 | --local 8 | - | - |
| career-driver | `pwsh .../builder-copy.ps1` | 1 | 0 | 0 | 0 | 3739.6 | 3739.6 | - | failed 1 | - | - | - |
| towercab-3d | `pnpm exec` | 21 | 521 | 1 | 0 | 3630.9 | 152.4 | 247.6 | passed 17, failed 3, unknown 1 | --local 7 | inputs 3, tools 1, version 1, full 1 | - |
| world-of-intrigue | `git commit` | 48 | 463 | 0 | 0 | 3551.5 | 0.9 | 53.5 | passed 42, failed 6 | - | - | - |
| gate | `cargo nextest` | 19 | 1060 | 0 | 0 | 3234.6 | 138.4 | 70.0 | passed 11, failed 8 | --local 11 | full 5, unreachable 2 | - |
| world-of-intrigue | `dotnet build` | 33 | 5150 | 1 | 0 | 3164.1 | 68.1 | 27.6 | passed 30, failed 2, stalled 1 | - | full 16, parity 12, busy 2, push 2, unreachable 1 | - |
| towercab-3d | `uv run python .../go.py` | 93 | 0 | 0 | 0 | 2695.8 | 7.1 | - | passed 83, failed 10 | --local 93 | - | - |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | 63 | 2165 | 2 | 0 | 2586.1 | 8.4 | 28.0 | passed 53, failed 9, unknown 1 | --local 56, no desktop pattern 3 | critical 46, busy 3, version 1 | - |
| world-of-intrigue | `godot_console` | 24 | 205 | 0 | 0 | 2554.2 | 110.4 | 60.2 | passed 24 | - | - | - |
| gate | `cargo build` | 36 | 2 | 0 | 0 | 2535.6 | 54.0 | 154.4 | passed 36 | --local 34 | - | - |
| towercab-3d | `osmium tags-filter` | 1 | 0 | 0 | 0 | 2382.4 | 2382.4 | - | passed 1 | --local 1 | - | - |
| private repo C | `blender 1` | 8 | 0 | 0 | 0 | 2363.9 | 298.9 | - | passed 7, unknown 1 | --local 7 | - | - |
| yaat-server | `dotnet run` | 3 | 229 | 0 | 0 | 2247.5 | 740.9 | 88.6 | passed 3 | --local 1 | - | - |
| towercab-3d | `cargo build` | 8 | 1 | 0 | 0 | 2040.7 | 293.8 | 83.2 | passed 7, failed 1 | --local 7 | - | - |
| yaat | `dotnet build` | 19 | 658 | 0 | 0 | 1870.9 | 49.4 | 121.6 | passed 16, failed 3 | - | unreachable 15, full 4 | - |
| private repo A | scripts | 3 | 1 | 0 | 0 | 1793.7 | 517.2 | 397.2 | passed 2, failed 1 | - | - | - |
| yaat | `dotnet test` | 7 | 2534 | 2 | 0 | 1714.6 | 149.4 | 72.0 | passed 4, failed 3 | --local 3, built here 2 | critical 52, busy 2, full 1 | - |
| (gone) | `cargo test` | 6 | 0 | 0 | 0 | 1710.7 | 134.7 | - | passed 6 | --local 6 | - | - |
| private repo A | `dotnet run` | 18 | 798 | 0 | 0 | 1701.5 | 31.4 | 17.2 | passed 12, failed 6 | - | - | - |
| career-driver | `dotnet publish` | 30 | 0 | 0 | 0 | 1644.4 | 23.0 | - | passed 30 | - | - | - |
| career-driver | `pwsh spikes/unreal/ue.ps1` | 12 | 497 | 0 | 0 | 1609.5 | 102.5 | 26.7 | passed 10, failed 2 | --local 1 | - | - |
| private repo A | `dotnet test` | 8 | 6372 | 6 | 0 | 1590.8 | 26.1 | 22.0 | passed 5, unknown 3 | gitignored input 2, outside path 1, built here 1 | critical 38, version 8, unreachable 1, full 1, busy 1 | - |
| towercab-3d | `blender 1` | 25 | 0 | 0 | 0 | 1520.9 | 37.4 | - | passed 21, failed 4 | --local 24 | - | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 1418.6 | 1418.6 | - | passed 1 | - | - | - |
| world-of-intrigue | `dotnet format` | 6 | 1452 | 0 | 0 | 1365.7 | 210.9 | 37.5 | passed 6 | - | critical 5, parity 4, full 4, version 1 | - |
| career-driver | `godot-mcp` | 46 | 0 | 0 | 0 | 1365.4 | 20.7 | - | passed 33, failed 13 | --local 45 | - | - |
| private repo C | scripts | 6 | 0 | 0 | 0 | 1339.3 | 31.9 | - | passed 5, failed 1 | - | - | - |
| world-of-intrigue | `godot-mcp` | 1 | 0 | 0 | 0 | 1315.6 | 1315.6 | - | passed 1 | - | - | - |
| private repo A | `dotnet` | 26 | 0 | 0 | 0 | 1313.0 | 23.3 | - | passed 25, timed-out 1 | - | - | - |
| rustling-tulip | `pwsh .tmp/build.ps1` | 1 | 0 | 0 | 0 | 1280.8 | 1280.8 | - | passed 1 | --local 1 | - | - |
| rustling-tulip | `git push` | 1 | 0 | 0 | 0 | 1214.7 | 1214.7 | - | passed 1 | - | - | - |
| private repo A | scripts | 2 | 0 | 0 | 0 | 1204.6 | 602.3 | - | passed 1, failed 1 | - | - | - |
| world-of-intrigue | `uv run python .../measure.py` | 1 | 0 | 0 | 0 | 1202.0 | 1202.0 | - | passed 1 | --local 1 | - | - |
| yaat | `dotnet run` | 41 | 188 | 0 | 0 | 1139.3 | 17.8 | 40.9 | passed 37, failed 3, log-failure 1 | another worktree 7, built here 1 | busy 2 | - |
| towercab-3d | `node .../drive.mjs` | 4 | 0 | 0 | 0 | 1115.1 | 210.5 | - | passed 4 | --local 4 | - | - |
| private repo C | scripts | 12 | 0 | 0 | 0 | 1061.8 | 60.9 | - | passed 12 | - | - | - |
| scratch copy of private repo A | `dotnet test` | 3 | 0 | 0 | 0 | 1059.4 | 161.0 | - | failed 3 | - | - | - |
| towercab-3d | `cargo test` | 2 | 233 | 0 | 0 | 1047.6 | 523.8 | 78.0 | passed 1, failed 1 | --local 1 | full 1 | - |
| towercab-3d | `node .tmp/routed/tc3d-652/take.mjs` | 5 | 8 | 0 | 0 | 1025.0 | 155.8 | 150.7 | passed 4, failed 1 | --local 5 | - | - |
| rustling-tulip | `cargo nextest` | 3 | 546 | 0 | 0 | 988.7 | 988.7 | 207.8 | unknown 2, failed 1 | - | version 2, full 1 | - |
| career-driver | `godot_console` | 33 | 69 | 0 | 0 | 955.0 | 7.5 | 25.8 | passed 30, failed 3 | --local 28 | - | - |
| zoa-reference-cli | `uv run python .../compare.py` | 2 | 0 | 0 | 0 | 950.3 | 475.1 | - | failed 1, passed 1 | - | - | - |
| private repo A | `git commit` | 19 | 0 | 0 | 0 | 930.5 | 19.6 | - | passed 18, failed 1 | - | - | - |
| towercab-3d | `uv run python .../survey_airport.py` | 4 | 0 | 0 | 0 | 928.3 | 233.6 | - | passed 3, failed 1 | --local 4 | - | - |
| yaat | `git commit` | 6 | 37 | 0 | 0 | 922.3 | 1.4 | 77.4 | passed 6 | - | - | - |
| private repo A | `dotnet build` | 43 | 1714 | 2 | 0 | 866.5 | 8.5 | 25.3 | passed 41, failed 2 | --local 5 | unreachable 33, full 4, parity 1 | - |
| towercab-3d | `uv run python .../build.py` | 5 | 0 | 0 | 0 | 829.9 | 161.2 | - | passed 5 | --local 5 | - | - |
| world-of-intrigue | `dotnet` | 1 | 0 | 0 | 0 | 820.2 | 820.2 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `uv run pytest` | 10 | 0 | 0 | 0 | 811.4 | 45.7 | - | failed 5, passed 5 | - | - | - |
| towercab-3d | `bash .../frames.sh` | 2 | 0 | 0 | 0 | 756.4 | 378.2 | - | failed 1, passed 1 | - | - | - |
| towercab-3d | `uv run python .../drive.py` | 2 | 0 | 0 | 0 | 751.4 | 375.7 | - | passed 2 | --local 2 | - | - |
| trial folder of private repo C | scripts | 6 | 0 | 0 | 0 | 701.5 | 105.6 | - | passed 6 | - | - | - |
| towercab-3d | `node .../drive-pair.mjs` | 3 | 0 | 0 | 0 | 644.1 | 207.3 | - | passed 3 | --local 3 | - | - |
| claude-config | `uv run python .tmp/routed/limits/limits.py` | 1 | 0 | 0 | 0 | 628.7 | 628.7 | - | failed 1 | --local 1 | - | - |
| career-driver | `pwsh spikes/unreal/tests/verdicts.ps1` | 3 | 7 | 0 | 0 | 615.7 | 187.1 | 63.8 | passed 2, failed 1 | - | - | - |
| towercab-3d | `node .../profile.mjs` | 4 | 0 | 0 | 0 | 607.5 | 154.6 | - | passed 4 | --local 4 | - | - |
| world-of-intrigue | `uv run python .tmp/w458/extract.py` | 1 | 0 | 0 | 0 | 578.7 | 578.7 | - | passed 1 | - | - | - |
| yaat-server | `dotnet build` | 3 | 83 | 0 | 0 | 574.7 | 59.3 | 129.6 | passed 2, failed 1 | - | unreachable 2, client 1 | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 561.1 | 561.1 | - | passed 1 | - | - | - |
| towercab-3d | `python .../sweep.py` | 2 | 0 | 0 | 0 | 554.1 | 277.0 | - | passed 2 | - | - | - |
| rustling-tulip | `cargo test` | 1 | 1 | 0 | 0 | 545.3 | 545.3 | 3.6 | failed 1 | --local 1 | - | - |
| towercab-3d | `node .tmp/routed/measure-turns/measure.mjs` | 4 | 0 | 0 | 0 | 544.2 | 70.4 | - | passed 4 | --local 4 | - | - |
| private repo C | scripts | 4 | 0 | 0 | 0 | 512.1 | 109.1 | - | passed 4 | - | - | - |
| towercab-3d | `uv run python scripts/scenery/koak/cab_cut.py` | 27 | 0 | 0 | 0 | 507.2 | 18.0 | - | passed 25, failed 2 | --local 27 | - | - |
| rustling-tulip | `cargo clippy` | 4 | 226 | 0 | 0 | 488.8 | 244.4 | 68.0 | unknown 2, passed 2 | - | version 2, full 2 | - |
| towercab-3d | `uv run python scripts/scenery/ksmf/cab_cut.py` | 15 | 0 | 0 | 0 | 478.2 | 26.9 | - | passed 15 | --local 15 | - | - |
| godot-xaml | `pwsh .tmp/rig301/run.ps1` | 5 | 0 | 0 | 0 | 461.4 | 56.5 | - | passed 4, failed 1 | --local 2 | - | - |
| towercab-3d | `node .../run-r1.mjs` | 2 | 0 | 0 | 0 | 455.4 | 227.7 | - | passed 2 | --local 2 | - | - |
| claude-config | `python .../probe.py` | 1 | 0 | 0 | 0 | 452.3 | 452.3 | - | passed 1 | --local 1 | - | - |
| private repo C | `uv run pytest` | 5 | 189 | 0 | 0 | 438.6 | 23.2 | 49.1 | passed 3, failed 2 | --local 4 | full 3 | - |
| towercab-3d | `uv run python .tmp/routed/klax-probe/go.py` | 15 | 0 | 0 | 0 | 412.3 | 42.3 | - | passed 15 | --local 15 | - | - |
| godot-xaml | `dotnet run` | 17 | 0 | 0 | 0 | 407.3 | 17.2 | - | passed 9, failed 8 | --local 1 | - | - |
| claude-config | `pwsh .tmp/hooks/race/race7.ps1` | 1 | 0 | 0 | 0 | 402.5 | 402.5 | - | passed 1 | - | - | - |
| private repo A | `godot_v4.8-stable_mono_win64_console` | 21 | 0 | 0 | 0 | 395.1 | 9.0 | - | passed 21 | - | - | - |
| towercab-3d | `node .tmp/measure/debug.mjs` | 1 | 0 | 0 | 0 | 386.0 | 386.0 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `node scripts/shipping/build/vnas.js` | 2 | 12 | 0 | 0 | 383.9 | 192.0 | 44.9 | passed 2 | --local 2 | - | - |
| gate | `rig1358 rest` | 1 | 0 | 0 | 0 | 381.7 | 381.7 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `python scripts/shipping/build/build_converter.py` | 3 | 0 | 0 | 0 | 378.3 | 28.6 | - | passed 2, failed 1 | --local 2 | - | - |
| gpui | `cargo clippy` | 1 | 1 | 0 | 0 | 376.6 | 376.6 | 82.5 | failed 1 | - | - | - |
| gate | `rig1358 pass` | 3 | 0 | 0 | 0 | 375.6 | 38.2 | - | passed 3 | --local 3 | - | - |
| towercab-3d | `node docs/plans/canvases/tc3d-335-clouds/drive.mjs` | 6 | 0 | 0 | 0 | 369.9 | 48.0 | - | passed 5, failed 1 | - | - | - |
| towercab-3d | `uv run python .../download.py` | 1 | 0 | 0 | 0 | 365.5 | 365.5 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `node node_modules/vitest/vitest.mjs` | 3 | 1 | 0 | 0 | 364.0 | 129.4 | 12.2 | failed 3 | - | - | - |
| claude-config | `python .../probe2.py` | 1 | 0 | 0 | 0 | 363.7 | 363.7 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python scripts/scenery/kmry/cab_cut.py` | 15 | 0 | 0 | 0 | 360.0 | 19.3 | - | passed 15 | --local 15 | - | - |
| world-of-intrigue | `godot_console Dummy` | 6 | 0 | 0 | 0 | 355.2 | 1.3 | - | failed 2, timed-out 2, passed 2 | declared local 6 | - | - |
| towercab-3d | `node .../drive-holdapp.mjs` | 2 | 0 | 0 | 0 | 347.1 | 173.6 | - | passed 2 | --local 2 | - | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 342.5 | 342.5 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .../cab_cut.py` | 12 | 0 | 0 | 0 | 341.2 | 24.2 | - | passed 12 | --local 12 | - | - |
| towercab-3d | `uv run python scripts/scenery/ksjc/cab_cut.py` | 16 | 0 | 0 | 0 | 329.7 | 18.2 | - | passed 16 | --local 16 | - | - |
| towercab-3d | `node .../drive-r3.mjs` | 2 | 0 | 0 | 0 | 322.7 | 161.3 | - | passed 2 | --local 2 | - | - |
| private repo A | scripts | 9 | 1151 | 1 | 0 | 322.4 | 27.5 | 26.5 | passed 9 | no desktop pattern 7, desktop not allowed 2 | critical 15 | - |
| towercab-3d | `pnpm vitest` | 18 | 2001 | 0 | 0 | 311.9 | 5.9 | 14.6 | passed 13, failed 5 | --local 9 | tools 6, full 2, critical 2, push 1 | - |
| world-of-intrigue | `uv run .tmp/walk.py` | 8 | 0 | 0 | 0 | 309.9 | 42.5 | - | failed 4, passed 4 | - | - | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 309.1 | 309.1 | - | passed 1 | - | - | - |
| career-driver | `pwsh tools/scratch-checks.ps1` | 1 | 1 | 0 | 0 | 302.7 | 302.7 | 298.8 | passed 1 | --local 1 | - | - |
| world-of-intrigue | `git push` | 1 | 0 | 0 | 0 | 300.4 | 300.4 | - | passed 1 | - | - | - |
| towercab-3d | `pnpm run` | 7 | 833 | 0 | 0 | 296.8 | 18.3 | 12.3 | passed 6, failed 1 | --local 6 | critical 2, busy 1 | - |
| towercab-3d | `uv run python scripts/scenery/klax/cab_cut.py` | 10 | 0 | 0 | 0 | 296.2 | 29.0 | - | passed 10 | --local 10 | - | - |
| godot-xaml | `pwsh .../compare-project.ps1` | 9 | 0 | 0 | 0 | 292.2 | 35.0 | - | passed 8, failed 1 | --local 9 | - | - |
| towercab-3d | `node probe-scratch.mjs` | 1 | 0 | 0 | 0 | 289.4 | 289.4 | - | passed 1 | - | - | - |
| godot-xaml | `dotnet test` | 9 | 292 | 0 | 0 | 285.7 | 35.1 | 29.4 | failed 5, passed 4 | --local 9 | critical 11 | - |
| world-of-intrigue | `dotnet test` | 5 | 803 | 1 | 0 | 281.1 | 21.4 | 54.2 | passed 4, failed 1 | built here 3 | critical 2, full 1, parity 1 | - |
| towercab-3d | `pwsh .tmp/routed/sjctb/run.ps1` | 1 | 0 | 0 | 0 | 278.7 | 278.7 | - | passed 1 | - | - | - |
| towercab-3d | `node .tmp/routed/scenery-memory/measure.mjs` | 2 | 15 | 0 | 0 | 276.8 | 138.4 | 438.9 | failed 1, passed 1 | - | inputs 1, busy 1 | - |
| claude-config | `uv run pytest` | 6 | 253 | 0 | 0 | 274.3 | 40.4 | 44.5 | passed 4, failed 2 | outside path 2, --local 1 | full 2 | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 269.8 | 269.8 | - | passed 1 | - | - | - |
| towercab-3d | `pnpm install` | 7 | 0 | 0 | 0 | 269.6 | 16.2 | - | passed 7 | --local 2 | - | - |
| towercab-3d | `uv run python .../analyze.py` | 3 | 0 | 0 | 0 | 265.6 | 83.6 | - | passed 3 | --local 3 | - | - |
| private repo A | scripts | 11 | 0 | 0 | 0 | 265.2 | 28.7 | - | passed 10, failed 1 | --local 1 | - | - |
| private repo C | scripts | 3 | 0 | 0 | 0 | 264.3 | 89.6 | - | passed 3 | --local 3 | - | - |
| towercab-3d | `uv run python scripts/scenery/ksfo/cab_cut.py` | 8 | 0 | 0 | 0 | 263.7 | 29.5 | - | passed 8 | --local 8 | - | - |
| private repo A | `git push` | 8 | 0 | 0 | 0 | 260.1 | 34.0 | - | passed 8 | - | - | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 253.6 | 253.6 | - | passed 1 | - | - | - |
| claude-config | `pwsh tools/load-burn/test-load-burn.ps1` | 6 | 1 | 0 | 0 | 252.5 | 30.1 | 18.5 | failed 3, passed 3 | - | - | - |
| rustling-tulip | `cargo build` | 1 | 19 | 0 | 0 | 251.7 | 251.7 | 371.6 | passed 1 | --local 1 | - | - |
| private repo C | scripts | 16 | 0 | 0 | 0 | 238.3 | 9.2 | - | passed 16 | - | - | - |
| towercab-3d | `node .../profile-r.mjs` | 2 | 0 | 0 | 0 | 238.1 | 119.1 | - | passed 2 | --local 2 | - | - |
| yaat-server | `pwsh tools/soak-ground-throughput.ps1` | 3 | 9 | 0 | 0 | 226.9 | 56.9 | 119.8 | passed 2, failed 1 | --local 3 | - | - |
| godot-mcp | `dotnet test` | 1 | 34 | 0 | 0 | 223.4 | 223.4 | 133.4 | passed 1 | - | unreachable 1 | - |
| claude-config | `pwsh .../race6.ps1` | 1 | 0 | 0 | 0 | 218.9 | 218.9 | - | log-failure 1 | --local 1 | - | - |
| towercab-3d-vnas | `cargo doc` | 1 | 2 | 0 | 0 | 215.6 | 215.6 | 20.9 | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/m.py` | 11 | 0 | 0 | 0 | 213.1 | 16.0 | - | passed 9, failed 2 | --local 11 | - | - |
| towercab-3d | `node .tmp/review/526-oracle/run.mjs` | 1 | 0 | 0 | 0 | 205.7 | 205.7 | - | passed 1 | - | - | - |
| world-of-intrigue | `uv run python .tmp/woi1529/extract.py` | 2 | 0 | 0 | 0 | 199.4 | 99.7 | - | passed 2 | --local 2 | - | - |
| (no repo) | `dotnet build` | 14 | 0 | 0 | 0 | 198.5 | 10.9 | - | passed 13, failed 1 | - | - | - |
| claude-config | `pwsh .../race2.ps1` | 3 | 0 | 0 | 0 | 197.7 | 69.1 | - | log-failure 3 | --local 3 | - | - |
| trial folder of private repo C | scripts | 2 | 0 | 0 | 0 | 192.5 | 96.3 | - | passed 2 | - | - | - |
| yaat-server | `pwsh .tmp/probe/run.ps1` | 1 | 0 | 0 | 0 | 192.4 | 192.4 | - | passed 1 | - | - | - |
| world-of-intrigue | `node .tmp/mocks/dark-missions/test/measure.js` | 2 | 0 | 0 | 0 | 190.0 | 95.0 | - | passed 2 | - | - | - |
| yaat-server | `pwsh .tmp/probe-shared/xrun.ps1` | 1 | 0 | 0 | 0 | 188.7 | 188.7 | - | log-failure 1 | - | - | - |
| towercab-3d | `pwsh .tmp/routed/sjctb/run2.ps1` | 1 | 0 | 0 | 0 | 188.5 | 188.5 | - | passed 1 | - | - | - |
| (gone) | `blender 1` | 42 | 0 | 0 | 0 | 184.4 | 4.4 | - | passed 30, failed 12 | --local 42 | - | - |
| yaat-server | `git commit` | 2 | 13 | 0 | 0 | 183.2 | 0.7 | 43.9 | passed 2 | - | - | - |
| world-of-intrigue | `pwsh -Command` | 3 | 3 | 0 | 0 | 180.5 | 51.2 | 25.4 | passed 3 | - | - | - |
| godot-mcp | `dotnet build` | 15 | 120 | 0 | 0 | 180.4 | 6.9 | 12.2 | passed 14, failed 1 | - | unreachable 15 | - |
| godot-mcp | `bash .tmp/push.sh` | 7 | 0 | 0 | 0 | 177.9 | 25.7 | - | passed 7 | - | - | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 171.6 | 171.6 | - | passed 1 | - | - | - |
| gate | `git commit` | 91 | 0 | 0 | 0 | 169.8 | 0.7 | - | passed 91 | - | - | - |
| (no repo) | `uv run python page_tests/mutate.py` | 1 | 0 | 0 | 0 | 164.7 | 164.7 | - | passed 1 | - | - | - |
| zoa-reference-cli | `uv run python build_exe.py` | 9 | 0 | 0 | 0 | 161.6 | 16.8 | - | passed 9 | --local 9 | - | - |
| private repo C | scripts | 3 | 0 | 0 | 0 | 158.9 | 40.1 | - | passed 3 | --local 3 | - | - |
| (gone) | `python .../ana.py` | 2 | 0 | 0 | 0 | 158.1 | 79.1 | - | passed 2 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/review-676/final.py` | 2 | 0 | 0 | 0 | 156.6 | 78.3 | - | timed-out 1, passed 1 | - | - | - |
| info-tool-web | `dotnet build` | 15 | 0 | 0 | 0 | 155.9 | 8.7 | - | passed 14, failed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/review-676/t9.py` | 10 | 0 | 0 | 0 | 152.7 | 11.9 | - | passed 10 | - | - | - |
| (no repo) | `python .../mut.py` | 1 | 0 | 0 | 0 | 150.7 | 150.7 | - | passed 1 | - | - | - |
| godot-xaml | `dotnet build` | 13 | 656 | 0 | 0 | 149.0 | 5.6 | 14.9 | passed 13 | --local 13 | - | - |
| private repo A | `blender 1` | 38 | 0 | 0 | 0 | 144.8 | 3.3 | - | passed 26, failed 12 | --local 38 | - | - |
| claude-config | `pwsh .../race.ps1` | 1 | 0 | 0 | 0 | 144.8 | 144.8 | - | log-failure 1 | --local 1 | - | - |
| towercab-3d | `bash .../encode.sh` | 2 | 0 | 0 | 0 | 139.9 | 70.0 | - | passed 2 | - | - | - |
| claude-config | `uv run python .tmp/routed/limits/limits2.py` | 1 | 0 | 0 | 0 | 139.7 | 139.7 | - | passed 1 | --local 1 | - | - |
| godot-xaml | `godot_v4.8-stable_mono_win64_console` | 5 | 0 | 0 | 0 | 136.7 | 22.6 | - | passed 5 | --local 5 | - | - |
| claude-config | `pwsh .../solo.ps1` | 1 | 0 | 0 | 0 | 136.1 | 136.1 | - | passed 1 | --local 1 | - | - |
| claude-config | `pwsh .../race5.ps1` | 1 | 0 | 0 | 0 | 135.2 | 135.2 | - | log-failure 1 | --local 1 | - | - |
| towercab-3d | `node .../drive-hold.mjs` | 1 | 0 | 0 | 0 | 133.9 | 133.9 | - | passed 1 | --local 1 | - | - |
| godot-pad-claim | `godot_console demo` | 3 | 0 | 0 | 0 | 130.2 | 44.1 | - | passed 3 | - | - | - |
| towercab-3d | `node .../profile-p.mjs` | 1 | 0 | 0 | 0 | 130.1 | 130.1 | - | passed 1 | --local 1 | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 128.0 | 128.0 | - | passed 1 | --local 1 | - | - |
| private repo A | scripts | 2 | 0 | 0 | 0 | 126.6 | 63.3 | - | passed 2 | --local 2 | - | - |
| zoa-reference-cli | `pwsh .../build.ps1` | 1 | 0 | 0 | 0 | 125.7 | 125.7 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/shots.py` | 1 | 0 | 0 | 0 | 122.8 | 122.8 | - | passed 1 | --local 1 | - | - |
| yaat | `uv run python tools/bug_bundle.py` | 1 | 0 | 0 | 0 | 121.9 | 121.9 | - | passed 1 | --local 1 | - | - |
| career-driver | `dotnet build` | 4 | 236 | 0 | 0 | 119.3 | 16.6 | 21.7 | passed 3, failed 1 | --local 4 | - | - |
| world-of-intrigue | `node .tmp/mocks/dark-missions/test/games.js` | 3 | 0 | 0 | 0 | 110.4 | 37.1 | - | passed 2, failed 1 | - | - | - |
| claude-config | `pwsh .../solo2.ps1` | 1 | 0 | 0 | 0 | 109.7 | 109.7 | - | passed 1 | --local 1 | - | - |
| career-driver | `pwsh -Command` | 5 | 0 | 0 | 0 | 108.4 | 3.3 | - | failed 4, passed 1 | - | - | - |
| zoa-reference-cli | `env` | 3 | 0 | 0 | 0 | 105.1 | 35.1 | - | passed 2, failed 1 | --local 3 | - | - |
| private repo C | `blender 3` | 5 | 0 | 0 | 0 | 104.6 | 14.4 | - | passed 5 | --local 5 | - | - |
| towercab-3d | `pwsh .tmp/routed/tb/broken.ps1` | 1 | 0 | 0 | 0 | 104.6 | 104.6 | - | passed 1 | - | full 1 | - |
| craft-tester | `prek run` | 2 | 1 | 0 | 0 | 104.1 | 52.0 | 44.9 | passed 2 | - | - | - |
| claude-config | `python .../fuzz.py` | 2 | 0 | 0 | 0 | 95.1 | 47.5 | - | passed 2 | --local 2 | - | - |
| gate | `bash .tmp/1358-rig/moves.sh` | 1 | 0 | 0 | 0 | 92.1 | 92.1 | - | passed 1 | --local 1 | - | - |
| zoa-reference-cli | `pwsh .../build2.ps1` | 2 | 0 | 0 | 0 | 86.3 | 43.2 | - | passed 2 | --local 2 | - | - |
| career-driver | `pwsh tools/scratch-stills.ps1` | 3 | 45 | 0 | 0 | 83.3 | 27.7 | 111.4 | passed 2, failed 1 | --local 3 | - | - |
| private repo B | `dotnet test` | 12 | 12 | 0 | 0 | 82.5 | 3.8 | 8.4 | passed 12 | --local 12 | - | - |
| towercab-3d | `bash .../fr.sh` | 1 | 0 | 0 | 0 | 81.5 | 81.5 | - | passed 1 | - | - | - |
| towercab-3d | `bash .../run1.sh` | 1 | 0 | 0 | 0 | 79.5 | 79.5 | - | passed 1 | --local 1 | - | - |
| godot-mcp | `dotnet publish` | 6 | 0 | 0 | 0 | 77.5 | 14.0 | - | passed 6 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/review-676/fresh.py` | 2 | 0 | 0 | 0 | 76.3 | 38.2 | - | passed 2 | - | - | - |
| towercab-3d | `node .../profile-m.mjs` | 1 | 0 | 0 | 0 | 75.7 | 75.7 | - | passed 1 | --local 1 | - | - |
| gate | `pwsh .tmp/fmt-real.ps1` | 1 | 0 | 0 | 0 | 69.4 | 69.4 | - | passed 1 | --local 1 | - | - |
| godot-xaml | `pwsh godot/export.ps1` | 2 | 11 | 0 | 0 | 68.8 | 34.4 | 75.3 | passed 2 | --local 2 | - | - |
| towercab-3d | `uv run python .../dash.py` | 2 | 0 | 0 | 0 | 63.5 | 31.7 | - | passed 2 | - | - | - |
| towercab-3d | `uv run python .../drawer.py` | 1 | 0 | 0 | 0 | 62.6 | 62.6 | - | passed 1 | --local 1 | - | - |
| private repo A | scripts | 1 | 0 | 0 | 0 | 62.2 | 62.2 | - | passed 1 | - | - | - |
| gate | `cargo doc` | 5 | 0 | 0 | 0 | 61.0 | 7.3 | - | passed 3, failed 2 | --local 1 | - | - |
| towercab-3d | `python .../cuts.py` | 1 | 0 | 0 | 0 | 60.6 | 60.6 | - | passed 1 | - | - | - |
| world-of-intrigue | `uv run python .tmp/woi1244/pace.py` | 2 | 0 | 0 | 0 | 60.3 | 30.2 | - | passed 2 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/rev-dash/tr.py` | 2 | 0 | 0 | 0 | 60.2 | 30.1 | - | passed 2 | - | - | - |
| craft-tester | `pnpm web` | 2 | 0 | 0 | 0 | 54.3 | 27.2 | - | failed 1, passed 1 | - | - | - |
| claude-config | `node .../driver.js` | 1 | 0 | 0 | 0 | 53.5 | 53.5 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../tr.py` | 5 | 0 | 0 | 0 | 52.9 | 11.2 | - | passed 5 | - | - | - |
| (no repo) | `dotnet publish` | 1 | 0 | 0 | 0 | 51.8 | 51.8 | - | passed 1 | - | - | - |
| claude-config | `uv run python .tmp/routed/growth/plant2.py` | 1 | 0 | 0 | 0 | 51.3 | 51.3 | - | passed 1 | --local 1 | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 51.1 | 51.1 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `pwsh .tmp/sim.ps1` | 1 | 0 | 0 | 0 | 50.2 | 50.2 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/meas.py` | 1 | 0 | 0 | 0 | 50.1 | 50.1 | - | passed 1 | - | - | - |
| career-driver | `uv run pytest` | 5 | 10 | 0 | 0 | 49.3 | 10.8 | 44.1 | passed 4, failed 1 | --local 2 | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 48.5 | 48.5 | - | passed 1 | --local 1 | - | - |
| claude-config | `uv run python .../compare_ports.py` | 1 | 0 | 0 | 0 | 47.1 | 47.1 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../probe1.py` | 1 | 0 | 0 | 0 | 46.6 | 46.6 | - | passed 1 | --local 1 | - | - |
| yaat-server | `dotnet csharpier` | 7 | 0 | 0 | 0 | 45.5 | 1.0 | - | passed 7 | - | - | - |
| world-of-intrigue | `uv run .../shoot.py` | 2 | 0 | 0 | 0 | 44.9 | 22.4 | - | passed 2 | - | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 44.3 | 44.3 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `dotnet csharpier` | 5 | 871 | 0 | 0 | 44.1 | 7.9 | 10.0 | passed 5 | - | parity 3, critical 3, busy 1, full 1, version 1 | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 43.9 | 43.9 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `bash .../fr2.sh` | 1 | 0 | 0 | 0 | 42.6 | 42.6 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .../fix.py` | 1 | 0 | 0 | 0 | 42.3 | 42.3 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/ksjc-probe/look.py` | 2 | 0 | 0 | 0 | 41.4 | 20.7 | - | failed 1, passed 1 | --local 2 | - | - |
| gate | `cargo clippy` | 2 | 684 | 0 | 0 | 40.9 | 20.4 | 21.6 | passed 2 | - | unreachable 2 | - |
| gate | `bash .tmp/push.sh` | 2 | 0 | 0 | 0 | 40.4 | 20.2 | - | passed 2 | --local 2 | - | - |
| godot-mcp | `dotnet format` | 2 | 30 | 0 | 0 | 40.3 | 20.2 | 18.4 | passed 2 | - | unreachable 2 | - |
| towercab-3d | `uv run python .../probe3.py` | 1 | 0 | 0 | 0 | 38.9 | 38.9 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/sec.py` | 1 | 0 | 0 | 0 | 38.9 | 38.9 | - | passed 1 | - | - | - |
| world-of-intrigue | `pwsh .tmp/timing.ps1` | 1 | 0 | 0 | 0 | 37.8 | 37.8 | - | passed 1 | - | - | - |
| world-of-intrigue | `uv run .tmp/mocks/dark-missions/test/clicks.py` | 3 | 0 | 0 | 0 | 37.6 | 12.7 | - | passed 3 | - | - | - |
| zoa-reference-cli | `uv run pytest` | 1 | 47 | 0 | 0 | 37.1 | 37.1 | 38.2 | passed 1 | --local 1 | - | - |
| godot-xaml | `godot_console` | 1 | 0 | 0 | 0 | 33.1 | 33.1 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/rev-dash/fix.py` | 3 | 0 | 0 | 0 | 32.8 | 8.6 | - | passed 3 | - | - | - |
| private repo C | scripts | 2 | 0 | 0 | 0 | 32.2 | 16.1 | - | passed 2 | --local 2 | - | - |
| towercab-3d | `bash .../fr3.sh` | 1 | 0 | 0 | 0 | 31.2 | 31.2 | - | passed 1 | - | - | - |
| world-of-intrigue | `pwsh .tmp/timing2.ps1` | 1 | 0 | 0 | 0 | 31.2 | 31.2 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/plan.py` | 1 | 0 | 0 | 0 | 30.8 | 30.8 | - | passed 1 | - | - | - |
| towercab-3d | `bash .../fr4.sh` | 1 | 0 | 0 | 0 | 30.1 | 30.1 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../a2.py` | 1 | 0 | 0 | 0 | 29.9 | 29.9 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `dotnet run` | 1 | 85 | 0 | 0 | 29.7 | 29.7 | 40.9 | failed 1 | - | busy 1 | - |
| godot-xaml | `pwsh tools/pack-release.ps1` | 2 | 1 | 0 | 0 | 27.4 | 13.7 | 13.7 | passed 2 | - | - | - |
| towercab-3d | `uv run python .../mem.py` | 1 | 0 | 0 | 0 | 27.1 | 27.1 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `dotnet msbuild` | 3 | 0 | 0 | 0 | 27.0 | 4.2 | - | passed 2, failed 1 | --local 3 | - | - |
| world-of-intrigue | `uv run .tmp/mocks/dark-missions/test/shots.py` | 5 | 0 | 0 | 0 | 26.7 | 5.6 | - | passed 5 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/dash.py` | 2 | 0 | 0 | 0 | 26.5 | 13.2 | - | passed 2 | --local 2 | - | - |
| godot-xaml | `pwsh tools/publish-server.ps1` | 1 | 2 | 0 | 0 | 26.1 | 26.1 | 61.3 | passed 1 | - | - | - |
| towercab-3d | `uv run python .../a7.py` | 1 | 0 | 0 | 0 | 25.4 | 25.4 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/ov.py` | 2 | 0 | 0 | 0 | 24.8 | 12.4 | - | passed 2 | - | - | - |
| towercab-3d | `uv run python .../ept.py` | 1 | 0 | 0 | 0 | 24.0 | 24.0 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .../fr.py` | 1 | 0 | 0 | 0 | 23.4 | 23.4 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/klax-dump/dump.py` | 1 | 0 | 0 | 0 | 21.9 | 21.9 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `node .tmp/routed/measure/measure.mjs` | 1 | 3 | 0 | 0 | 21.7 | 21.7 | 867.7 | passed 1 | --local 1 | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 21.0 | 21.0 | - | passed 1 | --local 1 | - | - |
| (no repo) | `dotnet run` | 2 | 0 | 0 | 0 | 20.8 | 10.4 | - | passed 2 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/probe/p1.py` | 1 | 0 | 0 | 0 | 20.8 | 20.8 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../a3.py` | 1 | 0 | 0 | 0 | 20.7 | 20.7 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `uv run python .tmp/woi1529/why.py` | 1 | 0 | 0 | 0 | 20.4 | 20.4 | - | passed 1 | --local 1 | - | - |
| private repo C | scripts | 2 | 0 | 0 | 0 | 19.7 | 9.9 | - | passed 2 | --local 2 | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/naip.py` | 1 | 0 | 0 | 0 | 18.5 | 18.5 | - | passed 1 | - | - | - |
| towercab-3d | `pnpm tsc` | 2 | 0 | 0 | 0 | 18.3 | 9.2 | - | failed 1, passed 1 | - | - | - |
| gate | `rig1358 setup` | 1 | 0 | 0 | 0 | 17.5 | 17.5 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/slit.py` | 3 | 0 | 0 | 0 | 17.1 | 7.5 | - | passed 2, failed 1 | --local 3 | - | - |
| towercab-3d | `node .../check.mjs` | 1 | 0 | 0 | 0 | 16.5 | 16.5 | - | passed 1 | --local 1 | - | - |
| claude-config | `cargo test` | 2 | 0 | 0 | 0 | 15.2 | 7.6 | - | passed 2 | --local 2 | - | - |
| towercab-3d | `uv run python .../a5.py` | 1 | 0 | 0 | 0 | 14.9 | 14.9 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/dash_old.py` | 1 | 0 | 0 | 0 | 13.1 | 13.1 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/review-676/dash.py` | 3 | 0 | 0 | 0 | 12.1 | 4.3 | - | passed 3 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/t1r2/scan3.py` | 1 | 0 | 0 | 0 | 11.9 | 11.9 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../ex.py` | 1 | 0 | 0 | 0 | 11.0 | 11.0 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/num.py` | 1 | 0 | 0 | 0 | 10.4 | 10.4 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/num3.py` | 1 | 0 | 0 | 0 | 10.1 | 10.1 | - | passed 1 | - | - | - |
| world-of-intrigue | `prek run` | 2 | 0 | 0 | 0 | 9.7 | 4.9 | - | passed 2 | - | - | - |
| godot-xaml | `pwsh .../pack-release.ps1` | 1 | 0 | 0 | 0 | 9.4 | 9.4 | - | passed 1 | --local 1 | - | - |
| free-space-watcher | `dotnet build` | 1 | 0 | 0 | 0 | 9.2 | 9.2 | - | failed 1 | --local 1 | - | - |
| private repo A | `godot_v4.8-stable_mono_win64_console client` | 2 | 0 | 0 | 0 | 9.1 | 4.6 | - | passed 2 | - | - | - |
| godot-xaml | `bash .../golden.sh` | 1 | 0 | 0 | 0 | 9.1 | 9.1 | - | failed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/letters.py` | 2 | 0 | 0 | 0 | 9.0 | 4.5 | - | passed 2 | --local 2 | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/sun2.py` | 1 | 0 | 0 | 0 | 8.9 | 8.9 | - | passed 1 | --local 1 | - | - |
| free-space-watcher | `dotnet format` | 1 | 0 | 0 | 0 | 8.4 | 8.4 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/lens.py` | 1 | 0 | 0 | 0 | 8.3 | 8.3 | - | passed 1 | --local 1 | - | - |
| private repo B | `dotnet build` | 1 | 0 | 0 | 0 | 8.0 | 8.0 | - | passed 1 | - | - | - |
| private repo D | `dotnet format` | 1 | 0 | 0 | 0 | 7.8 | 7.8 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/explore.py` | 3 | 0 | 0 | 0 | 7.7 | 0.4 | - | failed 2, passed 1 | --local 3 | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/lens3.py` | 1 | 0 | 0 | 0 | 7.7 | 7.7 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/ksjc-probe/left.py` | 1 | 0 | 0 | 0 | 7.6 | 7.6 | - | passed 1 | --local 1 | - | - |
| private repo B | `dotnet format` | 1 | 0 | 0 | 0 | 7.2 | 7.2 | - | failed 1 | - | - | - |
| towercab-3d | `uv run python .../probe2.py` | 1 | 0 | 0 | 0 | 6.9 | 6.9 | - | passed 1 | --local 1 | - | - |
| gate | `cargo fmt` | 2 | 2 | 0 | 0 | 6.7 | 3.3 | 14.6 | passed 2 | - | - | - |
| towercab-3d | `uv run python .../a8.py` | 1 | 0 | 0 | 0 | 6.7 | 6.7 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `pnpm vite` | 1 | 0 | 0 | 0 | 6.3 | 6.3 | - | passed 1 | - | - | - |
| yaat | `yaat.sim.tests` | 1 | 0 | 0 | 0 | 6.0 | 6.0 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../a4.py` | 1 | 0 | 0 | 0 | 5.9 | 5.9 | - | passed 1 | --local 1 | - | - |
| rustling-tulip | `cargo fmt` | 1 | 0 | 0 | 0 | 5.6 | 5.6 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .../probe4.py` | 1 | 0 | 0 | 0 | 5.6 | 5.6 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/rev-dash/where.py` | 2 | 0 | 0 | 0 | 5.6 | 2.8 | - | passed 2 | - | - | - |
| godot-mcp | `pwsh .../install.ps1` | 1 | 0 | 0 | 0 | 5.2 | 5.2 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/review-676/spot.py` | 3 | 0 | 0 | 0 | 5.2 | 1.7 | - | passed 3 | - | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 5.1 | 5.1 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../run.py` | 1 | 0 | 0 | 0 | 5.1 | 5.1 | - | passed 1 | --local 1 | - | - |
| yaat | `uv run pytest` | 2 | 0 | 0 | 0 | 5.1 | 2.5 | - | failed 1, passed 1 | - | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 5.0 | 5.0 | - | passed 1 | --local 1 | - | - |
| private repo A | its test binary | 2 | 0 | 0 | 0 | 4.8 | 2.4 | - | passed 2 | - | - | - |
| godot-mcp | `git push` | 1 | 0 | 0 | 0 | 4.8 | 4.8 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/sun.py` | 1 | 0 | 0 | 0 | 4.8 | 4.8 | - | passed 1 | --local 1 | - | - |
| gate | `git push` | 1 | 0 | 0 | 0 | 4.7 | 4.7 | - | passed 1 | - | - | - |
| (no repo) | `bash -c` | 1 | 0 | 0 | 0 | 4.6 | 4.6 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/num2.py` | 1 | 0 | 0 | 0 | 4.6 | 4.6 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/looks.py` | 1 | 0 | 0 | 0 | 4.6 | 4.6 | - | passed 1 | --local 1 | - | - |
| private repo D | `dotnet build` | 1 | 0 | 0 | 0 | 4.3 | 4.3 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .../a.py` | 3 | 0 | 0 | 0 | 4.3 | 1.4 | - | passed 3 | --local 3 | - | - |
| world-of-intrigue | `uv run .../mock_shot.py` | 3 | 0 | 0 | 0 | 4.1 | 1.4 | - | passed 3 | - | - | - |
| world-of-intrigue | `node .tmp/mocks/dark-missions/test/more.js` | 1 | 0 | 0 | 0 | 4.0 | 4.0 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/td2.py` | 1 | 0 | 0 | 0 | 3.9 | 3.9 | - | passed 1 | --local 1 | - | - |
| private repo A | `dotnet godot-xaml` | 5 | 0 | 0 | 0 | 3.7 | 0.8 | - | passed 5 | - | - | - |
| towercab-3d | `python .../ept.py` | 1 | 0 | 0 | 0 | 3.7 | 3.7 | - | passed 1 | - | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 3.3 | 3.3 | - | passed 1 | - | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 3.3 | 3.3 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../a6.py` | 1 | 0 | 0 | 0 | 3.2 | 3.2 | - | passed 1 | --local 1 | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 3.0 | 3.0 | - | failed 1 | - | - | - |
| godot-mcp | `dotnet csharpier` | 2 | 29 | 0 | 0 | 2.9 | 1.5 | 4.8 | passed 2 | - | unreachable 2 | - |
| towercab-3d | `uv run python .tmp/dossier/tb/fin.py` | 1 | 0 | 0 | 0 | 2.9 | 2.9 | - | passed 1 | - | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 2.8 | 2.8 | - | passed 1 | --local 1 | - | - |
| godot-xaml | `dotnet csharpier` | 2 | 1 | 0 | 0 | 2.5 | 1.2 | 5.5 | passed 2 | --local 2 | - | - |
| towercab-3d | `uv run python .tmp/routed/review-676/trace.py` | 1 | 0 | 0 | 0 | 2.5 | 2.5 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/look/look.py` | 2 | 0 | 0 | 0 | 2.4 | 1.2 | - | failed 1, passed 1 | --local 2 | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/col.py` | 1 | 0 | 0 | 0 | 2.3 | 2.3 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/klax-look/look.py` | 1 | 0 | 0 | 0 | 2.2 | 2.2 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/lens2.py` | 1 | 0 | 0 | 0 | 2.2 | 2.2 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `dotnet godot-xaml` | 2 | 0 | 0 | 0 | 2.2 | 1.1 | - | passed 2 | - | - | - |
| career-driver | `dotnet` | 1 | 0 | 0 | 0 | 2.1 | 2.1 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/fin2.py` | 1 | 0 | 0 | 0 | 1.5 | 1.5 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/look/crop.py` | 1 | 0 | 0 | 0 | 1.5 | 1.5 | - | passed 1 | --local 1 | - | - |
| gate | `git` | 2 | 0 | 0 | 0 | 1.4 | 0.7 | - | passed 2 | - | - | - |
| private repo C | scripts | 2 | 16 | 0 | 0 | 1.3 | 0.6 | 59.9 | failed 2 | - | - | - |
| towercab-3d | `uv run python .../c.py` | 1 | 0 | 0 | 0 | 1.3 | 1.3 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/room.py` | 1 | 0 | 0 | 0 | 1.3 | 1.3 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `node scripts/shipping/build/check.js` | 1 | 0 | 0 | 0 | 1.2 | 1.2 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/chk2.py` | 1 | 0 | 0 | 0 | 1.2 | 1.2 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/stile.py` | 1 | 0 | 0 | 0 | 1.1 | 1.1 | - | passed 1 | --local 1 | - | - |
| world-of-intrigue | `git` | 3 | 0 | 0 | 0 | 1.1 | 0.3 | - | passed 3 | - | - | - |
| towercab-3d | `uv run python .../e.py` | 1 | 0 | 0 | 0 | 0.8 | 0.8 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../n.py` | 1 | 0 | 0 | 0 | 0.8 | 0.8 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/dossier/tb/fin3.py` | 1 | 0 | 0 | 0 | 0.8 | 0.8 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/skymeasure/s5.py` | 2 | 0 | 0 | 0 | 0.8 | 0.4 | - | passed 2 | --local 2 | - | - |
| towercab-3d | `uv run python .../b.py` | 1 | 0 | 0 | 0 | 0.7 | 0.7 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .../g.py` | 1 | 0 | 0 | 0 | 0.7 | 0.7 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/px.py` | 1 | 0 | 0 | 0 | 0.7 | 0.7 | - | passed 1 | --local 1 | - | - |
| private repo C | scripts | 1 | 0 | 0 | 0 | 0.5 | 0.5 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/shelf.py` | 1 | 0 | 0 | 0 | 0.5 | 0.5 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/turned.py` | 1 | 0 | 0 | 0 | 0.5 | 0.5 | - | passed 1 | --local 1 | - | - |
| private repo A | `dotnet tool` | 2 | 0 | 0 | 0 | 0.4 | 0.2 | - | passed 2 | - | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/lip.py` | 1 | 0 | 0 | 0 | 0.4 | 0.4 | - | passed 1 | --local 1 | - | - |
| towercab-3d | `uv run python .tmp/routed/explore/towerdiff.py` | 1 | 0 | 0 | 0 | 0.4 | 0.4 | - | passed 1 | --local 1 | - | - |
| gate | `pwsh -Command` | 1 | 0 | 0 | 0 | 0.3 | 0.3 | - | passed 1 | - | - | - |
| towercab-3d | `uv run python .../f.py` | 1 | 0 | 0 | 0 | 0.3 | 0.3 | - | passed 1 | --local 1 | - | - |
| craft-tester | `uv run pytest` | 1 | 4 | 0 | 0 | 0.2 | 0.2 | 32.2 | failed 1 | - | - | - |
| zoa-reference-cli | `uv sync` | 3 | 0 | 0 | 0 | 0.1 | 0.0 | - | passed 3 | --local 3 | - | - |
| (gone) | `dotnet build` | 0 | 2 | 0 | 0 | 0 | - | 15.6 | - | - | - | - |
| (gone) | `dotnet test` | 0 | 2 | 0 | 0 | 0 | - | 67.1 | - | - | - | - |
| private repo A | `dotnet csharpier` | 1 | 365 | 0 | 0 | 0 | - | 5.5 | unknown 1 | - | version 2, critical 2, full 1 | - |
| private repo A | `dotnet format` | 0 | 292 | 0 | 0 | 0 | - | 18.2 | - | - | critical 1 | - |
| private repo A | scripts | 0 | 5 | 0 | 0 | 0 | - | 17.9 | - | - | - | - |
| private repo A | scripts | 0 | 52 | 0 | 0 | 0 | - | 14.1 | - | - | - | - |
| career-driver | `dotnet csharpier` | 0 | 99 | 0 | 0 | 0 | - | 9.6 | - | - | - | - |
| career-driver | `dotnet format` | 0 | 194 | 0 | 0 | 0 | - | 29.6 | - | - | - | - |
| career-driver | `dotnet test` | 0 | 52 | 0 | 0 | 0 | - | 11.8 | - | - | - | - |
| career-driver | `pwsh tools/godot-template/Build-GodotTemplate.ps1` | 0 | 3 | 0 | 0 | 0 | - | 274.2 | - | - | - | - |
| career-driver | `pwsh tools/shared/blender/blender-job.ps1` | 0 | 10 | 0 | 0 | 0 | - | 22.0 | - | - | - | - |
| city-life | `dotnet build` | 0 | 1 | 0 | 0 | 0 | - | 10.2 | - | - | - | - |
| city-life | `dotnet format` | 0 | 1 | 0 | 0 | 0 | - | 86.9 | - | - | - | - |
| city-life | `dotnet test` | 0 | 2 | 0 | 0 | 0 | - | 140.9 | - | - | - | - |
| claude-config | `pwsh hooks/test-batch-and-state-hooks.ps1` | 0 | 1 | 0 | 0 | 0 | - | 47.2 | - | - | - | - |
| claude-config | `pwsh hooks/test-claude-tmp-janitor.ps1` | 0 | 2 | 0 | 0 | 0 | - | 11.6 | - | - | - | - |
| claude-config | `pwsh hooks/test-coordination.ps1` | 0 | 1 | 0 | 0 | 0 | - | 247.8 | - | - | - | - |
| claude-config | `pwsh hooks/test-ext-notes.ps1` | 0 | 1 | 0 | 0 | 0 | - | 27.6 | - | - | - | - |
| claude-config | `pwsh hooks/test-friction-subagent-stop.ps1` | 0 | 1 | 0 | 0 | 0 | - | 10.5 | - | - | - | - |
| claude-config | `pwsh hooks/test-gate-reminder.ps1` | 0 | 1 | 0 | 0 | 0 | - | 47.9 | - | - | - | - |
| claude-config | `pwsh hooks/test-guard-fable-budget.ps1` | 0 | 1 | 0 | 0 | 0 | - | 32.2 | - | - | - | - |
| claude-config | `pwsh hooks/test-hook-output-encoding.ps1` | 0 | 1 | 0 | 0 | 0 | - | 18.9 | - | - | - | - |
| claude-config | `pwsh hooks/test-permission-wait.ps1` | 0 | 1 | 0 | 0 | 0 | - | 27.8 | - | - | - | - |
| claude-config | `pwsh hooks/test-postcommit-mock-three-push.ps1` | 0 | 1 | 0 | 0 | 0 | - | 59.0 | - | - | - | - |
| claude-config | `pwsh hooks/test-precommit-no-secrets.ps1` | 0 | 1 | 0 | 0 | 0 | - | 52.4 | - | - | - | - |
| claude-config | `pwsh hooks/test-precommit-psscriptanalyzer.ps1` | 0 | 1 | 0 | 0 | 0 | - | 20.3 | - | - | - | - |
| claude-config | `pwsh hooks/test-retro-session-start.ps1` | 0 | 1 | 0 | 0 | 0 | - | 12.6 | - | - | - | - |
| claude-config | `pwsh hooks/test-skill-router.ps1` | 0 | 1 | 0 | 0 | 0 | - | 14.0 | - | - | - | - |
| claude-config | `pwsh hooks/test-warn-bare-issue-id.ps1` | 0 | 2 | 0 | 0 | 0 | - | 13.3 | - | - | - | - |
| claude-config | `pwsh skills/harness-retro/scripts/test-Install-ExtractTask.ps1` | 0 | 1 | 0 | 0 | 0 | - | 7.9 | - | - | - | - |
| claude-config | `pwsh skills/harness-retro/scripts/test-Run-Extract.ps1` | 0 | 1 | 0 | 0 | 0 | - | 44.3 | - | - | - | - |
| claude-config | `pwsh skills/language-conventions/csharp/tests/test-dotnet-format-wrapper.ps1` | 0 | 1 | 0 | 0 | 0 | - | 27.5 | - | - | - | - |
| claude-config | `pwsh test-statusline.ps1` | 0 | 2 | 0 | 0 | 0 | - | 42.2 | - | - | - | - |
| claude-config | `pwsh tools/acl-lockdown/test-verify.ps1` | 0 | 1 | 0 | 0 | 0 | - | 8.4 | - | - | - | - |
| claude-config | `pwsh tools/agent-mail/test-guard-check.ps1` | 0 | 1 | 0 | 0 | 0 | - | 9.4 | - | - | - | - |
| claude-config | `pwsh tools/agent-mail/test-guard-launcher.ps1` | 0 | 1 | 0 | 0 | 0 | - | 7.8 | - | - | - | - |
| claude-config | `pwsh tools/agent-mail/test-register-task.ps1` | 0 | 1 | 0 | 0 | 0 | - | 9.2 | - | - | - | - |
| claude-config | `pwsh tools/agent-mail/test-restart.ps1` | 0 | 1 | 0 | 0 | 0 | - | 23.3 | - | - | - | - |
| claude-config | `pwsh tools/agent-mail/test-retire-stale.ps1` | 0 | 1 | 0 | 0 | 0 | - | 98.0 | - | - | - | - |
| claude-config | `pwsh tools/agent-mail/test-serve.ps1` | 0 | 1 | 0 | 0 | 0 | - | 7.9 | - | - | - | - |
| claude-config | `pwsh tools/build-box/image/test-drill.ps1` | 0 | 1 | 0 | 0 | 0 | - | 6.6 | - | - | - | - |
| claude-config | `pwsh tools/build-box/image/test-image-drill.ps1` | 0 | 1 | 0 | 0 | 0 | - | 10.6 | - | - | - | - |
| claude-config | `pwsh tools/build-box/image/test-image.ps1` | 0 | 1 | 0 | 0 | 0 | - | 21.0 | - | - | - | - |
| claude-config | `pwsh tools/build-box/image/test-restore.ps1` | 0 | 1 | 0 | 0 | 0 | - | 19.2 | - | - | - | - |
| claude-config | `pwsh tools/build-box/image/test-restored-box.ps1` | 0 | 1 | 0 | 0 | 0 | - | 18.9 | - | - | - | - |
| claude-config | `pwsh tools/build-box/image/test-winpe-share.ps1` | 0 | 1 | 0 | 0 | 0 | - | 26.3 | - | - | - | - |
| claude-config | `pwsh tools/build-box/test-desktop-mcp.ps1` | 0 | 1 | 0 | 0 | 0 | - | 26.5 | - | - | - | - |
| claude-config | `pwsh tools/build-box/test-gl-probe.ps1` | 0 | 1 | 0 | 0 | 0 | - | 14.6 | - | - | - | - |
| claude-config | `pwsh tools/build-box/test-install-toolchains.ps1` | 0 | 1 | 0 | 0 | 0 | - | 105.7 | - | - | - | - |
| claude-config | `pwsh tools/cleanup/test-cleanup.ps1` | 0 | 1 | 0 | 0 | 0 | - | 30.8 | - | - | - | - |
| claude-config | `pwsh tools/gate/test-gate-forwarder.ps1` | 0 | 1 | 0 | 0 | 0 | - | 19.5 | - | - | - | - |
| claude-config | `pwsh tools/inbox/test-inbox.ps1` | 0 | 1 | 0 | 0 | 0 | - | 57.7 | - | - | - | - |
| claude-config | `pwsh tools/linear/pace-task/test-register-pace-task.ps1` | 0 | 1 | 0 | 0 | 0 | - | 7.0 | - | - | - | - |
| claude-config | `pwsh tools/sccache-server/test-sccache-server.ps1` | 0 | 1 | 0 | 0 | 0 | - | 8.7 | - | - | - | - |
| claude-config | `pwsh tools/suspend-rig/test-suspend-rig.ps1` | 0 | 1 | 0 | 0 | 0 | - | 124.6 | - | - | - | - |
| claude-config | `pwsh tools/test-clean-builds.ps1` | 0 | 4 | 0 | 0 | 0 | - | 211.5 | - | - | - | - |
| claude-config | `pwsh tools/test-sync-launchers.ps1` | 0 | 1 | 0 | 0 | 0 | - | 12.7 | - | - | - | - |
| claude-config | `pwsh tools/test-vhdx-compact.ps1` | 0 | 1 | 0 | 0 | 0 | - | 10.8 | - | - | - | - |
| claude-config | `pwsh tools/unlisted/test-unlisted.ps1` | 0 | 1 | 0 | 0 | 0 | - | 6.2 | - | - | - | - |
| claude-config | `uv run python .tmp/routed/growth/probe.py` | 0 | 1 | 0 | 0 | 0 | - | 5.1 | - | - | - | - |
| delve-the-dungeon | `dotnet build` | 0 | 1 | 0 | 0 | 0 | - | 61.1 | - | - | - | - |
| dnd | `uv run pytest` | 0 | 1 | 0 | 0 | 0 | - | 85.0 | - | - | - | - |
| private repo C | scripts | 0 | 19 | 0 | 0 | 0 | - | 113.1 | - | - | - | - |
| gate | `bash tools/builder/test-install-macos.sh` | 0 | 4 | 0 | 0 | 0 | - | 657.9 | - | - | - | - |
| godot-mcp | `pwsh run.ps1` | 0 | 32 | 0 | 0 | 0 | - | 223.0 | - | - | - | - |
| godot-mcp | `uv run pytest` | 0 | 11 | 0 | 0 | 0 | - | 41.1 | - | - | - | - |
| godot-pad-claim | `dotnet build` | 0 | 9 | 0 | 0 | 0 | - | 16.7 | - | - | - | - |
| godot-pad-claim | `dotnet csharpier` | 0 | 2 | 0 | 0 | 0 | - | 10.7 | - | - | - | - |
| godot-pad-claim | `dotnet format` | 0 | 5 | 0 | 0 | 0 | - | 20.1 | - | - | - | - |
| godot-pad-claim | `dotnet test` | 0 | 3 | 0 | 0 | 0 | - | 7.5 | - | - | - | - |
| godot-xaml | `dotnet format` | 0 | 1 | 0 | 0 | 0 | - | 18.1 | - | - | - | - |
| godot-xaml | `pwsh godot/checks.ps1` | 0 | 18 | 0 | 0 | 0 | - | 41.3 | - | - | - | - |
| godot-xaml | `pwsh godot/editor-checks.ps1` | 0 | 94 | 0 | 0 | 0 | - | 84.3 | - | - | - | - |
| godot-xaml | `pwsh godot/test-compare-project.ps1` | 0 | 3 | 0 | 0 | 0 | - | 71.9 | - | - | - | - |
| gpui | `cargo check` | 0 | 5 | 0 | 0 | 0 | - | 14.1 | - | - | - | - |
| gpui | `cargo nextest` | 0 | 4 | 0 | 0 | 0 | - | 146.9 | - | - | - | - |
| in-the-sky | `dotnet build` | 0 | 1 | 0 | 0 | 0 | - | 13.8 | - | - | - | - |
| in-the-sky | `dotnet format` | 0 | 1 | 0 | 0 | 0 | - | 21.8 | - | - | - | - |
| in-the-sky-ops | `dotnet format` | 0 | 1 | 0 | 0 | 0 | - | 22.7 | - | - | - | - |
| opening-hand | `dotnet build` | 0 | 1 | 0 | 0 | 0 | - | 22.3 | - | - | - | - |
| opening-hand | `dotnet format` | 0 | 1 | 0 | 0 | 0 | - | 71.6 | - | - | - | - |
| rustling-tulip | `cargo check` | 0 | 9 | 0 | 0 | 0 | - | 27.5 | - | - | - | - |
| rustling-tulip | `cargo run` | 3 | 332 | 0 | 0 | 0 | - | 16.9 | unknown 3 | - | version 3 | - |
| rustling-tulip | `pwsh .../rt.ps1` | 0 | 21 | 0 | 0 | 0 | - | 700.7 | - | - | - | - |
| rustling-tulip | `pwsh tools/installer/pack-macos.ps1` | 0 | 5 | 0 | 0 | 0 | - | 423.1 | - | - | - | - |
| rustling-tulip | `pwsh tools/ios/sim-notify.ps1` | 0 | 45 | 0 | 0 | 0 | - | 68.4 | - | - | - | - |
| rustling-tulip | `pwsh tools/ios/sim-open.ps1` | 0 | 1 | 0 | 0 | 0 | - | 81.9 | - | - | - | - |
| rustling-tulip | `pwsh tools/ios/sim-run.ps1` | 0 | 2 | 0 | 0 | 0 | - | 149.8 | - | - | - | - |
| rustling-tulip | `pwsh tools/ios/sim-share.ps1` | 0 | 1 | 0 | 0 | 0 | - | 114.0 | - | - | - | - |
| rustling-tulip | `pwsh tools/ios/testflight.ps1` | 0 | 6 | 0 | 0 | 0 | - | 388.7 | - | - | - | - |
| towercab-3d | `cargo clippy` | 0 | 119 | 0 | 0 | 0 | - | 29.7 | - | - | - | - |
| towercab-3d | `node .tmp/routed/clouds/drive.mjs` | 0 | 18 | 0 | 0 | 0 | - | 257.6 | - | - | - | - |
| towercab-3d | `node .tmp/routed/garage/run.mjs` | 0 | 2 | 0 | 0 | 0 | - | 212.8 | - | - | - | - |
| towercab-3d | `node .tmp/routed/gate-gpu/gpu.mjs` | 0 | 1 | 0 | 0 | 0 | - | 15.2 | - | - | - | - |
| towercab-3d | `node .tmp/routed/gate-trial/probe.mjs` | 0 | 1 | 0 | 0 | 0 | - | 11.2 | - | - | - | - |
| towercab-3d | `node .tmp/routed/ion-check/check.mjs` | 0 | 4 | 0 | 0 | 0 | - | 6.3 | - | - | - | - |
| towercab-3d | `node .tmp/routed/kmryt/run.mjs` | 0 | 2 | 0 | 0 | 0 | - | 198.1 | - | - | - | - |
| towercab-3d | `node .tmp/routed/ksjca/run.mjs` | 0 | 3 | 0 | 0 | 0 | - | 125.2 | - | - | - | - |
| towercab-3d | `node .tmp/routed/look/look.mjs` | 0 | 39 | 0 | 0 | 0 | - | 62.4 | - | - | - | - |
| towercab-3d | `node .tmp/routed/look/run.mjs` | 0 | 1 | 0 | 0 | 0 | - | 164.5 | - | - | - | - |
| towercab-3d | `node .tmp/routed/plans/keep.mjs` | 0 | 1 | 0 | 0 | 0 | - | 494.5 | - | - | - | - |
| towercab-3d | `node .tmp/routed/run.mjs` | 0 | 4 | 0 | 0 | 0 | - | 167.0 | - | - | - | - |
| towercab-3d | `node .tmp/routed/sb-setup/run.mjs` | 0 | 1 | 0 | 0 | 0 | - | 33.1 | - | - | - | - |
| towercab-3d | `node .tmp/routed/splash-clips/record.mjs` | 0 | 1 | 0 | 0 | 0 | - | 1207.5 | - | - | - | - |
| towercab-3d | `node .tmp/routed/splash-turn/record.mjs` | 0 | 1 | 0 | 0 | 0 | - | 454.8 | - | - | - | - |
| towercab-3d | `node .tmp/routed/t740/diag.mjs` | 0 | 3 | 0 | 0 | 0 | - | 122.2 | - | - | - | - |
| towercab-3d | `node .tmp/routed/ta/run.mjs` | 0 | 2 | 0 | 0 | 0 | - | 230.3 | - | - | - | - |
| towercab-3d | `node .tmp/routed/tc3d-334/setup.mjs` | 0 | 1 | 0 | 0 | 0 | - | 45.0 | - | - | - | - |
| towercab-3d | `node .tmp/routed/tc3d-335/clean.mjs` | 0 | 1 | 0 | 0 | 0 | - | 32.9 | - | - | - | - |
| towercab-3d | `node .tmp/routed/tc3d-335/drive.mjs` | 0 | 10 | 0 | 0 | 0 | - | 70.5 | - | - | - | - |
| towercab-3d | `node .tmp/routed/tc3d-622/run3.mjs` | 0 | 2 | 0 | 0 | 0 | - | 173.8 | - | - | - | - |
| towercab-3d | `pnpm biome` | 0 | 2 | 0 | 0 | 0 | - | 11.0 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/g2/stills.ps1` | 0 | 7 | 0 | 0 | 0 | - | 246.6 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/kapcapp/run.ps1` | 0 | 2 | 0 | 0 | 0 | - | 198.9 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/krno/run.ps1` | 0 | 1 | 0 | 0 | 0 | - | 391.6 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/krno/run2.ps1` | 0 | 1 | 0 | 0 | 0 | - | 84.1 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/mac/run.ps1` | 0 | 1 | 0 | 0 | 0 | - | 156.4 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/pnpm/install.ps1` | 0 | 1 | 0 | 0 | 0 | - | 33.4 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/stsbrief/run.ps1` | 0 | 1 | 0 | 0 | 0 | - | 173.9 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/t680/run.ps1` | 0 | 3 | 0 | 0 | 0 | - | 98.2 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/tb/run.ps1` | 0 | 7 | 0 | 0 | 0 | - | 125.0 | - | - | - | - |
| towercab-3d | `pwsh .tmp/routed/tb/stills.ps1` | 0 | 5 | 0 | 0 | 0 | - | 329.4 | - | - | - | - |
| towercab-3d | `pwsh scripts/shipping/build/macos/pack-macos.ps1` | 0 | 6 | 0 | 0 | 0 | - | 192.2 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/cut/cut.py` | 0 | 1 | 0 | 0 | 0 | - | 46.2 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/cut/lidar.py` | 0 | 1 | 0 | 0 | 0 | - | 34.9 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/cut/naip.py` | 0 | 2 | 0 | 0 | 0 | - | 31.2 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/dash/eyes.py` | 0 | 2 | 0 | 0 | 0 | - | 41.1 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/dash/run.py` | 0 | 6 | 0 | 0 | 0 | - | 26.8 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/fix1/pred.py` | 0 | 5 | 0 | 0 | 0 | - | 36.4 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/hangar/cut.py` | 0 | 2 | 0 | 0 | 0 | - | 19.7 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/hangar/naip.py` | 0 | 2 | 0 | 0 | 0 | - | 19.6 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kapc/cut.py` | 0 | 1 | 0 | 0 | 0 | - | 46.9 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kapc/cut2.py` | 0 | 1 | 0 | 0 | 0 | - | 70.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kapc/naip.py` | 0 | 1 | 0 | 0 | 0 | - | 44.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kmry-cut/lid.py` | 0 | 1 | 0 | 0 | 0 | - | 73.9 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kmry-cut/naip.py` | 0 | 1 | 0 | 0 | 0 | - | 62.2 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kmry-cut/naip_e.py` | 0 | 1 | 0 | 0 | 0 | - | 9.4 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kmry-cut/s2.py` | 0 | 1 | 0 | 0 | 0 | - | 37.4 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/kmry-tower/run.py` | 0 | 1 | 0 | 0 | 0 | - | 13.1 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/a.py` | 0 | 1 | 0 | 0 | 0 | - | 25.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/b.py` | 0 | 2 | 0 | 0 | 0 | - | 8.2 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/base.py` | 0 | 1 | 0 | 0 | 0 | - | 6.8 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/c.py` | 0 | 1 | 0 | 0 | 0 | - | 4.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/cut.py` | 0 | 1 | 0 | 0 | 0 | - | 42.4 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/cut23.py` | 0 | 3 | 0 | 0 | 0 | - | 184.8 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/final.py` | 0 | 1 | 0 | 0 | 0 | - | 5.4 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/g.py` | 0 | 1 | 0 | 0 | 0 | - | 10.1 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/info.py` | 0 | 1 | 0 | 0 | 0 | - | 8.8 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/inv.py` | 0 | 1 | 0 | 0 | 0 | - | 8.2 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/l.py` | 0 | 1 | 0 | 0 | 0 | - | 4.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/m.py` | 0 | 1 | 0 | 0 | 0 | - | 4.4 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/naip.py` | 0 | 2 | 0 | 0 | 0 | - | 38.8 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/ov.py` | 0 | 1 | 0 | 0 | 0 | - | 5.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/krno/solve.py` | 0 | 1 | 0 | 0 | 0 | - | 7.0 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/ksfo-ga/predict.py` | 0 | 2 | 0 | 0 | 0 | - | 59.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/ksts/cut.py` | 0 | 1 | 0 | 0 | 0 | - | 22.2 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/ksts/cut2.py` | 0 | 1 | 0 | 0 | 0 | - | 26.4 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/ksts/naip.py` | 0 | 1 | 0 | 0 | 0 | - | 33.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/m/m.py` | 0 | 8 | 0 | 0 | 0 | - | 36.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/m/w.py` | 0 | 1 | 0 | 0 | 0 | - | 101.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/m/x.py` | 0 | 2 | 0 | 0 | 0 | - | 37.6 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/museum/dash/run.py` | 0 | 11 | 0 | 0 | 0 | - | 25.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/paint/paint.py` | 0 | 2 | 0 | 0 | 0 | - | 5.6 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sfl/run.py` | 0 | 4 | 0 | 0 | 0 | - | 18.0 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sig/cut.py` | 0 | 1 | 0 | 0 | 0 | - | 155.7 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sjctb/col.py` | 0 | 2 | 0 | 0 | 0 | - | 19.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sjctb/cut.py` | 0 | 2 | 0 | 0 | 0 | - | 16.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sjctb/m6.py` | 0 | 1 | 0 | 0 | 0 | - | 34.6 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sjctb/m7.py` | 0 | 2 | 0 | 0 | 0 | - | 13.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sjctb/naip.py` | 0 | 2 | 0 | 0 | 0 | - | 21.6 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/sjctb/solve2.py` | 0 | 1 | 0 | 0 | 0 | - | 19.0 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/stsphoto/both.py` | 0 | 2 | 0 | 0 | 0 | - | 177.5 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/stsphoto/solve.py` | 0 | 1 | 0 | 0 | 0 | - | 16.3 | - | - | - | - |
| towercab-3d | `uv run python .tmp/routed/t680/lid.py` | 0 | 1 | 0 | 0 | 0 | - | 27.2 | - | - | - | - |
| towercab-3d-vnas | `cargo clippy` | 0 | 8 | 0 | 0 | 0 | - | 32.1 | - | - | - | - |
| towercab-3d-vnas | `cargo nextest` | 0 | 5 | 0 | 0 | 0 | - | 12.2 | - | - | - | - |
| towercab-3d-vnas | `cargo test` | 0 | 5 | 0 | 0 | 0 | - | 70.6 | - | - | - | - |
| unreal-workbench | `pwsh tools/ue.ps1` | 0 | 27 | 0 | 0 | 0 | - | 90.7 | - | - | - | - |
| vatsim_control_recs | `uv run pytest` | 0 | 1 | 0 | 0 | 0 | - | 92.0 | - | - | - | - |
| worktree-sweep | `dotnet build` | 0 | 0 | 1 | 0 | 0 | - | - | - | - | - | - |
| worktree-sweep | `dotnet format` | 0 | 1 | 0 | 0 | 0 | - | 35.7 | - | - | - | - |
| world-of-intrigue | `pwsh tools/render/render.ps1` | 0 | 194 | 0 | 0 | 0 | - | 50.1 | - | - | - | - |
| world-of-intrigue | `pwsh tools/shared/blender/blender-job.ps1` | 0 | 129 | 0 | 0 | 0 | - | 40.5 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/aims2/extract.py` | 0 | 4 | 0 | 0 | 0 | - | 72.6 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/guard1649/an.py` | 0 | 2 | 0 | 0 | 0 | - | 146.0 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/guard1649/chk.py` | 0 | 1 | 0 | 0 | 0 | - | 168.5 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/guard1649/nat.py` | 0 | 2 | 0 | 0 | 0 | - | 85.4 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/woi1529/an.py` | 0 | 1 | 0 | 0 | 0 | - | 96.5 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/woi1529/extract.py` | 0 | 1 | 0 | 0 | 0 | - | 241.4 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/woi1529/reach.py` | 0 | 1 | 0 | 0 | 0 | - | 289.9 | - | - | - | - |
| world-of-intrigue | `uv run python .tmp/routed/woi1529/tables.py` | 0 | 1 | 0 | 0 | 0 | - | 110.5 | - | - | - | - |
| world-of-intrigue | `uv run tools/mock-check/page_check.py` | 0 | 5 | 0 | 0 | 0 | - | 39.6 | - | - | - | - |
| world-of-intrigue | `uv run tools/shared/sweep/sweep_batch.py` | 0 | 31 | 0 | 0 | 0 | - | 167.7 | - | - | - | - |
| yaat | `dotnet csharpier` | 0 | 10 | 0 | 0 | 0 | - | 12.8 | - | - | - | - |
| yaat | `dotnet format` | 0 | 310 | 0 | 0 | 0 | - | 64.6 | - | - | critical 3, version 1 | - |
| yaat | `pwsh tools/release-local/pack-macos.ps1` | 0 | 1 | 0 | 0 | 0 | - | 836.2 | - | - | - | - |
| yaat | `pwsh tools/release-local/pack-win-linux.ps1` | 0 | 1 | 0 | 0 | 0 | - | 444.2 | - | - | - | - |
| yaat | `pwsh tools/server-image/build.ps1` | 0 | 1 | 0 | 0 | 0 | - | 1037.3 | - | - | - | - |
| yaat | `pwsh tools/test-all.ps1` | 1 | 422 | 3 | 0 | 0 | - | 645.6 | unknown 1 | - | critical 5, version 1, full 1 | - |
| yaat | `uv run tools/odp/refresh_odps.py` | 0 | 1 | 0 | 0 | 0 | - | 177.7 | - | - | - | - |
| yaat-server | `dotnet format` | 0 | 106 | 0 | 0 | 0 | - | 58.5 | - | - | - | - |
| yaat-server | `dotnet test` | 0 | 119 | 0 | 0 | 0 | - | 49.2 | - | - | critical 2 | - |
| yamv | `dotnet build` | 0 | 1 | 0 | 0 | 0 | - | 17.1 | - | - | - | - |
| yamv | `dotnet format` | 0 | 2 | 0 | 0 | 0 | - | 12.4 | - | - | - | - |
| yamv | `dotnet test` | 0 | 1 | 0 | 0 | 0 | - | 43.9 | - | - | - | - |
| zoa-reference-cli | `uv run python .tmp/routed/probe/p.py` | 0 | 1 | 0 | 0 | 0 | - | 2.3 | - | - | - | - |

## `--local` runs

| Repo | Family | Reason | Runs |
|---|---|---|---|
| private repo A | several | left out: a private repo | 1649 |
| private repo C | several | left out: a private repo | 65 |
| private repo B | several | left out: a private repo | 12 |
| towercab-3d | `uv run python .../go.py` | the source file may not leave this PC | 93 |
| (gone) | `blender 1` | Blender and Godot run on this PC | 67 |
| (gone) | `godot_v4.8-stable_mono_win64_console` | Blender and Godot run on this PC | 56 |
| (gone) | `blender 1` | Blender 5.2 build of the aircraft | 42 |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | installs the model | 41 |
| world-of-intrigue | `dotnet test` | write the golden words into the tree | 30 |
| gate | `cargo build` | the installer builds the gate on this PC | 29 |
| (gone) | `godot_v4.8-stable_mono_win64_console` | Godot 4.8 is only on this PC | 28 |
| zoa-reference-cli | `uv run pytest` | the Windows half of the hand-over tests | 28 |
| career-driver | `godot-mcp` | headless check on staged data | 22 |
| career-driver | `godot-mcp` | the coast data is only on this PC | 22 |
| (gone) | `pwsh tools/hidden-run.ps1` | Blender and Godot run on this PC | 18 |
| towercab-3d | `blender 1` | Blender renders on this PC | 18 |
| career-driver | `godot_console` | the coast data is only on this PC | 17 |
| towercab-3d | `uv run python scripts/scenery/ksjc/cab_cut.py` | the source file and the graphics card are on this PC | 16 |
| (gone) | `pwsh .../hidden-run.ps1` | Godot runs on this PC | 15 |
| towercab-3d | `node` | stills need this PC's settings file | 15 |
| towercab-3d | `uv run python .tmp/routed/klax-probe/go.py` | the source file and the graphics card are on this PC | 15 |
| towercab-3d | `uv run python scripts/scenery/kmry/cab_cut.py` | the source file and the graphics card are on this PC | 15 |
| towercab-3d | `uv run python scripts/scenery/koak/cab_cut.py` | the source file and the graphics card are on this PC | 15 |
| towercab-3d | `uv run python scripts/scenery/ksmf/cab_cut.py` | the source file and the graphics card are on this PC | 15 |
| godot-xaml | `godot_v4.8-stable_mono_win64_console` | scratch clone of a private project outside what a builder syncs | 14 |
| godot-xaml | `pwsh godot/checks.ps1` | the builders have no Godot 4.8 route | 13 |
| world-of-intrigue | `uv run .../walk.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 13 |
| world-of-intrigue | `uv run .tmp/ui-rethink/build/walk.py` | headless page stills | 13 |
| towercab-3d | `uv run python .../cab_cut.py` | reads the cab source, which is kept outside the repo | 12 |
| towercab-3d | `uv run python .../own.py` | measures arrays cut from the source, which stay on this PC | 12 |
| towercab-3d | `uv run python scripts/scenery/koak/cab_cut.py` | reads the cab source, which is kept outside the repo | 12 |
| zoa-reference-cli | `uv run pytest` | the Windows console half, and this PC has the browser | 12 |
| (gone) | `cargo nextest` | probe of a scratch crate | 11 |
| towercab-3d | `node` | drives the dev servers on this PC | 11 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/m.py` | reads photos and stills kept on this PC only | 11 |
| claude-config | `uv run pytest` | Git Bash process cases | 10 |
| towercab-3d | `node` | headless stills of the running app | 10 |
| towercab-3d | `uv run python scripts/scenery/klax/cab_cut.py` | the source file and the graphics card are on this PC | 10 |
| (no repo) | `blender 1` | Blender and Godot run on this PC | 9 |
| godot-xaml | `pwsh .../compare-project.ps1` | scratch clone of a private project outside what a builder syncs | 9 |
| towercab-3d | `node` | needs the Cesium ion token of this PC | 9 |
| towercab-3d | `pnpm vitest` | the probe files are gitignored scratch, so the builder has no copy | 9 |
| world-of-intrigue | `uv run .../peek.py` | headless mock render of files only this PC holds | 9 |
| zoa-reference-cli | `uv run pytest` | the lock is msvcrt on Windows, so this PC has to run it | 9 |
| zoa-reference-cli | `uv run python build_exe.py` | PyInstaller makes a Windows build, which only this PC runs | 9 |
| claude-config | `pwsh .../rig-probe.ps1` | freezes processes on this PC | 8 |
| gate | `pwsh .tmp/pdbprobe/run.ps1` | probe: does a run share the PDB server of another run on this PC | 8 |
| godot-xaml | `pwsh .tmp/probe335/runs.ps1` | probe script has no builder route | 8 |
| godot-xaml | `pwsh .tmp/probe335/setup.ps1` | probe script has no builder route | 8 |
| rustling-tulip | `cargo run` | holds its own processes on this PC | 8 |
| towercab-3d | `node .tmp/measure/measure.mjs` | drives a browser on this PC's graphics card | 8 |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | review probe: script lives in untracked .tmp, which no builder receives | 8 |
| towercab-3d | `uv run python scripts/scenery/ksfo/cab_cut.py` | the source file and the graphics card are on this PC | 8 |
| world-of-intrigue | `uv run .../shots.py` | mock-bake | 8 |
| claude-config | `pwsh tools/suspend-rig/test-suspend-rig.ps1` | suspends processes of this PC | 7 |
| godot-xaml | `dotnet build` | the builder hangs on every PowerShell start | 7 |
| godot-xaml | `pwsh godot/gcprobe/run.ps1` | the caller asked for headless probes on this PC | 7 |
| godot-xaml | `python .../drive.py` | spike on this PC's two engines and scratch files | 7 |
| world-of-intrigue | `uv run .../look.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 7 |
| world-of-intrigue | `uv run .../shots.py` | headless render of untracked .tmp page on this PC | 7 |
| world-of-intrigue | `uv run python tools/words-review/diff_page.py` | the page reads this PC's git history and its linear tool | 7 |
| (gone) | `cargo test` | reads this PC's MSFS packages | 6 |
| (no repo) | `godot_v4.8-stable_mono_win64_console` | Godot 4.8 is only on this PC | 6 |
| (no repo) | `pwsh .../hidden-run.ps1` | Blender and Godot run on this PC | 6 |
| career-driver | `godot_console` | export-check reads the pack and the export templates on this PC | 6 |
| career-driver | `godot_console` | headless check on staged data | 6 |
| gate | `probe outer` | hidden desktop spike on this PC | 6 |
| godot-xaml | `career` | scratch clone of a private project outside what a builder syncs | 6 |
| godot-xaml | `dotnet test` | the test needs Windows and the router may pick the Mac builder | 6 |
| towercab-3d | `node` | stills on this PC's graphics card | 6 |
| world-of-intrigue | `dotnet csharpier` | format the edited files in this tree | 6 |
| world-of-intrigue | `uv run .tmp/ui-rethink/build/mem.py` | headless page stills | 6 |
| world-of-intrigue | `uv run .tmp/ui-rethink/build/shots.py` | headless page stills | 6 |
| claude-config | `pwsh .../test-suspend-rig.ps1` | suspends processes of this PC | 5 |
| claude-config | `pwsh bin/test-trash.ps1` | the table drives this PC's Recycle Bin and HKCU scratch keys, so a builder cannot run it | 5 |
| claude-config | `uv run python .../views_shots.py` | screenshots are read on this PC | 5 |
| gate | `cargo build` | hidden desktop spike on this PC | 5 |
| godot-xaml | `godot_console` | scratch clone of a private project outside what a builder syncs | 5 |
| godot-xaml | `pwsh godot/checks.ps1` | the builder hangs on every PowerShell start | 5 |
| rustling-tulip | `cargo nextest` | holds its own processes on this PC | 5 |
| rustling-tulip | `cargo nextest` | the scratch crate is gitignored, a routed run had no copy of it | 5 |
| towercab-3d | `blender 1` | measures an untrusted source kept outside the repo | 5 |
| towercab-3d | `node` | the app's stills need this PC's graphics card and its own server | 5 |
| towercab-3d | `node .tmp/routed/tc3d-652/take.mjs` | stills of an old tag whose worktree is only on this PC | 5 |
| towercab-3d | `pnpm vitest` | the brief asks for timings on this PC | 5 |
| world-of-intrigue | `uv run .../seq.py` | headless stills of a local mock page | 5 |
| world-of-intrigue | `uv run .../shots.py` | headless mock render of files only this PC holds | 5 |
| world-of-intrigue | `uv run .../shots.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 5 |
| world-of-intrigue | `uv run .tmp/ui-rethink/build/dbg.py` | headless page stills | 5 |
| world-of-intrigue | `uv run .tmp/ui-rethink/build/look.py` | headless page stills | 5 |
| zoa-reference-cli | `uv run python .../pty_zoa.py` | a real Windows console check of the prompt | 5 |
| claude-config | `uv run ruff` | lint touched python files | 4 |
| gate | `pwsh .../hidden-run.ps1` | hidden desktop spike on this PC | 4 |
| gate | `pwsh .../plan.ps1` | hidden desktop spike on this PC | 4 |
| gate | `pwsh .../run.ps1` | the 1291 rig needs this PC's gate.exe | 4 |
| godot-xaml | `dotnet build` | scratch clone of a private project outside what a builder syncs | 4 |
| towercab-3d | `blender 1` | reads the cab source, which is kept outside the repo | 4 |
| towercab-3d | `node` | TC3D-618 tests this PC's graphics card | 4 |
| towercab-3d | `node .../drive.mjs` | restart of the real app on this PC | 4 |
| towercab-3d | `node .../profile.mjs` | TC3D-610 builds for the profile | 4 |
| towercab-3d | `pnpm install` | node_modules on this PC | 4 |
| towercab-3d | `pnpm vitest` | mutant and probe files are gitignored under .tmp, so a builder has no copy | 4 |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | reads the cab source, which is kept outside the repo | 4 |
| towercab-3d | `uv run .../mock_shot.py` | reads the untracked review page on this PC | 4 |
| towercab-3d | `uv run python .../analyze.py` | reads survey points kept only on this PC | 4 |
| towercab-3d | `uv run python .../over.py` | reads photos outside the tree, which are not sent to a builder | 4 |
| towercab-3d | `uv run python .../survey_airport.py` | needs the survey cache outside the tree | 4 |
| towercab-3d | `uv run python .tmp/shoot.py` | drives a headless browser on this worktree dev server | 4 |
| trial | `blender 1` | Blender and Godot run on this PC | 4 |
| trial | `pwsh .../hidden-run.ps1` | Blender and Godot run on this PC | 4 |
| world-of-intrigue | `blender` | headless mock render of files only this PC holds | 4 |
| world-of-intrigue | `uv run .../bake_world.py` | reads and writes untracked .tmp art on this PC | 4 |
| world-of-intrigue | `uv run .../shots.py` | headless stills of a local mock page | 4 |
| world-of-intrigue | `uv run .../tiles.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 4 |
| world-of-intrigue | `uv run .tmp/ui-rethink/build/walk.py` | headless page walk | 4 |
| zoa-reference-cli | `uv run pytest` | the Windows lock runs only on this PC | 4 |
| (gone) | `cargo test` | probe of a scratch crate | 3 |
| (gone) | `godot_v4.8-stable_mono_win64_console client` | Godot 4.8 is only on this PC | 3 |
| career-driver | `godot_console` | builds files this checkout's client loads | 3 |
| claude-config | `pwsh .../race2.ps1` | hook race test in a throwaway clone | 3 |
| claude-config | `pwsh tools/builder-copy/test-builder-copy.ps1` | the test drives this PC's tar and zstd | 3 |
| claude-config | `pwsh tools/cleanup/test-cleanup.ps1` | the table drives this PC's Recycle Bin and HKCU scratch keys, so a builder cannot run it | 3 |
| claude-config | `uv run pytest` | drives the browsers installed on this PC | 3 |
| claude-config | `uv run pytest` | short scratch check of guard edits on this tree | 3 |
| claude-config | `uv run python .../steep.py` | runs a scratch script under the ignored .tmp folder | 3 |
| gate | `bash .tmp/push.sh` | a git push runs from this PC | 3 |
| gate | `cargo nextest` | the rig needs this PC's gate.exe | 3 |
| gate | `rig1358 pass` | measures this PC's own disk and virus scanner | 3 |
| godot-xaml | `godotxaml.cli snap-colors` | reads another repo's checkout on this PC | 3 |
| towercab-3d | `node` | TC3D-556 stills script probe on this PC | 3 |
| towercab-3d | `node` | app stills stay on this PC | 3 |
| towercab-3d | `node` | drives a browser against this PC's dev server | 3 |
| towercab-3d | `node .tmp/routed/gitprobe/probe.mjs` | git child environment probe | 3 |
| towercab-3d | `pnpm exec` | reads gitignored probe files that exist only in this worktree | 3 |
| towercab-3d | `pnpm install` | install on this PC | 3 |
| towercab-3d | `pnpm install` | pnpm install stays on this PC | 3 |
| towercab-3d | `pnpm run` | the app runs on this PC | 3 |
| towercab-3d | `pnpm vitest` | probe reads ignored scratch tiles | 3 |
| towercab-3d | `uv run .../mock_shot.py` | shoots a local page | 3 |
| towercab-3d | `uv run python .../a.py` | the cut and the graphics card are on this PC | 3 |
| towercab-3d | `uv run python .../a1.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 3 |
| towercab-3d | `uv run python .../build.py` | reads the owner's kept models outside the repo, which only this PC has | 3 |
| towercab-3d | `uv run python .../lidar.py` | reads the lidar kept outside the tree | 3 |
| towercab-3d | `uv run python .tmp/ab.py` | drives headless Edge against the dev server on this PC | 3 |
| towercab-3d | `uv run python .tmp/eyes/page.py` | reads the point clouds on this PC | 3 |
| towercab-3d | `uv run python .tmp/routed/explore/explore.py` | the source file and the graphics card are on this PC | 3 |
| towercab-3d | `uv run python .tmp/routed/explore/slit.py` | the source file and the graphics card are on this PC | 3 |
| towercab-3d | `uv run python .tmp/ui.py` | drives the dev server on this PC | 3 |
| towercab-3d | `uv run python scripts/shipping/data-generation/build-runway-elevations.py` | network data and inputs on this PC | 3 |
| world-of-intrigue | `dotnet msbuild` | a scratch harness under .tmp, gitignored, that the builder never receives | 3 |
| world-of-intrigue | `uv run .../layers.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 3 |
| world-of-intrigue | `uv run .../walk.py` | headless stills of a local mock page | 3 |
| yaat-server | `pwsh tools/soak-ground-throughput.ps1` | reads this machine's navdata cache and leaves the reports under .tmp | 3 |
| zoa-reference-cli | `env` | checks the suite with an empty home folder and no network, using this PC's Chromium | 3 |
| zoa-reference-cli | `uv run pytest` | the suite's lock tests need Windows | 3 |
| zoa-reference-cli | `uv run python .../proof.py` | frozen Windows builds started in a temporary profile on this PC | 3 |
| zoa-reference-cli | `uv sync` | PyInstaller makes a Windows build, which only this PC runs | 3 |
| (gone) | `dotnet godot-xaml` | Blender and Godot run on this PC | 2 |
| career-driver | `dotnet build` | headless check on staged data | 2 |
| career-driver | `dotnet build` | the check loads the DLL from this tree | 2 |
| career-driver | `pwsh tools/scratch-stills.ps1` | the builder route needs gate's side first | 2 |
| career-driver | `uv run pytest` | the coast data is only on this PC | 2 |
| claude-config | `cargo test` | load-burn: the burn needs these binaries on this PC | 2 |
| claude-config | `node .../driver.js` | freezes processes on this PC | 2 |
| claude-config | `pwsh .tmp/cc564-run/rig-logged.ps1` | suspends processes of this PC | 2 |
| claude-config | `pwsh .tmp/stage.ps1` | copies this PC's own uv Python | 2 |
| claude-config | `pwsh tools/test-clean-builds.ps1` | the two cases need an account that may ask Restart Manager | 2 |
| claude-config | `python .../fuzz.py` | short scratch check of guard edits on this tree | 2 |
| claude-config | `uv run pytest` | PNGs must land in this checkout | 2 |
| claude-config | `uv run pytest` | compares with the PowerShell hook, writes its result into this worktree's .tmp | 2 |
| claude-config | `uv run pytest` | reads scratch copies under the ignored .tmp folder, which a builder does not receive | 2 |
| claude-config | `uv run python .../compare_ports.py` | compares the hooks of this PC with its pwsh and git | 2 |
| claude-config | `uv run python .../leak3.py` | reads scratch scripts outside the worktree | 2 |
| claude-config | `uv run python .../leak_all2.py` | reads scratch scripts outside the worktree | 2 |
| claude-config | `uv run ruff` | bench ruff check | 2 |
| claude-config | `uv run ruff` | bench ruff format check | 2 |
| claude-config | `uv run ruff` | format touched python files | 2 |
| claude-config | `uv run ty` | bench ty check | 2 |
| claude-config | `uv run ty` | type check bench | 2 |
| gate | `cargo build` | builds the rig that measures this PC's own disk and virus scanner | 2 |
| gate | `cargo build` | the exe is copied to the builder from this PC | 2 |
| gate | `cargo fmt` | the formatter rewrites this worktree | 2 |
| gate | `cargo nextest` | the 1291 rig needs this PC's gate.exe | 2 |
| gate | `cargo nextest` | the desktop cases need an interactive session | 2 |
| gate | `cargo nextest` | the rig stops this PC's case early | 2 |
| gate | `cargo nextest` | times this PC's own disk and worktrees | 2 |
| gate | `cargo run` | measures this PC's own process list | 2 |
| gate | `pwsh .../render.ps1` | hidden desktop spike on this PC | 2 |
| gate | `pwsh .../trace.ps1` | the 1291 rig needs this PC's gate.exe | 2 |
| godot-xaml | `dotnet build` | the CLI runs on this PC right after, on a file that is not in the repo | 2 |
| godot-xaml | `dotnet csharpier` | the builder hangs on every PowerShell start | 2 |
| godot-xaml | `dotnet run` | reads another repo's checkout on this PC | 2 |
| godot-xaml | `dotnet test` | Windows-only test shown red with its fix taken out | 2 |
| godot-xaml | `pwsh .tmp/rig301/run.ps1` | Godot 4.8 probe with no builder route | 2 |
| godot-xaml | `pwsh godot/export.ps1` | export templates are on this PC only | 2 |
| godot-xaml | `pwsh tools/scene-fixtures/generate.ps1` | Godot 4.8 fixtures need the local 4.8 engine | 2 |
| godot-xaml | `pwsh tools/value-fixtures/generate.ps1` | proves the engine guard with the 4.8 binary on this PC | 2 |
| rustling-tulip | `cargo build` | RT-1592: the sampler runs on this PC | 2 |
| rustling-tulip | `cargo fmt` | cargo fmt has no builder route | 2 |
| rustling-tulip | `python .tmp/pilot2.py` | RT-1592 rig pilot, needs this PC | 2 |
| towercab-3d | `bash .../ff.sh` | the videos are on this PC | 2 |
| towercab-3d | `cargo build` | the app runs on this PC | 2 |
| towercab-3d | `cargo build` | the built app must run on this PC | 2 |
| towercab-3d | `cargo build` | the dev app is launched from this tree and needs target/debug here | 2 |
| towercab-3d | `node` | TC3D-556 the stills script on this PC | 2 |
| towercab-3d | `node` | app stills need this PC's Edge, GPU and mods | 2 |
| towercab-3d | `node` | app stills read this PC's mods folder and app settings | 2 |
| towercab-3d | `node` | headless browser stills against the local dev server | 2 |
| towercab-3d | `node` | the pictures to join are in this PC's .tmp, outside the folder a routed run sends | 2 |
| towercab-3d | `node` | the stills script is only on main, and the plan and output live in another worktree | 2 |
| towercab-3d | `node .../drive-holdapp.mjs` | restart of the real app on this PC | 2 |
| towercab-3d | `node .../drive-pair.mjs` | restart of the real app on this PC | 2 |
| towercab-3d | `node .../drive-r3.mjs` | drives the built app and its WebView2 on this PC | 2 |
| towercab-3d | `node .../profile-r.mjs` | TC3D-610 builds for the profile | 2 |
| towercab-3d | `node .../run-r1.mjs` | app stills on this PC | 2 |
| towercab-3d | `node .tmp/r4look/host.mjs` | headless Edge look needs this PC's GPU and ignored scratch files | 2 |
| towercab-3d | `node .tmp/routed/measure-turns/measure.mjs` | TC3D-519 builds for the measurement | 2 |
| towercab-3d | `pnpm exec` | the built app must run on this PC | 2 |
| towercab-3d | `pnpm tsc` | scratch tsconfig under .tmp | 2 |
| towercab-3d | `pnpm vitest` | the brief compares .tmp/motion/report.txt and a routed run brings no untracked output back | 2 |
| towercab-3d | `pnpm vitest` | the case-table scratch and its out/ results live in gitignored .tmp/, which a routed run neither sends nor brings back | 2 |
| towercab-3d | `python scripts/shipping/build/build_converter.py` | tests the converter exe this PC builds | 2 |
| towercab-3d | `uv run .../mock_shot.py` | reads a local mock page | 2 |
| towercab-3d | `uv run python -m py_compile` | a syntax check of one small file | 2 |
| towercab-3d | `uv run python -m py_compile` | a syntax check of seven small files | 2 |
| towercab-3d | `uv run python .../build.py` | reads an untracked 3D source file that exists only on this PC | 2 |
| towercab-3d | `uv run python .../drive.py` | headless check of this worktree's page needs this PC's dev settings and graphics card | 2 |
| towercab-3d | `uv run python .../gw_fetch.py` | reads this PC's scratch data | 2 |
| towercab-3d | `uv run python .../scan4.py` | reads the 1 GB scan that lies on this PC outside the repo | 2 |
| towercab-3d | `uv run python .tmp/cases.py` | drives a headless browser on this worktree dev server | 2 |
| towercab-3d | `uv run python .tmp/dbg.py` | drives headless Edge against the dev server on this PC | 2 |
| towercab-3d | `uv run python .tmp/fail.py` | drives the dev server on this PC | 2 |
| towercab-3d | `uv run python .tmp/fix1look.py` | drives headless Edge against the dev server on this PC | 2 |
| towercab-3d | `uv run python .tmp/fix1look2.py` | drives headless Edge against the dev server on this PC | 2 |
| towercab-3d | `uv run python .tmp/letters.py` | reads the cab source, which is kept outside the repo | 2 |
| towercab-3d | `uv run python .tmp/routed/look/look.py` | the source file is on this PC | 2 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/dash.py` | reads photos and stills kept on this PC only | 2 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/s5.py` | reads photos and stills kept on this PC only | 2 |
| world-of-intrigue | `dotnet csharpier` | write the formatting into the tree | 2 |
| world-of-intrigue | `prek run` | prek's hooks judge this worktree's own files | 2 |
| world-of-intrigue | `prek run` | small lint over uncommitted files | 2 |
| world-of-intrigue | `uv run .../look.py` | headless stills of a local mock page | 2 |
| world-of-intrigue | `uv run .../walk.py` | headless mock render of files only this PC holds | 2 |
| world-of-intrigue | `uv run .../words.py` | headless stills of a local mock page | 2 |
| world-of-intrigue | `uv run python .../bake.py` | mock-bake | 2 |
| world-of-intrigue | `uv run python .../look.py` | the audio files are on this PC only | 2 |
| world-of-intrigue | `uv run python .../scene.py` | mock-bake | 2 |
| world-of-intrigue | `uv run python .tmp/woi1529/extract.py` | reads the sim logs, gitignored files that exist only on this PC | 2 |
| yaat | `dotnet test` | temporary test writes untracked text lists that a routed run does not bring back | 2 |
| zoa-reference-cli | `pwsh .../build2.ps1` | the frozen build is measured on this PC | 2 |
| zoa-reference-cli | `python .../conwrap.py` | the console hand-over is measured on this PC | 2 |
| zoa-reference-cli | `uv run pytest` | proves a Playwright launch failure with env set on this PC | 2 |
| zoa-reference-cli | `uv run pytest` | the Windows lock and file tests | 2 |
| zoa-reference-cli | `uv run python .../disc.py` | compares browser disconnect detection on this PC's browser | 2 |
| (no repo) | `bash .../gated.sh` | reads this PC's own process tree for a review | 1 |
| (no repo) | `godot_v4.8-stable_mono_win64_console` | Blender and Godot run on this PC | 1 |
| career-driver | `godot-mcp` | the coast data is only on this PC until gate carries it | 1 |
| career-driver | `godot_console` | diagnosing why this tree's xscn loader is missing here | 1 |
| career-driver | `godot_console` | the stills run on this PC's hidden desktop reads the drawn ground from this worktree | 1 |
| career-driver | `godot_console` | writes the ignored drawn ground into this tree | 1 |
| career-driver | `pwsh spikes/unreal/ue.ps1` | Live Coding needs this PC s own objects and PDB, which a routed build does not bring back | 1 |
| career-driver | `pwsh tools/scratch-checks.ps1` | gate adds its pattern after this lands | 1 |
| career-driver | `pwsh tools/scratch-stills.ps1` | reference stills need the local GLB import | 1 |
| claude-config | `pwsh .../bench.ps1` | measures this PC | 1 |
| claude-config | `pwsh .../midspawn.ps1` | freezes processes on this PC | 1 |
| claude-config | `pwsh .../race.ps1` | hook race test in a throwaway clone | 1 |
| claude-config | `pwsh .../race5.ps1` | hook race test in a throwaway clone | 1 |
| claude-config | `pwsh .../race6.ps1` | hook race test in a throwaway clone | 1 |
| claude-config | `pwsh .../solo.ps1` | baseline for the hook race test | 1 |
| claude-config | `pwsh .../solo2.ps1` | baseline for the hook race test | 1 |
| claude-config | `pwsh .../suspend-rig.ps1` | freezes processes on this PC | 1 |
| claude-config | `pwsh .../test-new.ps1` | freezes processes on this PC | 1 |
| claude-config | `pwsh .../test-permission-wait.ps1` | short scratch check of guard edits on this tree | 1 |
| claude-config | `pwsh .../test-register-hook-server.ps1` | short scratch check of guard edits on this tree | 1 |
| claude-config | `pwsh .tmp/stage.ps1` | copies the uv Python of this PC | 1 |
| claude-config | `pwsh hooks/hook-server-task/test-register-hook-server.ps1` | Task Scheduler cmdlets of this PC | 1 |
| claude-config | `pwsh hooks/test-permission-wait.ps1` | reads the worktree settings | 1 |
| claude-config | `python .../nested.py` | one short timing, no builder pattern for it | 1 |
| claude-config | `python .../probe.py` | short growth probe of the guards | 1 |
| claude-config | `python .../probe2.py` | short scratch check of guard edits on this tree | 1 |
| claude-config | `uv run pytest` | confirm the Windows-only skipif does not skip on win32 | 1 |
| claude-config | `uv run pytest` | quick red check | 1 |
| claude-config | `uv run pytest` | reads the sh of this PC's Git | 1 |
| claude-config | `uv run pytest` | reads this PC's MSYS runtime objects | 1 |
| claude-config | `uv run pytest` | red run of two unit tests | 1 |
| claude-config | `uv run pytest` | reproduces the git-limit failures seen on this PC under its load | 1 |
| claude-config | `uv run pytest` | the tests must pass on this PC's PATH too | 1 |
| claude-config | `uv run python -m miner` | reads this PC's session transcripts | 1 |
| claude-config | `uv run python .../cost.py` | measures this PC's own processes | 1 |
| claude-config | `uv run python .../growth_probe.py` | local cycle counts | 1 |
| claude-config | `uv run python .../growth_probe2.py` | cycle counts of a patched copy | 1 |
| claude-config | `uv run python .../leak4.py` | reads scratch scripts outside the worktree | 1 |
| claude-config | `uv run python .../leak_all.py` | reads scratch scripts outside the worktree | 1 |
| claude-config | `uv run python .../measure.py` | reads this PC transcripts | 1 |
| claude-config | `uv run python .../measure2.py` | reads this PC transcripts | 1 |
| claude-config | `uv run python .../minute.py` | records the processes of this PC | 1 |
| claude-config | `uv run python .../minute.py` | records this PC's own processes | 1 |
| claude-config | `uv run python .tmp/routed/growth/plant2.py` | gitignored probe under .tmp/routed is not carried to the builder (routed run failed) | 1 |
| claude-config | `uv run python .tmp/routed/growth/sweep.py` | gitignored probe under .tmp/routed is not carried to the builder | 1 |
| claude-config | `uv run python .tmp/routed/limits/limits.py` | gitignored probe under .tmp/routed is not carried to the builder (routed run failed) | 1 |
| claude-config | `uv run python .tmp/routed/limits/limits2.py` | gitignored probe under .tmp/routed is not carried to the builder (routed run failed) | 1 |
| claude-config | `uv run ruff` | format new python files | 1 |
| claude-config | `uv run ruff` | format touched test files | 1 |
| claude-config | `uv run ruff` | writes the fixed files here | 1 |
| claude-config | `uv run ruff` | writes the formatted files here | 1 |
| free-space-watcher | `dotnet build` | baseline build of the race clone | 1 |
| gate | `bash .tmp/1358-rig/moves.sh` | measures this PC's own disk and virus scanner | 1 |
| gate | `cargo build` | the exe built here is started here to prove a real run | 1 |
| gate | `cargo doc` | the Mac does not route cargo doc; checks intra-doc links for the Linux target | 1 |
| gate | `cargo fmt` | the builder is drained for a tool update | 1 |
| gate | `cargo nextest` | the desktop inner-gate case needs an interactive session | 1 |
| gate | `cargo nextest` | the hidden desktop launch needs this PC's window station | 1 |
| gate | `pwsh -Command` | one real run of the new flag | 1 |
| gate | `pwsh .../render-long.ps1` | hidden desktop spike on this PC | 1 |
| gate | `pwsh .../run.ps1` | a probe of dotnet format's exit codes on a scratch project | 1 |
| gate | `pwsh .tmp/fmt-real.ps1` | a real run of this build of gate csharp format | 1 |
| gate | `pwsh .tmp/ue-copy.ps1` | copies a folder from this PC to a builder | 1 |
| gate | `rig1358 rest` | measures this PC's own disk and virus scanner | 1 |
| gate | `rig1358 setup` | measures this PC's own disk and virus scanner | 1 |
| gate | `uv run python .tmp/ab.py` | times git over this PC's ssh | 1 |
| gate | `uv run python .tmp/ab2.py` | times this PC's own ssh starts | 1 |
| gate | `uv run python .tmp/boxtime.py` | times process starts over this PC's ssh | 1 |
| gate | `uv run python .tmp/cache.py` | reads this PC's worktrees | 1 |
| gate | `uv run python .tmp/sshprobe.py` | times this PC's own ssh starts | 1 |
| godot-xaml | `dotnet csharpier` | format only the edited files; keep off the hung buildbox | 1 |
| godot-xaml | `dotnet run` | a one-off probe over files on this PC | 1 |
| godot-xaml | `dotnet run` | converts a local file | 1 |
| godot-xaml | `dotnet test` | proves the Windows ACL path of the unreadable-folder test | 1 |
| godot-xaml | `dotnet test` | scratch clone of a private project outside what a builder syncs | 1 |
| godot-xaml | `dotnet test` | the Mac builder skips the Windows-only CLI tests | 1 |
| godot-xaml | `dotnet test` | the last CLI run was on macOS, which skips the Windows-only tests | 1 |
| godot-xaml | `godot_console` | a one-second headless JSON check that needs no builder | 1 |
| godot-xaml | `godot_v4.8-stable_mono_win64_console` | renders with the Godot 4.8 binary on this PC, on a hidden desktop | 1 |
| godot-xaml | `godotxaml.cli convert` | reads another repo's checkout on this PC | 1 |
| godot-xaml | `pwsh .../pack-release.ps1` | scratch clone of a private project outside what a builder syncs | 1 |
| godot-xaml | `pwsh .tmp/red-dotnet/godot/test-checks.ps1` | mutated scratch copy is gitignored | 1 |
| godot-xaml | `pwsh .tmp/red-nogame/godot/test-checks.ps1` | mutated scratch copy is gitignored | 1 |
| godot-xaml | `pwsh godot/checks.ps1` | Godot 4.8 harness: no builder route | 1 |
| godot-xaml | `pwsh godot/compare.ps1` | Godot 4.8 compare | 1 |
| godot-xaml | `pwsh godot/compare.ps1` | Godot 4.8 harness: no builder route | 1 |
| godot-xaml | `pwsh tools/metadata-dump/dump.ps1` | proves dump.ps1 reads GODOT_PATH with the PC engine | 1 |
| godot-xaml | `pwsh tools/scene-fixtures/generate.ps1` | a one-second headless generator run on the 4.8 engine this PC has | 1 |
| godot-xaml | `pwsh tools/scene-fixtures/generate.ps1` | a one-second headless generator run with the 4.7 engine this PC has | 1 |
| godot-xaml | `pwsh tools/scene-fixtures/generate.ps1` | a short headless fixture probe on the 4.8 engine this PC has | 1 |
| godot-xaml | `pwsh tools/scene-fixtures/generate.ps1` | no route covers the fixture generator | 1 |
| godot-xaml | `pwsh tools/value-fixtures/generate.ps1` | a short headless fixture probe on the 4.8 engine this PC has | 1 |
| rustling-tulip | `cargo build` | scratch probe crate under .tmp reads local captures | 1 |
| rustling-tulip | `cargo nextest` | a routed run failed: the scratch crate is gitignored under .tmp and the builder has no copy of it | 1 |
| rustling-tulip | `cargo test` | holds its own processes on this PC | 1 |
| rustling-tulip | `cargo test` | throwaway probe copy lives in gitignored .tmp; the routed run failed for lack of it | 1 |
| rustling-tulip | `makensis` | packs the binaries signed on this PC | 1 |
| rustling-tulip | `pwsh .tmp/build.ps1` | RT-1592: this binary runs here for the CPU measurement | 1 |
| rustling-tulip | `python .tmp/pilot.py` | RT-1592 rig pilot, needs this PC | 1 |
| rustling-tulip | `python .tmp/pilot0.py` | RT-1592 rig pilot, needs this PC | 1 |
| rustling-tulip | `rustc` | RT-1592: the stub runs on this PC | 1 |
| towercab-3d | `bash .../ff2.sh` | the videos are on this PC | 1 |
| towercab-3d | `bash .../fr4.sh` | reads the 1.6 GB of kept reference films and laser cuts under <path> data only this PC holds and outside the worktree | 1 |
| towercab-3d | `bash .../run1.sh` | writes the shared source folder kept on this PC only | 1 |
| towercab-3d | `bash .tmp/ff.sh` | the videos are on this PC | 1 |
| towercab-3d | `bash .tmp/ff2.sh` | the videos are on this PC | 1 |
| towercab-3d | `bash .tmp/routed/ksts-brief/ff1.sh` | the videos are on this PC | 1 |
| towercab-3d | `bash .tmp/routed/ksts-brief/ff2.sh` | the videos are on this PC | 1 |
| towercab-3d | `blender` | checks the documented Blender command, needs the local Blender | 1 |
| towercab-3d | `blender 1` | The models and Blender scene data exist only on this PC, outside every repo | 1 |
| towercab-3d | `blender 1` | The models exist only on this PC, outside every repo | 1 |
| towercab-3d | `blender 1` | small Blender export test on this PC | 1 |
| towercab-3d | `blender.exe` | checks the documented Blender command, needs the local Blender | 1 |
| towercab-3d | `cargo build` | the desktop app runs on this PC from this tree's target folder | 1 |
| towercab-3d | `cargo test` | times the scan of this PC's MSFS folders | 1 |
| towercab-3d | `node` | read-only gh probe needs this PC's gh login; routed builder has no gh | 1 |
| towercab-3d | `node` | scratch probe | 1 |
| towercab-3d | `node` | tree without node_modules; needs local token | 1 |
| towercab-3d | `node .../check.mjs` | restart of the real app on this PC | 1 |
| towercab-3d | `node .../drive-hold.mjs` | restart of the real app on this PC | 1 |
| towercab-3d | `node .../drive-pair.mjs` | drives the built app and its WebView2 on this PC | 1 |
| towercab-3d | `node .../last.mjs` | reads the kept dossier venv and lidar on this PC | 1 |
| towercab-3d | `node .../profile-m.mjs` | TC3D-610 builds for the profile | 1 |
| towercab-3d | `node .../profile-p.mjs` | TC3D-610 builds for the profile | 1 |
| towercab-3d | `node .tmp/app/run.js` | drives the dev servers on this PC | 1 |
| towercab-3d | `node .tmp/measure/debug.mjs` | drives a browser on this PC's graphics card | 1 |
| towercab-3d | `node .tmp/routed/measure-turns/measure.mjs` | TC3D-519 rehearsal of the staged retry | 1 |
| towercab-3d | `node .tmp/routed/measure-turns/measure.mjs` | TC3D-519: the built trees are needed on this PC, where the profiling run must stay | 1 |
| towercab-3d | `node .tmp/routed/measure/measure.mjs` | the owner ordered profiling on this PC only, 5 to 10 minutes at a time | 1 |
| towercab-3d | `node scripts/shipping/build/check.js` | verify the win32 native tsc through check.js | 1 |
| towercab-3d | `node scripts/shipping/build/vnas.js` | needs the private sibling crate | 1 |
| towercab-3d | `node scripts/shipping/build/vnas.js` | the private crate is on this PC | 1 |
| towercab-3d | `osmium tags-filter` | one planet read, input only on this PC | 1 |
| towercab-3d | `pnpm biome` | format writes must land in the worktree | 1 |
| towercab-3d | `pnpm exec` | formatter must write files in this worktree | 1 |
| towercab-3d | `pnpm exec` | its output is read on this PC and no pattern brings a build folder back | 1 |
| towercab-3d | `pnpm exec` | reads this PC's scratch data | 1 |
| towercab-3d | `pnpm exec` | restart of the real app on this PC | 1 |
| towercab-3d | `pnpm exec` | scratch test lives in gitignored .tmp, which a routed run does not send; the routed run failed | 1 |
| towercab-3d | `pnpm exec` | throwaway test lives in gitignored .tmp, which a routed run does not send | 1 |
| towercab-3d | `pnpm install` | install of a tree whose GPU cost is measured here | 1 |
| towercab-3d | `pnpm install` | installs node_modules for the app stills on this PC | 1 |
| towercab-3d | `pnpm install` | installs node_modules in this worktree | 1 |
| towercab-3d | `pnpm install` | installs node_modules into this PC's own worktree | 1 |
| towercab-3d | `pnpm install` | installs node_modules into this worktree, which only this PC can do | 1 |
| towercab-3d | `pnpm install` | node_modules must land in this worktree | 1 |
| towercab-3d | `pnpm install` | node_modules of this worktree on this PC | 1 |
| towercab-3d | `pnpm install` | pnpm install in a fresh worktree, ordered on this PC | 1 |
| towercab-3d | `pnpm run` | fetches the private crate from GitHub | 1 |
| towercab-3d | `pnpm run` | rebuilds this PC's own converter exe, which is an input of local app runs | 1 |
| towercab-3d | `pnpm run` | the dev app is launched from this tree and needs dist here | 1 |
| towercab-3d | `pnpm vitest` | scratch test file is ignored | 1 |
| towercab-3d | `pnpm vitest` | the probe test and its config are gitignored scratch files a builder never receives | 1 |
| towercab-3d | `pwsh -Command` | scan lies outside the repo | 1 |
| towercab-3d | `pwsh .../ff1.ps1` | films and scan are on this PC, outside the repo | 1 |
| towercab-3d | `pwsh .../ff2.ps1` | films and scan are on this PC, outside the repo | 1 |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | a trial script in .tmp, which does not travel | 1 |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | builds and installs the model for the app stills on this PC | 1 |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | check the OPTIX path on this PC | 1 |
| towercab-3d | `pwsh scripts/scenery/blender-job.ps1` | compares the tower byte for byte with the installed one, built on this PC | 1 |
| towercab-3d | `python scripts/shipping/build/build_converter.py` | reproduces a fault of this PC's Python 3.14 converter build | 1 |
| towercab-3d | `python scripts/shipping/build/build_converter.py` | tests this PC's converter build with Python 3.12 | 1 |
| towercab-3d | `uv run .../cap.py` | drives a dev server and headless browser on this PC | 1 |
| towercab-3d | `uv run .../mock_shot.py` | opens a local page in a headless browser | 1 |
| towercab-3d | `uv run .../mock_shot.py` | review page is only on this PC | 1 |
| towercab-3d | `uv run python .../a2.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../a3.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../a4.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../a5.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../a6.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../a7.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../a8.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../b.py` | the cut and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .../c.py` | the cut and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .../check20.py` | reads lights.json outside the tree and downloads small photos | 1 |
| towercab-3d | `uv run python .../chk.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../count_missing.py` | reads this PC's scratch data | 1 |
| towercab-3d | `uv run python .../cr.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../cr2.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../dialog.py` | opens a local mock page | 1 |
| towercab-3d | `uv run python .../download.py` | downloads survey points used by later local plots; scratch inputs are outside the tracked tree | 1 |
| towercab-3d | `uv run python .../drawer.py` | drives a dev server and a headless browser on this PC | 1 |
| towercab-3d | `uv run python .../e.py` | the cut and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .../e2b.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../ex.py` | reads the arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .../f.py` | the cut and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .../fr.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../fr2.py` | reads the kept dossier films and lidar cuts, which are only on this PC | 1 |
| towercab-3d | `uv run python .../g.py` | the cut and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .../heights.py` | reads this PC's scratch data | 1 |
| towercab-3d | `uv run python .../last.py` | reads stills and the kept predictor | 1 |
| towercab-3d | `uv run python .../last2.py` | reads stills and the kept predictor | 1 |
| towercab-3d | `uv run python .../lidar4.py` | reads the lidar kept outside the tree | 1 |
| towercab-3d | `uv run python .../list.py` | reads arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .../look2.py` | reads review files kept in this PC scratch folder | 1 |
| towercab-3d | `uv run python .../mem.py` | the cut and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .../n.py` | the cut and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .../own.py` | reads arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .../own2.py` | reads arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .../own3.py` | reads arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .../own4.py` | reads arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .../own5.py` | reads arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .../pick_codes.py` | reads this PC's scratch data | 1 |
| towercab-3d | `uv run python .../probe1.py` | reads the cab source, which is kept outside the repo | 1 |
| towercab-3d | `uv run python .../probe2.py` | reads the cab source, which is kept outside the repo | 1 |
| towercab-3d | `uv run python .../probe3.py` | reads the cab source, which is kept outside the repo | 1 |
| towercab-3d | `uv run python .../probe4.py` | reads the cab source, which is kept outside the repo | 1 |
| towercab-3d | `uv run python .../reconcile.py` | reads this PC's scratch data | 1 |
| towercab-3d | `uv run python .../run.py` | the source file may not leave this PC | 1 |
| towercab-3d | `uv run python .../seen.py` | measures an untrusted source kept outside the repo | 1 |
| towercab-3d | `uv run python .../skyline.py` | measures an untrusted source kept outside the repo | 1 |
| towercab-3d | `uv run python .../slits.py` | measures an untrusted source kept outside the repo | 1 |
| towercab-3d | `uv run python .../uv.py` | reads the arrays of the source, which stay on this PC | 1 |
| towercab-3d | `uv run python .tmp/clips.py` | drives a headless browser on this worktree dev server | 1 |
| towercab-3d | `uv run python .tmp/compare_data.py` | apt.dat is on this PC | 1 |
| towercab-3d | `uv run python .tmp/crosscheck.py` | inputs on this PC | 1 |
| towercab-3d | `uv run python .tmp/dossier/back.py` | reads local lidar | 1 |
| towercab-3d | `uv run python .tmp/dossier/box.py` | reads local lidar | 1 |
| towercab-3d | `uv run python .tmp/dossier/boxfit.py` | reads local lidar | 1 |
| towercab-3d | `uv run python .tmp/dossier/colour.py` | reads local photo window | 1 |
| towercab-3d | `uv run python .tmp/dossier/crop.py` | reads local photo window | 1 |
| towercab-3d | `uv run python .tmp/dossier/naip.py` | network read | 1 |
| towercab-3d | `uv run python .tmp/dossier/nv.py` | reads local photo window | 1 |
| towercab-3d | `uv run python .tmp/dossier/plan9.py` | reads local photo window | 1 |
| towercab-3d | `uv run python .tmp/dossier/read.py` | reads local photo window | 1 |
| towercab-3d | `uv run python .tmp/dossier/refit.py` | reads local lidar | 1 |
| towercab-3d | `uv run python .tmp/dossier/sides.py` | reads local lidar | 1 |
| towercab-3d | `uv run python .tmp/dossier/zoom.py` | reads local photo window | 1 |
| towercab-3d | `uv run python .tmp/eyes/sheets.py` | reads the point clouds on this PC | 1 |
| towercab-3d | `uv run python .tmp/eyes/zoom.py` | reads the point clouds on this PC | 1 |
| towercab-3d | `uv run python .tmp/holes_study.py` | apt.dat is on this PC | 1 |
| towercab-3d | `uv run python .tmp/look/crop.py` | the source file is on this PC | 1 |
| towercab-3d | `uv run python .tmp/look/px.py` | reads our own GLB on this PC, one thread for a minute | 1 |
| towercab-3d | `uv run python .tmp/look/sink.py` | reads the GLB on this PC, one thread for a minute | 1 |
| towercab-3d | `uv run python .tmp/proof.py` | drives a headless browser on this worktree dev server | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/lip.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/looks.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/px.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/room.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/shelf.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/sun.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/sun2.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/td2.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/towerdiff.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/explore/turned.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/klax-dump/dump.py` | the source file is on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/klax-look/look.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/ksfo-t1/fit.py` | the lidar files lie only on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/ksfo-t1/fit2.py` | the lidar files lie only on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/ksfo-t1/lq3.py` | the lidar files lie only on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/ksfo-t1/lq4.py` | the lidar files lie only on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/ksjc-probe/left.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/ksjc-probe/look.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/ksjc-probe/look.py` | the source's numbers may not leave this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/probe/coplanar2.py` | a short probe of a GLB that lies on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/probe/coplanar3.py` | a short probe of a GLB that lies on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/probe/p1.py` | the source file and the graphics card are on this PC | 1 |
| towercab-3d | `uv run python .tmp/routed/rv/check.py` | reads local stills, seconds | 1 |
| towercab-3d | `uv run python .tmp/routed/sjctb/m1.py` | reads a local laser cut | 1 |
| towercab-3d | `uv run python .tmp/routed/sjctb/m2.py` | reads a local laser cut | 1 |
| towercab-3d | `uv run python .tmp/routed/sjctb/m3.py` | reads a local laser cut | 1 |
| towercab-3d | `uv run python .tmp/routed/sjctb/m4.py` | reads a local laser cut | 1 |
| towercab-3d | `uv run python .tmp/routed/sjctb/m5.py` | reads a local laser cut | 1 |
| towercab-3d | `uv run python .tmp/routed/sjctb/plan.py` | reads a local laser cut | 1 |
| towercab-3d | `uv run python .tmp/routed/sjctb/solve.py` | reads a local laser cut | 1 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/col.py` | reads photos and stills kept on this PC only | 1 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/dash_old.py` | reads photos and stills kept on this PC only | 1 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/lens.py` | reads photos and stills kept on this PC only | 1 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/lens2.py` | reads photos and stills kept on this PC only | 1 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/lens3.py` | reads photos and stills kept on this PC only | 1 |
| towercab-3d | `uv run python .tmp/routed/skymeasure/stile.py` | reads photos and stills kept on this PC only | 1 |
| towercab-3d | `uv run python .tmp/routed/t1r2/scan.py` | reads the laser scan, which lies outside the repo | 1 |
| towercab-3d | `uv run python .tmp/routed/t1r2/scan2.py` | reads the laser scan, which lies outside the repo | 1 |
| towercab-3d | `uv run python .tmp/routed/t1r2/scan3.py` | reads the kept laser scan, which lies outside the repo | 1 |
| towercab-3d | `uv run python .tmp/shots.py` | stills need this PC graphics card and its dev server | 1 |
| towercab-3d | `uv run python scripts/shipping/data-generation/extract-airport-surfaces.py` | apt.dat is on this PC | 1 |
| trial | `godot_v4.8-stable_mono_win64_console` | Blender and Godot run on this PC | 1 |
| world-of-intrigue | `dotnet` | a scratch harness under .tmp, gitignored, that the builder never receives | 1 |
| world-of-intrigue | `dotnet csharpier` | csharpier on untracked new files, which a routed run does not send back | 1 |
| world-of-intrigue | `dotnet csharpier` | format edited files in place | 1 |
| world-of-intrigue | `dotnet csharpier` | format one file in the tree | 1 |
| world-of-intrigue | `dotnet csharpier` | format the changed files in the tree | 1 |
| world-of-intrigue | `dotnet csharpier` | formats the tree in place | 1 |
| world-of-intrigue | `pwsh .tmp/sim.ps1` | report reads the play run's output file | 1 |
| world-of-intrigue | `uv run .../bisect.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 1 |
| world-of-intrigue | `uv run .../crash.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 1 |
| world-of-intrigue | `uv run .../dbg.py` | headless stills of a local mock page | 1 |
| world-of-intrigue | `uv run .../keys.py` | headless check of untracked .tmp page on this PC | 1 |
| world-of-intrigue | `uv run .../memory.py` | headless stills of a scratch HTML mock whose files live only in this checkout | 1 |
| world-of-intrigue | `uv run .../mock_shot.py` | mock-bake | 1 |
| world-of-intrigue | `uv run .../perf.py` | headless mock render of files only this PC holds | 1 |
| world-of-intrigue | `uv run .tmp/ui-rethink/build/walkdbg.py` | headless page stills | 1 |
| world-of-intrigue | `uv run .tmp/woi1270/check.py` | headless chromium stills of local mock pages | 1 |
| world-of-intrigue | `uv run .tmp/woi1270/contrast.py` | headless chromium stills of local mock pages outside the repo | 1 |
| world-of-intrigue | `uv run .tmp/woi1270/faces.py` | headless chromium still of local mock art | 1 |
| world-of-intrigue | `uv run .tmp/woi1270/icons.py` | headless chromium stills of local mock pages outside the repo | 1 |
| world-of-intrigue | `uv run .tmp/woi1270/render.py` | headless chromium stills of local mock pages outside the repo | 1 |
| world-of-intrigue | `uv run python .../build.py` | the audio files are on this PC only | 1 |
| world-of-intrigue | `uv run python .../check.py` | the page and audio are on this PC only | 1 |
| world-of-intrigue | `uv run python .../fetch.py` | download to this PC's disk | 1 |
| world-of-intrigue | `uv run python .../fetch8.py` | download to this PC's disk | 1 |
| world-of-intrigue | `uv run python .../measure.py` | the audio files are on this PC only | 1 |
| world-of-intrigue | `uv run python .../survey.py` | mock-bake | 1 |
| world-of-intrigue | `uv run python .tmp/before/diff_page.py` | the page reads this PC's git history and its linear tool | 1 |
| world-of-intrigue | `uv run python .tmp/woi1529/why.py` | reads the sim logs, gitignored files that exist only on this PC | 1 |
| yaat | `dotnet test` | 4137: measure this PC (Windows) against the builders | 1 |
| yaat | `uv run python tools/bug_bundle.py` | bundle install needs local gh and the sibling upgrader | 1 |
| yaat | `yaat.sim.tests` | read-only review needs the already built test binary | 1 |
| yaat-server | `dotnet run` | GuideCapture writes PNGs into the sibling yaat tree | 1 |
| zoa-reference-cli | `bash .tmp/regen.sh` | reads PDFs from this PC's zoa cache | 1 |
| zoa-reference-cli | `conhost` | the console hand-over is measured on this PC | 1 |
| zoa-reference-cli | `pwsh .../build.ps1` | the frozen build is measured on this PC | 1 |
| zoa-reference-cli | `pwsh .../uvh.ps1` | the console hand-over is measured on this PC | 1 |
| zoa-reference-cli | `python -m pytest` | read-only review: uses the worktree's own venv and writes nothing back | 1 |
| zoa-reference-cli | `python .../uvrun.py` | the uv upgrade of a running copy is measured on this PC | 1 |
| zoa-reference-cli | `uv run pytest` | the Mac builder has no Chromium for the new Playwright yet | 1 |
| zoa-reference-cli | `uv run pytest` | the Windows half of the cache tests | 1 |
| zoa-reference-cli | `uv run pytest` | the Windows half: file replace and unlink semantics | 1 |
| zoa-reference-cli | `uv run pytest` | the Windows half: replacing a file that is open | 1 |
| zoa-reference-cli | `uv run pytest` | the Windows lock tests run only on this PC | 1 |
| zoa-reference-cli | `uv run python .../drv.py` | probes this PC's browser process | 1 |
| zoa-reference-cli | `uv run python .tmp/pairs.py` | the lock is msvcrt on Windows, so this PC has to run it | 1 |

## Sort

| State | Runs | Seconds |
|---|---|---|
| ready to route | 1015 | 69,761 |
| blocked on work | 245 | 34,170 |
| truly local | 502 | 36,593 |

Commits are left out of the sort: a `git commit` stays local, and the hooks of four repos run on a builder.

| State | Families | Runs | Seconds | Evidence |
|---|---|---|---|---|
| blocked on work | **towercab-3d**: `node`, `pwsh scripts/scenery/blender-job.ps1`, `cargo build`, `node .tmp/routed/tc3d-652/take.mjs`, `uv run python .../drive.py`, `node .../profile.mjs`, `node .tmp/routed/measure-turns/measure.mjs`, `node .../run-r1.mjs`, `node scripts/shipping/build/vnas.js`, `pnpm exec`, `python scripts/shipping/build/build_converter.py`, `node .../profile-r.mjs`, `pnpm run`, `pnpm vitest`, `node .../profile-p.mjs`, `uv run python .tmp/shots.py`, `node .../profile-m.mjs`, `node .tmp/routed/measure/measure.mjs`; **private repo C**: `blender 1`, `uv run pytest`, scripts; **rustling-tulip**: `pwsh .tmp/build.ps1`, `cargo test`; **private repo A**: `dotnet`, `godot_v4.8-stable_mono_win64_console`, scripts, `dotnet build`; **career-driver**: `godot_console`, `godot-mcp`, `dotnet build`; **world-of-intrigue**: `dotnet`, `uv run python .tmp/woi1529/extract.py`; **zoa-reference-cli**: `uv run python .../compare.py`; **yaat**: `dotnet test`, `dotnet run`; **claude-config**: `python .../probe2.py` | 169 | 27,650 | The caller has to change: asked by inbox to drop `--local`, use the routed wrapper or move the script to `.tmp/routed/<name>/`. |
| blocked on work | **career-driver**: `dotnet publish`, `pwsh spikes/unreal/ue.ps1` | 40 | 3,106 | Waits on GATE-1334 (Give the Test-capable Unreal 5.9 a place on the Windows builder that a routed run can choose). |
| blocked on work | **yaat-server**: `dotnet run` | 3 | 2,248 | Waits on GATE-991 (Route yaat's GuideCapture once its capture no longer reads this PC's CRC aliases). |
| blocked on work | **yaat**: `dotnet test` | 1 | 562 | Waits on GATE-1262 (Give lanes to routed runs that bring outputs back), GATE-1392 (Turn lanes on for routed runs that bring outputs back). |
| blocked on work | **zoa-reference-cli**: `uv run python build_exe.py`, `uv sync` | 12 | 162 | PyInstaller's Windows bundle: no pattern, no `build` extra on a builder, `dist/` not brought back. GATE-1415. |
| blocked on work | **craft-tester**: `prek run`, `pnpm web` | 4 | 158 | Waits on GATE-1339 (Route craft-tester's prek run to the builder). |
| blocked on work | **info-tool-web**: `dotnet build` | 15 | 156 | No `remote.json` entry, and the build needs `npm ci` packages. GATE-1416. |
| blocked on work | **yaat**: `dotnet test` | 1 | 129 | Waits on GATE-1392 (Turn lanes on for routed runs that bring outputs back). |
| ready to route | **towercab-3d**: `uv run python .../survey_airport.py`, `uv run python .../build.py`, `bash .../frames.sh`, `python .../sweep.py`, `uv run python .../download.py`, `node node_modules/vitest/vitest.mjs`, `blender 1`, `cargo build`, `node probe-scratch.mjs`, `uv run python .../analyze.py`, `node .tmp/review/526-oracle/run.mjs`, `uv run python .tmp/routed/review-676/final.py`, `node docs/plans/canvases/tc3d-335-clouds/drive.mjs`, `uv run python .tmp/routed/review-676/t9.py`, `bash .../encode.sh`, `bash .../fr.sh`, `uv run python .tmp/routed/review-676/fresh.py`, `uv run python .../dash.py`, `uv run python .../drawer.py`, `python .../cuts.py`, `uv run python .tmp/routed/rev-dash/tr.py`, `node .../profile.mjs`, `uv run python .../tr.py`, `uv run python .tmp/dossier/tb/meas.py`, `bash .../fr2.sh`, `uv run python .../fix.py`, `uv run python .tmp/dossier/tb/sec.py`, `uv run python .tmp/routed/rev-dash/fix.py`, `bash .../fr3.sh`, `uv run python .tmp/dossier/tb/plan.py`, `node`, `uv run python .../mem.py`, `pnpm exec`, `uv run python .tmp/dossier/tb/ov.py`, `uv run python .../ept.py`, `uv run python .tmp/dossier/tb/naip.py`, `pnpm tsc`, `node .../check.mjs`, `uv run python .tmp/routed/review-676/dash.py`, `uv run python .tmp/dossier/tb/num.py`, `uv run python .tmp/dossier/tb/num3.py`, `pnpm vite`, `uv run python .tmp/routed/rev-dash/where.py`, `uv run python .tmp/routed/review-676/spot.py`, `uv run python .tmp/dossier/tb/num2.py`, `uv run python .../a.py`, `python .../ept.py`, `uv run python .tmp/dossier/tb/fin.py`, `uv run python .tmp/routed/review-676/trace.py`, `uv run python .tmp/dossier/tb/fin2.py`, `uv run python .../c.py`, `uv run python .tmp/dossier/tb/chk2.py`, `uv run python .tmp/dossier/tb/fin3.py`, `uv run python .../e.py`, `uv run python .../n.py`, `uv run python .../b.py`, `uv run python .../g.py`, `uv run python .../f.py`; **private repo A**: scripts, `dotnet`, `dotnet test`; **private repo C**: scripts, `blender 3`, `blender 1`; **world-of-intrigue**: `uv run python .../measure.py`, `uv run python .tmp/w458/extract.py`, `uv run .tmp/walk.py`, `node .tmp/mocks/dark-missions/test/measure.js`, `node .tmp/mocks/dark-missions/test/games.js`, `uv run python .tmp/woi1244/pace.py`, `pwsh .tmp/sim.ps1`, `uv run .../shoot.py`, `godot_console`, `pwsh .tmp/timing.ps1`, `uv run .tmp/mocks/dark-missions/test/clicks.py`, `pwsh .tmp/timing2.ps1`, `dotnet msbuild`, `uv run .tmp/mocks/dark-missions/test/shots.py`, `uv run python .tmp/woi1529/why.py`, `prek run`, `uv run .../mock_shot.py`, `node .tmp/mocks/dark-missions/test/more.js`, `dotnet godot-xaml`; **claude-config**: `python .../probe.py`, `pwsh .tmp/hooks/race/race7.ps1`, `pwsh .../race6.ps1`, `pwsh .../race2.ps1`, `pwsh .../race.ps1`, `python .../fuzz.py`, `node .../driver.js`, `uv run python .tmp/routed/growth/plant2.py`, `uv run python .../compare_ports.py`, `cargo test`; **scratch copy of private repo A**: `dotnet test`; **godot-xaml**: `pwsh .tmp/rig301/run.ps1`, `pwsh .../compare-project.ps1`, `godot_v4.8-stable_mono_win64_console`, `godot_console`, `dotnet run`, `pwsh .../pack-release.ps1`, `bash .../golden.sh`; **trial folder of private repo C**: scripts; **yaat-server**: `pwsh .tmp/probe/run.ps1`, `pwsh .tmp/probe-shared/xrun.ps1`; **gate**: `cargo nextest`, `pwsh .tmp/fmt-real.ps1`, `rig1358 pass`, `cargo build`, `rig1358 setup`, `pwsh -Command`; **career-driver**: `pwsh -Command`, `pwsh spikes/unreal/ue.ps1`, `godot_console`, `godot-mcp`, `uv run pytest`, `dotnet`; **rustling-tulip**: `cargo build`; **yaat**: `dotnet run`; **(gone)**: `python .../ana.py`; **zoa-reference-cli**: `env`; **godot-mcp**: `dotnet publish`, `pwsh .../install.ps1` | 353 | 25,767 | One-off scratch work. A script kept in `.tmp/routed/<name>/` routes where the repo has that pattern; nothing runs these again, so no booking. |
| ready to route | **world-of-intrigue**: `godot_v4.8-stable_mono_win64_console`, `godot_console`, `godot_console Dummy` | 111 | 13,980 | Routes now: the repo dropped its `.gate/local.toml` on 2026-12-26 and two Godot console patterns match. None ran here after 2026-12-27. |
| ready to route | **private repo A**: scripts, `dotnet run`, `dotnet test`, `dotnet build`; **towercab-3d**: `node`, `pwsh scripts/scenery/blender-job.ps1`, `cargo build`, `pnpm run`, `pnpm vitest`, `pnpm exec`; **career-driver**: `pwsh spikes/unreal/tests/verdicts.ps1`, `pwsh tools/scratch-checks.ps1`, `pwsh tools/scratch-stills.ps1`, `pwsh spikes/unreal/ue.ps1`, `dotnet build`; **world-of-intrigue**: `uv run pytest`, `pwsh -Command`, `dotnet test`; **claude-config**: `uv run python .tmp/routed/limits/limits.py`, `uv run python .tmp/routed/limits/limits2.py`, `uv run pytest`; **godot-xaml**: `dotnet run`, `dotnet build`, `pwsh godot/export.ps1`, `pwsh tools/publish-server.ps1`, `dotnet test`; **yaat**: `dotnet run`, `dotnet test`; **gpui**: `cargo clippy`; **yaat-server**: `pwsh tools/soak-ground-throughput.ps1`; **towercab-3d-vnas**: `cargo doc`; **gate**: `cargo doc`, `cargo nextest`; **private repo C**: `uv run pytest` | 190 | 10,577 | A pattern added since covers it, or already did. |
| ready to route | **world-of-intrigue**: `dotnet build`, `dotnet test`, `dotnet format`, `dotnet csharpier`; **gate**: `cargo nextest`; **rustling-tulip**: `cargo nextest`, `cargo clippy`; **towercab-3d**: `cargo test`, `node`, `pwsh .tmp/routed/sjctb/run.ps1`, `pwsh .tmp/routed/sjctb/run2.ps1`, `pnpm exec`, `pwsh .tmp/routed/tb/broken.ps1`, `pnpm vitest`; **yaat**: `dotnet build`, `dotnet run`; **private repo A**: `dotnet build`; **claude-config**: `uv run pytest`; **private repo C**: `uv run pytest` | 100 | 9,570 | Routes already: fell back `full`. The wait for a builder slot is 5 minutes since GATE-1359. |
| ready to route | **yaat**: `dotnet build`; **godot-mcp**: `dotnet test`, `dotnet build`, `dotnet format`, `dotnet csharpier`; **gate**: `cargo nextest`, `cargo clippy`; **private repo A**: `dotnet build`; **yaat-server**: `dotnet build` | 43 | 2,080 | Routes already: fell back `unreachable`, nearly all in the Windows builder's outage of 2026-12-23 (GATE-1293, done). |
| ready to route | **private repo A**: `dotnet test` | 1 | 1,344 | Fixed since by GATE-1408 (Send a build made here when its project uses the testing platform runner). |
| ready to route | **world-of-intrigue**: `dotnet format`, `dotnet csharpier`, `dotnet test`; **private repo A**: `dotnet build` | 10 | 1,277 | Routes already: fell back `parity`, cause not recorded. GATE-1417. |
| ready to route | **towercab-3d**: `blender 1` | 10 | 1,132 | Fixed since by GATE-1318 (Trial routing towercab-3d's headless Blender scenery renders to the Windows builder). |
| ready to route | **career-driver**: `godot-mcp`, `godot_console`, `uv run pytest` | 61 | 1,082 | The coast data travels now (`carriedFolders`, `inputs`) and `tools/scratch-checks.ps1` has a pattern; none ran here after 2026-12-25. |
| ready to route | **towercab-3d**: `pnpm exec` | 3 | 840 | Fixed since by GATE-1405 (Send a routed run's inputs once more when one changed after it was hashed). |
| ready to route | **yaat-server**: `dotnet build` | 1 | 474 | Fixed since by GATE-1356 (Keep the output hash cache after a failed run). |
| ready to route | **towercab-3d**: `node .tmp/routed/scenery-memory/measure.mjs`, `pnpm vitest`, `pwsh scripts/scenery/blender-job.ps1`, `pnpm run`; **yaat**: `dotnet run`, `pwsh tools/test-all.ps1`; **world-of-intrigue**: `dotnet run`; **private repo A**: `dotnet test`, `dotnet csharpier`; **rustling-tulip**: `cargo nextest`, `cargo clippy`, `cargo run` | 29 | 423 | Routes already: single fallbacks (`busy`, `inputs`, `tools`, `push`, `version`). |
| ready to route | **towercab-3d**: `pnpm exec` | 2 | 357 | Fixed since by GATE-1403 (Run a builder's package install once more when the package manager crashes). |
| ready to route | **(gone)**: `blender 1`; **private repo A**: `blender 1` | 80 | 329 | Direct Blender calls: the repo's Blender wrapper has a pattern now. |
| ready to route | **godot-xaml**: `dotnet test` | 8 | 274 | `--os windows` sends these Windows-only tests past the Mac; godot-xaml asked to use it in place of `--local`. |
| ready to route | **godot-pad-claim**: `godot_console demo` | 3 | 130 | Pattern added by this census; the repo's `outputs` already bring the built assemblies back. |
| ready to route | **yaat**: `dotnet run` | 6 | 43 | Names another worktree's project: it routes when the run starts there with `--cd`. |
| ready to route | **zoa-reference-cli**: `uv run pytest` | 1 | 37 | Routes now: the Mac builder has the Chromium its Playwright needs (GATE-1412). |
| ready to route | **godot-xaml**: `pwsh tools/pack-release.ps1` | 2 | 27 | Only the `-Local` form has a pattern; the release form checks nuget.org and the remote's tags first. Two runs, no booking. |
| ready to route | **claude-config**: `uv run pytest` | 1 | 17 | Patterns name the `--directory` and `--project` forms, not the bare one. One run, no booking. |
| truly local | **gate**: `cargo build`, `cargo nextest`, `rig1358 rest`, `rig1358 pass`, `bash .tmp/1358-rig/moves.sh`, `bash .tmp/push.sh`; **career-driver**: `pwsh .../builder-copy.ps1`; **towercab-3d**: `osmium tags-filter`, `cargo test`, `pwsh scripts/scenery/blender-job.ps1`, `python scripts/shipping/build/build_converter.py`; **(gone)**: `cargo test`; **claude-config**: `pwsh tools/load-burn/test-load-burn.ps1`, `pwsh .../solo.ps1`, `pwsh .../race5.ps1`, `pwsh .../solo2.ps1`, `uv run pytest`; **zoa-reference-cli**: `pwsh .../build.ps1`, `pwsh .../build2.ps1`; **yaat**: `uv run python tools/bug_bundle.py`, `yaat.sim.tests`; **godot-mcp**: `dotnet publish` | 85 | 13,973 | Measures, installs on or reads this PC's own state. |
| truly local | **towercab-3d**: `node .tmp/measure/measure.mjs`, `pnpm exec`, `node .../drive.mjs`, `node .../drive-pair.mjs`, `node`, `node .tmp/measure/debug.mjs`, `node .../drive-holdapp.mjs`, `node .../drive-r3.mjs`, `pnpm install`, `node .../drive-hold.mjs`; **world-of-intrigue**: `godot-mcp`; **yaat**: `dotnet test`; **gate**: `cargo nextest`; **private repo C**: `uv run pytest` | 42 | 13,049 | Drives an app, a browser or a graphics card on this PC. |
| truly local | **towercab-3d**: `uv run python .../go.py`, `uv run python scripts/scenery/koak/cab_cut.py`, `uv run python scripts/scenery/ksmf/cab_cut.py`, `uv run python .tmp/routed/klax-probe/go.py`, `uv run python scripts/scenery/kmry/cab_cut.py`, `uv run python .../cab_cut.py`, `uv run python scripts/scenery/ksjc/cab_cut.py`, `uv run python scripts/scenery/klax/cab_cut.py`, `uv run python scripts/scenery/ksfo/cab_cut.py`, `uv run python .tmp/routed/skymeasure/m.py`, `bash .../run1.sh`, `blender 1`, `uv run python .../probe1.py`, `uv run python .../build.py`, `uv run python .tmp/routed/ksjc-probe/look.py`, `uv run python .../probe3.py`, `bash .../fr4.sh`, `uv run python .../a2.py`, `uv run python .tmp/routed/skymeasure/dash.py`, `uv run python .../a7.py`, `uv run python .../fr.py`, `uv run python .tmp/routed/klax-dump/dump.py`, `uv run python .tmp/routed/probe/p1.py`, `uv run python .../a3.py`, `uv run python .tmp/routed/explore/slit.py`, `uv run python .../a5.py`, `uv run python .tmp/routed/skymeasure/dash_old.py`, `uv run python .tmp/routed/t1r2/scan3.py`, `uv run python .../ex.py`, `uv run python .tmp/letters.py`, `uv run python .tmp/routed/explore/sun2.py`, `uv run python .tmp/routed/skymeasure/lens.py`, `uv run python .tmp/routed/skymeasure/lens3.py`, `uv run python .tmp/routed/explore/explore.py`, `uv run python .tmp/routed/ksjc-probe/left.py`, `uv run python .../probe2.py`, `uv run python .../a8.py`, `uv run python .../a4.py`, `uv run python .../probe4.py`, `uv run python .../run.py`, `uv run python .tmp/routed/explore/sun.py`, `uv run python .tmp/routed/explore/looks.py`, `uv run python .tmp/routed/explore/td2.py`, `uv run python .../a6.py`, `uv run python .tmp/routed/look/look.py`, `uv run python .tmp/routed/skymeasure/col.py`, `uv run python .tmp/routed/skymeasure/lens2.py`, `uv run python .tmp/routed/klax-look/look.py`, `uv run python .tmp/look/crop.py`, `uv run python .tmp/routed/explore/room.py`, `uv run python .tmp/routed/skymeasure/stile.py`, `uv run python .tmp/routed/skymeasure/s5.py`, `uv run python .tmp/routed/explore/px.py`, `uv run python .tmp/routed/explore/turned.py`, `uv run python .tmp/routed/explore/shelf.py`, `uv run python .tmp/routed/explore/lip.py`, `uv run python .tmp/routed/explore/towerdiff.py` | 282 | 6,583 | Reads 3D sources, photos, films or laser scans kept on this PC; the repo's modelling rules keep the licensed ones here. |
| truly local | **rustling-tulip**: `git push`; **world-of-intrigue**: `git push`, `git`; **private repo A**: `git push`; **gate**: `git push`, `git`; **godot-mcp**: `git push` | 17 | 1,787 | A `git` command, which writes this checkout's refs. |
| truly local | **(no repo)**: `uv run python page_tests/mutate.py`, `python .../mut.py`; **towercab-3d**: `node docs/plans/canvases/tc3d-335-clouds/drive.mjs`; **private repo A**: `godot_v4.8-stable_mono_win64_console client` | 6 | 540 | Kept here by the repo's own `.gate/local.toml`, or owned by no repo. |
| truly local | **(no repo)**: `dotnet build`, `dotnet publish`, `dotnet run`, `bash -c` | 18 | 276 | No repo owns them: one-off projects in a scratch folder. |
| truly local | **godot-mcp**: `bash .tmp/push.sh` | 7 | 178 | A script that wraps a `git push`. |
| truly local | **private repo B**: `dotnet test`, `dotnet build`, `dotnet format` | 14 | 98 | Decided by GATE-1285's trial: a routed run takes longer than its few seconds here. |
| truly local | **yaat-server**: `dotnet csharpier`; **godot-xaml**: `dotnet csharpier` | 9 | 48 | Shorter here than what routing adds. |
| truly local | **private repo A**: its test binary, `dotnet godot-xaml`, `dotnet tool`; **gate**: `cargo fmt`; **rustling-tulip**: `cargo fmt`; **yaat**: `uv run pytest`; **private repo C**: scripts; **towercab-3d**: `node scripts/shipping/build/check.js`, `pnpm exec`; **craft-tester**: `uv run pytest` | 18 | 32 | Runs of a few seconds, shorter than or close to what routing adds. |
| truly local | **free-space-watcher**: `dotnet build`, `dotnet format`; **private repo D**: `dotnet format`, `dotnet build` | 4 | 30 | No `remote.json` entry; two runs each, all under 10 s, which repays no trial. |

## Bookings

Private repos no other tracked file names appear as A to D; A and B are the last census's.

- **Route added to `remote.json`:** godot-pad-claim's headless demo build.
- **Issues added:** GATE-1415 (Route zoa-reference-cli's Windows executable build), GATE-1416 (Trial routing info-tool-web's site build), GATE-1417 (Record in the journal what a parity fallback found missing).
- **Asked of a repo:** godot-xaml, to run its Windows-only CLI tests with `--os windows` in place of `--local`.
- **Verdicts corrected:** five world-of-intrigue Godot shapes the local-run watch held as local are now marked routed, so the watch reports them if they run here again.
- **Already booked:** GATE-1262, GATE-1334, GATE-1339, GATE-1392 and GATE-991, each named in the sort.
- **Last census's issues:** all six it added are done.
