//! The dropped `--no-build`, and what a passing build here does to its worktree's records.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::{fs, io};

use gate_args::{RunRequest, Slot};
use gate_router::{
    BuildSettings, BuildTarget, DotnetTarget, Place, RemoteRun, Route, build_settings, builds_in_place, dotnet_builds, dotnet_target,
    positional_target, sdk_build_target, without_no_build, work_folder_key,
};
use gate_state::{FallbackReason, StateRoot, v1};
use gate_win32::OwnedMutexGuard;

use crate::console::{Console, Say};
use crate::dotnet_projects;
use crate::nesting::{Nesting, enclosing_of};
use crate::no_build::{self, Clearing, NothingBack, NothingBackStep, RoutedCommand, Unfound, Worktree};
use crate::remote::{RemoteOutcome, git, hold_records, vetoed_in};
use crate::worktree_record;

use super::local_claim::{LocalClaim, Noted, move_id, stays_line};
use super::report::dropped_line;
use super::{Run, Untaken, unicode_words};

/// The target the dotnet command `words` names by a folder on disk: its first positional word ([`positional_target`])
/// read against the working folder `folder` when that is a folder, resolved by [`dotnet_projects::folder_target`];
/// `None` when the command names none, or its folder resolves to no one project or solution file.
fn folder_target_of(words: &[String], folder: &Path) -> Option<DotnetTarget> {
    let word = positional_target(words).filter(|word| folder.join(word).is_dir())?;
    dotnet_projects::folder_target(Path::new(&word))
}

/// Has `run` run the words `local` left when it dropped its `--no-build` ([`Run::local_words`]), and says the line saying
/// so: a critical run on its own critical slot ([`Run::run_as_critical`]), any other as a run here that asks for a heavy
/// slot ([`Run::run_as_heavy`]).
pub(super) fn take_dropped(run: &mut Run<'_>, local: Option<&HereWords>, console: &mut Console) {
    let Some(HereWords {
        words,
        dropped: Some(reason),
        ..
    }) = local
    else {
        return;
    };
    if run.request.slot == Slot::Critical {
        run.run_as_critical(words);
    } else {
        run.run_as_heavy(words, console);
    }
    console.err(&run.dropped_line(reason));
}

/// Whether an `--alone` run whose `local` words dropped their `--no-build` ([`Run::local_words`]) is refused: it measures
/// the command as given, so it is refused before it takes a slot or readies its log, its line said.
pub(super) fn alone_refused(local: Option<&HereWords>, console: &mut Console) -> bool {
    let Some(reason) = local.and_then(|here| here.dropped.as_deref()) else {
        return false;
    };
    console.err(&format!(
        "gate: refused: --no-build cannot stand: {reason}; an --alone run measures the command as given, so build first \
         (a passing build of the project here or on a builder clears the record) and run it again"
    ));
    true
}

