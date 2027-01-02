# Routing a repo

How a caller repo's heavy gates come to run on a builder: what goes in `remote.json`, how a routing trial runs, and what stays on the PC. The format of `remote.json` and the router's rules are in [design.md](design.md#remotejson); this page is the procedure.

## Which repos and which commands

Every repo that runs heavy gates is in scope, and every heavy command family in the gate journal ends in one of three states:

- it routes;
- it is booked with what blocks it (a GATE issue, High when it blocks the repo's adoption);
- it stays local, but only for one of two reasons, named beside the family.

  Either it cannot run anywhere but this PC (a command that names this PC's own WSL state, such as a `/mnt/x` path or a distro folder only this PC has, an install into this PC's own folders, or a git operation that writes this checkout's refs), or its run time is measured as shorter than what routing adds: the push, the outputs, the compression and the call overhead, taken from the repo's routed runs in the journal.

  Any command whose first word is `git`, or `prek` unless it is a `prek run` naming its files (`--files`, `--files=<path>`, `--all-files` or `-a`), stays local silently.

  Such a `prek run` is an ordinary command a repo routes with a pattern such as `prek run *`: it reads the working-tree files the snapshot carries and writes no ref, where a bare `prek run` stashes the unstaged changes. A `prek` inside a git hook always stays local.

  A `git commit` of a repo that `remote.json` lists in `commits` first routes its pre-commit stage (below) when it is eligible, and then the commit itself runs here. Otherwise the commit stays local, its hooks' gates route by their own patterns (`hooks` in `remote.json`), and a hook command that runs without a gate is never seen by routing.

  A reason that work can remove does not keep a family local. It is a blocker to book. Examples: a tool or SDK the builder lacks, a window or GL the desktop route can serve, a `--local` whose recorded reason shows a routing gap, an outputs list that would need to grow (a routed `dotnet build`'s own project bin needs no entry: it comes back with the repo's list). A command that writes tracked files (a generated cache, a data file, committed screenshots) needs no `outputs` entry either: tracked files come back by the sync-back, and an outputs glob over them only adds manifest cost. Its trial checks that the routed run writes the same bytes as a local one, since a tool that reads this PC's own installs (a config folder, a user profile) can write different ones on the builder.

Coverage is judged from the journal's history of gated commands per repo, not from the commands guessed to matter. A light-slot run routes by the same entries, and stays here when it is provably faster here (its learned local p50 under 0.8 times the chosen builder's expected finish, plus the wait for a slot when every builder is full), so a repo's short light checks need an entry only when they should run on a builder.

A caller never adds `--local` (`-Local`) to a gate unless that command has been tried routed and failed, or gate refused it as too long to run here and only this PC can run it. After a failed routed run it reruns locally only what failed and always reports the failure to the gate repo's inbox with the command, the gate's lines and the log path.

A heavy or light command that no pattern matches is refused, exit 2 before anything queues, when it is too long to run here: its usual time here is over 60 s, or it has no passing run on record here and its `--timeout` is over 120 s ([design.md, Routing](design.md#routing) lists the runs never refused).

The gate repo fixes the routing or rules that the command stays local, and a command ruled local is kept local by the router through the repo's `.gate/local.toml` ([A repo with a command that stays on this PC](#a-repo-with-a-command-that-stays-on-this-pc)), so callers do not carry the flag.

A script that gates its own commands runs bare, not wrapped in an outer gate: a gate under a parent gate runs on this PC with it, never routed. Wrapped, each step that matches a routing pattern stays here and says `gate: this command matches routing pattern '<pattern>' but runs on this PC because its parent gate runs here; run the outer command without a gate around it to route this one` ([design.md, Routing](design.md#routing)).

A heavy or light gate under a `--local` parent gate, however many gates or scripts lie between, stays here too, saying `gate: not routed: --local parent: <the parent's --reason>`, and `--builder` or `--os` under it is refused.

Every `--local` run must give `--reason "<why>"` (the gate refuses it otherwise). It is journalled as `notRouted: --local` with the reason on its `queue` event (a gate kept here by a `--local` parent gate is journalled the same, with the reason `parent: <the parent's reason>`, or its own `--reason` when it gives one), a light run's included, which is how stray uses are found (a command kept here by `.gate/local.toml` is journalled `notRouted: declared local`, never `--local`; a light run kept here for being faster is `notRouted: faster here`; a light run whose dotnet `--no-build` would be dropped is decided as a heavy run first, so it never says that and can route; a command none of the repo's patterns matches is `notRouted: no pattern`, said nowhere else, unless it is refused as too long to run here, when its `refused` event says `notRouted: long, no pattern`). Its `queue` and `release` events carry `sentWords`, the text the patterns were asked about, whenever the gate asked them. The reason is also in its claim and ticket and on ops-tower's Gates page.

A command run from one worktree that names a path in another worktree of a listed repo stays local, saying `gate: not routed: the command works in <tree>; run it with --cd <tree>`. Run it again with `--cd <tree>` to route it from that worktree ([design.md, Routing](design.md#routing)). It does so even when none of the repo's patterns matches the command as written, provided one matches it with its paths rewritten against that worktree; otherwise it stays local silently, journalled `notRouted: no pattern`. A path in an unlisted repo, on a network drive or in no worktree keeps the plain `is outside the worktree` line.

A command whose word names an existing gitignored project input (a project, solution, `.targets`, `.props`, `.rsp` or `.runsettings` file, or a dotnet folder whose project files are all ignored) that no `inputs` glob covers routes and carries those files to the builder as inputs, with no `inputs` entry needed.

A gitignored `.targets` or `.props` file a word names also carries each file its text names by a quoted relative path, and each file those name in turn through imports; a project or solution file and a folder named that way are not carried, and a wildcard keeps the run here, since the gate does not follow one. A gitignored file of any other extension that a dotnet property value names (`-p:ProbeSource=.tmp/a.cs`) carries itself; one that a run's own logger or output option names does not.

A property value (`-p:`, `/p:`, `-property:`, `/property:`, `--property:`, or the switch, with or without its `:`, and its value as two words) that names a carried file reaches the builder as `{gate-folder}/<path>`, and the box replaces the mark with the folder the command runs in, since MSBuild reads such a value from the project's folder.

A gitignored folder that a command names only by one file inside it (a page's `index.html` and its assets, say) is carried whole when the PC's `remote.json` (or the repo's own `.gate/routing.toml`, under consent) lists a matching glob in `carriedFolders`: `"carriedFolders": {"<repo>": [".tmp/mocks/*-src"]}`, each entry a `/`-separated folder below the worktree root where `*` is any run of characters within one name and `?` one character, matched ignoring letter case as PowerShell `-like` does.

A mock capture such as `pwsh -NoProfile -File tools/mock-shoot.ps1 -Page .tmp/mocks/<name>-src/index.html -Out .tmp/mock-out/<name>.png`, with that glob and an `outputs` entry `.tmp/mock-out/**`, sends only the named page's folder, where an `inputs` glob would send every mock folder on every routed run.

The outermost matching folder is carried, gitignored files included; its files count under the `inputs` caps (not the 64 MiB and 2000 files below), and a folder past a cap keeps the run here. Only the main tree's folders are carried.

A file inside a carried folder travels only with its folder and counts toward neither of those caps.

A bad entry turns the feature off for every repo; a routed run says `gate: remote.json carriedFolders cannot be used: <problem>; no folder carried` and still routes, and `gate check` says so too ([design.md, remote.json](design.md#remotejson)).

A command whose gitignored files that its words name hold more than 64 MiB or 2000 files (a sibling pair's two trees counted together), or whose files cannot be sent (a file the inputs never send, such as a `.env`, among them) stays local, saying `gate: not routed: <path> is gitignored ...` with the reason, and is journalled `notRouted: gitignored input` ([design.md, Routing](design.md#routing)).

A repo whose scripts live in an initialized git submodule needs nothing declared: a routed run carries the submodule's files (tracked and untracked, not ignored) to the builder, a sibling pair's run those of each of its trees. A change a routed run makes inside the submodule is not brought back, and a submodule too large for one put keeps the run here ([design.md, Routing](design.md#routing), Inputs).

A sibling pair (a run carrying siblings; declared siblings that are all absent make a single repo) routes to a Windows or a macOS builder and sends the `inputs` globs of both its repos, each applying to its own tree, and carries a gitignored file the command names in either tree, a sibling's included (`..\<sibling>\x`). A carried file's build that reads a gitignored file in the other tree stays local unless that file is sent there too.

Both boxes take a pair's `inputs`: the macOS builder gets the same manifest a Windows one does, an initialized submodule's files included, and `--builder` naming it routes a pair that carries inputs there.

A routed run that fails on its builder names, in a `gate: hint:` line before the failure line, each gitignored file (never a folder) its words name that no `inputs` glob covers and that was not carried (a file in a carried folder included); the fix is an `inputs` glob for it (in the sibling repo's `remote.json` for a file of a sibling, named `../<sibling>/<path>`), or `--local`.

A gitignored project, solution or dotnet folder also stays local when its build reads a gitignored file the run would not send. That is a build file such as `Directory.Build.props`, `Directory.Packages.props`, `nuget.config` or `global.json` in a folder above it (the worktree root included), or a relative path in one of its carried project, props, targets or solution files that points outside its own folder ([design.md, Routing](design.md#routing) lists both).

The line ends `the build reads <file> above its folder, which is not sent` or `the build reads <file> outside its folder, which is not sent`. A throwaway build under `.tmp/` that leans on ignored build files around it therefore stays on the PC by itself, and its caller needs no `--local`; one whose `.targets` or `.props` names the files it compiles routes and carries them.

List a repo in `remote.json`'s `requireSiblings` when its build cannot work without its declared sibling (career-driver's cannot without godot-pad-claim). Its matched command then stays local, saying `gate: not routed: required sibling <name> is not beside the worktree` and journalled `notRouted: sibling absent`, instead of routing as a single repo that fails on the builder, and `gate check` counts the absent sibling missing.

A value of `requireSiblings` that cannot be used requires every repo's siblings. A repo may answer in its own `.gate/routing.toml` instead, under consent (step 3).

A repo not listed keeps the rule above: declared siblings that are all absent make a single repo. The worktrees of a listed repo must be cut as pairs, `<repo>.wt/<slug>/<repo>` with the sibling beside it, through the repo's nextup profile `siblings:` line ([design.md, Formats](design.md#formats)).

A routed command finds the PC's `HEAD` commits by their ids and `origin/<default>` by name, for each repo of the run. The builder's checkout holds the gate's snapshot of the PC worktree, a commit with no parent, and that snapshot is its `HEAD`, so a revision relative to `HEAD` (`HEAD~1`, `origin/<default>..HEAD`) does not walk the PC's history; only a commit stage's main repo has its `HEAD` set to the PC's.

The push also carries the PC's `HEAD` and the commit at its origin default branch, which the builder fetches as `origin/<default>`. A revision on neither (another branch, a tag, a stash) still fails there with `bad revision` or `bad object`. Such a command resolves the revision on the PC first and passes what it selects as words (godot-mcp's itest passes `-Groups a,b,...` picked on the PC), or is declared local ([A repo with a command that stays on this PC](#a-repo-with-a-command-that-stays-on-this-pc)).

A command that commits on the builder gets its file changes back as uncommitted files, without the commits. One that leaves `HEAD` on a commit not made on the snapshot (it checked out another, or started an unborn branch) brings nothing back from a run whose tree changed. The box says which ([design.md, The box side](design.md#the-box-side), the back commit).

A repo's first routed run to a builder pushes its reachable history in one pack, which for a large repo is big (yaat measured about 1.92 GiB), inside the push's 30-minute transfer ceiling. A shallow or partial clone sends no history refs, and a repo with no origin default branch sends no base.

## Adding a repo

1. Read the repo's own gate commands (its CLAUDE.md, nextup profile, justfile or package scripts) and the tools each needs: toolchains and their pins (`.gate/toolchain.toml`, `rust-toolchain.toml`, `global.json`), shells and utilities, package managers.

   In `.gate/toolchain.toml`, a `rust` minimum is met by a builder's older Rust when the root's `rust-toolchain` or `rust-toolchain.toml` pins a plain version that reaches it, since rustup installs that one when the command runs. A channel such as `stable` or a nightly does not count ([design.md, Toolchain manifest](design.md#routing)).
2. Set the builder up ([Builder setup](#builder-setup)). A session installs what a routed repo needs, at the repo's pinned version, and changes the builder's configuration (PATH, ACLs, environment) directly over ssh.

   A change to the builder's toolchains, tools, work root or git config is also made in `tools/builder/install-toolchains.ps1` in the same item, so a new builder gets the same setup. A change to the machine's provisioning goes to claude-config as a repo inbox note with what changed and the exact commands. Run `gate check --builder <alias>` from the repo (the builder's `remote.json` host).
3. Add the repo's patterns with `gate remote add repos <repo> <pattern>...`, plus `outputs`, `failureOutputs`, `noOutputs`, `onlyReports`, `inputs`, `siblings`, `desktop` and `desktopSession` entries the same way where the repo needs them ([design.md, `gate remote`](design.md#gate-remote)). For a repo with its own `.gate/routing.toml` (below), the same command for a list that file may declare, run in a worktree of the repo, edits the file, which is then committed.



   It backs `remote.json` up beside it (`remote.json.bak-[<tag>-]<UTC stamp>`), re-reads the file just before writing and changes only that one list: other sessions edit it too.

   `warmup`, `hooks`, `commits` and `sendBuild` consent are flat lists none of which it edits; add those by hand, after a backup of your own. `gate remote match <repo> "<text>"` prints the first pattern of the repo that matches a text (a journal line's `sentWords`) and exits 0, or prints nothing and exits 1.

   A repo can declare its `inputs`, `outputs`, `failureOutputs`, `noOutputs`, `carriedFolders`, `sendBuild`, `patterns` and `requireSiblings` itself in a tracked `.gate/routing.toml`, such as `inputs = ["game/Content/Imported/**"]`, once this PC's `remote.json` consents to each kind, as in `"repoRouting": {"<repo>": ["inputs", "outputs"]}`.

   `patterns` is a table of `windows` and `macos` lists, each replacing `remote.json`'s `repos` patterns for the builders of that system, and with its consent alone the repo routes with no `repos` entry ([design.md, remote.json](design.md#remotejson)).

   To start such a file from what `remote.json` already has for the repo, run `gate remote move <repo>` in a worktree of it ([design.md, gate remote move](design.md#gate-remote-move)): it writes the file, adds the consent for the kinds written and deletes nothing from `remote.json`. `--dry-run` says what it would do.

   Give the consent with `gate remote add repoRouting <repo> <kind>...`, commit the file, and run `gate check` in the repo, whose `check: here:` line for each kind says whose list is used ([design.md, gate check](design.md#the-routing-declaration-items)).

   As the last step, once every worktree of the repo has the committed file, run `gate remote move <repo> --finish` in one of them: it takes the repo's entries that the file replaces out of `remote.json`, and refuses while a worktree lacks a key ([design.md, --finish](design.md#gate-remote-move---finish)). `--dry-run` says what would go.

   A declared value replaces `remote.json`'s for that repo on every builder, except that a builder with an entry of its own keeps its `outputs` and `failureOutputs`. An empty list names nothing of its kind, and `sendBuild = false` stops the send `remote.json`'s `sendBuild` would allow.

   Each tree of a sibling pair takes its `inputs` from its own file under its own repo's consent, and a sibling's other keys are not read. A consented repo's file with a problem keeps the run here ([design.md, remote.json](design.md#remotejson), the `.gate` readers, which give the globs' rules).

   Routing is opt-out: a repo routes each test, lint, check and format verb whole (`cargo nextest run *`, `dotnet test *`), and what must stay here goes in its `.gate/local.toml` ([A repo with a command that stays on this PC](#a-repo-with-a-command-that-stays-on-this-pc)). A build routes whole when `outputs` (`remote.json`'s, or the repo's own file's) bring back everything this PC uses from it; otherwise its pattern names the builds that qualify.

   A repo with a web project that this PC starts from a routed build also lists in `outputs` the `obj` folders its `*.staticwebassets.runtime.json` names as content roots, and restores its packages here: the install rewrites the file's paths but brings neither ([design.md, Routing](design.md#routing)).

   `sendBuild` is an array of repo names (a consented repo's file declares `true` or `false` for itself instead): a routed `dotnet test <project> -c <configuration> --no-build` of a listed repo sends the PC's build of that project to the builder and keeps `--no-build` there, whether or not it was built here. An unlisted repo has the word dropped and the builder builds, unless the command is a `dotnet test` or `run --no-build` of a project whose last build ran on this PC (the built-here record): that run sends the PC's build too, or runs here keeping its word when it cannot be sent. A listed repo's other `test` and `run --no-build` runs follow the same record ([design.md, Routing](design.md#routing)).

   A test report under a `TestResults` folder (an MTP TRX) comes back only through a glob that names the `TestResults` folder, such as `tests/*/bin/*/*/TestResults/*.trx`. `**` and `*TestResults*` bring back nothing under it.

   A routed run copies back its `outputs` only after a passing command. A failed command (exit other than 0) copies back only the files under its `TestResults` globs and under `failureOutputs` that this run created or changed (an earlier run's file left on the builder stays there).

   `failureOutputs` is an object of repo to globs beside `outputs` (the same glob rules and `[`/`]` ban; a `builders` entry's own list wins for a run on it; absent by default, no derived globs), such as `{"yaat": ["**/*.dmp"]}`.

   An `outputs` or `failureOutputs` glob brings back a file below a `.tmp` folder only when its folder segment is exactly `.tmp` (`.tmp/dumps/**`, `**/.tmp/x.json`; `**` and `.t*p/x` do not reach), and only a file this run created or changed. The gate's own `.tmp` files never come back.

   No glob brings back a file from inside a Python virtualenv (a folder holding `pyvenv.cfg`), so a builder's `.venv` never lands in the worktree. A Python repo with nothing to bring back sets its `outputs` to `[]`, since the default globs would otherwise apply.

   A repo with outputs can name the commands that bring nothing back in `noOutputs`, an object of repo to patterns written as `repos` patterns are, such as `gate remote add noOutputs <repo> 'cargo clippy *'`. It is top-level only and applies on every builder. Declare a command whose files this PC never uses, such as a lint or a check: it can then run in a later [lane](GLOSSARY.md) instead of waiting for the worktree's one work folder.

   Such a run says `gate: remote.json declares that this command brings nothing back (noOutputs)`. It loses everything a run brings back, on a failure and a kill too: no `outputs`, no test reports and no `failureOutputs` files. So a command whose reports or dumps you read is not declared.

   A declared run in the worktree's own work folder makes the next run that brings outputs back ask for every output that differs. A declared dotnet build also counts as having brought nothing back, so a later `--no-build` run may build first. A bad `noOutputs` value declares nothing, and `gate check` says why ([design.md, remote.json](design.md#remotejson)).

   A test command whose TRX reports you read, and whose bins this PC never uses, goes in `onlyReports` instead, written the same way: `gate remote add onlyReports <repo> 'dotnet test *'`. It brings back only the files under `outputs` globs that name a `TestResults` folder, on a pass too, and on a failure, a kill or a cut its `failureOutputs` files as well. Tracked files it writes still come back by the sync-back.

   Such a run says `gate: remote.json declares that this command brings back only its test reports and, on a failure, its failure outputs (onlyReports)`. A command both sections list is a `noOutputs` one. One of a repo with no `outputs` globs is as undeclared.

   It brings only the reports its own command wrote, never those an earlier run left on the builder. It keeps to the worktree's own work folder, so two of them in one worktree run one after the other. What is said above about the next run and a later `--no-build` run holds for it too. A bad `onlyReports` value declares nothing, and `gate check` says why.

  A failure output over 256 MiB, or past 1 GiB in all, stays on the builder and the box says so (`gate: remote failure output left on the builder: ...`). A run whose command the builder kills at its ceiling brings back the same set as a failed command (its `TestResults` globs' files and the `failureOutputs` files, never the full `outputs`) and still ends 124. A run the PC cuts by a stall or the PC backstop brings the same set back after its stop and still ends as the cut's verdict. A run whose connection is lost after its command started, before the builder said its own end, brings the same set back and still ends lost. A builder backstop kill, a restarted or unreachable builder, a lost connection after the builder's own end lines and Ctrl+C bring nothing back.

  The gate cannot tell a whole file from one half-written at the kill, so a command whose outputs are worth bringing back after a kill writes each one to a temporary name and renames it into place when it is whole.
4. Run one routing trial (below). The repo counts as routed once its trial passes.

## Builder setup

A builder's setup has two halves. The machine half is the builder prep, `tools/builder/prep-windows.ps1` (or `prep-macos.sh` for a Mac): a checklist of step scripts for the builder account, OpenSSH, the network, the `C:\build-box` ACL, the WSL platform and its reboot, Developer Mode, the Application event log ACL, autologon, Defender, the Dev Drive and sleep.

Each step, its default and what skipping it costs are in [getting-started.md, Prepare the machine](getting-started.md#prepare-the-machine).

The owner's builders were provisioned by a private variant of the same half, which also covers machine policy gate does not need (the Windows Update policy, remote desktop and diagnostic tools).

This repo's `tools/builder/install-toolchains.ps1` does the rest: the toolchains and tools, the sccache server and WSL keep-alive tasks, the git config for gate runs, the MSYS keeper task, the gate work root, the work-folder prune task and `ssh-shell.exe` as sshd's login shell.

- **Order on a new builder:** the prep, then the installer, then `gate push`.
- **Build `ssh-shell.exe`:** on the PC, build it through the gate, kept local since the exe is copied from here: `pwsh tools/gate.ps1 -Log .tmp/ssh-shell.log -TimeoutSeconds 900 -Slot heavy -Local -Reason "the exe is copied to a builder" -- cargo build -p ssh-shell --bin ssh-shell --release`.
- **Copy:** `scp tools/builder/* target/release/ssh-shell.exe {builder}:C:/Users/{builder user}/` puts the scripts and the exe in the builder user's home, since the prep's `C:\build-box ACL` step leaves `C:\build-box` writable by Administrators and SYSTEM only.

  From the elevated session, copy the exact files (`install-toolchains.ps1`, `wsl-setup.sh`, `windows-update.ps1`, `virtual-display.ps1` and `ssh-shell.exe`, never a wildcard) into `C:\build-box\gate\` before running the installer. All but the installer itself must sit beside it.
- **Run:** over ssh, elevated (an administrator's ssh session), under Windows PowerShell 5.1: `powershell -NoProfile -ExecutionPolicy Bypass -File C:\build-box\gate\install-toolchains.ps1 -User {builder user} [-GateRoot D:\gate-remote] [-SccacheDir D:\sccache] [-SccacheCapBytes N] [-Only {step prefix},...]`.
- **Parameters:** `-User` is required and names the builder user: the scheduled tasks run as it and the write-deny ACLs name it. `-GateRoot` is the gate's work root, `-SccacheDir` sccache's disk cache and `-SccacheCapBytes` its size cap. `-Only` runs just the steps whose names start with one of the given prefixes, then the version summary (`-Only Summary` runs only the summary).
- **As the builder user:** run it in the builder user's own ssh session, since the user-profile installs go to the running user. Run it only while no gate is running on the builder.
- **Exit codes:** a missing or unknown `-User` exits 2, a `-Only` prefix that matches no step exits 2 before anything is written, and a session that is not elevated exits 1 with `install-toolchains: not elevated; ...`.
- **Steps**, each a valid `-Only` prefix, run in this order: Git, PowerShell, .NET SDK 10.0.405, .NET SDK 8.0.428, .NET SDK 11.0.101, .NET Framework 4.8 Developer Pack, .NET workload wasm-tools, Node.js, uv and prek, Python, Visual C++ Redistributable 14.51, Visual Studio Build Tools 2022 (C++), Rust, cargo-nextest and just. A repo with a .NET project and no SDK pin needs the PC's newest major on the builder, so the builders carry every major the PC has.

  Next come WSL Ubuntu (registers and starts the `gate-wsl-keepalive` logon task and waits for the VM before the elevated setup), sccache, Git usr\bin on the builder user Path, Bun, Godot 4.7.2 and Godot 4.8.0 (one folder each under the Godot root, so a run uses the version its repo pins).

  Then come Godot 4.7.2 export templates and Godot 4.8.0 export templates (the Windows x86_64 set of each, under `%APPDATA%\Godot\export_templates` in the builder user's profile). `-Only "Godot 4.7.2"` runs both the engine and the template step of that version.

  Then come VB-CABLE (a virtual audio output: the builder's sound cards have nothing plugged in, and Godot falls back to its Dummy audio driver without an active render endpoint) and Blender (in the PC's install folder, so a job that names the `blender.exe` path still runs; it also sets the machine variable `GATE_BLENDER_ROOT` to `C:\Program Files\Blender Foundation`, where the box finds the `Blender 5.3` folder).

  The WSL Ubuntu step's `wsl-setup.sh` also sets `incremental = false` in `[build]` of root's `~/.cargo/config.toml` in the distro (or `build.incremental = false` with dotted keys), keeping every other line, and logs `<config> [build] incremental = false`.

  Cargo runs routed into the distro build without incremental compilation, because the incremental cache was most of a work folder's size and a run's own `CARGO_INCREMENTAL` still overrides it.

  After them come FFmpeg, zstd (for ad-hoc compressed copies to the builder; the gate's own transfers compress without it), jq (shell scripts and hooks of routed repos call it in Git Bash), NSIS (rustling-tulip's `rt.ps1 installer` runs its `makensis`), pnpm, PSScriptAnalyzer (the PowerShell hooks of a commit stage run it), Pester 5 (routed repos' PowerShell tests; Windows' own Pester 3.4.0 cannot run them), Playwright browsers (1.63.0, then 1.64.1's Chromium, then the Chromium of Python playwright 1.65.1, which dnd's pytest browser tests pin, and of 1.60.0 and 1.66.1, which zoa-reference-cli's pin), Git system config for gate runs, Smart App Control off, keeper: MSYS sleep task, keeper: MSYS console sleep task (a second MSYS keeper in the console session, where desktop runs start their commands), Gate work root, Work-folder prune task, Windows Update drained install, Virtual display, Unused AMD graphics off, Ssh shell and Summary.
- **Blender config (from the PC, not the installer):** a Blender job reads the builder user's Blender preferences and add-ons, so copy this PC's `%APPDATA%\Blender Foundation\Blender\5.3` to the same path under the builder user's profile (`C:\Users\{builder user}\AppData\Roaming\Blender Foundation\Blender\5.3`). A job run with `--factory-startup` reads none of it. See [A repo that runs headless Blender](#a-repo-that-runs-headless-blender).
- **Tasks:** `\build-box\sccache-server`, `build-box-msys-keeper`, `build-box-msys-console-keeper`, `gate-wsl-keepalive` and `\build-box\gate-prune-work`. These five run as the builder user at the Limited run level: all but `gate-wsl-keepalive` and `build-box-msys-console-keeper` by S4U, whether or not the user is logged on, and those two in the user's interactive logon. The sixth, `\build-box\gate-windows-update`, runs as the builder user by S4U at the Highest run level (see its bullet). `\build-box\gate-virtual-display` runs as SYSTEM, and `\build-box\gate-display-mode` in the builder user's interactive logon at the Limited run level (see the Virtual display bullet).

  The sccache server's log is `%LOCALAPPDATA%\build-box\sccache-server.log` in the builder user's profile, not under `C:\build-box`; the step refuses a `LOCALAPPDATA` that holds a quote or bracket.
- **Cargo config:** the sccache step also writes `rustc-wrapper` and `incremental = false` into `[build]` of the builder user's `~/.cargo/config.toml` (or `build.rustc-wrapper` and `build.incremental` when the file uses dotted keys), keeping every other line, and logs `<config> [build] rustc-wrapper -> <exe>, incremental = false`. Routed cargo runs build without incremental compilation, because sccache refuses every incremental compilation and the incremental cache was most of a work folder's size; a run's own `CARGO_INCREMENTAL` still overrides it. The step refuses a config that sets a key twice, with `cargo config.toml sets build.incremental twice; line N: <line>`.
- **Compiler cache:** sccache stays the compiler wrapper on the PC and on the Windows builder, and no `CARGO_TARGET_DIR` is shared between repos or worktrees. A shared target folder reuses artifacts only when features, profile, flags and toolchain match, and cargo's lock on it serialises concurrent builds, against the gate's parallel slots.

  A crate built in one work folder is a hit in another: the sccache step sets the user variable `SCCACHE_BASEDIRS_GIT_ROOT=true`, so sccache leaves the Git root of each compile out of its key, in values such as `OUT_DIR` too. Binaries, procedural macros and test harnesses are never cached.

  The step also sets `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH`, which keeps a crate that reads its own folder with `env!` cached per checkout. Debug information can still name the folder that built the crate first.

  A repo passes `--env SCCACHE_BASEDIRS_GIT_ROOT=false` on its routed cargo runs when a hit from another work folder would be wrong for it. That is a workspace library crate, not built as a `cdylib` too (sccache never caches those), in one of three cases:
  - it uses another path at run time that lies in the work folder: `env!("OUT_DIR")` outside an `include!`, or a path its build script or the repo's Cargo `[env]` sets. Naming the variable in `SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS` as well works too, except `OUT_DIR`, which would stop most sharing;
  - it uses a procedural macro, its own or a dependency's, that puts `CARGO_MANIFEST_DIR` in its output, as rust-embed does in a debug build;
  - it uses a procedural macro that reads files without an `include_str!` or `include_bytes!` for them, such as a schema or migrations folder: sccache does not see those files change.
- **The console session:** desktop runs need the builder user's session unlocked and showing. Keep the screen lock and screensaver off, the display from sleeping (the `Virtual display` step sets the AC timeout to never) and notifications off, and never RDP in as the builder user, which moves the session off the console. The prep and the installer set no screen lock or notification setting, so set those by hand.
- **User tools:** a user-level tool a routed command runs from the PC user's home (claude-config's `tools/mock-three`, say) is kept on each Windows builder by `gate push`, not by the installer.

  List it in the PC's `remote.json`: `"userTools": {"<repo>": [{"path": "~/.claude/tools/mock-three", "commands": ["<pattern>"]}]}`, each `path` a folder below the home and each pattern one of the command patterns that use it ([design.md, remote.json](design.md#remotejson)). `gate push` writes the tool's tracked files (`git ls-files` in its folder on the PC) at the same home-relative path in the builder user's profile, so a caller's tracked wrapper that runs it routes.

  A tool that is not a git folder, godot-mcp's `%LOCALAPPDATA%\godot-mcp`, takes a third key: `{"path": "~/AppData/Local/godot-mcp", "installed": "godot-mcp", "commands": ["<pattern>"]}` (`"godot-mcp"` is the only layout the gate knows).

  `gate push` ships `versions/<name>/` whole, then `godot-mcp.exe`, `VERSION` and `current` last, and never `install.lock`, an `old-*` copy of the exe or another version folder.

  The caller's wrapper runs `$env:LOCALAPPDATA\godot-mcp\godot-mcp.exe` on both machines, and a windowed or audible capture is a desktop run (its `.gate/desktop.toml` and the `desktop` consent in `remote.json`). One path cannot be listed as both kinds.

  The installer has no step for it, so on a new builder the order is the installer (which installs pnpm and the Playwright pin's Chromium, the `Playwright 1.64.1 browsers` step), then `gate push`.

  A push deletes only the files its last push wrote (the `.installed-files` manifest beside the tool), keeps the copy's `node_modules`, runs `pnpm install --frozen-lockfile` when the lock changed or `node_modules` is missing, and writes `.installed-from` (`<fingerprint> <lock>`) last.

  A change to the tool on the PC reaches the builders on the next `gate push`. A file whose bytes already match is not rewritten, so an unchanged file a process holds open does not fail the sync; a file a running process holds and the push must change does, so push between runs.

  A routed run whose command matches an entry compares this PC's fingerprint of the tool with the builder's `.installed-from`. A copy that is missing or differs refuses that builder for `tools`, saying `run gate push`, and another builder may take the run; a copy this PC cannot read keeps the run here. A macOS builder gets no user tools and is refused the same way. A push that rewrites a tool while a routed run uses it is not barred, so push between runs.
- **Work-folder prune task:** the step `Work-folder prune task` (`-Only Work-folder`) registers `\build-box\gate-prune-work`, which runs every 2 hours from 00:17 with a 2 h limit, IgnoreNew and StartWhenAvailable. Its command runs inline, with no script file and module auto-loading off: `C:\Program Files\gate\bin\gate.exe box prune --root <GateRoot>` ([design.md, The box side](design.md#the-box-side), `prune`). Besides the idle and low-space removals, each run removes a work folder over 60 GiB that no run holds, whatever its last use, so a folder in daily use cannot fill the drive.

  The sweep removes work folders idle over 12 hours and, while the work drive's free space is under the greater of 20% and 100 GiB, the least recently used others until it reaches the greater of 30% and 150 GiB. Under a standing drain barrier the prune touches nothing. After its sweep it runs `git gc --auto` in each bare repository under the work root, which no push starts: each box's preflight turns `receive.autogc` off in the bare.

  A routed run whose builder finds the drive under that low mark does not wait for the schedule: the builder's preflight starts this task at once (at most once in 10 minutes), and the run says `gate: remote <alias> is low on disk: <g> GiB free of <t> GiB; the builder is pruning` (or `...; its prune did not start: <why>`) and journals it as `lowDisk` on its release line. The run itself goes on. On a macOS builder the preflight starts `box prune` the same way.

  Its output goes to the Application log under the event source `gate-prune`, event ID 1: each output line is an Information event, and a closing event `gate box prune exited {code}; {drive}: free {n} GB` (`(no exit code)` when there is none) is Information on exit 0 and Warning otherwise.

  The step logs `event source gate-prune: already registered` or `registered in the Application log`, and `task \build-box\gate-prune-work registered: ...`, adding that the task `will fail until a gate push installs C:\Program Files\gate\bin\gate.exe` when that exe is not there yet.
- **Windows Update drained install:** the step `Windows Update drained install` (`-Only Windows`) makes Windows Update download and never install or restart on its own: it sets the policy `HKLM\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU` to `AUOptions` 3, `NoAutoUpdate` 0 and `NoAutoRebootWithLoggedOnUsers` 1. Windows Update's own 03:00 install once swapped .NET under a live routed run.

  It copies `tools/builder/windows-update.ps1` to `C:\Program Files\gate-maintenance\` with a `windows-update.root` file naming the work root, and refuses a folder that anyone but SYSTEM, Administrators and TrustedInstaller can write, since the task runs the script at the Highest run level. It registers `\build-box\gate-windows-update`, daily at 03:00 as the builder user (S4U, Highest) with a 12 h limit, IgnoreNew and StartWhenAvailable, running `powershell.exe -File` on that script.

  The script raises the drain barrier through `gate.exe box drain --stdin`, re-raises it every 300 s while it waits for the box to say drained, and gives up after 2 h with nothing installed. It then installs the downloaded Windows updates (no feature upgrades), never reboots, and always lifts the barrier. A pending reboot is a Warning, `a reboot is pending; it waits for the owner`.

  Its output goes to the Application log under the event source `gate-windows-update`, event ID 1. Like the prune task, it will fail until a `gate push` installs `C:\Program Files\gate\bin\gate.exe`.
- **Virtual display:** the step `Virtual display` (`-Only Virtual`) keeps a live display on a builder with no monitor attached. Without one, the console session has no active display, and a desktop run's screen capture records a flat frame. The builder's only monitor comes from the Amyuni `usbmmidd` virtual display driver that RustDesk installs (the machine's provisioning), and that driver adds one only when asked. The step refuses a builder without the driver.

  It copies `tools/builder/virtual-display.ps1` to `C:\Program Files\gate-maintenance\`, refusing a folder or file anyone but SYSTEM, Administrators and TrustedInstaller can write, and sets the AC display timeout to never.

  It registers two tasks:
  - `\build-box\gate-virtual-display` runs the script as SYSTEM at startup and every 5 minutes. Its `ensure` plugs one virtual monitor in through the driver's own device call when none is plugged in, and does nothing otherwise. That also puts the monitor back if a RustDesk session removes it.
  - `\build-box\gate-display-mode` runs the script's `mode` at the builder user's logon. It sets that monitor to 1920x1080: the driver first brings a monitor up at 1024x768, and once it is set, Windows keeps 1920x1080 for that monitor, so a monitor plugged in again comes back at it.

  The step then runs the ensure task once and waits for it, starts the mode task, and the version summary logs the script's `status`, `virtual display -> virtual-display: adapter present, N virtual monitor(s)`.

  Nothing in the script restarts the machine or a device. Its events go to the Application log under the event source `gate-virtual-display`, written only when it plugs a monitor in, sets the mode or fails.
- **Unused AMD graphics off:** the step `Unused AMD graphics off` (`-Only Unused`) disables a Ryzen processor's integrated GPU (PCI id 1002:13C0) when another PCI display adapter works on its own driver; it touches no other AMD device, and leaves the GPU on where it is the only one.

  AMD's driver leaks one file object and one name buffer for every process that runs ([ROCm/TheRock issue 9971](https://github.com/ROCm/TheRock/issues/9971)). A builder starts millions of processes, so the leak reaches gigabytes of kernel memory within weeks. Nothing on the builder renders on that GPU.

  Windows keeps the device disabled across a reboot, but a changed processor counts as a new device, so run the step again after one. To check for the leak, count the live allocations of pool tag `D2d ` around a few hundred process starts: they grow by one for each start.
- **Ssh shell:** the step `Ssh shell` (`-Only Ssh`) makes the `ssh-shell.exe` staged beside the installer sshd's login shell. It copies it to `C:\build-box\ssh-shell\ssh-shell-{first 8 hex digits of its SHA-256}.exe`, checks that only administrators own and may write it, and proves it on three lines started as sshd starts them.

  A line that starts with a quoted path, `pwsh`, `cmd`, `sftp-server` or `scp` (gate's own lines among them) runs in cmd; every other line, and an interactive login, runs in pwsh. A one-liner sent to the Windows builder over ssh is therefore plain PowerShell.

  Under `HKLM\SOFTWARE\OpenSSH` it then sets `DefaultShellEscapeArguments` to 0 first, since without it sshd escapes the quotes of gate's lines and they fail, removes `DefaultShellCommandOption` and sets `DefaultShell` last. sshd reads the values for every connection, so nothing restarts, and a step that fails before the registry write leaves sshd on the shell it had. Other versions in the folder are removed last.

  For a builder's first switch, arm a scheduled task that removes `DefaultShell` and `DefaultShellEscapeArguments` after 10 minutes and leave an ssh login open; delete the task once a new login works. The way back at any time is to delete those two values, which returns sshd to `cmd.exe`.
- **Gate work root:** the step refuses a root that is a link (reparse point) or a file. When the root's security is not already right it sets the owner to Administrators (`icacls /setowner *S-1-5-32-544`) and applies a protected DACL: SYSTEM, Administrators and the builder user with full control, inherited by objects and containers, no mandatory label.

  The box's preflight judges the same state before it touches anything and refuses a root another account may write in, a folder above it another account may delete, a reparse point at the root or its parent, a `subst` drive and a network volume.

  It says `gate: the builder's work root is not locked down: <why>; run the installer's "Gate work root" step (install-toolchains.ps1 -Only "Gate work root")`, and a routed run goes on to the next builder, or runs here with none left (`gate check --builder` says it as a missing item). A root open in another process with delete access is only busy: retry when it is closed.

  It then reads the security back and fails unless it is exactly that, owner included; when it already is, it logs `already protected` and changes nothing. A routed command's restricted token passes access checks through the builder user's own SID, so neither Authenticated Users nor Users needs a grant.
- **The `C:\build-box` rules:** the prep's `C:\build-box ACL` step gives `C:\build-box` a protected DACL: Administrators and SYSTEM with full control, the builder user with read and execute, inherited by files and folders. The owner's private variant also re-asserts that DACL on every run and strips explicit ACEs under it, so the gate half re-applies anything it needs under `C:\build-box\gate` on every run: an ACE set on the root that inherits survives, an explicit ACE on a child does not.

  The gate half adds no SYSTEM or highest-run-level task whose action names a script under `C:\build-box`. A new one needs that script kept where a routed command cannot replace it, since routed commands run as the builder user.
- **Smart App Control off:** in Evaluation, Smart App Control asks the cloud for the reputation of every unsigned image the first time it is mapped, whatever the Defender exclusions, so each freshly built exe in the work root waited 1.5-16 s before its first start (0.05 s with it off).

  The step sets `VerifiedAndReputablePolicyState` to 0 and refreshes the policies with `CiTool`; Defender's real-time, cloud and behaviour protection stay as they are. A policy still enforced after the refresh asks for a restart of the drained builder.
- **The build volume out of scheduled optimization:** the Windows builder's scheduled storage optimizer (`\Microsoft\Windows\Defrag\ScheduledDefrag`, run by Automatic Maintenance) once froze file I/O on the build volume (ReFS, holding the work root) for up to two minutes. A box process froze while it held the drain lock, and routed runs failed or stalled.

  The task's arguments are set to `-e D: -h -o -$` in place of the default `-c -h -o -$`; `defrag /e` optimizes every volume except those listed, so name the build volume (here `D:`). The "Optimize Drives" app rewrites these arguments when its drive selection is saved, which can bring the volume back, so check them after anyone saves that selection there.

  Evidence for such a freeze on the builder: its Security log audits process creation (events 4688 and 4689), the best record of which box verbs ran when; the ReFS/Operational log's event 147 records file I/Os over 30 s; the box writes nothing to the Application log. A box whose drain lock stays held past its retry refuses the call as `busy` and the run goes to the next builder or here ([design.md, The box side](design.md#the-box-side), `drain`).
- **Test:** `pwsh -NoProfile -File tools/builder/test-install-toolchains.ps1`, `pwsh -NoProfile -File tools/builder/test-windows-update.ps1` and `pwsh -NoProfile -File tools/builder/test-virtual-display.ps1`, each run through `tools/gate.ps1 -Slot light`. They install nothing and need no admin.
- **The Unreal engine install is not in the installer.**

### A macOS builder

A macOS builder (an Apple-silicon Mac, a dedicated builder nobody works on) is set up by `tools/builder/install-macos.sh`, run as the builder user over ssh.

The box gets onto the Mac by `gate push`, which builds it there ([design.md, `gate push`](design.md#gate-push)): the Mac needs git, cc (the Xcode Command Line Tools, `xcode-select --install`) and the Rust step below, and the PC needs a clean, committed `tools/install.ps1` install, whose `source.json` names the commit the Mac builds. The box lands in `<root>/bin/gate-box`, and the build's checkout, target folder and `build.log` live in `<root>/gate-push`.

`remote.json`'s `builders` array (an entry with `os` `macos` and a `root`) is read and routes ([design.md, remote.json](design.md#remotejson)), and the transport, payload layout, path map and PC caches follow the entry's profile.

A Mac entry may carry `outputs`, and its box brings them back like a Windows builder's (a route whose output is a TRX, as yaat's, works); the project bin a Windows builder's routed `dotnet build` adds to a repo's own list is not derived for a Mac.

A run on a builder entry brings back only what that entry's own `outputs` and `failureOutputs` list for the repo: the main lists are not inherited, so a repo the entry leaves out brings nothing back from it. Adding a pattern to an entry's `repos` for a command that makes files therefore adds the files' globs to the same entry's `outputs` and `failureOutputs` (`gate remote add outputs <repo> <glob> --builder <host>`), as career-driver's Blender jobs needed `.tmp/blender-out/**` on the Mac's entry.

A Mac's routed build brings Windows outputs back only when the entry opts the repo in with `crossBuild`, an object of repo name to a Windows runtime identifier (`"crossBuild": {"app": "win-x64"}`), which needs the repo's `outputs` list on the same entry and is for a `macos` entry alone ([design.md, remote.json](design.md#remotejson)).
The Mac then runs `dotnet build <target> -c <configuration> -r <rid> -p:AppHostRuntimeIdentifier=<rid>`, followed by the command's carried options and properties, after a passing `dotnet build` or `dotnet test` (without `--no-build`) and brings `bin/<config>/<tfm>/<rid>/` back as `bin/<config>/<tfm>/`; a command with `-o`, `--output`, `--artifacts-path`, `-a`, `--arch`, `--os`, `--ucr`, `--use-current-runtime`, `-r`, `--runtime` or an option word the router does not know gets none, and says so.
A bad `crossBuild` value drops only that entry's cross builds (`gate check` prints a `check: here: remote.json: builders[N].crossBuild…` line for it and fails), and a cross build that fails by its own exit leaves the command's status, says the Windows outputs were not brought back, and makes the next `--no-build` build first.
A cross build the box kills for its ceiling or backstop ends the run 124, and one that ends by a signal or cannot be seen to its end ends it 1.
A build whose outputs are launched on the PC and that is not opted in stays off the Mac by the `remote.json` entries alone.
A cross build needs the runtime's apphost pack for the Mac's .NET SDK, so an SDK update on the Mac changes which pack it needs; the first cross build after the update downloads it, with no step to run.
In a repo with a `.gate/windows.toml`, try the routing from a branch: on a detached `HEAD` the change cannot be told, so a run that reads the file goes to Windows, and a `--builder` pin to the Mac or `--os macos` is refused ([A repo with Windows-only projects its commands do not name](#a-repo-with-windows-only-projects-its-commands-do-not-name)).

The words a macOS builder is sent are spelled for the Mac: the recognised paths use `/`, and a relative word written with `\` (`src\Duel.sln`) is sent with `/` when the snapshot carries that file or folder, in its exact letter case.

A macOS builder takes LFS content like a Windows one: a run whose snapshot holds LFS pointers goes there when it is the first pick, with the same objects sent and checked out.

A word that still holds a `\` (a regex, a list, script text after `bash -c` or `pwsh -Command`, a path the repo does not carry) keeps the command off the Mac: it runs on a Windows builder or here, silently. A Windows builder is sent the words as written. Details: [design.md, Routing](design.md#routing).

- **Private home** runs first, before every toolchain step: it sets the builder's home to mode 700 (logging `<home> had mode <mode>; set to 700` when it changed), since the package restore's caches (`~/.npm`, `~/Library/pnpm/store`, `~/.bun/install/cache`) are made at 755 and 644 and every standard macOS account is in the home's group `staff`. It refuses a home that is a symlink or owned by another account.
- **Toolchain steps** need no sudo and land under `--prefix` (default `~/gate-tools`), Rust under `CARGO_HOME` and `RUSTUP_HOME`: .NET SDK 10.0.405, 8.0.428 and 11.0.101, the wasm-tools workload, PowerShell, Node.js, pnpm, uv and prek, Rust, cargo-nextest, just, Git LFS, Godot 4.7.2 and 4.8.0 mono (one folder each), Blender 5.3.1, Bun.
- **PowerShell startup profile** (`--only 'PowerShell startup'`) makes the startup profile every `pwsh` on the builder shares read-only. Processes that start together would otherwise write it over each other, and a damaged one crashes later starts. Run it again after a new PowerShell version is installed; on its own it leaves PowerShell itself alone, where the `PowerShell` step replaces it under running jobs.
- **Homebrew and FFmpeg** come from Homebrew, since no official source publishes a macOS arm64 FFmpeg build with a checksum. The FFmpeg step also installs zstd, for ad-hoc compressed copies to the builder. Homebrew's installer needs an admin account and refuses root, so these two steps run as an admin account, never the builder user or `sudo`: `bash install-macos.sh --admin --only Homebrew,FFmpeg`, interactively (over `ssh -t`), since the installer may ask for the admin's password.

  The builder's home is mode 700, so the admin cannot read an installer copy kept there: it runs its own copy, or pipes the script in (`ssh <admin> 'bash -s' -- --admin --only Homebrew,FFmpeg < install-macos.sh`). Without `--admin` they print the commands they would run. Auto-update and analytics are off for the builder, and its login PATH puts `/opt/homebrew/bin` after the pinned tools, so a pinned tool always wins.
- **Login PATH** writes a marked block to `~/.zprofile`. The box reads its commands' PATH from the builder user's login shell, since a non-login ssh command lacks the prefix's tools.

  The block also exports `GATE_GODOT_ROOT` (`<prefix>/godot`, one folder per Godot version holding `Godot.app`), which the box reads from the same login shell to probe the builder's Godot and to run a pinned version's install for a Godot console command.

  It exports `GATE_BLENDER_ROOT` (`<prefix>/blender`, one folder per Blender version, `5.3.1`, holding `Blender.app`) the same way, for the box's blender probe and a pinned blender's run.

  It exports `GATE_UNREAL_ROOT` (`<prefix>/unreal`) too, for a repo's own script to find an engine under. The script installs no Unreal: install the engine with the Epic launcher, then link it by its version, `ln -s "/Users/Shared/Epic Games/UE_5.9" <prefix>/unreal/5.9.0`. A Mac builder does not probe Unreal or take a run that pins a version.

  The step ends by checking that a fresh `zsh -l` finds `dotnet`, `pwsh`, `node`, `cargo`, `pnpm`, `npm` and `bun`, with `pnpm` and `npm` under `<prefix>/node/bin/` and `bun` under `<prefix>/bin/`.
- **Blender config (from the PC, not the installer):** copy this PC's `%APPDATA%\Blender Foundation\Blender\5.3` to the Mac's `~/Library/Application Support/Blender/5.3` as the builder user; a job run with `--factory-startup` reads none of it. See [A repo that runs headless Blender](#a-repo-that-runs-headless-blender).
- **Git config** sets `core.autocrlf false` and `gc.pruneExpire never`. **Cargo config**, the next step, sets `incremental = false` in `[build]` of `<CARGO_HOME>/config.toml` (or `build.incremental = false` with dotted keys), keeping every other line, and logs `<CARGO_HOME>/config.toml [build] incremental = false`: routed cargo runs build without incremental compilation, because the incremental cache was most of a work folder's size and a run's own `CARGO_INCREMENTAL` still overrides it. It refuses an inline `build` table, a key set twice, or both a `[build]` table and dotted `build.` keys, and leaves the config as it was. **Gate work root** (`--root`, default `~/gate-remote`) makes the root, `work` and `bin` at mode 700; the box refuses a root another account may write in.
- **Mute sound** mutes the Mac's default sound output, since a routed game run without a dummy audio driver plays out loud, and reads the setting back: it fails when the output still is not muted, and is skipped when the output has no mute control (some displays).

  The mute covers everything the Mac plays, and holds for the output that was the default when the step ran. A volume key undoes it, or `osascript -e 'set volume output muted false'`; `--only 'Mute sound'` sets it again.
- **Playwright 1.65.1 Chromium** runs Python playwright 1.65.1's own CLI through uv, since npm has no 1.65.1, and installs the Chromium that dnd's pytest browser tests pin into Playwright's default `~/Library/Caches/ms-playwright`, where a routed run finds it. **Playwright 1.60.0 Chromium** and **Playwright 1.66.1 Chromium** do the same for zoa-reference-cli, whose branches pin one or the other, but into `~/.zoa-ref/browsers`: the app and its tests look there and nowhere else, and the browser tests skip without theirs and so pass unrun.
- **System** runs only as `sudo bash install-macos.sh --system --user <builder user> --only System`: no sleep, restart after power loss, wake on network, the open-file limits, Remote Login, Spotlight indexing off on every volume (`mdutil -a -i off`), and Rosetta 2, which runs the x86_64-only macOS tools some NuGet packages ship (Grpc.Tools' `protoc`, which yaat's build needs). Without `--system` it prints the commands it would run.

  It also installs the launchd job `dev.gate.prune-work` (`/Library/LaunchDaemons/dev.gate.prune-work.plist`), which runs `<root>/bin/gate-box box prune --root <root>` as the builder user at load and every 2 hours and logs to `/Library/Logs/gate/prune-work.log` ([design.md, The Unix box](design.md#the-unix-box), `prune`). Its sweep ends with `git gc --auto` in each bare repository, as the Windows task's does.

  The step runs as `{builder admin}` with `sudo`; it checks the log folder and log, then that `<root>` and `<root>/bin` are the builder's own folders at mode 700, before it writes the plist, so run the Gate work root step as `{builder user}` first and give an absolute `--root` with `--system`.

  A builder without `<root>/bin/gate-box` yet gets the job and a log line saying it fails until `gate push` installs the box. To check the job after a push, run `sudo launchctl kickstart system/dev.gate.prune-work`, then read `/Library/Logs/gate/prune-work.log`: it ends with `gate: remote prune removed <n> of <m> work folders`, followed only by any `gate: remote prune gc` line.
- **Not in the installer:** FileVault off and automatic login for the builder user, so the Mac logs in and comes back by itself after a reboot or a power cut.

  `sysadminctl -autologin set` fails with error 22 on macOS 27, so automatic login is set through `/etc/kcpassword` and the `autoLoginUser` login-window preference; the prep's `filevault-off` and `autologin` steps (`tools/builder/prep-macos.sh`) do both. After a reboot, `stat -f %Su /dev/console` names the builder user once it has logged in.
- **Flags and exits** follow the Windows installer: `--only <prefix>,...` (case-insensitive prefixes, then the summary; `--only Summary` alone), `--list`, exit 2 on a bad argument or a prefix that matches no step, exit 1 when a step failed. Every step logs `OK`, `SKIP` or `FAIL` to stdout and `<prefix>/install.log`.
- **Slots:** the entry's `slots` is set by memory, not cores. Several copies of yaat-server's whole `dotnet test` suite (about 4,900 tests, 1.2-1.3 GB each), started together on a 15-core, 24 GB Mac mini, gave 1.64x one run's throughput at 2, 2.66x at 4, 3.3x at 6 and 3.74x at 8, with memory pressure normal and no swap throughout; but at 8 the Mac had under 300 MB unused against about 2 GB at 6, and one run took 2.1 times as long as alone (1.8 times at 6).

  The entry uses 6: about 90% of 8's throughput with room for a heavier suite. A cargo build or clippy run uses every core and far more memory per job, so a Mac that takes routed Rust work needs fewer slots; measure again before routing one.

  To measure, start N copies of a routed repo's suite at once, each in its own folder and `TMPDIR`, and sample `memory_pressure -Q`, `sysctl vm.swapusage` and the load every 5 s; count as foreign any `cargo`, `rustc`, `nextest`, `dotnet` or ssh-started shell outside the round's own processes, since a `gate-box` check alone misses direct runs, and take the Mac off routing (`"routed": false`) while it runs.
- **Test:** `bash tools/builder/test-install-macos.sh`, on this PC or the Mac; it installs nothing. `bash tools/builder/test-build-box-macos.sh` runs the script `gate push` sends (`MAC_SCRIPT`) against a scratch root with a real cargo build of the box; it runs on macOS only.

`gate check --builder` hints at the installer for a missing node, pwsh, ffmpeg, netfx-sdk or a rust with no minimum: the hint names `tools/builder/install-toolchains.ps1` and points to this section. On a macOS builder it names `install-macos.sh` and the step to run there, with `--admin` and an admin account for ffmpeg.

### Several builders

List each further builder in `remote.json`'s `builders` array, beside `host`. A builder that refuses a routed run or cannot be reached hands the run to the next builder that matches the command, then `host`, and the PC runs it only when none takes it (a desktop run fails instead, see below).

Which refusals hand the run on, the order, the one wait shared by every builder and the lines the run says are in [design.md, The next builder](design.md#routing); a repo owner adds nothing beyond the list.

A new builder is trialled before it joins that list ([Trialling a new builder](#trialling-a-new-builder)).

### Trialling a new builder

Add the builder as a `builders` entry with `"routed": false` (its `os`, `root` and `slots`; `repos` may stay empty or missing). No unpinned run picks or tries a not-routed builder, so the repos' ordinary runs are unaffected. Then run `gate push`, and `gate check --builder <alias>` from the repo.

Route trial commands to it with `gate run --builder <alias> --slot heavy -- <command>`. The pin needs the repo listed in `remote.json` and a command matching its patterns there, on any routed builder; list the repo under the not-routed entry itself to trial a command no other builder routes, without routing it anywhere else. The builder's own refusal or an unreachable builder fails the run (exit 1) instead of running here, and a pin the decision itself refuses exits 2, so a trial that passes ran on the new builder.

A `--builder` pin takes any command the repo routes: a pattern of the pinned builder's own list first, else one of any other routed list. So a command only one builder can run (a macOS-only script) goes in that builder's own `repos` list, where an unpinned run finds it too, and the repo's other commands can still be pinned there. `gate remote match` names the list a matching pattern sits in.

A pinned run brings back what the pinned builder's own `outputs` list for the repo, even for a command another list matched.

Once the trials are clean, set `routed` to `true` (or drop the key) and list the repos the builder runs ([design.md, remote.json](design.md#remotejson)).

## The routing trial

A trial runs the repo's full command routed, once, and assumes a local run passes: it never runs the full command locally to compare. If the routed run fails, only the failing steps or tests are rerun locally, with the narrowest command that reproduces them:

- **A step that fails locally too** is the repo's own failure. The pattern stays routed, since routed and local agree, and the failure goes to the repo as an inbox note.
- **A step that passes locally but fails routed** is a routing failure. It is fixed in the builder's setup and that step alone is retried routed, once. If it still fails, the repo's patterns come back out of `remote.json` and the failure is booked as a GATE issue.
- **A routed `dotnet test` that finds no test project** (`No test projects were found.`): `dotnet test` in Microsoft.Testing.Platform mode classifies a project by `IsTestingPlatformApplication`, not `IsTestProject`, so read that property first. It evaluates empty when the project's restore files name a package folder the builder does not have, as a sent build's do until the box restores the project.

A first routed run in a new work folder is cold, as is the first run after the builder cleared what a killed or lost run left in it, and a pair's first routed run (the folder has no pair layout yet). The gate raises its ceiling to `min(2 x ceiling, ceiling + 1800 s)` and says so. The trial still wants a `--timeout` near what a cold build takes, since the raise is at most half an hour more; the repo's ordinary routed runs keep their usual ceilings. Run one heavy trial at a time.

## A repo with a command that needs the builder's desktop

A repo with a routed command that needs the builder's logged-on desktop (a GUI test run) declares its `-like` patterns in a tracked `.gate/desktop.toml`, `patterns = ["dotnet test *Ui*"]`, at most 32, matched against the same rewritten words as the repo's `repos` patterns.

The PC consents in `remote.json`: `"desktop": {"<repo>": ["dotnet test *Ui*"]}`, each pattern listed exactly as the file spells it, letter case included. The first declared pattern a command matches decides, and a command no pattern matches asks for no desktop.

A desktop run never runs on the PC: a reason found after the pattern matched that would keep an ordinary command here (a siblings problem, a word outside the worktree, nothing to send, gitignored inputs it cannot carry, a fact that cannot be read, a word that is not valid Unicode, only macOS builders left) refuses it instead, `gate: not routed: <the reason>; a desktop run never runs here`, exit 2, before anything runs. A light desktop run is never kept here as faster here. `--local`, a `.gate/local.toml` match, a pattern without consent and an unusable `.gate/desktop.toml` still keep it here.

When no builder can run it, a desktop run fails with exit 1 instead of running on the PC: `gate: remote <alias> <reason>; a desktop run never runs here` after the builders that can take it have each been tried (a full pool, a busy work folder key, an unreachable or outdated builder hop on first). A desktop helper of another gate build than the box's, as a `gate push` that landed while the box waited for the desktop leaves, says `gate: remote <alias> replaced; trying <alias> again` and is tried once more on the same builder (a second `replaced` ends the run like the others). A busy desktop that stays busy for the run's ceiling says the box's `gate: not routed: the builder's desktop stayed busy for <n> s` first. A connection lost after the command started says `rebooted` or `unreachable` `after the command started; it may have run there`, and the run tries no other builder. `--builder` keeps its own `--builder given` line.

A locked desktop run waits for the builder's desktop up to its ceiling, then fails; it can wait that long and then run that long, so give it a ceiling that covers both. It first waits its turn in this PC's desktop queue, holding no work folder key and no remote slot, so one locked desktop run at a time of this PC (and no session or hidden run) is past the queue: other repos' runs keep the remote slots and an ordinary run of the same worktree is not refused `busy` meanwhile (`gate: waiting in this PC's desktop queue behind another locked desktop run`). Runs from another PC still wait at the builder.

Its waits in the queue, for the PC's remote pool and slots and for the work folder's key come out of that same budget, where a heavy run waits 5 minutes for the pool and its ceiling for the key, a light run waits 5 minutes and 90 s (a commit's stage and a gate in a commit's hooks wait 60 s for the pool), and it waits out a `gate warm` holding the key. A light run a critical request reroutes to a builder is not treated as a desktop run.

Without the consent the command runs here with `gate: not routed: desktop pattern '<pattern>' not allowed in remote.json`.

A `.gate/desktop.toml` the gate cannot use keeps every routed command of the repo here with `gate: not routed: .gate/desktop.toml: <problem>`, said ahead of any later reason, so fix it before relying on routing. The one locked desktop run past the PC's queue holds a remote slot while it waits for the desktop, up to its own ceiling, and the waiting box names the run that holds the desktop. Format and rules: [design.md](design.md#remotejson).

### An agent that drives the builder's desktop

An agent that drives apps on the builder's own desktop (through a desktop-control MCP server) holds the desktop with `gate desktop hold --builder <host> --holder "<what it is doing>" --ceiling <seconds> [--wait <seconds>]`, run in the background for as long as the agent drives the desktop. The builder's locked desktop runs then wait for it as for another locked run, their busy line naming the holder text, and fail at their own ceiling if the hold outlasts it. `--ceiling` is the longest the hold lasts (1 to 86400 s), so set it to cover the driving; `--wait` is how long the hold itself waits when another run has the desktop (0 to 86400 s, 0 when not given).

The hold says `gate: holding the builder's desktop as <holder> (ceiling <n> s)` once it has the desktop. To release it, stop the `gate desktop hold` process (Ctrl+C, or end it; killing `gate.exe` releases it too, since the builder's hold ends with its ssh connection), and it says `gate: desktop hold released` and exits 0. Ending it while it still waits for the desktop says `gate: desktop hold ended before it held the desktop` and exits 0, holding nothing. At its ceiling it says `gate: desktop hold ended at its ceiling of <n> s` and exits 124, and a desktop that stayed busy for the whole `--wait` exits 75. A macOS builder has no desktop to hold.

A session run and a hidden run take no desktop lock and never touch the console desktop, so a hold waits for neither and delays neither. Only a locked desktop run waits. A builder whose gate predates the verb needs a `gate push` first (`gate desktop hold: <alias> runs a gate without desktop-hold; run gate push`).

### A command that needs only the console session

A command that needs the builder's console session (its logon session, where MSYS programs and a GUI-capable process start) but never touches the desktop itself is declared under a second key, `session = ["dotnet test *Headless*"]`, beside `patterns` (either may be absent, at most 32 each, no pattern in both, letter case aside). The PC consents under its own key, `"desktopSession": {"<repo>": ["dotnet test *Headless*"]}`, each pattern exact; without it the command runs here with `gate: not routed: desktop session pattern '<pattern>' not allowed in remote.json desktopSession`. A command matching both a `patterns` and a `session` pattern is a locked run.

A session run is handed to the console session like a desktop run but never takes the desktop lock, so several session runs, and one locked run, can run on the builder at once and none waits for another. In return the repo promises, for every command a `session` pattern matches:

- It opens no window on the console desktop from any descendant. A window on a desktop the command creates itself (godot-mcp's hidden-desktop itests do) is fine.
- It raises no UAC prompt.
- It uses per-run names for credentials and named objects (mutexes, pipes, ports, temp folders), since two worktrees or PCs of one repo can now overlap where the lock queued them.

A locked console or an input desktop other than `Default` still refuses a session run, which then fails like any desktop run rather than running here. Concurrent session runs' MSYS programs start reliably because the builder's console-session MSYS keeper task (`build-box-msys-console-keeper`, in the builder steps above) keeps an MSYS process alive in that session.

Commit a `session` key only after the reinstall that carries this change, on the PC and (through `gate push`) on the builders: an older gate.exe reads the key as a `.gate/desktop.toml` problem (`session is not a key (patterns)`) and keeps all of the repo's runs here.

### A command that runs on a hidden desktop

A command that needs a desktop but not the builder's own can run on a desktop the gate creates for it, which no one sees and nothing else shares: windows create and show, `PrintWindow` and Direct3D give real pixels, and `SendInput` is refused.

A hidden run never takes the desktop lock or touches the console desktop, so it neither waits for a locked run nor shows a window on the builder. Use it by default for a desktop route, and keep `patterns` or `session` only for a command that proves it cannot run there (one that needs `SendInput`, for example).

Declare it under a third key, `hidden = ["dotnet test *Ui*"]`, beside `patterns` and `session` (any may be absent, at most 32 each, no pattern in two, letter case aside); the first declared pattern a command matches decides, `hidden` first, then `patterns`, then `session`.

The PC consents with an exact entry in `desktop.<repo>` or `desktopSession.<repo>`; there is no key of its own. Without it the command runs here with `gate: not routed: desktop hidden pattern '<pattern>' not allowed in remote.json desktop or desktopSession`.

To prove a command there before moving it, run `gate run --desktop hidden -- <command>`: a command matching a declared and consented pattern of any mode runs as a hidden run, this run only, and `--builder <host>` may pin it.

Prove it on a Windows builder: a macOS one runs the command with no hidden desktop (below). The log's hand-off line (`gate: the desktop helper pid=<h> started the command pid=<c> on the hidden desktop gate-<32 hex>`) shows it ran there; a locked or session run says `on the visible desktop`.

A macOS builder takes a `--desktop hidden` run too, and runs its command as a plain one, when the command matches a pattern and the desktop pattern and consent above are in place (`--os macos` needs the pattern in the Mac's own `repos` list). Use it for a windowed program that also runs on a Mac, such as a render of the app: nobody sits at that machine, so its window covers nothing. `--os macos` or `--builder <host>` picks it.

Without the option a command matching a desktop pattern never goes to a Mac. A run the Mac refuses goes on to the next builder, and is refused, never run here, when none is left.

A command no consented desktop pattern routes, and any command under a parent gate, runs on this PC instead, on a hidden desktop of its own, whatever its slot. With no parent gate, one matching no pattern says `gate: not routed: --desktop hidden routes only a command matching a pattern of .gate/desktop.toml`, and one whose pattern is not allowed says the `not allowed` line above. The log then says `gate: running here on the hidden desktop gate-<32 hex>`.

It is still refused, exit 2, when a required sibling is absent, when a `--builder`, `--os`, `--lock` or `--godot` run would run here, or when a consented desktop run would be kept here; a builder that no longer proves it is skipped, and a consented desktop run its builders refuse ends failed, never running here.

Give `--desktop hidden` alone to a windowed command nobody is meant to look at, such as a Godot render: it needs no pattern and no consent, is taken on every slot, and stays on this PC unless a consented desktop pattern matches it. Add `--local` (with `--reason`) only to keep here a command such a pattern would send to a builder, by the same rule as any other `--local` run.

A command matching a `hidden` pattern that `remote.json` does not allow, run without `--desktop hidden`, is no desktop run: it runs here with the `not allowed` line above, never the `a desktop run never runs here` refusal of a consented desktop run.

Once the proof run passes, move the pattern from `patterns` or `session` to `hidden` in `.gate/desktop.toml`; the `remote.json` entry stays as it is. A repo that has not moved keeps its locked runs unchanged.

Commit a `hidden` key only after the reinstall that carries this change, on the PC and (through `gate push`) on the builders: an older gate.exe reads the key as a `.gate/desktop.toml` problem (`hidden is not a key (patterns, session)`, or the like) and keeps all of the repo's runs here.

## A repo with a command that stays on this PC

A repo with a command that needs this PC (its WSL state, a service or device only this PC has) declares its `-like` patterns in a tracked `.gate/local.toml`, `patterns = ["dotnet test *Lan*"]`, at most 32, matched against the same rewritten words as the repo's `repos` patterns. No consent in `remote.json` is needed, since the file only keeps commands here.

A command it matches runs here with `gate: not routed: .gate/local.toml keeps it here (<pattern>)` and is journalled `notRouted: declared local`; the check runs right after the repo's patterns match, before the siblings and desktop checks.

A `.gate/local.toml` the gate cannot use keeps every routed command of the repo here with `gate: not routed: .gate/local.toml: <problem>`, so fix it before relying on routing. A repo that cannot commit the file keeps it in its declarations folder ([design.md](design.md#remotejson)). `gate check` does not report it.

A command that matches none of the repo's `repos` patterns stays here whatever the file says, so it needs an entry only when it is long, to keep it from being refused as too long to run here.

## A repo with a job that reads data outside the worktree

A word naming a path outside the worktree keeps a run on this PC, and no pattern overrides it. A long job over a data folder outside the repo (a large private folder on another drive) routes through the `inputs` route instead, with no gate change:

- A PC-side job command mirrors the folder into an ignored folder of the worktree, `.tmp/blender-data/` (`robocopy /MIR`, a real copy that keeps modified times, since `inputs` skips links and its hash cache reads them), runs the repo's wrapper through the gate, then copies the results back.
- The tracked wrapper reads the mirror by its relative path and writes results to `.tmp/blender-out/`. A script it runs must be tracked too: a gitignored script that no `inputs` glob covers does not reach the builder; a failing routed run names such a script in a `gate: hint:` line, and the fix is an `inputs` glob.
- `remote.json`: `repos` names the wrapper alone, `inputs` gains the mirror's glob, and `outputs` and `failureOutputs` gain the results' glob. A `.tmp` glob must name the folder `.tmp` exactly.

Naming the wrapper rather than the tool keeps ad-hoc runs of the tool on this PC.

For Blender, long headless jobs (`blender -b`) route this way, and an interactive Blender, one driven over its MCP server included, stays on this PC. A repo's private data folder may be copied to the Windows builder, which is the owner's own machine, so that its jobs can route. The rejected alternative is a gate feature that carries the outside folder and rewrites the words naming it, which needs its own lock, prune and safety checks.

The first run sends the whole folder and later runs only what changed. A put past 4 GiB falls back to this PC. Each worktree holding the mirror sends and keeps its own copy, and every routed run from it hashes the mirror, so one worktree should hold it. Every routed command runs as the same builder user, so a copy on a builder is readable by any repo's routed run.

## A repo that measures on a builder

A measurement that needs a machine to itself (a timing or profiling run) can run on a builder, with nothing else of gate's beside it ([agents.md, Measuring on a builder](agents.md#measuring-on-a-builder)). A repo opts in with the top-level `critical` table of `remote.json`, an object of repo names to command patterns, matched as `repos` patterns are:

```
"critical": { "<repo>": ["<pattern>"] }
```

Add a pattern with `gate remote add critical <repo> "<pattern>"`; the table has no per-builder form. The command also needs an ordinary pattern of the builder it goes to, so build it there with an ordinary run first, as a critical run's 10 minutes cover its checkout and build. A repo the table leaves out keeps every critical gate on the PC.

## A repo whose agents run scratch scripts

Agents write throwaway tests, mutation runs and probes under `.tmp/`, which git ignores, so a routed run does not carry them. One folder that travels both ways lets them route without sending the rest of `.tmp/`: `.tmp/routed/<name>/`, as towercab-3d has it.

- `remote.json`: `repos` gains the runner on that folder (`node .tmp?routed?*`; a test runner's wildcard already covers a config file named there), and `inputs` and `outputs` each gain `.tmp/routed/**`. Files the run writes there come back, and nothing else of `.tmp/` is sent.
- The scripts use paths relative to themselves (`import.meta.dirname`, `__dirname`), since a full path of the PC does not exist on the builder.
- The caller deletes a `<name>/` once it is done with, since every routed run of that worktree sends the whole folder.

## A repo with Windows-only projects its commands do not name

A routed `dotnet test` of a Windows-only project already stays off a macOS builder, but a script such as `pwsh tools/test-all.ps1` hides which projects it tests.

A repo that wants such a script on the Mac only while no Windows-only project is affected declares the paths of those projects in a tracked `.gate/windows.toml`, `paths = ["tools/Windows.Hook/*", "tests/Windows.Hook.Tests/*"]`, at most 32 `-like` patterns matched against whole root-relative `/` paths, letter case ignored and `*` crossing `/`.

A root entry matches only the worktree's own paths, and a sibling's paths match only the entries starting `../<sibling>/`.

A project of a declared sibling (present or not) is written `../<sibling>/<path>/*`, the sibling being one `.gate/siblings.toml` declares: all three of yaat's Windows-only test projects live in its sibling yaat-server, so yaat lists each project's tool and test folders there: `../yaat-server/tools/Yaat.CrcDriverHook/*`, `../yaat-server/tests/Yaat.CrcDriverHook.Tests/*`, and the same two for `Yaat.ClientDriver.Mcp` and `Yaat.CrcProbeHook`.

No consent in `remote.json` is needed, since the file only keeps runs off the Mac.

A macOS pick (whatever the command, except a readable `dotnet test` of one named project whose project references all lie clear of the declared paths, see below) of a change that touches a declared path, or whose change cannot be read, goes to the next builder that is no macOS one, else `host`, else runs here.

It says `gate: kept off the macOS builder: the change touches <path> (<file>)` or `gate: kept off the macOS builder: cannot tell whether the change touches <file>'s paths: <why>`, `<file>` being `.gate/windows.toml` or the path of the declarations-folder copy that was read.

A `dotnet test` that names one project stays on the Mac with no change read and no kept-off line when every project in its `ProjectReference` closure has a folder clear of the declared paths. The project is a word after `test` ending `.csproj`, `.fsproj` or `.vbproj` that does not start with `-`, the value of `--project=` or `--project:`, or the folder right after `test` holding exactly one project file and no solution; an option's value or a later positional word is never read as the project.

The command's first word must be the dotnet program itself: a wrapping script such as `pwsh <script> -- dotnet test ...` keeps the rule above. With no tested project no file is read, and on a clear closure the `.gate/windows.toml` source lines (where it was read from, an unusable declarations folder) are logged once.

A declared entry's literal prefix (before its first wildcard or backtick) overlaps a folder when either is a path prefix of the other, letter case ignored, and a file declared in a folder above the project (such as `tests/Directory.Build.props` or a root `Directory.Packages.props`) overlaps it too. An entry naming an absent sibling matches nothing and does not make the closure not clear.

A closure that is not clear takes the rule above: a reference that cannot be read or lies outside the worktree and its siblings, more than 256 projects, a `.gate/windows.toml` with a problem, or a closure project holding an `<Import`. A `Directory.Build.props` or `.targets` above any closure project that names `ProjectReference` does the same.

So does any other item `Include` part (`Compile`, `Content`, `None` and so on; `PackageReference`, `PackageVersion`, `Using` and `InternalsVisibleTo` are names and skipped) in a closure project or such a build file that holds `$(` or `%(`, lies outside every tree root, or lies outside the project's folder in a folder a declared entry overlaps.

A `--builder` pin to the Mac, and an `--os macos` run, are refused with the same words. For a single run that needs Windows where no file says so, pass `--os windows` rather than `--local` or a pin to one builder ([design.md, Routing](design.md#routing), OS pick).

The change is what differs from the merge-base of `HEAD` with `refs/remotes/origin/HEAD` (else `refs/remotes/origin/main`, which also stands in for an `origin/HEAD` that names no commit): committed, staged or unstaged changes and untracked files git does not ignore.

A clone without either ref, a detached `HEAD`, a shallow clone, a merge-base git cannot find, a git call that fails or does not answer in time (10 s in all) or a changed path that is not valid UTF-8 cannot be told, so the run goes to Windows.

A declared sibling with nothing at its name beside the root is absent: the run routes without it, an entry naming it reads as untouched, and no git runs in it.

A present sibling that is a link or junction, is a folder with no `.git`, is not allowed in `remote.json` or is the worktree's own folder is checked before any git runs, and steers nothing: the run stays here with the sibling's own reason, `gate: not routed: sibling <name> is a link or a junction`, and a `--builder` pin to the Mac is refused with `gate: --builder <builder> cannot route this run: sibling <name> is a link or a junction`.

A `.gate/windows.toml` with a problem (an entry naming a sibling but no path in it, for one) also sends the run to Windows, and the log names the problem. The main repo's change is read only when some entry is not a `../<sibling>/` one, and git runs without taking `.git/index.lock`. A repo with no file, or with `paths = []`, asks no git. The file may sit in the declarations folder; `gate check` does not report it ([design.md](design.md#routing), Windows paths).

## A repo whose builds read its own variables

A routed run sends none of the caller's environment but the `--env` pairs, and warns when the caller holds a variable that run drops. The warning knows the build variables (`NuGetAudit`, `RUSTFLAGS` and the `NUGET_`, `MSBUILD`, `CARGO_BUILD_` and `CARGO_PROFILE_` families); a repo whose commands read others declares their name prefixes in a tracked `.gate/env.toml`, `prefixes = ["COLLIE_"]`, at most 32, each ASCII letters, digits and `_`, none starting `GATE_`.

The line `gate: a routed run does not send the caller's <names>; --env NAME sends it` then names the caller's variables starting one too, so a caller adds `--env NAME` where the command needs it: the gate never sends a declared variable by itself, since it may hold a secret.

A file the gate cannot use says `gate: .gate/env.toml: <problem>; only the build variables are watched` and the run still routes. The file may also sit in the declarations folder; `gate check` does not report it ([design.md](design.md#command-environment)).

An `--env` value that is one whole drive-absolute path inside the worktree, or a pair's sibling, reaches the builder's command as that file's path in the builder's work folder; any other value goes as given ([design.md](design.md#command-environment)).

A gitignored folder such as `.tmp` may not exist in the builder's copy, so the command creates it before writing there, and a file it writes there comes back only through one of the repo's outputs globs.

## A .NET repo that recompiles everything after each commit

The .NET SDK writes HEAD's commit sha into every assembly's informational version, so any commit, an empty one too, makes every project of a solution compile again, routed or here. A routed commit hook that builds meets a new sha on nearly every run.

Two properties in the root `Directory.Build.props` keep the sha out: `<IncludeSourceRevisionInInformationalVersion>false</IncludeSourceRevisionInInformationalVersion>` and `<EnableSourceLink>false</EnableSourceLink>`. With a GitHub remote the SDK also writes the sha into each project's source link file, a compiler input, so the first property alone changes nothing there.

A project that shows or compares the sha sets the first back to `true` for itself, so only that project compiles again. A repo that publishes packages or symbols for others to debug into keeps source link on for its release build.

## Keeping a killed run's finished work on the builder

When a command is ended mid-run (killed at its ceiling, or its client lost), the Windows builder's next run clears every file that command wrote in the work folder. A repo whose builds keep a slow cache there names its folders in a tracked `.gate/spare.toml`, `folders = ["build/cache"]`, at most 32 entries, each a `/`-separated folder below the worktree root written as a `carriedFolders` entry is (`*` and `?` within a name, matched ignoring letter case, no `.`, `..` or `**` name). An entry spares everything below every folder it matches; on a pair run the list is the main repo's.

The list spares files only in that clear. A spared folder must be gitignored, or the checkout's `git clean -fdq` deletes it on every run; the clear after a layout change, `checkout --force` of tracked files and a prune ignore the list. The macOS builder's clear deletes no files, so it needs none. It needs no `remote.json` consent.

A file the gate cannot use says `gate: .gate/spare.toml: <problem>; the box's clear spares no folder` and the run still routes. The file may also sit in the declarations folder ([design.md](design.md#command-environment)).

## A repo whose git hooks run heavy checks

A heavy gate started inside a git hook stays local silently unless `remote.json` names its repo in `hooks`, an array of repo names matched in any letter case: `"hooks": ["<repo>"]`. A value that is not an array of non-empty strings consents to no repo, and the rest of the file is still read ([design.md, remote.json](design.md#remotejson)).

The key is for check-only hook commands (a build, clippy, a format check). A routed fixer's patch comes back to the worktree under prek's stash, so a fixing hook stays local. A commit stage, which runs the whole `prek run --hook-stage pre-commit` on a builder, is the exception: its fixes are applied to the index and the worktree by the stage's own rule (design.md, Sync-back).

A second array, `commits`, names the repos whose commit's pre-commit hook stage may route as one run, read like `hooks` (a bad value consents to no repo and `gate check` says it; [design.md, remote.json](design.md#remotejson)).

The hook entry calls the repo's launcher, `pwsh -NoProfile -File tools/gate.ps1 run ... -- <heavy command>`, never a bare `gate run`, as every other call does (scripts, docs and agents' own commands alike): a hook runs on every machine that commits, and on a clone without gate.exe the launcher runs the command directly. The repo's patterns must match that command.

The `git commit` that runs the hook is gated on `--slot heavy` when its hooks build or run analyzers, else on `--slot light`: the commit holds that slot for all its hooks, and a `--slot none` commit runs on a light slot and says to pass one of the two.

A heavy commit covers its hook's gate, which still routes and takes its own remote slot; a light commit does not cover a heavy hook gate, which takes a heavy slot of its own (and routes). The commit's end-of-run line says whether the hooks fit the slot. The `git commit` itself stays local, after its pre-commit stage when the repo is in `commits` and the commit is eligible.

A repo opts in with `"commits": ["<repo>"]` in `remote.json`. An eligible commit (a plain `git commit` on a heavy or light slot with no covering parent, none of the blocking variables set, a prek shim as its pre-commit hook, no submodule checked out away from its pin) runs `prek run --hook-stage pre-commit` on a Windows builder under the commit's own slot, then stages the hooks' fixes and commits. The stage refuses the commit, writing nothing, when `HEAD` or the index changed while the hooks ran (an unrelated `git add` included) or when the fixes clash with unstaged edits; the fixes are then kept at `refs/gate-remote/<key>-back`. A stage that cannot start leaves the commit exactly as without it. Why a commit stays local is in the run's log: `gate: the commit's hooks run here: <reason>`. After a passed stage the commit's pre-commit hook does not run again here while `HEAD` and the index tree are what the builder checked; any change, or a hooks folder gate cannot forward, runs the local hooks, and a commit that differs from the checked one ends the run with 1, the commit kept ([design.md, Commit run](design.md#critical-drain-and-nesting)).

A hook that needs restored output declares its preparation in a tracked `.gate/stage.toml`, which has the schema of `.gate/warmup.toml` (`commands`, `timeout`; the default is 600 s, not 1800). The Windows builder runs its commands in the run's checkout after the tool and package restores and before the hooks, on a commit stage and on a routed `prek run` that names its files ([design.md, The box side](design.md#the-box-side), stage preparation).

A repo whose hooks call pnpm, bun or npm needs one: the package restore looks only at the routed command's own first word, so a `prek run` restores no packages by itself. For a `pnpm -C web lint` hook it is `commands = [["pnpm", "-C", "web", "install", "--frozen-lockfile"]]`.

A C# repo's format hook uses `gate csharp format` instead, which restores the projects it formats itself ([design.md, `gate csharp format`](design.md#gate-csharp-format)), so it needs no `.gate/stage.toml` for it. Its hook entry is `pwsh -NoProfile -File tools/gate.ps1 csharp format` with `language = "system"`, `types = ["c#"]`, `require_serial = true` and `stages = ["pre-commit"]`.

yaat's `dotnet format --no-restore` hook is the case: a cold work folder has no `obj`, and the formatter's fixes come out wrong without it, so yaat's file is `commands = [["dotnet", "restore", "yaat.slnx"]]`. A command that fails, runs past its budget or changes a tracked or untracked file refuses the stage (`tools`), so it moves to the next builder or the hooks run on the PC.

Only hooks that run with `GIT_INDEX_FILE` set (pre-commit and commit-msg) need the `hooks` consent: a pre-push hook's gate routes by the repo's patterns like any other run. Every gated repo carries a committed copy of this repo's `tools/gate.ps1`; claude-config's `tools/sync-launchers.ps1` gives a first copy to each repo it lists that has none and keeps every copy current, and `~/.claude/tools/gate.ps1` is the same wrapper for a caller outside any repo.

## A repo whose short runs a cold folder would push past their ceiling

A repo whose short routed runs (a filtered test of a minute) would meet a cold builder work folder declares warm-up builds in a tracked `.gate/warmup.toml`, and `remote.json` consents to it under `warmup` ([design.md, gate warm](design.md#gate-warm)).

Routed runs go to the builder from a new worktree's first run, warm or not: the first run in a new work folder is cold, with its ceiling raised, and says to prewarm the next new worktree with `gate warm`. Run `gate warm` in a new worktree before its first routed run to find the folder warm.

## A repo that fans out many routed runs at once

A worktree has one work folder on each builder, and its routed runs that keep to it take turns: a second such run says `gate: waiting for this worktree's work folder on <host>, which another of its runs holds` until the first ends, and a run that would fall back `busy` at its bound waits on when the first is due to end by its usual time (within 30 s) inside the second's own `--timeout`, saying `gate: waiting past the work folder wait on <host>: ...` ([design.md](design.md#routing)).

So a script that starts many such runs in parallel from one worktree runs them one at a time, each paying its own push and fetch.

To fan out, loop over the runs inside one gate call (a tracked wrapper script the repo routes), which keeps one warm folder and pays one push. A fan-out of long, independent runs can use one worktree per lane instead, each lane a cold folder on its first run.

Concurrent runs that bring no outputs back, a command `noOutputs` lists among them, are not held to one folder: up to three run at once (never a sibling pair, desktop, `--lock`, `--godot` or commit-stage run), the second and third in the worktree's later [lanes](GLOSSARY.md), each a work folder of its own ([design.md](design.md#routing), Work folder lanes).

## A repo that builds a Godot project

Route the project's `--import` step beside its `--build-solutions` step, and list the import's state in `outputs`: `<project>/.godot/imported/**`, `<project>/.godot/editor/**`, `<project>/.godot/*.cfg` and `<project>/.godot/*.bin`. `.godot/` is gitignored, so the snapshot never sends it: an import run here leaves the builder's work folder with nothing imported, and the routed `--build-solutions` that follows imports every asset again.

Godot's threaded import can corrupt its own heap now and then, on this PC and on a builder alike, and the run ends in a crash status (an access violation or a heap corruption) that a rerun does not repeat. A caller script reruns a Godot step once when it ends that way; clearing the work folder does not help, since the cold import that follows is the step that crashes.

The Windows builder holds the Windows x86_64 export templates of each Godot version the installer installs, so a routed `--export-release` or `--export-debug` of a Windows x86_64 preset finds them. Other platforms' templates are not installed there, and the macOS builder has none. The gate does not check for templates: a missing one shows as a failed export, not a fallback to the PC.

A repo that exports with a template of its own keeps it at `C:\godot-templates\<repo>\<template version>\` on the PC and on the Windows builder, so the one path its preset names (`custom_template/release`) holds on both. The builder's copy is put there over ssh, elevated, with the installer's write-deny for the builder user on `C:\godot-templates`, and is replaced by hand when the repo pins a new template. The repo's export script checks the file's SHA-256 against its pin before the export, on whichever machine runs it.

The gate makes no folder for an export's target: `.tmp/export/` is gitignored, so a routed export runs through a tracked script that creates it first, and the repo's `outputs` name it.

A play or import that would route runs on the PC instead, saying why, while the PC's Debug build of its project is the newer one, as after a Debug build that ran here; a routed Debug build of the project that passes lets it route again. Only a command whose first word is Godot is read, so a wrapper script routes as it did ([design.md, Routing](design.md#routing), the Godot built-here record).

A repo that tests under two engines runs its suite once per version with `gate run --godot <x.y.z>`, which uses the builder's install of that version in place of the repo's Godot pins and never runs on the PC. It picks the engine only, not the `Godot.NET.Sdk` version a C# project builds with.

The two engines share the worktree's one work folder, `.godot` included, as they do in one checkout on a PC, and such runs take turns on it. A caller that wants them apart, or running at once, uses a worktree per engine.

Godot keeps `user://` under `%APPDATA%`, which every run on a builder shares. A scene that writes there gets a profile of its own with `--env APPDATA=<a folder of the worktree>`, which a routed run sends as its place in the builder's work folder.

Ignore `*.tmp` and `~RF*.TMP` in the repo's `.gitignore`. Godot saves a file by writing a temporary beside it and swapping it in, so a crash mid-save leaves those names behind, and the sync-back brings back every untracked file a run leaves, as a local run would leave it in the worktree.

## A repo that builds with Unreal Engine

The engine is not in the worktree and not on the builder's `PATH`: the builder holds its engines side by side under `GATE_UNREAL_ROOT`, one subfolder per version named `x.y.z`, each with `Engine\Build\Build.version` ([design.md, Tool probes](design.md#the-box-side)). The engine install is not part of `tools/builder/install-toolchains.ps1`: a session installs an engine by hand over ssh. `gate check --builder` shows the versions it lists.

- **Installing an engine on a Windows builder.** An engine is about 30 GB in about 260,000 files, and a plain `tar` or `scp -r` stream of that many small files crawls (4.5 MB/s against the link's 43 MB/s, measured for 5.8.3).
  - Copy the PC's install with claude-config's `tools/builder-copy/builder-copy.ps1` (`-Source <the PC's UE_5.x folder> -Dest C:\unreal\<x.y.z>`), or pack it with 7-Zip on the PC (`-mx=1`, 30.3 GB to 11.8 GB), send the one archive, and unpack it on the builder.
  - A remote unpack run under the gate needs output on its console (7-Zip's `-bsp1`): an ssh command shows no CPU on the PC, so a silent one is killed as `STALLED`, while the remote process runs on.
  - Before the copy, exclude the root from Defender (`Add-MpPreference -ExclusionPath C:\unreal`, as `C:\godot` is). Once the copy holds, set `GATE_UNREAL_ROOT` machine-wide to the root, and give the root the write-deny for the builder user that the installer's `Add-BuilderWriteDeny` puts on the Godot root.
  - The automation tool writes its cook log and staging manifest inside the engine, so make `Engine\Programs\AutomationTool\Saved` and `Engine\Intermediate\Build\BuildCookRun` where they are missing, and grant the builder user modify rights on those two alone (`icacls {folder} /grant "{builder user}:(OI)(CI)M"`); an explicit grant wins over the inherited deny.
  - An engine from the Epic launcher packages no `Test` configuration. One built from source does: `RunUAT.bat BuildGraph -target="Make Installed Build Win64"` with `Engine/Build/InstalledEngineBuild.xml` and `GameConfigurations=Development;Test;Shipping`, whose output folder is installed like any other. The build needs `pdbcopy.exe` from the Windows SDK's debuggers.
  - A second build of a version the root already holds goes outside the root, since the root has one folder per version. The Windows builder's Test-capable build is at `C:\unreal-test\<x.y.z>`, with the same Defender exclusion, write-deny and two writable folders, and the builder user's variable `UE_TEST_ROOT` names it. The gate neither probes nor pins it: a repo's package script takes `UE_TEST_ROOT` for a Test or Shipping package and `UE_ROOT` or `GATE_UNREAL_ROOT` for everything else.
  - Check it with `gate check --builder` from a repo whose `.gate/toolchain.toml` pins the version: `unreal <x.y.z> ok (needs <pin> exactly)`.

- **The pin.** The repo pins the engine in `.gate/toolchain.toml`, `unreal = "5.8"`, an exact pin like godot's: `"5.8"` takes any 5.8.x and `""` any version. A builder without a matching engine keeps the run here with the mismatch line. The gate picks the highest matching engine and the box sets `UE_ROOT` to its folder for every command of the run.

  A repo whose build reads another variable for the engine (ue-mcp's `UE_MCP_TEST_ENGINE_ROOT`) names it in the manifest's `[env]` table, `UE_MCP_TEST_ENGINE_ROOT = "unreal"`, and the box sets it to the same folder; a PC engine path outside the worktree passed with `--env` is not rewritten for the builder, and `UE_ROOT` itself is refused there. `gate check` shows an `[env]` entry the gate cannot use.
- **The routed command is a tracked wrapper script.** It builds absolute `-project=` and `-archivedirectory=` paths itself, because `RunUAT.bat` `pushd`es into the engine and the router sends worktree paths as relative ones. It reads the engine from `UE_ROOT`, with its own fallback for the PC, where nothing sets it.
- **The .NET Framework SDK.** A manifest naming `unreal` at any version also needs a `netfx-sdk` of 4.6.0 or later, the SDK `UnrealBuildTool` looks for, which the gate adds itself. The installer's step `.NET Framework 4.8 Developer Pack` provides it, and a builder without it keeps the run here with the mismatch line. `gate check` here judges it too, unless `GATE_UNREAL_ROOT` is unset on this PC, where it says it is not checked.
- **The archive** goes to a gitignored folder outside `.tmp/`, named in the repo's `outputs`, so it is not left in `.tmp/`, whose files come back only when the run wrote them and a glob names `.tmp`.
- **What stays local:** commandlets that write into ignored content, a packaged-game run that needs a GPU when the builder has none, and the editor.
- **Git LFS.** A repo with LFS-tracked files routes with them: the PC sends the objects the snapshot's pointers name to the builder's per-repo LFS store, and the box checks them out with no download.

  A Windows and a macOS builder both take LFS content.

  The builder needs git-lfs 3.1.3 or later whenever a tracked `.gitattributes` names the LFS filter (a builder without it keeps the run here, `parity`), and the PC must hold the objects: run `git lfs fetch` first, else the run falls back `lfs` with a log line naming the missing object. See [design.md, Routing](design.md#routing) (Git LFS).

## A repo that drives a headless browser

The Windows builder has no Edge or Chrome, but Playwright's Chromium is there for every run: `PLAYWRIGHT_BROWSERS_PATH` names its folder, and the program is `chromium-<n>/chrome-win64/chrome.exe` below it. A script written for an installed browser takes its path from there.

A headless browser draws with the builder's graphics card in an ordinary routed run, with no desktop declaration and no `--desktop hidden`: `--headless=new --use-angle=d3d11 --ignore-gpu-blocklist --force_high_performance_gpu`. The page's `UNMASKED_RENDERER_WEBGL` names the card, and a script that needs it checks that name, since a browser with no card falls back to drawing on the processor.

A key the page needs goes with a bare `--env NAME`, once the owner has allowed it on the builder. Frame times are the builder's, so they compare two versions of the code within one run and do not say how the app feels on the PC.

## A repo that runs headless Blender

Blender is not on the builder's `PATH`: each builder holds its installs side by side under `GATE_BLENDER_ROOT` ([design.md, Tool probes](design.md#the-box-side)). The Windows builder's installer step `Blender` copies the PC's `Blender 5.3` folder under `C:\Program Files\Blender Foundation` and sets the variable; the Mac installer's `Blender 5.3.1` step puts `5.3.1/Blender.app` under `<prefix>/blender`, which its login block exports. `gate check --builder` shows the versions each lists.

- **The pin.** The repo pins `blender = "5.3"` in `.gate/toolchain.toml`, an exact pin like godot's (`"5.3"` takes any 5.3.x). A builder with no matching install is skipped for `parity`, so the job routes to either builder that has one and runs here otherwise.
- **The path.** Name an `[env]` variable the job's wrapper reads, `BLENDER_EXE = "blender"`, in place of a Windows path: the box sets it to the chosen install's executable (`blender.exe` on Windows, `Blender.app/Contents/MacOS/Blender` on the Mac), so one tracked wrapper runs on both. A PC path outside the worktree, as an install's is, passed with `--env` is not rewritten for the builder.
- **The config.** Copy the PC's Blender config to each builder as the Builder setup steps say. A job run with `--factory-startup` reads none of it.
- **The GPU.** A Mac job that wants the GPU lists `METAL` among its Cycles devices.
- **Mac first.** List the job's pattern on both builders with `gate remote add repos <repo> "<pattern>" --builder <host>` (and the Windows builder's own `repos`), then rank the Mac first with `gate remote add first <repo> "<pattern>" --builder <host>`, `<host>` being the Mac's alias. A free Mac then takes the job ahead of a warmer or faster Windows builder, and Windows takes it when the Mac is down, full or lacks the pinned Blender.

  A Mac with no free slot ranks like any full builder, after every builder with room.

## Build files that read back as zeros

When a caller reports build files that are the right size but all zero bytes, check for a crash of the PC before reading any gate code. Three things point to one:
- System events 41, 6008 or 1001 near the time.
- A run of NUL bytes in the PC's journal (`events.jsonl`, [design.md](design.md#journal)).
- A gate with a `take` line and no `release`.

A crash loses data that was not yet written to every drive at once. NTFS can keep a file's new size while its contents never reach the disk. The gate never leaves a file like that: the outputs install unpacks into a stage it removes on any error, and it replaces a worktree file only by renaming a complete, verified copy over it.

## Taking a builder out for maintenance

A reboot, an install that needs one, or any other work that would break a run on the builder starts by draining it with `gate drain`, never by waiting for it to go idle while it stays in `remote.json`: new runs keep arriving, so that wait has no end.

1. Run `gate drain`. It raises a barrier on the builder `remote.json`'s `host` names (`gate drain --builder <host>` drains another builder the file lists) and waits, naming on stderr the runs still going there. While the barrier stands, routed runs from every repo wait on their PC for the lift and then start on the builder in arrival order; none falls back to a local run because of the drain (except a commit's stage, whose hooks run on its PC once its share of the commit's ceiling is spent), and the wait does not count toward a run's `--timeout`. `remote.json` stays as it is.
2. Wait for `gate: drain: the builder is drained; gate drain --lift lifts it`. There is no cutoff, since each routed run ends at its own ceiling. A run still live past the longest routed ceiling is looked into, never cut off by the reboot. Ctrl+C leaves the barrier standing; `gate drain` again resumes the wait, and `gate drain --status` says how the drain stands.
3. Do the work. Windows updates install through the builder's nightly drained task (`\build-box\gate-windows-update`, see Builder setup), and a reboot it leaves pending waits for the owner; `gate check --builder` says when a Windows builder has one pending. A reboot needs the owner's yes first, asked once the builder is drained, so the owner can watch the machine through it. After a reboot, confirm that the console session logged back on (autologon), which the desktop route needs.
4. Run `gate drain --lift` (with the same `--builder`), and check the builder with `gate check --builder <host>`. If anything blocks the work partway, lift first, so the builder never stays drained. The runs that waited start in arrival order.

The barrier lapses on its own 30 minutes after it was last raised. `gate drain` raises it again every 5 minutes while it waits, but once it has said drained and exited nothing does, so work that outlasts 30 minutes runs `gate drain` again before the lapse. A lapse is said to the drain, to every waiting run and to the next `gate drain`.
