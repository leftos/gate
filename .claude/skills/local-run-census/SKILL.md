---
name: local-run-census
description: Use when reviewing which gate runs on this PC over a window (the last week by default) could move to the builders, when re-checking a repo's routing coverage after its trial, or when asked which heavy command families still run locally and why.
---

# Local-run census

Every heavy command family in the gate journal ends in one of three states ([routing-a-repo.md](../../../docs/routing-a-repo.md#which-repos-and-which-commands)): it routes, it is booked with what blocks it, or it stays local for a reason named beside it. The census reads the journal for a window, puts every heavy family with local runs into one of those states with its evidence, and books each finding.

The `route-local-runs` skill decides single commands as they appear; the census is its weekly look at whole families.

A `git commit` is one of those families only when no gate is nested in it: a commit run is split, the gates nested in its hooks counting as families of their own and its uncovered share as a row of its own, blocked on work (see **A commit's nested gates**).

## Run the query

```
uv run --no-project python -I .claude/skills/local-run-census/census.py [--days N | --since ISO] [--journal DIR] [--remote FILE] [--json OUT]
```

Run it through the launcher (`run --slot light --timeout 120`) and always pass `--json`: the gate prints only the tail of a long report. A longer timeout is refused, since no pattern routes it.

Read the JSON only after the run passed: a refused run leaves the last census's file in place.

Rebuild the Markdown from the JSON with `uv run --no-project python -I -c "import json, pathlib, sys; sys.path.insert(0, '.claude/skills/local-run-census'); import census; pathlib.Path('.tmp/census.md').write_text(census.render(json.loads(pathlib.Path('.tmp/census.json').read_text(encoding='utf-8'))), encoding='utf-8', newline='\n')"` from the repo root.

The default window is the last 7 days; `--journal` defaults to `%LOCALAPPDATA%\gate\v1`. Tests: `uv run --no-project python -I -m unittest discover -s .claude/skills/local-run-census -p "test_*.py"`.

Builder host names and addresses that `remote.json` lists are replaced with `{builder}` in every family and reason; `--remote` names another `remote.json`.

What the script counts:

- **A run** is the lines sharing one `(pid, processStart)`. Its kind, repo, command and routing facts come from its `queue` line, else from its `release` (every line carries the common fields, the archive keeps only `release` lines, and a release carries the run's routing facts too), else, for a gate covered by its parent and never queued, from its first line.

  A run is **routed** when its `release` has `remote: true`, **local** when its `release` has no `remote`, and **unfinished** when it has no `release`; unfinished runs are left out of the time figures. A `fallback` reason counts against the run's family.

  **Nested**: a run whose `take`, `covered`, `parent` or `release` line carries a `parentPid` belongs to the latest run with that `pid` that started before it. That run must be a commit run, and the child must have started before it released (a commit with no release yet counts).

  A run the archive kept as a bare `release` belongs to the commit run whose folder is its own or one above it, once both are normalized (lower case, `/` turned into `\`, no trailing `\`), with a `processStart` at or after the commit's and a release at most 1 s past the commit's.
- **The repo**: a folder at `<repo>.wt\<slug>\<sibling>` is named `<sibling>` when `remote.json`'s `siblings` lists it for `<repo>` (a sibling-pair worktree holds that repo's checkout beside its own); any other folder under a `<repo>.wt` segment is named `<repo>`, and a `.claude-wt` segment names `claude-config`.

  Any other folder takes the main checkout's folder name from `git rev-parse --git-common-dir` (a submodule's names its superproject, and `.claude` is `claude-config`). Outside a worktree segment, a folder git names no repo for is `(no repo)`, and a folder that is gone is `(gone)`: a folder's own name is never printed.
- **Left out**: runs whose `cwd` holds `gate-selftest`, and heavy runs lent or covered by a parent's slot with no `release` of their own and no split commit parent (the footer counts them; a covered gate nested in a commit is counted, with no seconds, in the **Covered** column).
- **The window** keeps a run by its `release` time, else its `queue` time: every line is read first, so a run queued before the window and released in it counts. A gate nested in a commit run that is split counts only in that commit's window, never by its own moment.
- **The family**: the program (file name, lower-cased, `.exe`/`.cmd`/`.bat` stripped) plus, for a shell or interpreter (`pwsh`, `powershell`, `bash`, `sh`, `python`, `py`, `node`, `cmd`), its first script word, else its `-c`/`-Command`/`/c`.

  For `uv`, `uv run` plus its target (with the script rule when the target is `python`); for `cargo`, the subcommand after any `+toolchain`; for any other program, its first word that is no flag, path or file name. An absolute script path shows as `.../<name>`.

  **A commit's nested gates**: a run whose `queue` or `release` says `commit: true`, or, older than that flag, whose command's first words are `git commit`, is a commit run. With gates nested in it, all of them released, the commit is not one family: each nested gate counts in its own repo and family by its own `release`, and the commit's `wallSeconds` minus the sum of its nested gates' is its **uncovered share**.

  A commit with a covered or lent nested gate has no time to take out of its wall seconds: its whole `wallSeconds` counts in `git commit`, truly local, no `git commit (ungated hooks)` row is added for it, and the footer counts it under `commits with covered hook gates, share not split`. That gate still counts in its family with no seconds.

  The uncovered share is reported as the row `git commit (ungated hooks)` in the state blocked on work, its blocker `ungated hook commands in the repo's git hooks`, since gating them is a change in that repo. No row is added when the share is 0 s, or when the commit's `release` has no `wallSeconds`. A commit with no nested gate stays in the `git commit` family, truly local.

  **A routed commit stage**: a commit whose `release` carries a `stage` with any outcome but `fellBack` ran its hooks on a builder: it counts as one routed run with the stage's seconds, and its own `wallSeconds` still count as local seconds; `commitSplit` gives `routedStages` and `stageSeconds` per repo.
- **Per (repo, family), heavy runs only**: local, routed, unfinished and covered counts; total and median local `wallSeconds`; median routed `wallSeconds`; local verdicts; `notRouted` values, leaving out `no pattern`, the token the gate writes on a queue line for a command no pattern of its repo matched; fallback reasons. Sorted by total local seconds.

  The `--json` output's `commitSplit` key gives, per repo, the heavy commit runs read (`commits`), how many had a nested gate, their uncovered seconds, how many were not split for a covered hook gate, and how many gates each link method found; the footer gives both link counts and the unsplit count for the whole window.
- **The `--local` runs** of every kind, by repo, family and `reason`, a gate nested in a commit included.
- **Parity fallbacks: what was missing**: over runs of every kind, how often each repo's need was missing and what the builder had (`Repo`, `Needs`, `Has`, `Count`; a pair's sibling's need counts under the sibling), from `missing` on `fallback` lines and `fellBackMissing` on releases.

  The table follows the `--local` table and is left out when empty; the `--json` output's key is `missing`.

The report names repos and families only: it never prints a `cwd`, `log`, `host` or `key`, free-text reasons have absolute paths replaced by `<path>`, and replaces every builder name `remote.json` lists with `{builder}`. The repo is public, so keep it that way in the note.

**The archive keeps only `release` lines, and a release carries the run's routing facts**: `notRouted` and `reason` as its `queue` says them, `fellBack` with one reason per fallback attempt, `fellBackMissing` with what a parity refusal among them found missing, `balanced` (the builders a routed run's decision scored, unread by the census), `parentPid` as its `take` says it, and `sentWords` (the text the repo's patterns were asked about, which the census does not read; the `route-local-runs` watcher does), `notRouted` being `no pattern` for a command none matched.

So the `notRouted` cells, the fallback reasons and the `--local` table cover every run journalled since, archived or not. A run released before the gate wrote them onto its release keeps none: judge its family from its commands, not from an empty `notRouted` cell.

## Sort every heavy family with local runs

Read `remote.json` (`%LOCALAPPDATA%\gate\remote.json`) and each repo's `.gate/local.toml` under its main checkout, read-only, and compare the local runs' commands with the repo's patterns: `remote.json`'s, or the lists of the repo's `.gate/routing.toml` for each system it declares when `repoRouting` consents to `patterns`. Never quote a host, address or user from `remote.json`.

| State | Evidence that puts a family there | The note names |
|---|---|---|
| **ready to route** | No `notRouted` reason left, or one a config change removes: a pattern the repo lacks (in its `.gate/routing.toml` when its patterns live there, else in `remote.json`), an `outputs` glob, or an `inputs` glob (in the repo's `.gate/routing.toml` when `repoRouting` consents, else in `remote.json`). A family that already routes and whose local runs carry no reason is here too, with no change. | The config change, or "routes already". |
| **blocked on work** | A reason work can remove: a tool or SDK the builder lacks, a fallback reason that repeats, an outputs list that would need to grow, a `--local` reason showing a routing gap, a window or GL the desktop route can serve. | The blocker in one line, with the run count. |
| **truly local** | The command names this PC's own state (its WSL state, an install into this PC's folders, a rig or measurement of this PC's own processes, a `git` command, or a `prek` one naming no files, writing this checkout's refs, a `git commit` with no gate nested in it), or its local median is shorter than what routing adds. | The reason. For the time case: the same repo's routed median minus local median of a comparable family, and which family. |

A reason work can remove never makes a family truly local: it is a blocker to book. A one-off scratch command (a `.tmp/` script, a probe project) is sorted like the command it wraps, and needs no booking when nothing in the repo runs it again.

## Book each finding

| State | Booked as |
|---|---|
| ready to route | The `remote.json` change (back the file up first, change only the repo's keys, as routing-a-repo.md says), an inbox request to the repo for a pattern that lives in its `.gate/routing.toml`, or an issue in the project `Remote`, placed by the release fence (`gate-nextup`, "Plan and tracker"). |
| blocked on work | A GATE issue on the gate repo's routing path, High only for breakage and else labelled `to-place` (the same fence), citing the runs (repo, family, counts, window). |
| truly local | The repo's `.gate/local.toml` pattern, or a row in routing-a-repo.md's table, with the reason. `git`, and a `prek` that names no files, need neither: they stay local silently. A `prek run --files` or `--all-files` routes on a pattern like any command. A `git commit (ungated hooks)` row is never truly local: it is booked like any blocked-on-work family, in the repo whose hooks run ungated. |

## The note

`docs/research/YYYY-MM-DD-local-run-census.md`, holding:

1. The window and what the journal held for it (the report's closing lines).
2. The heavy-family table, the `--local` table and, when printed, the parity fallbacks table, as the script printed them.
3. `## Sort`: every heavy family with local runs, its state and its evidence in one line. Families that share one state and one reason may share a row that names each of them.
4. `## Bookings`: each booking made (issue, config change or `local.toml` line), filled by whoever books.

A private repo that no tracked file here names yet (`gh repo view <url> --json visibility`, then `git grep`) is written "private repo A", its `--local` rows collapse into one, and its script names and reasons are left out. An issue's title never names it either, since the plan snapshot publishes titles.

## Common mistakes

- Reading an empty `notRouted` cell as "no reason": a run released before the gate copied its routing facts onto its `release` keeps none.
- Comparing a local median with the routed median of a different repo: routing overhead differs per repo (push size, outputs, builder).
- Sorting a whole family by its routed runs: a family that routes can still hold a local sub-command (a `--no-run` rig build, a Windows-only project) that needs its own state.
- Sorting a `git commit` as one local family when a gate is nested in it: the nested gate is its own family, and the commit keeps only the share no gate covers.
- Copying a raw command into the note: commands hold machine paths; use the family and describe the rest.