impl Run<'_> {
    /// Takes the builder of `remote` off the worktree record's builders after its refusal for `reason`, while the run
    /// still holds the work folder's key: a `layout` refusal says the builder holds no usable work folder for it; any
    /// other reason keeps it listed.
    pub(super) fn forget_builder(&self, remote: &RemoteRun, reason: FallbackReason, console: &mut Console) {
        if reason == FallbackReason::Layout {
            worktree_record::remove_builder(&self.root.path, &remote.key, &remote.builder.alias, console);
        }
    }

    /// Updates the worktree's nothing-back record after a routed run that ended on the builder, killed, interrupted or
    /// unreported among them. A dotnet command whose `--no-build` the builder dropped, as the client's outcome says
    /// ([`RemoteOutcome::dropped_no_build`]: a run whose send of the PC's build landed kept it), built there and brings
    /// nothing back: it writes the record and never clears it. A dotnet build ([`dotnet_builds`])
    /// that passed with its outputs brought back ([`brought_everything_back`]) clears the record, as a passing build here
    /// of its words would ([`Run::clear_nothing_back`]); any other dotnet build writes it, an unknown counting as not
    /// brought back, and so does one whose outputs, listed by the worktree's own file, name no `bin` folder
    /// ([`no_build::nothing_back_step`]). The record names the builder and the configuration, framework and runtime the words set
    /// ([`RoutedCommand`]) as its last build, over the builds that stood and this one does not cover, so each
    /// stands until a build that covers it clears it. One that cannot be read or written
    /// is said. A run whose install left the PC short wrote the same record before it let the worktree go
    /// ([`RoutedCommand::leave_nothing_back`]), and writing it again changes nothing. The command's
    /// `words`, `None` when one is not valid Unicode ([`unicode_words`]), are the caller's, so one reading of them serves
    /// this record and the stale line.
    pub(super) fn leave_nothing_back(&self, remote: &RemoteRun, outcome: &RemoteOutcome, words: Option<&[String]>, console: &mut Console) {
        let Some(words) = words else {
            return;
        };
        let outputs = no_build::UsedOutputs {
            globs: &remote.outputs,
            list: remote.outputs_list.as_deref(),
        };
        let step = no_build::nothing_back_step(outcome.dropped_no_build, brought_everything_back(outcome), words, outputs);
        if step == NothingBackStep::Clear {
            return self.clear_nothing_back(HereWords::routed(remote, words.to_vec()), console);
        }
        let command = RoutedCommand {
            state: &self.root.root,
            state_dir: &self.root.path,
            // The worktree's record, whichever of its work folders the run ran in.
            base: self.base_key(remote),
            host: &remote.builder.alias,
            words,
        };
        for line in command.leave_nothing_back(step) {
            console.err(&line);
        }
    }

    /// The words of a run here from the start, its worktree when it is known, and why its `--no-build` was dropped
    /// ([`Run::no_build_words`]). Its worktree comes from the route's `place`, else from one git call, asked only when
    /// the words have a `--no-build` word to drop; a command outside a worktree keeps its words. `None` for a routed
    /// run, and for a command with a word that is not valid Unicode, which runs as it is.
    pub(super) fn local_words(&self, route: &Route, place: Option<&Place>, console: &mut Console) -> Option<HereWords> {
        if matches!(route, Route::Routed(_)) {
            return None;
        }
        self.here_words(place, console)
    }

    /// The words of a run here, its worktree when it is known, and why its `--no-build` was dropped, as
    /// [`Run::local_words`] says them of a run its route kept here. `None` for a command with a word that is not valid
    /// Unicode.
    pub(super) fn here_words(&self, place: Option<&Place>, console: &mut Console) -> Option<HereWords> {
        let words = unicode_words(&self.request.command)?;
        let mut found = place.map(|place| Worktree {
            root: place.root.clone(),
            prefix: place.prefix.clone(),
        });
        let (words, dropped) = self.no_build_words(
            words,
            |console| {
                if found.is_none() {
                    found = self.worktree(false, console);
                }
                found.as_ref().map(|worktree| worktree.root.clone())
            },
            console,
        );
        Some(HereWords {
            words,
            worktree: found,
            dropped,
            noted: Noted::Nothing,
        })
    }

    /// The words a heavy run here would run in the worktree at `place` once it dropped its `--no-build`
    /// ([`Run::no_build_words`]), for its routing decision, which judges it by their history; the drop itself comes with the
    /// run's words here ([`Run::take_local`]), which says again what this look adds to `said`. `None` for a run that
    /// keeps its words, and for one of another slot: a light one dropped its word before its decision
    /// ([`Run::drop_before_route`]).
    pub(super) fn heavy_dropped_words(&self, place: &Place, said: &mut Vec<String>) -> Option<Vec<String>> {
        if self.request.slot != Slot::Heavy {
            return None;
        }
        let words = unicode_words(&self.request.command)?;
        let (words, dropped) = self.no_build_words(words, |_| Some(place.root.clone()), said);
        dropped.map(|_| words)
    }

    /// The words a dotnet `--no-build` command of `words` runs in the worktree `root` finds, and why the word was
    /// dropped, `None` when it is kept: each exact `--no-build` word of a dotnet command that builds dropped
    /// ([`without_no_build`]) when the worktree has an unfinished outputs install, a nothing-back record or a project
    /// without `obj\project.assets.json` ([`Run::no_build_reason`]), else the words as given. `root` is asked once the words have
    /// one to drop, so a command that drops nothing pays no git call ([`Run::worktree`]).
    pub(super) fn no_build_words<S: Say>(
        &self,
        words: Vec<String>,
        root: impl FnOnce(&mut S) -> Option<String>,
        console: &mut S,
    ) -> (Vec<String>, Option<String>) {
        let dropped = without_no_build(words.clone());
        if dropped.len() == words.len() {
            return (words, None);
        }
        let Some(root) = root(console) else {
            return (words, None);
        };
        match self.no_build_reason(&root, &words, console) {
            Some(reason) => (dropped, Some(reason)),
            None => (words, None),
        }
    }

    /// The request and nesting of this run once its `--no-build` is dropped: the run here is a build, so it asks for a
    /// heavy slot whatever slot the caller named, runs `words`, and is under its parent as a heavy gate is, a parent
    /// that stands in for an ended one looked for again for a heavy gate ([`Nesting::as_heavy`]).
    pub(super) fn as_heavy(&self, words: &[String], console: &mut Console) -> (RunRequest, Nesting) {
        let request = RunRequest {
            slot: Slot::Heavy,
            command: words.iter().map(OsString::from).collect(),
            ..self.request.clone()
        };
        let trusted = self.request.test_seams.parent_job_trusted;
        let nesting = self.nesting.as_heavy(|| enclosing_of(self.root, Slot::Heavy, &[], trusted, console));
        (request, nesting)
    }

    /// The line a run says as it drops its `--no-build` for `reason`, naming where it builds: on the slot of the parent
    /// gate that covers or lent it, on no slot inside a box run, else on the critical slot of a critical run or a heavy
    /// slot of its own ([`dropped_line`]).
    pub(super) fn dropped_line(&self, reason: &str) -> String {
        let lent_by = self.lent.then(|| self.nesting.uncovering()).flatten();
        let parent = self.nesting.covering().or(lent_by);
        dropped_line(reason, parent, matches!(self.nesting, Nesting::InBox), self.request.slot)
    }

    /// Why a dotnet `--no-build` run of `words` in the worktree at `root` drops the word, `None` when it keeps it: kept
    /// when the worktree's built-here record says the last build of what the words build ran here under their settings, their
    /// configuration being known ([`no_build::last_build_ran_here`], the rule a routed run is kept here by); else dropped when the worktree's
    /// outputs-from record names an install that did not finish, or cannot be read ([`vetoed_in`]); else dropped when the worktree has a
    /// nothing-back record a build of which holds the run ([`NothingBack::holding`], the project the words name being
    /// [`no_build::named_project_key`]), the first such build giving the builder the reason names, or a project it builds has
    /// no `obj\project.assets.json` ([`Run::without_assets`]), asked only without such a build ([`no_build::drop_reason`]). A
    /// build of a configuration other than the run's, which is Debug where its words set none, is set aside: it says nothing
    /// of this one, so with no other the obj check decides. A build naming no configuration holds every run, and a run whose
    /// configuration is not known is held by any build. A record that cannot be read counts as there, said.
    fn no_build_reason(&self, root: &str, words: &[String], console: &mut impl Say) -> Option<String> {
        if no_build::last_build_ran_here(&self.root.path, root, words).is_some() {
            return None;
        }
        let settings = build_settings(words);
        if let Some(reason) = vetoed_in(&self.root.path, &work_folder_key(root), settings.configuration.as_deref()) {
            return Some(reason);
        }
        let path = v1::nothing_back_path(&self.root.path, &work_folder_key(root));
        let record = no_build::read_record(&path).unwrap_or_else(|error| {
            console.say(&format!("gate: cannot read {}: {error}", path.display()));
            Some(NothingBack::unreadable())
        });
        let held = record.and_then(|record| {
            let project = no_build::named_project_key(words, Path::new(root));
            record.holding(words, project.as_deref())
        });
        no_build::drop_reason(held, || self.without_assets(Path::new(root), words, console))
    }

    /// The first project of the worktree at `root` the dotnet command `words` builds with no `obj\project.assets.json`:
    /// of the project or solution it names ([`no_build::named_without_assets`]), also of the one project or solution a
    /// folder its first positional word names resolves to ([`folder_target_of`]), else of the worktree's tracked
    /// projects ([`no_build::first_without_assets`]). `None` when each has it, when the worktree's build files may move
    /// it ([`no_build::moves_intermediates`]), and when the projects cannot be listed or the build files read, which
    /// is said.
    fn without_assets<S: Say>(&self, root: &Path, words: &[String], console: &mut S) -> Option<String> {
        let cannot = |console: &mut S, line: String| {
            console.say(&line);
            None
        };
        match no_build::moves_intermediates(root) {
            Ok(true) => return None,
            Ok(false) => {}
            Err(error) => return cannot(console, format!("gate: {error}")),
        }
        let target = dotnet_target(words).or_else(|| {
            let folder = std::env::current_dir().ok()?;
            folder_target_of(words, &folder)
        });
        if let Some(target) = target {
            return no_build::named_without_assets(&target, root).unwrap_or_else(|error| cannot(console, format!("gate: {error}")));
        }
        match no_build::project_listing(root, git::limit(&self.request.test_seams)) {
            Ok(listing) => no_build::first_without_assets(root, &listing),
            Err(error) => cannot(console, format!("gate: cannot list the worktree's projects: {error}")),
        }
    }

    /// The git worktree the gate runs in ([`no_build::worktree`]); `None` outside a repository, and when git cannot be
    /// asked or fails otherwise, which is said, unless `quiet_without_git` and git cannot be found or started.
    pub(super) fn worktree(&self, quiet_without_git: bool, console: &mut Console) -> Option<Worktree> {
        match no_build::worktree(git::limit(&self.request.test_seams)) {
            Ok(worktree) => worktree,
            Err(Unfound::NoGit(_)) if quiet_without_git => None,
            Err(error) => {
                console.err(&format!("gate: cannot find the command's git worktree: {}", error.text()));
                None
            }
        }
    }

    /// Updates the worktree's outputs-from, built-here and nothing-back records after a run here that passed, once its slot
    /// is released, for a dotnet build alone ([`Run::local_claim`]). The outputs-from record gets its new id first, under
    /// the worktree's records lock alone ([`move_id`]), so a routed run in flight never holds the build up and claims
    /// nothing over it; the rest waits for the work folders' keys ([`Run::settle_under_keys`]). A record that kept its id is
    /// said ([`stays_line`]).
    pub(super) fn settle_nothing_back(&self, mut here: HereWords, console: &mut Console) {
        let Some((folder, claim)) = self.local_claim(&mut here, console) else {
            return;
        };
        let unmoved = move_id((&self.root.root, &self.root.path), &folder).err();
        if let Some(why) = self.settle_under_keys(here, (&folder, &claim), unmoved, console) {
            console.err(&stays_line(&why));
        }
    }

    /// Settles the records of the worktree whose own work-folder key is `folder` for the passing build here of `here`'s
    /// words, which claims `claim`, while it holds that key and every later work folder's ([`Run::record_built_here`]), so
    /// no routed run of the worktree is in flight, in this order, so a kill between two of them leaves the worktree trusted
    /// no more than it is: the built-here entries of the projects it built; the nothing-back record
    /// ([`Run::settle_nothing_back_record`]); and the unfinished installs it made good ([`Run::settle_outputs_from`]). Takes no
    /// key for a build with nothing to write. `unmoved` says why the outputs-from record kept its id; the answer why it
    /// still has it.
    fn settle_under_keys(
        &self,
        here: HereWords,
        (folder, claim): (&str, &LocalClaim),
        unmoved: Option<String>,
        console: &mut Console,
    ) -> Option<String> {
        let projects = built_here_entry(&here);
        if projects.is_none() && !claim.is_whole() && claim.noted_nothing() && unmoved.is_none() {
            return None;
        }
        // The locks stay held to the end, so no routed run empties a list or opens an install between two of the writes.
        let (locks, entry) = self.record_built_here(folder, projects.as_deref(), claim, console);
        self.settle_nothing_back_record(here, &entry, claim.settings(), console);
        if locks.is_empty() {
            return unmoved;
        }
        self.settle_outputs_from(folder, claim, unmoved, console)
    }

    /// Updates the worktree's nothing-back record for a passing build here of `here`'s words under `settings`, whose
    /// built-here entries were written as `entry` says: a dotnet build of the whole worktree clears the builds it covers
    /// ([`clear_builds`]), but for an entry that says why the record is kept ([`EntryWrite::keeps_nothing_back`]), which is
    /// said in the log; a build of one project adds that project to the record's `built` list ([`Run::record_change`],
    /// [`Run::add_project`]). A project that is not added is said.
    fn settle_nothing_back_record(&self, here: HereWords, entry: &EntryWrite, settings: &BuildSettings, console: &mut Console) {
        match self.record_change(here, console) {
            Some(RecordChange::Clear { path, folder, words }) => match entry.keeps_nothing_back() {
                Some(why) => console.note(&format!("gate: nothing-back record kept: {why}")),
                None => clear_builds(&self.root.root, (&path, &folder), &words, console),
            },
            Some(RecordChange::Add { path, folder, project }) => {
                if let Err(line) = self.add_project(entry, (&path, &folder), &project, settings) {
                    console.err(&line);
                }
            }
            None => {}
        }
    }

    /// The lock of the work-folder key `folder`, taken with a brief retry ([`Run::try_folder_key`]), and those of
    /// every later work folder of the worktree ([`Run::later_lanes_free`]).
    ///
    /// # Errors
    ///
    /// Why a lock is not held, with that folder's key.
    fn every_key_free(&self, folder: &str, console: &mut Console) -> Result<Vec<OwnedMutexGuard>, (Untaken, String)> {
        let held = self.try_folder_key(folder, console).map_err(|untaken| (untaken, folder.to_owned()))?;
        let mut locks = self.later_lanes_free(folder)?;
        locks.push(held);
        Ok(locks)
    }

    /// Adds the key `project` of a build here under `settings` to the nothing-back record at `path` of the work-folder key
    /// `folder` when `entry` says its built-here entry was written ([`no_build::add_built`]). One not written as a routed
    /// run was in flight adds nothing, which is a miss only for a record that would have taken the key
    /// ([`no_build::would_add`]); one whose write failed adds nothing, its own line said already, and so does a build with
    /// no entry to write.
    ///
    /// # Errors
    ///
    /// The line saying why the key was not added.
    fn add_project(&self, entry: &EntryWrite, (path, folder): (&Path, &str), project: &str, settings: &BuildSettings) -> Result<(), String> {
        let why = match entry {
            EntryWrite::Nothing | EntryWrite::Failed | EntryWrite::Unlocked(_) => return Ok(()),
            EntryWrite::Written => {
                return hold_records(&self.root.root, folder).and_then(|_records| no_build::add_built(path, project, settings));
            }
            EntryWrite::InFlight(why) => why,
        };
        let missed = hold_records(&self.root.root, folder).and_then(|_records| no_build::would_add(path, project, settings))?;
        if missed {
            return Err(format!("gate: cannot add to {}: {why}", path.display()));
        }
        Ok(())
    }

    /// Writes the entries of `projects`, `None` for a build with none ([`built_here_entry`]), into the built-here record of the
    /// work-folder key `folder` ([`no_build::record_built_here`]) for the passing build here of `claim`, under the key locks the
    /// routed runs of the worktree hold, taken with a brief retry alone ([`Run::every_key_free`]), as a local write holds
    /// them for milliseconds. A lock still held after it writes no entry, saying so in the log; one that cannot be opened
    /// or taken is said.
    ///
    /// Returns the locks it holds, for the caller's own writes, none when it did not get them all, and whether the
    /// entries were written ([`EntryWrite`]).
    fn record_built_here(
        &self,
        folder: &str,
        projects: Option<&[String]>,
        claim: &LocalClaim,
        console: &mut Console,
    ) -> (Vec<OwnedMutexGuard>, EntryWrite) {
        // A routed run in a later work folder of the worktree is as much in flight as one in its own.
        match self.every_key_free(folder, console) {
            Ok(locks) => (locks, self.write_entries(folder, projects, claim, console)),
            Err((untaken @ Untaken::Held(_), held_folder)) => {
                if projects.is_some() {
                    console.note(&format!("gate: built-here record not written: work folder {held_folder} is held"));
                }
                let why = if held_folder == folder {
                    untaken.why()
                } else {
                    NEWER_UNKNOWN.to_owned()
                };
                (Vec::new(), EntryWrite::InFlight(why))
            }
            Err((untaken, _)) => {
                let why = untaken.why();
                let path = if projects.is_some() {
                    v1::built_here_path(&self.root.path, folder)
                } else {
                    v1::outputs_from_path(&self.root.path, folder)
                };
                console.err(&format!("gate: cannot write {}: {why}", path.display()));
                (Vec::new(), EntryWrite::Unlocked(why))
            }
        }
    }

    /// Writes the entries of [`Run::record_built_here`] under the records lock, the work folders' locks held by the
    /// caller; none while the outputs-from record holds an install the build did not note and that may have left its bins
    /// half installed ([`LocalClaim::overtaken`]), as the entry would have a `--no-build` run trust them. A record trimmed to
    /// fit its cap is said in the log; one that cannot be written, and a records lock that is not had, is said.
    fn write_entries(&self, folder: &str, projects: Option<&[String]>, claim: &LocalClaim, console: &mut Console) -> EntryWrite {
        let _records = match hold_records(&self.root.root, folder) {
            Ok(records) => records,
            Err(line) => {
                console.err(&line);
                return EntryWrite::Unlocked(line.strip_prefix("gate: ").unwrap_or(&line).to_owned());
            }
        };
        if claim.overtaken(&v1::outputs_from_path(&self.root.path, folder)) {
            return EntryWrite::InFlight(NEWER_UNKNOWN.to_owned());
        }
        let Some(projects) = projects else {
            return EntryWrite::Nothing;
        };
        match no_build::record_built_here(&v1::built_here_path(&self.root.path, folder), projects, claim.settings()) {
            Ok(trimmed) => {
                if let Some(left) = trimmed {
                    console.note(&format!("gate: built-here record trimmed to {left} entries"));
                }
                EntryWrite::Written
            }
            Err(line) => {
                console.err(&line);
                EntryWrite::Failed
            }
        }
    }

    /// Removes the built-here record of the routed run `remote`'s work-folder key and empties the `built` list of its
    /// nothing-back record before its attempt, under the key lock the caller holds, when its words as sent build: its
    /// command as given is a dotnet build of any target ([`dotnet_builds`]), or the route dropped its `--no-build` with no
    /// send planned, since the builder may build the projects it references too and bring their outputs back
    /// ([`no_build::clear_for_routed_build`]). A send that does not land and runs the dropped words does both in the
    /// client ([`remote::client`]).
    ///
    /// # Errors
    ///
    /// The line saying the list cannot be emptied or the record removed, so the attempt is not sent.
    pub(super) fn clear_built_here(&self, remote: &RemoteRun) -> Result<(), String> {
        let dropped = remote.dropped_no_build && remote.send.is_none();
        if !dropped && !unicode_words(&self.request.command).is_some_and(|words| dotnet_builds(&words)) {
            return Ok(());
        }
        let base = self.base_key(remote);
        let _records = hold_records(&self.root.root, base)?;
        no_build::clear_for_routed_build(&self.root.path, base)
    }

    /// The own work-folder key of the worktree of the routed run `remote`, which names its records: the run's key, or
    /// the worktree's own for a run in a later work folder ([`Run::lane`]).
    fn base_key<'k>(&'k self, remote: &'k RemoteRun) -> &'k str {
        self.lane.as_ref().map_or(&remote.key, |lane| &lane.base)
    }

    /// Clears the worktree's nothing-back record after a routed run that brought its outputs back
    /// ([`Run::leave_nothing_back`]), when the words it ran are a dotnet build of the whole worktree that rebuilt what the
    /// record stands for ([`Run::record_change`]); a build of one project there adds nothing. A record that cannot be
    /// removed is said.
    fn clear_nothing_back(&self, here: HereWords, console: &mut Console) {
        if let Some(RecordChange::Clear { path, folder, words }) = self.record_change(here, console) {
            clear_builds(&self.root.root, (&path, &folder), &words, console);
        }
    }

    /// What a passing run of `here`'s words does to its worktree's nothing-back record (`here`'s worktree, else the one
    /// git gives, git that cannot be found or started counting as none, unsaid), for words that are an SDK dotnet build
    /// other than `msbuild` ([`sdk_build_target`]). One of a solution, or of nothing run at the worktree's root, built in
    /// place, clears the builds of the record it covers ([`NothingBack::cleared_by`]);
    /// one of a single project inside the worktree, built in place ([`builds_in_place`]), adds the project's key
    /// ([`no_build::named_project_key`]), which [`no_build::add_built`] does only under the same settings rule. `None`
    /// for any other words, and when there is no record to clear; a record that cannot be read is said and left. Words
    /// that name something other than a project built in place ([`no_build::names_project`]) look for no worktree, so
    /// they start no git process and say nothing.
    fn record_change(&self, here: HereWords, console: &mut Console) -> Option<RecordChange> {
        let target = sdk_build_target(&here.words)?;
        if target == BuildTarget::Other && !(builds_in_place(&here.words) && no_build::names_project(&here.words)) {
            return None;
        }
        let worktree = here.worktree.or_else(|| self.worktree(true, console))?;
        let folder = work_folder_key(&worktree.root);
        let path = v1::nothing_back_path(&self.root.path, &folder);
        let whole = match target {
            BuildTarget::Solution => true,
            BuildTarget::Unnamed => worktree.prefix.is_empty(),
            BuildTarget::Other => false,
        };
        if !whole {
            let project = builds_in_place(&here.words)
                .then(|| no_build::named_project_key(&here.words, Path::new(&worktree.root)))
                .flatten()?;
            return Some(RecordChange::Add { path, folder, project });
        }
        let record = match no_build::read_record(&path) {
            Ok(record) => record?,
            Err(error) => {
                console.err(&format!("gate: cannot read {}: {error}", path.display()));
                return None;
            }
        };
        let words = here.words;
        record.cleared_by(&words).then_some(RecordChange::Clear { path, folder, words })
    }
}

