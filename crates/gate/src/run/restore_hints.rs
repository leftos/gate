//! What follows a routed run: the restore here, the gitignored hint and the stale lines.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gate_wire::CEILING_FILE_VARIABLE;

use gate_inputs::glob::names_tmp;
use gate_router::{
    CARRIED_INPUT, DEFAULT_OUTPUTS, Declared, RemoteRun, builds_in_place, dotnet_builds, escaped, is_godot_build, named_tree_paths, work_folder_key,
};
use gate_win32::{Interrupt, Launch};

use crate::console::Console;
use crate::environment::SLOT_HELD_VARIABLE;
use crate::godot_built_here;
use crate::no_build;
use crate::outputs::glob::Globs;
use crate::outputs::{stale, walk::walk_outputs};
use crate::remote::{RemoteOutcome, git};
use crate::restore::{self, NotRestoring, RestorePlan};
use crate::route;

use super::no_build_record::{HereWords, brought_everything_back};
use super::program::{Adjusted, NotRun, Plan, Where, exit_status};
use super::remote_call::Hold;
use super::{Ended, RoutedBuild, Run, Said, say};

impl Run<'_> {
    /// Ends a run that has let its slots and its work folder's key go: after a routed dotnet build that passed and
    /// brought everything back ([`restore_candidate`]), runs a `dotnet restore` here of the target the command names
    /// when that target has no `obj\project.assets.json` on this PC ([`restore_due`]), so a later `--no-build`
    /// run here keeps its word; then says the verdict's closing lines it held ([`Run::verdict`]), which stay the run's
    /// last. The restore runs as a run here of its words would, in the command's working folder with its environment,
    /// on no slot, bounded by [`Run::restore_limit`], its output in a side file beside the log ([`restore::side_log`]),
    /// and says how it went ([`restore::said`]). The status `ended` holds was fixed before, the console interrupt read
    /// for it among the rest ([`Run::remote_ended`]): however the restore goes, a Ctrl+C during it included, the run's
    /// status and verdict are the routed command's. A run that did not pass restores nothing and says nothing of it, and
    /// so does a passing run that is no restore candidate, a publish or a build that moves its output among them; one
    /// that cannot restore its target here says why ([`Run::restore_here`]).
    fn restore_and_close(&mut self, ended: &Ended, console: &mut Console) {
        let candidate = self.restore_after.take();
        let hint = self.hint_after.take();
        let mut closing = std::mem::take(&mut self.closing);
        if let Some(build) = candidate.filter(|_| ended.status == 0) {
            self.restore_here(&build, console);
        }
        // A failed routed run's hints come before its verdict line, as a passed run's stale lines come before its passed
        // line; a run whose verdict held no line says none, and a Ctrl+C pressed since the run ended starts no git call.
        let interrupted = self.host.interrupt.is_some_and(Interrupt::is_raised);
        if let Some(check) = hint.filter(|_| !closing.is_empty() && !interrupted) {
            let hints = ignored_hint_lines(&check, console);
            closing.splice(0..0, hints.into_iter().map(Said::Err));
        }
        say(closing, console);
    }

    /// Ends a run that went through as `ended`, with the words `here` a run here ran: lets its `hold` go, restores here
    /// when a routed build needs it and says the verdict's closing lines ([`Run::restore_and_close`]), marks the
    /// Godot projects a passing run here built ([`Run::mark_godot_builds`]), updates the
    /// worktree's nothing-back record after a passing run here ([`Run::settle_nothing_back`]) and rebuilds the duration
    /// history; the gate's exit status.
    pub(super) fn ended_through(&mut self, hold: Hold, ended: &Ended, here: Option<HereWords>, console: &mut Console) -> u32 {
        self.release(hold, Some(ended), console);
        self.restore_and_close(ended, console);
        if ended.status == 0
            && let Some(mut here) = here
        {
            self.mark_godot_builds(&mut here, console);
            self.settle_nothing_back(here, console);
        }
        self.rebuild_durations(console);
        exit_status(ended.status)
    }

    /// Marks the Godot projects whose Debug build the passing run here of `here`'s words made, whoever holds the work
    /// folder, so a later play of one does not go to a builder's older copy ([`godot_built_here::mark`]). `here`'s
    /// worktree is looked up when it has none and kept in it. A mark that cannot be written is said.
    fn mark_godot_builds(&self, here: &mut HereWords, console: &mut Console) {
        if !godot_built_here::may_build_debug(&here.words) {
            return;
        }
        if here.worktree.is_none() {
            here.worktree = if is_godot_build(&here.words) {
                self.worktree(true, console)
            } else {
                // The built-here record's update looks a dotnet build's worktree up again, and says why it cannot be found.
                no_build::worktree(git::limit(&self.request.test_seams)).ok().flatten()
            };
        }
        let Some(worktree) = &here.worktree else {
            return;
        };
        let projects = godot_built_here::debug_built(&here.words, &worktree.root, &worktree.prefix);
        if let Err(line) = godot_built_here::mark(&self.root.root, &self.root.path, &work_folder_key(&worktree.root), &projects) {
            console.err(&line);
        }
    }

    /// The restore here of `build` ([`Run::restore_and_close`]), when its target needs one ([`restore_due`]), which says
    /// nothing otherwise. A target that needs one but may not be restored here ([`RestorePlan::may_restore_here`]), a
    /// Ctrl+C already pressed, or under [`restore::RESTORE_LEAST_LEFT`] of the routed command's ceiling left, in that
    /// order, skips it with a line saying why ([`restore::not_restoring`]).
    fn restore_here(&self, build: &RoutedBuild, console: &mut Console) {
        let Some(plan) = restore_due(build, console) else {
            return;
        };
        let limit = if !plan.may_restore_here() {
            Err(NotRestoring::NotProjectOrSolution)
        } else if self.host.interrupt.is_some_and(Interrupt::is_raised) {
            Err(NotRestoring::Interrupted)
        } else {
            self.restore_limit(build).ok_or(NotRestoring::TooLittleLeft)
        };
        let limit = match limit {
            Ok(limit) => limit,
            Err(why) => {
                console.err(&restore::not_restoring(&plan, &why));
                return;
            }
        };
        let side = restore::side_log(self.log.path());
        console.err("gate: restoring here");
        let started = Instant::now();
        let ran = self
            .restore_launch(&plan, console)
            .and_then(|launch| restore::run_restore(&launch, &side, limit, self.host.interrupt));
        for line in restore::said(&plan, &side, started.elapsed(), limit, ran) {
            console.err(&line);
        }
    }

    /// How long the restore here of `build` may take: [`restore::RESTORE_LIMIT`], or `--test-restore-limit-ms`, cut to
    /// what is left of the routed command's ceiling counted from the routed call's start; `None` when under
    /// [`restore::RESTORE_LEAST_LEFT`] is left.
    fn restore_limit(&self, build: &RoutedBuild) -> Option<Duration> {
        let limit = self
            .request
            .test_seams
            .restore_limit_ms
            .map_or(restore::RESTORE_LIMIT, Duration::from_millis);
        let left = build.ceiling.saturating_sub(build.started.elapsed());
        (left >= restore::RESTORE_LEAST_LEFT).then(|| limit.min(left))
    }

    /// The launch of `plan`'s words, planned as a run here of them is ([`Plan::prepare`]); else why it cannot be made,
    /// without the `gate: ` its line starts with. It is planned under the nesting a run here has, so a gate that routed
    /// beside the commit run whose slot covers it ([`Run::route_beside_commit`]) plans it under that cover again. A run
    /// no parent covers hands on no slot marker ([`SLOT_HELD_VARIABLE`]), as it released its slot before the restore
    /// starts. A covered run hands on its parent's, as that parent still holds its slot while the restore runs.
    fn restore_launch(&self, plan: &RestorePlan, console: &mut Console) -> Result<Launch, String> {
        let words: Vec<OsString> = plan.words().into_iter().map(OsString::from).collect();
        let nesting = self.here_nesting.unwrap_or(self.nesting);
        let at = Where {
            root: self.root,
            gate: &self.gate,
            nesting,
            log: self.log.path(),
        };
        // A restore runs under no ceiling clock, so it is given no ceiling reading.
        let withheld: &[&str] = if nesting.covering().is_none() {
            &[SLOT_HELD_VARIABLE, CEILING_FILE_VARIABLE]
        } else {
            &[CEILING_FILE_VARIABLE]
        };
        let adjusted = Adjusted {
            withheld,
            set: &[],
            quiet: false,
        };
        let planned = Plan::prepare_without(self.request, &words, &at, adjusted, console)
            .map_err(|NotRun { line, .. }| line.strip_prefix("gate: ").map(str::to_owned).unwrap_or(line))?;
        planned.launch
    }
}

