//! The refusal of a gate started under an orphaned script: at start, a gate with no live parent gate walks its own
//! ancestors to the first one whose parent is gone, stepping over Git Bash's fork stub to a live MSYS parent as the
//! MSYS runtime records it, and refuses when that one is a shell running a script or a command, whose caller was killed
//! and left the script stepping on alone. The walk ends at a live gate, refusing nothing: a gate under a live gate was
//! started by that gate's command, and that gate judged its own caller when it started. An elevated gate is not judged:
//! an agent's killed sequence never runs elevated, and `sudo`'s elevated side exits once it has started its command.

use std::io;

use gate_router::escaped as shown;
use gate_win32::MsysParent;
use jiff::Timestamp;
use proc_table::{ProcessInfo, ProcessTree, Win32ProcessTable, command_line_of};

/// How a walk reached a process of its chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reached {
    /// This gate itself, where the walk starts.
    Own,
    /// As the Windows parent of the process before it.
    Parent,
    /// Through the MSYS runtime's record of its parent.
    Msys,
}

/// One process of the chain a refusal names, from this gate up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// The executable's name, as the process table gives it.
    pub image: String,
    /// The process's pid.
    pub pid: u32,
    /// When the process started, when that could be read.
    pub start: Option<Timestamp>,
    /// How the walk reached it.
    pub reached: Reached,
}

impl Step {
    /// The step for `process`, reached as `reached` says.
    fn of(process: &ProcessInfo, reached: Reached) -> Step {
        Step {
            image: process.name.clone(),
            pid: process.pid,
            start: process.created,
            reached,
        }
    }

    /// The step as the chain line writes it, with the arrow that reaches it when it is not the first.
    fn render(&self, first: bool) -> String {
        let mark = if first {
            ""
        } else if self.reached == Reached::Msys {
            " <-msys- "
        } else {
            " <- "
        };
        format!("{mark}{} {} ({})", shown(&self.image), self.pid, start_phrase(self.start))
    }
}

/// The shell running a script or a command that a gate's ancestor walk ended at, its parent gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Orphan {
    /// The shell's executable name, as the process table gives it.
    pub image: String,
    /// The shell's pid.
    pub pid: u32,
    /// The pid of the parent it records, which is gone.
    pub parent_pid: u32,
    /// Every process the walk passed, this gate first and the orphan last.
    pub chain: Vec<Step>,
}

/// How many processes of a chain the chain line names at most.
const NAMED: usize = 32;
/// How many processes of each end a chain longer than [`NAMED`] names.
const NAMED_END: usize = 16;

impl Orphan {
    /// The line a gate refused under this orphan says.
    pub(crate) fn line(&self) -> String {
        let Orphan { image, pid, parent_pid, .. } = self;
        format!(
            "gate: refused: the script that started this gate lost its caller ({image} {pid}, whose parent {parent_pid} is gone); \
             the gates it starts are refused, and its tree may hold whoever reads this line"
        )
    }

    /// The line naming every process of the walk, from this gate up to the gone parent of the orphan: all of them up
    /// to [`NAMED`], the first and last [`NAMED_END`] when there are more, each image escaped.
    pub(crate) fn chain_line(&self) -> String {
        let steps = self.chain_pieces();
        format!("gate: refused: the chain, from this gate up: {steps}")
    }

    /// The processes of the chain rendered as the chain line names them, with the gone parent last.
    fn chain_pieces(&self) -> String {
        let mut pieces = Vec::new();
        if self.chain.len() <= NAMED {
            for (index, step) in self.chain.iter().enumerate() {
                pieces.push(step.render(index == 0));
            }
        } else {
            for (index, step) in self.chain[..NAMED_END].iter().enumerate() {
                pieces.push(step.render(index == 0));
            }
            pieces.push(format!(" <- ... {} more ...", self.chain.len() - NAMED));
            for step in &self.chain[self.chain.len() - NAMED_END..] {
                pieces.push(step.render(false));
            }
        }
        pieces.push(format!(" <- {} (gone)", self.parent_pid));
        pieces.concat()
    }
}

/// How a process's start is said: its UTC moment to the millisecond, or that the start was not read.
fn start_phrase(start: Option<Timestamp>) -> String {
    match start {
        Some(time) => format!("started {}", utc_milliseconds(time)),
        None => "start unknown".to_owned(),
    }
}

/// `time` in UTC to the millisecond: `2026-12-23T07:46:32.735Z`.
fn utc_milliseconds(time: Timestamp) -> String {
    jiff::fmt::strtime::format("%Y-%m-%dT%H:%M:%S.%3fZ", time).unwrap_or_else(|_| time.to_string())
}