/// The words a run here runs, its worktree when it is already known, and why the command's `--no-build` was dropped
/// from them when it was: what plans a run here from the start ([`Run::local_words`]) and clears the worktree's
/// nothing-back record once the run passes ([`Run::clear_nothing_back`]).
pub(super) struct HereWords {
    pub(super) words: Vec<String>,
    pub(super) worktree: Option<Worktree>,
    pub(super) dropped: Option<String>,
    /// What stood in the record of the worktree's outputs as its command was about to start here
    /// ([`Run::with_outputs_noted`]).
    pub(super) noted: Noted,
}

impl HereWords {
    /// `words`, in the worktree and folder `remote`'s route placed the run in.
    pub(super) fn routed(remote: &RemoteRun, words: Vec<String>) -> HereWords {
        HereWords {
            words,
            worktree: Some(Worktree {
                root: remote.root.clone(),
                prefix: remote.subfolder.clone(),
            }),
            dropped: None,
            noted: Noted::Nothing,
        }
    }
}

/// The built-here entries ([`v1::built_here_path`]) a passing run here of `here`'s words writes: for an SDK dotnet build other
/// than `msbuild` ([`sdk_build_target`]) that builds in place ([`builds_in_place`]), the keys of the projects inside
/// `here`'s worktree it builds ([`no_build::built_projects`]). `None` for any other words, and with no worktree.
fn built_here_entry(here: &HereWords) -> Option<Vec<String>> {
    let target = sdk_build_target(&here.words).filter(|_| builds_in_place(&here.words))?;
    if target == BuildTarget::Other && !no_build::names_project(&here.words) {
        return None;
    }
    let worktree = here.worktree.as_ref()?;
    let (_, projects) = no_build::built_projects(&here.words, Path::new(&worktree.root))?;
    Some(projects)
}