/// The routed run `remote`'s dotnet build of the command's `words` that builds in place ([`builds_in_place`]), passed
/// and brought everything back ([`brought_everything_back`]), whose target a restore here may need
/// ([`Run::restore_and_close`]), under the routed command's `ceiling` in whole seconds, counted from the routed call's
/// start `started`; `None` for any other run, a publish, a pack or a build whose output or assets go elsewhere among
/// them, and for words that are not all valid Unicode.
pub(super) fn restore_candidate(
    remote: &RemoteRun,
    outcome: &RemoteOutcome,
    words: Option<&[String]>,
    ceiling: u64,
    started: Instant,
) -> Option<RoutedBuild> {
    let words = words?;
    (builds_in_place(words) && brought_everything_back(outcome)).then(|| RoutedBuild {
        words: words.to_vec(),
        root: PathBuf::from(&remote.root),
        ceiling: Duration::from_secs(ceiling),
        started,
    })
}

/// The restore `build` needs ([`restore::restore_words`], read against the working folder): one whose target, the
/// one the command names, has no `obj\project.assets.json` ([`no_build::named_without_assets`]). `None` for a
/// command that names no target or is no direct dotnet command, a target with its assets file, and a worktree whose
/// build files may move it ([`no_build::moves_intermediates`]); a working folder, build file or solution that cannot
/// be read is said.
fn restore_due(build: &RoutedBuild, console: &mut Console) -> Option<RestorePlan> {
    let folder = match std::env::current_dir() {
        Ok(folder) => folder,
        Err(error) => {
            console.err(&restore::cannot_run(&format!("cannot read the working directory: {error}")));
            return None;
        }
    };
    let plan = restore::restore_words(&build.words, &folder)?;
    let missing = no_build::moves_intermediates(&build.root).and_then(|moves| {
        if moves {
            Ok(None)
        } else {
            no_build::named_without_assets(plan.check(), &build.root)
        }
    });
    match missing {
        Ok(missing) => missing.map(|_| plan),
        Err(error) => {
            console.err(&format!("gate: {error}"));
            None
        }
    }
}

