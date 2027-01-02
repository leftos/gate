# Changelog

What changed in each version of gate, newest first. `gate --version` prints the version and, after a `+`, the commit the build came from. Builds before 0.2.0 all called themselves 0.1.0 and were never released.

## 0.2.0 - 2027-01-01

The first release. This section describes gate as a whole; later ones list what changed.

### Running commands on this PC

- Heavy commands from every session and terminal share a fixed number of slots, so they take the machine's cores in turn.
- Light commands have slots of their own, and a measurement can have the whole machine to itself.
- A waiting command says how many slots are busy and when the first should be free.
- A command that hangs or passes its time limit is ended with everything it started, judged against how busy the machine is.
- Each run keeps its whole output in a log and ends on one line that says whether it passed.
- gate learns how long each command usually takes, and can set the time limit from that.

### Running commands on builders

- Commands a repo lists can run on another Windows machine or a Mac over ssh, your uncommitted changes included.
- A command that several builders can run waits for all of them at once and takes the first free place.
- A repo can list its commands in a file of its own, which `gate remote move` writes from this PC's settings and `gate remote add` extends.
- What the command changed or built there comes back to your worktree.
- A command that no builder can take runs on this PC instead and says why.
- `gate check` names the tools a repo needs that this PC or a builder lacks.

### For agents

- Repos call gate through a committed `tools/gate.ps1`; `help agents` prints the calling rules.
- For a repo with a routing file of its own, run `gate remote add` and `gate remote remove` in one of its worktrees, then commit the file.
- A run exits with its command's own status; 124 means gate ended it for a stall, its time limit or the backstop.
- Options, output lines and file formats may change until 1.0; each such change is listed under this heading.