/// Why a build whose built-here entry was not written, as a routed run was in flight in a later work folder or installed
/// while it ran, adds nothing.
const NEWER_UNKNOWN: &str = "a routed run was in flight, so which build is newer is not known";

/// Why a passing build here leaves the nothing-back record standing for a routed run.
const ROUTED_IN_FLIGHT: &str = "a routed run of the worktree was in flight";

/// Whether a passing build here wrote its built-here entries ([`Run::record_built_here`]).
enum EntryWrite {
    /// None to write, the work folders' locks held and no routed run of the worktree in flight.
    Nothing,
    /// Written, while no routed run of the worktree was in flight.
    Written,
    /// Not written, for a failure to write whose line was said, the work folders' locks held.
    Failed,
    /// Not written, as a work folder's lock or the records lock could not be opened or taken, its line said: why.
    Unlocked(String),
    /// Not written, as another run held the worktree's work folder or a later one, or installed while the build ran: why
    /// the nothing-back record gets no project either.
    InFlight(String),
}

impl EntryWrite {
    /// Why a build of the whole worktree leaves the nothing-back record standing; `None` when it clears it.
    fn keeps_nothing_back(&self) -> Option<&str> {
        match self {
            EntryWrite::InFlight(_) => Some(ROUTED_IN_FLIGHT),
            EntryWrite::Unlocked(why) => Some(why),
            EntryWrite::Nothing | EntryWrite::Written | EntryWrite::Failed => None,
        }
    }
}