/// The most gitignored paths a failed routed run's hints name one by one; the rest are counted on one line.
const HINTED_PATHS: usize = 5;

/// Whether the command of a routed run that ended on the builder failed by its own status: it ended non-zero, and
/// neither a kill (the client's, the watchdog's or the box's), a failed transfer, a warm-up nor a Ctrl+C ended it. A
/// fallback and a commit stage never reach here. The start marker is not asked for: the scripted client never says
/// one, and a non-fallback end that started no command costs at most the hint lines one failed run says
/// ([`HINTED_PATHS`] and the line counting the rest).
pub(super) fn command_failed(outcome: &RemoteOutcome, interrupted: bool) -> bool {
    outcome.status != 0 && !outcome.killed && outcome.box_killed.is_none() && !outcome.transfer_failed && outcome.warm.is_none() && !interrupted
}

/// What the hint of a routed run whose command failed on the builder ([`command_failed`]) checks once the run has let
/// its remote hold go ([`Run::restore_and_close`]): the gate's folder below the worktree root with a trailing `/`
/// (empty at the root), the words as this PC would run them, the worktree's tree, each carried sibling's by its
/// declared name and its repo as the routing file keys it, in order, and the bounds of the run's git calls.
pub(super) struct HintCheck {
    prefix: String,
    words: Vec<String>,
    main: HintTree,
    siblings: Vec<(String, String, HintTree)>,
    bounds: git::GitBounds,
}

