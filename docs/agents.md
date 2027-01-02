# Calling gate from an agent

How an agent (or a script, or a git hook) runs a busy command through gate: test suites, builds, formatters, runs of a game engine with no window (such as Godot with `--headless`), and a `git commit`, `git push` or `prek run` whose hooks build, test or format.

gate gives the command a machine-wide slot, so parallel sessions take the cores in turn, watches it for stalls and runaway time, and may run it on a builder. Setting gate up is [getting-started.md](https://github.com/leftos/gate/blob/main/docs/getting-started.md); the full behaviour is [design.md](https://github.com/leftos/gate/blob/main/docs/design.md).

A repo's agent instructions carry the short block at the end of this page.

The installed gate prints this page: `pwsh -NoProfile -File tools/gate.ps1 help agents`.

## How to call it

Always through the repo's launcher, `tools/gate.ps1`, a copy of the file in gate's repo (https://github.com/leftos/gate):

```
pwsh -NoProfile -File tools/gate.ps1 run --log .tmp/<name>.log --timeout <seconds> --slot heavy|light|critical|none [--alone] [--stall <seconds>] [--tail <lines>] [--no-markers] [--env NAME[=value]] [--godot <x.y.z>] [--builder <host>] [--os windows|macos] [--desktop hidden] [--lock <name>] [--bring-tracked <glob>] [--local] [--reason "<why>"] [--cd <folder>] [--state-dir <path>] -- <command...>
pwsh -NoProfile -File tools/gate.ps1 stop-tree <pid>
```

`--log`, `--timeout`, `--slot` and the command are required. `--state-dir <path>` (or `GATE_STATE_DIR`) uses another [state root](https://github.com/leftos/gate/blob/main/docs/GLOSSARY.md) than `%LOCALAPPDATA%\gate\v1`; an ordinary call leaves it out.

The PowerShell spelling (`-Log`, `-TimeoutSeconds`, `-Slot`) is also accepted. Nothing calls `gate.exe` directly: the launcher hands every call to the installed `gate.exe`, and on a machine or a fresh clone without one it says `gate: no gate.exe found; running the command without slots or watchdog` and runs the command itself. The launcher with no arguments prints the usage.

A command the launcher runs itself runs at normal priority, with no slot, log, tail or watchdog. To lower it by hand, run `(Get-Process -Id $PID).PriorityClass = 'BelowNormal'; <command>` in PowerShell or `nice -n 10 <command>` in Bash. An MSBuild node or test server left from an earlier build keeps its own priority, so run `dotnet build-server shutdown` first when that matters.

A repo with no launcher yet gets one by copying `tools/gate.ps1` from gate's repo into its own `tools/` folder, unchanged.

A routed run does not carry the caller's environment. `--env NAME=value` sets a variable for the command whether it routes or not, and a bare `--env NAME` forwards the caller's value, the form for a secret.

The gate reads a value as the calling shell delivers it, so quote it as the calling shell needs: in Bash, an unquoted backslash is an escape the shell removes before the gate sees it (`--env X=C:\Windows\x.exe` arrives as `C:Windowsx.exe`), so write `--env 'X=C:\Windows\x.exe'` or use forward slashes.

A routed run sends a value that is one whole drive-absolute path inside the worktree, or a pair's sibling, as that file's path in the builder's work folder, and says which variables it moved. A list with `;`, a relative path or a path outside the worktree goes as given.

A gitignored folder such as `.tmp` may not exist in the builder's copy, so the command creates it before writing there, and a file it writes there comes back only through one of the repo's outputs globs.

Start a windowed program nobody is meant to look at with `--desktop hidden`, so it neither covers the owner's work nor takes the focus. A command that needs input or the foreground does not work there. Where the repo allows it, the same option lets the run go to a builder, `--os macos` included.

### Commits and pushes

A gated commit holds a slot for all of its hooks: `--slot light` when the hooks only check the staged files, `--slot heavy` when they build or test across cores. A commit on `--slot none` takes a light slot and says `gate: a commit's hooks take a slot: pass --slot heavy or --slot light`.

A push whose pre-push hooks build or test is gated on `--slot heavy`, unless each of those hooks calls the launcher itself, when the push runs bare.

Write a commit's message to a file new to that commit and pass it with `-F`, so a failed write can never ship an earlier commit's message. An agent writes the file in one turn and starts the gated commit in a later one, once the write has succeeded, never both in one parallel batch.

## Choosing the slot

- **Heavy:** the command itself fans out across cores: a build, `dotnet publish`, an unfiltered `dotnet test`, `cargo nextest run`, `cargo test`, a whole-repo formatter, a test run that builds first.
- **Light:** the command keeps one or two threads busy for its whole run: a test run filtered to one class with no build, one run of a game engine with no window, a linter on a small project, a script. A light command gate has seen finish quickly (at least 5 recorded runs, p90 of 60 s or less) may take one extra light slot when the others are taken, at light counts of 3 or more, and says `gate: started on the light slot kept for short runs: ...`.
- **None:** the command only dispatches or watches remote work and keeps no core busy: `gh run watch`, a deploy that polls. It takes no slot and waits on nothing.
- **When unsure, heavy.** A light command on a heavy slot only wastes capacity; a heavy command on a light slot oversubscribes the machine. A light command kept on heavy holds a slot others wait for, so follow the cores hint. A light run routes as a heavy one does, unless gate has learned that it is faster here.
- **Critical:** only for a run that load would skew, such as a profiling or timing measurement, never for a test run. See [Critical requests](#critical-requests), and [Measuring on a builder](#measuring-on-a-builder) to measure on a builder.

The slot is the caller's judgement of the command's load, not of its importance. The cores hint after a run corrects it ([Reading the result](#reading-the-result)).

## `--local` and `--reason`

Gate a command as usual and let gate decide where it runs. A command that a repo's patterns match but gate keeps here says why, `gate: not routed: <why>`; a command no pattern matches, or one in a repo `remote.json` does not list, stays here without a line, so silence never means it routed. A long one that no pattern matches is refused instead ([A long command that no pattern routes](#a-long-command-that-no-pattern-routes)).

**Never add `--local` unless that command was tried routed and failed**, or gate refused it as too long to run here and only this PC can run it. Then rerun locally only what failed, with the narrowest command that reproduces it, and report the routed failure as a GitHub issue on gate's repo: the command, gate's lines, the log and what the local rerun showed. A command that must stay local is declared in the repo's `.gate/local.toml`, so callers never carry the flag.

A routed run brings back what the command left in the worktree: tracked edits and untracked files git does not ignore come back after the run, passed or failed. Ignored files (build output) come back only through the repo's `outputs` globs, which are `remote.json`'s or, once it consents, those of the repo's `.gate/routing.toml` (`gate check` says which).

A formatter or a code generator therefore routes like any other command, and its rewrites land in the worktree. A command that commits on the builder gets its changes back as uncommitted files, without the commits, and one that leaves `HEAD` on another commit gets none back; a `gate: remote ...` line says which.

Those rewrites come with the sync-back (`gate: syncing back from <builder>`), never as outputs, so `gate-remote-outputs: 0` is normal for a formatter. CSharpier's `Formatted N files` counts the files it visited, not the files it changed.

A file a command writes under an ignored folder, such as `--out .tmp/report.txt`, comes back only once a glob names it: `gate remote add outputs <repo> '.tmp/report.txt'` for a passing run, `gate remote add failureOutputs <repo> '<glob>'` for a failed one.

A repo with no `outputs` list brings back `**/bin/**` and `**/.godot/mono/temp/bin/**` (a cargo command its built exes, dlls and pdbs) and loses those defaults once it has a list, so its first `add` names the ones it needs too. `jq '.outputs["<repo>"]' "$LOCALAPPDATA/gate/remote.json"` shows the list, `null` meaning the defaults. Where the repo's own `.gate/routing.toml` gives the list, edit that file instead.

A `--local` run, a `--slot critical` run and an `--alone` run each need `--reason "<why>"`, a free-text reason that gate records; `--reason` is accepted on any run. Every `--local` run is journalled with its reason. A missing or blank reason exits 2 with nothing queued: `gate: --local needs --reason "<why>"`, `gate: --slot critical needs --reason "<why>"`, `gate: --local and --slot critical need --reason "<why>"` or `gate: --reason must not be empty`.

A command run through gate reaches a builder's work folder only when it matches one of the repo's routing patterns; a commit's hook stage and `gate warm` are the exceptions. A probe no pattern names stays here and reads or changes this PC's tree: always `git status`, since git never routes by pattern, and usually `cargo clean` or `touch`.

In a routed run's log, the command's own lines carry the builder's clock.

### A long command that no pattern routes

In a repo `remote.json` lists, a heavy or light run that no pattern of the repo matches is refused when it is too long to run here: exit 2 before anything queues. A command whose usual time here is over 60 s is refused whatever its `--timeout`; one with no passing run on record here is refused when its `--timeout` is over 120 s. The line is one of these:

```
gate: refused: this command usually takes about <time> here, and no pattern of remote.json sends it to a builder; <how>
gate: refused: this command is new here and asks for a timeout of <n> s, and no pattern of remote.json sends it to a builder; if it is short, pass --timeout 120 or less; else <how>
```

`<how>` reads `make it run on a builder (a tracked script, or one in .tmp/routed/<name>/, that uses only paths inside the worktree) and add its pattern with: gate remote add repos <repo> "<pattern>"; or, if only this PC can run it, pass --local --reason "<why>"`. For a repo whose `repoRouting` names `patterns`, in a worktree whose own `.gate/routing.toml` declares `patterns.windows`, it says `and add its pattern to patterns in .gate/routing.toml` instead of naming `gate remote add`.

Take the first of these that fits:

1. **It is short.** Pass `--timeout 120` or less (with `auto:<seconds>`, the floor counts). This helps only a command with no passing run here; one whose usual time is over 60 s is not short.
2. **It can run on a builder.** Put it in a tracked script, or one in `.tmp/routed/<name>/`, that uses only paths inside the worktree, add its pattern where the refusal says (the `gate remote add` line, or `patterns` in `.gate/routing.toml`), and run it again.
3. **Only this PC can run it.** Pass `--local --reason "<why>"` with the real reason. A command that always has to stay here goes in the repo's `.gate/local.toml`, which also keeps it from being refused.

[design.md, Routing](https://github.com/leftos/gate/blob/main/docs/design.md#routing) lists the runs that are never refused.

## Worktrees and `--cd`

A worktree's command is gated with `--cd <worktree root>`, from wherever the shell sits:

```
pwsh -NoProfile -File {worktree}/tools/gate.ps1 run --cd {worktree} --log .tmp/build.log --slot heavy --timeout 600 -- dotnet build
```

`--cd` runs the command in that folder and routes from it. A relative `--log` resolves against the `--cd` folder, so the log above is `{worktree}/.tmp/build.log`; an absolute `--log` is used as given. A relative `--state-dir` stays the caller's.

Never name a worktree's paths from the main checkout without `--cd`: gate judges such paths outside the worktree, runs the command here and says `gate: not routed: the command works in <tree>; run it with --cd <tree>`.

## One suite under two Godot versions

`--godot <x.y.z>` runs the command on a builder with that Godot install, in place of the repo's Godot pins, so one checkout can run its suite once per engine: gate once with each version, each with its own `--log`. The command sees `GODOT_PATH` naming the version.

A `--godot` run never runs on this PC, so it cannot take `--local`, and it fails when no builder has the version. It picks the engine only: a C# project still builds with the `Godot.NET.Sdk` version it names.

Runs of one worktree share its one work folder on the builder, `.godot` included, and take turns on it. To keep each engine's import state apart, or to run both at once, use a worktree per engine.

## Windows or macOS behaviour

A test can need Windows or macOS behaviour that its project's target framework does not show. Either run it with `--os windows|macos`, or have the repo list its paths in `.gate/windows.toml`, which keeps every change touching them off the macOS builder ([routing-a-repo.md, Windows-only projects](https://github.com/leftos/gate/blob/main/docs/routing-a-repo.md#a-repo-with-windows-only-projects-its-commands-do-not-name)). Never add `--local` for that reason.

An `--os` run goes only to a builder of that OS, never to this PC. It is refused (exit 2) when it cannot route, and fails (exit 1) when no such builder runs it. It cannot take `--builder` or `--local` ([design.md, Routing](https://github.com/leftos/gate/blob/main/docs/design.md#routing), OS pick).

## Sequences of gate runs

Several gate runs in a row (a CI recipe split into routed steps, a list of setup steps) go in one script, started as one background command, running one gate at a time per worktree.

- Killing the background shell does not stop the script on Windows: its later steps keep starting gate runs. Stop it with `pwsh -NoProfile -File tools/gate.ps1 stop-tree <the script's pid>`.
- A file the script copies into a tree for the run is removed by a `trap '...' EXIT`, so a stopped run leaves nothing behind.
- After shells are killed, look for surviving scripts before starting the sequence again, and stop-tree each one.
- **gate refuses to start for a script that lost its caller.** When the walk up its ancestors ends at a shell running a script or a command whose parent is gone, it exits 2 with `gate: refused: the script that started this gate lost its caller (<image> <pid>, whose parent <ppid> is gone); ...`, then a line naming every process of that walk. A gate started inside another gate's command is never refused by this check.

  The shells that count are `bash`, `sh`, `zsh` and `dash` with `-c` or a script, `pwsh` and `powershell` with `-File`, `-Command`, `-EncodedCommand` or a script (never with `-NoExit`), and `cmd` with `/c` or `/r`. An interactive shell whose parent is gone still starts gates, and an ancestor gate cannot read refuses nothing. A script meant to outlive its caller (`nohup`) can therefore not start gates: run it from a live caller as one background command.

  So a killed sequence's running step finishes under its own ceiling and every later step is refused. **Never stop-tree the pid this line names**: it is an ancestor of the refused gate, so the agent reading the line may sit inside that tree and would end itself.
- In a Git Bash script, a `cmd` call needs `//c` (or `MSYS_NO_PATHCONV=1`), or the shell turns `/c` into a path.

## Passing the command's arguments

The words after `--` reach the command exactly as `gate.exe` received them. From Git Bash they pass whole. From pwsh, quote any word that starts with `-` and holds `:` or `.`: pwsh splits such an unquoted word before `gate.exe` starts, and gate cannot tell.

- After the first bare `--`, an unquoted word that starts with `-` and a letter or `_` is cut after the `:` that ends its name: `-p:Name=Value` becomes `-p:` and `Name=Value`.
- With or without `--`, it is cut at `.`, `[`, `,`, `(` or `{`: `-Log=out.txt` becomes `-Log=out` and `.txt`.
- A word that starts with an en dash is split the same way.

What works from pwsh:

- quoting the word (`'-p:Name=Value'`, `"-Log=out.txt"`) or only its value (`-Log="out.txt"`);
- a backtick before the leading dash (`` `-p:Name=Value ``), though not one before the `=` or `:`;
- splatting an array of the words (`-- dotnet build @words`);
- putting `--%` before the `--`, which passes every later word as written, so a `$variable` after it is not expanded.

A `.cmd` or `.bat` command runs through `cmd.exe` with its words quoted for it. A word holding a line break, or a `%NAME%` of a variable that is set, is refused with exit 2 before any slot is queued ([design.md, Command launching](https://github.com/leftos/gate/blob/main/docs/design.md#command-launching)).

## Critical requests

A critical gate waits for the gates ahead of it, takes every heavy slot, all but a couple of light slots and the extra light slot kept for short runs, and runs its command at High priority. It may wait there for the one short run holding that slot. Heavy gates that arrive after it wait behind it. Critical requests run one at a time, in arrival order. A critical gate holds up every other session's builds and tests until it ends, so it is never used to jump the queue.

Light gates that arrive after it start freely until it holds its heavy slots, then only into the light slots it leaves free. One whose command has at least 5 recorded runs and a p90 of 60 s or less may also start while the request waits for longer light runs, on a free light slot or on the slot kept for short runs.

A critical gate started inside a heavy or light gate's command is refused with exit 2, since it would wait for its parent's slot for good: run it outside that gate.

`--alone` (with `--slot critical` and `--reason "<why>"`) also takes the light slots a plain critical gate leaves free: it waits for every running gate, later heavy gates queue behind it, and once it holds its heavy slots it leaves no light slot beside it, though a light command that short may still start ahead of it while a longer light run keeps it waiting. It is for a profiling or timing measurement, never an ordinary test.

It logs a load snapshot before and after the command, since processes outside any gate keep running. It is refused with exit 2 on any other slot (`gate: --alone needs --slot critical`) or from inside a gate's command ([design.md, Critical drain and nesting](https://github.com/leftos/gate/blob/main/docs/design.md#critical-drain-and-nesting)).

A critical gate holds this PC, unless it is given `--builder` or `--os`.

## Measuring on a builder

A measurement can run on a builder that has nothing else of gate's beside it:

```
pwsh -NoProfile -File tools/gate.ps1 run --log .tmp/<name>.log --timeout <at most 600> --slot critical --alone --builder <host> --reason "<why>" -- <command...>
```

`--os windows|macos` goes in place of `--builder <host>`. `--desktop hidden` works with either; a command that needs a shown desktop is refused.

- It holds the whole builder: it waits for the work running there to end (up to 30 minutes, its other waits on this PC included), then has at most 10 minutes. A `--timeout` above 600 is refused.
- It never runs on this PC instead. If it cannot run on the builder, it ends as not run.
- The repo opts in: the command matches a pattern of the top-level `critical` table of `remote.json` **and** an ordinary pattern of that builder. Add one with `gate remote add critical <repo> "<pattern>"`.
- Build with an ordinary run on that builder first: the 10 minutes cover the checkout and any build.
- The log says the builder's load just before and just after the command.
- Meanwhile other runs use another builder, or take a slot on the held one once the hold ends, at most 90 minutes behind holds in all; a commit's checks wait up to 60 s, then run on this PC.

The full behaviour is [design.md, A critical run's hold of a builder](https://github.com/leftos/gate/blob/main/docs/design.md#a-critical-runs-hold-of-a-builder).

## Project wrappers

A project's own wrapper (a `test-all` script, a task runner recipe) counts as a gate call only when it calls the launcher, `tools/gate.ps1`, itself. Check before trusting one.

A script that runs each of its busy commands through the launcher runs bare, with no gate around it: under an outer gate its inner gates are covered by the outer slot, and a covered gate never routes to a builder, so every command it could have sent away stays on this machine.

## Reading the result

The command's output goes to the log. The console gets gate's own lines and the last lines of a local run's output (a routed run's output shows as it goes). The last line is the verdict:

- `gate: passed in <s> s (...). Full output: <log>`, or `gate: passed in <s> s on <builder> (...). Full output: <log>` for a routed run;
- `gate: FAILED (status <n>). Full output: <log>`, or `gate: FAILED (status <n>) on <builder>. Full output: <log>` for a routed run.

A run's own verdict line without `on <builder>` means its command ran on this PC, though a commit's hooks may still have run on a builder. Such a line further up in a routed run's output comes from a gate nested in its command, which ran on the builder.

**The verdict reads failure markers as well as the exit status.** A command that exits 0 but whose log holds a marker line fails with status 1 and `gate: command exited 0 but its log reports a failure -> <log>`, and the marker lines are printed.

The markers, matched per line ignoring case: `Build FAILED.` at the start of a line, `error CS<digits>`, `: error `, `Test run summary: Failed!`, `No test projects were found`, `failed: <n>` with `n` above 0, and gate's own `gate: TIMED OUT`, `STALLED`, `BACKSTOP`, `TRANSFER TIMED OUT` and `TRANSFER FAILED` lines.

The word "fail" alone matches none of them. A passing suite whose tests print an error path's message (`<name>: error <text>`) does; such a run takes `--no-markers`, which makes the command's status the whole verdict.

**The log stamps and tags every line**, routed runs included: `<time> <tag> <text>`, where the tag is `out` (the command's standard output), `err` (its standard error) or `gat` (gate's own lines and its process lines).

A search of a log therefore never anchors at the line start: `rg ' gat gate: (STALLED|TIMED OUT|BACKSTOP)' <log>` finds the kill lines, and `rg ' (out|err) ' <log>` shows only the command's own output ([design.md, Log and tail](https://github.com/leftos/gate/blob/main/docs/design.md#log-and-tail)).

The process lines are `gate pid= ppid=`, `spawn pid= ppid= <image>` and `exit pid= code= ran=`, for the processes of the command: on Windows each one, while on a macOS builder one shorter than its 10 ms look, or one that leaves the process group, can be missing, and another Unix lists only the command itself. Standard error is interleaved in the log where it happened, so there is no `<log>.err` file. The console output carries no stamps and no process lines.

**CPU figures are in the log alone.** A run on this PC ends its log, before the verdict, with `gate: cpu by program: cl.exe 34.5 s in 12, link.exe 3.2 s in 1` (the programs that used the most) and `gate: cpu 41.3 s (user 38.0 s, system 3.3 s), 37 processes`. A Windows exit line also gives that process's own `cpu=`. A routed run's log has the second line too (`at least 37 processes` from a macOS builder, which gives none for a run it killed or a signal ended), and a Windows builder's process lines end with the first.

Use them to compare two versions of a suite. Run the two side by side on one machine, since CPU time moves with load too, and read the process count as the steadier figure.

The hint lines, said before the verdict, each ask for an action:

- **The cores hint**, when the slot did not fit: `gate: used 7.4 cores on average (peak 15, 9.3 free) on a light slot; work that keeps more than 2 busy belongs on heavy`, `... on a heavy slot; work that keeps under 1.5 busy fits on light`, or `... on no slot; work that keeps 1.5 or more busy belongs on light or heavy`. A commit's hint names its hooks: `gate: the commit's hooks used ...`.

  The next run of the same command uses the slot the line names, and the repo's docs or scripts that set that command's slot are corrected in the same change.
- **The ceiling hint**, `gate: the ceiling <n> is below this command's load-adjusted p90 of <p90>`: the `--timeout` is shorter than the command's usual runs; raise it, or give `--timeout auto:<seconds>`, which raises it from the command's history and says `gate: ceiling <n> (3x ... p99 of ..., above the given <floor>)`.
- **The hang hint**, `gate: still running after <time>, <k>x its usual p90 of <p90>; <phase> for <time>`: the run is far past its usual time. It kills nothing.
- `gate: refused: this command ... no pattern of remote.json sends it to a builder ...` means nothing ran ([A long command that no pattern routes](#a-long-command-that-no-pattern-routes)).
- `gate: not routed: <why>` says why a matched command ran here, such as `faster here: about <time> here, <builder> about <time>` for a light run proven faster on this PC.
- `gate: remote <builder> <reason>; running here` (or `; trying <next builder>`, with `again` for one that was unreachable earlier) says a routed run fell back; `version` means the builder needs a `gate push`.

## Never sleep or poll a run

Run a long gate as a background command and wait for its completion notice; the verdict is its last line. Never `sleep` to wait for a gate, and never loop on its log for a line: a loop that matches only the success line spins to its own timeout when the run fails. Read the log once the run has ended, or when a decision needs a fact before then.

A gated command carries no `nice`, priority class or other priority setting of its own: gate runs it at below-normal priority, and a critical gate at High.

## Stalls and exit codes

**The stall window is 120 s** by default (`--stall <seconds>` sets it): a command with no output, no CPU use and no new process for that long is killed as STALLED, with its whole process tree. The clock stops while a thread is caught waiting for a processor at two samples running.

A routed run is judged by its output and the builder's heartbeats: a Windows builder writes one for CPU use or a new process, a macOS builder for CPU use alone.

A command the machine starves of CPU is not idle, so it is not stalled; one starved for good ends at the timeout, as can a hung command with several timer threads on a full machine. A test suite whose hang guards are about 2 minutes takes `--stall` well above its longest guard (300 for 2-minute guards), so a hung test fails with its own message instead.

| Exit | Meaning |
|---|---|
| 0 | The command exited 0 and its log holds no failure marker. |
| `N` | The command's own non-zero status, passed through whole. |
| 1 | A failure marker in the log of a command that exited 0, or gate itself failed. |
| 2 | A usage error, a refused `.cmd` or `.bat` word, a missing `--reason`, a refused critical or `--alone` gate, a long command that no pattern routes, or a script that lost its caller. Nothing was queued. |
| 74 | A routed command exited 0, but bringing its changes or outputs back failed on every attempt (`TRANSFER FAILED`). |
| 124 | gate killed the command: STALLED, TIMED OUT, BACKSTOP or TRANSFER TIMED OUT. |
| 127 | The command could not be started. |
| `0xC000013A` | Ctrl+C stopped the gate or its command. |

The full table is [design.md, Exit codes](https://github.com/leftos/gate/blob/main/docs/design.md#exit-codes).

## For a repo's CLAUDE.md or AGENTS.md

Paste this block into the repo's agent instructions. It assumes the repo carries `tools/gate.ps1`; a repo without one copies it from gate's repo first.

````markdown
## Busy commands run through gate

Test suites, builds, formatters, game-engine runs with no window, and a `git commit`, `git push` or `prek run` whose hooks build, test or format run through the repo's gate launcher, never bare and never through `gate.exe` directly:

```
pwsh -NoProfile -File tools/gate.ps1 run --log .tmp/<name>.log --timeout <seconds> --slot heavy|light|critical|none [--reason "<why>"] [--cd <worktree root>] -- <command>
```

- `--slot heavy` when the command fans out across cores, and when unsure; `light` when it keeps one or two threads busy; `none` when it only waits on remote work; `critical` only for a timing or profiling run, never a test run.
- Never add `--local` unless the command was tried routed and failed, or gate refused it as too long to run here and only this PC can run it; `--local`, `--slot critical` and `--alone` each need `--reason "<why>"`.
- A long command that no pattern routes is refused: make it a tracked script or one in `.tmp/routed/<name>/` and ask for a pattern, pass `--timeout 120` when it is short, or `--local` with a real reason.
- A worktree's command is gated with `--cd <worktree root>`.
- The verdict is the last line, and the whole output is in the log; act on a cores hint by moving the command to the slot it names.
- Wait for a background gate's completion notice; never sleep or poll its log.
- The full rules: `pwsh -NoProfile -File tools/gate.ps1 help agents`, or https://github.com/leftos/gate/blob/main/docs/agents.md
````