/// What a passing run does to its worktree's nothing-back record at the path each holds ([`Run::record_change`]).
enum RecordChange {
    /// Clears the builds in it that a build of `words` covers ([`clear_still_same`]); a run here does so only
    /// while it holds the work folder's key and every later work folder's ([`Run::settle_under_keys`]).
    Clear { path: PathBuf, folder: String, words: Vec<String> },
    /// Adds the key of the project built to its `built` list, when its built-here entry was written
    /// ([`Run::add_project`]).
    Add { path: PathBuf, folder: String, project: String },
}

/// Clears the builds a passing one of `words` covers from the nothing-back record at `path` of the worktree whose own work-folder key
/// is `folder`, under the state root `state`, the record read again under the worktree's records lock
/// ([`hold_records`], [`clear_still_same`]): both nothing-back clears of a run here go through it. A lock that cannot
/// be taken is said and clears nothing.
pub(super) fn clear_builds(state: &StateRoot, (path, folder): (&Path, &str), words: &[String], console: &mut Console) {
    match hold_records(state, folder) {
        Ok(_records) => clear_still_same(path, words, console),
        Err(line) => console.err(&line),
    }
}

/// Clears the builds a passing one of `words` covers from the nothing-back record at `path` ([`no_build::clearing`]), read again under
/// the worktree's records lock the caller holds, so a build another run wrote since the clear was decided is judged anew:
/// a record left with none is removed, one left with others rewritten. One that cannot be read or written is said and kept.
pub(super) fn clear_still_same(path: &Path, words: &[String], console: &mut Console) {
    match no_build::clearing(path, words) {
        Ok(Clearing::Same) => {}
        Ok(Clearing::Nothing) => remove_record(path, console),
        Ok(Clearing::Less(record)) => {
            if let Err(error) = v1::write_nothing_back(path, &record) {
                console.err(&format!("gate: cannot write {}: {error}", path.display()));
            }
        }
        Err(error) => console.err(&format!("gate: cannot read {}: {error}", path.display())),
    }
}

/// Removes the nothing-back record at `path`; one that cannot be removed is said, one already gone is not.
fn remove_record(path: &Path, console: &mut Console) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        console.err(&format!("gate: cannot remove {}: {error}", path.display()));
    }
}

/// Whether a routed run's `outcome` lets it clear the worktree's nothing-back record: it passed, as a run here must to
/// clear it, and its outputs are known to be brought back.
pub(super) fn brought_everything_back(outcome: &RemoteOutcome) -> bool {
    outcome.status == 0 && outcome.brought_back == Some(true)
}
