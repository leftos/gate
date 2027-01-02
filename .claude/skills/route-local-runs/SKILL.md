---
name: route-local-runs
description: Use when the local-run watch reports pending shapes, when a gate session starts and arms its watches, when a heavy or a long light gate ran on this PC that looks as if it should have routed, or when asked why a command ran locally or to sweep or fix local runs.
---

# Route local runs

A gate session keeps a background watch on the journal. When a new kind of heavy gate runs on this PC for 60 s or more, or a light one for 180 s or more, the watch ends and reports it, and the session decides that **shape** at once: routes it, books what blocks it, or records why it stays local. The owner is not asked; each `remote.json` change is listed for them afterwards.

A light run the gate itself kept here because it is proven faster here (`faster here`) is never reported.

It also reports a run of any length that was **refused** before it queued because no pattern matched it: a `--os`, `--builder`, `--lock`, `--godot` or `--desktop hidden` run never falls back here, so its caller got exit 2 and nothing ran.

A long run that no pattern matches is refused by the gate itself, with `notRouted` `long, no pattern`, and never reported: its caller comes back with a route, a timeout of 120 s or less, or a `--local` reason. So a long local run in a routed repo now carries a reason, or sits in the repo's `.gate/local.toml`, or came from a hook, and the reason is what this skill judges ("Read the reason").

The weekly `local-run-census` sorts whole families. This skill works on exact commands as they appear, and shares the census's three states.

## Arm the watch

From the main checkout, as a background command (`run_in_background`), beside the inbox watch:

```
uv run --no-project python -I .claude/skills/route-local-runs/watch_local.py watch
```

A session that has only the `REPL` tool runs the same command there with a short timeout, which moves it to the background. A shell command can be ended after 2 hours, so it adds `--hours 1.9`, reads `scan` before it arms again, and arms again on exit 1.

A shape whose every run gave a `--local` reason already settled for its repo ("Settle a reason once") is not pending and does not end the watch; a report counts such shapes and their seconds on a line of its own.

It exits 0 with a report when something is pending, and 1 after 8 hours with nothing pending; re-arm it after either, once the report is handled. A shape stays in every report until it is marked, so decide them all before re-arming. `scan` takes the same options and reports at once without waiting. State is `.tmp/local-runs-state.json`; losing it only means shapes are looked at again.

## Decide each pending shape

Read the report largest first. In it, `seconds` sums the shape's runs in this report; `routed` counts this repo's routed runs of the same family; `matched` is what the gate reports: `yes` (a pattern matched at the run and it stayed here anyway), `since` (the gate matched no pattern at the run and one matches its words now) or `no` (none matches them, or the gate gave the run no words). A repo that declares its own patterns may also read `unknown`: the gate could not tell.

`reason=` is the gate's own `notRouted` token (`none` when it gave none), or `routable under parent` when a run that gave none is a gate whose command ran gates of its own under it that said they match routing patterns; a `routable inside:` line then names those patterns, and it follows any run whose command ran such gates.