/// The most live MSYS parents a walk steps to; one that would take more refuses nothing.
const MSYS_STEPS: usize = 16;

/// The orphaned script this process was started under, read from the machine's process table and the MSYS runtime's
/// records: `None` when the walk ends anywhere else, or when the snapshot, this process's place in it, an MSYS record
/// or the orphan's command line cannot be read. An elevated gate is not judged, since an agent's killed sequence never
/// runs elevated and `sudo`'s elevated side exits once it has started its command.
pub(crate) fn orphaned_caller() -> Option<Orphan> {
    orphan_unless_elevated(gate_win32::token_facts().map(|facts| facts.elevated), || {
        let processes = Win32ProcessTable.try_snapshot_without_command_lines().ok()?;
        orphan_of(
            processes,
            std::process::id(),
            |process| {
                let line = command_line_of(process.pid)?;
                Some(gate_state::split_words(&line).into_iter().skip(1).collect())
            },
            gate_win32::msys_parent,
        )
    })
}

/// What `walk` finds, unless `elevated`, this process's own token's elevation as it reads it, says the gate runs
/// elevated: an elevated gate walks nothing, and one whose elevation cannot be read is judged as an unelevated one is.
fn orphan_unless_elevated(elevated: io::Result<bool>, walk: impl FnOnce() -> Option<Orphan>) -> Option<Orphan> {
    if elevated.is_ok_and(|is_elevated| is_elevated) {
        return None;
    }
    walk()
}

/// The orphan `own`'s ancestor walk over `processes` ends at: the last process of [`ProcessTree::ancestors`], when its
/// parent is missing from the snapshot or started after it, and it is a shell that `arguments` (its words after the
/// program, `None` when they cannot be read) show running a script or a command. `arguments` is called only for a
/// process whose image is a listed shell.
///
/// The walk ends at the first live gate among the ancestors, refusing nothing: a gate under a live gate was started by
/// that gate's command, and that gate judged its own caller when it started. A gate whose nesting markers were taken
/// from it (a test suite's case under a gated suite run) counts as un-nested and walks, so without this stop it would
/// climb past the live gate above it to whatever orphaned script runs the whole sequence.
///
/// A last process whose parent is gone is first asked of `msys`, the MSYS runtime's record of its parent by Windows
/// pid: a live MSYS parent in the snapshot, started no later than it, continues the walk from that parent (at most
/// [`MSYS_STEPS`] times, past which nothing is refused), as Git Bash's fork stub leaves every script's bash with a gone
/// Windows parent; a record that cannot be read refuses nothing; no record, a parent from outside MSYS, or a gone MSYS
/// parent judge the process as above. `msys` is called only for a process whose parent is gone.
pub(crate) fn orphan_of(
    processes: Vec<ProcessInfo>,
    own: u32,
    arguments: impl FnOnce(&ProcessInfo) -> Option<Vec<String>>,
    msys: impl Fn(u32) -> MsysParent,
) -> Option<Orphan> {
    let tree = ProcessTree::new(processes);
    let mut chain = Vec::new();
    let mut last = climb(&tree, own, &mut chain, Reached::Own)?;
    let mut steps = 0;
    while parent_gone(&tree, last) {
        let parent = match msys(last.pid) {
            MsysParent::NotMsys | MsysParent::FromWindows | MsysParent::Gone => None,
            MsysParent::Unreadable => return None,
            MsysParent::Alive(windows_pid) => tree.get(windows_pid).filter(|parent| !started_after(parent.created, last.created)),
        };
        let Some(parent) = parent else {
            return judged(last, arguments, chain);
        };
        if steps == MSYS_STEPS {
            return None;
        }
        steps += 1;
        last = climb(&tree, parent.pid, &mut chain, Reached::Msys)?;
    }
    None
}

/// The last of `from`'s ancestors in `tree` ([`ProcessTree::ancestors`]), or `from` itself when it has none: `None` at
/// the first live gate among them, which judged its own caller when it started, or when `from` is missing from `tree`.
/// Each process passed is pushed to `chain`, `from` reached as `reached` says and each ancestor as its parent's.
fn climb<'t>(tree: &'t ProcessTree, from: u32, chain: &mut Vec<Step>, reached: Reached) -> Option<&'t ProcessInfo> {
    let mut last = tree.get(from)?;
    chain.push(Step::of(last, reached));
    for ancestor in tree.ancestors(from) {
        if crate::escaped::is_gate(&ancestor.name) {
            return None;
        }
        last = ancestor;
        chain.push(Step::of(last, Reached::Parent));
    }
    Some(last)
}