/// A tree [`HintCheck`] checks: its root, the files the run carried in it, its repo's `inputs` globs and how the lines
/// name the routing declaration that gave them, `None` when `remote.json` did.
pub(super) struct HintTree {
    root: String,
    pub(super) carried: Vec<String>,
    pub(super) globs: Vec<String>,
    file: Option<String>,
}

impl HintTree {
    /// The tree at `root` whose run's input globs are `inputs`, given by the routing declaration `file` when there is one:
    /// the exact paths after [`CARRIED_INPUT`] carried, the rest globs, the repo's own and each carried folder's
    /// (`<folder>/**`, the only carried entry holding a `*`).
    pub(super) fn of(root: &str, inputs: &[String], file: Option<&str>) -> HintTree {
        let (carried, globs) = inputs.iter().fold((Vec::new(), Vec::new()), |(mut carried, mut globs), input| {
            match input.strip_prefix(CARRIED_INPUT) {
                Some(folder) if folder.contains('*') => globs.push(folder.to_owned()),
                Some(file) => carried.push(file.to_owned()),
                None => globs.push(input.clone()),
            }
            (carried, globs)
        });
        HintTree {
            root: root.to_owned(),
            carried,
            globs,
            file: file.map(str::to_owned),
        }
    }

    /// The file that lists the tree's inputs, as the hint names it.
    fn listed_in(&self) -> String {
        self.file.as_deref().map_or_else(|| "remote.json".to_owned(), escaped)
    }
}

impl HintCheck {
    /// The check of the routed run `remote`, its git calls under `bounds`.
    pub(super) fn of(remote: &RemoteRun, bounds: git::GitBounds) -> HintCheck {
        let prefix = if remote.subfolder.is_empty() {
            String::new()
        } else {
            format!("{}/", remote.subfolder)
        };
        HintCheck {
            prefix,
            words: remote.fallback.clone(),
            main: HintTree::of(&remote.root, &remote.inputs, remote.inputs_file.as_deref()),
            siblings: remote
                .siblings
                .iter()
                .map(|sibling| {
                    let tree = HintTree::of(&sibling.root, &sibling.inputs, sibling.inputs_file.as_deref());
                    (sibling.name.clone(), sibling.repo.clone(), tree)
                })
                .collect(),
            bounds,
        }
    }
}

/// The hint lines of a routed run whose command failed on the builder ([`HintCheck`]): each path its words name
/// ([`named_tree_paths`]) that is a file in its tree (the worktree's, or a carried sibling's), git reports ignored
/// there, no `inputs` glob of that tree's repo covers and the run did not carry, so the builder's snapshot had no copy
/// of it. A path in a sibling is named from the worktree root (`../<sibling>/<path>`), and its hint says to add it to
/// that sibling's repo's inputs, by the repo's name as the routing file keys it. Each hint names the file that lists its
/// tree's inputs ([`HintTree::listed_in`]). A folder is never named: its files may have been carried or covered one by
/// one. At most [`HINTED_PATHS`] are named, the first in word order, then a line counting the rest. When git cannot tell
/// which are ignored, or a tree's inputs globs cannot be read, the log says why and the run hints nothing.
fn ignored_hint_lines(check: &HintCheck, console: &mut Console) -> Vec<String> {
    let cannot_tell = |why: &str, console: &mut Console| console.note(&format!("gate: cannot tell which words are gitignored: {why}"));
    let names: Vec<&str> = check.siblings.iter().map(|(name, _, _)| name.as_str()).collect();
    let named = named_tree_paths(&check.words, &check.prefix, &names);
    let trees = std::iter::once(&check.main).chain(check.siblings.iter().map(|(_, _, tree)| tree));
    let mut ignored: Vec<(Option<usize>, Vec<String>)> = Vec::new();
    for (index, tree) in trees.enumerate() {
        let of = index.checked_sub(1);
        let root = Path::new(&tree.root);
        let globs = match Globs::inputs(&tree.globs, route::NOTHING_EXCLUDED) {
            Ok(globs) => globs,
            Err(why) => {
                cannot_tell(&why, console);
                return Vec::new();
            }
        };
        let candidates: Vec<String> = named
            .iter()
            .filter(|(tree, _)| *tree == of)
            .map(|(_, path)| path)
            .filter(|path| root.join(path).is_file())
            .filter(|path| !globs.matches(path))
            .filter(|path| !tree.carried.iter().any(|file| file.eq_ignore_ascii_case(path)))
            .cloned()
            .collect();
        if candidates.is_empty() {
            continue;
        }
        match route::ignored_paths(root, &candidates, check.bounds) {
            Ok(found) => ignored.push((of, candidates.into_iter().filter(|path| found.contains(path)).collect())),
            Err(why) => {
                cannot_tell(&why, console);
                return Vec::new();
            }
        }
    }
    // Each hinted path from the worktree root, with whose inputs would carry it, the repo's or the sibling's repo's, and
    // the file that lists them.
    let hinted: Vec<(String, String)> = named
        .iter()
        .filter(|(tree, path)| ignored.iter().any(|(of, paths)| of == tree && paths.contains(path)))
        .map(|(tree, path)| match tree {
            None => (path.clone(), format!("the repo's inputs in {}", check.main.listed_in())),
            Some(index) => {
                let (name, repo, tree) = &check.siblings[*index];
                (format!("../{name}/{path}"), format!("{repo}'s inputs in {}", tree.listed_in()))
            }
        })
        .collect();
    let mut lines: Vec<String> = hinted
        .iter()
        .take(HINTED_PATHS)
        .map(|(path, listed)| {
            format!(
                concat!(
                    "gate: hint: {} is gitignored, so the builder had no copy of it; ",
                    "if the command reads it, add it to {}, or rerun with --local"
                ),
                path, listed
            )
        })
        .collect();
    if hinted.len() > HINTED_PATHS {
        lines.push(format!("gate: hint: and {} more gitignored path(s)", hinted.len() - HINTED_PATHS));
    }
    lines
}

