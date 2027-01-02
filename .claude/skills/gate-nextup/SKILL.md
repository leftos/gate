---
name: gate-nextup
description: Profile for the user-level `nextup` skill in the gate repo (the Rust gate, `gate.exe`) — loaded by `nextup` at its step 0 for this project's plan order, gates and traps. Not a loop of its own; invoke `/nextup`.
---

# gate profile for `nextup`

The generic loop is the user-level `nextup` skill; this file supplies only what is specific to the gate repo. Every unset field takes `nextup`'s no-profile default.

siblings: none
linear: gate

## Plan and tracker

- The plan lives in Linear: every task is an issue in team GATE, per `~/.claude/docs/plan-operations.md`; `docs/plans/MAIN.md` is its generated snapshot, never edited by hand.

  Project order, which is the order the queue is worked: `Design`, `gate-state move`, `Local gate`, `Remote`, `Cutover sweep`, `After cutover`, `Backlog` (claude-config's `docs/plans/gate-rust-port.md`, "Steps"). `After cutover` holds the Rust gate's new features (cores hint, learned durations, `--slot auto`), built once GATE-9 has landed.
- **What the Mac mini runs.** A route sends a repo's tests, format and lint to the Mac mini. A build whose outputs are launched on the PC afterwards stays on the Windows builder or the PC, except that a repo opted in through `crossBuild` may have it go to the Mac as a cross build of one project (`docs/routing-a-repo.md`, "A macOS builder"). On a Windows builder, a routed `dotnet build` of a project brings that project's `bin` back even when the repo's `outputs` list leaves it out (GATE-788).
- **gate ships versions, and an open release fences the work** ("Releases" below; `~/.claude/docs/plan-operations.md`, "Release fence"). A session works the items of `vNext`, and without asking only one thing more: **breakage**, meaning gate or a repo's routed runs fail today, or a test is flaky. Breakage is booked High or Urgent and joins `vNext` at once.

  Everything else that turns up (another repo's request, urgent or not, a finding, a pattern a repo would like) is **add**ed with `--label to-place` and no priority, and placed with the owner in the one round at the checkpoint. It is never booked High, since `sync-priority` puts every High issue into `vNext`.
- **The routing path goes first inside the release.** Work that gets a caller repo's runs onto a builder (a repo `remote.json` does not list yet, a command family that still runs here, a failed trial) is an issue in the project `Remote`. Once the owner has placed it in `vNext` it goes to High, so **read queue** works it before the rest of the release; one that breaks a repo's routed runs is Urgent.

  While every path item waits on another repo (Blocked, or open on another repo's work), the loop works the rest of the release in project order.
- The port is the owner's top priority. claude-config's CC-212 is its umbrella; the PowerShell gate in `~/.claude/tools/gate/` is frozen to bug fixes, which stay claude-config's.
- Routing a repo (its builder setup, `remote.json` entry, routing trial and what stays local) follows [docs/routing-a-repo.md](../../../docs/routing-a-repo.md); a trial runs the full command routed once and reruns locally only what failed.

  A new input glob goes in the repo's own `.gate/routing.toml`, with its consent from `gate remote add repoRouting <repo> inputs`; `remote.json`'s `inputs` stays for a repo without that file. For a list that file may declare (`repos` under a `patterns` consent among them), `gate remote add`, run in a worktree of the repo, edits the file, not `remote.json`, so from this repo it is asked for by inbox request.
- A request of another repo's agents that reports breakage (a healthy run killed, a route that fails, a wrong result) is created High without asking. One that asks for more (a new route, a new option, a repo's adoption) is placed by the owner like any other idea.
- A steer or a finding the item does not fix gets an **add**, in the project whose files it shares, else in `Backlog`. A change another repo needs (claude-config's launcher, docs or skills; ops-tower's use of `gate-state`) goes as a repo inbox request.
- Tracker: **triage** as plan-operations says.

## Decisions

The owner wants this project worked as autonomously as possible and holds no strong views on technical choices. The decision round settles every technical decision itself: formats, APIs, crate layout, Win32 mechanics, seams and test shape. It picks the option with the best worst case, quotes the reasoning into the brief, and **settle**s it into the issue.

A review finding or a design choice about how caller repos' runs behave (what routes, what stays local, what a builder refuses) is checked against every repo `remote.json` lists before it is dismissed or settled, not only against the repo that asked for the change. A rule that looks safe for the asking repo can send another repo's runs back to this PC.

Output text the gate prints for the agents that invoke it (its lines, refusals and failure messages) is designed by the round too, as well as the round can: the owner does not review its wording.

The owner is asked only about what they know as a user and a developer and the round cannot settle from the code: a default that changes how a caller repo's runs behave, a change to a workflow in those repos, or anything that touches their machines beyond the builders' gate setup. A feature branch counts as technical: the round decides it and says so.

The builders' setup is the session's own work, with the owner's standing permission: a session installs the toolchains and tools a routed repo needs and changes a builder's configuration (ACLs, environment variables, installs) directly over ssh, without asking and without a request to claude-config first.

A builder reboot is never part of that permission. A session asks the owner with `AskUserQuestion` before every reboot, of any builder, for any cause (a pending update, a WSL feature, a hang), so the owner can watch the machine through it. It drains the builder first and starts the reboot only once the owner says yes. Setup the session builds (a scheduled task, a prep step, an update policy) never reboots a builder on its own either.

A change to a builder's toolchains, tools, work root or git config is also made in this repo's `tools/builder/install-toolchains.ps1` in the same item, so a new builder gets the same setup. A change to the machine's provisioning (the private half) still goes to claude-config as a repo inbox note with what changed and the exact commands. The repo-is-public rule still holds: no builder host, address or user goes into a commit or an issue.

The primary goal is remote gates working for every caller repo under `X:\dev` as soon as possible. When ordering, splitting or merging the work of a release, prefer whatever routes the next repo soonest, and say the choice in one line.

Functional work comes before edge cases and hardening. The owner is the gate's only user, so new behaviour and routing more of the callers' work outrank security hardening and fixes for edge cases no caller's run hits today.

Such an item, and such a finding from a review or an invariant pass, is **add**ed with no priority (in its project, else `Backlog`) and never raised to Urgent or High. A defect that breaks or blocks a caller's routed run is not an edge case, and a flaky or timing-out test stays Urgent.

Merging is the agents' call too. Once every item under a feature marker has landed and its gates are green, the session runs `ship-to-main` on the branch and merges the feature PR without asking.

## Agents

- Explore: `Explore`. Behaviour questions about the PowerShell gate point the explorer at `~/.claude/tools/gate/` by path, and at the behaviour inventory, `docs/research/2026-10-09-powershell-gate-inventory.md`.
- Implementer: `implementer`. Review: `code-review` at `high`. No routine `security-auditor` pass: the owner is the gate's only user ("Decisions", functional work first); run one only when the owner asks.
- Concurrency ceiling: five implementers.

## Watches

Every start arms both watches as soon as this profile is loaded, before anything else in `nextup`'s step 0. They are not pre-loop hooks: a quick start arms them too.

- **Inbox.** Invoke the `monitor-inbox` skill and keep its Monitor armed for the whole run. A request that reports breakage is worked when it arrives, ahead of the queue. Any other is booked with `to-place`, and the sender is told that it waits for a place in a release.

  At a context pause, `nextup`'s checkpoint handoff takes the place of the `/handoff monitor-inbox` that skill names.
- **Local runs.** Invoke the `route-local-runs` skill and arm its watch. Each report is handled ahead of the queue, and the watch is armed again after it. A pattern added to `remote.json` is configuration and done at once, and one for a repo's own `.gate/routing.toml` goes to it by inbox request; a GATE issue it books follows the fence above.

## Pre-loop hooks

- **Weekly local-run census.** On a full start, when the newest `docs/research/*-local-run-census.md` is 7 or more days old, run the `local-run-census` skill (`.claude/skills/local-run-census/SKILL.md`) over the days since that note, and book its findings as the skill says, before the slice is cut. Its bookings join the queue like any **add**.
- **Builder .NET SDK.** On a full start, take each .NET channel this PC has (`dotnet --list-sdks`: `10.0`, `11.0`, ...) and read Microsoft's latest SDK of it with `curl -s https://builds.dotnet.microsoft.com/dotnet/release-metadata/<channel>/releases.json | jq -r '[."latest-sdk", ."support-phase"] | @tsv'`. Leave out a channel whose phase is `eol`.

  Compare each with the pins in `tools/builder/install-toolchains.ps1` and `tools/builder/install-macos.sh` and with `dotnet --list-sdks` on each builder over ssh. A channel this PC has and the builders lack counts as behind: a repo with no SDK pin needs this PC's newest major there.

  When a pin or a builder is behind, book the bump with `--label ships-when-ready`, which the fence lets through without holding the cut, and work it: the pins and their hashes, `tools/builder/test-install-macos.sh` and `docs/routing-a-repo.md` in one commit, then the changed installer step on every builder ("Reinstall"). A fetch that fails is said in one line and skipped. The builders keep SDK 8 while a caller repo still targets `net8.0`.
- **Trade testing and Rust lessons with the other projects.** On a full start, run the user-level `conventions-sync` skill once with `--stack testing,rust`, before the queue is read. When it changed anything, `docs/TESTING_CONVENTIONS.md`, `docs/RUST_CONVENTIONS.md` and their `docs/.conventions-sync-<stack>.json` ledgers land on `main` as their own `docs:` commit, staged by name, before the first worktree is cut; the skill commits its side of `~/.claude` itself. The repo is public, so a rule's origin in a private project reads "another project".

## Gates

test mode: unstable

stable milestone: Cutover sweep

The stretch runs through the remote cutover and the caller sweep: the open issues of the projects `Remote` up to GATE-46 and `Cutover sweep`; /nextup suggests `stable` once `Cutover sweep` is done. What ships is guarded by the release step, not by each item's tests. The release step is the reinstall: `gate.exe` is the live gate every session's builds and tests run through, so the reinstall ("Reinstall" below) runs only after the full suite passed on the commit being installed.

Every command runs through the launcher: `pwsh -NoProfile -File tools/gate.ps1 -Log .tmp/<name>.log -TimeoutSeconds <n> -Slot heavy|light|critical -- <command>`. Tests run with cargo-nextest; its `--profile` picks a nextest config profile, so the cargo build profile is `--cargo-profile test-release`. The workspace has no doctests.

| The diff touches | Gate commands |
|---|---|
| any Rust | `-Slot light -- cargo fmt --all --check`, then `-Slot heavy -TimeoutSeconds 900 -- cargo clippy --workspace --all-targets --all-features --profile test-release -- -D warnings`, then the same clippy without `--all-features` (the build `gate.exe` ships; code that names a `test-seams` item outside its `cfg` compiles only with the feature), then the tests below |
| `crates/gate-box-unix/` | also, on the Mac builder, since its `cfg(unix)` code compiles on a Unix machine only: the crate's clippy and its tests, by the commands of [docs/test-map.md](../../../docs/test-map.md)'s gate-box-unix filterset row (clippy with `--profile test-release` added); both run clean |

The tests, by test mode:

- **unstable** (now): each item's last gate runs its reached tests, the tests its change reaches, from [docs/test-map.md](../../../docs/test-map.md): `-Slot heavy -TimeoutSeconds 900 -- cargo nextest run --workspace --all-features --cargo-profile test-release -E '<the union of the filtersets of every row the diff touches>'`; a diff that touches a central file, or a file the map does not list, runs the full suite.

  The brief writes that union from exactly the rows its diff touches, with no module added for safety, and each step's proving command runs the step's named tests alone: on a PC whose heavy slots other gates share, every extra module in a reached set costs minutes of wall time.

  The full suite, `-Slot heavy -TimeoutSeconds 1800 -- cargo nextest run --workspace --all-features --cargo-profile test-release --no-fail-fast` (`--all-features` builds the black-box suite, which needs the `test-seams` feature), runs before every reinstall (the release step), before every push (an unstable repo pushes only at the /nextup checkpoint or a `monitor-inbox` Ship), and before a cutover or a feature-branch merge; a red full run holds them and becomes the next item, Urgent.
- **stable**: each item runs the full suite as its last gate. A step's proving loop still narrows to the test map.

The map is kept true by the docs sweep: an item that adds a suite module, a seam flag or a source area adds its row.

A test that asserts on timing must hold on a busy machine: no wall-clock bound a loaded PC can cross (the PowerShell suite's CC-209 is what this avoids). A test that needs the machine alone is marked `#[ignore = "needs the machine alone: run with -Slot critical and --ignored"]` and named here.

A case that fails once and passes alone, or runs to nextest's per-case limit, is never a known red left in the backlog: its issue is booked or raised Urgent at once and is worked next (the `load-proof-tests` skill, "A flaky or timing-out test is Urgent"). A brief may name such a case as not the implementer's for that one run only.

Before working a flake seen in a worktree's run, check that the run's base holds the case's latest fix: `git log -S '<the failure text>'` finds the commit that last changed it, and `git merge-base --is-ancestor <fix> <base>` says whether the tree has it. GATE-760 was GATE-754's flake, seen in a tree cut before GATE-754 landed.

A routed suite case that ends -1 (0xFFFFFFFF) or ABORTs with no output was ended from outside the gate: the gate's own kills give 124, 1 or 0xC000013A, a job close gives 0 and a console close 0xC000013A. Before suspecting the case, check the journal (`%LOCALAPPDATA%\gate\v1\events*.jsonl` and `archive\`) for other repos' routed runs that overlapped it on the builder.

The machine-alone case is `stall::a_command_whose_only_work_is_a_child_outside_its_job_is_not_stalled`.

The machine-alone cases also include the escapee kill cases `stall::a_stall_kill_ends_a_child_outside_the_job_whose_launcher_has_ended`, `stall::a_stall_kill_ends_a_child_outside_the_job_whose_launcher_exited_at_once`, `ceiling::a_ceiling_kill_ends_a_child_outside_the_job_whose_launcher_has_ended` and `interrupt::a_ctrl_c_ends_a_child_outside_the_job_whose_launcher_has_ended`.

The machine-alone cases also include `remote_inputs::a_put_whose_box_works_silently_after_the_archive_is_sent_still_passes`.

`boxside::msys::tests::a_start_up_killed_beside_the_keeper_leaves_the_next_sh_working` is machine-alone on a builder: run it over plain ssh on an idle builder, never routed and never on this PC, whose long-lived MSYS processes hide the fault it proves.

`boxside::launch_stop::box_run_lets_an_elevated_session_s_inner_gate_judge_the_box_job` needs an elevated session on a builder: run it by hand over plain ssh with `--run-ignored only`, after a push of the build that carries it.

`boxside::desktop::a_gate_started_inside_a_desktop_run_takes_no_slot` skips in session 0, so every routed run skips it: when a diff touches the desktop hand-off or nesting, run it here with `-Local -Reason "the desktop inner-gate case needs an interactive session"`.

That case proves "not stalled" inside a short window, with an escapee that runs at BelowNormal and can be starved into a false STALLED. When the diff touches the watchdog, also run `-Slot critical -Reason "the watchdog timing case" -TimeoutSeconds 600 -- cargo nextest run -p gate --all-features --cargo-profile test-release --run-ignored only -E 'binary(suite)'`.

`stall::a_stall_kill_ends_a_packaged_app_the_command_started` is machine-dependent: it runs only where the first `pwsh` on PATH is the Store (WindowsApps) alias, and skips on this PC once the Store pwsh is removed. To drive it, run it through `gate.exe` directly with the alias first on PATH.

To check a timing case holds under load, run it inside `~/.claude/tools/load-burn/load-burn.ps1`, which burns every core only while it holds the machine on a critical slot. A burn takes the owner's whole PC: one burn is at most 120 s (`-TimeoutSeconds 120`), one investigation spends at most about 5 minutes of burn time in all, and a brief that allows load-burn states that budget. Anything longer is asked of the owner first.

load-burn does not starve a BelowNormal process: its critical gate runs the command at High, and Windows hands a child only Idle or BelowNormal, so a test under the burn runs at Normal beside the burners. A fault that shows only in the BelowNormal full suite is reproduced by suspending just the gate under test for seconds at a time (`NtSuspendProcess` / `NtResumeProcess` on the gate.exe the suite started), which costs no burn budget; GATE-128 was found that way.

To hold one gate's file replace for a chosen time with no load (a volume that stalls a rename), take an exclusive-handle oplock on the target file (`FSCTL_REQUEST_OPLOCK`, a read, handle and write-free caching level) and close it after the hold: the rename waits for the close. The suspend rig cannot do this, since it freezes the whole gate. GATE-1291 was found that way.

When unrelated cases on the Windows builder all end within the same half second, its ReFS work volume may have held their file calls: event 170 of `Microsoft-Windows-ReFS/Operational` gives the longest latency per file operation, by the hour.

Suspending gate.exe cannot starve a test stand-in such as `fake-ssh`: to reproduce a stand-in that gets no CPU in time, put a wrapper that delays before running the real one in place of `target\test-release\fake-ssh.exe` (an untracked build file) and restore it afterwards; GATE-488 was found that way.

The same wrapper in place of `target\test-release\fake-tool.exe`, delaying only its `pid-to` step, holds a parked git stub before it writes its pid file. A parked-run case starts other gate.exe calls before the box under test, so a rig picks the box by its seam in the command line (`--test-box-git-armed-by`), not as the first gate.exe child.

To hold a process's end open with no load (a process asked to end but not yet gone), attach as its debugger (`DebugActiveProcess`) and hold its exit-process debug event: it stays in Toolhelp and its handle stays unsignalled until the event is continued.

The debugger does not pass to the children the debuggee creates, so attach to each process itself; to catch a short-lived stand-in, watch for a file the box writes while it is still suspended, since a Toolhelp poll (about 16 ms a snapshot) misses it. GATE-694 was found that way (rig in `.tmp/map-694-rig/` while it lasts).

To hold a routed run call between the box's checkout and its start marker with no load, park the box with the box seam `--test-box-park-launch <path>` (it parks after the checkout, before the marker) and hold the PC's stop with a fake-ssh `hold <path>` step; letting each go in turn stages a PC cut before the marker whose command still runs. GATE-1191 was found that way: a call cut before the PC has read the marker fetches nothing, by design, so a case must judge its run by a line the PC logged, never by a file the box left after the gate ended.

A pid-reuse fault is reproduced by staging, not load: make a process A, start the process to be orphaned with `PROC_THREAD_ATTRIBUTE_PARENT_PROCESS` set to A (and an empty DACL through `SetSecurityInfo` when it must be one this user cannot open), end A, then let a stand-in inside the job start suspended children until one takes A's pid (2,000 to 13,000 starts here). Every Windows boot leaves csrss.exe with wininit.exe, and csrss.exe with winlogon.exe, naming a dead smss.exe as parent, and a gate that is not elevated cannot open any of them. GATE-938 was found that way.

To make a gate wait on its journal, hold the case root's journal mutex, `Local\gate-<first 8 hex of the SHA-256 of the lower-cased state path>-journal`, for under 2 s: past 2 s the gate drops the line by design. To freeze a child gate outside a journal write, take the mutex first, suspend the child, then let the mutex go; GATE-658 was settled that way.

A gate writes a slot's claim file before its journal take line, on one thread, and stamps the take line's `time` before its journal wait: a case that needs the take waits for the take line and reads the claim after it, never the reverse.

To hold a gate between its claim and its take, hold the case root's light slot before the gate starts (the case folder is `<name>-<test pid>-0`, so the hash is known once the suite process starts), take the journal mutex once the queue line appears, then let the slot go; GATE-813 was settled that way.

The suspend rig freezes a whole process and reads the process tree once per cycle: it cannot starve one thread of a gate, a case whose gate lives under one `-FreezeMs` is never frozen (use about 300 ms frozen, 20 ms running for a short case), and a child that lives less than one running burst is never frozen.

To starve a gated BelowNormal command without loading the machine, pin it and a Normal-priority `gate burn --cores 1` to one logical processor (`ProcessorAffinity`), the burner started outside any gate; the suite does so with `pin_to_one_core_at_normal` in `suite/harness.rs`, and it holds under any load.

A nested hard CPU cap was seen to let no thread wait twice running under load, so it does not starve a command reliably. Its thread reads `Ready` (waiting for a processor), which the suspend rig cannot produce: a suspended thread reads `Waiting Suspended`. A copy of gate.exe renamed (`spin.exe burn`) is a native spinner the watch does not take for a nested gate.

Starvation's signature in a stall capture or a sample trace: the job's CPU still rising but under the floor, the machine at its free floor, and the command's threads `Ready`. A starved BelowNormal thread gets only Windows' starvation boost, about 0.3% of a core. A process in a nested job object (Godot_console.exe's, for one) is a member of the command's job: its CPU counts and a kill ends it.

To stage starvation by handover, pin two threads that signal each other beside a normal-priority burner on one processor; only the command needs pinning. A rig started under a gate inherits BelowNormal, so start the inner gate at Normal, or its own samples starve.

A stall case judges the quiet time from the sample trace's `quiet_ms`, never from a short window: on a loaded builder any blocked file call crosses a 2 s one.

To starve one thread, drive the real `gate_win32` type from a scratch crate under `.tmp/` with an empty `[workspace]` table and `SuspendThread` the thread found by its name (`GetThreadDescription`, e.g. `job-memory`); GATE-812 was found that way.

A stall case whose first output byte opens the window (`--test-stall-from-output`) must not need a later step inside the window: make the line the case reads the first byte, or write a pid with the silent `pid-to` step. To starve a stand-in without changing the job's process count, put a stand-in that implements the steps the case uses, with a delay, in place of `fake-tool.exe`, rather than a wrapper that runs the real one as a child.

Holding a process's exit-process debug event does not hold the exit time `GetProcessTimes` reports, so the job memory counts it ended; to model a killed process a starved thread keeps from ending, hold its attach breakpoint instead. GATE-814 and GATE-815 were settled that way.

After `TerminateJobObject` the job's pid list and `ActiveProcesses` empty at once, while a starved member's exit time and handle signal come seconds later; after a single `TerminateProcess` the member stays listed until it exits. So an empty `process_ids()` after a job kill does not mean its processes have ended.

A load-free rig for a starved, killed process pins it to the last logical processor beside a TIME_CRITICAL spinner thread: a killed BelowNormal process then took about 5-10 s to end.

An attach-breakpoint hold that continues the breakpoint and detaches on release ends the killed process with its kill status at once (the GATE-1185 suite case's `BreakpointHeld`), while holding the exit-process event does not delay the exit time a reader sees. Holding a case's `out.log` open deadlocks a case that calls `wait_until_closed`.

The rig needs the case's gate.exe on this PC, but the launcher routes nextest to the builder: build once with `-Local -Reason "the rig needs this PC's gate.exe"` and `--no-run`, then run the suite binary directly under the rig. A fault in a parent gate's timing shows by freezing the child gate it waits on, not the parent (GATE-480). A rig that reads the case folder opens its files with delete sharing, or it causes the case's `os error 32` on folder removal itself.

A builder run over plain ssh has only a pseudo-console, so a fault that needs a real console (as the box gives a routed command) never shows there. Start such a repro with `CREATE_NEW_CONSOLE`, or route it.

To hold a process that has ended, its handle signalled, in the process list with no load, pin it to one processor and let a `TIME_CRITICAL` thread there wait on its handle and then spin: the signal hands the processor over, so the process's last thread never finishes (`EndedButListed` in the suite's `boxside/desktop/ended_but_listed.rs`). So a process list never proves a process runs: its handle does. To hold a stand-in already started, pin its thread, not the process, whose children would inherit the pinning. GATE-1494 was found that way.

Never suspend a thread during its start-up: it holds the loader lock, and the rig deadlocks itself.

`cdb -pv` plus `llvm-symbolizer --relative-address` reads a hung test's stacks without disturbing it.

The Windows builder's Win32-OpenSSH blocks forever writing its first stderr line when stderr is a pipe, so a suite case that reached the machine's real ssh there sat out the whole 120 s stall window; the suite puts a fake-ssh guard first on every case's PATH for that reason (GATE-948). On this PC the same ssh exits at once.

To probe a builder without writing files there, pass the script as `ssh {builder} "pwsh -NoProfile -NonInteractive -EncodedCommand {base64 of the UTF-16LE script}"`; a script piped into `-Command -` runs only up to its first multi-line statement and prints nothing after it. To read a builder process's stacks, write a minidump there with `MiniDumpWriteDump` from PowerShell, scp it back, delete it there, and read it here with `cdb -z` and the Win32-OpenSSH release's symbols zip.

A hold rig on a box LFS case roots on `box run`: the box's LFS checkout starts two `sh.exe` and `uname.exe`, which git-lfs waits on with no limit. `GIT_TRACE2_EVENT` reaches box children through `-Env` with an absolute builder path. Keep a hanging routed run's log before its worktree is removed: it records every process start and exit, so a hung process shows as a start with no exit. Compare the hung process's children there with a passing run of the same case first: that is how GATE-939's cause was found, a race inside git-lfs's `filter-process`, and `uname.exe` cleared. The builder's Security log keeps under an hour under load.

To count a routed case's git processes, pass a nextest target runner by `--config target.x86_64-pc-windows-msvc.runner=['pwsh','-NoProfile','-NonInteractive','-CommandWithArgs','<decode-and-run>','<base64 script>']` (pwsh 7.4+; `-EncodedCommand` refuses trailing arguments) with `--success-output immediate`; the script passes a `--list` call straight through, sets `GIT_TRACE2_EVENT`, and rewrites any `gate: FAILED` it echoes from a case's logs. The decode word passes the rest on through a variable splat, `$a = @($args | Select-Object -Skip 1); & ([scriptblock]::Create(...)) @a`: an inline `@(...)` hands the whole list over as one argument, and the `--list` call then returns no tests. Builder load swings a routed case's seconds several-fold, so a before-and-after compares git counts and fixed waits, and reads seconds only within one run (GATE-940).

The gate starts the real git itself, so `windows/ancestry` names `gate.exe` first for a call of its own, and Git's launcher `git.exe` first for a call that went through the launcher: count calls with a one-part session id, and take the first ancestor that is not `git.exe` as the starter.

One routed run can hold a whole interleaved comparison: the target runner starts nested `cargo nextest run` calls, one per arm, after clearing the `NEXTEST` and `CARGO` variables. It takes one builder slot, where separate runs each wait for theirs; keep it under nextest's 15 minutes.

The suspend rig cannot stretch a box whose own CPU use is small and whose git children live only briefly: a one-target freezer that catches the box at its creation (by the case folder in its command line) and cycles freeze and run on it alone does. GATE-859 was found that way (rig in `.tmp/859-rig/` of its worktree while it lasts).

A race in the Unix box's own file handling is opened deterministically by a `DYLD_INSERT_LIBRARIES` interposer filtered by `fcntl(F_GETPATH)` and argv. The suspend rig cannot do this: it freezes whole processes, on Windows only. GATE-895 was found that way (rig in `.tmp/895-rig/` of its worktree while it lasts).

A routed suite case's ancestry on the Windows builder is the runner ← cargo-nextest ← cargo ← rustup ← the box's `gate.exe` ← cmd.exe ← the sshd sessions ← services ← wininit, whose parent is gone. The builder audits process creation (event 4688), but its Security log wraps within hours, so read it the same morning as the run under question.

An orphan refusal is reproduced with a parent that starts the launcher, waits for the command's ready file and then exits, leaving the launcher's shell with a gone parent; then release the case (GATE-996).

A rig reaches the Mac only through `cargo nextest run *` (the only command that routes there), and ignored files don't travel. So it goes base64-encoded in a `--config target.<triple>.runner=[…]` word, written as TOML literal strings, since backslashes are refused.

Under `--success-output immediate`, a runner that runs the case several times must pass a `--list` call straight through.
To hold a box's command launch from outside, a case that sets no box seams of its own inherits `GATE_FAKE_SSH_BOX_SEAMS="--test-box-park-launch <path>"` from the suite's environment. The box writes `<path>.parked` once parked, and a rig can then `SuspendThread` its `job-memory` thread, found by `GetThreadDescription`. GATE-890 was found that way (rig in `.tmp/890-rig/` of its worktree while it lasts).

Holding a case's `out.log` open with delete sharing keeps its text past the case's drop.

An exited process's image cannot be read even while a handle keeps it, so a process line read after the exit says `?`.

A case that commits an LFS file and later removes its object sets the file's last write back before the commit (`settled_lfs_file` in `remote_lfs.rs`). git compares by content a file no older than the index, so a file written in the index's own second is cleaned again by the gate's `git add -A`, which stores the object the case removed. `--stress-count 30` on one such case, read against the log's process lines, shows a set-up fault of this kind in minutes, with no load (GATE-1329).

A suite guard clocked from a call's start times the whole run, which a loaded full suite stretches: a hang guard is clocked from the event it guards, or is the suite's `HANG_GUARD`.

A gated command run in a worktree from elsewhere takes an absolute `-Log`: the launcher reads a relative one against the caller's folder before `-Cd` (design.md P5), so it lands in the main checkout's `.tmp`, where two agents' logs of one name overwrite each other. Every brief that names `-Cd` names its logs by absolute path under that worktree.

A log under a worktree does not move the run there: a gate snapshots the worktree of the folder it runs in, so every gated command for a worktree takes `-Cd <worktree>` (a routed run logging into another worktree of its repo is refused since GATE-901). A routed push of about 200 bytes (two commit objects) carried no tree change.

A routed cargo run builds only the targets its features enable: a suite or test file behind `required-features = ["test-seams"]` (gate's `suite`, gate-box-unix's `tests/run.rs`) is skipped silently without `--all-features` or `--features test-seams` (GATE-795).

A rig that reads `SystemProcessInformation` back to back holds a lock every `CreateProcess` on the PC waits on (a reused start went from 4 ms to 590 ms): sample at 100 ms or slower, or the rig measures itself. ESET's CPU (`ekrn`, 12-35% of a core with other sessions active) is never evidence about one job.

nextest's default profile ends a case after 15 periods of 60 s (`.config/nextest.toml`). A case that needs longer gets its own override there.

A heartbeat test's command sleeps (fake-tool `sleep`), never `wait`, whose 20 ms poll earns CPU ticks on its own.

A measurement that needs a quiet machine (a timing comparison, a phase profile, a before-and-after) runs on `-Slot critical -Reason "<why>"`, never by waiting for other sessions' load to drop. The critical gate drains every gate first, which can take tens of minutes behind a long heavy run, then holds the machine. Keep critical runs short and few, about 5 minutes of hold for one investigation, and ask the owner before going past that.

To time the suite, add `--profile timing` to the nextest command. Its junit report, with every case's seconds, lands in `target\nextest\timing\junit.xml`. To count the git processes a case starts, set `GIT_TRACE2_EVENT=<a folder under target\tmp>` on the run. It costs almost nothing, where a WMI process tracer slows a case four times over.

A commit goes through the gate: `-Slot light -TimeoutSeconds 300 -- git commit -F .tmp/msg-<slug>.txt`; its hooks are quick text checks, so it never waits behind a heavy slot.

## Docs-owner map

| The diff touches | Owning doc |
|---|---|
| the CLI, an output line, a file or mutex other processes read | `docs/design.md` (and the public `README.md` when callers see it) |
| a crate's layout or a task's file order | the area's doc, `docs/architecture/<area>.md` (`docs/ARCHITECTURE.md` is the index: the areas, and what crosses them) |
| a new term | `docs/GLOSSARY.md` |
| a file format ops-tower reads | `docs/design.md` "Formats", the fixtures README under `crates/gate-state/tests/state/fixtures/`, and a repo inbox request to ops-tower |

The repo is public: no build-box host, address, ssh user or key, provider name, or personal machine path goes into a commit or a GATE issue.

## Changelog

`CHANGELOG.md` is for people first: plain bullets on what gate does for someone who runs commands through it, with no option, file or crate names but `gate`'s own subcommands. Its last heading in each section, "For agents", lists what a calling session must know: changed options, output lines, exit codes and file formats.

An item that changes what a user or a caller sees adds or folds its bullet in its own commit, under `## Unreleased`. Until 0.2.0 is out that section describes the whole tool, so an item changes the line it makes untrue, or adds one for something new, and takes no "Fixed" bullet. Hardening, tests, docs and refactors take none.

## Releases

A release is a version tag with its notes on GitHub, cut by the repo's `prepare-release` skill. The session runs that skill by itself once `vNext` holds no open issue and nothing is in flight, and asks the owner afterwards to plan the next one.

Between releases this PC and the builders run the latest `main`: "Reinstall" below goes on after each landing that needs it, and is the release step that the test mode and `monitor-inbox`'s Ship mean. Neither of them cuts a version.

## Reinstall

This PC is cut over: every gate on it runs the installed `gate.exe`, and each builder runs the copy `gate push` put there.

After each landing whose diff changes code the local gate runs (the run, watchdog, slots, waiting, launch, the CLI and its subcommands, the journal, gate-state's writers) or code the builders run (`gate box` and its verbs), run the full suite (Gates) on that commit in the main checkout on `main`, and only when it passed, run `pwsh -NoProfile -File tools/install.ps1` from there, then `& "$env:LOCALAPPDATA\gate\bin\gate.exe" push`.

Then run `gate check --builder <host>` for each Windows builder (`remote.json` lists them). A line saying `a reboot is pending` is put to the owner with `AskUserQuestion` ("Decisions" above: no reboot without a yes), then handled by `docs/routing-a-repo.md`, "Taking a builder out for maintenance".

Then run `pwsh -NoProfile -File tools/smoke-install.ps1` from the main checkout: it runs the installed gate once from a real Git Bash script (forked through MSYS's stub, which the suite never takes) and once from pwsh, and prints one verdict line. A `smoke: FAILED` line reinstalls the previous installed commit at once (`git worktree add .tmp/rollback <that commit>`, then `tools/install.ps1` and `gate push` from there), and the failure becomes an Urgent **add** with the verdict line.

The landing's report names the installed version, each builder's result line and the smoke verdict.

A landing that changes `tools/builder/install-toolchains.ps1` is followed by a run of each changed step on every builder: stage the landed copy (and `wsl-setup.sh`) in `C:\build-box\gate\` and run it elevated with `-User {builder user} -Only "<step>",...`, as `docs/routing-a-repo.md` ("Builder setup") gives it, once no gate is running there.

`gate push` installs only `gate.exe`, so an installer step that is never rerun stays missing on the builder; the landing's report names each step's `OK` or `FAIL` line.

The install leaves a push-pending marker that makes a routed run of the new build wait for the push instead of falling back to local, and the push clears it.

`gate push` runs straight after every `tools/install.ps1`, in the same step, whatever the change touches. A change that runs on the PC alone is no reason to hold it back: until the push, every routed run from this PC waits for it and then falls back.

A push that fails is reported in the landing's report and never undoes the local install; the next reinstall pushes again. A push that fails before any builder, or is skipped, leaves the marker, so routed runs wait up to 10 minutes and then fall back; push soon after the install.

A landing that changes only dormant code (the Rust remote client under `test-seams`) waits for the checkpoint, where one install and one push cover them.

A landing that changes `tools/gate.ps1`, the slim launcher, is followed by `pwsh -NoProfile -File ~/.claude/tools/sync-launchers.ps1` (claude-config's): it copies the launcher into every repo that opted in by carrying one and sends each an inbox note to commit it, and never gives a copy to a repo that has none. `-Check` lists the drift.

The install is safe while gates run (rename-aside). A bad build is taken back by reinstalling the previous commit.

## Repo traps

- An installed `gate.exe` runs from `%LOCALAPPDATA%\gate\bin`, never from `target/`: `~/.claude/tools/clean-builds.ps1` empties build folders daily, and a rebuild overwrites an exe live gates hold open.
- The machine's real slots belong to every session's gates. A test of `gate.exe` takes slots under its own test prefix, never the real names, or it fights every session's gates.
- Commits carry `Refs: GATE-<n>` trailers.
- Under Git Bash, a script's `bash` is started by an MSYS fork stub that exits at once, so its Windows parent always reads as gone while its MSYS parent lives. A change that reads process ancestry or parent liveness is proven from a real `bash -c 'bash script.sh'` calling the gate before it lands; GATE-729's first landing refused every bash script's gate and was reverted.
- A suite case that waits for a condition while a box call or a gate it started is still running waits with that call's `running.wait_until` (`support.rs`), never the free `wait_until`: the method fails at once with the program's exit status and output when the program ended before the condition held, where the free one sits out the whole hang guard and then fails with nothing to go on.