/// Whether `process`'s parent is missing from `tree` or started after it.
fn parent_gone(tree: &ProcessTree, process: &ProcessInfo) -> bool {
    tree.get(process.parent_pid)
        .is_none_or(|parent| started_after(parent.created, process.created))
}

/// The orphan `last`, whose parent is gone, is: `None` unless it is a shell that `arguments` show running a script or a
/// command. The orphan carries the `chain` the walk gathered.
fn judged(last: &ProcessInfo, arguments: impl FnOnce(&ProcessInfo) -> Option<Vec<String>>, chain: Vec<Step>) -> Option<Orphan> {
    let shell = Shell::of(&last.name)?;
    let words = arguments(last)?;
    shell.runs_a_script(&words).then(|| Orphan {
        image: last.name.clone(),
        pid: last.pid,
        parent_pid: last.parent_pid,
        chain,
    })
}

/// Whether both start times are known and the parent's is later: a parent that started after its child took the pid
/// of the child's real parent, which is gone.
fn started_after(parent: Option<Timestamp>, child: Option<Timestamp>) -> bool {
    match (parent, child) {
        (Some(parent), Some(child)) => parent > child,
        (None, _) | (_, None) => false,
    }
}

/// A shell whose arguments say whether it runs a script or a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shell {
    /// `bash.exe`, `sh.exe`, `zsh.exe` or `dash.exe`.
    Posix,
    /// `pwsh.exe` or `powershell.exe`.
    Pwsh,
    /// `cmd.exe`.
    Cmd,
}

/// The PowerShell switches that run a script or a command, matched in any case.
const POWERSHELL_RUNS: [&str; 7] = ["-File", "-f", "-Command", "-c", "-EncodedCommand", "-e", "-ec"];
/// The PowerShell switches that keep the session open after its script or command, so it is interactive whatever else
/// it carries, matched in any case.
const POWERSHELL_STAYS: [&str; 2] = ["-NoExit", "-noe"];

impl Shell {
    /// The shell an executable name is, in any case, or `None` for any other program.
    fn of(image: &str) -> Option<Shell> {
        let image = image.to_ascii_lowercase();
        match image.as_str() {
            "bash.exe" | "sh.exe" | "zsh.exe" | "dash.exe" => Some(Shell::Posix),
            "pwsh.exe" | "powershell.exe" => Some(Shell::Pwsh),
            "cmd.exe" => Some(Shell::Cmd),
            _ => None,
        }
    }