/// The lines a passing routed build says of the folders it left stale, none when it says none: the folders in the
/// worktree the run's judging globs stop at that the run did not bring back. Only a dotnet build the gate treats as one
/// ([`dotnet_builds`]) that ended on the builder has any, and the run's verdict decides whether it is said
/// ([`Run::verdict`]), so a failed build, one whose log reports a failure among them, and a fallback (whose build ran
/// here) say nothing. The judging globs are [`judging_globs`]; a file the run brought back is no stale folder's. A pair's siblings are judged by
/// the same globs, and named after the main's on the same line, relative to the main worktree; a sibling's output is
/// never brought back. A tree that cannot be listed says why it could not, on a line of its own ([`stale::stale_lines`]).
pub(super) fn stale_lines(remote: &RemoteRun, outcome: &RemoteOutcome, words: Option<&[String]>) -> Vec<String> {
    let Some(words) = words else {
        return Vec::new();
    };
    if outcome.status != 0 || !dotnet_builds(words) {
        return Vec::new();
    }
    let judging = judging_globs(&remote.outputs, remote.declared);
    let brought_back = if brought_everything_back(outcome) {
        remote.outputs.clone()
    } else {
        Vec::new()
    };
    let siblings: Vec<(&str, &str)> = remote
        .siblings
        .iter()
        .map(|sibling| (sibling.name.as_str(), sibling.root.as_str()))
        .collect();
    stale::stale_lines(&remote.root, &siblings, &judging, &brought_back, |root, globs| {
        walk_outputs(Path::new(root), globs).map(|found| found.into_iter().map(|file| file.path).collect())
    })
}

/// The globs [`stale_lines`] judges a tree's folders by: the run's `outputs` but those that name a `.tmp` folder
/// ([`names_tmp`]), so no `.tmp` folder is ever judged stale, and the defaults beside them, even in a repo whose
/// `outputs` list is empty ([`DEFAULT_OUTPUTS`]). A run `declared` to bring back only its test reports carries the globs
/// that name a `TestResults` folder alone, whose files its command wrote came back, so the defaults alone judge it.
pub(super) fn judging_globs(outputs: &[String], declared: Declared) -> Vec<String> {
    let judged = |glob: &&String| declared != Declared::OnlyReports && !names_tmp(glob);
    let mut judging: Vec<String> = outputs.iter().filter(judged).cloned().collect();
    judging.extend(DEFAULT_OUTPUTS.iter().map(|glob| (*glob).to_owned()));
    judging
}