A refused shape reads `shape: refused --os windows: <the command's shape>` (a builder's name is never shown), and its block says `refused=<count>` and `notRouted=<token>` in place of the seconds and the reason. `matched=unasked` stands for one refused with `--os` or `--builder`: the gate's match knows no builder, so `nearest` may name another builder's pattern. A critical run's shape reads `refused critical --builder: …`; `notRouted=no critical pattern` says that the repo's `critical` table refused it, and `nearest` then comes from that table.

Take the first row that holds, then record the decision with `watch_local.py mark <id>... --verdict routed|local|booked --note "<why>"`, which takes several ids.

| # | The report shows | Decision |
|---|---|---|
| 1 | `STILL-LOCAL-AFTER-FIX` or `STILL-REFUSED-AFTER-FIX` | The fix did not take. Find why, book it, mark `booked`. |
| 1a | `refused=` with `notRouted=no pattern` | The caller asked for a builder no pattern sends the command to. Judge it by the clear-route test below, for the builders of the system the shape names. When it passes, add the pattern to that builder's list (the `builders` entry, or the top level for `host`; a repo that declares its own patterns takes it as "Apply a pattern", step 3, says) and mark `routed`, or `booked` for a pattern sent to the repo, until the repo has it; else book what blocks it, or tell the caller by inbox request to drop the option, and mark `booked`. |
| 1b | `refused=` with `notRouted=no desktop pattern` | The repo's `.gate/desktop.toml` has no pattern for the command. Inbox request to the caller repo, mark `booked`. |
| 1c | `refused=` with `notRouted=no critical pattern` | The caller asked for a builder to itself, and `remote.json`'s `critical` table has no pattern for the command. A real measurement (a timing or profiling run) gets a narrow pattern there, `pwsh -NoProfile -File tools/gate.ps1 remote add critical <key> "<pattern>"`. It also needs an ordinary pattern of a builder of the system the shape names: when none matches, judge and add one as in row 1a. Mark it `routed` once both match. Anything else: an inbox request telling the caller to run it as an ordinary heavy run, marked `booked`. |
| 2 | `matched=since` | Covered now. Mark `routed`, note `pattern added since`. |
| 2a | `matched=unknown` | Run `gate check` in the worktree the run was in. A bad file is an inbox request to the repo that owns it, marked `-Urgent`, as in row 5p; mark `booked`. Else, and when the folder is gone, judge by the shape alone with the later rows. |
| 3 | `fellBack=` | A route failed and fell back. Book it with the reason, mark `booked`. A `parity` reason says in parentheses what the builder lacked, when the journal has it (`needs <need>; has <has>`, or `needs <need> in <repo>; has <has>` for a pair's sibling, comma-separated). `fellBack=push` with `promisor remote` in the run's log is a partial clone missing objects, not a down builder: the run's repo can run `git backfill`, or the gate now routes it without history refs. |
| 4 | `reason=declared local` | The repo keeps it here in `.gate/local.toml`. Mark `local`, its reason there as the note. When the block also has a `routable inside:` line, book the caller as in row 5r too (mark `booked`). |
| 5 | `reason=--local: <text>` where the text names something no work can move off this PC | Mark `local`, the reason as the note. When the repo gives the same reason for other commands too, settle it once instead ("Settle a reason once"). |
| 4a | `reason=gitignored folder` | The run's folder is gitignored, so the snapshot cannot send it: scratch work. Mark `local`, note `gitignored folder`. |
| 5r | `reason=routable under parent` | A caller wrapped a command that gates its own steps in an outer gate, and those steps match routing patterns: the caller should run it bare. Inbox request to the caller repo naming the family and the `routable inside:` patterns; mark `booked`. Take row 6 instead when the outer command's other steps need this PC, such as an engine run in a window, and the routable step only builds for them: run bare, the engine would start outside the gate and its build would leave the PC that loads it. |
| 5p | `reason=routing declaration` | The `.gate/routing.toml` of the repo or a sibling cannot be read or has a problem, which keeps every run of the repo here. `gate check` there says which. Inbox request to the repo that owns the file, marked `-Urgent`, mark `booked`. |
| 5a | `reason=` any other value: `--local` with a removable reason, `sibling absent`, `gitignored input`, `another worktree`, `nothing sent`, `outside path`, `built here` | The gate said why it stayed. Book that cause, mark `booked`. |
| 5b | `matched=yes` and `reason=none` | A matching command stayed here with no reason given. Book it, mark `booked`. |
| 6 | The command drives this PC's own state: a window, a GPU session, an install into this PC's folders, a rig or measurement of its own processes, a build whose exes are started on this PC by a repo with no `outputs` for them | Mark `local`, the reason as the note. |
| 7 | The repo is `(no repo)` | No repo owns it. Mark `local`, note `no repo`. |
| 7a | The repo is not a key of `remote.json`'s `repos` and has no `patterns` consent in its `repoRouting` | **Add** one issue in the project `Remote` for the repo, labelled `to-place`, unless an open one names it, mark `booked`. |
| 8 | The shape holds `.tmp/*` | Scratch work. The shape hides the script, so read the name from the journal, and add up `seconds` across every shape of one script, counting the parts of one job (`rerun_a` to `rerun_d`) as one. Look at the script once, whatever its time: if row 6 fits, take it. Else, under 600, mark `local`, note `scratch`; at 600 or more, ask the repo by inbox to run such jobs from `.tmp/routed/<name>/`, one request per repo for all its scripts, and mark `booked`. A script no longer on disk is judged by its arguments. |
| 9 | The clear-route test below passes | Apply the pattern. Mark `routed` for one added to `remote.json`, `booked` for one sent to the repo, until the repo has it. |
| 10 | Anything else | Book what blocks the route, mark `booked`. |

### Read the reason

A `--local` reason is a claim, not a verdict. It holds when it names something no work can move: a window the owner looks at, this PC's own processes, folders or installed apps, a measurement of this PC.

It does not hold when it names a state of the files or a habit: "untracked files", "on this PC only", "small", "faster here", "scratch", "gate has no pattern yet". Untracked files travel from `.tmp/routed/<name>/` or through an `inputs` glob, which the repo lists in its own `.gate/routing.toml` once `gate remote add repoRouting <key> inputs` consents, and otherwise in `remote.json` (`gate check` in the repo says which list is used). Gate judges by itself what is faster here. Such a shape is row 5a: one inbox request to the repo, quoting the reason and saying what carries the files. A repo that gives the same weak reason again after that request is named to the owner in the batch's report.

A reason work can remove never makes a shape `local` (census, "Sort every heavy family with local runs").

### Settle a reason once

A repo that runs a family of scripts with one reason that holds for all of them (a source file that may not leave this PC) would end the watch for each new script. `watch_local.py reason <id> --note "<why>"` marks the shape `local` and settles its reason's exact text for its repo, so later shapes with only that reason are counted, not reported.

Settle only a reason that holds whatever the command is, best one the repo's own docs state as a rule. "scratch" or "short" says nothing of the next command, so such a shape is marked alone, and so is one of `(no repo)` or `(gone)`, which stand for many folders. Marking a shape of that reason `booked` or `routed` takes the settling back.

**Book by where the work sits.** A change in the caller repo (a tracked wrapper script, an `inputs` or `.gate/stage.toml` declaration) is a repo inbox request to that repo. A change in the gate or a builder is a GATE issue. One booking covers every shape with the same cause: mark them all with it.

**A GATE booking follows the release fence** (`gate-nextup`, "Plan and tracker"). Breakage, a routed run that fails or falls back where it should not, is High and worked in this session once the batch is decided. Any other cause is booked with `--label to-place` and no priority, and placed by the owner at the checkpoint.

## The clear-route test

All three must hold:

1. **The repo routes its kind.** `routed` is above 0, or `nearest` names a pattern with the same first two words; for a shell or interpreter, the same script.
2. **Nothing here needs what it makes.** It is a test, lint, check, format or analysis command, or a simulation that only prints; or it is a build, and the repo's routed builds of the same project already bring back what it makes. A script that does both counts as a build. Read the repo's `outputs` in `remote.json`. Windows outputs started on the PC must come from a Windows builder (`gate-nextup`, "What the Mac mini runs").
3. **The builder can run it.** The repo has no `.gate/local.toml` pattern for it, every tool it names is on the builder (`gate check --builder <host>`), and it reads nothing outside the worktree that `docs/routing-a-repo.md` says a repo must declare.

A repo that already routes needs no routing trial for one more pattern: the next run is the trial, and row 1 catches it.

## Apply a pattern

Routing is opt-out: a repo routes a whole verb, and keeps what must stay here in its `.gate/local.toml`, which outranks every pattern.

1. A test, lint, check or format command gets the verb's wildcard (`cargo nextest run *`, `cargo test *`, `cargo clippy *`, `cargo check *`, `dotnet test *`, `dotnet format *`), not one shape. A variation that cannot route is an opt-out, never a narrower pattern.
2. A build gets the verb's wildcard when the repo's `outputs` bring back everything this PC uses from it. Otherwise write the shape's words, each `#` as `*` and each path separator as `?`, since a run may spell it either way.
3. Run `pwsh -NoProfile -File tools/gate.ps1 remote add repos <key> "<pattern>" --dry-run`, read the line, then run it without `--dry-run`. The tool writes its own backup. `<key>` is the gate's routing key: the report's repo, except `claude-config`, whose key is `claude` (`GATE_KEYS` in `watch_local.py`); a pattern under `claude-config` is never read. `gate remote match <key> "<command>"` confirms it.

   For a repo whose `repoRouting` consents to `patterns`, that command, run in a worktree of the repo, edits its `.gate/routing.toml`, never `remote.json`, and the file is then committed. So from here it is asked for by inbox request to the repo; mark the shape `booked`.
4. For a pattern added to `remote.json`, mark the shape `routed`, the pattern as the note. If the command runs here again, the report flags it `STILL-LOCAL-AFTER-FIX`.

## Report

After a batch, one short message to the owner: each pattern added (repo and pattern), each issue booked, and how many shapes were marked `local`. Say nothing when every shape was marked `local`.

The repo is public. An issue names the repo and the family, never a raw shape, since shapes hold machine paths. Never quote a host, address or user from `remote.json`.

## Common mistakes

- Marking a shape `local` because routing it needs work. That is `booked`.
- Reporting a batch of bookings and stopping while one of them is breakage. That one is worked next.
- Adding one exact command when the verb's wildcard is what the repo needs. The next variation would then run here for a week before anyone sees it.
- Blaming a missing pattern for a run that fell back. `fellBack=` means it matched and was routed; book the fallback.
- Leaving the watch ended after a report: it does not re-arm itself.