    /// Whether the shell's `words`, after its program, run a script or a command rather than an interactive session.
    fn runs_a_script(self, words: &[String]) -> bool {
        match self {
            Shell::Posix => words.iter().any(|word| word == "-c" || !word.starts_with('-')),
            Shell::Pwsh
                if words
                    .iter()
                    .any(|word| POWERSHELL_STAYS.iter().any(|switch| word.eq_ignore_ascii_case(switch))) =>
            {
                false
            }
            Shell::Pwsh => {
                words
                    .iter()
                    .any(|word| POWERSHELL_RUNS.iter().any(|switch| word.eq_ignore_ascii_case(switch)))
                    || words.first().is_some_and(|word| !word.starts_with('-'))
            }
            Shell::Cmd => words
                .iter()
                .any(|word| word.eq_ignore_ascii_case("/c") || word.eq_ignore_ascii_case("/r")),
        }
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test timestamp that does not parse must fail loudly")]
mod tests {
    use std::io;

    use gate_win32::MsysParent;
    use jiff::Timestamp;
    use proc_table::ProcessInfo;

    use super::{Orphan, Reached, Step, orphan_of, orphan_unless_elevated};

    /// The gate's pid in every chain.
    const GATE: u32 = 100;
    /// The launcher's pid between the gate and the shell.
    const LAUNCHER: u32 = 90;
    /// The shell's pid.
    const SHELL: u32 = 80;
    /// The pid of the shell's parent, which most chains leave out of the table.
    const CALLER: u32 = 70;

    fn ts(text: &str) -> Timestamp {
        text.parse().expect("a test timestamp parses")
    }

    fn process(pid: u32, parent_pid: u32, name: &str, created: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            parent_pid,
            name: name.to_owned(),
            command_line: None,
            created: Some(ts(created)),
        }
    }

    /// The gate under a launcher pwsh under `shell`, whose parent `CALLER` is not in the table.
    fn chain(shell: &str) -> Vec<ProcessInfo> {
        vec![
            process(SHELL, CALLER, shell, "2026-10-01T10:00:00Z"),
            process(LAUNCHER, SHELL, "pwsh.exe", "2026-10-01T10:00:01Z"),
            process(GATE, LAUNCHER, "gate.exe", "2026-10-01T10:00:02Z"),
        ]
    }

    /// A step of an expected chain: the process `image` with pid `pid`, started at `created` when given, reached as
    /// `reached` says.
    fn step(image: &str, pid: u32, created: Option<&str>, reached: Reached) -> Step {
        Step {
            image: image.to_owned(),
            pid,
            start: created.map(ts),
            reached,
        }
    }

    /// The chain a walk from a [`chain`] gate gathers, the gate first and `shell` last.
    fn gate_to_shell(shell: &str) -> Vec<Step> {
        vec![
            step("gate.exe", GATE, Some("2026-10-01T10:00:02Z"), Reached::Own),
            step("pwsh.exe", LAUNCHER, Some("2026-10-01T10:00:01Z"), Reached::Parent),
            step(shell, SHELL, Some("2026-10-01T10:00:00Z"), Reached::Parent),
        ]
    }

    /// The words an argument reader that could read the command line gives.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the type an argument reader returns, so a closure can return it as it is"
    )]
    fn words(text: &[&str]) -> Option<Vec<String>> {
        Some(text.iter().map(|word| (*word).to_owned()).collect())
    }

    /// What `orphan_of` finds when the MSYS runtime has no record of a process whose parent is gone, asserted to be
    /// what it finds when the record says that process was started from outside MSYS.
    fn walk(processes: Vec<ProcessInfo>, own: u32, mut arguments: impl FnMut(&ProcessInfo) -> Option<Vec<String>>) -> Option<Orphan> {
        let not_msys = orphan_of(processes.clone(), own, &mut arguments, |_| MsysParent::NotMsys);
        let from_windows = orphan_of(processes, own, &mut arguments, |_| MsysParent::FromWindows);
        assert_eq!(
            not_msys, from_windows,
            "a process started from outside MSYS is judged as one MSYS has no record of"
        );
        not_msys
    }

    /// The pid of the script bash's MSYS parent, the outer bash, in the MSYS chains.
    const OUTER: u32 = 60;
    /// The pid of the outer bash's own parent.
    const TOP: u32 = 50;

    /// A [`chain`] whose `bash.exe` shell has the MSYS parent `OUTER`, a bash started at `outer_created` whose Windows
    /// parent is `TOP`, a `top` started before both, whose own parent is not in the table.
    fn msys_chain(outer_created: &str, top: &str) -> Vec<ProcessInfo> {
        let mut processes = chain("bash.exe");
        processes.push(process(OUTER, TOP, "bash.exe", outer_created));
        processes.push(process(TOP, 1, top, "2026-10-01T08:00:00Z"));
        processes
    }

    /// An MSYS reader that gives `parent` for the pid `child` and no record for any other.
    fn msys_of(child: u32, parent: MsysParent) -> impl Fn(u32) -> MsysParent {
        move |pid| if pid == child { parent } else { MsysParent::NotMsys }
    }

    #[test]
    fn a_live_msys_parent_continues_the_walk() {
        assert_eq!(
            orphan_of(
                msys_chain("2026-10-01T09:00:00Z", "claude.exe"),
                GATE,
                |_| words(&["ci.sh"]),
                msys_of(SHELL, MsysParent::Alive(OUTER))
            ),
            None,
            "a script whose outer shell and its parent live has its caller"
        );
    }

    #[test]
    fn a_live_msys_parent_started_after_the_child_counts_as_gone() {
        assert_eq!(
            orphan_of(
                msys_chain("2026-10-01T11:00:00Z", "claude.exe"),
                GATE,
                |_| words(&["ci.sh"]),
                msys_of(SHELL, MsysParent::Alive(OUTER))
            ),
            orphan("bash.exe")
        );
        assert_eq!(
            orphan_of(chain("bash.exe"), GATE, |_| words(&["ci.sh"]), msys_of(SHELL, MsysParent::Alive(OUTER))),
            orphan("bash.exe"),
            "a live MSYS parent missing from the snapshot counts as gone"
        );
    }

    #[test]
    fn a_gone_msys_parent_judges_the_shell() {
        let msys = || msys_of(SHELL, MsysParent::Gone);
        assert_eq!(orphan_of(chain("bash.exe"), GATE, |_| words(&["step.sh"]), msys()), orphan("bash.exe"));
        assert_eq!(orphan_of(chain("bash.exe"), GATE, |_| words(&["--login", "-i"]), msys()), None);
    }

    #[test]
    fn an_unreadable_msys_record_is_not_an_orphan() {
        assert_eq!(
            orphan_of(chain("bash.exe"), GATE, |_| words(&["step.sh"]), msys_of(SHELL, MsysParent::Unreadable)),
            None
        );
    }

    #[test]
    fn a_chain_of_live_msys_parents_is_followed() {
        // The outer bash's own Windows parent, `TOP`, is gone too, and its MSYS parent is a third bash that lost its
        // caller: the orphan found is that third bash.
        let mut processes = chain("bash.exe");
        processes.push(process(OUTER, TOP, "bash.exe", "2026-10-01T09:00:00Z"));
        processes.push(process(40, 30, "bash.exe", "2026-10-01T08:00:00Z"));
        let msys = |pid| match pid {
            SHELL => MsysParent::Alive(OUTER),
            OUTER => MsysParent::Alive(40),
            40 => MsysParent::Gone,
            _ => MsysParent::NotMsys,
        };
        let mut chain = gate_to_shell("bash.exe");
        chain.extend([
            step("bash.exe", OUTER, Some("2026-10-01T09:00:00Z"), Reached::Msys),
            step("bash.exe", 40, Some("2026-10-01T08:00:00Z"), Reached::Msys),
        ]);
        assert_eq!(
            orphan_of(processes, GATE, |_| words(&["ci.sh"]), msys),
            Some(Orphan {
                image: "bash.exe".to_owned(),
                pid: 40,
                parent_pid: 30,
                chain,
            })
        );
    }

    /// A [`chain`] whose shell steps to `steps` live MSYS parents, each a bash with a gone Windows parent started before
    /// the one before it, the last of which lost its caller, with the reader that says so.
    fn msys_steps(steps: u32) -> (Vec<ProcessInfo>, impl Fn(u32) -> MsysParent) {
        let mut processes = chain("bash.exe");
        for step in 1..=steps {
            processes.push(process(
                200 + step,
                1000 + step,
                "bash.exe",
                &format!("2026-10-01T09:{:02}:00Z", 59 - step),
            ));
        }
        let pid_of = |step: u32| if step == 0 { SHELL } else { 200 + step };
        let msys = move |pid: u32| {
            (0..steps)
                .find(|step| pid_of(*step) == pid)
                .map_or(MsysParent::Gone, |step| MsysParent::Alive(pid_of(step + 1)))
        };
        (processes, msys)
    }

    /// The chain a walk over [`msys_steps`] `steps` gathers, the gate first.
    fn msys_steps_chain(steps: u32) -> Vec<Step> {
        let mut chain = gate_to_shell("bash.exe");
        for step_number in 1..=steps {
            let created = format!("2026-10-01T09:{:02}:00Z", 59 - step_number);
            chain.push(step("bash.exe", 200 + step_number, Some(created.as_str()), Reached::Msys));
        }
        chain
    }

    #[test]
    fn more_than_sixteen_live_msys_parents_refuse_nothing() {
        let (processes, msys) = msys_steps(16);
        assert_eq!(
            orphan_of(processes, GATE, |_| words(&["ci.sh"]), msys),
            Some(Orphan {
                image: "bash.exe".to_owned(),
                pid: 216,
                parent_pid: 1016,
                chain: msys_steps_chain(16),
            }),
            "sixteen steps are followed"
        );
        let (processes, msys) = msys_steps(17);
        assert_eq!(orphan_of(processes, GATE, |_| words(&["ci.sh"]), msys), None);
    }

    /// The orphan `orphan_of` finds at `shell` in a [`chain`].
    #[expect(clippy::unnecessary_wraps, reason = "the type `orphan_of` returns, so an assertion compares it as it is")]
    fn orphan(shell: &str) -> Option<Orphan> {
        Some(Orphan {
            image: shell.to_owned(),
            pid: SHELL,
            parent_pid: CALLER,
            chain: gate_to_shell(shell),
        })
    }

    #[test]
    fn a_bash_script_whose_parent_is_gone_is_an_orphan() {
        assert_eq!(walk(chain("bash.exe"), GATE, |_| words(&["ci-routed.sh"])), orphan("bash.exe"));
        assert_eq!(walk(chain("bash.exe"), GATE, |_| words(&["-c", "./ci.sh"])), orphan("bash.exe"));
        assert_eq!(walk(chain("SH.EXE"), GATE, |_| words(&["--norc", "x.sh"])), orphan("SH.EXE"));
    }

    #[test]
    fn a_pwsh_file_whose_parent_is_gone_is_an_orphan() {
        assert_eq!(
            walk(chain("pwsh.exe"), GATE, |_| words(&["-NoProfile", "-file", "tools/test-all.ps1"])),
            orphan("pwsh.exe")
        );
        assert_eq!(walk(chain("powershell.exe"), GATE, |_| words(&["script.ps1"])), orphan("powershell.exe"));
        assert_eq!(
            walk(chain("pwsh.exe"), GATE, |_| words(&["-NoLogo", "-EC", "ZQBjAGgAbwA="])),
            orphan("pwsh.exe")
        );
    }

    #[test]
    fn a_cmd_c_whose_parent_is_gone_is_an_orphan() {
        let found = walk(chain("cmd.exe"), GATE, |_| words(&["/c", r"X:\case\step.cmd"]));
        assert_eq!(found, orphan("cmd.exe"));
        assert_eq!(
            found.map(|orphan| orphan.line()).as_deref(),
            Some(
                "gate: refused: the script that started this gate lost its caller (cmd.exe 80, whose parent 70 is gone); \
                 the gates it starts are refused, and its tree may hold whoever reads this line"
            )
        );
        assert_eq!(walk(chain("Cmd.exe"), GATE, |_| words(&["/D", "/R", "x.cmd"])), orphan("Cmd.exe"));
    }

    #[test]
    fn an_interactive_shell_whose_parent_is_gone_is_not() {
        assert_eq!(walk(chain("cmd.exe"), GATE, |_| words(&[])), None);
        assert_eq!(walk(chain("pwsh.exe"), GATE, |_| words(&["-NoLogo"])), None);
        assert_eq!(walk(chain("bash.exe"), GATE, |_| words(&["--login", "-i"])), None);
    }

    #[test]
    fn a_chain_that_ends_at_a_non_shell_is_not() {
        let mut asked = false;
        let found = walk(chain("explorer.exe"), GATE, |_| {
            asked = true;
            words(&["/c", "x"])
        });
        assert_eq!(found, None);
        assert!(!asked, "the command line of a process that is no listed shell is never read");
    }

    #[test]
    fn a_parent_started_after_its_child_counts_as_gone() {
        let mut processes = chain("bash.exe");
        processes.push(process(CALLER, 1, "claude.exe", "2026-10-01T11:00:00Z"));
        assert_eq!(walk(processes, GATE, |_| words(&["ci.sh"])), orphan("bash.exe"));

        let mut alive = chain("bash.exe");
        alive.push(process(CALLER, 1, "claude.exe", "2026-10-01T09:00:00Z"));
        assert_eq!(
            walk(alive, GATE, |_| words(&["ci.sh"])),
            None,
            "a shell whose parent started before it still has its caller"
        );
    }

    #[test]
    fn a_pwsh_noexit_command_is_interactive() {
        assert_eq!(
            walk(chain("pwsh.exe"), GATE, |_| words(&["-NoExit", "-Command", r"Set-Location X:\dev"])),
            None
        );
        assert_eq!(walk(chain("powershell.exe"), GATE, |_| words(&["-noe", "-c", "x"])), None);
        assert_eq!(walk(chain("pwsh.exe"), GATE, |_| words(&["-File", "x.ps1", "-NOEXIT"])), None);
        assert_eq!(walk(chain("pwsh.exe"), GATE, |_| words(&["script.ps1", "-NoE"])), None);
    }

    #[test]
    fn a_parent_whose_start_time_is_unknown_is_not_gone() {
        // The shell's parent is present with no start time, so the walk goes past the shell to that parent, itself a
        // script whose own parent is missing: the orphan found is the parent, never the shell.
        let mut processes = chain("bash.exe");
        processes.push(ProcessInfo {
            created: None,
            ..process(CALLER, 1, "bash.exe", "2026-10-01T11:00:00Z")
        });
        let mut chain = gate_to_shell("bash.exe");
        chain.push(step("bash.exe", CALLER, None, Reached::Parent));
        assert_eq!(
            walk(processes, GATE, |_| words(&["ci.sh"])),
            Some(Orphan {
                image: "bash.exe".to_owned(),
                pid: CALLER,
                parent_pid: 1,
                chain,
            })
        );
    }

    #[test]
    fn an_unreadable_command_line_is_not_an_orphan() {
        assert_eq!(walk(chain("bash.exe"), GATE, |_| None), None);
        assert_eq!(
            walk(chain("cmd.exe"), 4242, |_| words(&["/c", "x"])),
            None,
            "a gate missing from its own snapshot"
        );
    }

    /// The pid of a live gate between this gate and an orphaned launcher.
    const OUTER_GATE: u32 = 85;
    /// The pid of the test runner between the outer gate and this gate.
    const SUITE: u32 = 95;

    #[test]
    fn a_live_gate_between_this_gate_and_an_orphaned_launcher_ends_the_walk() {
        let processes = vec![
            process(SHELL, CALLER, "pwsh.exe", "2026-10-01T10:00:00Z"),
            process(OUTER_GATE, SHELL, "gate.exe", "2026-10-01T10:00:01Z"),
            process(SUITE, OUTER_GATE, "suite-6e3e901d1b5f439a.exe", "2026-10-01T10:00:01Z"),
            process(GATE, SUITE, "gate.exe", "2026-10-01T10:00:02Z"),
        ];
        assert_eq!(
            walk(processes, GATE, |_| words(&["-NoProfile", "-File", "tools/gate.ps1"])),
            None,
            "a live gate above this one ends the walk"
        );
    }

    #[test]
    fn a_gate_that_took_the_pid_of_a_gone_parent_does_not_end_the_walk() {
        // The script's real parent is gone and a gate started after the script took its pid: that gate is no ancestor,
        // so the walk ends at the script and refuses.
        let processes = vec![
            process(SHELL, OUTER_GATE, "pwsh.exe", "2026-10-01T10:00:00Z"),
            process(OUTER_GATE, 1, "gate.exe", "2026-10-01T11:00:00Z"),
            process(LAUNCHER, SHELL, "pwsh.exe", "2026-10-01T10:00:01Z"),
            process(GATE, LAUNCHER, "gate.exe", "2026-10-01T10:00:02Z"),
        ];
        assert_eq!(
            walk(processes, GATE, |_| words(&["-NoProfile", "-File", "tools/test-all.ps1"])),
            Some(Orphan {
                image: "pwsh.exe".to_owned(),
                pid: SHELL,
                parent_pid: OUTER_GATE,
                chain: gate_to_shell("pwsh.exe"),
            })
        );
    }

    #[test]
    fn a_live_gate_above_a_live_msys_parent_ends_the_walk() {
        // The script bash's MSYS parent `OUTER` lives under a live gate, itself under a pwsh script whose caller is
        // gone: the walk from `OUTER` ends at that gate.
        let mut processes = chain("bash.exe");
        processes.push(process(OUTER, OUTER_GATE, "bash.exe", "2026-10-01T09:00:00Z"));
        processes.push(process(OUTER_GATE, TOP, "gate.exe", "2026-10-01T08:30:00Z"));
        processes.push(process(TOP, 40, "pwsh.exe", "2026-10-01T08:00:00Z"));
        assert_eq!(
            orphan_of(
                processes,
                GATE,
                |_| words(&["-NoProfile", "-File", "tools/gate.ps1"]),
                msys_of(SHELL, MsysParent::Alive(OUTER))
            ),
            None,
            "a live gate above the MSYS parent ends the walk"
        );
    }

    /// The orphan an unelevated gate's walk finds, its shell and pids unlike any in a [`chain`].
    fn found_orphan() -> Orphan {
        Orphan {
            image: "pwsh.exe".into(),
            pid: 2,
            parent_pid: 1,
            chain: Vec::new(),
        }
    }

    #[expect(clippy::panic, reason = "a gate that walks despite its elevation fails the case")]
    #[test]
    fn an_elevated_gate_is_never_refused() {
        assert_eq!(orphan_unless_elevated(Ok(true), || panic!("an elevated gate walks nothing")), None);
    }

    #[test]
    fn an_unelevated_gate_is_judged_by_its_walk() {
        assert_eq!(orphan_unless_elevated(Ok(false), || Some(found_orphan())), Some(found_orphan()));
    }

    #[test]
    fn a_gate_whose_token_cannot_be_read_is_judged_by_its_walk() {
        assert_eq!(
            orphan_unless_elevated(Err(io::Error::other("no token")), || Some(found_orphan())),
            Some(found_orphan())
        );
    }

    /// A chain of `len` processes from the gate up to a `bash.exe` shell whose parent 1 is gone: pid `GATE` and up,
    /// each started a minute before the one below it.
    fn long_chain(len: usize) -> Vec<ProcessInfo> {
        (0..len)
            .map(|at| {
                let pid = GATE + u32::try_from(at).expect("a test chain's offset fits in a pid");
                let parent = if at + 1 == len { 1 } else { pid + 1 };
                let image = if at == 0 {
                    "gate.exe"
                } else if at + 1 == len {
                    "bash.exe"
                } else {
                    "launcher.exe"
                };
                let created = format!("2026-10-01T09:{:02}:00Z", len - 1 - at);
                process(pid, parent, image, &created)
            })
            .collect()
    }

    #[test]
    fn the_chain_names_every_process_from_the_gate_to_the_gone_parent() {
        let found = walk(chain("bash.exe"), GATE, |_| words(&["ci.sh"])).expect("the walk refuses");
        assert_eq!(
            found.chain_line(),
            "gate: refused: the chain, from this gate up: gate.exe 100 (started 2026-10-01T10:00:02.000Z) <- \
             pwsh.exe 90 (started 2026-10-01T10:00:01.000Z) <- bash.exe 80 (started 2026-10-01T10:00:00.000Z) <- 70 (gone)"
        );
    }

    #[test]
    fn a_step_through_an_msys_parent_is_marked() {
        let found = orphan_of(
            msys_chain("2026-10-01T09:00:00Z", "bash.exe"),
            GATE,
            |_| words(&["ci.sh"]),
            msys_of(SHELL, MsysParent::Alive(OUTER)),
        )
        .expect("the walk refuses at the top bash");
        assert_eq!(
            found.chain_line(),
            "gate: refused: the chain, from this gate up: gate.exe 100 (started 2026-10-01T10:00:02.000Z) <- \
             pwsh.exe 90 (started 2026-10-01T10:00:01.000Z) <- bash.exe 80 (started 2026-10-01T10:00:00.000Z) <-msys- \
             bash.exe 60 (started 2026-10-01T09:00:00.000Z) <- bash.exe 50 (started 2026-10-01T08:00:00.000Z) <- 1 (gone)"
        );
    }

    #[test]
    fn a_process_whose_start_is_unknown_says_so() {
        let mut processes = chain("bash.exe");
        processes.push(ProcessInfo {
            created: None,
            ..process(CALLER, 1, "bash.exe", "2026-10-01T11:00:00Z")
        });
        let found = walk(processes, GATE, |_| words(&["ci.sh"])).expect("the walk refuses at the parent");
        assert_eq!(
            found.chain_line(),
            "gate: refused: the chain, from this gate up: gate.exe 100 (started 2026-10-01T10:00:02.000Z) <- \
             pwsh.exe 90 (started 2026-10-01T10:00:01.000Z) <- bash.exe 80 (started 2026-10-01T10:00:00.000Z) <- \
             bash.exe 70 (start unknown) <- 1 (gone)"
        );
    }

    #[test]
    fn a_chain_longer_than_thirty_two_names_its_ends_and_counts_the_rest() {
        let whole = walk(long_chain(32), GATE, |_| words(&["ci.sh"])).expect("thirty-two refuse").chain_line();
        assert_eq!(whole.matches(" (started ").count(), 32, "exactly thirty-two are named whole: {whole}");
        assert!(!whole.contains("more"), "nothing is left out: {whole}");
        for pid in GATE..GATE + 32 {
            assert!(whole.contains(&format!(" {pid} (started ")), "pid {pid} is named: {whole}");
        }
        let cut = walk(long_chain(33), GATE, |_| words(&["ci.sh"]))
            .expect("thirty-three refuse")
            .chain_line();
        assert_eq!(cut.matches(" (started ").count(), 32, "thirty-two of thirty-three are named: {cut}");
        assert!(cut.contains(" <- ... 1 more ... <- "), "the middle one is counted: {cut}");
        for pid in (GATE..GATE + 16).chain(GATE + 17..GATE + 33) {
            assert!(cut.contains(&format!(" {pid} (started ")), "pid {pid} is named: {cut}");
        }
        assert!(!cut.contains(&format!(" {} (started ", GATE + 16)), "the middle one is not named: {cut}");
        let rest = walk(long_chain(40), GATE, |_| words(&["ci.sh"])).expect("forty refuse").chain_line();
        assert_eq!(rest.matches(" (started ").count(), 32, "the ends of forty are named: {rest}");
        assert!(rest.contains(" <- ... 8 more ... <- "), "the eight between are counted: {rest}");
        for pid in (GATE..GATE + 16).chain(GATE + 24..GATE + 40) {
            assert!(rest.contains(&format!(" {pid} (started ")), "pid {pid} is named: {rest}");
        }
        for pid in GATE + 16..GATE + 24 {
            assert!(!rest.contains(&format!(" {pid} (started ")), "pid {pid} is counted, not named: {rest}");
        }
    }

    #[test]
    fn an_image_with_a_control_character_is_escaped_in_the_chain() {
        let mut processes = chain("cmd.exe");
        processes[1].name = "pwsh\u{202e}exe.\n".to_owned();
        let found = walk(processes, GATE, |_| words(&["/c", "x"])).expect("the walk refuses");
        let line = found.chain_line();
        assert!(
            line.contains(r"pwsh\u{202e}exe.\n 90 (started 2026-10-01T10:00:01.000Z)"),
            "the launcher's image is escaped: {line}"
        );
    }
}
